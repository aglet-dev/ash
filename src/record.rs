//! What is known about a run, next to its log.
//!
//! Different versions of a program can share a folder: an older one may still look
//! after a command that a newer one asks about, and the other way round. So this
//! holds for records, for `session.json`, and for the files next to a log:
//!
//! - A field keeps its name, its type and its meaning, and one that was always
//!   there stays.
//! - A new field may be missing, and is only written if it says something. A
//!   program that does not know it ignores it, and must still do nothing wrong.
//! - Whatever else changes, such as another value of [`Status`], needs a higher
//!   [`FORMAT`], in those records only that have it. An older program says that it
//!   cannot read them, and leaves them and their logs alone.
//! - The files next to a log have no such number, so they can only get new fields.
//!   The name of each begins with the number of its run.
//! - How to stop a run, by [`stop_file`] and a signal, is a part of this too.
//!
//! `tests/format.rs` holds this against records of older versions, and against a
//! reader that knows nothing newer than the first format.

use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::process::{self, Identity};
use crate::protocol::{Job, Left, Outcome, Status};
use crate::session::{now_ms, replace};

/// The lowest that can read what this version writes, and the highest that it can
/// read itself. Before it was a promise, 0.6.0 to 0.6.2 have already written 1.
pub const FORMAT: u32 = 1;

/// Whether only a newer version can read this, which is a record or the state of
/// a session.
pub fn is_newer(json: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Part {
        schema: u32,
    }
    serde_json::from_slice(json).is_ok_and(|part: Part| part.schema > FORMAT)
}

/// Written by the supervisor, and read by every later call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    schema: u32,
    pub job: Job,
    /// In milliseconds since 1970.
    pub started_at: u64,
    pub supervisor: Identity,
    /// The start of the system that the processes belong to, if their times
    /// count from there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    boot: Option<String>,
    #[serde(flatten)]
    pub outcome: Outcome,
    /// The first process of each group that it has started. Only kept up to
    /// date for a job that has a name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<Identity>,
}

impl Record {
    /// For a job of this process.
    pub fn new(job: &Job) -> Self {
        Self {
            schema: FORMAT,
            job: job.clone(),
            started_at: now_ms(),
            supervisor: Identity::own(),
            boot: process::boot().map(str::to_owned),
            outcome: Outcome::new(Status::Queued, None),
            groups: Vec::new(),
        }
    }

    /// Reads a record, with how the run stands at this moment. Nobody writes the
    /// end of a run whose supervisor was killed. Nothing if it is damaged or
    /// [`is_newer`].
    pub fn load(path: &Path) -> Option<Self> {
        let read = || -> Option<Self> {
            let record: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
            (record.schema <= FORMAT).then(|| record.without_strangers())
        };
        let is_open = |record: &Self| record.outcome.status.is_open();
        let record = read()?;
        if !is_open(&record) || process::is_running(record.supervisor) {
            return Some(record);
        }
        // It may have written the end after the first look, and gone then.
        let mut record = read()?;
        if is_open(&record) {
            record.outcome.status = Status::Lost;
        }
        Some(record)
    }

    /// Forgets processes from before the system has started anew. Others can have
    /// their numbers now, and with much bad luck even their times.
    fn without_strangers(mut self) -> Self {
        if self.boot.is_some() && self.boot.as_deref() != process::boot() {
            self.supervisor.start_time = 0;
            self.groups.clear();
            self.outcome.left.clear();
        }
        self
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        replace(path, &serde_json::to_vec(self)?)
    }

    /// The result, or the time that it has taken so far.
    pub fn now(&self) -> Outcome {
        let mut outcome = self.outcome.clone();
        if outcome.status == Status::Running {
            outcome.duration_ms = now_ms().saturating_sub(self.started_at);
        }
        outcome
    }

    pub fn is_open(&self) -> bool {
        self.outcome.status.is_open()
    }

    /// The process that the job is known by, while it runs.
    pub fn pid(&self) -> Option<u32> {
        let leader = self.groups.last().filter(|_| self.is_open());
        leader.map(|leader| leader.pid)
    }

    /// Whether it has ended by itself or at its limit, and not well.
    pub fn has_failed(&self) -> bool {
        let status = self.outcome.status;
        let was_ended = matches!(status, Status::Stopped | Status::Cancelled);
        !self.outcome.is_ok() && !self.is_open() && !was_ended
    }

    /// What to call it: the name of a job, or its number.
    pub fn title(&self) -> String {
        let Job {
            run, name, place, ..
        } = &self.job;
        match name {
            Some(name) => format!("{name} #{run}"),
            None => format!("#{run} {}", place.label),
        }
    }

    /// Processes that go on although the command has ended, or although nobody
    /// looks after it any more.
    pub fn left(&self) -> Vec<Left> {
        let mut left = self.outcome.left.clone();
        if self.outcome.status == Status::Lost {
            left.extend(self.groups.iter().map(|leader| Left {
                group: leader.pid,
                supervisor: self.supervisor,
                members: vec![*leader],
                detached: None,
            }));
        }
        let left = left.iter().map(Left::now);
        left.filter(|left| !left.members.is_empty()).collect()
    }
}

/// The file in which a supervisor finds that it has to stop a job.
pub fn stop_file(record: &Path) -> PathBuf {
    record.with_extension("stop")
}
