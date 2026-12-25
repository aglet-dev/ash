//! The directories that a call works in, and the variables that belong to them.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::env_file;
use crate::model::{Error, ErrorCode};
use crate::session::State;
use crate::text::Text;

pub type Variables = BTreeMap<String, Text>;

/// Variables for commands. Their values are never printed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Env {
    /// Whole paths of files with variables, which are read at each start.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Text>,
    /// These win over those in the files.
    #[serde(skip_serializing_if = "Variables::is_empty")]
    pub vars: Variables,
}

impl Env {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// What follows wins.
    pub fn extend(&mut self, other: Self) {
        self.files.extend(other.files);
        self.vars.extend(other.vars);
    }

    /// Names only, as everywhere.
    pub fn names(&self) -> Vec<String> {
        self.vars.keys().cloned().collect()
    }

    pub fn paths(&self) -> Vec<String> {
        let shown = |file: &Text| file.shown().into_owned();
        self.files.iter().map(shown).collect()
    }
}

/// A directory as it was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Aim {
    /// `-C DIR`
    Dir(PathBuf),
    /// `-s SLOT` or `@SLOT`
    Slot(String),
    /// Every directory that has a name.
    All,
}

/// Where a directory has come from, for a command that runs again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// Named by `-C`, or the one that `ash` was called in.
    Dir,
    Slot,
    /// The one that `ash use` has chosen.
    Session,
}

/// A directory to run in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Stands for it in the output: its name, or the last part of its path.
    pub label: String,
    pub slot: Option<String>,
    pub origin: Origin,
    pub dir: Text,
    /// Of the session, or of its name.
    #[serde(default, skip_serializing_if = "Env::is_empty")]
    pub env: Env,
    /// Given together with the command, which wins over the others.
    #[serde(default, skip_serializing_if = "Env::is_empty")]
    pub own_env: Env,
}

impl Place {
    pub fn new(dir: PathBuf) -> Self {
        let label = dir.file_name().unwrap_or(dir.as_os_str());
        Self {
            label: label.to_string_lossy().into_owned(),
            slot: None,
            origin: Origin::Dir,
            dir: dir.into(),
            env: Env::default(),
            own_env: Env::default(),
        }
    }

    /// The variables for its commands, as the files have them now.
    pub fn variables(&self) -> Result<Variables, Error> {
        let mut all = env_file::variables(&self.env)?;
        all.extend(env_file::variables(&self.own_env)?);
        Ok(all)
    }
}

/// The path without links and without `..`, in the form that other programs
/// understand.
pub fn whole_path(path: &Path) -> io::Result<PathBuf> {
    let path = path.canonicalize()?;
    Ok(if cfg!(windows) { plain(path) } else { path })
}

/// Windows returns `\\?\C:\x`, which many programs do not take.
fn plain(path: PathBuf) -> PathBuf {
    let plain = path.to_str().and_then(|text| {
        let rest = text.strip_prefix(r"\\?\")?;
        match rest.strip_prefix(r"UNC\") {
            Some(share) => Some(format!(r"\\{share}")),
            // Longer paths only work in the other form.
            None => {
                (rest.len() < 260 && rest.as_bytes().get(1) == Some(&b':')).then(|| rest.to_owned())
            }
        }
    });
    plain.map_or(path, PathBuf::from)
}

/// The whole path of a directory that was given relative to `current`, or why it
/// cannot be used.
pub fn directory(given: &Path, current: &Path) -> Result<PathBuf, Error> {
    let shown = given.display();
    let failed = |problem: String| Err(Error::new(ErrorCode::Directory, problem));
    match whole_path(&current.join(given)) {
        Ok(dir) if dir.is_dir() => Ok(dir),
        Ok(_) => failed(format!("not a directory: {shown}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            failed(format!("no such directory: {shown}"))
        }
        Err(error) => failed(format!("cannot use the directory {shown}: {error}")),
    }
}

/// Finds every directory before anything runs. Two that are the same, with the
/// same variables, count once. Without any, it is that of the session, or that
/// in which `ash` was called.
pub fn resolve(aims: &[Aim], state: &State, current: &Path) -> Result<Vec<Place>, Error> {
    if aims.is_empty() {
        return Ok(vec![state.place(current)?]);
    }
    let mut places: Vec<Place> = Vec::new();
    let mut problems = Vec::new();
    let mut code = ErrorCode::Directory;
    for aim in aims {
        let found = match aim {
            Aim::Dir(dir) => match directory(dir, current) {
                Ok(dir) => vec![Place::new(dir)],
                Err(error) => {
                    problems.push(error.message + &state.nearby(dir));
                    continue;
                }
            },
            Aim::Slot(name) => match state.slot(name) {
                Ok(place) => vec![place],
                Err(error) => {
                    code = error.code;
                    problems.push(error.message);
                    continue;
                }
            },
            Aim::All if state.slots.is_empty() => {
                return Err(state.unbound("no directory has a name"));
            }
            Aim::All => {
                let slots = state.slots.keys().map(|name| state.slot(name));
                let mut found = Vec::new();
                for slot in slots {
                    match slot {
                        Ok(place) => found.push(place),
                        Err(error) => problems.push(error.message),
                    }
                }
                found
            }
        };
        for place in found {
            let is_same = |other: &Place| other.dir == place.dir && other.env == place.env;
            if !places.iter().any(is_same) {
                places.push(place);
            }
        }
    }
    match problems.is_empty() {
        true => Ok(places),
        false => Err(Error::new(code, problems.join("\n"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_paths_become_plain_ones() {
        for (path, expected) in [
            (r"\\?\C:\a b", r"C:\a b"),
            (r"\\?\UNC\host\share\x", r"\\host\share\x"),
            (r"C:\a", r"C:\a"),
            ("/a", "/a"),
        ] {
            assert_eq!(plain(path.into()), PathBuf::from(expected));
        }
    }
}
