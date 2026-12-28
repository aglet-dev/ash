//! What calls of `ash` share: the directory that was chosen, names for others,
//! numbers of runs, their logs and their records.
//!
//! Each session has a folder of its own below one that only the user can read.
//! Its end forgets everything but the runs, whose logs stay for a while. So the
//! numbers go on, and one never means two runs. How a session ends is in
//! `cleanup`.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::cleanup;
use crate::client::Input;
use crate::config::{DEFAULT_SESSION_TTL, session_ttl, variable};
use crate::model::{Error, ErrorCode};
use crate::process::{self, FileId};
use crate::protocol::{Job, Left};
use crate::record::{self, FORMAT, Record};
use crate::targets::{Env, Origin, Place};
use crate::text::{Text, ash};
use crate::voice;

const MAX_ID: usize = 100;
const STATE: &str = "session.json";
pub const LOCK: &str = "lock";
/// How often a session may end while a call wants to use it.
const LOCK_TRIES: usize = 1000;

/// What `session.json` holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct State {
    schema: u32,
    pub session_id: String,
    /// What `ash use` has chosen last, from wherever. Versions before 0.6.5 only know
    /// this one, and see `older`.
    #[serde(default)]
    current: Option<Position>,
    /// Where `ash use -` goes back to from there.
    #[serde(default)]
    previous: Option<Position>,
    /// What it has chosen in each workspace, the latest at the end.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    choices: Vec<Choice>,
    #[serde(default)]
    pub slots: BTreeMap<String, Slot>,
    pub next_run: u64,
    /// Runs with a lower number are from before the last end of the session. They
    /// only have their logs.
    #[serde(default)]
    pub first_run: u64,
    /// The run that each name of a job stands for.
    #[serde(default)]
    pub jobs: BTreeMap<String, u64>,
    /// Set in place of everything else once the session has expired.
    #[serde(default)]
    pub expired: Option<Expired>,
    /// Time without any call after which the session expires. 0 for never. The
    /// other sessions of the user go by it too when they clean up.
    #[serde(default = "default_ttl_ms")]
    pub ttl_ms: u64,
    /// What a newer version keeps here. This one only hands it on.
    #[serde(flatten)]
    others: serde_json::Map<String, serde_json::Value>,
    /// The workspace of the call that has read this, if it came from one.
    #[serde(skip)]
    caller: Option<Text>,
}

fn default_ttl_ms() -> u64 {
    DEFAULT_SESSION_TTL.as_millis() as u64
}

/// A directory with the variables that commands in it get.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    pub cwd: Text,
    /// The name by which it was chosen.
    pub cwd_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Env::is_empty")]
    pub env: Env,
}

/// What `ash use` has chosen in a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Choice {
    /// All calls from outside of any repository share one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller: Option<Text>,
    current: Position,
    /// Where `ash use -` goes back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous: Option<Position>,
}

impl Choice {
    fn lose(self) -> Lost {
        Lost {
            caller: self.caller,
            env: self.current.env.names(),
            env_files: self.current.env.paths(),
            cwd: self.current.cwd,
        }
    }
}

/// A directory with a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slot {
    pub dir: Text,
    #[serde(default, skip_serializing_if = "Env::is_empty")]
    pub env: Env,
}

/// What an expired session was about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expired {
    pub cwd: Option<Text>,
    /// Names of variables, whose values are gone.
    pub env: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_files: Vec<String>,
    pub slots: BTreeMap<String, Text>,
    /// Jobs that ran until then.
    pub stopped: Vec<String>,
    pub ttl_ms: u64,
    /// What was chosen in each workspace, while `cwd` is what was chosen last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    choices: Vec<Lost>,
}

/// A choice of an expired session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Lost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caller: Option<Text>,
    cwd: Text,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    env: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    env_files: Vec<String>,
}

/// Which of the choices counts for a call, each with its workspace and its directory.
///
/// Agents that share a session work in a workspace each, and none of them goes where
/// another has. Outside of any repository, nothing says whose call it is.
fn chosen<'a, T>(
    choices: &'a [T],
    caller: Option<&Text>,
    of: impl Fn(&'a T) -> (Option<&'a Text>, &'a Text),
) -> Option<&'a T> {
    let own = choices.iter().find(|choice| of(choice).0 == caller);
    own.or_else(|| match caller.map(Text::as_path) {
        Some(caller) => choices.iter().find(|choice| {
            let (from, cwd) = of(choice);
            from.is_none() && workspace(cwd.as_path()) == Some(caller)
        }),
        None => choices.last(),
    })
}

impl State {
    fn new(session_id: &str) -> Self {
        Self {
            schema: FORMAT,
            session_id: session_id.to_owned(),
            current: None,
            previous: None,
            choices: Vec::new(),
            slots: BTreeMap::new(),
            next_run: 1,
            first_run: 1,
            jobs: BTreeMap::new(),
            expired: None,
            ttl_ms: default_ttl_ms(),
            others: serde_json::Map::new(),
            caller: None,
        }
    }

    fn choice(&self) -> Option<&Choice> {
        chosen(&self.choices, self.caller.as_ref(), |choice| {
            (choice.caller.as_ref(), &choice.current.cwd)
        })
    }

    /// What a version before 0.6.5 has chosen, which did not write down from where. It
    /// holds for every call that has nothing of its own.
    fn older(&self) -> Option<&Position> {
        let last = self.choices.last().map(|choice| &choice.current);
        self.current
            .as_ref()
            .filter(|current| last != Some(current))
    }

    /// Before something else takes its place, it goes to the workspace that it is in,
    /// which has most likely chosen it.
    fn keep_older(&mut self) {
        let Some(current) = self.older().cloned() else {
            return;
        };
        let caller = workspace(current.cwd.as_path()).map(|dir| Text::from(dir.to_owned()));
        if caller.is_some() && self.choices.iter().all(|choice| choice.caller != caller) {
            self.choices.push(Choice {
                caller,
                current,
                previous: self.previous.clone(),
            });
        }
    }

    /// What `ash use` has chosen for calls like this one.
    pub fn current(&self) -> Option<&Position> {
        let choice = self.choice().map(|choice| &choice.current);
        choice.or_else(|| self.older())
    }

    /// Where `ash use -` goes back to.
    pub fn previous(&self) -> Option<&Position> {
        match self.choice() {
            Some(choice) => choice.previous.as_ref(),
            None => self.older().and(self.previous.as_ref()),
        }
    }

    /// Goes to a directory. `called_in` is where commands ran until then, if none was
    /// chosen.
    pub fn choose(&mut self, position: Position, called_in: Option<PathBuf>) {
        let old = self.current().cloned().or_else(|| {
            Some(Position {
                cwd: called_in?.into(),
                cwd_slot: None,
                env: Env::default(),
            })
        });
        let previous = match old.filter(|old| old.cwd != position.cwd) {
            Some(old) => Some(old),
            // Going to the same directory again does not forget the one before.
            None => self.previous().cloned(),
        };
        self.keep_older();
        (self.current, self.previous) = (Some(position.clone()), previous.clone());
        self.choices.retain(|choice| choice.caller != self.caller);
        self.choices.push(Choice {
            caller: self.caller.clone(),
            current: position,
            previous,
        });
        // Those from other workspaces still have to hear that theirs is gone.
        self.expired = self.expired.take().and_then(|mut expired| {
            expired.choices.retain(|lost| lost.caller != self.caller);
            (expired.cwd, expired.env, expired.env_files) = Default::default();
            (!expired.choices.is_empty()).then_some(expired)
        });
    }

    /// What calls like this one have lost when the session expired.
    pub fn expired(&self) -> Option<Expired> {
        let mut expired = self.expired.clone()?;
        let choices = std::mem::take(&mut expired.choices);
        let lost = chosen(&choices, self.caller.as_ref(), |lost| {
            (lost.caller.as_ref(), &lost.cwd)
        });
        let last = choices.last().map(|lost| &lost.cwd);
        if let Some(lost) = lost.cloned() {
            expired.cwd = Some(lost.cwd);
            (expired.env, expired.env_files) = (lost.env, lost.env_files);
        } else if last.is_some() && last == expired.cwd.as_ref() {
            // Chosen by others, see `older`
            (expired.cwd, expired.env, expired.env_files) = Default::default();
        }
        Some(expired)
    }

    /// What to say about a session that expires after `ttl_ms`, if it was about
    /// anything. `stopped` are its jobs that ran until now.
    pub fn expire(self, stopped: Vec<String>, ttl_ms: u64) -> Option<Expired> {
        let slots = self.slots.into_iter();
        let (cwd, env) = match self.current {
            Some(position) => (Some(position.cwd), position.env),
            None => Default::default(),
        };
        let note = Expired {
            env: env.names(),
            env_files: env.paths(),
            cwd,
            slots: slots.map(|(name, slot)| (name, slot.dir)).collect(),
            stopped,
            ttl_ms,
            choices: self.choices.into_iter().map(Choice::lose).collect(),
        };
        let is_needed = note.cwd.is_some()
            || !note.choices.is_empty()
            || !note.slots.is_empty()
            || !note.stopped.is_empty();
        is_needed.then_some(note)
    }

    /// Whether nothing was done since the session has ended, or ever.
    pub fn is_unused(&self) -> bool {
        self.current.is_none()
            && self.previous.is_none()
            && self.choices.is_empty()
            && self.slots.is_empty()
            && self.jobs.is_empty()
            && self.first_run == self.next_run
    }

    /// Where a command runs that names no directory. `called_in` is where `ash`
    /// was called.
    pub fn place(&self, called_in: &Path) -> Result<Place, Error> {
        // After it has chosen again, the note is only there for others.
        let is_chosen = self.current().is_some();
        if let Some(expired) = self.expired().filter(|_| !is_chosen)
            && let Some(cwd) = &expired.cwd
        {
            return Err(Error::new(ErrorCode::Expired, self.explain(&expired, cwd)));
        }
        let Some(position) = self.current() else {
            let dir = crate::targets::whole_path(called_in).map_err(|error| {
                let message = format!("cannot use the current directory: {error}");
                Error::new(ErrorCode::Directory, message)
            })?;
            return Ok(Place::new(dir));
        };
        if !position.cwd.as_path().is_dir() {
            let message = format!(
                "the directory of the session is gone: {}\nuse: {}",
                position.cwd.shown(),
                ash("use DIR")
            );
            return Err(Error::new(ErrorCode::Session, message));
        }
        let mut place = Place::new(position.cwd.clone().into());
        if let Some(slot) = &position.cwd_slot
            && self
                .slots
                .get(slot)
                .is_some_and(|slot| slot.dir == position.cwd)
        {
            place.label.clone_from(slot);
            place.slot = Some(slot.clone());
        }
        place.origin = Origin::Session;
        place.env = position.env.clone();
        Ok(place)
    }

    /// What has happened to the directory, and how to go on in it.
    pub fn explain(&self, expired: &Expired, cwd: &Text) -> String {
        let id = &self.session_id;
        let time = crate::output::duration(expired.ttl_ms);
        let mut message = format!("session {id} was not used for {time} and has expired");
        if !expired.stopped.is_empty() {
            message += &format!(", and {} was stopped", expired.stopped.join(", "));
        }
        let mut args = vec!["use".to_owned(), cwd.shown().into_owned()];
        for file in &expired.env_files {
            args.extend(["--env-file".to_owned(), file.clone()]);
        }
        for name in &expired.env {
            args.extend(["--env".to_owned(), format!("{name}=VALUE")]);
        }
        message + "\nto go on there: " + &ash(&crate::text::command_line(&args))
    }

    /// The directory that has this name.
    pub fn slot(&self, name: &str) -> Result<Place, Error> {
        if let Some(slot) = self.slots.get(name) {
            if !slot.dir.as_path().is_dir() {
                let dir = slot.dir.shown();
                let message = format!("the directory of '{name}' is gone: {dir}");
                return Err(Error::new(ErrorCode::Directory, message));
            }
            return Ok(Place {
                label: name.to_owned(),
                slot: Some(name.to_owned()),
                origin: Origin::Slot,
                dir: slot.dir.clone(),
                env: slot.env.clone(),
                own_env: Env::default(),
            });
        }
        let lost = self
            .expired
            .as_ref()
            .and_then(|expired| expired.slots.get(name));
        Err(match lost {
            Some(dir) => {
                let args = ["bind", name, &dir.shown()].map(str::to_owned);
                let message = format!(
                    "session {} has expired, and with it the name '{name}'\nto bind it again: {}",
                    self.session_id,
                    ash(&crate::text::command_line(&args))
                );
                Error::new(ErrorCode::Expired, message)
            }
            None => self.unbound(&format!("no directory has the name '{name}'")),
        })
    }

    pub fn unbound(&self, problem: &str) -> Error {
        let names: Vec<&str> = self.slots.keys().map(String::as_str).collect();
        let names = match names.is_empty() {
            true => String::new(),
            false => format!("; there is {}", names.join(", ")),
        };
        let example = ash("bind NAME DIR");
        let message = format!("{problem}{names}\nto give one a name: {example}");
        Error::new(ErrorCode::Slot, message)
    }

    /// A relative path may have been meant from the directory of the session.
    pub fn nearby(&self, given: &Path) -> String {
        let place = self.current().filter(|_| given.is_relative());
        let place = place.map(|position| position.cwd.as_path().join(given));
        match place.filter(|dir| dir.is_dir()) {
            Some(dir) => format!(
                " (paths count from where ash is called; the session has {})",
                dir.display()
            ),
            None => String::new(),
        }
    }

    /// A name for a job that nobody has named, such as `api-build-7f3a`.
    pub fn name_job(&mut self, job: &Job) -> String {
        let word = |text: &str, length: usize| -> String {
            let is_allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
            let text = text.to_ascii_lowercase();
            let text = text.chars().take(length);
            let text: String = text.map(|c| if is_allowed(c) { c } else { '-' }).collect();
            text.trim_matches(['-', '_']).to_owned()
        };
        let label = word(&job.place.label, 20);
        let command = word(&job.script.nickname(), 16);
        let words = [label, command].into_iter().filter(|word| !word.is_empty());
        let words = words.collect::<Vec<_>>().join("-");
        loop {
            // Every state of the standard library has a random part.
            let random = RandomState::new().build_hasher().finish() as u16;
            // It always has a letter.
            let name = match is_name(&words) {
                true => format!("{words}-{random:04x}"),
                false => format!("job-{random:04x}"),
            };
            if !self.jobs.contains_key(&name) {
                self.jobs.insert(name.clone(), job.run);
                return name;
            }
        }
    }

    /// Takes the next `count` numbers and returns the first of them.
    pub fn take_numbers(&mut self, count: u64) -> u64 {
        let first = self.next_run;
        self.next_run += count;
        first
    }
}

/// How a call names a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Id {
    Number(u64),
    /// The name of a job in the background.
    Name(String),
}

impl Id {
    /// `12`, `#12` or a name.
    pub fn parse(text: &str) -> Result<Self, String> {
        if let Ok(number) = text.strip_prefix('#').unwrap_or(text).parse() {
            return Ok(Self::Number(number));
        }
        match is_name(text) {
            true => Ok(Self::Name(text.to_owned())),
            false => Err(format!(
                "'{text}' is neither the number of a run, such as 12 in `[api] #12`, nor the \
                 name of a job"
            )),
        }
    }
}

/// Whether this can be the name of a directory or of a job. A number would be
/// taken for that of a run.
pub fn is_name(text: &str) -> bool {
    let is_first = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let is_allowed = |c: char| is_first(c) || c == '_' || c == '-';
    text.starts_with(is_first)
        && text.chars().all(is_allowed)
        && text.contains(|c: char| c.is_ascii_lowercase())
}

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub(crate) root: PathBuf,
    pub(crate) folder: PathBuf,
    /// Time after which it expires, if a program that has `ash` as a library has
    /// set that. Variables do not count then. Zero stands for never.
    pub(crate) own_ttl: Option<Duration>,
    /// The workspace that `ash` was called from: see [`workspace`]. Outside of any
    /// repository, it is the directory itself.
    pub(crate) caller: Option<Text>,
}

impl Session {
    /// Whether a run belongs to the workspace of this call: it was called from there,
    /// wherever it ran. Several agents can share a session, each in a worktree of its
    /// own.
    pub fn is_own(&self, job: &Job) -> bool {
        let Some(own) = self.caller.as_ref().map(Text::as_path) else {
            return true;
        };
        let place = job.place.dir.as_path();
        let caller = job.caller.as_ref().map_or(place, Text::as_path);
        let is_same = |dir: &Path| match (workspace(own), workspace(dir)) {
            (Some(own), Some(dir)) => own == dir,
            // Without a repository, nothing says where the work of somebody ends.
            (None, None) => own.starts_with(dir) || dir.starts_with(own),
            _ => false,
        };
        // One from outside of any repository was called by nobody who works in another.
        is_same(caller) || workspace(caller).is_none() && workspace(own).is_some() && is_same(place)
    }

    /// From which this call came, if it was one.
    fn workspace(&self) -> Option<Text> {
        let is_one = |dir: &&Text| workspace(dir.as_path()).is_some();
        self.caller.as_ref().filter(is_one).cloned()
    }

    /// Finds the session of this call. It only comes into being with something
    /// to keep. `given` is the ID from the command line, and `dir` is where `ash`
    /// was called.
    pub fn open(given: Option<&str>, dir: &Path) -> Result<Self, Error> {
        let id = id(given, variable, dir)?;
        let caller = workspace(dir).unwrap_or(dir);
        let caller = Some(caller).filter(|dir| dir.is_absolute());
        Ok(Self {
            caller: caller.map(|dir| dir.to_owned().into()),
            ..Self::open_in(root()?, id, None)?
        })
    }

    /// The same for a session below another folder, which only holds sessions.
    pub(crate) fn open_in(
        root: PathBuf,
        id: String,
        own_ttl: Option<Duration>,
    ) -> Result<Self, Error> {
        private_folder(&root)?;
        let folder = root.join(&id);
        let session = Self {
            id,
            root,
            folder,
            own_ttl,
            caller: None,
        };
        if session.exists() {
            private_folder(&session.folder)?;
            let ttl = session.ttl()?;
            if session.is_expired(ttl) {
                cleanup::expire(&session, ttl)?;
            }
            session.touch();
        }
        cleanup::sweep_if_due(&session);
        Ok(session)
    }

    fn ttl(&self) -> Result<Option<Duration>, Error> {
        match self.own_ttl {
            Some(ttl) => Ok(Some(ttl)),
            None => session_ttl(variable),
        }
    }

    pub fn exists(&self) -> bool {
        self.folder.symlink_metadata().is_ok()
    }

    /// Another one stands for a session that has begun anew.
    pub fn folder_id(&self) -> Option<FileId> {
        process::folder_id(&self.folder)
    }

    /// See `cleanup::strays`.
    pub fn strays(&self, records: &[Record]) -> Vec<(u64, Left)> {
        crate::cleanup::strays(&self.folder, records)
    }

    pub fn log(&self, run: u64) -> PathBuf {
        self.folder.join("logs").join(format!("{run}.log"))
    }

    pub fn record(&self, run: u64) -> PathBuf {
        self.folder.join("runs").join(format!("{run}.json"))
    }

    /// A text for a command to read. The file has no name, so it is gone with the
    /// last process that has it open.
    pub fn input(&self, text: &str) -> Result<Input, Error> {
        // Creates the folder, if nothing else has.
        let _lock = self.lock()?;
        let path = self.folder.join(format!("input-{}", std::process::id()));
        let file = process::unnamed_file(&path, text.as_bytes());
        file.map(Input::from).map_err(|error| self.failed(&error))
    }

    /// Keeps a text beside the logs, in a file of its own.
    pub fn keep(&self, kind: &str, text: &str) -> Result<PathBuf, Error> {
        // Creates the folder, if nothing else has.
        let _lock = self.lock()?;
        let (time, id) = (now_ms(), std::process::id());
        let path = self
            .folder
            .join("logs")
            .join(format!("eval-{time}-{id}.{kind}"));
        let file = process::private_file(&path);
        let written = file.and_then(|mut file| io::Write::write_all(&mut file, text.as_bytes()));
        written.map_err(|error| self.failed(&error))?;
        Ok(path)
    }

    fn failed(&self, error: &io::Error) -> Error {
        let path = self.folder.display();
        let message = format!("cannot use the folder of the session, {path}: {error}");
        Error::new(ErrorCode::Session, message)
    }

    /// As it is now. A session that does not exist yet is empty.
    pub fn state(&self) -> Result<State, Error> {
        let path = self.folder.join(STATE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut state = State::new(&self.id);
                state.caller = self.workspace();
                // No number is given out twice.
                state.next_run = self.unused_number();
                return Ok(state);
            }
            Err(error) => return Err(self.failed(&error)),
        };
        if record::is_newer(&bytes) {
            return Err(self.newer(&path.display().to_string()));
        }
        // Going on without it could run a command in another directory.
        let state = serde_json::from_slice(&bytes).map(|state| State {
            caller: self.workspace(),
            ..state
        });
        state.map_err(|error| {
            let message = match voice::is_own() {
                true => format!(
                    "the state of session {} is damaged: {error}\nto start it anew: {}",
                    self.id,
                    ash("end")
                ),
                false => format!("{} is damaged: {error}", path.display()),
            };
            Error::new(ErrorCode::Session, message)
        })
    }

    fn newer(&self, what: &str) -> Error {
        let name = voice::name();
        let message = format!("only a newer version of {name} can read {what}");
        Error::new(ErrorCode::Session, message)
    }

    /// Whether only a newer version knows what is in this session.
    pub(crate) fn is_newer(&self) -> bool {
        fs::read(self.folder.join(STATE)).is_ok_and(|bytes| record::is_newer(&bytes))
    }

    /// The same for a run, which has a record then.
    pub(crate) fn has_newer(&self, run: u64) -> bool {
        fs::read(self.record(run)).is_ok_and(|bytes| record::is_newer(&bytes))
    }

    /// Changes the state while no other call can, and creates the session if
    /// there is none. An error leaves everything as it was.
    pub fn update<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let _lock = self.lock()?;
        self.update_locked(change)
    }

    /// The same, for a caller that has the lock.
    pub fn update_locked<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut state = self.state()?;
        let result = change(&mut state)?;
        // The last one that was asked for stays.
        if let Some(ttl) = self.ttl()? {
            state.ttl_ms = ttl.as_millis() as u64;
        }
        self.write(&state)?;
        Ok(result)
    }

    /// Keeps other calls from changing the session until it is dropped. Creates
    /// the session.
    pub fn lock(&self) -> Result<File, Error> {
        for _ in 0..LOCK_TRIES {
            let folders = ["", "logs", "runs"].map(|name| self.folder.join(name));
            match folders.iter().try_for_each(|folder| create_folder(folder)) {
                Ok(()) => {}
                // Another call has just ended the session.
                Err(error) if error.kind() == io::ErrorKind::NotFound && self.root.is_dir() => {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                }
                Err(error) => return Err(self.failed(&error)),
            }
            let mut options = OpenOptions::new();
            options.write(true).create(true).truncate(false);
            let path = self.folder.join(LOCK);
            let lock = match options.open(&path) {
                Ok(lock) => lock,
                // Another call has just ended the session.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(self.failed(&error)),
            };
            lock.lock().map_err(|error| self.failed(&error))?;
            // It may have done so while this one waited.
            if process::is_same_file(&lock, &path) {
                return Ok(lock);
            }
        }
        let message = format!(
            "session {} is ended again and again by other calls",
            self.id
        );
        Err(Error::new(ErrorCode::Session, message))
    }

    /// Forgets the directory, the names and the jobs. What follows gets higher
    /// numbers, the first of which is returned. The caller has the lock.
    pub(crate) fn begin_anew(&self, note: Option<Expired>) -> Result<u64, Error> {
        let next_run = match self.state() {
            Ok(state) => state.next_run,
            // It is damaged.
            Err(_) => self.unused_number(),
        };
        let mut state = State::new(&self.id);
        (state.first_run, state.next_run) = (next_run, next_run);
        if let Some(note) = &note {
            state.ttl_ms = note.ttl_ms;
        }
        state.expired = note;
        self.write(&state)?;
        Ok(next_run)
    }

    fn unused_number(&self) -> u64 {
        self.latest().map_or(1, |run| run + 1)
    }

    /// Whether there is no log and no record.
    pub(crate) fn is_empty(&self) -> bool {
        let entries = ["logs", "runs"].map(|name| fs::read_dir(self.folder.join(name)));
        entries.into_iter().flatten().flatten().next().is_none()
    }

    /// The highest number that has a record.
    pub fn latest(&self) -> Option<u64> {
        self.runs().into_iter().next()
    }

    /// The numbers of all runs that have a record, the latest first.
    pub fn runs(&self) -> Vec<u64> {
        let entries = fs::read_dir(self.folder.join("runs"));
        let number = |entry: fs::DirEntry| -> Option<u64> {
            let name = entry.file_name();
            name.to_str()?.strip_suffix(".json")?.parse().ok()
        };
        let entries = entries.into_iter().flatten().flatten();
        let mut runs: Vec<u64> = entries.filter_map(number).collect();
        runs.sort_unstable_by(|a, b| b.cmp(a));
        runs
    }

    /// Every record, the latest first. Each is read once it is asked for.
    pub fn records(&self) -> impl Iterator<Item = Record> {
        self.runs().into_iter().filter_map(|run| self.load(run))
    }

    pub fn load(&self, run: u64) -> Option<Record> {
        Record::load(&self.record(run))
    }

    /// The same, with an error if a newer version could read it.
    pub fn known(&self, run: u64) -> Result<Option<Record>, Error> {
        match self.load(run) {
            None if self.has_newer(run) => Err(self.newer(&format!("the record of run {run}"))),
            record => Ok(record),
        }
    }

    /// The run that somebody has asked for, or the latest.
    pub fn find(&self, id: Option<&Id>) -> Result<Record, Error> {
        let name = &self.id;
        let missing = |message| Err(Error::new(ErrorCode::NotFound, message));
        let number = match id {
            Some(Id::Number(number)) => *number,
            Some(Id::Name(job)) => match self.state()?.jobs.get(job) {
                Some(number) => *number,
                None => {
                    let mut message = format!("session {name} has no job '{job}'");
                    let is_it = |record: &Record| record.job.name.as_ref() == Some(job);
                    if let Some(old) = self.records().find(is_it) {
                        let run = old.job.run;
                        let log = ash(&format!("log {run}"));
                        message += &format!(
                            " any more; it was #{run}, before the session has ended\nto see its \
                             log: {log}"
                        );
                    }
                    return missing(message);
                }
            },
            None => match self.latest() {
                Some(latest) => latest,
                None => return missing(format!("session {name} has no runs yet")),
            },
        };
        match (self.known(number)?, self.latest()) {
            (Some(record), _) => Ok(record),
            (None, None) => missing(format!("session {name} has no runs yet")),
            (None, Some(latest)) => missing(format!(
                "session {name} has no run {number}; the latest is {latest}"
            )),
        }
    }

    /// Any call counts as a use, also one that changes nothing.
    fn touch(&self) {
        let lock = OpenOptions::new().write(true).open(self.folder.join(LOCK));
        let _ = lock.and_then(|lock| lock.set_modified(SystemTime::now()));
    }

    pub(crate) fn is_note_older_than(&self, limit: Duration) -> bool {
        let age = cleanup::age(&self.folder.join(STATE));
        age.is_some_and(|age| age > limit)
            && self.state().is_ok_and(|state| state.expired.is_some())
    }

    fn write(&self, state: &State) -> Result<(), Error> {
        let bytes = serde_json::to_vec_pretty(state).map_err(io::Error::from);
        bytes
            .and_then(|bytes| replace(&self.folder.join(STATE), &bytes))
            .map_err(|error| self.failed(&error))
    }

    /// Whether nobody has used it for longer than `ttl`, or than its own limit.
    pub(crate) fn is_expired(&self, ttl: Option<Duration>) -> bool {
        // The second one changes with every run.
        let ages = [LOCK, "runs"].map(|name| cleanup::age(&self.folder.join(name)));
        let Some(age) = ages.into_iter().flatten().min() else {
            return false;
        };
        let ttl = |state: Option<&State>| {
            let own = state.map(|state| Duration::from_millis(state.ttl_ms));
            ttl.or(own).unwrap_or(DEFAULT_SESSION_TTL)
        };
        let state = self.state().ok();
        let ttl = ttl(state.as_ref());
        let is_over = |state: State| state.expired.is_some() || state.is_unused();
        if ttl.is_zero() || age <= ttl || state.is_some_and(is_over) {
            return false;
        }
        // A call that still waits for its command uses it.
        let is_waited_for = |record: Record| record.job.name.is_none() && record.is_open();
        !self.is_newer() && !self.records().any(is_waited_for)
    }
}

/// Runs with a lower number belong to a session that has ended. `None` if the
/// folder has no state.
pub(crate) fn first_run(folder: &Path) -> Option<u64> {
    #[derive(Deserialize)]
    struct Part {
        #[serde(default)]
        first_run: u64,
    }
    let part: Part = serde_json::from_slice(&fs::read(folder.join(STATE)).ok()?).ok()?;
    Some(part.first_run)
}

/// The folder of all sessions of this user.
#[cfg(unix)]
pub(crate) fn root() -> Result<PathBuf, Error> {
    // SAFETY: takes nothing and cannot fail.
    let user = unsafe { libc::geteuid() };
    Ok(temporary_folder()?.join(format!("ash-{user}")))
}

/// Windows has a folder for the temporary files of each user.
#[cfg(windows)]
pub(crate) fn root() -> Result<PathBuf, Error> {
    Ok(temporary_folder()?.join("ash"))
}

fn temporary_folder() -> Result<PathBuf, Error> {
    let folder = std::env::temp_dir();
    crate::targets::whole_path(&folder).map_err(|error| {
        let message = format!(
            "cannot use the folder for temporary files, {}: {error}",
            folder.display()
        );
        Error::new(ErrorCode::Session, message)
    })
}

/// The top directory of the repository, of the worktree of Git or of the workspace of
/// Jujutsu that this directory is in.
pub fn workspace(dir: &Path) -> Option<&Path> {
    let is_top = |dir: &&Path| [".git", ".jj"].iter().any(|name| dir.join(name).exists());
    dir.ancestors().find(is_top)
}

fn id(
    given: Option<&str>,
    env: impl Fn(&str) -> Option<OsString>,
    dir: &Path,
) -> Result<String, Error> {
    let variable = env("ASH_SESSION").filter(|id| !id.is_empty());
    let variable = variable.map(|id| (id.to_string_lossy().into_owned(), "ASH_SESSION"));
    let given = given.map(|id| (id.to_owned(), "--session"));
    if let Some((given, source)) = given.or(variable) {
        return match is_valid(&given) {
            true => Ok(given),
            false => Err(Error::usage(format!(
                "invalid value '{given}' for {source}: only letters, digits, '.', '_' and '-' can \
                 be used, and at most {MAX_ID} of them"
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
    if dir.as_os_str().is_empty() {
        let message = "the current directory is gone";
        return Err(Error::new(ErrorCode::Directory, message));
    }
    let top = workspace(dir).unwrap_or(dir);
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
    !id.is_empty() && id.chars().all(is_allowed) && id.len() <= MAX_ID && id != "." && id != ".."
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
pub(crate) fn private_folder(path: &Path) -> Result<(), Error> {
    create_folder(path).map_err(|error| {
        let message = format!("cannot use {}: {error}", path.display());
        Error::new(ErrorCode::Session, message)
    })
}

#[cfg(unix)]
fn create_folder(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let created = fs::DirBuilder::new().mode(0o700).create(path);
    if let Err(error) = created
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error);
    }
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::other("it is not a directory"));
    }
    // SAFETY: takes nothing and cannot fail.
    if metadata.uid() != unsafe { libc::geteuid() } {
        return Err(io::Error::other("it belongs to another user"));
    }
    if metadata.mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn private_folder(path: &Path) -> Result<(), Error> {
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

/// Whoever reads the file sees either the old or the new content.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn id_of(vars: &[(&str, &str)], dir: &str) -> Result<String, Error> {
        let env = |name: &str| {
            let found = vars.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| value.into())
        };
        id(None, env, Path::new(dir))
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
        let of = |dir: &Path| id(None, |_| None, dir).unwrap();
        let outside = of(&top);
        // In a worktree and in a submodule, it is a file.
        fs::write(top.join(".git"), "gitdir: x\n").unwrap();
        assert_eq!(of(&top), of(&top.join("a/b")));
        // A workspace of Jujutsu often has no `.git`, also if it is in a repository.
        for name in [".git", ".jj"] {
            fs::create_dir(top.join("a").join(name)).unwrap();
            assert_ne!(of(&top), of(&top.join("a/b")), "{name}");
            assert_eq!(of(&top.join("a")), of(&top.join("a/b")), "{name}");
            fs::remove_dir(top.join("a").join(name)).unwrap();
        }
        // The ID of the top has always been the same, whatever is in it.
        fs::remove_file(top.join(".git")).unwrap();
        fs::create_dir(top.join(".jj")).unwrap();
        assert_eq!([of(&top), of(&top.join("a/b"))], [&*outside, &*outside]);
        fs::remove_dir_all(top).unwrap();
    }
}
