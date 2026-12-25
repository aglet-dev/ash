//! What is known about a run, next to its log.

use std::path::{Path, PathBuf};
use std::{fs, io};

use serde::{Deserialize, Serialize};

use crate::process::{self, Identity};
use crate::protocol::{Job, Left, Outcome, Status};
use crate::session::{now_ms, replace};

/// Written by the supervisor, and read by every later call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    schema: u32,
    pub job: Job,
    /// In milliseconds since 1970.
    pub started_at: u64,
    pub supervisor: Identity,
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
            schema: 1,
            job: job.clone(),
            started_at: now_ms(),
            supervisor: Identity::own(),
            outcome: Outcome::new(Status::Queued, None),
            groups: Vec::new(),
        }
    }

    /// Reads a record, with how the run stands at this moment. Nobody writes the
    /// end of a run whose supervisor was killed.
    pub fn load(path: &Path) -> Option<Self> {
        let read = || -> Option<Self> { serde_json::from_slice(&fs::read(path).ok()?).ok() };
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
