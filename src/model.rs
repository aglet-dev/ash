//! Error codes, exit codes and the JSON envelope shared by every command.

use std::fmt;

use serde::Serialize;

/// Version of the JSON envelope. Within 1.x, fields are only ever added.
pub const SCHEMA_VERSION: u32 = 1;

/// Exit codes that `ash` gives by itself. Any other is that of a command.
pub mod exit {
    /// A command still runs in the background.
    pub const RUNNING: i32 = 75;
    pub const TIMEOUT: i32 = 124;
    /// `ash` itself failed, or refused to run.
    pub const FAILURE: i32 = 125;
    pub const NOT_EXECUTABLE: i32 = 126;
    pub const NOT_FOUND: i32 = 127;
    /// Ended by `ash stop`, which starts with SIGTERM.
    pub const STOPPED: i32 = SIGNAL_BASE + 15;
    /// Added to the number of the signal that ended a command.
    pub const SIGNAL_BASE: i32 = 128;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Usage,
    /// A command line that only a shell can run.
    UnsupportedSyntax,
    /// A directory that is missing or is none.
    Directory,
    /// The session cannot be used, or its directory.
    Session,
    /// The session was unused for too long, and its directory is not known any
    /// more.
    Expired,
    /// A name for a directory that is not bound, or bound to something else.
    Slot,
    /// A file of `--env-file` is missing, or something in it is not clear.
    EnvFile,
    /// There is no such run or job.
    NotFound,
    /// A job with this name still runs.
    Running,
    /// Another program has the port that a job is to listen on.
    Port,
    /// A job that a script has started has ended or was not ready in time.
    NotReady,
    Io,
    /// `ash.aed` was to change a file that `--edit` does not name.
    Edit,
    /// `ard` or `aed` is missing, too old, or did not end by itself.
    Tool,
    /// These say how a script has failed.
    ScriptSyntax,
    ScriptException,
    /// It returns something that has no form in JSON.
    ScriptResult,
    ScriptMemory,
    ScriptTimeout,
}

impl ErrorCode {
    /// As it is in JSON.
    pub fn name(self) -> String {
        let name = serde_json::to_value(self).expect("a code serializes");
        name.as_str().expect("it is a string").to_owned()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Usage, message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Io, message)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// The JSON object every command prints under `--json`. All keys are always
/// present; those that do not apply are `null`.
#[derive(Debug, Serialize)]
pub struct Envelope<T> {
    pub schema: u32,
    /// Whether the exit code is 0.
    pub ok: bool,
    /// `None` when the arguments did not name a known command.
    pub command: Option<&'static str>,
    pub data: Option<T>,
    pub truncated: bool,
    pub next: Option<Vec<String>>,
    pub error: Option<Error>,
}

impl<T: Serialize> Envelope<T> {
    pub fn new(command: &'static str, ok: bool, data: T) -> Self {
        Self {
            schema: SCHEMA_VERSION,
            ok,
            command: Some(command),
            data: Some(data),
            truncated: false,
            next: None,
            error: None,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("result data serializes to JSON")
    }
}

impl Envelope<()> {
    pub fn failure(command: Option<&'static str>, error: Error) -> Self {
        Self {
            schema: SCHEMA_VERSION,
            ok: false,
            command,
            data: None,
            truncated: false,
            next: None,
            error: Some(error),
        }
    }
}
