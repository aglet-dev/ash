//! How sessions end: by `ash end`, or because nobody has used them for a long
//! time.
//!
//! What a session has run keeps its number and its log. The end first takes note
//! of the next number, so that whatever starts from then on is not touched. Only
//! then the commands with lower numbers are ended.
//!
//! If the logs are to go as well, the folder first gets another name, so that
//! whatever starts from then on is in a new one. If any of this is interrupted, a
//! later call goes on with it.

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
use crate::session::{Expired, Session, first_run, private_folder};
use crate::supervisor::{LAST_WAIT, STOP_GRACE, detached};

/// The hidden command that runs `main`.
pub const COMMAND: &str = "__sweep";

/// Logs are kept for a week.
const KEPT: Duration = Duration::from_secs(7 * 24 * 3600);
const SWEEP_EVERY: Duration = Duration::from_secs(600);
const SWEPT: &str = ".swept";
/// No session can have a name with this sign.
const ENDED: &str = "~ended-";
/// The same, for one with the logs that `ash` 0.6.1 has kept.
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
    /// How many are left, with the number of the latest.
    pub logs_kept: usize,
    pub latest: Option<u64>,
}

/// Ends everything that a session has started, and forgets the rest of it. The
/// logs stay for as long as those of any other run.
pub fn end(session: &Session) -> Result<Ended, Error> {
    if !session.exists() {
        return Ok(Ended::default());
    }
    let lock = session.lock()?;
    let limit = session.begin_anew(None)?;
    drop(lock);
    let records = records(&session.folder, limit);
    let stopped = stop_all(&session.folder, &records, limit);
    let logs = entries(&session.folder.join("logs")).filter(|log| is_whole(log));
    let logs: Vec<u64> = logs.filter_map(|log| run_of(&log)).collect();
    delete_if_unused(session)?;
    Ok(Ended {
        stopped,
        logs_deleted: 0,
        logs_kept: logs.len(),
        latest: logs.into_iter().max(),
    })
}

/// Without a log, there is nothing to keep.
fn delete_if_unused(session: &Session) -> Result<(), Error> {
    let is_unused = || {
        let state = session.state();
        let is_unused = state.is_ok_and(|state| state.is_unused() && state.expired.is_none());
        is_unused && session.is_empty()
    };
    if is_unused() {
        delete_if(session, is_unused)?;
    }
    Ok(())
}

/// Ends everything that a session has started, and deletes it with its logs.
pub fn delete(session: &Session) -> Result<Ended, Error> {
    delete_if(session, || true)
}

/// The same, if that still holds while no other call can use the session.
fn delete_if(session: &Session, holds: impl FnOnce() -> bool) -> Result<Ended, Error> {
    if !session.exists() {
        return Ok(Ended::default());
    }
    let lock = session.lock()?;
    if !holds() {
        return Ok(Ended::default());
    }
    let folder = rename(session)?;
    drop(lock);
    let stopped = stop_all(&folder, &records(&folder, ALL), ALL);
    let logs = entries(&folder.join("logs"));
    let logs_deleted = logs.filter(|log| is_whole(log)).count();
    delete_folder(&folder).map_err(|error| {
        let message = format!("cannot delete {}: {error}", folder.display());
        Error::new(ErrorCode::Session, message)
    })?;
    Ok(Ended {
        stopped,
        logs_deleted,
        ..Ended::default()
    })
}

/// Another process may delete the same folder, or have just made a file in it.
fn delete_folder(folder: &Path) -> io::Result<()> {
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
fn rename(session: &Session) -> Result<PathBuf, Error> {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_micros());
    let name = format!("{ENDED}{}-{now:x}", session.id);
    let folder = session.root.join(name);
    fs::rename(&session.folder, &folder).map_err(|error| {
        let message = format!("cannot end session {}: {error}", session.id);
        Error::new(ErrorCode::Session, message)
    })?;
    Ok(folder)
}

/// Ends a session that was unused for too long, and leaves a note of what it was
/// about. The slow part is left to another process.
pub fn expire(session: &Session, ttl: Option<Duration>) -> Result<(), Error> {
    if replace_with_note(session, ttl)? {
        start_sweeper(session);
    }
    Ok(())
}

/// Returns false if another call was faster.
fn replace_with_note(session: &Session, ttl: Option<Duration>) -> Result<bool, Error> {
    let _lock = session.lock()?;
    if !session.is_expired(ttl) {
        return Ok(false);
    }
    let Ok(state) = session.state() else {
        session.begin_anew(None)?;
        return Ok(true);
    };
    let ran = |record: &Record| {
        record.job.run >= state.first_run && (record.is_open() || !record.left().is_empty())
    };
    let stopped = records(&session.folder, ALL).into_iter().filter(ran);
    let stopped = stopped.map(|record| record.title()).collect();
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
        stopped,
        ttl_ms: ttl.map_or(state.ttl_ms, |ttl| ttl.as_millis() as u64),
    };
    let is_needed = note.cwd.is_some() || !note.slots.is_empty() || !note.stopped.is_empty();
    session.begin_anew(is_needed.then_some(note))?;
    Ok(true)
}

/// Those with a number below `limit`.
fn records(folder: &Path, limit: u64) -> Vec<Record> {
    let runs = folder.join("runs");
    let files = entries(&runs).filter(|path| path.extension().is_some_and(|name| name == "json"));
    let files = files.filter(|path| run_of(path).is_some_and(|run| run < limit));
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
    if log.extension().is_none_or(|name| name != "log") {
        return false;
    }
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

/// Stands for a limit that every number is below.
const ALL: u64 = u64::MAX;

/// Ends every command of these runs, which are all below that number, and what
/// they have left. Returns what that was.
fn stop_all(folder: &Path, records: &[Record], limit: u64) -> Vec<String> {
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
    let mut strays = strays(folder, &records.iter().map(ended).collect::<Vec<_>>());
    strays.retain(|(run, _)| *run < limit);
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
pub fn sweep_if_due(session: &Session) {
    let marker = session.root.join(SWEPT);
    if age(&marker).is_none_or(|age| age >= SWEEP_EVERY) && File::create(&marker).is_ok() {
        start_sweeper(session);
    }
}

fn start_sweeper(session: &Session) {
    let Ok(program) = process::own_program() else {
        return;
    };
    let mut command = Command::new(program);
    // Each session has its own limit, and this one is only for that of the call.
    command.arg(COMMAND).env_remove("ASH_SESSION_TTL");
    command.arg(&session.root);
    command.env_remove(process::MARK);
    command.stdin(Stdio::null());
    let sweeper = command.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    // It outlives a call of `ash`. Another program can run for long, and has to
    // take note of its end.
    if let Ok(mut sweeper) = sweeper
        && session.own_ttl.is_some()
    {
        thread::spawn(move || sweeper.wait());
    }
}

/// What fails is tried again later.
pub fn main() -> io::Result<()> {
    process::detach_from_terminal();
    // After the hidden command: the folder whose sessions to look at.
    let root = std::env::args_os().nth(2).map(PathBuf::from);
    let root = root.ok_or(io::ErrorKind::InvalidInput)?;
    private_folder(&root).map_err(io::Error::other)?;
    for folder in entries(&root).filter(|path| path.is_dir()) {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with(ENDED) {
            clear(&folder);
        } else if name.starts_with(ENDED_WITH_LOGS) {
            stop_all(&folder, &records(&folder, ALL), ALL);
            if age(&folder.join("logs")).is_none_or(|age| age >= KEPT) {
                clear(&folder);
            }
        } else {
            let session = Session {
                id: name.into_owned(),
                root: root.clone(),
                folder: folder.clone(),
                own_ttl: None,
                caller: None,
            };
            sweep(&session);
        }
    }
    Ok(())
}

fn clear(folder: &Path) {
    stop_all(folder, &records(folder, ALL), ALL);
    let _ = delete_folder(folder);
}

fn sweep(session: &Session) {
    if session.is_newer() {
        return;
    }
    if session.is_expired(None) {
        let _ = replace_with_note(session, None);
    } else if session.is_note_older_than(KEPT)
        && let Ok(_lock) = session.lock()
        && session.is_note_older_than(KEPT)
    {
        let _ = session.begin_anew(None);
    }
    // Those of a session that has expired, or whose end was interrupted
    if let Some(limit) = first_run(&session.folder) {
        let ended = records(&session.folder, limit);
        if !ended.is_empty() {
            stop_all(&session.folder, &ended, limit);
        }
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
        let is_needed = |run: u64| match session.load(run) {
            Some(record) => record.is_open() || !record.left().is_empty(),
            // A newer version knows whether it still runs, and cleans up as well.
            None => session.has_newer(run),
        };
        if !run_of(&file).is_some_and(is_needed) {
            let _ = fs::remove_file(&file);
        }
    }
    let _ = delete_if_unused(session);
}
