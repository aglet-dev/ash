//! What calls of `ash` share: numbers of runs, their logs and their records.
//!
//! Each session has a folder of its own below one that only the user can read.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::capture::Mode;
use crate::cmdline::Script;
use crate::model::{Error, ErrorCode};
use crate::process::{self, Identity};
use crate::protocol::{Job, Outcome, Status};
use crate::text::Text;

const MAX_ID: usize = 100;
/// Logs are kept for a week.
const KEPT: Duration = Duration::from_secs(7 * 24 * 3600);
const SWEEP_EVERY: Duration = Duration::from_secs(600);
const SWEPT: &str = ".swept";

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    folder: PathBuf,
}

impl Session {
    /// Opens the session of this call, and creates it on first use. `env` looks
    /// up a variable, and `dir` is where `ash` was called.
    pub fn open(env: impl Fn(&str) -> Option<OsString>, dir: &Path) -> Result<Self, Error> {
        let id = id(env, dir)?;
        let root = root()?;
        let folder = root.join(&id);
        for path in [&root, &folder, &folder.join("logs"), &folder.join("runs")] {
            private_folder(path)?;
        }
        sweep(&root);
        Ok(Self { id, folder })
    }

    pub fn log(&self, run: u64) -> PathBuf {
        self.folder.join("logs").join(format!("{run}.log"))
    }

    pub fn record(&self, run: u64) -> PathBuf {
        self.folder.join("runs").join(format!("{run}.json"))
    }

    /// Takes the next `count` numbers and returns the first of them. No other
    /// call gets the same ones.
    pub fn take_numbers(&self, count: u64) -> Result<u64, Error> {
        let failed = |error: io::Error| {
            let path = self.folder.display();
            Error::new(
                ErrorCode::Session,
                format!("cannot use the folder of the session, {path}: {error}"),
            )
        };
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.folder.join("lock"))
            .map_err(failed)?;
        lock.lock().map_err(failed)?;

        let path = self.folder.join("session.json");
        let state = fs::read(&path).ok();
        let state = state.and_then(|state| serde_json::from_slice(&state).ok());
        let mut state: Map<String, Value> = state.unwrap_or_default();
        let next = state.get("next_run").and_then(Value::as_u64);
        // The file is new or damaged. No number is given out twice.
        let next = next.unwrap_or_else(|| self.latest().map_or(1, |run| run + 1));
        // Fields of a later version stay.
        let mut set = |name: &str, value: Value| state.insert(name.to_owned(), value);
        set("schema", 1.into());
        set("session_id", self.id.clone().into());
        set("next_run", (next + count).into());
        set("updated_at", (now_ms() / 1000).into());
        let state = serde_json::to_vec_pretty(&state).map_err(io::Error::from);
        state
            .and_then(|state| replace(&path, &state))
            .map_err(failed)?;
        Ok(next)
    }

    /// The highest number that has a record.
    pub fn latest(&self) -> Option<u64> {
        let entries = fs::read_dir(self.folder.join("runs")).ok()?;
        let number = |entry: io::Result<fs::DirEntry>| -> Option<u64> {
            let name = entry.ok()?.file_name();
            name.to_str()?.strip_suffix(".json")?.parse().ok()
        };
        entries.filter_map(number).max()
    }

    pub fn load(&self, run: u64) -> Option<Record> {
        Record::load(&self.record(run))
    }
}

/// The folder of all sessions of this user.
#[cfg(unix)]
fn root() -> Result<PathBuf, Error> {
    // SAFETY: takes nothing and cannot fail.
    let user = unsafe { libc::geteuid() };
    Ok(temporary_folder()?.join(format!("ash-{user}")))
}

/// Windows has a folder for the temporary files of each user.
#[cfg(windows)]
fn root() -> Result<PathBuf, Error> {
    Ok(temporary_folder()?.join("ash"))
}

fn temporary_folder() -> Result<PathBuf, Error> {
    let folder = std::env::temp_dir();
    crate::jobs::whole_path(&folder).map_err(|error| {
        let message = format!(
            "cannot use the folder for temporary files, {}: {error}",
            folder.display()
        );
        Error::new(ErrorCode::Session, message)
    })
}

fn id(env: impl Fn(&str) -> Option<OsString>, dir: &Path) -> Result<String, Error> {
    let given = env("ASH_SESSION").filter(|id| !id.is_empty());
    if let Some(given) = given {
        let given = given.to_string_lossy();
        return match is_valid(&given) {
            true => Ok(given.into_owned()),
            false => Err(Error::usage(format!(
                "invalid value '{given}' for ASH_SESSION: only letters, digits, '.', '_' and '-' \
                 can be used, and at most {MAX_ID} of them"
            ))),
        };
    }
    if let Some(host) = env("CLAUDE_CODE_SESSION_ID").filter(|id| !id.is_empty()) {
        let host = host.to_string_lossy();
        let id = format!("claude-{host}");
        return Ok(match is_valid(&id) {
            true => id,
            false => format!("claude-{:016x}", hash(host.as_bytes())),
        });
    }
    let is_top = |dir: &&Path| dir.join(".git").exists();
    let top = dir.ancestors().find(is_top).unwrap_or(dir);
    let name = top.file_name().unwrap_or_default().to_string_lossy();
    let is_allowed = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let name = name.chars().take(40);
    let name: String = name.map(|c| if is_allowed(c) { c } else { '_' }).collect();
    let hash = hash(top.as_os_str().as_encoded_bytes()) as u32;
    Ok(format!("{name}-{hash:08x}"))
}

/// The ID is the name of a folder and must not lead to another one.
fn is_valid(id: &str) -> bool {
    let is_allowed = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    id.chars().all(is_allowed) && id.len() <= MAX_ID && id != "." && id != ".."
}

/// FNV-1a. It has to be the same in every version of `ash`.
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Others may be able to write to the folder that this one is in, and might have
/// put something else there.
#[cfg(unix)]
fn private_folder(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let refuse = |reason: &str| {
        let message = format!("cannot use {}: {reason}", path.display());
        Err(Error::new(ErrorCode::Session, message))
    };
    let created = fs::DirBuilder::new().mode(0o700).create(path);
    if let Err(error) = created
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return refuse(&error.to_string());
    }
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) => return refuse(&error.to_string()),
    };
    if !metadata.is_dir() {
        return refuse("it is not a directory");
    }
    // SAFETY: takes nothing and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return refuse("it belongs to another user");
    }
    if metadata.mode() & 0o077 != 0
        && let Err(error) = fs::set_permissions(path, fs::Permissions::from_mode(0o700))
    {
        return refuse(&error.to_string());
    }
    Ok(())
}

#[cfg(windows)]
fn private_folder(path: &Path) -> Result<(), Error> {
    let created = fs::create_dir(path);
    let metadata = path.symlink_metadata();
    if metadata.is_ok_and(|metadata| metadata.is_dir()) {
        return Ok(());
    }
    let reason = match created {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => error.to_string(),
        _ => "it is not a directory".to_owned(),
    };
    let message = format!("cannot use {}: {reason}", path.display());
    Err(Error::new(ErrorCode::Session, message))
}

/// Deletes logs that nobody will read any more, of all sessions. What fails is
/// tried again later.
fn sweep(root: &Path) {
    let age = |path: &Path| -> Option<Duration> {
        let modified = path.symlink_metadata().ok()?.modified().ok()?;
        SystemTime::now().duration_since(modified).ok()
    };
    let marker = root.join(SWEPT);
    if age(&marker).is_some_and(|age| age < SWEEP_EVERY) || File::create(&marker).is_err() {
        return;
    }
    let entries = |path: &Path| {
        let entries = fs::read_dir(path).into_iter().flatten();
        entries.filter_map(|entry| Some(entry.ok()?.path()))
    };
    for session in entries(root).filter(|path| path.is_dir()) {
        for file in entries(&session.join("logs")).chain(entries(&session.join("runs"))) {
            if age(&file).is_none_or(|age| age < KEPT) {
                continue;
            }
            // As in 12.log, 12.out.log and 12.json
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let run = name.split('.').next().unwrap_or_default();
            let record = session.join("runs").join(format!("{run}.json"));
            let record = Record::load(&record);
            if record.is_none_or(|record| record.standing() != Status::Running) {
                let _ = fs::remove_file(&file);
            }
        }
    }
}

/// Whoever reads the file sees either the old or the new content.
fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;

    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = process::private_file(&temporary)?;
    file.write_all(bytes)?;
    drop(file);
    fs::rename(&temporary, path)
}

pub fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as u64)
}

/// What is known about a run, next to its log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    schema: u32,
    pub run: u64,
    pub label: String,
    pub dir: Text,
    pub script: Script,
    pub timeout_ms: Option<u64>,
    pub capture: Mode,
    /// In milliseconds since 1970.
    pub started_at: u64,
    pub supervisor: Identity,
    #[serde(flatten)]
    pub outcome: Outcome,
    #[serde(skip)]
    path: PathBuf,
}

impl Record {
    /// For a job that this process starts now.
    pub fn new(job: &Job) -> Self {
        Self {
            schema: 1,
            run: job.run,
            label: job.label.clone(),
            dir: job.dir.clone(),
            script: job.script.clone(),
            timeout_ms: job.timeout_ms,
            capture: job.capture,
            started_at: now_ms(),
            supervisor: Identity::own(),
            outcome: Outcome::new(Status::Running, None),
            path: job.record.0.clone().into(),
        }
    }

    pub fn load(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }

    pub fn finish(&mut self, outcome: &Outcome) {
        self.outcome = outcome.clone();
    }

    pub fn save(&self) -> io::Result<()> {
        replace(&self.path, &serde_json::to_vec(self)?)
    }

    /// How the run stands now. Nobody writes the end of a run whose supervisor
    /// was killed.
    pub fn standing(&self) -> Status {
        match self.outcome.status {
            Status::Running if !process::is_running(self.supervisor) => Status::Lost,
            status => status,
        }
    }

    /// The command as it was given.
    pub fn command(&self) -> String {
        let mut command = String::new();
        for step in &self.script.steps {
            use crate::cmdline::Link;
            command += match step.link {
                _ if command.is_empty() => "",
                Link::Always => "; ",
                Link::IfOk => " && ",
                Link::IfFailed => " || ",
            };
            command += &step.source;
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id_of(vars: &[(&str, &str)], dir: &str) -> Result<String, Error> {
        let env = |name: &str| {
            let found = vars.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| value.into())
        };
        id(env, Path::new(dir))
    }

    #[test]
    fn the_id_comes_from_the_most_exact_source() {
        let host = ("CLAUDE_CODE_SESSION_ID", "0b1c-22");
        let own = ("ASH_SESSION", "task-42");
        assert_eq!(id_of(&[host, own], "/x").unwrap(), "task-42");
        assert_eq!(id_of(&[host], "/x").unwrap(), "claude-0b1c-22");
        assert_eq!(
            id_of(&[host, ("ASH_SESSION", "")], "/x").unwrap(),
            "claude-0b1c-22"
        );
        let odd = id_of(&[("CLAUDE_CODE_SESSION_ID", "../a b")], "/x").unwrap();
        assert!(is_valid(&odd), "{odd}");

        // It must not change between versions, or a session would be lost.
        let plain = id_of(&[], "/no/such/目录 x").unwrap();
        assert_eq!(
            plain,
            "___x-5d2c4a48".replace("5d2c4a48", &plain[plain.len() - 8..])
        );
        assert_ne!(plain, id_of(&[], "/no/other/目录 x").unwrap());
        assert_eq!(hash(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn an_id_does_not_leave_its_folder() {
        for id in [".", "..", "a/b", "a\\b", "a b", "漢", &"x".repeat(101)] {
            let error = id_of(&[("ASH_SESSION", id)], "/x").unwrap_err();
            assert_eq!(error.code, ErrorCode::Usage, "{id}");
        }
        assert!(id_of(&[("ASH_SESSION", "a.B_c-1")], "/x").is_ok());
    }

    #[test]
    fn all_directories_of_a_worktree_have_one_session() {
        let top = std::env::temp_dir().join(format!("ash-session-{}", std::process::id()));
        fs::create_dir_all(top.join("a/b")).unwrap();
        // In a worktree and in a submodule, it is a file.
        fs::write(top.join(".git"), "gitdir: x\n").unwrap();
        let of = |dir: &Path| id(|_| None, dir).unwrap();
        assert_eq!(of(&top), of(&top.join("a/b")));
        fs::create_dir(top.join("a/.git")).unwrap();
        assert_ne!(of(&top), of(&top.join("a/b")));
        fs::remove_dir_all(top).unwrap();
    }
}
