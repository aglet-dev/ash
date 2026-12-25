//! Jobs that go on without `ash`: to start them, to wait for them and to stop
//! them.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::capture::Mode;
use crate::cleanup::end_left;
use crate::client::{Connection, Input, Takes};
use crate::cmdline::Script;
use crate::config::{Overrides, ROTATE_AT};
use crate::fold::clean;
use crate::model::{Error, ErrorCode};
use crate::process::{self, STOP_SOME};
use crate::protocol::{Job, LogLimit, Start, Status};
use crate::record::{Record, stop_file};
use crate::session::{Id, Session};
use crate::supervisor::LAST_WAIT;
use crate::targets::Place;
use crate::text::ash;

/// A command that cannot work often ends at once. To see that is worth a moment.
const FIRST_LOOK: Duration = Duration::from_millis(300);
/// How often to look at the record of a job: often at first, and then less.
const POLL: [Duration; 2] = [Duration::from_millis(5), Duration::from_millis(50)];
/// Longer than a server on this machine takes to accept a connection.
const CONNECT: Duration = Duration::from_millis(200);

// ----- ash start -----

/// What tells that a job is ready.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    pub port: Option<u16>,
    /// A regular expression for a line of the output.
    pub pattern: Option<String>,
    pub timeout_ms: u64,
}

impl Ready {
    pub fn has_condition(&self) -> bool {
        self.port.is_some() || self.pattern.is_some()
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
    if let Some(port) = new.ready.port
        && accepts(port)
    {
        let message =
            format!("port {port} is already in use, so it could not tell when this is ready");
        return Err(Error::new(
            ErrorCode::Port,
            message + &user_of(port, session),
        ));
    }

    // Until the record is there, no other call can take the name.
    let lock = session.lock()?;
    let job = session.update_locked(|state| {
        let old = state.jobs.get(&new.name).and_then(|run| session.load(*run));
        if let Some(old) = old.filter(Record::is_open) {
            let message = format!(
                "{} still runs\nto stop it: {}",
                old.title(),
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
        })
    })?;
    let start = Start {
        jobs: vec![job.clone()],
        folder: session.folder_id(),
        is_locked: true,
        concurrency: 1,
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

/// Which job of this session has the port, if one of them was started for it.
fn user_of(port: u16, session: &Session) -> String {
    let is_user = |record: &Record| {
        let ready = record.job.ready.as_ref();
        ready.is_some_and(|ready| ready.port == Some(port)) && record.is_open()
    };
    match running(session).into_iter().find(is_user) {
        Some(record) => format!(
            "\nit is that of {}; to stop it: {}",
            record.title(),
            ash(&format!("stop {}", record.job.run))
        ),
        None => String::new(),
    }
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
}

impl Watch {
    fn new(ready: Ready) -> Result<Self, Error> {
        let pattern = ready.pattern.as_deref().map(Regex::new).transpose();
        let pattern = pattern.map_err(|error| {
            Error::usage(format!("--wait-pattern is no regular expression: {error}"))
        })?;
        Ok(Self {
            has_matched: pattern.is_none(),
            ready,
            pattern,
            read: 0,
            line: Vec::new(),
        })
    }

    /// Waits until the job is ready, or has ended, or for as long as it was told.
    pub fn begin(mut self, job: &Job) -> Result<Started, Error> {
        let load = || {
            let record = Record::load(job.record.as_path());
            record.ok_or_else(|| Error::io("the record of the job is gone, as after 'ash end'"))
        };
        let started_at = Instant::now();
        let beginning = self.wait(job.log.as_path(), || Ok(load()?.is_open()))?;
        Ok(Started {
            record: load()?,
            beginning,
            waited: started_at.elapsed(),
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
        self.has_matched && self.ready.port.is_none_or(accepts)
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
    let hosts = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ];
    let mut hosts = hosts.into_iter();
    hosts.any(|host| TcpStream::connect_timeout(&SocketAddr::new(host, port), CONNECT).is_ok())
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
    let records = session.runs().into_iter();
    let records = records.filter_map(|run| session.load(run));
    records.filter(Record::is_open).collect()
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
                let message = "the session has ended meanwhile, and with it everything in it";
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
    let stop = |record: Record| {
        let left = record.left();
        end_left(&record, grace);
        let was_running = record.is_open();
        Ok(Stopped {
            record: match was_running {
                true => stop_one(record, grace, session)?,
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
