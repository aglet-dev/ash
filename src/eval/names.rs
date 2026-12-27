//! Names of directories, as in `@lib/src/a.rs`, for `ash.aed` and `--edit`.
//!
//! What such a path stands for is up to `aed`, which writes the file. It asks
//! `ash` and `ard`, and an older one knows no names at all. So it is asked here
//! before it changes anything, instead of following its rules a second time.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::host::Failure;
use super::tools::Answer;
use crate::model::{Error, ErrorCode};
use crate::process;
use crate::program;
use crate::session::{Session, is_name};
use crate::targets::Place;

/// The first one that knows names.
const NEEDS: &str = "names such as @lib need aed 0.4.0 or newer";
/// It only asks two programs for their names, which takes some milliseconds.
const LIMIT: Duration = Duration::from_secs(10);

/// The name that a path starts with, and what follows. `./@lib/a.rs` has none.
pub fn split(path: &Path) -> Option<(&str, &Path)> {
    let mut parts = path.components();
    let Some(Component::Normal(first)) = parts.next() else {
        return None;
    };
    let first = first.to_str()?;
    let name = first.strip_prefix('@')?;
    is_name(name).then_some((first, parts.as_path()))
}

/// The same place for a program that looks up names itself. It could take
/// another session for its own, such as that of the repository it runs in.
pub fn in_session(mut place: Place, session: &Session) -> Place {
    let id = session.id.as_str().into();
    place.own_env.vars.insert("ASH_SESSION".to_owned(), id);
    place
}

/// What paths stand for in one directory.
pub struct Names<'a> {
    place: &'a Place,
    known: Known,
}

/// The directories of the names that somebody has asked for.
pub type Known = BTreeMap<String, PathBuf>;

impl<'a> Names<'a> {
    pub fn new(place: &'a Place) -> Self {
        Self {
            place,
            known: Known::new(),
        }
    }

    pub fn into_known(self) -> Known {
        self.known
    }

    /// The whole path, with the directory in place of its name.
    pub fn whole(&mut self, path: &Path) -> Result<PathBuf, Failure> {
        let usual = self.place.dir.as_path().join(path);
        let Some((first, rest)) = split(path) else {
            return Ok(usual);
        };
        let beside = self.place.dir.as_path().join(first);
        let is_beside = beside.symlink_metadata().is_ok();
        // No name is that of a file.
        if is_beside && !beside.is_dir() {
            return Ok(usual);
        }
        if !is_beside && rest.components().any(|part| part == Component::ParentDir) {
            let message = format!("{}: '..' cannot follow a name", path.display());
            return Err(Error::usage(message).into());
        }
        if !self.known.contains_key(first) {
            let found = ask(first, path, self.place)?;
            // An older one takes it for a new directory.
            if found.is_none() && !is_beside {
                let message = format!("{NEEDS}; for a directory {first} here, write ./{first}");
                return Err(Error::new(ErrorCode::Tool, message).into());
            }
            self.known.insert(first.to_owned(), found.unwrap_or(beside));
        }
        Ok(self.known[first].join(rest))
    }
}

/// The directory that `aed` takes this for, if it is not the one in `place`.
/// Shown a new file there, it says where that would be, and `diff` writes
/// nothing.
fn ask(name: &str, path: &Path, place: &Place) -> Result<Option<PathBuf>, Failure> {
    let tool = |problem: &str| Failure::from(Error::new(ErrorCode::Tool, problem));
    let file = format!("{name}/.ash-{}", std::process::id());
    // Whether the file may be changed is not the question here.
    let args = ["--json", "diff", "--allow-generated", "--root", "/", &file];
    let text = output(&args, "@@ create\nx\n", place)
        .map_err(|problem| tool(&format!("{NEEDS}: {problem}")))?;
    let Ok(answer) = serde_json::from_slice::<Answer>(&text) else {
        return Err(tool(&format!("{NEEDS}, and the one on PATH is another")));
    };
    if let Some(error) = answer.error {
        let shown = path.to_string_lossy();
        let quoted = serde_json::to_string(&shown).expect("text serializes");
        let inner = &quoted[1..quoted.len() - 1];
        return Err(Failure {
            code: error.code,
            message: format!("aed: {}", error.message.replace(&file, &shown)),
            log: None,
            data: answer.data.map(|data| data.get().replace(&file, inner)),
        });
    }
    let found = answer.changed().into_iter().next();
    let found = found.ok_or_else(|| tool("aed does not say where a file would be"))?;
    let directory = found.resolved_path.as_deref().and_then(Path::parent);
    Ok(directory.map(Path::to_owned))
}

/// What the `aed` prints that a command in this place would start.
fn output(args: &[&str], input: &str, place: &Place) -> Result<Vec<u8>, String> {
    let variables = place.variables().map_err(|error| error.message)?;
    let path = variables
        .get("PATH")
        .map(|path| path.as_os_str().to_owned());
    let path = path.or_else(|| std::env::var_os("PATH"));
    let dir = place.dir.as_path();
    let program = program::find("aed".as_ref(), path.as_deref(), None, dir);
    let program = program.map_err(|_| {
        "command not found: aed\nto install it: https://github.com/aglet-dev/aed".to_owned()
    })?;
    let mut command = Command::new(program);
    command
        .args(args)
        .envs(
            variables
                .iter()
                .map(|(name, value)| (name, value.as_os_str())),
        )
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = process::spawn(&mut command).map_err(|error| error.to_string())?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    // One that ends early leaves its input.
    let _ = stdin.map(|mut stdin| stdin.write_all(input.as_bytes()));
    let (sender, text) = mpsc::channel();
    thread::spawn(move || {
        let mut text = Vec::new();
        let read = stdout.map(|mut stdout| stdout.read_to_end(&mut text));
        let _ = sender.send(read.map(|_| text));
    });
    let text = text.recv_timeout(LIMIT);
    if text.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let text = text.map_err(|_| format!("aed did not answer within {} s", LIMIT.as_secs()))?;
    Ok(text.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_told_from_other_paths() {
        for (path, expected) in [
            ("@lib/src/a.rs", Some(("@lib", "src/a.rs"))),
            ("@lib", Some(("@lib", ""))),
            ("@lib/", Some(("@lib", ""))),
            ("./@lib/a", None),
            ("x/@lib/a", None),
            ("/@lib/a", None),
            ("@Lib/a", None),
            ("@12/a", None),
            ("@lib.rs", None),
            ("lib/a", None),
        ] {
            let expected = expected.map(|(name, rest)| (name, Path::new(rest)));
            assert_eq!(split(Path::new(path)), expected, "{path}");
        }
    }
}
