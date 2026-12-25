//! Starts the supervisor and waits for its answer.

use std::io::{self, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crate::model::Error;
use crate::process::{self, Identity};
use crate::protocol::{Outcome, Reply, Request, Start, Status, encode, receive};
use crate::session::Record;
use crate::supervisor;

/// A supervisor that does not answer for so long is taken for lost.
const PATIENCE: Duration = Duration::from_secs(5);
/// How often to look whether a signal has arrived.
const TICK: Duration = Duration::from_millis(200);

/// How a call has ended.
#[derive(Debug)]
pub struct Finished {
    /// One for each job.
    pub outcomes: Vec<Outcome>,
    /// The signal that told `ash` to stop.
    pub signal: Option<i32>,
}

/// Runs the jobs and waits for all of them. With `takes_stdin`, the standard
/// input of this process goes to the commands.
pub fn run(start: Start, takes_stdin: bool) -> Result<Finished, Error> {
    let failed = |error: io::Error| Error::io(format!("cannot start the supervisor: {error}"));
    let records: Vec<_> = start.jobs.iter().map(|job| job.record.clone()).collect();
    let request = encode(&Request::Start(start)).map_err(failed)?;
    let cancel = encode(&Request::Cancel).map_err(failed)?;

    process::keep_streams_private();
    process::adopt_orphans();
    let mut supervisor = spawn(takes_stdin).map_err(failed)?;
    let mut to = supervisor.stdin.take().expect("it is a pipe");
    let mut from = supervisor.stdout.take().expect("it is a pipe");
    to.write_all(&request).map_err(failed)?;
    // Until now, a signal has ended `ash`, and with it the supervisor.
    let signal = process::on_stop_signal(&to, cancel);

    let (sender, replies) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(Some(reply)) = receive::<Reply>(&mut from) {
            if sender.send(reply).is_err() {
                return;
            }
        }
    });
    let mut groups = Vec::new();
    let outcomes = wait(&replies, signal, &mut groups);
    process::reset_stop_signals();
    let outcomes = outcomes.unwrap_or_else(|| {
        end_what_is_left(&mut supervisor, to, &groups);
        let outcome = |record: &crate::text::Text| {
            // It may have ended before the supervisor did.
            let record = Record::load(record.as_path());
            let outcome = record.map(|record| record.outcome);
            let is_known = |outcome: &Outcome| outcome.status != Status::Running;
            outcome.filter(is_known).unwrap_or_else(lost)
        };
        records.iter().map(outcome).collect()
    });
    // Its parent has to take note of its end, and it ends at once.
    let _ = supervisor.wait();
    let signal = Some(signal.load(Ordering::SeqCst)).filter(|signal| *signal != 0);
    Ok(Finished { outcomes, signal })
}

fn lost() -> Outcome {
    let mut outcome = Outcome::new(Status::Lost, None);
    let note = "the supervisor of ash was ended from outside, so the result is not known";
    outcome.notes.push(note.to_owned());
    outcome
}

fn spawn(takes_stdin: bool) -> io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg(supervisor::COMMAND)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(match takes_stdin {
            // Its place is taken by what the commands read.
            true => own_input()?,
            false => Stdio::null(),
        });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        // It has a console that nobody sees, which the commands share. Without
        // one, each of them would open a window.
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    command.spawn()
}

#[cfg(unix)]
fn own_input() -> io::Result<Stdio> {
    use std::os::fd::AsFd;
    Ok(io::stdin().as_fd().try_clone_to_owned()?.into())
}

#[cfg(windows)]
fn own_input() -> io::Result<Stdio> {
    use std::os::windows::io::AsHandle;
    Ok(io::stdin().as_handle().try_clone_to_owned()?.into())
}

/// `None` if the supervisor is gone or does not answer.
fn wait(
    replies: &Receiver<Reply>,
    signal: &AtomicI32,
    groups: &mut Vec<Identity>,
) -> Option<Vec<Outcome>> {
    let mut cancelled_at = None;
    loop {
        match replies.recv_timeout(TICK) {
            Ok(Reply::Done { outcomes }) => return Some(outcomes),
            Ok(Reply::Started { group, .. }) => groups.push(group),
            // Nobody has asked for it.
            Ok(Reply::Detached { .. }) | Err(RecvTimeoutError::Disconnected) => return None,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if signal.load(Ordering::SeqCst) != 0 {
            let since = *cancelled_at.get_or_insert_with(Instant::now);
            if since.elapsed() > PATIENCE {
                return None;
            }
        }
    }
}

fn end_what_is_left(supervisor: &mut Child, to: ChildStdin, groups: &[Identity]) {
    let _ = supervisor.kill();
    drop(to);
    thread::scope(|scope| {
        for group in groups {
            scope.spawn(|| process::end_group(*group));
        }
    });
}
