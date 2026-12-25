//! The commands of `ash`, one after the other: from their options to what is
//! printed.

pub mod again;
pub mod background;
pub mod eval;
pub mod log;
pub mod run;
pub mod session;
pub mod stats;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use ash::config::{Overrides, variable};
use ash::model::{Envelope, Error, ErrorCode, exit};
use ash::session::Session;
use serde::Serialize;

/// What every command needs to know about the call.
pub struct Context {
    pub is_json: bool,
    /// The limits that all commands share.
    pub limits: Overrides,
    pub session: Option<String>,
    /// Where `ash` was called. Empty if that directory is gone.
    pub current: PathBuf,
}

impl Context {
    pub fn session(&self) -> Result<Session, Error> {
        Session::open(self.session.as_deref(), &self.current)
    }

    /// The answer of a command that prints either one or the other.
    pub fn respond(&self, command: &'static str, data: impl Serialize, text: String) -> Response {
        match self.is_json {
            true => Response::json(&Envelope::new(command, true, data), 0),
            false => Response::said(text),
        }
    }
}

/// What is printed, and the exit code.
pub struct Response {
    pub out: String,
    pub error: String,
    pub exit: i32,
    /// Bytes that commands have printed, if this shows their output, and those
    /// of it that have gone out already.
    pub printed: Option<u64>,
    pub gone_out: u64,
}

impl Response {
    pub fn said(text: String) -> Self {
        Self {
            out: text,
            error: String::new(),
            exit: 0,
            printed: None,
            gone_out: 0,
        }
    }

    pub fn json(envelope: &Envelope<impl Serialize>, exit: i32) -> Self {
        Self {
            exit,
            ..Self::said(envelope.to_json() + "\n")
        }
    }

    /// `ash` itself has failed.
    pub fn refused(command: Option<&'static str>, error: Error, is_json: bool) -> Self {
        if is_json {
            return Self::json(&Envelope::failure(command, error), exit::FAILURE);
        }
        let nothing = match command {
            Some("run" | "start" | "again" | "eval") if error.code != ErrorCode::Io => {
                "nothing was run: "
            }
            _ => "",
        };
        Self {
            error: format!("[ash] {nothing}{error}\n"),
            exit: exit::FAILURE,
            ..Self::said(String::new())
        }
    }

    /// Counts what was printed and what is shown of it, for `ash stats`. If that
    /// is not possible, nothing is missing but these numbers.
    pub fn count(&self, command: &str) {
        let Some(printed) = self.printed.filter(|_| ash::stats::is_on(variable)) else {
            return;
        };
        let shown = self.gone_out + (self.out.len() + self.error.len()) as u64;
        if let Some(file) = ash::stats::file(variable) {
            let _ = ash::stats::note(&file, command, printed, shown);
        }
    }

    pub fn print(self) -> ExitCode {
        // Whether anyone reads this changes nothing.
        let _ = io::stdout().write_all(self.out.as_bytes());
        let _ = io::stderr().write_all(self.error.as_bytes());
        // Windows has exit codes that do not fit into `ExitCode`.
        std::process::exit(self.exit)
    }
}
