//! Jobs that go on without `ash`: to start them, to wait for them and to stop
//! them.

use std::env;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::capture::Mode;
use crate::cleanup::{end_groups, end_left};
use crate::client::{Connection, Input, Takes};
use crate::cmdline::Script;
use crate::config::{Overrides, ROTATE_AT};
use crate::fold::clean;
use crate::http::{self, Url};
use crate::jobs::check_variables;
use crate::model::{Error, ErrorCode};
use crate::process::{self, STOP_SOME};
use crate::protocol::{Job, LogLimit, Start, Status};
use crate::record::{Record, stop_file};
use crate::session::{Id, Session};
use crate::supervisor::{LAST_WAIT, STOP_GRACE};
use crate::targets::{Place, directory};
use crate::text::ash;
use crate::voice::{self, command};

/// A command that cannot work often ends at once. To see that is worth a moment.
const FIRST_LOOK: Duration = Duration::from_millis(300);
/// How often to look at the record of a job: often at first, and then less.
const POLL: [Duration; 2] = [Duration::from_millis(5), Duration::from_millis(50)];
/// Until an address is asked again that has not answered well.
const ASK_AGAIN: Duration = Duration::from_millis(100);
/// Until it is asked once more although the last question has no answer.
const ASK_BESIDES: Duration = Duration::from_secs(5);
/// What a port may take to become free after its job has ended.
const FREE_PORT: Duration = Duration::from_secs(5);

// ----- ash start -----

/// What tells that a job is ready.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    pub port: Option<u16>,
    /// A regular expression for a line of the output.
    pub pattern: Option<String>,
    /// An address that has to answer with 2xx or 3xx.
    #[serde(default)]
    pub http: Option<Url>,
    /// Zero stands for no limit.
    pub timeout_ms: u64,
}

impl Ready {
    pub fn has_condition(&self) -> bool {
        self.port.is_some() || self.pattern.is_some() || self.http.is_some()
    }

    /// Those that nobody else may have.
    fn ports(&self) -> impl Iterator<Item = u16> {
        let of_url = self.http.as_ref().map(|url| url.port);
        self.port.into_iter().chain(of_url)
    }
}

pub struct NewJob {
    pub name: String,
    pub place: Place,
    pub script: Script,
    pub ready: Ready,
    /// What it reads.
    pub input: Option<Input>,
}

/// How a new job stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Beginning {
    /// It runs, and is ready if that was asked for.
    Runs,
    /// It has ended before it was ready, or right away.
    Ended,
    /// It runs, but the time to wait for it is over.
    NotReady,
}

pub struct Started {
    pub record: Record,
    pub beginning: Beginning,
    pub waited: Duration,
    /// What an address has answered if that was not enough.
    pub last_answer: Option<String>,
}

/// Starts a job that goes on until it ends by itself or is stopped, and waits
/// until it is ready.
pub fn start(new: NewJob, session: &Session) -> Result<Started, Error> {
    let launched = launch(new, session, true)?;
    launched.connection.leave(&launched.job);
    launched.watch.begin(&launched.job)
}

/// A job that has just been started. As long as the connection is there, it
/// ends with this process.
pub struct Launched {
    pub connection: Connection,
    pub job: Job,
    pub watch: Watch,
}

/// `copy` as in `Takes`
pub fn launch(new: NewJob, session: &Session, copy: bool) -> Result<Launched, Error> {
    let watch = Watch::new(new.ready.clone())?;
    check_variables([&new.place])?;
    check_ports(&new.ready, session)?;

    // Until the record is there, no other call can take the name.
    let lock = session.lock()?;
    let job = session.update_locked(|state| {
        let old = state.jobs.get(&new.name).and_then(|run| session.load(*run));
        if let Some(old) = old.filter(Record::is_open) {
            let message = format!(
                "{} still runs\nto start it anew: {}\nto stop it: {}",
                old.title(),
                ash(&format!("restart {}", new.name)),
                ash(&format!("stop {}", new.name))
            );
            return Err(Error::new(ErrorCode::Running, message));
        }
        let run = state.take_numbers(1);
        state.jobs.insert(new.name.clone(), run);
        Ok(Job {
            run,
            call: run,
            name: Some(new.name.clone()),
            place: new.place,
            script: new.script,
            options: Overrides::default(),
            timeout_ms: None,
            capture: Mode::Merged,
            takes_stdin: new.input.is_some(),
            log: session.log(run).into(),
            record: session.record(run).into(),
            log_limit: LogLimit::Rotate(ROTATE_AT),
            ready: Some(new.ready),
            tag: None,
            inherited: inherited(),
            caller: session.caller.clone(),
        })
    })?;
    let start = Start {
        jobs: vec![job.clone()],
        folder: session.folder_id(),
        is_locked: true,
        concurrency: 1,
        fail_fast: false,
        is_alone: false,
        name: None,
    };
    let mut connection = Connection::open(
        start,
        Takes {
            input: new.input,
            copy,
            signals: false,
        },
    )?;
    connection.wait_for_record(job.record.as_path());
    drop(lock);
    Ok(Launched {
        connection,
        job,
        watch,
    })
}

/// A port that another program has would tell nothing about a new one.
pub fn check_ports(ready: &Ready, session: &Session) -> Result<(), Error> {
    let Some(port) = ready.ports().find(|port| accepts(*port)) else {
        return Ok(());
    };
    let message = format!("port {port} is already in use, so it could not tell when this is ready");
    Err(Error::new(
        ErrorCode::Port,
        message + &user_of(port, session),
    ))
}

/// Which job of this session has the port, if one of them was started for it.
fn user_of(port: u16, session: &Session) -> String {
    let is_user = |record: &Record| {
        let ready = record.job.ready.as_ref();
        ready.is_some_and(|ready| ready.ports().any(|other| other == port)) && record.is_open()
    };
    match running(session).into_iter().find(is_user) {
        Some(record) => format!(
            "\nit is that of {}; to stop it: {}",
            record.title(),
            command("stop", record.job.run, "")
        ),
        None => String::new(),
    }
}

/// What a server has done so far.
enum Answer {
    Accepted,
    Status(u16),
}

/// Looks whether a job is ready.
pub struct Watch {
    ready: Ready,
    pattern: Option<Regex>,
    /// Whether a line has matched.
    has_matched: bool,
    /// Bytes of the log that were read, and what came after the last line break.
    read: u64,
    line: Vec<u8>,
    /// Whether the address has accepted a question, and has answered as it should.
    has_listened: bool,
    has_answered: bool,
    /// Questions that are under way, and when the next one may follow.
    questions: Vec<Receiver<Result<Answer, String>>>,
    ask_at: Instant,
    last_answer: Option<String>,
    deadline: Option<Instant>,
}

impl Watch {
    pub fn new(ready: Ready) -> Result<Self, Error> {
        let pattern = ready.pattern.as_deref().map(Regex::new).transpose();
        let pattern = pattern.map_err(|error| {
            let what = voice::either("--wait-pattern", "the pattern");
            Error::usage(format!("{what} is no regular expression: {error}"))
        })?;
        Ok(Self {
            has_matched: pattern.is_none(),
            has_answered: ready.http.is_none(),
            ready,
            pattern,
            read: 0,
            line: Vec::new(),
            has_listened: false,
            questions: Vec::new(),
            ask_at: Instant::now(),
            last_answer: None,
            deadline: None,
        })
    }

    /// Waits until the job is ready, or has ended, or for as long as it was told.
    pub fn begin(mut self, job: &Job) -> Result<Started, Error> {
        let load = || {
            let record = Record::load(job.record.as_path());
            record.ok_or_else(|| {
                Error::io(voice::either(
                    "the record of the job is gone, as after 'ash end --delete-logs'",
                    "the record of the run is gone",
                ))
            })
        };
        let started_at = Instant::now();
        let limit = Duration::from_millis(self.ready.timeout_ms);
        self.deadline = (!limit.is_zero()).then(|| started_at + limit);
        let beginning = self.wait(job.log.as_path(), || Ok(load()?.is_open()))?;
        let mut record = load()?;
        if beginning == Beginning::Runs && self.ready.has_condition() {
            // Its process can be ready before the record has it, which takes some
            // milliseconds on a slow disk.
            let mut pause = Pause::default();
            while record.pid().is_none() && record.is_open() && pause.start.elapsed() < FIRST_LOOK {
                pause.take();
                record = load()?;
            }
        }
        Ok(Started {
            record,
            beginning,
            waited: started_at.elapsed(),
            last_answer: self.last_answer.filter(|_| !self.has_answered),
        })
    }

    fn wait(
        &mut self,
        log: &Path,
        is_open: impl Fn() -> Result<bool, Error>,
    ) -> Result<Beginning, Error> {
        let has_condition = self.ready.has_condition();
        let limit = match has_condition {
            true => Duration::from_millis(self.ready.timeout_ms),
            false => FIRST_LOOK,
        };
        let mut pause = Pause::default();
        loop {
            if !is_open()? {
                return Ok(Beginning::Ended);
            }
            if has_condition && self.is_ready(log) {
                return Ok(Beginning::Runs);
            }
            if !limit.is_zero() && pause.start.elapsed() >= limit {
                return Ok(match has_condition {
                    true => Beginning::NotReady,
                    false => Beginning::Runs,
                });
            }
            pause.take();
        }
    }

    fn is_ready(&mut self, log: &Path) -> bool {
        self.has_matched = self.has_matched || self.read_on(log);
        self.has_matched && self.ready.port.is_none_or(accepts) && self.is_answered()
    }

    /// Whether the address has answered well by now. A server that is slow to
    /// answer does not keep this from looking after the job.
    fn is_answered(&mut self) -> bool {
        let Some(url) = self.ready.http.as_ref().filter(|_| !self.has_answered) else {
            return true;
        };
        let (mut has_answered, mut has_listened, mut last) = (false, false, None);
        self.questions.retain(|question| match question.try_recv() {
            Ok(Ok(Answer::Accepted)) => {
                has_listened = true;
                true
            }
            Ok(Ok(Answer::Status(200..400))) => {
                has_answered = true;
                false
            }
            Ok(Ok(Answer::Status(status))) => {
                last = Some(format!("{url} has answered with {status}"));
                false
            }
            Ok(Err(problem)) => {
                last = Some(format!("{url} {problem}"));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => false,
        });
        self.has_answered = has_answered;
        if has_listened && !std::mem::replace(&mut self.has_listened, true) {
            self.last_answer = Some(format!("{url} has not answered"));
        }
        if let Some(last) = last {
            self.last_answer = Some(last);
            self.ask_at = self.ask_at.min(Instant::now() + ASK_AGAIN);
        }
        if !has_answered && Instant::now() >= self.ask_at {
            let (sender, question) = mpsc::channel();
            let (asked, deadline) = (url.clone(), self.deadline);
            thread::spawn(move || {
                let accepted = || drop(sender.send(Ok(Answer::Accepted)));
                let status = asked.ask(deadline, accepted);
                let _ = sender.send(status.map(Answer::Status));
            });
            if self.questions.is_empty() && self.last_answer.is_none() {
                self.last_answer = Some(format!("{url} has not answered"));
            }
            self.questions.push(question);
            self.ask_at = Instant::now() + ASK_BESIDES;
        }
        has_answered
    }

    /// Whether one of the lines matches that were written since the last time.
    fn read_on(&mut self, log: &Path) -> bool {
        let Some(pattern) = &self.pattern else {
            return true;
        };
        let mut bytes = Vec::new();
        // What cannot be read now may be there the next time.
        let _ = fs::File::open(log).and_then(|mut file| {
            if file.metadata()?.len() < self.read {
                // It has begun anew.
                self.read = 0;
                self.line.clear();
            }
            file.seek(SeekFrom::Start(self.read))?;
            file.read_to_end(&mut bytes)
        });
        self.read += bytes.len() as u64;
        self.line.append(&mut bytes);
        let text = String::from_utf8_lossy(&self.line);
        // The last one may have no end yet, such as a question.
        let mut lines = text.split(['\n', '\r']);
        let is_match = lines.any(|line| pattern.is_match(&clean(line.into())));
        let end = self.line.iter().rposition(|byte| *byte == b'\n');
        self.line.drain(..end.map_or(0, |end| end + 1));
        is_match
    }
}

/// Whether somebody on this machine listens on the port.
fn accepts(port: u16) -> bool {
    http::connect(&http::LOCAL, port).is_some()
}

/// Time between two looks, which grows.
struct Pause {
    start: Instant,
    next: Duration,
}

impl Default for Pause {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            next: POLL[0],
        }
    }
}

impl Pause {
    fn take(&mut self) {
        thread::sleep(self.next);
        self.next = (self.next * 5 / 4).min(POLL[1]);
    }
}

// ----- ash restart -----

pub struct Restarted {
    pub stopped: Stopped,
    pub started: Started,
    /// Variables that whoever had started the job had, and that are not there
    /// now. Their values are not kept, so nobody else can tell.
    pub missing: Vec<String>,
}

/// Names of the variables that a job gets from its caller, without those that a
/// shell sets by itself.
fn inherited() -> Vec<String> {
    let names = env::vars_os().filter_map(|(name, _)| name.into_string().ok());
    let is_own = |name: &String| {
        matches!(
            &**name,
            "_" | "PWD" | "OLDPWD" | "SHLVL" | crate::process::MARK | crate::process::WITNESS
        )
    };
    let mut names: Vec<String> = names.filter(|name| !is_own(name)).collect();
    names.sort_unstable();
    names
}

/// Stops a job and starts it again as it was: the same command in the same
/// directory, with the same variables and conditions.
pub fn restart(record: Record, session: &Session) -> Result<Restarted, Error> {
    let title = record.title();
    let job = &record.job;
    let Some(name) = job.name.clone() else {
        let message = format!(
            "{title} did not run in the background\nto run it again: {}",
            ash(&format!("again {}", job.run))
        );
        return Err(Error::usage(message));
    };
    // Everything that can be wrong is looked for while the old one still runs.
    if job.takes_stdin {
        let message = format!("{title} has read an input, which is not kept");
        return Err(Error::usage(message));
    }
    // After the end of the session, no job has the name.
    let latest = session.state()?.jobs.get(&name).copied();
    let latest = latest.and_then(|run| session.load(run));
    if let Some(latest) = latest.filter(|latest| latest.job.run != job.run && latest.is_open()) {
        let message = format!(
            "{name} is now #{}\nto restart that one: {}",
            latest.job.run,
            ash(&format!("restart {name}"))
        );
        return Err(Error::usage(message));
    }
    directory(job.place.dir.as_path(), Path::new("/"))?;
    let variables = job.place.variables()?;
    let is_missing =
        |name: &String| env::var_os(name).is_none() && !variables.contains_key(&**name);
    let missing = job.inherited.iter().filter(|name| is_missing(name));
    let missing = missing.cloned().collect();
    let new = NewJob {
        name,
        place: job.place.clone(),
        script: job.script.clone(),
        ready: job.ready.clone().unwrap_or_default(),
        input: None,
    };

    let stopped = stop(vec![record], STOP_GRACE, session)?.remove(0);
    let gone = |error: Error| {
        if error.code == ErrorCode::Running {
            let message = format!(
                "another call has started it in the meantime: {}",
                error.message
            );
            return Error::new(error.code, message);
        }
        let message = format!(
            "{title} is stopped, and nothing runs in its place: {}",
            error.message
        );
        Error::new(error.code, message)
    };
    let mut pause = Pause::default();
    while let Some(port) = new.ready.ports().find(|port| accepts(*port)) {
        if pause.start.elapsed() > FREE_PORT {
            let message = format!("port {port} is still in use by another process");
            return Err(gone(Error::new(ErrorCode::Port, message)));
        }
        pause.take();
    }
    let started = start(new, session).map_err(gone)?;
    Ok(Restarted {
        stopped,
        started,
        missing,
    })
}

// ----- ash wait -----

/// Finds runs by their numbers and names. Each counts once, and an unknown one
/// stops everything.
pub fn find(ids: &[Id], session: &Session) -> Result<Vec<Record>, Error> {
    let mut records: Vec<Record> = Vec::new();
    for id in ids {
        let record = session.find(Some(id))?;
        if records.iter().all(|other| other.job.run != record.job.run) {
            records.push(record);
        }
    }
    Ok(records)
}

/// Every run that has not ended, the latest first.
pub fn running(session: &Session) -> Vec<Record> {
    session.records().filter(Record::is_open).collect()
}

/// Waits until all have ended, or until the limit, and returns how they stand.
pub fn wait(
    mut records: Vec<Record>,
    limit: Option<Duration>,
    session: &Session,
) -> Result<Vec<Record>, Error> {
    let mut pause = Pause::default();
    loop {
        for record in records.iter_mut().filter(|record| record.is_open()) {
            // The same number can stand for a run of a new session.
            let now = session.load(record.job.run);
            let now = now.filter(|now| now.supervisor == record.supervisor);
            *record = now.ok_or_else(|| {
                let message = "the session was deleted meanwhile, and with it everything in it";
                Error::new(ErrorCode::Session, message)
            })?;
        }
        let is_over = limit.is_some_and(|limit| pause.start.elapsed() >= limit);
        if is_over || !records.iter().any(Record::is_open) {
            return Ok(records);
        }
        pause.take();
    }
}

// ----- ash stop -----

/// What has come of a run that somebody wanted to stop.
pub struct Stopped {
    pub record: Record,
    pub was_running: bool,
    /// Processes that were left after its command had ended.
    pub left: usize,
}

/// Asks the commands to end, and kills them after `grace`.
pub fn stop(
    records: Vec<Record>,
    grace: Duration,
    session: &Session,
) -> Result<Vec<Stopped>, Error> {
    let strays = session.strays(&records);
    let stop = |record: Record| {
        let strays = strays.iter().filter(|(run, _)| *run == record.job.run);
        let mut left = record.left();
        left.extend(strays.map(|(_, left)| left.clone()));
        end_groups(left.iter(), grace);
        let was_running = record.is_open();
        Ok(Stopped {
            record: match was_running {
                true => {
                    let record = stop_one(record, grace, session)?;
                    // Such as a daemon that stands in a group of its own
                    end_left(&record, grace);
                    record
                }
                false => record,
            },
            was_running,
            left: left.iter().map(|left| left.members.len()).sum(),
        })
    };
    thread::scope(|scope| {
        let threads: Vec<_> = records
            .into_iter()
            .map(|record| scope.spawn(|| stop(record)))
            .collect();
        let results = threads.into_iter().map(|thread| thread.join());
        results
            .map(|result| result.expect("it does not panic"))
            .collect()
    })
}

fn stop_one(record: Record, grace: Duration, session: &Session) -> Result<Record, Error> {
    let title = record.title();
    let file = stop_file(record.job.record.as_path());
    let failed = |error| Error::io(format!("cannot stop {title}: {error}"));
    fs::write(&file, grace.as_millis().to_string()).map_err(failed)?;
    process::signal(record.supervisor, STOP_SOME);
    let limit = grace + LAST_WAIT + LAST_WAIT;
    let mut stopped = wait(vec![record], Some(limit), session)?.remove(0);
    let _ = fs::remove_file(&file);
    if stopped.is_open() {
        // The supervisor hangs, so nobody would ever take note of the end.
        process::kill(stopped.supervisor);
        process::end_groups(&stopped.groups, Duration::ZERO);
        stopped.outcome.status = Status::Lost;
    }
    Ok(stopped)
}
