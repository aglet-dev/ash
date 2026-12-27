//! Starts processes so that they can be ended together with all they start.

use std::ffi::OsString;
use std::io::{self, PipeReader, Read};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};

use crate::model::exit;

#[cfg(unix)]
#[path = "unix.rs"]
mod sys;
#[cfg(unix)]
pub use sys::{Copy, FileId, copy, file_id, folder_id, is_from, unnamed_file};
#[cfg(windows)]
#[path = "windows.rs"]
mod sys;

pub use sys::{
    Group, STOP_ALL, STOP_SIGNALS, STOP_SOME, Waiter, adopt_orphans, boot, detach_from_terminal,
    end_group, end_groups, has_mark, is_hung_up, is_named_pipe, is_plain_script, is_running,
    is_same_file, keep_streams_private, kill, marked, members, null_device, own_program,
    own_streams, pipe, private_file, signal, signal_name, stderr_as_stdin, stop_watching, to_end,
    was_broken_pipe, watch_signals,
};

/// A process that is not mistaken for a later one with the same number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub pid: u32,
    /// In a unit of the system. 0 if it is not known.
    pub start_time: u64,
}

impl Identity {
    pub fn of(pid: u32) -> Self {
        let start_time = sys::start_time(pid).unwrap_or(0);
        Self { pid, start_time }
    }

    pub fn own() -> Self {
        Self::of(std::process::id())
    }
}

/// The variable by which `ash` finds the processes of a command that have left
/// its process group, such as a daemon. Whatever a command starts has it too.
pub const MARK: &str = "ASH_RUN";

/// Beside the mark. A process that has this one but no mark was started with
/// `env -u ASH_RUN`: it is meant to go on whatever becomes of the command. One that
/// has neither has lost all of its variables, which says nothing.
pub const WITNESS: &str = "ASH_STARTED";

/// What of a folder does not change if it gets another name.
pub fn mark_of(folder: FileId, run: u64) -> String {
    let (device, number, created) = folder;
    format!("{device:x}.{number:x}.{created:x}:{run}")
}

/// A process with a mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marked {
    pub process: Identity,
    pub group: u32,
    /// The name of its program.
    pub name: String,
    pub mark: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

/// How hard to end a group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Force {
    /// The processes may clean up.
    Ask,
    Kill,
}

pub struct Launch {
    /// An absolute path.
    pub program: PathBuf,
    /// The name that the program is told, as it was given.
    pub name: OsString,
    pub args: Args,
    /// On top of the environment of `ash`.
    pub env: Vec<(String, OsString)>,
    pub dir: PathBuf,
    pub stdin: Stdio,
    pub stdout: Stdio,
    pub stderr: Stdio,
}

pub enum Args {
    List(Vec<OsString>),
    /// `cmd` takes its command line as it is, and has quotes of its own.
    Raw(OsString),
}

/// Calls `first` with the first signal. The second one ends this process at once.
pub fn on_first_signal(mut signals: PipeReader, first: impl FnOnce(i32) + Send + 'static) {
    std::thread::spawn(move || {
        let mut signal = [0];
        if signals.read_exact(&mut signal).is_ok() {
            first(i32::from(signal[0]));
        }
        if signals.read_exact(&mut signal).is_ok() {
            std::process::exit(exit::SIGNAL_BASE + i32::from(signal[0]));
        }
    });
}

/// Starts another process of `ash` itself.
pub fn spawn(command: &mut std::process::Command) -> io::Result<std::process::Child> {
    let _lock = spawn_lock();
    command.spawn()
}

/// Held while pipes are made and processes start. Not every system can create a
/// pipe that no child inherits in one step, and a child that holds a pipe of
/// another job would keep it open.
fn spawn_lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}
