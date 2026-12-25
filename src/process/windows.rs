use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::{self, PipeReader, PipeWriter};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};
use std::sync::{Mutex, PoisonError};

use windows_sys::Win32::Foundation::{
    FILETIME, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, SetHandleInformation,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::System::Console::{
    CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, GetStdHandle, STD_ERROR_HANDLE,
    STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, GetExitCodeProcess, GetProcessTimes, INFINITE, OpenProcess,
    PROCESS_QUERY_LIMITED_INFORMATION, WaitForSingleObject,
};

use super::{Args, Exit, Force, Identity, Launch, spawn_lock};

#[link(name = "ntdll")]
unsafe extern "system" {
    /// Starts a process that was created suspended. The standard library does
    /// not hand out the handle of its thread.
    fn NtResumeProcess(process: HANDLE) -> i32;
}

/// A job object. Windows ends everything in it when the supervisor goes away.
pub struct Group {
    job: OwnedHandle,
    children: Vec<Child>,
    leader: Option<Identity>,
}

fn raw(handle: &impl AsRawHandle) -> HANDLE {
    handle.as_raw_handle()
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

impl Group {
    pub fn new() -> io::Result<Self> {
        // SAFETY: both arguments may be null, and the result is checked.
        let job = unsafe {
            let job = CreateJobObjectW(null(), null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(job)
        };
        let group = Self {
            job,
            children: Vec::new(),
            leader: None,
        };
        group.end_with_supervisor(true)?;
        Ok(group)
    }

    fn end_with_supervisor(&self, ends: bool) -> io::Result<()> {
        // SAFETY: a zeroed structure is valid and says that there is no limit.
        // Its size is passed along.
        unsafe {
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            if ends {
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            }
            check(SetInformationJobObject(
                raw(&self.job),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ))
        }
    }

    /// Adds a process.
    pub fn spawn(&mut self, launch: Launch) -> io::Result<Waiter> {
        let mut command = Command::new(&launch.program);
        match launch.args {
            Args::List(args) => command.args(args),
            Args::Raw(line) => command.raw_arg(line),
        };
        command
            .envs(launch.env)
            .current_dir(&launch.dir)
            .stdin(launch.stdin)
            .stdout(launch.stdout)
            .stderr(launch.stderr)
            // It must not start another process before it is in the job.
            .creation_flags(CREATE_SUSPENDED);
        let _lock = spawn_lock();
        let mut child = command.spawn()?;
        let process = child.as_handle().try_clone_to_owned()?;
        // SAFETY: both handles are open.
        let started = unsafe {
            check(AssignProcessToJobObject(raw(&self.job), raw(&process))).and_then(|()| {
                match NtResumeProcess(raw(&process)) {
                    0.. => Ok(()),
                    status => Err(io::Error::other(format!("cannot resume it: {status:#x}"))),
                }
            })
        };
        if let Err(error) = started {
            let _ = child.kill();
            return Err(error);
        }
        self.leader.get_or_insert_with(|| Identity::of(child.id()));
        self.children.push(child);
        Ok(Waiter { process })
    }

    /// The first process.
    pub fn identity(&self) -> Option<Identity> {
        self.leader
    }

    /// Windows has no way to ask a process that shares no console.
    pub fn stop(&self, _force: Force) {
        // SAFETY: the handle is open.
        unsafe { TerminateJobObject(raw(&self.job), 1) };
    }

    pub fn reap(&mut self) {
        self.children.clear();
        // What is still there was left on purpose, and may go on.
        let _ = self.end_with_supervisor(false);
    }

    /// Whether anything is left that these processes have started.
    pub fn is_alive(&self) -> bool {
        // SAFETY: a zeroed structure is valid. Its size is passed along.
        unsafe {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
            let result = QueryInformationJobObject(
                raw(&self.job),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            );
            result != 0 && info.ActiveProcesses > 0
        }
    }
}

/// Opening one does not wait for the other side.
pub fn is_named_pipe(_path: &Path) -> bool {
    false
}

/// Windows knows such files by their extension.
pub fn is_plain_script(_error: &io::Error) -> bool {
    false
}

/// Waits for one process in a thread of its own.
pub struct Waiter {
    process: OwnedHandle,
}

impl Waiter {
    pub fn wait(self) -> Exit {
        let mut code = 1;
        // SAFETY: the handle is open, and the call writes one number.
        unsafe {
            if WaitForSingleObject(raw(&self.process), INFINITE) == WAIT_OBJECT_0 {
                GetExitCodeProcess(raw(&self.process), &mut code);
            }
        }
        Exit::Code(code as i32)
    }
}

/// `STATUS_PIPE_BROKEN`. Most programs report an error of their own instead.
pub fn was_broken_pipe(exit: Exit) -> bool {
    exit == Exit::Code(0xC000_014B_u32 as i32)
}

/// Nothing to do: the job object has ended the processes with the supervisor.
pub fn end_group(_identity: Identity) {}

/// Whether this very process still runs.
pub fn is_running(identity: Identity) -> bool {
    start_time(identity.pid).is_some_and(|time| time == identity.start_time)
}

pub fn start_time(pid: u32) -> Option<u64> {
    // SAFETY: the handle is checked and closed, and the call writes four times.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let process = OwnedHandle::from_raw_handle(process);
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, ended, kernel, user] = &mut times;
        check(GetProcessTimes(raw(&process), created, ended, kernel, user)).ok()?;
        let [created, ended, ..] = times;
        let number =
            |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
        // A process that has ended stays known while someone has it open.
        (number(ended) == 0).then_some(number(created))
    }
}

/// The folder of temporary files belongs to the user, and so does the file.
pub fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

pub fn null_device() -> &'static Path {
    Path::new("NUL")
}

pub fn pipe() -> io::Result<(PipeReader, PipeWriter)> {
    io::pipe()
}

/// The two ends of the connection, for the supervisor.
pub fn own_streams() -> io::Result<(File, File)> {
    let from = io::stdin().as_handle().try_clone_to_owned()?;
    let to = io::stdout().as_handle().try_clone_to_owned()?;
    Ok((from.into(), to.into()))
}

/// The input of `ash` reaches the supervisor in the place of standard error,
/// because the other two streams are the connection.
pub fn stderr_as_stdin() -> io::Result<Stdio> {
    Ok(io::stderr().as_handle().try_clone_to_owned()?.into())
}

/// A new process inherits every handle that is marked for it, whether it is told
/// about it or not. Whoever reads the output of `ash` would wait for a process
/// that `ash` has left behind.
pub fn keep_streams_private() {
    for name in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: the handle is only marked, and only if there is one.
        unsafe {
            let handle = GetStdHandle(name);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
        }
    }
}

/// Nothing to do: a job object knows its processes, whoever their parent is.
pub fn adopt_orphans() {}

/// `ash` has started the supervisor with a console of its own.
pub fn detach_from_terminal() {
    if let Some(root) = std::env::var_os("SystemRoot") {
        let _ = std::env::set_current_dir(root);
    }
}

pub fn signal_name(signal: i32) -> String {
    format!("signal {signal}")
}

static MESSAGE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static TARGET: AtomicIsize = AtomicIsize::new(0);
static RECEIVED: AtomicI32 = AtomicI32::new(0);

/// Sends `message` when this process is told to stop, such as by Ctrl-C. The
/// second time ends it at once. Returns the number of the signal that Unix would
/// have sent, or 0.
pub fn on_stop_signal(to: &impl AsRawHandle, message: Vec<u8>) -> &'static AtomicI32 {
    *MESSAGE.lock().unwrap_or_else(PoisonError::into_inner) = message;
    TARGET.store(raw(to) as isize, Ordering::SeqCst);
    // SAFETY: the function lives as long as the process.
    unsafe { SetConsoleCtrlHandler(Some(handle), 1) };
    &RECEIVED
}

/// Runs in a thread of its own.
unsafe extern "system" fn handle(event: u32) -> i32 {
    let signal = match event {
        CTRL_C_EVENT | CTRL_BREAK_EVENT => 2,
        CTRL_CLOSE_EVENT => 1,
        _ => 15,
    };
    if RECEIVED.swap(signal, Ordering::SeqCst) != 0 {
        // The next handler, which ends the process.
        return 0;
    }
    let message = MESSAGE.lock().unwrap_or_else(PoisonError::into_inner);
    let to = TARGET.load(Ordering::SeqCst) as *mut c_void;
    let mut written = 0;
    // SAFETY: the buffer is as long as it says. A closed handle is an error.
    unsafe {
        let length = message.len() as u32;
        WriteFile(to, message.as_ptr(), length, &mut written, null_mut());
    }
    if event == CTRL_CLOSE_EVENT {
        // Windows ends the process once this returns.
        std::thread::sleep(std::time::Duration::from_secs(4));
    }
    1
}

/// Once the connection has ended, Ctrl-C ends `ash` as any other program.
pub fn reset_stop_signals() {
    // SAFETY: removes the function that was added.
    unsafe { SetConsoleCtrlHandler(Some(handle), 0) };
}
