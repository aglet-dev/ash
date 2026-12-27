//! Arguments of the system, which need not be Unicode: in JSON, and in the
//! commands that `ash` prints.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A string where that is possible, and otherwise an array of its units: bytes
/// on Unix, UTF-16 on Windows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Text(pub OsString);

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Form<'a> {
    Plain(std::borrow::Cow<'a, str>),
    Units(Vec<u16>),
}

impl Text {
    pub fn as_os_str(&self) -> &OsStr {
        &self.0
    }

    pub fn as_path(&self) -> &Path {
        Path::new(&self.0)
    }

    /// To be read, not to be used again.
    pub fn shown(&self) -> std::borrow::Cow<'_, str> {
        self.0.to_string_lossy()
    }
}

impl<T: Into<OsString>> From<T> for Text {
    fn from(text: T) -> Self {
        Self(text.into())
    }
}

impl From<Text> for PathBuf {
    fn from(text: Text) -> Self {
        text.0.into()
    }
}

/// Arguments in a form that can be pasted into a shell.
pub fn command_line(args: &[impl AsRef<OsStr>]) -> String {
    let args: Vec<OsString> = args.iter().map(|arg| arg.as_ref().to_owned()).collect();
    ard::resume::command_line(&args).unwrap_or_default()
}

static SESSION: OnceLock<String> = OnceLock::new();

/// Tells that this call has been given `--session ID`. Every command that it
/// prints needs that too.
pub fn use_session_option(id: &str) {
    let _ = SESSION.set(id.to_owned());
}

/// The words that a command of `ash` starts with.
pub fn ash_words() -> Vec<String> {
    let mut words = vec!["ash".to_owned()];
    if let Some(id) = SESSION.get() {
        words.extend(["--session".to_owned(), id.clone()]);
    }
    words
}

/// A command of `ash` to print, such as `ash log 12`.
pub fn ash(rest: &str) -> String {
    format!("{} {rest}", ash_words().join(" "))
}

/// `a, b and c`
pub fn listed(texts: &[String]) -> String {
    match texts {
        [first @ .., last] if !first.is_empty() => format!("{} and {last}", first.join(", ")),
        _ => texts.concat(),
    }
}

#[cfg(unix)]
fn units(text: &OsStr) -> Vec<u16> {
    use std::os::unix::ffi::OsStrExt;
    text.as_bytes()
        .iter()
        .map(|byte| u16::from(*byte))
        .collect()
}

#[cfg(unix)]
fn from_units(units: &[u16]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(units.iter().map(|unit| *unit as u8).collect())
}

#[cfg(windows)]
fn units(text: &OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    text.encode_wide().collect()
}

#[cfg(windows)]
fn from_units(units: &[u16]) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    OsString::from_wide(units)
}

impl Serialize for Text {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let form = match self.0.to_str() {
            Some(text) => Form::Plain(text.into()),
            None => Form::Units(units(&self.0)),
        };
        form.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Form::deserialize(deserializer)? {
            Form::Plain(text) => Self(text.into_owned().into()),
            Form::Units(units) => Self(from_units(&units)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_argument_survives_json() {
        let round = |text: &Text| {
            let json = serde_json::to_string(text).unwrap();
            assert_eq!(
                &serde_json::from_str::<Text>(&json).unwrap(),
                text,
                "{json}"
            );
            json
        };
        assert_eq!(round(&"a \"漢\"\n".into()), r#""a \"漢\"\n""#);
        assert_eq!(round(&"".into()), r#""""#);
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let odd = OsString::from_vec(vec![b'a', 0xff, b'/']);
            assert_eq!(round(&odd.into()), "[97,255,47]");
        }
    }
}
