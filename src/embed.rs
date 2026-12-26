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
//! - The log has everything that was printed, byte for byte. A command without a
//!   time limit only keeps the last 50 to 100 MB.
//! - Logs and records of runs that have ended go 7 days after their last change.
//!   [`Host::open`] starts a process for that, at most every 10 minutes.
//! - No variable `ASH_...` changes any of this.
//!
//! # What the caller has to see to
//!
//! - The folder has to be on a disk of this machine. In one that several machines
//!   share, each needs its own.
//! - Some systems end everything of a user who logs out, such as systemd with
//!   `KillUserProcesses=yes`. That also ends these commands.
//! - Values in [`Command::env`] and in the command itself are kept in the record,
//!   which only this user can read.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;

use crate::background;
use crate::capture::Mode;
use crate::client::Connection;
use crate::cmdline::Script;
use crate::config::{DEFAULT_JOB_TIMEOUT, LOG_LIMIT, Overrides, ROTATE_AT};
use crate::excerpt;
use crate::jobs::{self, Which};
use crate::output::Target;
use crate::protocol::{Job, LogLimit, Start};
use crate::record::Record;
use crate::session::{Id, Session};
use crate::targets::{Place, directory, whole_path};
use crate::text::Text;
use crate::voice::Voice;
use crate::{cleanup, supervisor};

pub use crate::model::{Error, ErrorCode};
pub use crate::protocol::Status;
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
            time_limit: Some(DEFAULT_JOB_TIMEOUT),
        }
    }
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
}

impl Run {
    fn of(record: &Record) -> Self {
        let now = record.now();
        Self {
            number: record.job.run,
            status: now.status,
            exit_code: now.exit_code,
            signal: now.signal,
            started_at_ms: record.started_at,
            duration_ms: now.duration_ms,
            time_limit_ms: record.job.timeout_ms,
            dir: record.job.place.dir.shown().into_owned(),
            command: record.job.script.source(),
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

/// The commands of one program on this machine. Several processes and threads
/// can have the same one open.
#[derive(Clone)]
pub struct Host {
    session: Session,
    voice: Voice,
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
        Ok(Self { session, voice })
    }

    /// Starts a command that needs this process no more.
    ///
    /// Once this returns, the run has its number and its record, and goes on
    /// whatever becomes of the caller. After an error, nothing runs. If the
    /// caller is killed meanwhile, the run is among [`Host::runs`], or nothing
    /// has started.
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
            ready: None,
            inherited: Vec::new(),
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
        self.session.load(number).ok_or_else(|| {
            let message = match self.session.latest() {
                Some(latest) => format!("there is no run {number}; the latest is {latest}"),
                None => format!("there is no run {number}, and no other"),
            };
            Error::new(ErrorCode::NotFound, message)
        })
    }

    /// Every run that has a record, the latest first.
    pub fn runs(&self) -> Vec<Run> {
        let records = self.session.records();
        records.map(|record| Run::of(&record)).collect()
    }

    /// Waits for the end of a run, or until the limit, and tells how it stands
    /// then. This may break off at any time and be called again.
    pub fn wait(&self, number: u64, limit: Option<Duration>) -> Result<Run, Error> {
        let records = vec![self.record(number)?];
        let records = background::wait(records, limit, &self.session)?;
        Ok(Run::of(&records[0]))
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
    /// rest. Of a command that still runs, the last lines.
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
            command: Some(record.job.script.source()),
            ..Target::new(&record.job, record.now())
        })
    }

    /// Some lines of a log, in at most `max_chars` characters, and how to read
    /// on. This answers hints such as `log 12:22-240` and `log 12 --tail 30`.
    pub fn lines(&self, number: u64, lines: Lines, max_chars: usize) -> Result<String, Error> {
        self.voice.speaks(|| {
            let (mut log, part) = self.part(number, lines)?;
            excerpt::text(&mut log, part, max_chars)
        })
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
