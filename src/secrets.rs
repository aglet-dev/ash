//! Values that nobody is to see: those of the files given to `--env-file`.
//!
//! They are hidden in what `ash` prints, not in the log, which stays as the
//! command has written it. A value is also found in Base64, in hexadecimal and
//! as in an address, but in no other form, nor if it is split or encrypted.

use std::borrow::Cow;
use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use regex::bytes::{Regex, RegexBuilder};

use crate::encoded::{self, Found};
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

    /// Where values stand in the text, in order. None overlaps with another.
    fn find(&self, text: &[u8]) -> Vec<Found> {
        let (Some(pattern), Some(known)) = (self.pattern(), &self.0) else {
            return Vec::new();
        };
        let values = encoded::Values {
            pattern,
            shortest: known.values.last().map_or(0, String::len),
            has_blank: known.values.iter().any(|value| value.contains(' ')),
        };
        let mut found = encoded::find(text, &values);
        found.extend(pattern.find_iter(text).map(|value| Found {
            range: value.range(),
            has_breaks: false,
        }));
        found.sort_unstable_by_key(|value| (value.range.start, value.range.end));
        found.dedup_by(|next, last| {
            let overlaps = next.range.start < last.range.end;
            if overlaps {
                last.range.end = last.range.end.max(next.range.end);
                last.has_breaks |= next.has_breaks;
            }
            overlaps
        });
        found
    }

    pub fn hide<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let found = self.find(text.as_bytes());
        if found.is_empty() {
            return Cow::Borrowed(text);
        }
        self.note();
        let (mut hidden, mut done) = (Vec::with_capacity(text.len()), 0);
        for value in &found {
            hidden.extend(&text.as_bytes()[done..value.range.start]);
            put_sign(value, text.as_bytes(), &mut hidden);
            done = value.range.end;
        }
        hidden.extend(&text.as_bytes()[done..]);
        Cow::Owned(String::from_utf8_lossy(&hidden).into_owned())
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
            longest: self.0.as_ref().map_or(0, |known| {
                let longest = known.values.first().map_or(0, String::len);
                encoded::longest(longest)
            }),
        }
    }
}

/// One for each line, so that the lines of a log keep their numbers.
fn put_sign(value: &Found, text: &[u8], to: &mut Vec<u8>) {
    to.extend(HIDDEN.as_bytes());
    let mut at = value.range.start;
    while value.has_breaks && at < value.range.end {
        let length = encoded::line_break(&text[at..value.range.end]);
        if let Some(length) = length {
            to.extend(&text[at..at + length]);
            to.extend(HIDDEN.as_bytes());
        }
        at += length.unwrap_or(1);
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
    /// Bytes that a value can take in the text.
    longest: usize,
}

impl<R: Read> Reader<'_, R> {
    fn fill(&mut self) -> io::Result<()> {
        self.ready.clear();
        self.taken = 0;
        let start = self.read.len();
        self.read.resize(start + PIECE.max(self.longest), 0);
        let read = self.from.read(&mut self.read[start..]);
        self.read.truncate(start + *read.as_ref().unwrap_or(&0));
        self.is_over = read? == 0;
        if self.secrets.is_empty() {
            std::mem::swap(&mut self.ready, &mut self.read);
            return Ok(());
        }
        // Every value that starts before this is there as a whole.
        let safe = match self.is_over {
            true => self.read.len(),
            false => self.read.len().saturating_sub(self.longest),
        };
        let mut done = 0;
        for value in self.secrets.find(&self.read) {
            if value.range.start >= safe && !self.is_over {
                break;
            }
            self.ready.extend(&self.read[done..value.range.start]);
            put_sign(&value, &self.read, &mut self.ready);
            self.secrets.note();
            done = value.range.end;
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

    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    fn base64(bytes: &[u8]) -> String {
        let mut text = String::new();
        for three in bytes.chunks(3) {
            let all = (0..3).fold(0, |all, at| {
                all << 8 | u32::from(*three.get(at).unwrap_or(&0))
            });
            for at in 0..4 {
                let digit = ALPHABET[(all >> (18 - 6 * at)) as usize & 63];
                text.push(if at > three.len() { '=' } else { digit.into() });
            }
        }
        text
    }

    /// With a line break after so many characters.
    fn wrapped(text: &str, width: usize, line_break: &str) -> String {
        let text: Vec<char> = text.chars().collect();
        let lines: Vec<String> = text
            .chunks(width)
            .map(|line| line.iter().collect())
            .collect();
        lines.join(line_break)
    }

    /// Whatever stands before and after it, in each alphabet, and with line breaks.
    #[test]
    fn values_are_hidden_in_base64() {
        const VALUE: &str = "s3cr\u{e9}t?>~\u{fb}\u{ff}-0";
        let secrets = secrets(&[VALUE, "another-value"]);
        assert!(base64(VALUE.as_bytes()).contains(['+', '/']));
        let once = regex::Regex::new(r"(\*\*\*)+").unwrap();
        for before in ["", "a", "ab", "user:", "\u{fc}\n"] {
            for after in ["", "\n", "ab", "abc", "\u{fc}ber alles"] {
                let whole = base64(format!("{before}{VALUE}{after}").as_bytes());
                let forms = [
                    whole.clone(),
                    whole.trim_end_matches('=').to_owned(),
                    whole.replace('+', "-").replace('/', "_"),
                    whole.replace('/', "\\/"),
                    whole
                        .replace('+', "%2B")
                        .replace('/', "%2f")
                        .replace('=', "%3D"),
                ];
                for form in &forms {
                    let hidden = secrets.hide(form).into_owned();
                    // No digit is left that has something of the value.
                    let rest: Vec<&str> = hidden.split("***").collect();
                    assert_eq!(rest.len(), 2, "{form}: {hidden}");
                    assert!(form.starts_with(rest[0]), "{form}: {hidden}");
                    assert_eq!(rest[0].len(), before.len() * 8 / 6, "{form}: {hidden}");
                    let left = rest[1].trim_end_matches(['=', '%', '3', 'D']).len();
                    assert!(left <= (after.len() * 8).div_ceil(6), "{form}: {hidden}");
                    assert!(!after.is_empty() || rest[1].is_empty(), "{form}: {hidden}");
                }
                for width in [5, 16, 19] {
                    for line_break in ["\n", "\r\n", "\n    ", "\\n", "\\r\\n"] {
                        let form = wrapped(&whole, width, line_break);
                        let hidden = secrets.hide(&form).into_owned();
                        let bare = hidden.replace(line_break, "");
                        let expected = secrets.hide(&whole).into_owned();
                        assert_eq!(once.replace_all(&bare, "***"), expected, "{form}");
                        let count = |text: &str| text.matches(line_break).count();
                        assert_eq!(count(&hidden), count(&form), "{form}: {hidden}");
                    }
                }
            }
        }
        let header = format!("Authorization: Basic {}", base64(b"me:another-value"));
        assert_eq!(secrets.hide(&header), "Authorization: Basic bWU6***");
    }

    #[test]
    fn values_are_hidden_in_hexadecimal_and_in_addresses() {
        const VALUE: &str = "p\u{e4}ss/w0rd +&=x";
        let secrets = secrets(&[VALUE]);
        let hex: String = VALUE.bytes().map(|byte| format!("{byte:02x}")).collect();
        for (text, expected) in [
            (hex.clone(), "***"),
            (hex.to_uppercase(), "***"),
            (format!("0x61{hex}0a"), "0x61***0a"),
            (format!("a{hex}"), "a***"),
            (wrapped(&hex, 12, "\n"), "***\n***\n***"),
            ("p%C3%A4ss%2Fw0rd%20%2B%26%3Dx".into(), "***"),
            ("?p=p%c3%a4ss%2fw0rd+%2b%26%3dx&q=1".into(), "?p=***&q=1"),
            ("/p%C3%A4ss/w0rd%20+&=x 100% ok".into(), "/*** 100% ok"),
            (
                "p%C3%A4ss%2Fw0rd%20%2B%26%3D 50%".into(),
                "p%C3%A4ss%2Fw0rd%20%2B%26%3D 50%",
            ),
        ] {
            assert_eq!(secrets.hide(&text), expected, "{text}");
        }
    }

    /// Nothing else is taken for a value.
    #[test]
    fn other_text_stays() {
        let secrets = secrets(&["hunter2-hunter2", "12345678"]);
        for text in [
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
            "src/some/long/path/to_a_file-with-a-name.rs and\nanother/line/of/it",
            "aHVudGVyMi1odW50ZXIz",
            "100%25 of a+b%2Fc \\n\\t \\",
            "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk",
            "%",
            "%2",
            "\\",
            "=",
        ] {
            assert_eq!(secrets.hide(text), text);
        }
    }

    /// Of a longer value and in small pieces, too.
    #[test]
    fn an_encoded_value_is_found_across_pieces() {
        let long = "x1Y".repeat(700);
        let secrets = secrets(&["0123456789", &long]);
        let line = format!("before {} after\n", base64(b"a:0123456789:b"));
        let text = line.repeat(400) + &wrapped(&base64(long.as_bytes()), 76, "\n") + "\nend\n";
        let first = secrets.hide(&line).into_owned();
        assert!(first.contains("***"), "{first}");
        for size in [7, 1000, 1 << 20] {
            let mut found = Vec::new();
            let mut reader = secrets.reader(Slow(text.as_bytes(), size));
            reader.read_to_end(&mut found).unwrap();
            let found = String::from_utf8(found).unwrap();
            assert_eq!(found, secrets.hide(&text), "{size}");
            assert!(found.starts_with(&first), "{size}");
            assert_eq!(found.lines().count(), text.lines().count());
            let rest = found.lines().skip(400);
            assert!(
                rest.clone().all(|line| line == "***" || line == "end"),
                "{found}"
            );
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
