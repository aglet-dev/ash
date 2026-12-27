//! The connection between `ash` and its supervisor.
//!
//! Each call ends with exactly one `Done` or `Detached`, and the supervisor
//! decides which. If the connection ends before that, the other side is gone.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::background::Ready;
use crate::capture::Mode;
use crate::cmdline::Script;
use crate::config::Overrides;
use crate::process::{self, FileId, Identity};
use crate::targets::Place;
use crate::text::Text;

/// Large enough for any command line, and small enough to notice nonsense.
const MAX_FRAME: u32 = 64 << 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Always the first one.
    Start(Start),
    /// Keep the commands running without `ash`, each under the name at its
    /// place, unless it has one.
    Detach { names: Vec<String> },
    /// Stop everything.
    Cancel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// A process group has started. If the supervisor is killed, `ash` ends
    /// what is left of it.
    Started { group: Identity },
    /// `ash` may go. How each job stands at this moment.
    Detached { jobs: Vec<State> },
    /// Everything has ended. The logs and records are written.
    Done { outcomes: Vec<Outcome> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Start {
    pub jobs: Vec<Job>,
    /// The folder of the session. If another one is there by now, that session
    /// has ended, and nothing runs.
    pub folder: Option<FileId>,
    /// Whether `ash` keeps other calls from using the session until there are
    /// records. Otherwise the supervisor has to.
    pub is_locked: bool,
    pub concurrency: usize,
    /// Whether the first failure ends the others.
    pub fail_fast: bool,
    /// Whether the jobs go on alone from the beginning, whatever becomes of the
    /// process that has started them. The answer is `Detached`, once every other
    /// call can find them.
    #[serde(default)]
    pub is_alone: bool,
    /// The name in which to write, if that is not `ash`.
    #[serde(default)]
    pub name: Option<String>,
}

/// One command in one directory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub run: u64,
    /// The number of the first run of the same call.
    pub call: u64,
    /// The name of a job in the background.
    pub name: Option<String>,
    pub place: Place,
    pub script: Script,
    /// The limits that were given on the command line, for `ash again`.
    #[serde(default, skip_serializing_if = "Overrides::is_empty")]
    pub options: Overrides,
    /// Counts from the start of the command, not from that of the call.
    pub timeout_ms: Option<u64>,
    pub capture: Mode,
    /// Whether it reads the standard input of `ash`. Otherwise it has none.
    pub takes_stdin: bool,
    pub log: Text,
    pub record: Text,
    pub log_limit: LogLimit,
    /// Only for `ash start`: when it is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<Ready>,
    /// What a program that has `ash` as a library keeps with a run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Only for `ash start`: the names of the variables of its caller.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inherited: Vec<String>,
    /// The workspace from which it was called, as in `Session::caller`. Agents that
    /// share a session tell their runs apart by it. Nothing before 0.6.5, and for a
    /// program that has `ash` as a library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<Text>,
}

/// What happens when the log has so many bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLimit {
    /// The command is ended.
    End(u64),
    /// A new log begins, and the last one is kept beside it.
    Rotate(u64),
}

impl LogLimit {
    pub fn bytes(self) -> u64 {
        match self {
            Self::End(bytes) | Self::Rotate(bytes) => bytes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Running,
    Ended(Outcome),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Exited,
    Timeout,
    Signaled,
    SpawnError,
    Interrupted,
    /// By `ash stop` or `ash end`.
    Stopped,
    /// Another command of the call has failed, with `--fail-fast`.
    Cancelled,
    OutputLimit,
    /// The supervisor is gone, and nobody knows how the command has ended.
    Lost,
    /// These two are in records only until there is a result.
    Running,
    Queued,
    /// This call has left it running in the background.
    Detached,
}

impl Status {
    /// Whether there is no result yet.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Running | Self::Queued | Self::Detached)
    }
}

/// How a job has ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub status: Status,
    pub exit_code: Option<i32>,
    /// Such as `SIGKILL`.
    pub signal: Option<String>,
    pub duration_ms: u64,
    /// Failures that a `;` has hidden from the exit code.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub masked_failures: Vec<Masked>,
    /// What went wrong apart from the output, such as a missing program.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// What the command has left running on purpose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<Left>,
}

/// Processes of a group whose command has ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Left {
    pub group: u32,
    /// Its number stands for them as long as one is there, also for those that
    /// they start later.
    pub supervisor: Identity,
    /// Those that were there when the command ended.
    pub members: Vec<Identity>,
    /// If they have left the group of the command: the mark of the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached: Option<Detached>,
}

/// Processes that have begun a group of their own, as a daemon does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Detached {
    pub mark: String,
    /// The name of the program of the first one.
    pub name: String,
}

impl Left {
    /// The same with those that are there now, and that end with the session.
    pub fn now(&self) -> Self {
        let members = process::to_end(self.group).into_iter();
        let is_own = |member: &Identity| {
            self.members.contains(member)
                || match &self.detached {
                    Some(detached) => process::has_mark(member.pid, &detached.mark),
                    None => process::is_from(*member, self.supervisor),
                }
        };
        Self {
            members: members.filter(is_own).collect(),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Masked {
    pub command: String,
    pub exit_code: i32,
}

impl Outcome {
    pub fn new(status: Status, exit_code: Option<i32>) -> Self {
        Self {
            status,
            exit_code,
            signal: None,
            duration_ms: 0,
            masked_failures: Vec::new(),
            notes: Vec::new(),
            left: Vec::new(),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.status == Status::Exited && self.exit_code == Some(0)
    }
}

/// A frame as it is sent: its length and then JSON.
pub fn encode(frame: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; 4];
    serde_json::to_writer(&mut bytes, frame)?;
    let length = u32::try_from(bytes.len() - 4).ok();
    let length = length.filter(|length| *length <= MAX_FRAME);
    let length = length.ok_or_else(|| io::Error::other("the frame is too long"))?;
    bytes[..4].copy_from_slice(&length.to_le_bytes());
    Ok(bytes)
}

pub fn send(to: &mut impl Write, frame: &impl Serialize) -> io::Result<()> {
    to.write_all(&encode(frame)?)?;
    to.flush()
}

/// The next frame, or `None` if the other side has closed the connection.
pub fn receive<T: DeserializeOwned>(from: &mut impl Read) -> io::Result<Option<T>> {
    let mut length = [0; 4];
    let mut filled = 0;
    while filled < length.len() {
        match from.read(&mut length[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_le_bytes(length);
    if length > MAX_FRAME {
        return Err(io::Error::other("the frame is too long"));
    }
    let mut bytes = vec![0; length as usize];
    from.read_exact(&mut bytes)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_follow_each_other() {
        let mut bytes = Vec::new();
        let detach = || Request::Detach {
            names: vec!["x".to_owned()],
        };
        send(&mut bytes, &detach()).unwrap();
        send(&mut bytes, &Request::Cancel).unwrap();
        let mut from = &bytes[..];
        assert_eq!(receive(&mut from).unwrap(), Some(detach()));
        assert_eq!(receive(&mut from).unwrap(), Some(Request::Cancel));
        assert_eq!(receive::<Request>(&mut from).unwrap(), None);
        // The other side was killed while it wrote.
        for length in 1..bytes.len() / 2 {
            assert!(
                receive::<Request>(&mut &bytes[..length]).is_err(),
                "{length}"
            );
        }
        assert!(receive::<Request>(&mut &[255; 8][..]).is_err());
    }
}
