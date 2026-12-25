use std::fs::{File, OpenOptions};
use std::io::{self, PipeReader, PipeWriter};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, AtomicPtr, AtomicUsize, Ordering};

use super::{Args, Exit, Force, Identity, Launch, spawn_lock};

/// A process group. Its first process gives it its number, and stays a zombie
/// until `reap`, so that nothing else can get that number meanwhile.
#[derive(Default)]
pub struct Group {
    children: Vec<Child>,
    leader: Option<i32>,
}

impl Group {
    pub fn new() -> io::Result<Self> {
        Ok(Self::default())
    }

    /// Adds a process.
    pub fn spawn(&mut self, launch: Launch) -> io::Result<Waiter> {
        let Launch {
            program,
            name,
            args: Args::List(args),
            env,
            dir,
            stdin,
            stdout,
            stderr,
        } = launch
        else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        let mut command = Command::new(&program);
        command
            .arg0(name)
            .args(&args)
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .envs(env)
            .current_dir(&dir)
            .process_group(self.leader.unwrap_or(0));
        let _lock = spawn_lock();
        let child = command.spawn()?;
        let pid = child.id() as i32;
        self.leader.get_or_insert(pid);
        self.children.push(child);
        Ok(Waiter { pid })
    }

    /// The first process, which has the number of the group.
    pub fn identity(&self) -> Option<Identity> {
        self.leader.map(|leader| Identity::of(leader as u32))
    }

    pub fn stop(&self, force: Force) {
        let is_reaped = self.children.is_empty();
        if let Some(leader) = self.leader
            && (!is_reaped || self.is_alive())
        {
            stop(leader, force);
        }
    }

    /// Lets go of the processes that have ended. To be called once all of them
    /// have.
    pub fn reap(&mut self) {
        for mut child in self.children.drain(..) {
            let _ = child.wait();
        }
    }

    /// Whether anything is left that these processes have started. To be called
    /// after `reap`: while one member lives, the number stays taken.
    pub fn is_alive(&self) -> bool {
        self.leader.is_some_and(|leader| {
            collect_orphans(leader);
            group_exists(leader)
        })
    }
}

fn stop(group: i32, force: Force) {
    let signals: &[i32] = match force {
        // A process that is stopped only gets the first signal when it goes on.
        Force::Ask => &[libc::SIGTERM, libc::SIGCONT],
        Force::Kill => &[libc::SIGKILL],
    };
    for signal in signals {
        // SAFETY: takes numbers only.
        unsafe { libc::kill(-group, *signal) };
    }
}

fn group_exists(group: i32) -> bool {
    // SAFETY: takes numbers only. Signal 0 is only a question.
    let answer = unsafe { libc::kill(-group, 0) };
    // Another error means that something is there: a program that changed its
    // user.
    answer == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// Takes note of the end of processes that were adopted. In a container, nobody
/// else might ever do so, and they would count as members of the group.
fn collect_orphans(group: i32) {
    loop {
        // SAFETY: a zeroed structure is valid, and the call only writes to it.
        let found = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let options = libc::WEXITED | libc::WNOHANG;
            let result = libc::waitid(libc::P_PGID, group as libc::id_t, &mut info, options);
            result == 0 && info.si_pid() != 0
        };
        if !found {
            return;
        }
    }
}

pub fn is_named_pipe(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;

    path.metadata()
        .is_ok_and(|metadata| metadata.file_type().is_fifo())
}

/// Whether the file is a script without `#!`, which a shell would run by itself.
pub fn is_plain_script(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ENOEXEC)
}

/// Waits for one process in a thread of its own.
pub struct Waiter {
    pid: i32,
}

impl Waiter {
    /// Leaves the process a zombie, for `Group::reap`.
    pub fn wait(self) -> Exit {
        loop {
            // SAFETY: a zeroed structure is valid, and the call only writes to
            // it.
            unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let options = libc::WEXITED | libc::WNOWAIT;
                if libc::waitid(libc::P_PID, self.pid as libc::id_t, &mut info, options) == 0 {
                    return match info.si_code {
                        libc::CLD_EXITED => Exit::Code(info.si_status() & 0xff),
                        _ => Exit::Signal(info.si_status() & 0x7f),
                    };
                }
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return Exit::Signal(libc::SIGKILL);
            }
        }
    }
}

pub fn was_broken_pipe(exit: Exit) -> bool {
    exit == Exit::Signal(libc::SIGPIPE)
}

/// Ends a group whose supervisor is gone. Only used where the first process is
/// the one that is known, or has ended: then the group still has its number.
pub fn end_group(identity: Identity) {
    let group = identity.pid as i32;
    let is_reused = start_time(identity.pid).is_some_and(|time| time != identity.start_time);
    if is_reused || !group_exists(group) {
        return;
    }
    stop(group, Force::Ask);
    let start = std::time::Instant::now();
    loop {
        collect_orphans(group);
        if !group_exists(group) {
            return;
        }
        if start.elapsed() > crate::supervisor::GRACE {
            stop(group, Force::Kill);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// Whether this very process still runs.
pub fn is_running(identity: Identity) -> bool {
    start_time(identity.pid).is_some_and(|time| time == identity.start_time)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn start_time(pid: u32) -> Option<u64> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    // The name of the program is in parentheses and can hold anything.
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let fields = std::str::from_utf8(&stat[end + 1..]).ok()?;
    // The state is the third field, and the time the twenty-second.
    let mut fields = fields.split_ascii_whitespace();
    let state = fields.next()?;
    let time = fields.nth(18)?.parse().ok()?;
    (state != "Z" && state != "X").then_some(time)
}

#[cfg(target_os = "macos")]
pub fn start_time(pid: u32) -> Option<u64> {
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: a zeroed structure is valid, and the call writes at most `size`
    // bytes to it.
    let info = unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let buffer = (&raw mut info).cast();
        let written = libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, buffer, size);
        (written == size).then_some(info)?
    };
    Some(info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
pub fn start_time(pid: u32) -> Option<u64> {
    // SAFETY: takes numbers only.
    (unsafe { libc::kill(pid as i32, 0) } == 0).then_some(0)
}

/// A file that only its owner can read.
pub fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    options.open(path)
}

pub fn null_device() -> &'static Path {
    Path::new("/dev/null")
}

pub fn pipe() -> io::Result<(PipeReader, PipeWriter)> {
    let _lock = spawn_lock();
    io::pipe()
}

/// The two ends of the connection, for the supervisor.
pub fn own_streams() -> io::Result<(File, File)> {
    let from = io::stdin().as_fd().try_clone_to_owned()?;
    let to = io::stdout().as_fd().try_clone_to_owned()?;
    Ok((from.into(), to.into()))
}

/// The input of `ash` reaches the supervisor in the place of standard error,
/// because the other two streams are the connection.
pub fn stderr_as_stdin() -> io::Result<Stdio> {
    let input: OwnedFd = io::stderr().as_fd().try_clone_to_owned()?;
    Ok(input.into())
}

/// Nothing to do: a child gets only what it is given.
pub fn keep_streams_private() {}

/// A process whose parent has ended belongs to this one from now on, which can
/// then take note of its end. Only Linux has this.
pub fn adopt_orphans() {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    // SAFETY: takes numbers only.
    unsafe {
        libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1);
    }
}

/// The supervisor outlives the terminal, and gets no signal from its keys.
pub fn detach_from_terminal() {
    // SAFETY: takes nothing. The process has just started and leads no group, so
    // it cannot fail.
    unsafe {
        libc::setsid();
    }
    adopt_orphans();
    // Keeps no file system busy.
    let _ = std::env::set_current_dir("/");
}

pub fn signal_name(signal: i32) -> String {
    let name = match signal {
        libc::SIGHUP => "SIGHUP",
        libc::SIGINT => "SIGINT",
        libc::SIGQUIT => "SIGQUIT",
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGUSR1 => "SIGUSR1",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGUSR2 => "SIGUSR2",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGALRM => "SIGALRM",
        libc::SIGTERM => "SIGTERM",
        libc::SIGXCPU => "SIGXCPU",
        libc::SIGXFSZ => "SIGXFSZ",
        libc::SIGSYS => "SIGSYS",
        other => return format!("signal {other}"),
    };
    name.to_owned()
}

/// What the handler writes, and where. Set before the handler is installed.
static MESSAGE: AtomicPtr<u8> = AtomicPtr::new(std::ptr::null_mut());
static LENGTH: AtomicUsize = AtomicUsize::new(0);
static TARGET: AtomicI32 = AtomicI32::new(-1);
static RECEIVED: AtomicI32 = AtomicI32::new(0);

const STOP_SIGNALS: [i32; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

/// Sends `message` when this process is told to stop. The second signal ends
/// it at once. Returns the signal that has arrived, or 0.
pub fn on_stop_signal(to: &impl AsFd, message: Vec<u8>) -> &'static AtomicI32 {
    use std::os::fd::AsRawFd;

    LENGTH.store(message.len(), Ordering::SeqCst);
    TARGET.store(to.as_fd().as_raw_fd(), Ordering::SeqCst);
    MESSAGE.store(message.leak().as_mut_ptr(), Ordering::SeqCst);
    for signal in STOP_SIGNALS {
        // SAFETY: the handler only uses atomics, `write` and `_exit`, which a
        // handler may use. A signal that the caller has chosen to ignore, such
        // as with `nohup`, stays ignored.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut old);
            if old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = handle as extern "C" fn(i32) as usize;
            new.sa_flags = libc::SA_RESTART;
            libc::sigaction(signal, &new, std::ptr::null_mut());
        }
    }
    &RECEIVED
}

extern "C" fn handle(signal: i32) {
    if RECEIVED.swap(signal, Ordering::SeqCst) != 0 {
        // SAFETY: may be called in a handler.
        unsafe { libc::_exit(128 + signal) };
    }
    let message = MESSAGE.load(Ordering::SeqCst);
    let (to, length) = (TARGET.load(Ordering::SeqCst), LENGTH.load(Ordering::SeqCst));
    // SAFETY: the message is leaked and so lives for ever. It is shorter than
    // what a pipe takes in one piece. The interrupted code keeps its error.
    unsafe {
        let error = error_number();
        let saved = *error;
        libc::write(to, message.cast(), length);
        *error = saved;
    }
}

#[cfg(any(target_os = "linux", target_os = "redox"))]
unsafe fn error_number() -> *mut i32 {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno_location() }
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
unsafe fn error_number() -> *mut i32 {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__error() }
}

/// Once the connection has ended, a signal ends `ash` as any other program.
pub fn reset_stop_signals() {
    for signal in STOP_SIGNALS {
        // SAFETY: only takes away the handler, and leaves an ignored signal.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut old);
            if old.sa_sigaction != libc::SIG_IGN {
                libc::signal(signal, libc::SIG_DFL);
            }
        }
    }
}
