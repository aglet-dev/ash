//! The process that runs the commands of one call.
//!
//! It is apart from `ash`, so that a command can outlive the call that has
//! started it, and so that nothing is left if `ash` is killed. It ends with the
//! last command.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, PipeReader, PipeWriter, Read};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use std::{env, thread};

use crate::capture::{self, Capture, Writers};
use crate::client::receive_until;
use crate::cmdline::{Link, Redirect, Simple, Step, Stream};
use crate::model::exit;
use crate::process::{
    self, Args, Exit, FileId, Force, Group, Identity, Launch, STOP_ALL, STOP_SOME,
};
use crate::program::{self, Missing};
use crate::protocol::{
    Detached, Job, Left, Masked, Outcome, Reply, Request, Start, State, Status, receive, send,
};
use crate::record::{Record, stop_file};
use crate::results;
use crate::session::{LOCK, first_run, now_ms};
use crate::targets::Variables;
use crate::text::Text;
use crate::voice;

/// The hidden command that runs `main`.
pub const COMMAND: &str = "__supervise";

/// Time to clean up between being asked to end and being killed.
pub const GRACE: Duration = Duration::from_secs(2);
/// The same for a job that somebody stops on purpose.
pub const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long a process may hold the output after the command has ended.
const LINGER: Duration = Duration::from_millis(500);
/// What the system may take to end a killed process.
pub const LAST_WAIT: Duration = Duration::from_secs(1);
/// What is left in a pipe is read by then, although a process still holds it.
const DRAIN: Duration = Duration::from_millis(100);
const POLL: Duration = Duration::from_millis(5);

const BECAUSE_OF_FAILURE: &str = "because another command of this call has failed (--fail-fast)";

pub fn main() -> io::Result<()> {
    process::detach_from_terminal();
    process::keep_streams_private();
    let signals = process::watch_signals(&[STOP_ALL, STOP_SOME], false)?;
    let (mut from, to) = process::own_streams()?;
    if let Some(Request::Start(start)) = receive(&mut from)? {
        if let Some(name) = &start.name {
            voice::use_name(name);
        }
        serve(&start, from, to, signals);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// If the connection ends now, `ash` was killed.
    Attached,
    /// The commands go on alone.
    Detached,
    /// The result is sent.
    Finished,
}

enum Standing {
    Queued,
    /// It will not start any more, or only to say so.
    Refused(Reason),
    Running(Sender<Event>),
    Ended,
}

/// A job as others see it.
struct Entry {
    standing: Standing,
    record: Record,
    files: Files,
}

/// Where a job writes, seen from the current directory. That is the folder of
/// the records, so the paths stay right when the session is deleted, for which
/// its folder gets another name. A new session may have the old one by then.
#[derive(Clone)]
struct Files {
    log: PathBuf,
    record: PathBuf,
}

/// Goes to the folder of the records, and locks the session unless `ash` has.
/// `None` if the session has ended.
fn enter_folder(start: &Start) -> Option<(Vec<Files>, Option<File>)> {
    let folder = start.jobs.first()?.record.as_path().parent()?;
    env::set_current_dir(folder).ok()?;
    let lock = match start.is_locked {
        true => None,
        false => {
            let file = File::open(Path::new("..").join(LOCK)).ok()?;
            file.lock().ok()?;
            Some(file)
        }
    };
    let session = folder.parent()?;
    if start.folder.is_some() {
        let is_there = process::folder_id(session) == start.folder;
        let has_ended = |job: &Job| first_run(Path::new("..")).is_some_and(|first| job.run < first);
        if !is_there || start.jobs.first().is_some_and(has_ended) {
            return None;
        }
    }
    let files = |job: &Job| {
        let log = job.log.as_path().strip_prefix(session).ok()?;
        Some(Files {
            log: Path::new("..").join(log),
            record: job.record.as_path().file_name()?.into(),
        })
    };
    let files = start.jobs.iter().map(files).collect::<Option<_>>()?;
    Some((files, lock))
}

/// The answer if the session has ended before anything could start.
fn refuse(start: &Start, mut to: File) {
    let mut outcome = Outcome::new(Status::SpawnError, Some(exit::FAILURE));
    let note = "nothing was run, because the session was ended at the same moment";
    outcome.notes.push(note.to_owned());
    let outcomes = vec![outcome; start.jobs.len()];
    let _ = send(&mut to, &Reply::Done { outcomes });
}

impl Entry {
    /// Without a record, `ash log` does not find the run, but the result stands.
    fn save(&self) {
        let _ = self.record.save(&self.files.record);
    }

    fn state(&self) -> State {
        match self.standing {
            Standing::Queued | Standing::Refused(_) => State::Queued,
            Standing::Running(_) => State::Running,
            Standing::Ended => State::Ended(self.record.outcome.clone()),
        }
    }

    fn stop(&mut self, reason: Reason, grace: Duration) {
        match &self.standing {
            Standing::Queued => self.standing = Standing::Refused(reason),
            Standing::Running(events) => {
                let _ = events.send(Event::Stop(reason, grace));
            }
            Standing::Refused(_) | Standing::Ended => {}
        }
    }
}

struct Shared {
    to: File,
    phase: Phase,
    jobs: Vec<Entry>,
    /// The folder of the session.
    folder: Option<FileId>,
}

impl Shared {
    /// `ash` may be gone, which the end of the connection tells.
    fn reply(&mut self, reply: &Reply) {
        let _ = send(&mut self.to, reply);
    }

    fn stop_all(&mut self, reason: Reason, grace: Duration) {
        for job in &mut self.jobs {
            job.stop(reason, grace);
        }
    }

    /// Leaves the jobs that have not ended to themselves, under these names.
    fn detach(&mut self, names: Vec<String>) {
        self.phase = Phase::Detached;
        for (job, name) in self.jobs.iter_mut().zip(names) {
            if !matches!(job.standing, Standing::Ended) {
                job.record.job.name.get_or_insert(name);
                job.save();
            }
        }
        // By now, other calls can find them.
        let jobs = self.jobs.iter().map(Entry::state).collect();
        self.reply(&Reply::Detached { jobs });
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs all jobs and returns when they have ended.
fn serve(start: &Start, mut from: File, to: File, signals: PipeReader) {
    // Without a lock, `ash end` might not see that something starts.
    let (files, lock_of_session) = match enter_folder(start) {
        Some(entered) => entered,
        None => return refuse(start, to),
    };
    if start.is_alone && process::is_hung_up(&from) {
        // Whoever looks for the run after the death of its caller has to find it
        // at once, or never. See `embed::Host::runs`.
        return;
    }
    let entry = |(job, files): (&Job, Files)| Entry {
        standing: Standing::Queued,
        record: Record::new(job),
        files,
    };
    let mut jobs: Vec<Entry> = start.jobs.iter().zip(files).map(entry).collect();
    let workers = start.concurrency.clamp(1, start.jobs.len().max(1));
    for job in jobs.iter_mut().take(workers) {
        // They start right away, so this saves to write that later.
        job.record.outcome.status = Status::Running;
    }
    jobs.iter().for_each(Entry::save);
    drop(lock_of_session);
    let mut shared = Shared {
        to,
        phase: Phase::Attached,
        jobs,
        folder: start.folder,
    };
    if start.is_alone {
        // Before anything runs, so that an error over there means that nothing
        // has.
        shared.detach(Vec::new());
    }
    let shared = Mutex::new(shared);
    let next = AtomicUsize::new(0);
    let work = || {
        loop {
            let index = next.fetch_add(1, Ordering::SeqCst);
            match start.jobs.get(index) {
                Some(job) => run(index, job, start.fail_fast, &shared),
                None => return,
            }
        }
    };
    thread::scope(|scope| {
        scope.spawn(|| listen(&mut from, &shared));
        scope.spawn(|| listen_to_signals(signals, &shared));
        thread::scope(|scope| {
            for _ in 1..workers {
                scope.spawn(work);
            }
            work();
        });
        let mut shared = lock(&shared);
        if shared.phase == Phase::Attached {
            shared.phase = Phase::Finished;
            let outcomes = shared.jobs.iter().map(|job| job.record.outcome.clone());
            let outcomes = outcomes.collect();
            shared.reply(&Reply::Done { outcomes });
        }
        // The other threads wait for messages that may never come.
        std::process::exit(0);
    });
}

/// Takes the requests of `ash` until it closes the connection.
fn listen(from: &mut File, shared: &Mutex<Shared>) {
    loop {
        let request = receive(from);
        let mut shared = lock(shared);
        match request {
            Ok(Some(Request::Cancel)) => shared.stop_all(Reason::Cancel, GRACE),
            // If everything has just ended, the result is on its way, and that
            // is the answer.
            Ok(Some(Request::Detach { names })) if shared.phase == Phase::Attached => {
                shared.detach(names);
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                if shared.phase == Phase::Attached {
                    shared.stop_all(Reason::Cancel, GRACE);
                }
                return;
            }
        }
    }
}

/// Takes what other calls want, such as `ash stop`.
fn listen_to_signals(mut signals: PipeReader, shared: &Mutex<Shared>) {
    let mut signal = [0];
    while signals.read_exact(&mut signal).is_ok() {
        let mut shared = lock(shared);
        if i32::from(signal[0]) == STOP_ALL {
            shared.stop_all(Reason::Stop, STOP_GRACE);
            continue;
        }
        for job in &mut shared.jobs {
            let file = stop_file(&job.files.record);
            if let Ok(text) = std::fs::read_to_string(&file) {
                let grace = text.trim().parse().map(Duration::from_millis);
                job.stop(Reason::Stop, grace.unwrap_or(STOP_GRACE));
            }
        }
    }
}

enum Event {
    Exited {
        group: usize,
        member: usize,
        exit: Exit,
    },
    Capture(capture::Event),
    /// With the time until it is killed.
    Stop(Reason, Duration),
}

/// Runs one job, writes its record and keeps the result.
fn run(index: usize, job: &Job, fail_fast: bool, shared: &Mutex<Shared>) {
    let (sender, events) = mpsc::channel();
    let (refused, log) = {
        let mut shared = lock(shared);
        let entry = &mut shared.jobs[index];
        let refused = match entry.standing {
            Standing::Refused(reason) => Some(reason),
            _ => {
                entry.standing = Standing::Running(sender.clone());
                if entry.record.outcome.status != Status::Running {
                    entry.record.outcome.status = Status::Running;
                    entry.record.started_at = now_ms();
                    entry.save();
                }
                None
            }
        };
        (refused, entry.files.log.clone())
    };
    let outcome = match refused {
        Some(reason) => {
            let mut outcome = reason.outcome();
            if reason == Reason::Failure {
                outcome
                    .notes
                    .push(format!("not started, {BECAUSE_OF_FAILURE}"));
            }
            outcome
        }
        None => {
            let started_at = SystemTime::now();
            let mut outcome = execute(index, job, &log, shared, sender, events);
            let has_failed = outcome.exit_code != Some(0) || !outcome.masked_failures.is_empty();
            if outcome.status == Status::Exited && has_failed {
                // The next command may overwrite the files. Whatever goes wrong
                // here, the result of this one stands.
                let collect = AssertUnwindSafe(|| results::collect(&log, started_at));
                outcome
                    .notes
                    .extend(panic::catch_unwind(collect).ok().flatten());
            }
            outcome
        }
    };
    // One that somebody has stopped tells nothing about the others.
    let has_failed = !outcome.is_ok()
        && !matches!(
            outcome.status,
            Status::Stopped | Status::Interrupted | Status::Cancelled
        );
    let mut shared = lock(shared);
    if fail_fast && has_failed {
        let others = shared.jobs.iter_mut().enumerate();
        others.for_each(|(other, job)| {
            if other != index {
                job.stop(Reason::Failure, GRACE);
            }
        });
    }
    let entry = &mut shared.jobs[index];
    entry.record.outcome = outcome;
    entry.save();
    entry.standing = Standing::Ended;
}

fn execute(
    index: usize,
    job: &Job,
    log: &Path,
    shared: &Mutex<Shared>,
    sender: Sender<Event>,
    events: Receiver<Event>,
) -> Outcome {
    let start = Instant::now();
    let refused = |note: String| {
        let mut outcome = Outcome::new(Status::SpawnError, Some(exit::FAILURE));
        outcome.notes.push(note);
        outcome
    };
    let variables = match job.place.variables() {
        Ok(variables) => variables,
        Err(error) => return refused(error.message),
    };
    let capture = Capture::start(job.capture, log, job.log_limit, &sender, Event::Capture);
    let (writers, capture) = match capture {
        Ok(started) => started,
        Err(error) => {
            let log = job.log.shown();
            return refused(format!("cannot write the log {log}: {error}"));
        }
    };
    let mut run = Run {
        index,
        job,
        variables,
        shared,
        sender,
        events,
        groups: Vec::new(),
        exits: Vec::new(),
        running: 0,
        deadline: job
            .timeout_ms
            .map(|timeout| start + Duration::from_millis(timeout)),
        stop: None,
        is_output_open: true,
        notes: Vec::new(),
        masked: Vec::new(),
        left: Vec::new(),
        mark: lock(shared).folder.map(|id| process::mark_of(id, job.run)),
    };
    let last = run.steps(&writers);
    let duration = start.elapsed();
    drop(writers);
    let is_complete = run.stop.is_none();
    run.clean_up();
    run.notes.extend(capture.close());

    let mut outcome = match run.stop.map(|stop| stop.reason) {
        Some(reason) if !is_complete || reason == Reason::Full => reason.outcome(),
        _ => last.outcome(),
    };
    outcome.duration_ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    outcome.masked_failures = run.masked;
    if outcome.status == Status::Cancelled {
        run.notes.push(format!("ended, {BECAUSE_OF_FAILURE}"));
    }
    outcome.notes = run.notes;
    outcome.left = run.left;
    outcome
}

/// How a command has ended, or why it has not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Exit(Exit),
    /// With the exit code that a shell gives.
    NotStarted(i32),
}

impl End {
    fn code(self) -> i32 {
        match self {
            Self::Exit(Exit::Code(code)) | Self::NotStarted(code) => code,
            Self::Exit(Exit::Signal(signal)) => exit::SIGNAL_BASE + signal,
        }
    }

    fn outcome(self) -> Outcome {
        let (status, signal) = match self {
            Self::Exit(Exit::Code(_)) => (Status::Exited, None),
            Self::Exit(Exit::Signal(signal)) => {
                (Status::Signaled, Some(process::signal_name(signal)))
            }
            Self::NotStarted(_) => (Status::SpawnError, None),
        };
        Outcome {
            signal,
            ..Outcome::new(status, Some(self.code()))
        }
    }
}

const SUCCESS: End = End::Exit(Exit::Code(0));

/// The rightmost failure counts, as with `pipefail`. A command that was still
/// writing when its reader had enough has not failed.
fn end_of_pipeline(ends: &[End]) -> End {
    let last = ends.len() - 1;
    let failed = ends.iter().enumerate().rev().find(|(index, end)| {
        let was_cut_short =
            *index < last && matches!(end, End::Exit(exit) if process::was_broken_pipe(*exit));
        end.code() != 0 && !was_cut_short
    });
    failed.map_or(SUCCESS, |(_, end)| *end)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    Timeout,
    /// `ash` was told to end, or was killed.
    Cancel,
    /// Another call has asked for it.
    Stop,
    /// Another command of the same call has failed.
    Failure,
    /// The log has reached its limit.
    Full,
    /// The command has ended, but something it has started has not.
    Leftover,
}

impl Reason {
    /// The result of a command that was ended for this reason.
    fn outcome(self) -> Outcome {
        let (status, code) = match self {
            Self::Timeout => (Status::Timeout, Some(exit::TIMEOUT)),
            Self::Full => (Status::OutputLimit, Some(exit::FAILURE)),
            Self::Stop => (Status::Stopped, Some(exit::STOPPED)),
            Self::Failure => (Status::Cancelled, None),
            Self::Cancel | Self::Leftover => (Status::Interrupted, None),
        };
        Outcome::new(status, code)
    }
}

struct Stopping {
    reason: Reason,
    kill_at: Instant,
    is_killed: bool,
}

/// A job while it runs.
struct Run<'a> {
    index: usize,
    job: &'a Job,
    /// Of its directory and of the call.
    variables: Variables,
    shared: &'a Mutex<Shared>,
    sender: Sender<Event>,
    events: Receiver<Event>,
    /// One for each pipeline that has started.
    groups: Vec<Group>,
    exits: Vec<Vec<Option<Exit>>>,
    /// Processes that `ash` itself has started and that have not ended.
    running: usize,
    deadline: Option<Instant>,
    stop: Option<Stopping>,
    is_output_open: bool,
    notes: Vec<String>,
    masked: Vec<Masked>,
    left: Vec<Left>,
    /// Finds its processes again if they leave their group.
    mark: Option<String>,
}

impl Run<'_> {
    fn steps(&mut self, writers: &Writers) -> End {
        let mut last = SUCCESS;
        let mut failed = None;
        for step in &self.job.script.steps {
            let runs = match step.link {
                Link::Always => {
                    self.masked.extend(failed.take());
                    true
                }
                Link::IfOk => last.code() == 0,
                Link::IfFailed => last.code() != 0,
            };
            if !runs {
                continue;
            }
            last = self.pipeline(step, writers);
            if self.stop.is_some() {
                break;
            }
            failed = (last.code() != 0).then(|| Masked {
                command: step.source.clone(),
                exit_code: last.code(),
            });
        }
        last
    }

    fn pipeline(&mut self, step: &Step, writers: &Writers) -> End {
        let group = match Group::new() {
            Ok(group) => group,
            Err(error) => {
                self.notes.push(format!("cannot start a group: {error}"));
                return End::NotStarted(exit::NOT_EXECUTABLE);
            }
        };
        let index = self.groups.len();
        self.groups.push(group);
        self.exits.push(Vec::new());
        // The member of the group that a command became, or its end.
        let mut members: Vec<Result<usize, End>> = Vec::new();
        let mut input = None;
        for (position, command) in step.commands.iter().enumerate() {
            let is_last = position + 1 == step.commands.len();
            let from = match input.take() {
                Some(reader) => Input::Pipe(reader),
                None if position == 0 && self.job.takes_stdin => Input::Given,
                None => Input::Null,
            };
            let streams = || -> io::Result<_> {
                let (reader, out) = match is_last {
                    true => (None, writers.out.try_clone()?),
                    false => {
                        let (reader, writer) = process::pipe()?;
                        (Some(reader), writer)
                    }
                };
                let streams = Streams {
                    input: from,
                    out: Sink::Pipe(out),
                    err: Sink::Pipe(writers.err.try_clone()?),
                };
                Ok((streams, reader))
            };
            members.push(match streams() {
                Ok((streams, reader)) => {
                    input = reader;
                    self.start(index, command, streams)
                }
                Err(error) => {
                    self.notes
                        .push(format!("cannot connect a command: {error}"));
                    Err(End::NotStarted(exit::NOT_EXECUTABLE))
                }
            });
        }
        while self.exits[index].iter().any(Option::is_none) {
            if !self.wait(None) {
                break;
            }
        }
        let ends = members.into_iter().map(|member| match member {
            Ok(member) => End::Exit(self.exits[index][member].unwrap_or(Exit::Code(1))),
            Err(end) => end,
        });
        end_of_pipeline(&ends.collect::<Vec<_>>())
    }

    /// Starts a command as a member of a group.
    fn start(
        &mut self,
        group: usize,
        command: &Simple,
        mut streams: Streams,
    ) -> Result<usize, End> {
        self.redirect(&mut streams, &command.redirects)?;
        // A redirection can wait for long.
        while let Ok(event) = self.events.try_recv() {
            self.take(event);
        }
        if self.stop.is_some() {
            return Err(End::Exit(Exit::Code(1)));
        }
        let dir = self.job.place.dir.as_path();
        let mut env: Vec<(String, OsString)> = Vec::new();
        if cfg!(unix) {
            // As after `cd`: some programs ask it before they ask the system.
            env.push(("PWD".to_owned(), dir.into()));
        }
        // Nothing can set it to something else by accident.
        let mark = self.mark.iter();
        let of_place = self.variables.iter();
        env.extend(of_place.map(|(name, value)| (name.clone(), value.0.clone())));
        let given = command.env.iter();
        env.extend(given.map(|(name, value)| (name.clone(), value.0.clone())));
        for mark in mark {
            env.push((process::MARK.to_owned(), mark.into()));
            env.push((process::WITNESS.to_owned(), "1".into()));
        }
        let launch = |program: &Path, name: &OsStr, args: Args| -> io::Result<Launch> {
            Ok(Launch {
                program: program.to_owned(),
                name: name.to_owned(),
                args,
                env: env.clone(),
                dir: dir.to_owned(),
                stdin: streams.input.stdio()?,
                stdout: streams.out.stdio()?,
                stderr: streams.err.stdio()?,
            })
        };

        let to_shell = command.shell.as_ref().map(|text| shell(&text.0));
        let (program, name, args) = match to_shell {
            Some(shell) => shell,
            None => self.program(command)?,
        };
        let mut start = |launched: io::Result<Launch>| self.groups[group].spawn(launched?);
        let arguments = command.argv.iter().skip(1).map(|arg| arg.0.clone());
        let started = match start(launch(&program, &name, args)) {
            Err(error) if process::is_plain_script(&error) => {
                let args = [program.clone().into_os_string()];
                let args = Args::List(args.into_iter().chain(arguments).collect());
                start(launch(Path::new("/bin/sh"), OsStr::new("sh"), args))
            }
            started => started,
        };
        let waiter = match started {
            Ok(waiter) => waiter,
            Err(error) => {
                let name = name.to_string_lossy();
                self.notes.push(match dir.is_dir() {
                    true => format!("cannot run {name}: {error}"),
                    false => format!("cannot run {name}: the directory is gone"),
                });
                return Err(End::NotStarted(exit::NOT_EXECUTABLE));
            }
        };

        let member = self.exits[group].len();
        self.exits[group].push(None);
        self.running += 1;
        if member == 0
            && let Some(identity) = self.groups[group].identity()
        {
            let mut shared = lock(self.shared);
            let is_attached = shared.phase == Phase::Attached;
            let entry = &mut shared.jobs[self.index];
            entry.record.groups.push(identity);
            // Only others would read it, and those have to know the job.
            if !is_attached || entry.record.job.name.is_some() {
                entry.save();
            }
            if is_attached {
                shared.reply(&Reply::Started { group: identity });
            }
        }
        let events = self.sender.clone();
        thread::spawn(move || {
            let exit = waiter.wait();
            let _ = events.send(Event::Exited {
                group,
                member,
                exit,
            });
        });
        Ok(member)
    }

    fn program(&mut self, command: &Simple) -> Result<(PathBuf, OsString, Args), End> {
        let name = &command.argv[0].0;
        let variable = |wanted: &str| {
            // Names of variables have no case on Windows.
            let is_it = |name: &str| match cfg!(windows) {
                true => name.eq_ignore_ascii_case(wanted),
                false => name == wanted,
            };
            let of_place = self.variables.iter();
            let given = command.env.iter().map(|(name, value)| (name, value));
            let mut all = of_place.chain(given).filter(|(name, _)| is_it(name));
            let last = all.next_back();
            last.map_or_else(|| env::var_os(wanted), |(_, value)| Some(value.0.clone()))
        };
        let (path, extensions) = (variable("PATH"), variable("PATHEXT"));
        let dir = self.job.place.dir.as_path();
        let found = program::find(name, path.as_deref(), extensions.as_deref(), dir);
        let shown = name.to_string_lossy();
        let (note, code) = match found {
            Ok(program) => {
                let args = command.argv[1..].iter().map(|arg| arg.0.clone());
                return Ok((program, name.clone(), Args::List(args.collect())));
            }
            Err(Missing::NotFound) if program::has_folder(name) => {
                (format!("no such program: {shown}"), exit::NOT_FOUND)
            }
            Err(Missing::NotFound) => (format!("command not found: {shown}"), exit::NOT_FOUND),
            Err(Missing::NotExecutable(path)) => {
                let what = match path.is_dir() {
                    true => "a directory",
                    false => "not executable",
                };
                // Not where, if that comes from a variable whose value nobody
                // may see.
                let is_secret =
                    !program::has_folder(name) && variable("PATH") != env::var_os("PATH");
                let note = match is_secret {
                    true => format!("cannot run {shown}: what is found on PATH is {what}"),
                    false => format!("cannot run {shown}: {} is {what}", path.display()),
                };
                (note, exit::NOT_EXECUTABLE)
            }
        };
        self.notes.push(note);
        Err(End::NotStarted(code))
    }

    /// From left to right, as in a shell: `> f 2>&1` sends both streams to the
    /// file, and `2>&1 > f` only one.
    fn redirect(&mut self, streams: &mut Streams, redirects: &[Redirect]) -> Result<(), End> {
        for redirect in redirects {
            let result = match redirect {
                Redirect::Read(path) if is_stream(path, "stdin", "0") => Ok(()),
                Redirect::Read(path) => self
                    .open(path, OpenOptions::new().read(true))
                    .map(|file| streams.input = Input::File(file)),
                Redirect::Write {
                    streams: targets,
                    path,
                    append,
                } => {
                    let sink = if is_stream(path, "stdout", "1") {
                        streams.out.try_clone()
                    } else if is_stream(path, "stderr", "2") {
                        streams.err.try_clone()
                    } else {
                        let mut options = OpenOptions::new();
                        options.create(true);
                        match append {
                            true => options.append(true),
                            false => options.write(true).truncate(true),
                        };
                        self.open(path, &options).map(Sink::File)
                    };
                    sink.and_then(|sink| {
                        for target in targets {
                            *streams.get(*target) = sink.try_clone()?;
                        }
                        Ok(())
                    })
                }
                Redirect::Copy { stream, to } => {
                    let copy = streams.get(*to).try_clone();
                    copy.map(|copy| *streams.get(*stream) = copy)
                }
            };
            if let Err(error) = result {
                let path = match redirect {
                    Redirect::Read(path) | Redirect::Write { path, .. } => path.shown(),
                    Redirect::Copy { .. } => "a stream".into(),
                };
                self.notes.push(format!("cannot open {path}: {error}"));
                return Err(End::Exit(Exit::Code(1)));
            }
        }
        Ok(())
    }

    fn open(&mut self, path: &Text, options: &OpenOptions) -> io::Result<File> {
        let path = match path.as_path() == Path::new("/dev/null") {
            true => process::null_device().to_owned(),
            false => self.job.place.dir.as_path().join(path.as_path()),
        };
        if !process::is_named_pipe(&path) {
            return options.open(path);
        }
        // This waits for the other side, which may never come.
        let (sender, opened) = mpsc::channel();
        let options = options.clone();
        thread::spawn(move || sender.send(options.open(path)));
        loop {
            if let Ok(file) = opened.try_recv() {
                return file;
            }
            if self.stop.is_some() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.wait(Some(Instant::now() + POLL));
        }
    }

    // ----- Waiting and ending -----

    fn stop(&mut self, reason: Reason, grace: Duration) {
        if self.stop.is_some() {
            return;
        }
        for group in &mut self.groups {
            group.stop(Force::Ask);
        }
        self.stop = Some(Stopping {
            reason,
            kill_at: Instant::now() + grace,
            is_killed: false,
        });
    }

    /// Takes one event, or lets the time pass until `limit`. Returns false once
    /// even killing has not helped.
    fn wait(&mut self, limit: Option<Instant>) -> bool {
        let due = match &self.stop {
            None => self.deadline,
            Some(stop) if stop.is_killed => Some(stop.kill_at + LAST_WAIT),
            Some(stop) => Some(stop.kill_at),
        };
        let until = due.into_iter().chain(limit).min();
        match receive_until(&self.events, until) {
            Ok(event) => self.take(event),
            Err(_) if due.is_none_or(|due| Instant::now() < due) => {}
            Err(_) => match &mut self.stop {
                None => self.stop(Reason::Timeout, GRACE),
                Some(stop) if stop.is_killed => return false,
                Some(stop) => {
                    stop.is_killed = true;
                    for group in &mut self.groups {
                        group.stop(Force::Kill);
                    }
                }
            },
        }
        true
    }

    fn take(&mut self, event: Event) {
        match event {
            Event::Exited {
                group,
                member,
                exit,
            } => {
                self.exits[group][member] = Some(exit);
                self.running -= 1;
            }
            Event::Capture(capture::Event::Ended) => self.is_output_open = false,
            Event::Capture(capture::Event::Full) => self.stop(Reason::Full, GRACE),
            Event::Stop(reason, grace) => self.stop(reason, grace),
        }
    }

    /// Daemons and the like: they go on, but somebody has to know of them.
    fn find_detached(&mut self) {
        let Some(mark) = &self.mark else {
            return;
        };
        let own = Identity::own();
        let marked = process::marked(mark, Some(own));
        let marked = marked.into_iter().filter(|process| process.mark == *mark);
        let is_known = |group: u32| {
            let mut groups = self.groups.iter().filter_map(Group::identity);
            groups.any(|leader| leader.pid == group)
        };
        let mut left = detached(marked.collect(), own, is_known);
        // Some are only about to end.
        let until = Instant::now() + DRAIN;
        while !left.is_empty() && Instant::now() < until {
            thread::sleep(POLL);
            left = left.iter().map(Left::now).collect();
            left.retain(|left| !left.members.is_empty());
        }
        self.left.extend(left);
    }

    /// Waits for the output, and for everything that has to end.
    fn clean_up(&mut self) {
        self.deadline = None;
        let until = Instant::now() + LINGER;
        while self.is_output_open && self.stop.is_none() && Instant::now() < until {
            self.wait(Some(until));
        }
        if self.is_output_open && self.stop.is_none() {
            self.stop(Reason::Leftover, GRACE);
        }
        if self.stop.is_none() {
            self.groups.iter_mut().for_each(Group::reap);
            for group in &self.groups {
                if !ends_soon(group)
                    && let Some(leader) = group.identity()
                {
                    let members = process::to_end(leader.pid);
                    if !members.is_empty() {
                        self.left.push(Left {
                            group: leader.pid,
                            supervisor: Identity::own(),
                            members,
                            detached: None,
                        });
                    }
                }
            }
            self.find_detached();
            return;
        }

        let mut is_reaped = false;
        let mut all_gone_at = None;
        loop {
            if self.running == 0 {
                if !is_reaped {
                    self.groups.iter_mut().for_each(Group::reap);
                    is_reaped = true;
                }
                if !self.groups.iter().any(Group::has_to_end) {
                    let gone_at = *all_gone_at.get_or_insert_with(Instant::now);
                    if !self.is_output_open {
                        break;
                    }
                    if gone_at.elapsed() > DRAIN {
                        if !self.groups.iter().any(Group::is_alive) {
                            break;
                        }
                        // Only the output tells what is in the background, whatever
                        // wish it was started with.
                        let is_killed = self.stop.as_ref().is_some_and(|stop| stop.is_killed);
                        let force = if is_killed { Force::Kill } else { Force::Ask };
                        for group in &mut self.groups {
                            group.stop_all(force);
                        }
                        all_gone_at = None;
                    }
                }
            }
            let tick = is_reaped.then(|| Instant::now() + POLL);
            if !self.wait(tick) {
                break;
            }
        }
        let is_leftover = matches!(&self.stop, Some(stop) if stop.reason == Reason::Leftover);
        self.find_detached();
        if self.is_output_open && self.left.is_empty() {
            let note = "a process that has left its process group may still run";
            self.notes.push(note.to_owned());
        } else if is_leftover {
            let note = "ended processes that it had left behind and that still held its output";
            self.notes.push(note.to_owned());
        }
    }
}

/// Processes with a mark, by their group.
pub fn detached(
    marked: Vec<process::Marked>,
    supervisor: Identity,
    is_known: impl Fn(u32) -> bool,
) -> Vec<Left> {
    let mut left: Vec<Left> = Vec::new();
    for process::Marked {
        process,
        group,
        name,
        mark,
    } in marked
    {
        if is_known(group) {
            continue;
        }
        match left.iter_mut().find(|left| left.group == group) {
            Some(left) => left.members.push(process),
            None => left.push(Left {
                group,
                supervisor,
                members: vec![process],
                detached: Some(Detached { mark, name }),
            }),
        }
    }
    left
}

/// The last processes of a group may be about to end.
fn ends_soon(group: &Group) -> bool {
    let until = Instant::now() + DRAIN;
    while group.is_alive() {
        if Instant::now() > until {
            return false;
        }
        thread::sleep(POLL);
    }
    true
}

struct Streams {
    input: Input,
    out: Sink,
    err: Sink,
}

impl Streams {
    fn get(&mut self, stream: Stream) -> &mut Sink {
        match stream {
            Stream::Out => &mut self.out,
            Stream::Err => &mut self.err,
        }
    }
}

enum Input {
    Null,
    /// What `ash` itself reads.
    Given,
    Pipe(PipeReader),
    File(File),
}

impl Input {
    fn stdio(&self) -> io::Result<Stdio> {
        Ok(match self {
            Self::Null => Stdio::null(),
            Self::Given => process::stderr_as_stdin()?,
            Self::Pipe(pipe) => pipe.try_clone()?.into(),
            Self::File(file) => file.try_clone()?.into(),
        })
    }
}

enum Sink {
    Pipe(PipeWriter),
    File(File),
}

impl Sink {
    fn try_clone(&self) -> io::Result<Self> {
        Ok(match self {
            Self::Pipe(pipe) => Self::Pipe(pipe.try_clone()?),
            Self::File(file) => Self::File(file.try_clone()?),
        })
    }

    fn stdio(&self) -> io::Result<Stdio> {
        Ok(match self {
            Self::Pipe(pipe) => pipe.try_clone()?.into(),
            Self::File(file) => file.try_clone()?.into(),
        })
    }
}

/// `/dev/stderr` and the like mean the stream of the command. The supervisor
/// would open its own.
fn is_stream(path: &Text, name: &str, number: &str) -> bool {
    let path = path.shown();
    path.strip_prefix("/dev/") == Some(name) || path.strip_prefix("/dev/fd/") == Some(number)
}

#[cfg(unix)]
fn shell(text: &OsStr) -> (PathBuf, OsString, Args) {
    let args = vec!["-c".into(), text.to_owned()];
    ("/bin/sh".into(), "sh".into(), Args::List(args))
}

/// With /S, `cmd` removes the outer quotes and leaves the rest as it is.
#[cfg(windows)]
fn shell(text: &OsStr) -> (PathBuf, OsString, Args) {
    let program = env::var_os("ComSpec").unwrap_or_else(|| r"C:\Windows\System32\cmd.exe".into());
    let mut line = OsString::from("/D /S /C \"");
    line.push(text);
    line.push("\"");
    (program.into(), "cmd".into(), Args::Raw(line))
}
