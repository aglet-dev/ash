use std::fs::{File, OpenOptions};
use std::io::{self, PipeReader, PipeWriter};
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use super::{Args, Exit, Force, Identity, Launch, MARK, Marked, WITNESS, spawn_lock};

/// A process group. Its first process gives it its number, and stays a zombie
/// until `reap`, so that nothing else can get that number meanwhile.
#[derive(Default)]
pub struct Group {
    children: Vec<Child>,
    leader: Option<i32>,
    /// Whether processes stay that are meant to go on. Known from the first `stop`
    /// on.
    spares: Option<bool>,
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

    /// Ends the processes, except those that are meant to go on. If a command that
    /// `ash` itself has started was given that wish, it is no process in the
    /// background, and neither is what it has started.
    pub fn stop(&mut self, force: Force) {
        let is_reaped = self.children.is_empty();
        if let Some(leader) = self.leader
            && (!is_reaped || self.is_alive())
        {
            let has_wish = |child: &Child| is_released(child.id());
            let spares = *self
                .spares
                .get_or_insert_with(|| !self.children.iter().any(has_wish));
            match spares {
                true => drop(stop_members(leader, force, &[])),
                false => stop(leader, force),
            }
        }
    }

    /// Ends those as well that are meant to go on, because one of them still has the
    /// output of the command.
    pub fn stop_all(&mut self, force: Force) {
        self.spares = Some(false);
        self.stop(force);
    }

    /// Whether anything is left that `stop` ends.
    pub fn has_to_end(&self) -> bool {
        self.is_alive()
            && (self.spares == Some(false)
                || self
                    .leader
                    .is_some_and(|leader| !to_end(leader as u32).is_empty()))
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

/// The same for the members that are not meant to go on. Returns those that were
/// asked, without those of `asked`, which get no signal.
fn stop_members(group: i32, force: Force, asked: &[Identity]) -> Vec<Identity> {
    let all = members(group as u32);
    let mut chosen = to_end(group as u32);
    if chosen.len() == all.len() && asked.is_empty() {
        // At once, so that none can start another one meanwhile.
        stop(group, force);
        return chosen;
    }
    chosen.retain(|member| !asked.contains(member));
    for member in &chosen {
        stop(-(member.pid as i32), force);
    }
    chosen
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

/// Ends groups whose supervisor has just gone. The first process of each is the
/// one that is known, or has ended: then the group still has its number.
pub fn end_groups(leaders: &[Identity], grace: Duration) {
    let is_reused =
        |leader: &Identity| start_time(leader.pid).is_some_and(|time| time != leader.start_time);
    std::thread::scope(|scope| {
        for leader in leaders.iter().filter(|leader| !is_reused(leader)) {
            scope.spawn(|| end_group(leader.pid, grace));
        }
    });
}

/// Whether the process is a descendant of this supervisor. That has begun a
/// session, whose number is that of the supervisor. The system gives the number
/// to no other process before the last member has ended.
pub fn is_from(process: Identity, supervisor: Identity) -> bool {
    // SAFETY: takes numbers only.
    let session = unsafe { libc::getsid(process.pid as i32) };
    let is_reused = start_time(supervisor.pid).is_some_and(|time| time != supervisor.start_time);
    session == supervisor.pid as i32 && !is_reused
}

/// Ends a group that belongs to a command of `ash` for sure, except the processes
/// in it that are meant to go on.
pub fn end_group(group: u32, grace: Duration) {
    let number = group as i32;
    if !group_exists(number) {
        return;
    }
    let is_whole = to_end(group).len() == members(group).len();
    if is_whole {
        stop(number, Force::Ask);
    }
    let mut asked = Vec::new();
    let start = Instant::now();
    let mut is_killed = false;
    loop {
        collect_orphans(number);
        let is_over = match is_whole {
            true => !group_exists(number),
            false => to_end(group).is_empty(),
        };
        if is_over || start.elapsed() > grace + Duration::from_secs(1) {
            return;
        }
        if !is_killed && start.elapsed() > grace {
            is_killed = true;
            asked.clear();
        }
        match (is_whole, is_killed) {
            (true, false) => {}
            (true, true) => stop(number, Force::Kill),
            // Others may have been started meanwhile.
            (false, _) => {
                let force = if is_killed { Force::Kill } else { Force::Ask };
                asked.extend(stop_members(number, force, &asked));
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The processes of a group that end with what `ash` ends: all, except those that
/// were started with `env -u ASH_RUN`. If the first one was, it is the command
/// itself, and the wish says nothing about what goes on without it.
pub fn to_end(group: u32) -> Vec<Identity> {
    let mut members = members(group);
    if !is_released(group) {
        members.retain(|member| !is_released(member.pid));
    }
    members
}

/// Whether the process was started with the wish that it goes on. `false` if
/// nobody can tell, as for the programs of macOS itself.
fn is_released(pid: u32) -> bool {
    let mut buffer = Vec::new();
    environment(pid, &mut buffer).is_some_and(|environment| {
        value_in(environment, WITNESS).is_some() && value_in(environment, MARK).is_none()
    })
}

/// The processes of a group, except those that have ended.
pub fn members(group: u32) -> Vec<Identity> {
    let member = |pid: u32| start_time(pid).map(|start_time| Identity { pid, start_time });
    group_pids(group as i32)
        .into_iter()
        .filter_map(member)
        .collect()
}

#[cfg(target_os = "linux")]
fn group_pids(group: i32) -> Vec<u32> {
    let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let pids = entries.filter_map(|entry| entry.file_name().to_str()?.parse().ok());
    // SAFETY: takes numbers only.
    pids.filter(|pid: &u32| unsafe { libc::getpgid(*pid as i32) } == group)
        .collect()
}

#[cfg(target_os = "macos")]
fn group_pids(group: i32) -> Vec<u32> {
    let mut pids = vec![0_i32; 1024];
    let size = size_of_val(&pids[..]) as i32;
    // SAFETY: the call writes at most `size` bytes to the array.
    let count = unsafe { libc::proc_listpgrppids(group, pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(count).unwrap_or(0));
    let pids = pids.into_iter().filter(|pid| *pid > 0);
    pids.map(|pid| pid as u32).collect()
}

/// The processes whose mark starts with this, apart from this one. `since` is a
/// process that is older than all of them.
pub fn marked(start: &str, since: Option<Identity>) -> Vec<Marked> {
    let own = std::process::id();
    let mut pids = all_pids();
    if let Some(since) = since.filter(|_| cfg!(target_os = "macos")) {
        // There, this is much faster than to read the variables.
        pids.retain(|pid| start_time(*pid).is_some_and(|time| time >= since.start_time));
    }
    let mut buffer = Vec::new();
    let marked = |pid: u32| {
        let mark = mark_in(environment(pid, &mut buffer)?)?;
        if pid == own || !mark.starts_with(start) {
            return None;
        }
        let start_time = start_time(pid)?;
        // SAFETY: takes numbers only.
        let group = unsafe { libc::getpgid(pid as i32) };
        Some(Marked {
            process: Identity { pid, start_time },
            group: u32::try_from(group).ok()?,
            name: name_of(pid),
            mark,
        })
    };
    pids.into_iter().filter_map(marked).collect()
}

/// Whether the process was started with this mark.
pub fn has_mark(pid: u32, mark: &str) -> bool {
    let mut buffer = Vec::new();
    let environment = environment(pid, &mut buffer);
    environment.and_then(mark_in).as_deref() == Some(mark)
}

fn mark_in(environment: &[u8]) -> Option<String> {
    String::from_utf8(value_in(environment, MARK)?.to_vec()).ok()
}

/// Looks for a variable among texts that each end with a zero.
fn value_in<'a>(environment: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let mut texts = environment.split(|byte| *byte == 0);
    texts.find_map(|text| text.strip_prefix(name.as_bytes())?.strip_prefix(b"="))
}

/// Overwrites the mark in the environment that this process was started with,
/// which others can read. The supervisor belongs to no command, not even to the
/// one that has called `ash`.
fn forget_mark() {
    let name = std::ffi::CString::new(MARK).expect("it has no zero");
    // SAFETY: the process has a single thread, and the text is its own.
    unsafe {
        let value = libc::getenv(name.as_ptr());
        if !value.is_null() {
            libc::memset(value.cast(), i32::from(b'-'), libc::strlen(value));
            libc::unsetenv(name.as_ptr());
        }
    }
}

#[cfg(target_os = "linux")]
fn all_pids() -> Vec<u32> {
    let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
    let pids = entries.filter_map(|entry| entry.file_name().to_str()?.parse().ok());
    pids.collect()
}

/// The variables that a process was started with. Nobody may read those of
/// another user.
#[cfg(target_os = "linux")]
fn environment(pid: u32, buffer: &mut Vec<u8>) -> Option<&[u8]> {
    use std::io::Read;

    buffer.clear();
    let mut file = File::open(format!("/proc/{pid}/environ")).ok()?;
    file.read_to_end(buffer).ok()?;
    Some(buffer)
}

#[cfg(target_os = "linux")]
fn name_of(pid: u32) -> String {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm"));
    name.unwrap_or_default().trim_end().to_owned()
}

/// Those of this user, since nobody may read the variables of others.
#[cfg(target_os = "macos")]
fn all_pids() -> Vec<u32> {
    // From `sys/proc_info.h`
    const PROC_UID_ONLY: u32 = 4;
    let mut pids = vec![0_i32; 16 * 1024];
    let size = size_of_val(&pids[..]) as i32;
    // SAFETY: the call writes at most `size` bytes to the array.
    let written = unsafe {
        let user = libc::geteuid();
        libc::proc_listpids(PROC_UID_ONLY, user, pids.as_mut_ptr().cast(), size)
    };
    pids.truncate(usize::try_from(written).unwrap_or(0) / size_of::<i32>());
    let pids = pids.into_iter().filter(|pid| *pid > 0);
    pids.map(|pid| pid as u32).collect()
}

/// The arguments and variables that a process was started with. Nobody may read
/// those of another user, and those of the programs of the system lack the
/// variables.
#[cfg(target_os = "macos")]
fn environment(pid: u32, buffer: &mut Vec<u8>) -> Option<&[u8]> {
    // As much as a program can be given. The system hands out empty memory
    // without writing to it.
    if buffer.is_empty() {
        *buffer = vec![0; 1 << 20];
    }
    let mut size = buffer.len();
    let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    // SAFETY: the call reads three numbers, and writes at most `size` bytes to
    // the buffer.
    let result = unsafe {
        let to = buffer.as_mut_ptr().cast();
        libc::sysctl(name.as_mut_ptr(), 3, to, &mut size, std::ptr::null_mut(), 0)
    };
    (result == 0).then(|| &buffer[..size])
}

#[cfg(target_os = "macos")]
fn name_of(pid: u32) -> String {
    let mut name = [0_u8; 256];
    // SAFETY: the call writes at most as many bytes as the array has.
    let length = unsafe { libc::proc_name(pid as i32, name.as_mut_ptr().cast(), 256) };
    let length = usize::try_from(length).unwrap_or(0).min(name.len());
    String::from_utf8_lossy(&name[..length]).into_owned()
}

/// Tells the time since the system has started from any other. `None` where the
/// start time of a process is a date, which never comes twice.
pub fn boot() -> Option<&'static str> {
    static BOOT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let read = || {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(id.trim_end().to_owned())
    };
    let boot = BOOT.get_or_init(|| read().filter(|_| cfg!(target_os = "linux")));
    boot.as_deref()
}

/// The program that this process runs, to start it again.
pub fn own_program() -> io::Result<std::path::PathBuf> {
    let program = std::env::current_exe()?;
    // Another version may have taken its place, which need not understand this
    // one.
    let own = Path::new("/proc/self/exe");
    Ok(match cfg!(target_os = "linux") && !program.exists() {
        true => own.to_owned(),
        false => program,
    })
}

/// Whether this very process still runs.
pub fn is_running(identity: Identity) -> bool {
    start_time(identity.pid).is_some_and(|time| time == identity.start_time)
}

#[cfg(target_os = "linux")]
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

/// A file that only its owner can read.
pub fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    options.open(path)
}

/// A file with this content and without a name, read from its start.
pub fn unnamed_file(path: &Path, content: &[u8]) -> io::Result<File> {
    use std::io::{Seek, Write};

    let _ = std::fs::remove_file(path);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true).mode(0o600);
    let mut file = options.open(path)?;
    // Before there is anything in it
    std::fs::remove_file(path)?;
    file.write_all(content)?;
    file.rewind()?;
    Ok(file)
}

/// Tells a folder from a later one with the same name. That can also get the
/// number of the first one, but not its time.
pub type FileId = (u64, u64, u64);

pub fn folder_id(path: &Path) -> Option<FileId> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;

        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        if let Some(id) = id_at(libc::AT_FDCWD, &name, 0) {
            return Some(id);
        }
    }
    id_of(&path.metadata().ok()?)
}

/// The same for a file that is open.
pub fn file_id(file: &File) -> Option<FileId> {
    #[cfg(target_os = "linux")]
    if let Some(id) = id_at(file.as_raw_fd(), c"", libc::AT_EMPTY_PATH) {
        return Some(id);
    }
    id_of(&file.metadata().ok()?)
}

/// With musl, the standard library does not tell when a file was created.
#[cfg(target_os = "linux")]
fn id_at(folder: libc::c_int, name: &std::ffi::CStr, flags: libc::c_int) -> Option<FileId> {
    // SAFETY: zeros are a value of this structure.
    let mut found: libc::statx = unsafe { std::mem::zeroed() };
    let wanted = libc::STATX_INO | libc::STATX_BTIME;
    // SAFETY: the name ends with a zero, and the call only writes the structure.
    let result = unsafe { libc::statx(folder, name.as_ptr(), flags, wanted, &mut found) };
    // An old container may refuse the call.
    if result != 0 {
        return None;
    }
    // Not every file system knows it.
    let is_known = found.stx_mask & libc::STATX_BTIME != 0;
    let time = Duration::new(found.stx_btime.tv_sec as u64, found.stx_btime.tv_nsec);
    let created = if is_known { time.as_nanos() as u64 } else { 0 };
    let device = libc::makedev(found.stx_dev_major, found.stx_dev_minor);
    Some((device, found.stx_ino, created))
}

fn id_of(metadata: &std::fs::Metadata) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;

    // Not every file system knows it.
    let created = metadata.created().ok();
    let created = created.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok());
    let created = created.map_or(0, |time| time.as_nanos() as u64);
    Some((metadata.dev(), metadata.ino(), created))
}

/// Whether the path still leads to the open file.
pub fn is_same_file(file: &File, path: &Path) -> bool {
    file_id(file).is_some_and(|id| folder_id(path) == Some(id))
}

/// Whether nobody can write to this pipe any more.
pub fn is_hung_up(pipe: &File) -> bool {
    let mut poll = libc::pollfd {
        fd: pipe.as_raw_fd(),
        // macOS only looks at a pipe if something is asked for.
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: the call reads and writes one structure.
    let count = unsafe { libc::poll(&mut poll, 1, 0) };
    count > 0 && poll.revents & libc::POLLHUP != 0
}

pub fn null_device() -> &'static Path {
    Path::new("/dev/null")
}

pub fn pipe() -> io::Result<(PipeReader, PipeWriter)> {
    let _lock = spawn_lock();
    io::pipe()
}

/// Another process that is a copy of this one.
pub struct Copy {
    pid: i32,
}

/// Goes on in a new process with `main`, which has these streams and nothing
/// else that belongs to this process. It is a child of this one.
///
/// # Safety
///
/// No other thread may exist: it could hold a lock that nobody in the copy would
/// ever release.
pub unsafe fn copy(streams: [OwnedFd; 3], main: fn() -> io::Result<()>) -> io::Result<Copy> {
    // SAFETY: the caller has seen to it.
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error()),
        0 => {
            forget_mark();
            let result = take_streams(streams).and_then(|()| main());
            // Nothing of the other process is cleaned up here.
            std::process::exit(i32::from(result.is_err()))
        }
        pid => Ok(Copy { pid }),
    }
}

/// Makes these the standard streams and closes what a program that is started
/// would not get.
fn take_streams(streams: [OwnedFd; 3]) -> io::Result<()> {
    let check = |result: i32| match result {
        -1 => Err(io::Error::last_os_error()),
        number => Ok(number),
    };
    // One may have the number of another already.
    let mut above = [0; 3];
    for (above, stream) in above.iter_mut().zip(&streams) {
        // SAFETY: takes numbers only.
        *above = check(unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) })?;
    }
    std::mem::forget(streams);
    for (number, above) in (0..).zip(above) {
        // SAFETY: takes numbers only. Whatever had the number was a stream of the
        // other process, which has its own.
        check(unsafe { libc::dup2(above, number) })?;
    }
    let open = std::fs::read_dir("/dev/fd")?.flatten();
    let open: Vec<i32> = open
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect();
    for number in open.into_iter().filter(|number| *number > 2) {
        // SAFETY: takes numbers only. Nobody uses them any more in this process.
        unsafe {
            let flags = libc::fcntl(number, libc::F_GETFD);
            if flags != -1 && flags & libc::FD_CLOEXEC != 0 {
                libc::close(number);
            }
        }
    }
    Ok(())
}

impl Copy {
    pub fn wait(&self) {
        // SAFETY: a null pointer stands for nothing to write to.
        while unsafe { libc::waitpid(self.pid, std::ptr::null_mut(), 0) } == -1
            && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted
        {}
    }

    pub fn kill(&self) {
        // SAFETY: takes numbers only. It is a child that nobody has waited for.
        unsafe { libc::kill(self.pid, libc::SIGKILL) };
    }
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
    #[cfg(target_os = "linux")]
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

/// Where the handler writes the number of a signal.
static NOTES: AtomicI32 = AtomicI32::new(-1);

/// Signals that tell `ash` to stop.
pub const STOP_SIGNALS: [i32; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
/// Tells a supervisor to stop everything.
pub const STOP_ALL: i32 = libc::SIGTERM;
/// Tells a supervisor to look which of its jobs have to stop.
pub const STOP_SOME: i32 = libc::SIGUSR1;

/// From now on, these signals do not end this process. Each arrives as a byte
/// with its number. To be called once. One that the caller has chosen to ignore,
/// such as with `nohup`, stays ignored if `may_ignore` is set.
pub fn watch_signals(signals: &[i32], may_ignore: bool) -> io::Result<PipeReader> {
    use std::os::fd::IntoRawFd;

    let (notes, to) = pipe()?;
    NOTES.store(OwnedFd::from(to).into_raw_fd(), Ordering::SeqCst);
    for signal in signals {
        // SAFETY: the handler only uses an atomic and `write`, which a handler
        // may use.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(*signal, std::ptr::null(), &mut old);
            if may_ignore && old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut new: libc::sigaction = std::mem::zeroed();
            new.sa_sigaction = take_note as extern "C" fn(i32) as usize;
            new.sa_flags = libc::SA_RESTART;
            libc::sigaction(*signal, &new, std::ptr::null_mut());
        }
    }
    Ok(notes)
}

extern "C" fn take_note(signal: i32) {
    let note = signal as u8;
    // SAFETY: may be called in a handler. The interrupted code keeps its error.
    unsafe {
        let error = error_number();
        let saved = *error;
        libc::write(NOTES.load(Ordering::SeqCst), (&raw const note).cast(), 1);
        *error = saved;
    }
}

#[cfg(target_os = "linux")]
unsafe fn error_number() -> *mut i32 {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__errno_location() }
}

#[cfg(target_os = "macos")]
unsafe fn error_number() -> *mut i32 {
    // SAFETY: always valid for the calling thread.
    unsafe { libc::__error() }
}

/// These signals end this process again, as any other program.
pub fn stop_watching(signals: &[i32]) {
    for signal in signals {
        // SAFETY: only takes away the handler, and leaves an ignored signal.
        unsafe {
            let mut old: libc::sigaction = std::mem::zeroed();
            libc::sigaction(*signal, std::ptr::null(), &mut old);
            if old.sa_sigaction != libc::SIG_IGN {
                libc::signal(*signal, libc::SIG_DFL);
            }
        }
    }
}

pub fn kill(process: Identity) {
    signal(process, libc::SIGKILL);
}

/// Sends a signal to this very process, or to none.
pub fn signal(to: Identity, signal: i32) -> bool {
    // SAFETY: takes numbers only.
    is_running(to) && unsafe { libc::kill(to.pid as i32, signal) } == 0
}
