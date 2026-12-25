//! `ash run` and `ash log`, apart from the command line and what is printed.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::capture::Mode;
use crate::client;
use crate::cmdline::Script;
use crate::config::{self, Config};
use crate::fold::{self, Keep};
use crate::model::{Error, ErrorCode};
use crate::output::Target;
use crate::protocol::{Job, Outcome, Start, Status};
use crate::session::{Session, now_ms};

/// Lines shown of a command that still runs.
const RUNNING_LINES: usize = 20;

/// The path without links and without `..`, in the form that other programs
/// understand.
pub fn whole_path(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    Ok(if cfg!(windows) { plain(path) } else { path })
}

/// Windows returns `\\?\C:\x`, which many programs do not take.
fn plain(path: PathBuf) -> PathBuf {
    let plain = path.to_str().and_then(|text| {
        let rest = text.strip_prefix(r"\\?\")?;
        match rest.strip_prefix(r"UNC\") {
            Some(share) => Some(format!(r"\\{share}")),
            // Longer paths only work in the other form.
            None => {
                (rest.len() < 260 && rest.as_bytes().get(1) == Some(&b':')).then(|| rest.to_owned())
            }
        }
    });
    plain.map_or(path, PathBuf::from)
}

/// A directory to run in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub label: String,
    pub dir: PathBuf,
}

/// Checks every directory before anything runs. Two that are the same count
/// once.
pub fn places(dirs: &[PathBuf], current: &Path) -> Result<Vec<Place>, Error> {
    let mut places: Vec<Place> = Vec::new();
    let mut problems = Vec::new();
    for given in dirs {
        let path = current.join(given);
        let given = given.display();
        let dir = match whole_path(&path) {
            Ok(dir) if dir.is_dir() => dir,
            Ok(_) => {
                problems.push(format!("not a directory: {given}"));
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                problems.push(format!("no such directory: {given}"));
                continue;
            }
            Err(error) => {
                problems.push(format!("cannot use the directory {given}: {error}"));
                continue;
            }
        };
        if places.iter().all(|place| place.dir != dir) {
            let label = dir.file_name().unwrap_or(dir.as_os_str());
            let label = label.to_string_lossy().into_owned();
            places.push(Place { label, dir });
        }
    }
    match &problems[..] {
        [] => Ok(places),
        [problem] => Err(Error::new(ErrorCode::Directory, problem)),
        problems => {
            let problems = problems.join("\n");
            Err(Error::new(ErrorCode::Directory, problems))
        }
    }
}

pub struct Run {
    pub places: Vec<Place>,
    pub script: Script,
    pub takes_stdin: bool,
}

/// What came of `ash run`.
pub struct Call {
    pub targets: Vec<Target>,
    /// The signal that told `ash` to stop.
    pub signal: Option<i32>,
}

pub fn run(run: Run, session: &Session, config: &Config) -> Result<Call, Error> {
    let first = session.take_numbers(run.places.len() as u64)?;
    let timeout_ms = config.timeout.map(|timeout| timeout.as_millis() as u64);
    let jobs: Vec<Job> = (first..)
        .zip(&run.places)
        .map(|(number, place)| Job {
            run: number,
            label: place.label.clone(),
            dir: place.dir.clone().into(),
            script: run.script.clone(),
            timeout_ms,
            capture: Mode::Merged,
            takes_stdin: run.takes_stdin,
            log: session.log(number).into(),
            record: session.record(number).into(),
            log_limit: config::LOG_LIMIT,
        })
        .collect();
    let mut targets: Vec<Target> = jobs
        .iter()
        .map(|job| Target {
            run: job.run,
            label: job.label.clone(),
            dir: job.dir.shown().into_owned(),
            log: job.log.clone().into(),
            outcome: Outcome::new(Status::Lost, None),
            timeout_ms,
            command: None,
        })
        .collect();
    let start = Start {
        jobs,
        concurrency: config.concurrency,
    };
    let finished = client::run(start, run.takes_stdin)?;
    for (target, outcome) in targets.iter_mut().zip(finished.outcomes) {
        target.outcome = outcome;
    }
    Ok(Call {
        targets,
        signal: finished.signal,
    })
}

// ----- ash log -----

/// `12`, `12:22-240`, `:22-240` or nothing, which is the latest run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Which {
    pub run: Option<u64>,
    /// First and last line. The end can be left open.
    pub lines: Option<(usize, usize)>,
}

impl Which {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (run, lines) = match text.split_once(':') {
            Some((run, lines)) => (run, Some(lines)),
            None => (text, None),
        };
        let run = match run.strip_prefix('#').unwrap_or(run) {
            "" if lines.is_some() => None,
            run => Some(run.parse().map_err(|_| {
                format!("'{run}' is not the number of a run, such as 12 in `[api] #12`")
            })?),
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub lines: (usize, usize),
    pub keep: Keep,
    pub total: usize,
}

pub fn log(session: &Session, which: Which, tail: Option<usize>) -> Result<Log, Error> {
    let not_found = |message: String| Error::new(ErrorCode::NotFound, message);
    let run = match which.run.or_else(|| session.latest()) {
        Some(run) => run,
        None => {
            let id = &session.id;
            return Err(not_found(format!("session {id} has no runs yet")));
        }
    };
    let Some(record) = session.load(run) else {
        let id = &session.id;
        let message = match session.latest() {
            Some(latest) => format!("session {id} has no run {run}; the latest is {latest}"),
            None => format!("session {id} has no runs yet"),
        };
        return Err(not_found(message));
    };
    let status = record.standing();
    let mut outcome = record.outcome.clone();
    outcome.status = status;
    if status == Status::Running {
        outcome.duration_ms = now_ms().saturating_sub(record.started_at);
    }
    let target = Target {
        run,
        label: record.label.clone(),
        dir: record.dir.shown().into_owned(),
        log: session.log(run),
        outcome,
        timeout_ms: record.timeout_ms,
        command: Some(record.command()),
    };
    let tail = tail.or((status == Status::Running).then_some(RUNNING_LINES));
    let part = match (which.lines, tail) {
        (None, None) => None,
        (lines, tail) => {
            let total =
                fold::count_lines(&target.log).map_err(|error| cannot_read(&target, &error))?;
            let (lines, keep) = match (lines, tail) {
                (Some((start, _)), _) if start > total => {
                    let lines = fold::plural(total, "line");
                    return Err(not_found(format!("the log of run {run} has only {lines}")));
                }
                (Some((start, end)), _) => ((start, end.min(total)), Keep::Start),
                (None, tail) => {
                    let tail = tail.unwrap_or(total);
                    ((total.saturating_sub(tail) + 1, total), Keep::End)
                }
            };
            Some(Part { lines, keep, total })
        }
    };
    Ok(Log { target, part })
}

pub fn cannot_read(target: &Target, error: &io::Error) -> Error {
    let log = target.log.display();
    Error::io(format!("cannot read the log {log}: {error}"))
}

/// Looks up a variable, for `Config::resolve` and `Session::open`.
pub fn variable(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_and_its_lines() {
        let which = |run, lines| Ok(Which { run, lines });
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
        for text in ["", "api", "12:", "12:0-3", "12:9-3", "12:a", "12:-5", "-1"] {
            assert!(Which::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn verbatim_paths_become_plain_ones() {
        for (path, expected) in [
            (r"\\?\C:\a b", r"C:\a b"),
            (r"\\?\UNC\host\share\x", r"\\host\share\x"),
            (r"C:\a", r"C:\a"),
            ("/a", "/a"),
        ] {
            assert_eq!(plain(path.into()), PathBuf::from(expected));
        }
    }
}
