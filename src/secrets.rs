//! Values that nobody is to see: those of the files given to `--env-file`.
//!
//! They are hidden in what `ash` prints, not in the log, which stays as the
//! command has written it. Only the value itself is known, so one that a
//! command prints in another form, such as Base64, is not found.

use std::borrow::Cow;
use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use regex::bytes::{Regex, RegexBuilder};

use crate::env_file;
use crate::targets::Place;
use crate::voice;

/// Stands for a value.
pub const HIDDEN: &str = "***";
/// Told once to whoever sees that.
pub fn note() -> &'static str {
    voice::either(
        "*** stands for a value from --env-file; the log has it as it was printed",
        "*** stands for a value from a file with variables",
    )
}

/// A shorter value, such as a port, is most often no secret, and would take the
/// place of too much.
const MIN_CHARS: usize = 8;
/// The same goes for these.
const COMMON: [&str; 10] = [
    "localhost",
    "127.0.0.1",
    "development",
    "production",
    "disabled",
    "critical",
    "information",
    "password",
    "postgres",
    "username",
];
/// Bytes that the search may take. The values of a file have at most 1 MB.
const MAX_SEARCH: usize = 1 << 28;
/// Bytes that are looked through at a time.
const PIECE: usize = 64 * 1024;

#[derive(Clone, Default)]
pub struct Secrets(Option<Arc<Known>>);

#[derive(Default)]
struct Known {
    /// The longest first, since one can be the beginning of another.
    values: Vec<String>,
    pattern: OnceLock<Regex>,
    was_seen: AtomicBool,
    /// Files whose values are not known.
    unread: Vec<String>,
}

/// Never what they are.
impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.0.as_ref().map_or(0, |known| known.values.len());
        write!(f, "Secrets({count})")
    }
}

impl Secrets {
    /// Those that commands in this place get, as the files have them now.
    pub fn of(place: &Place) -> Self {
        let files = place.env.files.iter().chain(&place.own_env.files);
        let (mut values, mut unread) = (Vec::new(), Vec::new());
        for file in files {
            match env_file::read(file.as_path()) {
                Ok(variables) => {
                    let texts = variables.into_values().map(|value| value.0.into_string());
                    values.extend(texts.flatten());
                }
                Err(_) => unread.push(file.shown().into_owned()),
            }
        }
        Self::new(values, unread)
    }

    fn new(given: Vec<String>, unread: Vec<String>) -> Self {
        let mut values: Vec<String> = given.iter().flat_map(|value| parts(value)).collect();
        values.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
        values.dedup();
        if values.is_empty() && unread.is_empty() {
            return Self::default();
        }
        Self(Some(Arc::new(Known {
            values,
            unread,
            ..Known::default()
        })))
    }

    /// These and those: a file may have changed while a command ran.
    pub fn and(self, others: &Self) -> Self {
        let (Some(own), Some(other)) = (&self.0, &others.0) else {
            return if self.0.is_some() {
                self
            } else {
                others.clone()
            };
        };
        if own.values == other.values {
            return self;
        }
        let values = [&own.values[..], &other.values].concat();
        Self::new(values, own.unread.clone())
    }

    pub fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(|known| known.values.is_empty())
    }

    /// Whether one of them was there to hide.
    pub fn was_seen(&self) -> bool {
        let known = self.0.as_ref();
        known.is_some_and(|known| known.was_seen.load(Ordering::Relaxed))
    }

    /// Says so if a file is gone, whose values are then not hidden.
    pub fn problems(&self) -> impl Iterator<Item = String> {
        let unread = self.0.iter().flat_map(|known| &known.unread);
        unread.map(|file| format!("cannot read {file} now, so its values are not hidden"))
    }

    fn pattern(&self) -> Option<&Regex> {
        let known = self.0.as_ref().filter(|known| !known.values.is_empty())?;
        Some(known.pattern.get_or_init(|| {
            let mut forms: Vec<String> = known.values.iter().map(|v| regex::escape(v)).collect();
            // Text in JSON has them with other quotes and backslashes.
            let in_json = known.values.iter().map(|value| escaped(value));
            let in_json = in_json.zip(&known.values).filter(|(form, v)| form != *v);
            forms.splice(0..0, in_json.map(|(form, _)| regex::escape(&form)));
            let pattern = RegexBuilder::new(&forms.join("|"))
                .size_limit(MAX_SEARCH)
                .build();
            pattern.expect("the values are escaped")
        }))
    }

    fn note(&self) {
        if let Some(known) = &self.0 {
            known.was_seen.store(true, Ordering::Relaxed);
        }
    }

    pub fn hide<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let found = self
            .pattern()
            .map(|pattern| pattern.replace_all(text.as_bytes(), HIDDEN.as_bytes()));
        match found {
            Some(Cow::Owned(hidden)) => {
                self.note();
                Cow::Owned(String::from_utf8_lossy(&hidden).into_owned())
            }
            _ => Cow::Borrowed(text),
        }
    }

    /// The same for text in JSON, which stays valid.
    pub fn hide_json(&self, json: &str) -> String {
        if self.is_empty() {
            return json.to_owned();
        }
        let mut out = String::with_capacity(json.len());
        let mut rest = json;
        while !rest.is_empty() {
            if let Some(text) = rest.strip_prefix('"') {
                let end = end_of_string(text);
                out.push('"');
                out += &self.hide(&text[..end]);
                out += &text[end..(end + 1).min(text.len())];
                rest = &text[(end + 1).min(text.len())..];
                continue;
            }
            let end = rest.find('"').unwrap_or(rest.len());
            for piece in rest[..end].split_inclusive([',', ':', '[', ']', '{', '}']) {
                // A number, which can only become a text.
                let word = piece.trim_end_matches([',', ':', '[', ']', '{', '}']);
                match self.hide(word.trim()) {
                    Cow::Owned(hidden) => {
                        out += &format!("\"{hidden}\"");
                        out += &piece[word.len()..];
                    }
                    Cow::Borrowed(_) => out += piece,
                }
            }
            rest = &rest[end..];
        }
        out
    }

    /// Reads on with the values hidden, and every other byte as it is.
    pub fn reader<R: Read>(&self, from: R) -> Reader<'_, R> {
        Reader {
            secrets: self,
            from,
            read: Vec::new(),
            ready: Vec::new(),
            taken: 0,
            is_over: false,
        }
    }
}

/// Where the text of a string in JSON ends.
fn end_of_string(text: &str) -> usize {
    let mut is_escaped = false;
    let end = text.bytes().position(|byte| {
        let ends = byte == b'"' && !is_escaped;
        is_escaped = byte == b'\\' && !is_escaped;
        ends
    });
    end.unwrap_or(text.len())
}

fn escaped(value: &str) -> String {
    let json = serde_json::to_string(value).expect("text serializes");
    json[1..json.len() - 1].to_owned()
}

/// What to look for: each line of a value, and the password in an address.
fn parts(value: &str) -> Vec<String> {
    let is_secret = |part: &&str| {
        let is_common = COMMON.iter().any(|word| word.eq_ignore_ascii_case(part));
        // Without the path of a file, nobody finds an error in it.
        let is_path = part.starts_with('/') && Path::new(part).exists();
        part.chars().count() >= MIN_CHARS && !is_common && !is_path && !is_own_address(part)
    };
    let lines = value.lines().map(str::trim);
    let login = value.split_once("://").map(|(_, rest)| rest);
    let login = login.and_then(|rest| rest.split(['/', '?', '#']).next()?.rsplit_once('@'));
    let password = login.and_then(|(login, _)| login.split_once(':'));
    let password = password.map(|(_, password)| password);
    let parts = lines.chain(password).filter(is_secret);
    parts.map(str::to_owned).collect()
}

/// `http://localhost:3000/api` or `localhost:3000`: where a server on this machine
/// is, which has to be seen. With a login or a query, it may hold more than that.
fn is_own_address(value: &str) -> bool {
    let (scheme, rest) = value.split_once("://").unwrap_or(("", value));
    let host = rest.split('/').next().unwrap_or_default();
    let host = match host.rsplit_once(':') {
        Some((host, port)) if port.bytes().all(|byte| byte.is_ascii_digit()) => host,
        _ => host,
    };
    scheme.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && matches!(host, "localhost" | "127.0.0.1" | "0.0.0.0" | "[::1]")
        && !rest.contains(['?', '#', '@', ' '])
}

pub struct Reader<'a, R> {
    secrets: &'a Secrets,
    from: R,
    /// Read, but not looked through to its end: a value may go on.
    read: Vec<u8>,
    ready: Vec<u8>,
    /// Bytes of `ready` that were handed out.
    taken: usize,
    is_over: bool,
}

impl<R: Read> Reader<'_, R> {
    fn fill(&mut self) -> io::Result<()> {
        self.ready.clear();
        self.taken = 0;
        let start = self.read.len();
        self.read.resize(start + PIECE, 0);
        let read = self.from.read(&mut self.read[start..]);
        self.read.truncate(start + *read.as_ref().unwrap_or(&0));
        self.is_over = read? == 0;
        let Some(pattern) = self.secrets.pattern() else {
            std::mem::swap(&mut self.ready, &mut self.read);
            return Ok(());
        };
        // Every value that starts before this is there as a whole.
        let longest = pattern.as_str().len();
        let safe = match self.is_over {
            true => self.read.len(),
            false => self.read.len().saturating_sub(longest),
        };
        let mut done = 0;
        for found in pattern.find_iter(&self.read) {
            if found.start() >= safe && !self.is_over {
                break;
            }
            self.ready.extend(&self.read[done..found.start()]);
            self.ready.extend(HIDDEN.as_bytes());
            self.secrets.note();
            done = found.end();
        }
        let end = safe.max(done);
        self.ready.extend(&self.read[done..end]);
        self.read.drain(..end);
        Ok(())
    }
}

impl<R: Read> Read for Reader<'_, R> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        while self.taken == self.ready.len() {
            if self.is_over {
                return Ok(0);
            }
            self.fill()?;
        }
        let count = to.len().min(self.ready.len() - self.taken);
        to[..count].copy_from_slice(&self.ready[self.taken..self.taken + count]);
        self.taken += count;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secrets(values: &[&str]) -> Secrets {
        let values = values.iter().map(|value| (*value).to_owned()).collect();
        Secrets::new(values, Vec::new())
    }

    #[test]
    fn values_are_hidden_wherever_they_stand() {
        let secrets = secrets(&["hunter2-hunter2", "hunter2-hunter2-more", "a\"b\\c d e f"]);
        for (text, expected) in [
            ("nothing", "nothing"),
            ("key=hunter2-hunter2;", "key=***;"),
            // The longer one, and not a part of it
            ("hunter2-hunter2-more", "***"),
            ("xhunter2-hunter2hunter2-hunter2", "x******"),
            ("a\"b\\c d e f", "***"),
            // As in JSON
            (r#"{"a":"a\"b\\c d e f"}"#, r#"{"a":"***"}"#),
            ("hunter2", "hunter2"),
        ] {
            assert_eq!(secrets.hide(text), expected);
        }
        assert!(secrets.was_seen());
        assert_eq!(format!("{secrets:?}"), "Secrets(3)");
    }

    #[test]
    fn only_what_can_be_a_secret_is_one() {
        let here = std::env::current_dir().unwrap();
        for value in [
            "",
            "3000",
            "true",
            "seven77",
            "localhost",
            "Production",
            "http://localhost:3000/api",
            "redis://127.0.0.1:6379",
            "localhost:5432",
            "password",
            here.to_str().unwrap(),
        ] {
            assert!(secrets(&[value]).is_empty(), "{value}");
        }
        for value in [
            "http://localhost:3000/?key=abc",
            "http://me:pw@localhost:3000",
            "http://localhost.example.com",
            "localhost:secret",
            "/no/such/path/at/all",
        ] {
            assert!(!secrets(&[value]).is_empty(), "{value}");
        }
        let url = secrets(&["postgres://admin:s3cret-pass@db.local:5432/x"]);
        assert_eq!(url.hide("password s3cret-pass"), "password ***");
        assert_eq!(url.hide("db.local"), "db.local");
        let key = secrets(&["-----BEGIN\nMIIEpAIBAAKC\nabc=\n-----END"]);
        assert_eq!(key.hide("  MIIEpAIBAAKC"), "  ***");
        assert_eq!(key.hide("abc="), "abc=");
    }

    #[test]
    fn json_stays_valid() {
        let secrets = secrets(&["12345678", "a \"quoted\" one", "resulting"]);
        for (json, expected) in [
            ("12345678", "\"***\""),
            (
                r#"{"a":12345678,"b":[1,12345678],"c":"x12345678"}"#,
                r#"{"a":"***","b":[1,"***"],"c":"x***"}"#,
            ),
            (r#"["a \"quoted\" one","\\",2]"#, r#"["***","\\",2]"#),
            (r#"{"resulting":true}"#, r#"{"***":true}"#),
            ("null", "null"),
        ] {
            let hidden = secrets.hide_json(json);
            assert_eq!(hidden, expected);
            serde_json::from_str::<serde_json::Value>(&hidden).unwrap();
        }
    }

    /// Hands out as few bytes at a time as it is told to.
    struct Slow<'a>(&'a [u8], usize);

    impl Read for Slow<'_> {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            let count = self.1.min(self.0.len()).min(to.len());
            to[..count].copy_from_slice(&self.0[..count]);
            self.0 = &self.0[count..];
            Ok(count)
        }
    }

    #[test]
    fn a_value_is_found_across_pieces() {
        let secrets = secrets(&["0123456789", "0123456789abcdef"]);
        let text = b"\xff0123456789\r\n0123456789abcdef 012345678 0123456789".repeat(50);
        let expected = b"\xff***\r\n*** 012345678 ***".repeat(50);
        for size in [1, 2, 7, 16, 1000, 1 << 20] {
            let mut found = Vec::new();
            let mut reader = secrets.reader(Slow(&text, size));
            reader.read_to_end(&mut found).unwrap();
            assert_eq!(found, expected, "{size}");
        }
    }
}
