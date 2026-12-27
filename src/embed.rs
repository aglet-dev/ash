//! `ash` inside another program: commands that go on by themselves, whatever
//! becomes of the program that has started them.
//!
//! This module is the whole interface. A program calls [`init`] first of all,
//! opens a [`Host`] with a folder of its own, and starts commands there. Any
//! later process of the same user can open the same folder, and find, read, wait
//! for and stop them.
//!
//! ```no_run
//! use std::path::Path;
//! use std::time::Duration;
//!
//! use ash::embed::{self, Command, Host};
//!
//! fn main() -> Result<(), embed::Error> {
//!     // Before anything else, also before the arguments are looked at.
//!     embed::init();
//!
//!     let state = Path::new("/home/me/.local/state/arc");
//!     let host = Host::open(state, "arc", |hint| {
//!         format!("arc {} linux#{}{}", hint.verb, hint.run, hint.rest)
//!     })?;
//!     let mut command = Command::line(Path::new("/repo/api"), "cargo test");
//!     command.time_limit = Some(Duration::from_secs(600));
//!     let run = host.start(command)?;
//!     // From here on, this process may end or be killed.
//!     let run = host.wait(run.number, Some(Duration::from_secs(15)))?;
//!     print!("{}", host.text(run.number, 8000)?);
//!     Ok(())
//! }
//! ```
//!
//! # What holds
//!
//! - A command belongs to a small process of its own, which is this program,
//!   started once more. It has its own session of the system and no stream of the
//!   caller. The end of a connection, a signal to the caller or its death do not
//!   reach it.
//! - It ends by itself, at its time limit, once it has printed 1 GB, or by
//!   [`Host::stop`]. Nothing else in `ash` ends it, however long nobody asks.
//! - Numbers rise from 1 and never come twice, as long as the folder stays.
//! - The log has everything that was printed, byte for byte, also what the texts
//!   show as `***`. A command without a
//!   time limit only keeps the last 50 to 100 MB.
//! - Logs and records of runs that have ended go 7 days after their last change.
//!   [`Host::open`] starts a process for that, at most every 10 minutes.
//! - No variable `ASH_...` changes any of this.
//!
//! # Several versions
//!
//! An older and a newer version of the program can use the same folder at the same
//! time, from the first one that is released with this. Each can ask about what
//! the other has started, and stop it. If a newer one ever has to write something
//! that would mislead an older one, that says so with [`ErrorCode::Session`] and
//! leaves it alone.
//!
//! # What the caller has to see to
//!
//! - The folder has to be on a disk of this machine. In one that several machines
//!   share, each needs its own.
//! - Some systems end everything of a user who logs out, such as systemd with
//!   `KillUserProcesses=yes`. That also ends these commands.
//! - Values in [`Command::env`] and in the command itself are kept in the record,
//!   which only this user can read. Secrets belong into [`Command::env_files`].

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;

use crate::background::{self, Beginning, Watch};
use crate::capture::Mode;
use crate::client::Connection;
use crate::cmdline::Script;
use crate::config::{DEFAULT_JOB_TIMEOUT, LOG_LIMIT, Overrides, ROTATE_AT};
use crate::env_file;
use crate::excerpt;
use crate::fold::Body;
use crate::jobs::{self, Which};
use crate::output::{RUNNING_LINES, Target, silent_ms};
use crate::protocol::{Job, LogLimit, Start};
use crate::record::Record;
use crate::secrets::Secrets;
use crate::session::{Id, Session};
use crate::targets::{Place, directory, whole_path};
use crate::text::Text;
use crate::voice::{self, Voice};
use crate::{cleanup, supervisor};

pub use crate::model::{Error, ErrorCode};
pub use crate::protocol::{Masked, Status};
pub use crate::voice::Hint;

/// Below the folder of the caller, so that nothing else there is touched.
const FOLDER: &str = "jobs";
const SESSION: &str = "main";

static IS_READY: AtomicBool = AtomicBool::new(false);

/// To be called first in `main`, before threads, output and the arguments.
///
/// `ash` starts the program again, with a hidden command as the first argument,
/// to look after commands and to delete old logs. In such a process, this does
/// that work and never returns. Otherwise it does nothing.
pub fn init() {
    let command = std::env::args_os().nth(1);
    let result = match command.as_ref().and_then(|command| command.to_str()) {
        Some(supervisor::COMMAND) => supervisor::main(),
        Some(cleanup::COMMAND) => cleanup::main(),
        _ => {
            IS_READY.store(true, Ordering::Relaxed);
            return;
        }
    };
    std::process::exit(i32::from(result.is_err()));
}

/// A command to start.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Command {
    form: Form,
    /// Where it runs. A relative path counts from the current directory.
    pub dir: PathBuf,
    /// Stands for the directory in texts, as in `[api] #12`. Without one, it is
    /// the last part of its path.
    pub label: Option<String>,
    /// On top of the variables of this process.
    pub env: Vec<(String, OsString)>,
    /// Files with variables, in the forms that `ash run --env-file` takes. They
    /// are read when the command starts, and [`Command::env`] wins over them. The
    /// record only has their paths, and every text of a [`Host`] shows `***` in
    /// place of their values, except short and common ones such as a port.
    pub env_files: Vec<PathBuf>,
    /// Anything that the caller wants to find again in [`Run::tag`], such as the
    /// ID of a request. It is in the record before the command starts, and
    /// nowhere else: no text shows it, and the command does not get it.
    pub tag: Option<String>,
    /// What tells that it is ready, for [`Host::wait_until_ready`].
    pub ready: Option<Ready>,
    /// After so much time, it is ended with everything that it has started. 30
    /// minutes unless this is changed. `None` is for a service.
    pub time_limit: Option<Duration>,
}

impl Command {
    /// A program with its arguments, which get to it as they are.
    pub fn program(dir: &Path, words: &[OsString]) -> Self {
        Self::new(dir, Form::Program(words.to_vec()))
    }

    /// A command line as `ash run 'LINE'` takes it: pipes, `&&`, `||`, `;` and
    /// redirections, but no variables and patterns. With anything else in it,
    /// [`Host::start`] returns [`ErrorCode::UnsupportedSyntax`].
    pub fn line(dir: &Path, line: &str) -> Self {
        Self::new(dir, Form::Line(line.to_owned()))
    }

    /// A text for `/bin/sh -c`.
    pub fn shell(dir: &Path, text: &str) -> Self {
        Self::new(dir, Form::Shell(text.to_owned()))
    }

    fn new(dir: &Path, form: Form) -> Self {
        Self {
            form,
            dir: dir.to_owned(),
            label: None,
            env: Vec::new(),
            env_files: Vec::new(),
            tag: None,
            ready: None,
            time_limit: Some(DEFAULT_JOB_TIMEOUT),
        }
    }
}

/// When a command counts as ready: as soon as all of these hold that are given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ready {
    /// Something accepts connections on this port of the machine.
    pub port: Option<u16>,
    /// This address on the machine answers with 2xx or 3xx, such as
    /// `http://127.0.0.1:3000/health`.
    pub http: Option<String>,
    /// A line of the output matches this regular expression.
    pub pattern: Option<String>,
}

impl Ready {
    fn checked(self) -> Result<background::Ready, Error> {
        let url = |text: String| {
            let url = text.parse();
            url.map_err(|problem| Error::usage(format!("'{text}': {problem}")))
        };
        let ready = background::Ready {
            port: self.port,
            http: self.http.map(url).transpose()?,
            pattern: self.pattern,
            timeout_ms: 0,
        };
        if !ready.has_condition() {
            return Err(Error::usage("nothing is said about when it is ready"));
        }
        // Finds out whether the expression is one.
        Watch::new(ready.clone())?;
        Ok(ready)
    }
}

/// What has come of [`Host::wait_until_ready`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Readiness {
    pub state: ReadyState,
    pub run: Run,
    pub waited_ms: u64,
    /// What [`Ready::http`] has answered last, in words, if that was not enough.
    pub last_answer: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadyState {
    Ready,
    /// It runs, but is not ready yet.
    NotReady,
    /// It has ended, whatever it was before.
    Ended,
}

#[derive(Debug, Clone)]
enum Form {
    Program(Vec<OsString>),
    Line(String),
    Shell(String),
}

impl Form {
    fn script(self) -> Result<Script, Error> {
        match self {
            Self::Program(words) => {
                let words: Vec<Text> = words.into_iter().map(Text).collect();
                let script = Script::from_argv(&words);
                script.ok_or_else(|| Error::usage("there is no command to run"))
            }
            Self::Line(line) => Script::parse(&line)
                .map_err(|problem| Error::new(ErrorCode::UnsupportedSyntax, problem.to_string())),
            Self::Shell(text) => Ok(Script::from_shell(&Text(text.into()))),
        }
    }
}

/// How a run stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Run {
    pub number: u64,
    /// [`Status::Running`] or how it has ended. [`Status::Lost`] if its
    /// supervisor was killed or the machine has gone down, so that nobody knows.
    pub status: Status,
    /// That of the command, or 124 at the time limit, 126 and 127 if it could not
    /// start, and 143 after [`Host::stop`]. `None` while it runs, and if nobody
    /// knows.
    pub exit_code: Option<i32>,
    /// Such as `SIGKILL`, if that has ended it.
    pub signal: Option<String>,
    /// In milliseconds since 1970.
    pub started_at_ms: u64,
    /// Until its end, or until now.
    pub duration_ms: u64,
    pub time_limit_ms: Option<u64>,
    /// The whole path of the directory.
    pub dir: String,
    pub command: String,
    /// [`Command::tag`]
    pub tag: Option<String>,
    /// The process of the command while it runs. `None` for a moment at the start.
    pub pid: Option<u32>,
    /// How long it has printed nothing, while it runs.
    pub silent_ms: Option<u64>,
}

impl Run {
    fn of(record: &Record) -> Self {
        let now = record.now();
        let is_running = now.status == Status::Running;
        Self {
            number: record.job.run,
            status: now.status,
            exit_code: now.exit_code,
            signal: now.signal,
            started_at_ms: record.started_at,
            duration_ms: now.duration_ms,
            time_limit_ms: record.job.timeout_ms,
            dir: record.job.place.dir.shown().into_owned(),
            command: Secrets::of(&record.job.place)
                .hide(&record.job.script.source())
                .into_owned(),
            tag: record.job.tag.clone(),
            pid: record.pid(),
            silent_ms: silent_ms(record.job.log.as_path()).filter(|_| is_running),
        }
    }

    pub fn is_running(&self) -> bool {
        self.status.is_open()
    }

    /// Whether it has ended with 0.
    pub fn is_ok(&self) -> bool {
        self.status == Status::Exited && self.exit_code == Some(0)
    }
}

/// Which lines of a log to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lines {
    /// The first and the last one, counted from 1. Without a last one, all that
    /// follow: whoever goes on with the line that a text names reads each once.
    Range(usize, Option<usize>),
    /// So many at the end.
    Last(usize),
}

/// What a run has printed, and what is left out of that.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct Printed {
    pub run: Run,
    /// Only what the command has printed, with marks where something is missing.
    pub output: String,
    /// Whether anything is.
    pub truncated: bool,
    /// How to read that, as a [`Hint`] is written.
    pub more: Option<String>,
    pub omitted_lines: usize,
    /// The lines that are shown, if some were asked for or the command runs.
    pub start: Option<usize>,
    pub end: Option<usize>,
    /// Those that have an end, as long as the command runs.
    pub total_lines: usize,
    /// The first line that is still there, after the log of a service has begun
    /// anew.
    pub first_line: usize,
    /// Where [`Lines::Range`] goes on with a command that still runs, and what
    /// that line has so far, such as a question.
    pub next_line: Option<usize>,
    pub unfinished: Option<String>,
    pub error_lines: usize,
    pub error_lines_shown: usize,
    /// Tests that the log names as failed, and those that `output` does not name.
    pub failed_tests: usize,
    pub failed_tests_unlisted: usize,
    /// Reasons from result files that `output` does not have as a whole.
    pub reasons_left_out: usize,
    /// Failures that a `;` has hidden from the exit code.
    pub masked_failures: Vec<Masked>,
    /// What went wrong apart from the output, such as a missing program.
    pub notes: Vec<String>,
}

/// The commands of one program on this machine. Several processes and threads
/// can have the same one open.
#[derive(Clone)]
pub struct Host {
    session: Session,
    voice: Voice,
    has_commands: bool,
}

impl Host {
    /// Opens the folder `jobs` in `state_dir`, and creates both if necessary.
    /// Only this user can read it.
    ///
    /// `name` stands in every line that is not from a command, as in `[arc]`: at
    /// most 16 letters, digits, `.`, `_` or `-`. `write` makes a command from a
    /// [`Hint`], such as `arc log linux#12:22-240`. The program has to understand
    /// what it prints there: [`Hint::rest`] is as `ash` has it.
    pub fn open(
        state_dir: &Path,
        name: &str,
        write: impl Fn(&Hint<'_>) -> String + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if !IS_READY.load(Ordering::Relaxed) {
            // Its supervisors would run the program as if somebody had called it.
            return Err(Error::usage("ash::embed::init was not called in main"));
        }
        let voice = Voice::new(name, write);
        let voice = voice.ok_or_else(|| Error::usage(format!("'{name}' cannot be a name")))?;
        let failed = |error: io::Error| {
            let message = format!("cannot use {}: {error}", state_dir.display());
            Error::new(ErrorCode::Session, message)
        };
        std::fs::create_dir_all(state_dir).map_err(failed)?;
        let root = whole_path(state_dir).map_err(failed)?.join(FOLDER);
        let never = Some(Duration::ZERO);
        let session = voice.speaks(|| Session::open_in(root, SESSION.to_owned(), never))?;
        Ok(Self {
            session,
            voice,
            has_commands: true,
        })
    }

    /// Leaves the line `[arc] Command: ...` out of [`Host::text`] and
    /// [`Host::lines`], for a program that says that itself.
    pub fn without_commands(mut self) -> Self {
        self.has_commands = false;
        self
    }

    /// Starts a command that needs this process no more.
    ///
    /// Once this returns, the run has its number and its record, and goes on
    /// whatever becomes of the caller. After an error, nothing runs. If the
    /// caller is killed meanwhile, the run is among [`Host::runs`] at once, or
    /// nothing has started and nothing will.
    ///
    /// A program that is missing is no error here but the result of the run. The
    /// command has no input.
    pub fn start(&self, command: Command) -> Result<Run, Error> {
        self.voice.speaks(|| self.start_in_voice(command))
    }

    fn start_in_voice(&self, command: Command) -> Result<Run, Error> {
        let session = &self.session;
        let script = command.form.script()?;
        let current = std::env::current_dir().unwrap_or_default();
        let mut place = Place::new(directory(&command.dir, &current)?);
        if let Some(label) = command.label {
            place.label = label;
        }
        for (name, value) in command.env {
            if name.is_empty() || name.contains(['=', '\0']) {
                let message = format!("'{name}' cannot be the name of a variable");
                return Err(Error::usage(message));
            }
            place.own_env.vars.insert(name, Text(value));
        }
        place.own_env.files = env_file::paths(command.env_files, &current);
        jobs::check_variables([&place])?;
        let ready = command.ready.map(Ready::checked).transpose()?;
        if let Some(ready) = &ready {
            background::check_ports(ready, session)?;
        }
        let take =
            |state: &mut crate::session::State| Ok((state.take_numbers(1), session.folder_id()));
        let (run, folder) = session.update(take)?;
        let job = Job {
            run,
            call: run,
            name: None,
            place,
            script,
            options: Overrides::default(),
            timeout_ms: command.time_limit.map(|limit| limit.as_millis() as u64),
            capture: Mode::Merged,
            takes_stdin: false,
            log: session.log(run).into(),
            record: session.record(run).into(),
            log_limit: match command.time_limit {
                Some(_) => LogLimit::End(LOG_LIMIT),
                None => LogLimit::Rotate(ROTATE_AT),
            },
            ready,
            tag: command.tag,
            inherited: Vec::new(),
            caller: None,
        };
        let start = Start {
            jobs: vec![job],
            folder,
            is_locked: false,
            concurrency: 1,
            fail_fast: false,
            is_alone: true,
            name: Some(self.voice.name().to_owned()),
        };
        Connection::start_alone(start)?;
        self.run(run)
    }

    /// How a run stands now.
    pub fn run(&self, number: u64) -> Result<Run, Error> {
        Ok(Run::of(&self.record(number)?))
    }

    fn record(&self, number: u64) -> Result<Record, Error> {
        let record = self.voice.speaks(|| self.session.known(number))?;
        record.ok_or_else(|| {
            let message = match self.session.latest() {
                Some(latest) => format!("there is no run {number}; the latest is {latest}"),
                None => format!("there is no run {number}, and no other"),
            };
            Error::new(ErrorCode::NotFound, message)
        })
    }

    /// Every run that has a record, the latest first. If the process that wanted
    /// to start one is dead by now, that run is here or never will be.
    ///
    /// Fails rather than leave one out that only a newer version can read.
    pub fn runs(&self) -> Result<Vec<Run>, Error> {
        let session = &self.session;
        self.voice.speaks(|| {
            // A supervisor looks whether that process is alive and writes the
            // record under this lock. Without a folder, nobody has got that far.
            let _lock = session.exists().then(|| session.lock()).transpose()?;
            let records = session.runs().into_iter();
            let records = records.filter_map(|run| session.known(run).transpose());
            records.map(|record| Ok(Run::of(&record?))).collect()
        })
    }

    /// Waits for the end of a run, or until the limit, and tells how it stands
    /// then. This may break off at any time and be called again.
    pub fn wait(&self, number: u64, limit: Option<Duration>) -> Result<Run, Error> {
        let records = vec![self.record(number)?];
        let records = background::wait(records, limit, &self.session)?;
        Ok(Run::of(&records[0]))
    }

    /// Waits until a run is ready, as its [`Command::ready`] says, or has ended, or
    /// until the limit. Any later process can do so too. That a port was free was
    /// looked at before the start, which fails with [`ErrorCode::Port`] otherwise.
    ///
    /// A pattern is looked for in the whole log. That of a service that has printed
    /// more than 50 MB since may not have the line any more.
    pub fn wait_until_ready(
        &self,
        number: u64,
        limit: Option<Duration>,
    ) -> Result<Readiness, Error> {
        self.voice.speaks(|| {
            let job = self.record(number)?.job;
            let ready = job.ready.clone().ok_or_else(|| {
                let message = format!("nothing was said about when run {number} is ready");
                Error::usage(message)
            })?;
            // There, zero stands for no limit.
            let millis = |limit: Duration| (limit.as_millis() as u64).max(1);
            let watch = Watch::new(background::Ready {
                timeout_ms: limit.map_or(0, millis),
                ..ready
            })?;
            let begun = watch.begin(&job)?;
            Ok(Readiness {
                state: match begun.beginning {
                    Beginning::Runs => ReadyState::Ready,
                    Beginning::NotReady => ReadyState::NotReady,
                    Beginning::Ended => ReadyState::Ended,
                },
                run: Run::of(&begun.record),
                waited_ms: begun.waited.as_millis() as u64,
                last_answer: begun.last_answer,
            })
        })
    }

    /// Asks a command to end, with everything that it has started, and kills it
    /// after `grace`. Of a run that has ended, this ends what it has left behind.
    pub fn stop(&self, number: u64, grace: Duration) -> Result<Run, Error> {
        let records = vec![self.record(number)?];
        let stopped = self
            .voice
            .speaks(|| background::stop(records, grace, &self.session))?;
        Ok(Run::of(&stopped[0].record))
    }

    /// What a run has printed, in at most `max_chars` characters: a header with
    /// the result, the errors with what stands around them, and how to see the
    /// rest. Of a command that still runs, the last lines. If it only runs `ard`
    /// or `aed`, the output is shown as it is, as much of it as fits.
    pub fn text(&self, number: u64, max_chars: usize) -> Result<String, Error> {
        self.voice.speaks(|| {
            let target = self.target(number)?;
            let text = target.render(max_chars);
            text.map_err(|error| jobs::cannot_read(&target, &error))
        })
    }

    fn target(&self, number: u64) -> Result<Target, Error> {
        let record = self.record(number)?;
        Ok(Target {
            command: self.has_commands.then(|| record.job.script.source()),
            ..Target::new(&record.job, record.now())
        })
    }

    /// Some lines of a log, in at most `max_chars` characters, and how to read
    /// on. This answers hints such as `log 12:22-240` and `log 12 --tail 30`.
    pub fn lines(&self, number: u64, lines: Lines, max_chars: usize) -> Result<String, Error> {
        self.voice.speaks(|| {
            let (mut log, part) = self.part(number, lines)?;
            log.target.command = log.target.command.take().filter(|_| self.has_commands);
            excerpt::text(&mut log, part, max_chars)
        })
    }

    /// The same as [`Host::text`], or [`Host::lines`] with some lines, for a program:
    /// the output in at most `max_chars` characters, and everything else apart.
    pub fn printed(
        &self,
        number: u64,
        lines: Option<Lines>,
        max_chars: usize,
    ) -> Result<Printed, Error> {
        self.voice.speaks(|| {
            let is_whole = lines.is_none();
            // Of a command that still runs, the last lines are the result.
            let last = Lines::Last(RUNNING_LINES);
            let (mut log, part) = self.part(number, lines.unwrap_or(last))?;
            let (target, extent) = (&log.target, &log.extent);
            let is_open = target.is_open();
            let shown = (part.lines.0.max(extent.first), part.lines.1);
            let body = match is_whole && !is_open {
                true => Ok(target.body(max_chars, |_| 0)),
                false if is_whole => target.last_lines(&mut log.files, max_chars, extent),
                false => {
                    let body = target.lines(&mut log.files, shown, part.keep, max_chars);
                    body.map(|body| Body {
                        total_lines: part.total,
                        ..body
                    })
                }
            };
            let body = body.map_err(|error| jobs::cannot_read(target, &error))?;
            let rest = match (body.gap(), body.cut_line) {
                _ if !body.is_truncated => None,
                (Some((start, _)), _) if part.goes_on => Some(format!(":{start}-")),
                (Some((start, end)), _) => Some(format!(":{start}-{end}")),
                (None, Some(line)) => Some(format!(":{line} --raw")),
                (None, None) => Some(" --raw".to_owned()),
            };
            let range = match is_whole {
                true => None,
                false => Some(excerpt::shown_lines(&body, shown)),
            };
            let range = range.filter(|(start, end)| start <= end);
            let record = self.record(number)?;
            Ok(Printed {
                run: Run {
                    // As they were before the log was read
                    status: target.outcome.status,
                    exit_code: target.outcome.exit_code,
                    signal: target.outcome.signal.clone(),
                    duration_ms: target.outcome.duration_ms,
                    ..Run::of(&record)
                },
                truncated: body.is_truncated,
                more: rest.map(|rest| voice::command("log", number, &rest)),
                omitted_lines: body.omitted_lines(),
                start: range.map(|(start, _)| start),
                end: range.map(|(_, end)| end),
                total_lines: body.total_lines,
                first_line: extent.first,
                next_line: is_open.then_some(extent.last + 1),
                unfinished: extent.unfinished.clone().filter(|_| is_open),
                error_lines: body.error_lines,
                error_lines_shown: body.error_lines_shown,
                failed_tests: body.failed_tests,
                failed_tests_unlisted: body.unlisted,
                reasons_left_out: body.reasons_left_out,
                masked_failures: target.outcome.masked_failures.clone(),
                notes: target.notes_in_json(&body),
                output: body.text,
            })
        })
    }

    /// How many lines a log has so far. This reads the whole of it.
    pub fn count_lines(&self, number: u64) -> Result<usize, Error> {
        self.voice
            .speaks(|| Ok(self.part(number, Lines::Last(1))?.1.total))
    }

    fn part(&self, number: u64, lines: Lines) -> Result<(jobs::Log, jobs::Part), Error> {
        self.record(number)?;
        let (range, tail) = match lines {
            Lines::Range(start, end) => (Some((start, end.unwrap_or(usize::MAX))), None),
            Lines::Last(count) => (None, Some(count)),
        };
        if range.is_some_and(|(start, end)| start == 0 || start > end) || tail == Some(0) {
            return Err(Error::usage("these are no lines"));
        }
        let which = Which {
            run: Some(Id::Number(number)),
            lines: range,
        };
        let log = jobs::log(&self.session, &which, tail)?;
        let part = log.part.expect("lines were asked for");
        Ok((log, part))
    }

    /// Writes a log as the command has printed it, or some of its lines. This
    /// answers hints such as `log 12 --raw`. Returns how many bytes that were.
    pub fn raw(
        &self,
        number: u64,
        lines: Option<Lines>,
        to: &mut impl Write,
    ) -> Result<u64, Error> {
        self.voice.speaks(|| {
            let (log, lines) = match lines {
                Some(lines) => {
                    let (log, part) = self.part(number, lines)?;
                    (log, part.lines)
                }
                None => (self.part(number, Lines::Last(1))?.0, (1, usize::MAX)),
            };
            let mut problem = None;
            let written = excerpt::raw(log.files, &log.target.secrets, lines, |bytes| {
                if problem.is_none() {
                    problem = to.write_all(bytes).err();
                }
            });
            let written = written.map_err(|error| jobs::cannot_read(&log.target, &error))?;
            match problem {
                Some(error) => Err(Error::io(format!("cannot write the log: {error}"))),
                None => Ok(written),
            }
        })
    }
}
