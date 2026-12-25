//! Finds the file that a command names, with the `PATH` that the command gets.

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Missing {
    NotFound,
    /// A directory, or a file that nobody may execute.
    NotExecutable(PathBuf),
}

/// `dir` is where the command runs, from which relative names count.
pub fn find(
    program: &OsStr,
    path: Option<&OsStr>,
    extensions: Option<&OsStr>,
    dir: &Path,
) -> Result<PathBuf, Missing> {
    let mut refused = None;
    let mut try_at = |place: PathBuf| {
        for candidate in candidates(place, extensions) {
            match kind_of(&candidate) {
                Some(true) => return Some(candidate),
                Some(false) => {
                    refused.get_or_insert(candidate);
                }
                None => {}
            }
        }
        None
    };
    let found = if has_folder(program) {
        try_at(dir.join(program))
    } else {
        let path = path.map_or_else(default_path, OsStr::to_owned);
        // An empty entry stands for the current directory.
        env::split_paths(&path).find_map(|folder| {
            let place = dir.join(folder).join(program);
            // A directory in PATH that has the same name is no obstacle.
            if place.is_dir() { None } else { try_at(place) }
        })
    };
    found.ok_or(refused.map_or(Missing::NotFound, Missing::NotExecutable))
}

/// Whether a name is a path, which is not looked up.
pub fn has_folder(program: &OsStr) -> bool {
    let is_separator = |byte: &u8| std::path::is_separator(char::from(*byte));
    program.as_encoded_bytes().iter().any(is_separator)
        || cfg!(windows) && program.as_encoded_bytes().get(1) == Some(&b':')
}

#[cfg(unix)]
fn default_path() -> OsString {
    "/usr/local/bin:/usr/bin:/bin".into()
}

#[cfg(windows)]
fn default_path() -> OsString {
    OsString::new()
}

#[cfg(unix)]
fn candidates(place: PathBuf, _extensions: Option<&OsStr>) -> Vec<PathBuf> {
    vec![place]
}

/// `npm` stands for `npm.cmd`, among others. A file without an extension is no
/// program here, although `npm` has one for Git Bash.
#[cfg(windows)]
fn candidates(place: PathBuf, extensions: Option<&OsStr>) -> Vec<PathBuf> {
    const DEFAULT: &str = ".COM;.EXE;.BAT;.CMD";
    let extensions = extensions.map_or(DEFAULT.into(), OsStr::to_string_lossy);
    let extensions = extensions.split(';').filter(|text| !text.is_empty());
    let with = |extension: &str| {
        let mut name = place.clone().into_os_string();
        name.push(extension.to_ascii_lowercase());
        PathBuf::from(name)
    };
    let mut found: Vec<PathBuf> = extensions.map(with).collect();
    if place.extension().is_some() {
        found.insert(0, place);
    }
    found
}

/// Whether the file can be executed. `None` if it is not there.
#[cfg(unix)]
fn kind_of(path: &Path) -> Option<bool> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let metadata = path.metadata().ok()?;
    let name = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: the name ends with NUL and lives as long as the call.
    let may_execute = unsafe { libc::access(name.as_ptr(), libc::X_OK) } == 0;
    Some(metadata.is_file() && may_execute)
}

#[cfg(windows)]
fn kind_of(path: &Path) -> Option<bool> {
    path.metadata().ok().map(|metadata| metadata.is_file())
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_program_is_looked_up_from_the_directory_of_the_command() {
        let dir = env::temp_dir().join(format!("ash-program-{}", std::process::id()));
        fs::create_dir_all(dir.join("bin/folder")).unwrap();
        fs::create_dir_all(dir.join("other")).unwrap();
        for (name, mode) in [("bin/x", 0o755), ("bin/data", 0o644), ("other/data", 0o755)] {
            fs::write(dir.join(name), "").unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        let find = |program: &str, path: &str| {
            find(OsStr::new(program), Some(OsStr::new(path)), None, &dir)
        };
        assert_eq!(find("x", "bin"), Ok(dir.join("bin/x")));
        assert_eq!(find("./bin/x", ""), Ok(dir.join("./bin/x")));
        assert_eq!(find("x", "nowhere:other"), Err(Missing::NotFound));
        assert_eq!(find("bin/y", "bin"), Err(Missing::NotFound));
        // The search goes on after a file that is no program.
        assert_eq!(find("data", "bin:other"), Ok(dir.join("other/data")));
        let refused = |name| Err(Missing::NotExecutable(dir.join(name)));
        assert_eq!(find("data", "bin"), refused("bin/data"));
        assert_eq!(find("bin/folder", ""), refused("bin/folder"));
        assert_eq!(find("folder", "bin"), Err(Missing::NotFound));
        fs::remove_dir_all(dir).unwrap();
    }
}
