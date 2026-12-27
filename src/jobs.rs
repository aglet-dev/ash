//! `ash run` and `ash log`, apart from the command line and what is printed.

use std::io;
use std::path::PathBuf;
use std::time::Instant;

use crate::capture::{Mode, older_log};
use crate::client::{Connection, Leave, Takes, own_input};
use crate::cmdline::Script;
use crate::config::{self, Config, Overrides};
use crate::fold::{self, Extent, Keep};
use crate::model::{Error, ErrorCode};
use crate::output::{RUNNING_LINES, Target};
use crate::process::{self, FileId};
use crate::protocol::{Job, LogLimit, Outcome, Start, State, Status};
use crate::record::Record;
use crate::secrets::Secrets;
use crate::session::{self, Id, Session};
use crate::targets::Place;

pub struct Run {
    pub places: Vec<Place>,
    pub script: Script,
    pub takes_stdin: bool,
    pub capture: Mode,
    /// The limits that were given on the command line.
    pub options: Overrides,
    /// When `ash` was called, from which the time counts until it leaves.
    pub called_at: Instant,
}

/// What came of `ash run`.
pub struct Call {
    pub targets: Vec<Target>,
    /// The signal that told `ash` to stop.
    pub signal: Option<i32>,
    /// The folder of the session when it has begun.
    pub folder: Option<FileId>,
}

impl Call {
    /// Whether the session was deleted since the last look. The files that have
    /// the names of the logs then may belong to other runs.
    pub fn has_lost_logs(&mut self, session: &Session) -> bool {
        if session.folder_id() == self.folder {
            return false;
        }
        let with_log = |target: &&mut Target| !target.log.as_os_str().is_empty();
        let mut has_lost = false;
        for target in self.targets.iter_mut().filter(with_log) {
            target.log = PathBuf::new();
            let note = "the session was deleted meanwhile, and the output with it";
            target.outcome.notes.push(note.to_owned());
            has_lost = true;
        }
        has_lost
    }
}

/// Runs commands until they have ended, or until it is time to leave them.
pub fn run(
    run: Run,
    session: &Session,
    state: &session::State,
    config: &Config,
) -> Result<Call, Error> {
    let twins: Vec<_> = run
        .places
        .iter()
        .map(|place| twin(place, &run.script, state, session))
        .collect();
    let leave_at = config.detach_after.map(|time| run.called_at + time);
    let input = run.takes_stdin.then(own_input).transpose();
    let input =
        input.map_err(|error| Error::io(format!("cannot read the input of ash: {error}")))?;
    let takes = Takes {
        input,
        signals: true,
        copy: true,
    };
    let started = start(run, session, config, takes)?;
    let mut call = started.finish(session, leave_at)?;
    process::stop_watching(&process::STOP_SIGNALS);
    for (target, twin) in call.targets.iter_mut().zip(twins) {
        target.outcome.notes.extend(twin);
    }
    Ok(call)
}

/// Commands that have been started, and that end with this process.
pub struct Started {
    pub connection: Connection,
    pub jobs: Vec<Job>,
    /// The folder of the session when they were started.
    folder: Option<FileId>,
    /// What each of them got from files that may have changed since.
    secrets: Vec<Secrets>,
}

/// Looks into every file with variables before anything runs.
pub fn check_variables<'a>(places: impl IntoIterator<Item = &'a Place>) -> Result<(), Error> {
    for place in places {
        place.variables()?;
    }
    Ok(())
}

/// Gives each command a number and starts them.
pub fn start(run: Run, session: &Session, config: &Config, takes: Takes) -> Result<Started, Error> {
    check_variables(&run.places)?;
    let secrets = run.places.iter().map(Secrets::of).collect();
    let count = run.places.len() as u64;
    let take = |state: &mut session::State| Ok((state.take_numbers(count), session.folder_id()));
    let (first, folder) = session.update(take)?;
    let job = |(number, place): (u64, Place)| Job {
        run: number,
        call: first,
        name: None,
        place,
        script: run.script.clone(),
        options: run.options.clone(),
        timeout_ms: config.timeout.map(|timeout| timeout.as_millis() as u64),
        capture: run.capture,
        takes_stdin: run.takes_stdin,
        log: session.log(number).into(),
        record: session.record(number).into(),
        log_limit: LogLimit::End(config::LOG_LIMIT),
        ready: None,
        tag: None,
        inherited: Vec::new(),
        caller: session.caller.clone(),
    };
    let jobs: Vec<Job> = (first..).zip(run.places).map(job).collect();
    let start = Start {
        jobs: jobs.clone(),
        folder,
        is_locked: false,
        concurrency: config.concurrency,
        fail_fast: config.fail_fast,
        is_alone: false,
        name: None,
    };
    let connection = Connection::open(start, takes)?;
    Ok(Started {
        connection,
        jobs,
        folder,
        secrets,
    })
}

impl Started {
    /// Waits for the end of all, or leaves them to the background at that time.
    pub fn finish(self, session: &Session, leave_at: Option<Instant>) -> Result<Call, Error> {
        let Self {
            connection,
            jobs,
            folder,
            secrets,
        } = self;
        let mut names = Vec::new();
        let mut name_jobs = || {
            let name = |state: &mut session::State| {
                let has_ended = jobs.iter().any(|job| job.run < state.first_run);
                if has_ended || session.folder_id() != folder {
                    return Err(Error::new(ErrorCode::Session, "the session has ended"));
                }
                let names = jobs.iter().map(|job| state.name_job(job));
                Ok(names.collect::<Vec<_>>())
            };
            // Without a name, a job still has its number.
            names = session.update(name).unwrap_or_default();
            names.clone()
        };
        let finished = connection.finish(leave_at.map(|at| Leave {
            at,
            names: &mut name_jobs,
        }));
        let is_over = |state: &State| matches!(state, State::Ended(_));
        let unused = names.iter().zip(&finished.states);
        let unused = unused.filter(|(_, state)| is_over(state));
        let unused: Vec<&String> = unused.map(|(name, _)| name).collect();
        if !unused.is_empty() {
            session.update(|state| {
                state.jobs.retain(|name, _| !unused.contains(&name));
                Ok(())
            })?;
        }
        let mut targets = Vec::new();
        for (index, (job, state)) in jobs.iter().zip(finished.states).enumerate() {
            let status = match state {
                State::Ended(outcome) => {
                    targets.push(Target::new(job, outcome));
                    continue;
                }
                State::Running => Status::Detached,
                State::Queued => Status::Queued,
            };
            let record = Record::load(job.record.as_path());
            let outcome = record.map(|record| record.now());
            let mut outcome = outcome.unwrap_or_else(|| Outcome::new(status, None));
            // It may have ended meanwhile, but what counts is what this call saw.
            (outcome.status, outcome.exit_code) = (status, None);
            targets.push(Target {
                job: names.get(index).cloned(),
                ..Target::new(job, outcome)
            });
        }
        for (target, secrets) in targets.iter_mut().zip(&secrets) {
            target.secrets = std::mem::take(&mut target.secrets).and(secrets);
        }
        let mut call = Call {
            targets,
            signal: finished.signal,
            folder,
        };
        call.has_lost_logs(session);
        Ok(call)
    }
}

/// Says so if the same command already runs there in the background.
fn twin(
    place: &Place,
    script: &Script,
    state: &session::State,
    session: &Session,
) -> Option<String> {
    // Names stay after the end of their jobs, so only the latest are looked at.
    let mut runs: Vec<u64> = state.jobs.values().copied().collect();
    runs.sort_unstable_by(|a, b| b.cmp(a));
    let records = runs
        .into_iter()
        .take(20)
        .filter_map(|run| session.load(run));
    let is_same = |record: &Record| {
        record.job.place.dir == place.dir && record.job.script == *script && record.is_open()
    };
    let twin = records.into_iter().find(is_same)?;
    let title = twin.title();
    Some(format!(
        "the same command already runs there in the background as {title}"
    ))
}

// ----- ash log -----

/// `12`, `api-srv`, `12:22-240`, `:22-240` or nothing, which is the latest run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Which {
    pub run: Option<Id>,
    /// First and last line. The end can be left open.
    pub lines: Option<(usize, usize)>,
}

impl Which {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (run, lines) = match text.split_once(':') {
            Some((run, lines)) => (run, Some(lines)),
            None => (text, None),
        };
        let run = match run {
            "" if lines.is_some() => None,
            run => Some(Id::parse(run)?),
        };
        let range = |lines: &str| {
            let (start, end) = lines.split_once('-').unwrap_or((lines, lines));
            let start: usize = start.parse().ok()?;
            let end = match end {
                "" => usize::MAX,
                end => end.parse().ok()?,
            };
            (start > 0 && start <= end).then_some((start, end))
        };
        let lines = match lines {
            None => None,
            Some(lines) => Some(
                range(lines)
                    .ok_or_else(|| format!("'{lines}' is not a range of lines, such as 22-240"))?,
            ),
        };
        Ok(Self { run, lines })
    }
}

/// A run, and the part of its log to show.
pub struct Log {
    pub target: Target,
    /// `None` for the whole log, folded.
    pub part: Option<Part>,
    pub extent: Extent,
    /// The files of the log, which can begin anew at any moment.
    pub files: Vec<crate::capture::Part>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    /// Empty if nothing has come since the last look.
    pub lines: (usize, usize),
    pub keep: Keep,
    pub total: usize,
    /// Whether it was asked for all that follows, whatever that is by then.
    pub goes_on: bool,
}

pub fn log(session: &Session, which: &Which, tail: Option<usize>) -> Result<Log, Error> {
    let record = session.find(which.run.as_ref())?;
    let status = record.now().status;
    let mut target = Target {
        command: Some(record.job.script.source()),
        ..Target::new(&record.job, record.now())
    };
    let older = older_log(&target.log);
    if older.exists() {
        let note = format!("what came before is in {}", older.display());
        target.outcome.notes.push(note);
    }
    let run = target.run;
    let not_found = |message: String| Error::new(ErrorCode::NotFound, message);
    let tail = tail.or(status.is_open().then_some(RUNNING_LINES));
    // The log has everything if the record had the end before.
    let (files, extent) = target
        .extent()
        .map_err(|error| cannot_read(&target, &error))?;
    let part = match (which.lines, tail) {
        (None, None) => None,
        (lines, tail) => {
            // Nobody knows yet what the last line will be.
            let total = match status.is_open() {
                true => extent.last,
                false => extent.total(),
            };
            let goes_on = lines.is_some_and(|(_, end)| end == usize::MAX);
            let (lines, keep) = match (lines, tail) {
                (Some((start, _)), _) if goes_on && start == total + 1 => {
                    ((start, total), Keep::Start)
                }
                (Some((start, _)), _) if start > total => {
                    let lines = fold::plural(total, "line");
                    return Err(not_found(format!("the log of run {run} has only {lines}")));
                }
                (Some((start, end)), _) => ((start, end.min(total)), Keep::Start),
                (None, tail) => {
                    let start = total.saturating_sub(tail.unwrap_or(total)) + 1;
                    ((start.max(extent.first), total), Keep::End)
                }
            };
            Some(Part {
                lines,
                keep,
                total,
                goes_on,
            })
        }
    };
    Ok(Log {
        target,
        part,
        extent,
        files,
    })
}

pub fn cannot_read(target: &Target, error: &io::Error) -> Error {
    let log = target.log.display();
    Error::io(format!("cannot read the log {log}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_and_its_lines() {
        let which = |run: Option<u64>, lines| {
            let run = run.map(Id::Number);
            Ok(Which { run, lines })
        };
        let named = Which {
            run: Some(Id::Name("api-srv".to_owned())),
            lines: Some((3, 4)),
        };
        assert_eq!(Which::parse("api-srv:3-4"), Ok(named));
        for (text, expected) in [
            ("12", which(Some(12), None)),
            ("#12", which(Some(12), None)),
            ("12:22-240", which(Some(12), Some((22, 240)))),
            (":22-240", which(None, Some((22, 240)))),
            ("12:5", which(Some(12), Some((5, 5)))),
            ("12:5-", which(Some(12), Some((5, usize::MAX)))),
        ] {
            assert_eq!(Which::parse(text), expected, "{text}");
        }
        for text in [
            "", "Api", "a b", "12:", "12:0-3", "12:9-3", "12:a", "12:-5", "-1",
        ] {
            assert!(Which::parse(text).is_err(), "{text}");
        }
    }
}
