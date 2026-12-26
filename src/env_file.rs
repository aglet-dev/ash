//! Files with variables, as given to `--env-file`.
//!
//! The programs that read such files differ in what they make of a `$` or a
//! backslash. What does not mean the same to all of them is refused. No message
//! has anything of the content, which is secret.

use std::fs;
use std::path::Path;

use crate::cmdline::is_variable;
use crate::model::{Error, ErrorCode};
use crate::targets::{Env, Variables};
use crate::text::Text;
use crate::voice;

/// Larger than any list of variables.
const MAX_BYTES: u64 = 1 << 20;

/// The variables of a layer: those of its files, and then its own, which win.
pub fn variables(env: &Env) -> Result<Variables, Error> {
    let mut all = Variables::new();
    for path in &env.files {
        all.extend(read(path.as_path())?);
    }
    all.extend(env.vars.clone());
    Ok(all)
}

/// Whole paths, since commands run elsewhere.
pub fn paths(files: Vec<impl AsRef<Path>>, current: &Path) -> Vec<Text> {
    let whole = |file: &_| {
        let file = current.join(file);
        std::path::absolute(&file).unwrap_or(file).into()
    };
    files.iter().map(whole).collect()
}

pub fn read(path: &Path) -> Result<Variables, Error> {
    let shown = path.display();
    let file = voice::either("--env-file", "the file");
    let failed = |problem: String| Error::new(ErrorCode::EnvFile, problem);
    let cannot = |error| failed(format!("cannot read {file} {shown}: {error}"));
    let metadata = fs::metadata(path).map_err(cannot)?;
    // It is read each time, which a pipe does not allow.
    if !metadata.is_file() {
        return Err(failed(format!("{file} {shown} is no regular file")));
    }
    if metadata.len() > MAX_BYTES {
        return Err(failed(format!("{file} {shown} is larger than 1 MB")));
    }
    let bytes = fs::read(path).map_err(cannot)?;
    let text = String::from_utf8(bytes);
    let text = text.map_err(|_| failed(format!("{file} {shown} is no text in UTF-8")))?;
    parse(&text).map_err(|(line, problem)| {
        let forms = match voice::is_own() {
            true => format!(
                "\nwhich forms it can have: {}",
                crate::text::ash("skills run")
            ),
            false => String::new(),
        };
        failed(format!("{file} {shown}, line {line}: {problem}{forms}"))
    })
}

/// The number of a line, and what is wrong with it.
type Problem = (usize, &'static str);

const UNCLEAR: &str = "a $, a backslash or a backtick means something else to each program; put the \
                       value into single quotes to keep it as it is";

fn parse(text: &str) -> Result<Variables, Problem> {
    let mut variables = Variables::new();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rest = text;
    let mut number = 0;
    while !rest.is_empty() {
        number += 1;
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            rest = after;
            continue;
        }
        if line.contains('\0') {
            return Err((number, "it has a NUL"));
        }
        let form = (number, "it does not have the form KEY=VALUE");
        let (name, value) = line.split_once('=').ok_or(form)?;
        let name = name.trim_end();
        let name = match name.strip_prefix("export") {
            Some(name) if name.starts_with([' ', '\t']) => name.trim_start(),
            _ => name,
        };
        if !is_variable(name) {
            let problem = "the name has something else than letters, digits and '_'";
            return Err((number, problem));
        }
        let value = value.trim_start();
        let value = match value.chars().next() {
            Some(quote @ ('\'' | '"')) => {
                // It can go on in the lines that follow.
                let start = rest.len() - rest.trim_start().len();
                let start = start + rest[start..].find('=').expect("it was found") + 1;
                let start = start + rest[start..].find(quote).expect("it was found") + 1;
                let (value, length) = match quote {
                    '\'' => single(&rest[start..]),
                    _ => double(&rest[start..]),
                }
                .map_err(|problem| (number, problem))?;
                let quoted = &rest[start..start + length];
                let first = number;
                number += quoted.matches('\n').count();
                let end = &rest[start + length..];
                let (behind, next) = end.split_once('\n').unwrap_or((end, ""));
                let behind = behind.trim();
                if !behind.is_empty() && !behind.starts_with('#') {
                    return Err((number, "something follows after the closing quote"));
                }
                if value.contains('\0') {
                    return Err((first, "it has a NUL"));
                }
                rest = next;
                value
            }
            _ => {
                rest = after;
                plain(value).map_err(|problem| (number, problem))?
            }
        };
        variables.insert(name.to_owned(), value.into());
    }
    Ok(variables)
}

/// A value without quotes, up to a comment.
fn plain(value: &str) -> Result<String, &'static str> {
    let is_comment = |(at, _): &(usize, &str)| *at == 0 || value[..*at].ends_with([' ', '\t']);
    let end = value.match_indices('#').find(is_comment);
    let value = value[..end.map_or(value.len(), |(at, _)| at)].trim_end();
    if value.contains(['$', '\\', '`']) {
        return Err(UNCLEAR);
    }
    if value.contains(['\'', '"']) {
        return Err("a quote has to stand around the whole value");
    }
    Ok(value.to_owned())
}

const OPEN: &str = "the quote that starts here is not closed";

/// The value, and how long it is with the closing quote.
fn single(text: &str) -> Result<(String, usize), &'static str> {
    let end = text.find('\'').ok_or(OPEN)?;
    Ok((text[..end].replace("\r\n", "\n"), end + 1))
}

fn double(text: &str) -> Result<(String, usize), &'static str> {
    let mut value = String::new();
    let mut chars = text.char_indices();
    while let Some((at, char)) = chars.next() {
        value.push(match char {
            '"' => return Ok((value.replace("\r\n", "\n"), at + 1)),
            '\\' => match chars.next().ok_or(OPEN)?.1 {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                same @ ('"' | '\\' | '$' | '`') => same,
                _ => return Err(UNCLEAR),
            },
            '$' | '`' => return Err(UNCLEAR),
            char => char,
        });
    }
    Err(OPEN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_forms_are_read() {
        let text = "\u{feff}# a comment\n\nPORT=3000\r\nexport NAME = John Smith  # who\n\
                    URL=http://x/#top\nEMPTY=\nNOTHING=# only a comment\nSINGLE='a $b \\n \"c\" # d'\n\
                    DOUBLE=\"a\\tb \\$c \\\"d\\\"\" # e\nexported=1\nKEY='-----BEGIN\nabc=\n-----END'\n\
                    LONG=\"one\ntwo\\nthree\"\nPORT=3001\nLAST=x";
        let found = parse(text).unwrap();
        let found: Vec<_> = found
            .iter()
            .map(|(name, value)| (name.as_str(), value.shown().into_owned()))
            .collect();
        let expected = [
            ("DOUBLE", "a\tb $c \"d\""),
            ("EMPTY", ""),
            ("KEY", "-----BEGIN\nabc=\n-----END"),
            ("LAST", "x"),
            ("LONG", "one\ntwo\nthree"),
            ("NAME", "John Smith"),
            ("NOTHING", ""),
            ("PORT", "3001"),
            ("SINGLE", "a $b \\n \"c\" # d"),
            ("URL", "http://x/#top"),
            ("exported", "1"),
        ];
        assert_eq!(
            found,
            expected.map(|(name, value)| (name, value.to_owned()))
        );
    }

    #[test]
    fn what_is_not_clear_is_refused_with_its_line() {
        for (text, line) in [
            ("A=1\nB", 2),
            ("A: 1", 1),
            ("A-B=1", 1),
            ("1A=1", 1),
            ("=1", 1),
            ("export A", 1),
            ("A=$B", 1),
            ("A=C:\\x", 1),
            ("A=`date`", 1),
            ("A=\"${B}\"", 1),
            ("A=\"\\x\"", 1),
            ("A=it's", 1),
            ("A='x' y", 1),
            ("A='x\ny' z", 2),
            ("A='x\ny'\nB='z\n", 3),
            ("A='x\ny'\nB", 3),
            ("A=\"x", 1),
            ("A=\0", 1),
        ] {
            let problem = parse(text).unwrap_err();
            assert_eq!(problem.0, line, "{text:?}: {}", problem.1);
        }
    }

    #[test]
    fn no_input_makes_it_panic() {
        let parts = [
            "A", "=", "'", "\"", "\\", "$", "#", "\n", "\r", " ", "export", "é",
        ];
        let count = parts.len();
        for n in 0..count.pow(5) {
            let picks = (0..5u32).map(|at| parts[n / count.pow(at) % count]);
            let _ = parse(&picks.collect::<String>());
        }
    }
}
