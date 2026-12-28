//! The directories that a call works in, and the variables that belong to them.

use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::env_file;
use crate::model::{Error, ErrorCode};
use crate::session::{State, is_name};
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

    /// A directory below that of a name, with the same variables.
    pub fn within(self, rest: &Path) -> Result<Self, Error> {
        if rest.as_os_str().is_empty() {
            return Ok(self);
        }
        let label = format!("{}/{}", self.label, rest.display());
        let dir = directory_as(&format!("@{label}"), &self.dir.as_path().join(rest))?;
        Ok(Self {
            label,
            dir: dir.into(),
            ..self
        })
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
    directory_as(&given.display().to_string(), &current.join(given))
}

fn directory_as(shown: &str, path: &Path) -> Result<PathBuf, Error> {
    let failed = |problem: String| Err(Error::new(ErrorCode::Directory, problem));
    match whole_path(path) {
        Ok(dir) if dir.is_dir() => Ok(dir),
        Ok(_) => failed(format!("not a directory: {shown}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            failed(format!("no such directory: {shown}"))
        }
        Err(error) => failed(format!("cannot use the directory {shown}: {error}")),
    }
}

/// The name that a path starts with, and what follows, as in `@lib/src`. `./@lib/src`
/// has none.
pub fn split_name(path: &Path) -> Option<(&str, &Path)> {
    let mut parts = path.components();
    let Some(Component::Normal(first)) = parts.next() else {
        return None;
    };
    let name = first.to_str()?.strip_prefix('@')?;
    is_name(name).then_some((name, parts.as_path()))
}

/// The directory that somebody has given, which can be a name or start with one. It
/// means the same as for `ard` and `aed`, and has the variables of the name.
pub fn place_of(given: &Path, state: &State, current: &Path) -> Result<Place, Error> {
    let plain = || {
        let dir = directory(given, current).map_err(|error| Error {
            message: error.message + &state.nearby(given),
            ..error
        });
        dir.map(Place::new)
    };
    let Some((name, rest)) = split_name(given) else {
        return plain();
    };
    let beside = current.join(format!("@{name}")).is_dir();
    if !state.slots.contains_key(name) && beside {
        return plain();
    }
    let slot = state.slot(name)?;
    let failed = |problem: &str| {
        let shown = given.display();
        let message = format!("{shown}: '@{name}' is {}{problem}", slot.dir.shown());
        Err(Error::new(ErrorCode::Slot, message))
    };
    if beside {
        return failed(&format!(
            ", and there is a directory called that here, too; for the latter, write ./@{name}"
        ));
    }
    if rest.components().any(|part| part == Component::ParentDir) {
        return failed("; '..' cannot follow a name");
    }
    slot.within(rest)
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
            Aim::Dir(dir) => match place_of(dir, state, current) {
                Ok(place) => vec![place],
                Err(error) => {
                    if error.code != ErrorCode::Directory {
                        code = error.code;
                    }
                    problems.push(error.message);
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
    fn a_name_is_told_from_other_paths() {
        for (path, expected) in [
            ("@lib/src/a.rs", Some(("lib", "src/a.rs"))),
            ("@lib", Some(("lib", ""))),
            ("@lib/", Some(("lib", ""))),
            ("./@lib/a", None),
            ("x/@lib/a", None),
            ("/@lib/a", None),
            ("@Lib/a", None),
            ("@12/a", None),
            ("@lib.rs", None),
            ("lib/a", None),
        ] {
            let expected = expected.map(|(name, rest)| (name, Path::new(rest)));
            assert_eq!(split_name(Path::new(path)), expected, "{path}");
        }
    }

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
