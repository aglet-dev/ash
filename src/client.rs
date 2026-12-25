//! Starts a supervisor and speaks with it.

use std::io::{self, PipeReader, Read};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::model::Error;
use crate::process::{self, Identity, STOP_SIGNALS};
use crate::protocol::{Outcome, Reply, Request, Start, State, Status, receive, send};
use crate::record::Record;
use crate::supervisor::{self, GRACE};
use crate::text::Text;

/// A supervisor that does not answer for so long is taken for lost.
const PATIENCE: Duration = Duration::from_secs(5);

/// How the jobs of a call stand when it is over, one after the other.
#[derive(Debug)]
pub struct Finished {
    /// All have ended, unless they were left.
    pub states: Vec<State>,
    /// The signal that told `ash` to stop.
    pub signal: Option<i32>,
}

/// When to leave the jobs alone if they still run, and how to call them then.
pub struct Leave<'a> {
    pub at: Instant,
    pub names: &'a mut dyn FnMut() -> Vec<String>,
}

enum Message {
    Reply(Reply),
    /// The supervisor was told to stop everything, by a signal or without one.
    Cancelled(Option<i32>),
    /// The supervisor has closed the connection.
    Gone,
}

/// The way to a supervisor, also from another thread.
#[derive(Clone)]
pub struct Remote {
    to: Arc<Mutex<ChildStdin>>,
    messages: Sender<Message>,
}

impl Remote {
    /// If it is gone, the end of the connection tells.
    fn send(&self, request: &Request) {
        let mut to = self.to.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = send(&mut *to, request);
    }

    /// Ends all commands.
    pub fn cancel(&self, signal: Option<i32>) {
        let _ = self.messages.send(Message::Cancelled(signal));
        self.send(&Request::Cancel);
    }
}

/// What of this process belongs to the commands from now on.
#[derive(Debug, Clone, Copy, Default)]
pub struct Takes {
    /// Its standard input.
    pub input: bool,
    /// The signals that tell it to stop. They end the commands first.
    pub signals: bool,
}

pub struct Connection {
    supervisor: Child,
    remote: Remote,
    messages: Receiver<Message>,
    records: Vec<Text>,
    /// What is left to end if the supervisor is lost.
    groups: Vec<Identity>,
    /// An answer that came while something else was waited for.
    states: Option<Vec<State>>,
}

impl Connection {
    /// Starts the jobs. If this process goes away before it has left them, they
    /// are ended.
    pub fn open(start: Start, takes: Takes) -> Result<Self, Error> {
        let failed = |error: io::Error| Error::io(format!("cannot start the supervisor: {error}"));
        let records: Vec<_> = start.jobs.iter().map(|job| job.record.clone()).collect();
        process::keep_streams_private();
        process::adopt_orphans();
        let mut supervisor = spawn(takes.input).map_err(failed)?;
        let mut to = supervisor.stdin.take().expect("it is a pipe");
        let mut from = supervisor.stdout.take().expect("it is a pipe");
        // The commands may run before this goes on.
        let signals = takes.signals.then(|| process::watch_signals(&STOP_SIGNALS));
        let signals = signals.transpose().map_err(failed)?;
        send(&mut to, &Request::Start(start)).map_err(failed)?;

        let (sender, messages) = mpsc::channel();
        let remote = Remote {
            to: Arc::new(Mutex::new(to)),
            messages: sender.clone(),
        };
        thread::spawn(move || {
            while let Ok(Some(reply)) = receive::<Reply>(&mut from) {
                let _ = sender.send(Message::Reply(reply));
            }
            let _ = sender.send(Message::Gone);
        });
        if let Some(signals) = signals {
            let remote = remote.clone();
            thread::spawn(move || cancel_on_signal(signals, &remote));
        }
        Ok(Self {
            supervisor,
            remote,
            messages,
            records,
            groups: Vec::new(),
            states: None,
        })
    }

    pub fn remote(&self) -> Remote {
        self.remote.clone()
    }

    /// Waits until the first command has started, or could not.
    pub fn wait_for_start(&mut self) {
        while self.groups.is_empty() && self.states.is_none() {
            match self.messages.recv_timeout(PATIENCE) {
                Ok(Message::Reply(reply)) => self.take(reply),
                Ok(Message::Cancelled(_)) => {}
                // `finish` finds out as well.
                Ok(Message::Gone) | Err(_) => return,
            }
        }
    }

    fn take(&mut self, reply: Reply) {
        match reply {
            Reply::Started { group, .. } => self.groups.push(group),
            Reply::Detached { jobs } => self.states = Some(jobs),
            Reply::Done { outcomes } => {
                self.states = Some(outcomes.into_iter().map(State::Ended).collect());
            }
        }
    }

    /// Waits for the end of all jobs, or until it is time to leave.
    pub fn finish(mut self, mut leave: Option<Leave>) -> Finished {
        let mut signal = None;
        // The supervisor has to answer from then on.
        let mut asked_at: Option<Instant> = None;
        let states = loop {
            if let Some(states) = self.states.take() {
                break Some(states);
            }
            let due = match (asked_at, &leave) {
                (Some(asked_at), _) => Some(asked_at + PATIENCE),
                (None, Some(leave)) => Some(leave.at),
                (None, None) => None,
            };
            let message = match due {
                None => self
                    .messages
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected),
                Some(due) => {
                    let left = due.saturating_duration_since(Instant::now());
                    self.messages.recv_timeout(left)
                }
            };
            match message {
                Ok(Message::Reply(reply)) => self.take(reply),
                Ok(Message::Cancelled(by)) => {
                    signal = signal.or(by);
                    asked_at.get_or_insert_with(Instant::now);
                }
                Ok(Message::Gone) | Err(RecvTimeoutError::Disconnected) => break None,
                Err(RecvTimeoutError::Timeout) => match leave.take_if(|_| asked_at.is_none()) {
                    Some(leave) => {
                        let names = (leave.names)();
                        self.remote.send(&Request::Detach { names });
                        asked_at = Some(Instant::now());
                    }
                    None => break None,
                },
            }
        };
        let states = states.unwrap_or_else(|| self.lost());
        let is_over = |state: &State| matches!(state, State::Ended(_));
        if states.iter().all(is_over) {
            // Its parent has to take note of its end, and it ends at once.
            let _ = self.supervisor.wait();
        }
        Finished { states, signal }
    }

    /// The supervisor is gone or does not answer.
    fn lost(&mut self) -> Vec<State> {
        let _ = self.supervisor.kill();
        process::end_groups(&self.groups, GRACE);
        let state = |record: &Text| {
            // It may have ended before the supervisor did.
            let outcome = Record::load(record.as_path()).map(|record| record.outcome);
            let outcome = outcome.filter(|outcome| !outcome.status.is_open());
            State::Ended(outcome.unwrap_or_else(|| {
                let mut outcome = Outcome::new(Status::Lost, None);
                let note =
                    "the supervisor of ash was ended from outside, so the result is not known";
                outcome.notes.push(note.to_owned());
                outcome
            }))
        };
        self.records.iter().map(state).collect()
    }
}

/// The second signal ends this process at once.
fn cancel_on_signal(mut signals: PipeReader, remote: &Remote) {
    let mut signal = [0];
    let mut is_first = true;
    while signals.read_exact(&mut signal).is_ok() {
        let signal = i32::from(signal[0]);
        if !std::mem::take(&mut is_first) {
            std::process::exit(crate::model::exit::SIGNAL_BASE + signal);
        }
        remote.cancel(Some(signal));
    }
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
