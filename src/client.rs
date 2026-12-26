//! Starts a supervisor and speaks with it.

use std::io::{self, PipeReader, PipeWriter};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::model::{Error, ErrorCode};
use crate::process::{self, Identity, STOP_SIGNALS};
use crate::protocol::{Job, Outcome, Reply, Request, Start, State, Status, receive, send};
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
    to: Arc<Mutex<PipeWriter>>,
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
#[derive(Debug, Default)]
pub struct Takes {
    /// What they read.
    pub input: Option<Input>,
    /// The signals that tell it to stop. They end the commands first.
    pub signals: bool,
    /// The supervisor can be a copy of this process, which is faster than to
    /// start the program again. Only for a process with a single thread.
    pub copy: bool,
}

pub struct Connection {
    supervisor: Supervisor,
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
        if !start.is_alone {
            process::adopt_orphans();
        }
        let Spawned {
            supervisor,
            mut to,
            mut from,
        } = spawn(takes.input, takes.copy).map_err(failed)?;
        // The commands may run before this goes on.
        let signals = takes
            .signals
            .then(|| process::watch_signals(&STOP_SIGNALS, true));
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
            process::on_first_signal(signals, move |signal| remote.cancel(Some(signal)));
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

    /// Waits until the supervisor has written this record, or has given up.
    pub fn wait_for_record(&mut self, record: &Path) {
        let until = Instant::now() + PATIENCE;
        while !record.exists() && self.states.is_none() && Instant::now() < until {
            match self.messages.recv_timeout(Duration::from_millis(1)) {
                Ok(Message::Reply(reply)) => self.take(reply),
                Ok(Message::Cancelled(_)) | Err(RecvTimeoutError::Timeout) => {}
                // `finish` finds out as well.
                Ok(Message::Gone) | Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Leaves a job that has a name to the background at once.
    pub fn leave(self, job: &Job) {
        let mut names = || job.name.iter().cloned().collect();
        self.finish(Some(Leave {
            at: Instant::now(),
            names: &mut names,
        }));
    }

    /// Starts jobs that need this process no more, with `is_alone` set. Once this returns, they go on
    /// whatever becomes of it. After an error, nothing runs.
    pub fn start_alone(start: Start) -> Result<(), Error> {
        let mut connection = Self::open(start, Takes::default())?;
        let until = Instant::now() + PATIENCE;
        let states = loop {
            if let Some(states) = connection.states.take() {
                break states;
            }
            match receive_until(&connection.messages, Some(until)) {
                Ok(Message::Reply(reply)) => connection.take(reply),
                Ok(Message::Cancelled(_)) => {}
                Ok(Message::Gone) | Err(_) => {
                    connection.supervisor.kill();
                    let records = connection.records.iter();
                    let records = records.filter_map(|path| Record::load(path.as_path()));
                    let groups: Vec<_> = records.flat_map(|record| record.groups).collect();
                    process::end_groups(&groups, GRACE);
                    connection.supervisor.wait();
                    let message = "the process that looks after the command did not answer, so \
                                   nothing was left running";
                    return Err(Error::io(message));
                }
            }
        };
        let mut supervisor = connection.supervisor;
        // This process can run for long, and has to take note of its end.
        thread::spawn(move || supervisor.wait());
        let refused = states.into_iter().find_map(|state| match state {
            State::Ended(outcome) => Some(outcome.notes.join("; ")),
            State::Queued | State::Running => None,
        });
        refused.map_or(Ok(()), |reason| Err(Error::new(ErrorCode::Session, reason)))
    }

    fn take(&mut self, reply: Reply) {
        match reply {
            Reply::Started { group } => self.groups.push(group),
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
            match receive_until(&self.messages, due) {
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
        let mut states = states.unwrap_or_else(|| self.lost());
        if signal.is_some() {
            // They may have been left just before, but they end all the same.
            self.wait_for_ends(&mut states);
        }
        let is_over = |state: &State| matches!(state, State::Ended(_));
        if states.iter().all(is_over) {
            // Its parent has to take note of its end, and it ends at once.
            self.supervisor.wait();
        }
        Finished { states, signal }
    }

    fn wait_for_ends(&self, states: &mut [State]) {
        let until = Instant::now() + PATIENCE;
        for (state, record) in states.iter_mut().zip(&self.records) {
            while !matches!(state, State::Ended(_)) && Instant::now() < until {
                match Record::load(record.as_path()) {
                    Some(record) if !record.is_open() => *state = State::Ended(record.outcome),
                    _ => thread::sleep(Duration::from_millis(5)),
                }
            }
        }
    }

    /// The supervisor is gone or does not answer.
    fn lost(&mut self) -> Vec<State> {
        self.supervisor.kill();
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

/// The next message, or none if the time is over before that.
pub fn receive_until<T>(
    messages: &Receiver<T>,
    until: Option<Instant>,
) -> Result<T, RecvTimeoutError> {
    match until {
        None => Ok(messages.recv()?),
        Some(until) => messages.recv_timeout(until.saturating_duration_since(Instant::now())),
    }
}

struct Spawned {
    supervisor: Supervisor,
    to: PipeWriter,
    from: PipeReader,
}

enum Supervisor {
    Program(Child),
    #[cfg(unix)]
    Copy(process::Copy),
}

impl Supervisor {
    fn wait(&mut self) {
        match self {
            Self::Program(child) => drop(child.wait()),
            #[cfg(unix)]
            Self::Copy(copy) => copy.wait(),
        }
    }

    fn kill(&mut self) {
        match self {
            Self::Program(child) => drop(child.kill()),
            #[cfg(unix)]
            Self::Copy(copy) => copy.kill(),
        }
    }
}

fn spawn(given: Option<Input>, copy: bool) -> io::Result<Spawned> {
    let (its_input, to) = process::pipe()?;
    let (from, its_output) = process::pipe()?;
    #[cfg(unix)]
    if copy {
        let error = match given {
            Some(given) => given,
            None => std::fs::File::create(process::null_device())?.into(),
        };
        let streams = [its_input.into(), its_output.into(), error];
        // SAFETY: the caller has said that there is no other thread.
        let copy = unsafe { process::copy(streams, supervisor::main) }?;
        return Ok(Spawned {
            supervisor: Supervisor::Copy(copy),
            to,
            from,
        });
    }
    // Its place is taken by what the commands read.
    let error = given.map_or_else(Stdio::null, Stdio::from);
    let mut command = Command::new(process::own_program()?);
    command
        .arg(supervisor::COMMAND)
        // It belongs to no command, not even to the one that has called `ash`.
        .env_remove(process::MARK)
        .stdin(its_input)
        .stdout(its_output)
        .stderr(error);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};
        // It has a console that nobody sees, which the commands share. Without
        // one, each of them would open a window.
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    Ok(Spawned {
        supervisor: Supervisor::Program(process::spawn(&mut command)?),
        to,
        from,
    })
}

#[cfg(unix)]
pub type Input = std::os::fd::OwnedFd;
#[cfg(windows)]
pub type Input = std::os::windows::io::OwnedHandle;

/// The standard input of this process.
#[cfg(unix)]
pub fn own_input() -> io::Result<Input> {
    use std::os::fd::AsFd;
    io::stdin().as_fd().try_clone_to_owned()
}

#[cfg(windows)]
pub fn own_input() -> io::Result<Input> {
    use std::os::windows::io::AsHandle;
    io::stdin().as_handle().try_clone_to_owned()
}
