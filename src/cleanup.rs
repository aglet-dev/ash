//! How sessions end: by `ash end`, or because nobody has used them for a long
//! time.
//!
//! A session that ends first gets another name, so that whatever starts from
//! then on belongs to a new one. Only then its commands are ended and its files
//! deleted. If that is interrupted, a later call goes on with it.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use crate::model::{Error, ErrorCode};
use crate::process::{self, Identity};
use crate::protocol::{Left, Status};
use crate::record::Record;
use crate::session::{Expired, Session, private_folder};
use crate::supervisor::{LAST_WAIT, STOP_GRACE, detached};

/// The hidden command that runs `main`.
pub const COMMAND: &str = "__sweep";

/// Logs are kept for a week.
const KEPT: Duration = Duration::from_secs(7 * 24 * 3600);
const SWEEP_EVERY: Duration = Duration::from_secs(600);
const SWEPT: &str = ".swept";
/// No session can have a name with this sign.
const ENDED: &str = "~ended-";
/// The same, for one whose logs somebody still wants to read.
const ENDED_WITH_LOGS: &str = "~logs-";

/// Time since a file or a folder was changed.
pub fn age(path: &Path) -> Option<Duration> {
    let modified = path.symlink_metadata().ok()?.modified().ok()?;
    SystemTime::now().duration_since(modified).ok()
}

/// What `ash end` has done.
#[derive(Debug, Default)]
pub struct Ended {
    /// Names of jobs, or numbers of runs.
    pub stopped: Vec<String>,
    pub logs_deleted: usize,
    /// The folder of the logs of failures, if any were kept.
    pub logs_kept: Option<PathBuf>,
}

/// Ends everything that a session has started, and deletes it.
pub fn end(session: &Session, keeps_logs: bool) -> Result<Ended, Error> {
    end_if(session, keeps_logs, || true)
}

/// The same, if that still holds while no other call can use the session.
fn end_if(
    session: &Session,
    keeps_logs: bool,
    holds: impl FnOnce() -> bool,
) -> Result<Ended, Error> {
    if !session.exists() {
        return Ok(Ended::default());
    }
    let lock = session.lock()?;
    if !holds() {
        return Ok(Ended::default());
    }
    let prefix = if keeps_logs { ENDED_WITH_LOGS } else { ENDED };
    let folder = rename(session, prefix)?;
    drop(lock);
    let records = records(&folder);
    let mut ended = Ended {
        stopped: stop_all(&folder, &records),
        ..Ended::default()
    };
    let is_log = |path: &PathBuf| path.extension().is_some_and(|name| name == "log");
    let logs: Vec<PathBuf> = entries(&folder.join("logs")).filter(is_log).collect();
    if keeps_logs {
        let failed = records.iter().filter(|record| record.has_failed());
        let failed: Vec<u64> = failed.map(|record| record.job.run).collect();
        for log in &logs {
            if run_of(log).is_some_and(|run| failed.contains(&run)) {
                ended.logs_kept = Some(folder.join("logs"));
            } else if fs::remove_file(log).is_ok() {
                ended.logs_deleted += usize::from(is_whole(log));
            }
        }
        if ended.logs_kept.is_some() {
            return Ok(ended);
        }
    } else {
        ended.logs_deleted = logs.iter().filter(|log| is_whole(log)).count();
    }
    delete(&folder).map_err(|error| {
        let message = format!("cannot delete {}: {error}", folder.display());
        Error::new(ErrorCode::Session, message)
    })?;
    Ok(ended)
}

/// Another process may delete the same folder, or have just made a file in it.
fn delete(folder: &Path) -> io::Result<()> {
    let mut tries = 20;
    loop {
        match fs::remove_dir_all(folder) {
            Err(_) if !folder.exists() => return Ok(()),
            Err(_) if tries > 0 => tries -= 1,
            result => return result,
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Gives the folder of a session another name. The caller has the lock.
fn rename(session: &Session, prefix: &str) -> Result<PathBuf, Error> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_micros());
    let name = format!("{prefix}{}-{now:x}", session.id);
    let folder = session.root.join(name);
    fs::rename(&session.folder, &folder).map_err(|error| {
        let message = format!("cannot end session {}: {error}", session.id);
        Error::new(ErrorCode::Session, message)
    })?;
    Ok(folder)
}

/// Puts a note in the place of a session that was unused for too long. The slow
/// part is left to another process.
pub fn expire(session: &Session, ttl: Option<Duration>) -> Result<(), Error> {
    if replace_with_note(session, ttl)?.is_some() {
        start_sweeper();
    }
    Ok(())
}

/// Returns the folder that is left to clean up, or `None` if another call was
/// faster.
fn replace_with_note(session: &Session, ttl: Option<Duration>) -> Result<Option<PathBuf>, Error> {
    let _lock = session.lock()?;
    if !session.is_expired(ttl) {
        return Ok(None);
    }
    let state = session.state().ok();
    let folder = rename(session, ENDED)?;
    let Some(state) = state else {
        return Ok(Some(folder));
    };
    let ran = |record: &Record| record.is_open() || !record.left().is_empty();
    let stopped = records(&folder).into_iter().filter(ran);
    let slots = state.slots.into_iter();
    let (cwd, env) = match state.current {
        Some(position) => (Some(position.cwd), position.env),
        None => Default::default(),
    };
    let note = Expired {
        env: env.names(),
        env_files: env.paths(),
        cwd,
        slots: slots.map(|(name, slot)| (name, slot.dir)).collect(),
        stopped: stopped.map(|record| record.title()).collect(),
        ttl_ms: ttl.map_or(state.ttl_ms, |ttl| ttl.as_millis() as u64),
    };
    if note.cwd.is_some() || !note.slots.is_empty() || !note.stopped.is_empty() {
        session.leave_note(note)?;
    }
    Ok(Some(folder))
}

fn records(folder: &Path) -> Vec<Record> {
    let runs = folder.join("runs");
    let files = entries(&runs).filter(|path| path.extension().is_some_and(|name| name == "json"));
    let mut records: Vec<Record> = files.filter_map(|path| Record::load(&path)).collect();
    records.sort_by_key(|record| record.job.run);
    records
}

fn entries(folder: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    entries.map(|entry| entry.path())
}

/// Whether this is the log of a run, and not a part of one.
fn is_whole(log: &Path) -> bool {
    let name = log.file_stem().and_then(|name| name.to_str());
    name.is_some_and(|name| name.parse::<u64>().is_ok())
}

/// The number in a name such as `12.log`, `12.out.log` and `12.json`.
fn run_of(file: &Path) -> Option<u64> {
    let name = file.file_name()?.to_str()?;
    name.split('.').next()?.parse().ok()
}

/// Processes with the mark of a session that no record knows: what a daemon has
/// started after its command had ended. With the number of the run.
pub fn strays(folder: &Path, records: &[Record]) -> Vec<(u64, Left)> {
    let Some(id) = process::folder_id(folder) else {
        return Vec::new();
    };
    let start = process::mark_of(id, 0);
    let start = start.trim_end_matches('0');
    let marked = process::marked(start, None);
    if marked.is_empty() {
        return Vec::new();
    }
    let mut known: HashSet<u32> = HashSet::new();
    let mut open: HashSet<u64> = HashSet::new();
    for record in records {
        known.extend(record.left().iter().map(|left| left.group));
        if record.is_open() {
            known.extend(record.groups.iter().map(|leader| leader.pid));
            open.insert(record.job.run);
        }
    }
    let left = detached(marked, Identity::own(), |group| known.contains(&group));
    let left = left.into_iter().filter_map(|left| {
        let mark = &left.detached.as_ref()?.mark;
        Some((mark.strip_prefix(start)?.parse().ok()?, left))
    });
    // A command that still runs has not left anything yet.
    left.filter(|(run, _)| !open.contains(run)).collect()
}

/// Ends every command of the runs in this folder, and what they have left.
/// Returns what that was.
fn stop_all(folder: &Path, records: &[Record]) -> Vec<String> {
    let open: Vec<&Record> = records.iter().filter(|record| record.is_open()).collect();
    // One supervisor can have several.
    let mut supervisors: BTreeMap<u32, (Identity, Vec<Identity>)> = BTreeMap::new();
    for record in &open {
        let pid = record.supervisor.pid;
        let entry = supervisors.entry(pid);
        let (_, groups) = entry.or_insert((record.supervisor, Vec::new()));
        groups.extend(&record.groups);
    }
    let left = records.iter().filter(|record| !record.is_open());
    let left = left.filter(|record| !record.left().is_empty());
    let left: Vec<&Record> = left.collect();
    thread::scope(|scope| {
        for (supervisor, groups) in supervisors.values() {
            scope.spawn(|| {
                process::signal(*supervisor, process::STOP_ALL);
                if !wait_for_end(*supervisor, STOP_GRACE + LAST_WAIT + LAST_WAIT) {
                    process::kill(*supervisor);
                    process::end_groups(groups, Duration::ZERO);
                }
            });
        }
        for record in &left {
            scope.spawn(|| end_left(record, STOP_GRACE));
        }
    });
    // What is still there now belongs to nobody any more.
    let ended = |record: &Record| {
        let mut record = record.clone();
        record.outcome.status = Status::Stopped;
        record
    };
    let strays = strays(folder, &records.iter().map(ended).collect::<Vec<_>>());
    end_groups(strays.iter().map(|(_, left)| left), STOP_GRACE);
    let mut stopped: Vec<&Record> = open.into_iter().chain(left).collect();
    let runs: HashSet<u64> = strays.iter().map(|(run, _)| *run).collect();
    let is_new = |record: &&Record| {
        let is_known = stopped.iter().any(|other| other.job.run == record.job.run);
        runs.contains(&record.job.run) && !is_known
    };
    let more: Vec<&Record> = records.iter().filter(is_new).collect();
    stopped.extend(more);
    stopped.sort_by_key(|record| record.job.run);
    stopped.into_iter().map(Record::title).collect()
}

/// Ends what a command has left running.
pub fn end_left(record: &Record, grace: Duration) {
    end_groups(record.left().iter(), grace);
}

pub fn end_groups<'a>(left: impl Iterator<Item = &'a Left>, grace: Duration) {
    thread::scope(|scope| {
        for left in left {
            scope.spawn(move || process::end_group(left.group, grace));
        }
    });
}

/// Returns false if the process is still there after so much time.
fn wait_for_end(process: Identity, limit: Duration) -> bool {
    let start = Instant::now();
    while process::is_running(process) {
        if start.elapsed() > limit {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

// ----- Of all sessions -----

/// Looks for what nobody needs any more, once in a while and in a process of its
/// own.
pub fn sweep_if_due(root: &Path) {
    let marker = root.join(SWEPT);
    if age(&marker).is_none_or(|age| age >= SWEEP_EVERY) && File::create(&marker).is_ok() {
        start_sweeper();
    }
}

fn start_sweeper() {
    let Ok(program) = std::env::current_exe() else {
        return;
    };
    let mut command = Command::new(program);
    // Each session has its own limit, and this one is only for that of the call.
    command.arg(COMMAND).env_remove("ASH_SESSION_TTL");
    command.env_remove(process::MARK);
    command.stdin(Stdio::null());
    #[allow(clippy::zombie_processes, reason = "it outlives this process")]
    let _ = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// What fails is tried again later.
pub fn main() -> io::Result<()> {
    process::detach_from_terminal();
    let root = crate::session::root().map_err(io::Error::other)?;
    private_folder(&root).map_err(io::Error::other)?;
    for folder in entries(&root).filter(|path| path.is_dir()) {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with(ENDED) {
            clear(&folder);
        } else if name.starts_with(ENDED_WITH_LOGS) {
            stop_all(&folder, &records(&folder));
            if age(&folder.join("logs")).is_none_or(|age| age >= KEPT) {
                clear(&folder);
            }
        } else {
            let session = Session {
                id: name.into_owned(),
                root: root.clone(),
                folder: folder.clone(),
            };
            sweep(&session);
        }
    }
    Ok(())
}

fn clear(folder: &Path) {
    stop_all(folder, &records(folder));
    let _ = delete(folder);
}

fn sweep(session: &Session) {
    if session.is_expired(None) {
        if let Ok(Some(folder)) = replace_with_note(session, None) {
            clear(&folder);
        }
        return;
    }
    if session.is_note_older_than(KEPT) {
        let _ = end_if(session, false, || session.is_note_older_than(KEPT));
        return;
    }
    if let Ok(state) = session.state() {
        let is_gone = |run: &u64| !session.record(*run).exists();
        if state.jobs.values().any(is_gone) {
            let _ = session.update(|state| {
                state.jobs.retain(|_, run| !is_gone(run));
                Ok(())
            });
        }
    }
    let folders = ["logs", "runs"].map(|name| session.folder.join(name));
    for file in folders.iter().flat_map(|folder| entries(folder)) {
        if age(&file).is_none_or(|age| age < KEPT) {
            continue;
        }
        let record = run_of(&file).and_then(|run| session.load(run));
        let is_needed = |record: Record| record.is_open() || !record.left().is_empty();
        if !record.is_some_and(is_needed) {
            let _ = fs::remove_file(&file);
        }
    }
}
