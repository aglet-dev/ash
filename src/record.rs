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
    /// date once the command runs on without `ash`.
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

    pub fn load(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    pub fn save(&self) -> io::Result<()> {
        replace(self.job.record.as_path(), &serde_json::to_vec(self)?)
    }

    /// How the run stands now. Nobody writes the end of a run whose supervisor
    /// was killed.
    pub fn now(&self) -> Outcome {
        let mut outcome = self.outcome.clone();
        if !outcome.status.is_open() {
            return outcome;
        }
        if !process::is_running(self.supervisor) {
            outcome.status = Status::Lost;
        } else if outcome.status == Status::Running {
            outcome.duration_ms = now_ms().saturating_sub(self.started_at);
        }
        outcome
    }

    pub fn is_open(&self) -> bool {
        self.now().status.is_open()
    }

    /// Whether it has ended by itself or at its limit, and not well.
    pub fn has_failed(&self) -> bool {
        let status = self.outcome.status;
        !self.outcome.is_ok() && !status.is_open() && status != Status::Stopped
    }

    /// What to call it: the name of a job, or its number.
    pub fn title(&self) -> String {
        let Job {
            run, name, place, ..
        } = &self.job;
        match name {
            Some(name) => name.clone(),
            None => format!("#{run} {}", place.label),
        }
    }

    /// Processes that go on although the command has ended.
    pub fn left(&self) -> impl Iterator<Item = &Left> {
        self.outcome.left.iter().filter(|left| left.is_running())
    }
}

/// The file in which a supervisor finds that it has to stop a job.
pub fn stop_file(record: &Path) -> PathBuf {
    record.with_extension("stop")
}
