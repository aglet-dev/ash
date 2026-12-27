//! The small part of the shell language that `ash` runs by itself, the same way
//! on every system.
//!
//! Everything else is refused with the place where it stands. Nothing is ever
//! passed on literally where a shell would have given it a meaning.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::text::{Text, command_line};
use crate::voice::renamed;

/// What a run executes: pipelines, one after the other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Script {
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub link: Link,
    /// The pipeline as it was written.
    pub source: String,
    pub commands: Vec<Simple>,
}

/// When a pipeline runs. `&&` and `||` bind equally and from left to right, so
/// that depends only on how the one that ran last has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    /// The first one, or one after `;` or a line break.
    Always,
    IfOk,
    IfFailed,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Simple {
    pub env: Vec<(String, Text)>,
    /// The program and its arguments. Never empty.
    pub argv: Vec<Text>,
    /// The text of `--shell`, which takes the place of `argv`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<Text>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redirects: Vec<Redirect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    Out,
    Err,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Redirect {
    /// `< FILE`
    Read(Text),
    /// `> FILE`, `2>> FILE`, or both streams for `&> FILE`.
    Write {
        streams: Vec<Stream>,
        path: Text,
        append: bool,
    },
    /// `2>&1`: `stream` goes where `to` goes at this point.
    Copy { stream: Stream, to: Stream },
}

impl Script {
    /// A program with its arguments, as they are. `KEY=VALUE` before the
    /// program sets a variable.
    pub fn from_argv(words: &[Text]) -> Option<Self> {
        let env: Vec<_> = words.iter().map_while(assignment).collect();
        let argv = words[env.len()..].to_vec();
        let words: Vec<_> = words.iter().map(Text::as_os_str).collect();
        (!argv.is_empty()).then(|| Self {
            steps: vec![Step {
                link: Link::Always,
                source: command_line(&words),
                commands: vec![Simple {
                    env,
                    argv,
                    ..Simple::default()
                }],
            }],
        })
    }

    /// A text for the shell of the system.
    pub fn from_shell(text: &Text) -> Self {
        Self {
            steps: vec![Step {
                link: Link::Always,
                source: text.shown().into_owned(),
                commands: vec![Simple {
                    shell: Some(text.clone()),
                    ..Simple::default()
                }],
            }],
        }
    }

    pub fn parse(source: &str) -> Result<Self, Problem> {
        Parser::new(source).script()
    }

    /// The commands in a text for the shell, only to know which these are. What the
    /// shell would replace stands in their words as it was written. `None` if there
    /// is more in it than commands one after the other.
    pub fn outline(text: &str) -> Option<Self> {
        let parser = Parser {
            is_outline: true,
            ..Parser::new(text)
        };
        parser.script().ok()
    }

    /// One word that says what it does, such as `build` for `cargo build`.
    pub fn nickname(&self) -> String {
        let first = self.steps.first().and_then(|step| step.commands.first());
        let Some(first) = first.filter(|command| command.shell.is_none()) else {
            return "sh".to_owned();
        };
        let is_word = |word: &str| {
            let is_allowed =
                |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_:".contains(c);
            word.starts_with(|c: char| c.is_ascii_lowercase()) && word.chars().all(is_allowed)
        };
        let words = first.argv.iter().skip(1).map(Text::shown);
        // As in `npm run dev`
        let mut words = words.filter(|word| is_word(word) && word != "run");
        let program = first.argv.first().map(Text::as_path);
        let program = program.and_then(|path| path.file_stem());
        let program = program.unwrap_or_default().to_string_lossy();
        words.next().unwrap_or(program).into_owned()
    }

    /// The arguments with which `ash run` runs it.
    pub fn words(&self) -> Vec<String> {
        let mut commands = self.steps.iter().flat_map(|step| &step.commands);
        match commands.any(|command| command.shell.is_some()) {
            true => vec!["--shell".to_owned(), self.source()],
            false => vec![self.source()],
        }
    }

    /// The command as it was given.
    pub fn source(&self) -> String {
        let mut source = String::new();
        for step in &self.steps {
            source += match step.link {
                _ if source.is_empty() => "",
                Link::Always => "; ",
                Link::IfOk => " && ",
                Link::IfFailed => " || ",
            };
            source += &step.source;
        }
        source
    }
}

/// The two parts of `KEY=VALUE`.
pub fn assignment(word: &Text) -> Option<(String, Text)> {
    let (name, value) = word.0.to_str()?.split_once('=')?;
    is_variable(name).then(|| (name.to_owned(), Text::from(value)))
}

/// Whether a variable can have this name.
pub fn is_variable(text: &str) -> bool {
    let is_word = |c: char| c == '_' || c.is_ascii_alphanumeric();
    text.chars().all(is_word) && text.starts_with(|c: char| !c.is_ascii_digit())
}

/// Why a command line cannot be run, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub kind: Kind,
    /// The line and the column in characters, both from 1.
    pub line: usize,
    pub column: usize,
    /// What stands there.
    pub found: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// A shell can run it.
    Unsupported,
    /// It would not run in a shell either, such as a quote without an end.
    Malformed,
    /// It starts with `cd DIR &&`, and `rest` is what follows.
    ChangeDirectory { dir: String, rest: String },
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}` at ", self.found)?;
        if self.line > 1 {
            write!(f, "line {}, ", self.line)?;
        }
        write!(f, "column {}: {}", self.column, renamed(&self.reason))
    }
}

/// Words that only mean something to a shell. Commands that also exist as
/// programs, such as `echo`, `test`, `true`, `pwd` and `kill`, are not here.
const KEYWORDS: [&str; 19] = [
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "select", "function", "coproc", "[[", "{", "}", "!",
];
const BUILTINS: [&str; 50] = [
    ".",
    ":",
    "alias",
    "bg",
    "bind",
    "break",
    "builtin",
    "caller",
    "command",
    "compgen",
    "complete",
    "continue",
    "declare",
    "dirs",
    "disown",
    "enable",
    "eval",
    "exec",
    "exit",
    "export",
    "fc",
    "fg",
    "getopts",
    "hash",
    "history",
    "jobs",
    "let",
    "local",
    "logout",
    "mapfile",
    "popd",
    "pushd",
    "read",
    "readarray",
    "readonly",
    "return",
    "set",
    "shift",
    "shopt",
    "source",
    "suspend",
    "times",
    "trap",
    "type",
    "typeset",
    "ulimit",
    "umask",
    "unalias",
    "unset",
    "wait",
];

/// What stands between words. Other spaces of Unicode are part of a word, as in
/// a shell.
fn is_blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r' | '\n')
}

/// Whether an unquoted word stops here.
fn ends_word(c: char) -> bool {
    is_blank(c) || ";|&<>()".contains(c)
}

/// A character of a word, and whether a quote or a backslash took away its
/// meaning.
#[derive(Debug, Clone, Copy)]
struct Piece {
    c: char,
    is_quoted: bool,
    at: usize,
}

#[derive(Debug, Clone)]
struct Word {
    pieces: Vec<Piece>,
    at: usize,
}

impl Word {
    fn text(&self) -> String {
        self.pieces.iter().map(|piece| piece.c).collect()
    }

    fn is_plain(&self, c: char, index: usize) -> bool {
        let piece = self.pieces.get(index);
        piece.is_some_and(|piece| piece.c == c && !piece.is_quoted)
    }

    fn has_quotes(&self) -> bool {
        self.pieces.is_empty() || self.pieces.iter().any(|piece| piece.is_quoted)
    }

    /// The name of `NAME=VALUE`, whose value starts after it.
    fn assigned_name(&self) -> Option<String> {
        let end = (0..self.pieces.len()).find(|index| self.is_plain('=', *index))?;
        let name = &self.pieces[..end];
        let text: String = name.iter().map(|piece| piece.c).collect();
        (name.iter().all(|piece| !piece.is_quoted) && is_variable(&text)).then_some(text)
    }
}

#[derive(Debug, Clone)]
enum Token {
    Word(Word),
    /// `|`
    Pipe,
    And,
    Or,
    /// `;`
    Semicolon,
    LineBreak,
    Read,
    Write {
        streams: Vec<Stream>,
        append: bool,
    },
    Copy {
        stream: Stream,
        to: Stream,
    },
    End,
}

/// A token, and the bytes it stands at.
#[derive(Debug, Clone)]
struct Spot {
    token: Token,
    start: usize,
    end: usize,
}

struct Parser<'a> {
    source: &'a str,
    at: usize,
    /// Whether words can have variables and patterns, and `cd` is a command.
    is_outline: bool,
}

type Parsed<T> = Result<T, Problem>;

impl<'a> Parser<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            at: 0,
            is_outline: false,
        }
    }

    // ----- Grammar -----

    fn script(mut self) -> Parsed<Script> {
        let mut steps = Vec::new();
        let mut link = Link::Always;
        loop {
            // Line breaks may stand anywhere between two pipelines.
            let mut spot = self.next()?;
            while matches!(spot.token, Token::LineBreak) {
                spot = self.next()?;
            }
            if matches!(spot.token, Token::End) {
                if link != Link::Always || steps.is_empty() {
                    let reason = if steps.is_empty() {
                        "the command line is empty"
                    } else {
                        "a command has to follow"
                    };
                    return Err(self.malformed(spot.start, self.last_shown(spot.start), reason));
                }
                return Ok(Script { steps });
            }
            let (step, end) = self.pipeline(spot, link)?;
            steps.push(step);
            link = match end.token {
                Token::And => Link::IfOk,
                Token::Or => Link::IfFailed,
                Token::Semicolon | Token::LineBreak => Link::Always,
                _ => return Ok(Script { steps }),
            };
        }
    }

    /// Reads up to the token that ends the pipeline, which it returns too.
    fn pipeline(&mut self, first: Spot, link: Link) -> Parsed<(Step, Spot)> {
        let start = first.start;
        let mut commands = Vec::new();
        let mut spot = first;
        loop {
            let (command, end) = self.simple(spot)?;
            commands.push(command);
            if !matches!(end.token, Token::Pipe) {
                let source = self.source[start..end.start].trim_end().to_owned();
                let step = Step {
                    link,
                    source,
                    commands,
                };
                return Ok((step, end));
            }
            spot = self.next()?;
            while matches!(spot.token, Token::LineBreak) {
                spot = self.next()?;
            }
        }
    }

    fn simple(&mut self, first: Spot) -> Parsed<(Simple, Spot)> {
        let mut command = Simple::default();
        let start = first.start;
        let mut spot = first;
        loop {
            match spot.token {
                Token::Word(word) if command.argv.is_empty() => match word.assigned_name() {
                    Some(name) => {
                        self.check_assignment(&word)?;
                        let value: String = word.pieces[name.len() + 1..]
                            .iter()
                            .map(|piece| piece.c)
                            .collect();
                        command.env.push((name, value.into()));
                    }
                    None => {
                        self.check_expansions(&word)?;
                        self.check_program(&word, start)?;
                        if word.pieces.is_empty() {
                            let reason = "the name of the program is empty";
                            return Err(self.malformed(word.at, "''".to_owned(), reason));
                        }
                        command.argv.push(word.text().into());
                    }
                },
                Token::Word(word) => {
                    self.check_expansions(&word)?;
                    command.argv.push(word.text().into());
                }
                Token::Read => {
                    let path = self.file_name(&spot)?;
                    command.redirects.push(Redirect::Read(path));
                }
                Token::Write {
                    ref streams,
                    append,
                } => {
                    let path = self.file_name(&spot)?;
                    command.redirects.push(Redirect::Write {
                        streams: streams.clone(),
                        path,
                        append,
                    });
                }
                Token::Copy { stream, to } => {
                    command.redirects.push(Redirect::Copy { stream, to });
                }
                _ if command.argv.is_empty() => {
                    let has_none = command.env.is_empty() && command.redirects.is_empty();
                    let reason = if has_none {
                        "a command has to stand before it"
                    } else {
                        "there is no command to run"
                    };
                    let found = match has_none && !matches!(spot.token, Token::End) {
                        true => self.source[spot.start..spot.end].to_owned(),
                        false => self.last_shown(spot.start),
                    };
                    return Err(self.malformed(spot.start, found, reason));
                }
                _ => return Ok((command, spot)),
            }
            spot = self.next()?;
        }
    }

    /// The word after `>` or the like.
    fn file_name(&mut self, operator: &Spot) -> Parsed<Text> {
        let spot = self.next()?;
        let Token::Word(word) = spot.token else {
            let found = self.source[operator.start..operator.end].to_owned();
            let reason = "the name of a file has to follow";
            return Err(self.malformed(operator.start, found, reason));
        };
        self.check_expansions(&word)?;
        let path = word.text();
        if let Some(descriptor) = path.strip_prefix("/dev/fd/")
            && !matches!(descriptor, "0" | "1" | "2")
        {
            let reason = "ash knows only the standard streams";
            return Err(self.unsupported(word.at, &path, reason));
        }
        Ok(path.into())
    }

    // ----- What a word may not hold -----

    /// Names that only a shell knows. A quote does not turn a builtin into a
    /// program, but it does so with a keyword.
    fn check_program(&self, word: &Word, start: usize) -> Parsed<()> {
        let name = word.text();
        if name == "cd" && self.is_outline {
            return Ok(());
        }
        if name == "cd" {
            return Err(self.change_of_directory(word, start));
        }
        if KEYWORDS.contains(&&*name) && !word.has_quotes() {
            let reason = match &*name {
                "{" | "}" => "ash has no groups of commands",
                "!" => "ash cannot turn an exit code around; `||` runs a command after a failure",
                _ => "ash has no control structures",
            };
            return Err(self.unsupported(word.at, &name, reason));
        }
        if BUILTINS.contains(&&*name) {
            let reason = match &*name {
                "export" => {
                    "it is built into a shell and no program; write NAME=VALUE before the command"
                }
                _ => "it is built into a shell and no program",
            };
            return Err(self.unsupported(word.at, &name, reason));
        }
        Ok(())
    }

    /// `cd DIR && REST` at the start can be said in another way.
    fn change_of_directory(&self, word: &Word, start: usize) -> Problem {
        let mut ahead = Parser {
            source: self.source,
            at: word.at + "cd".len(),
            is_outline: false,
        };
        let mut problem = self.unsupported(
            word.at,
            "cd",
            "it changes no directory for the commands after it; -C names the directory",
        );
        let is_first = start == word.at && self.source[..start].trim().is_empty();
        if is_first
            && let Ok(Spot {
                token: Token::Word(dir),
                ..
            }) = ahead.next()
            && self.check_expansions(&dir).is_ok()
            && let Ok(Spot {
                token: Token::And | Token::Semicolon | Token::LineBreak | Token::End,
                end,
                ..
            }) = ahead.next()
        {
            problem.kind = Kind::ChangeDirectory {
                dir: dir.text(),
                rest: self.source[end..].trim().to_owned(),
            };
        }
        problem
    }

    /// Tildes are expanded after `=` and `:`, and patterns are not.
    fn check_assignment(&self, word: &Word) -> Parsed<()> {
        if self.is_outline {
            return Ok(());
        }
        for (index, piece) in word.pieces.iter().enumerate() {
            if piece.c == '~'
                && !piece.is_quoted
                && index > 0
                && (word.is_plain('=', index - 1) || word.is_plain(':', index - 1))
            {
                return Err(self.unsupported(piece.at, "~", TILDE));
            }
        }
        Ok(())
    }

    fn check_expansions(&self, word: &Word) -> Parsed<()> {
        if self.is_outline {
            return Ok(());
        }
        if word.is_plain('~', 0) {
            return Err(self.unsupported(word.at, "~", TILDE));
        }
        for (index, piece) in word.pieces.iter().enumerate() {
            if piece.is_quoted {
                continue;
            }
            let found = match piece.c {
                '*' | '?' => piece.c.to_string(),
                '[' if (index + 2..word.pieces.len()).any(|end| word.is_plain(']', end)) => {
                    self.word_from(piece.at)
                }
                '{' if has_alternatives(word, index) => {
                    let reason = "ash does not expand braces; quote it to pass it as it is";
                    return Err(self.unsupported(piece.at, &self.word_from(piece.at), reason));
                }
                _ => continue,
            };
            let reason = "ash does not expand patterns; quote it to pass it as it is";
            return Err(self.unsupported(piece.at, &found, reason));
        }
        Ok(())
    }

    // ----- Tokens -----

    fn peek(&self) -> Option<char> {
        self.source[self.at..].chars().next()
    }

    fn starts_with(&self, text: &str) -> bool {
        self.source[self.at..].starts_with(text)
    }

    fn next(&mut self) -> Parsed<Spot> {
        loop {
            if self.starts_with("\\\n") {
                self.at += 2;
            } else if self.starts_with("\\\r\n") {
                self.at += 3;
            } else if self.peek().is_some_and(|c| is_blank(c) && c != '\n') {
                self.at += self.peek().map_or(0, char::len_utf8);
            } else {
                break;
            }
        }
        let start = self.at;
        let token = match self.peek() {
            None => Token::End,
            Some('#') => {
                return Err(self.unsupported(start, "#", "ash has no comments"));
            }
            Some(_) => match self.operator(None)? {
                Some(token) => token,
                None => {
                    let word = self.word()?;
                    match self.descriptor(&word)? {
                        Some(token) => token,
                        None => Token::Word(word),
                    }
                }
            },
        };
        Ok(Spot {
            token,
            start,
            end: self.at,
        })
    }

    /// The number before `>`, as in `2>`, is not an argument.
    fn descriptor(&mut self, word: &Word) -> Parsed<Option<Token>> {
        let is_number = !word.pieces.is_empty()
            && word
                .pieces
                .iter()
                .all(|piece| piece.c.is_ascii_digit() && !piece.is_quoted);
        if !is_number || !matches!(self.peek(), Some('<' | '>')) {
            return Ok(None);
        }
        self.operator(Some((word.text(), word.at)))
    }

    /// Takes an operator. `number` is a file descriptor right before it.
    fn operator(&mut self, number: Option<(String, usize)>) -> Parsed<Option<Token>> {
        const DESCRIPTORS: &str = "ash knows only the standard streams";
        let start = number.as_ref().map_or(self.at, |(_, at)| *at);
        let refuse = |found: &str, reason: &str| Err(self.unsupported(start, found, reason));
        for (text, reason) in [
            ("<<", "ash has no here-documents"),
            ("<(", "ash cannot replace a file by the output of a command"),
            (">(", "ash cannot replace a file by the input of a command"),
            ("<&", DESCRIPTORS),
            ("<>", "ash opens a file for reading or for writing"),
            (">|", "write `>`, which always overwrites"),
            ("|&", "write `2>&1 |`"),
            (";;", "ash has no control structures"),
            ("(", "ash has no subshells"),
            (")", "ash has no subshells"),
        ] {
            if self.starts_with(text) {
                return refuse(text, reason);
            }
        }
        let number = number.map(|(text, _)| text);
        let stream = match number.as_deref() {
            None | Some("1") => Stream::Out,
            Some("2") => Stream::Err,
            Some("0") if self.starts_with("<") => Stream::Out,
            Some(number) => {
                return refuse(
                    &format!("{number}{}", &self.source[self.at..=self.at]),
                    DESCRIPTORS,
                );
            }
        };
        if self.starts_with("<") && !matches!(number.as_deref(), None | Some("0")) {
            return refuse(&format!("{}<", number.unwrap_or_default()), DESCRIPTORS);
        }
        let both = || vec![Stream::Out, Stream::Err];
        let write = |streams, append| Token::Write { streams, append };
        let (length, token) = if self.starts_with("&&") {
            (2, Token::And)
        } else if self.starts_with("||") {
            (2, Token::Or)
        } else if self.starts_with("|") {
            (1, Token::Pipe)
        } else if self.starts_with(";") {
            (1, Token::Semicolon)
        } else if self.starts_with("\n") {
            (1, Token::LineBreak)
        } else if self.starts_with("&>>") {
            (3, write(both(), true))
        } else if self.starts_with("&>") {
            (2, write(both(), false))
        } else if self.starts_with("&") {
            let reason = "ash runs nothing in the background of a command line";
            return refuse("&", reason);
        } else if self.starts_with(">&") {
            let rest = &self.source[self.at + 2..];
            let target = &rest[..rest.find(ends_word).unwrap_or(rest.len())];
            let to = match target {
                "1" => Stream::Out,
                "2" => Stream::Err,
                _ if target.chars().all(|c| c.is_ascii_digit() || c == '-')
                    && !target.is_empty() =>
                {
                    return refuse(
                        &format!("{}>&{target}", number.unwrap_or_default()),
                        DESCRIPTORS,
                    );
                }
                _ => return refuse(">&", "write `&> FILE` to send both streams to a file"),
            };
            (3, Token::Copy { stream, to })
        } else if self.starts_with(">>") {
            (2, write(vec![stream], true))
        } else if self.starts_with(">") {
            (1, write(vec![stream], false))
        } else if self.starts_with("<") {
            (1, Token::Read)
        } else {
            return Ok(None);
        };
        self.at += length;
        Ok(Some(token))
    }

    fn word(&mut self) -> Parsed<Word> {
        let start = self.at;
        let mut pieces = Vec::new();
        let mut push = |c, is_quoted, at| pieces.push(Piece { c, is_quoted, at });
        while let Some(c) = self.peek() {
            let at = self.at;
            let after = at + c.len_utf8();
            match c {
                _ if ends_word(c) => break,
                '\'' => {
                    let Some(length) = self.source[after..].find('\'') else {
                        return Err(self.malformed(at, "'".to_owned(), "this quote has no end"));
                    };
                    let inner = &self.source[after..after + length];
                    for (offset, c) in inner.char_indices() {
                        push(c, true, after + offset);
                    }
                    self.at = after + length + 1;
                }
                '"' => {
                    self.at = after;
                    let open = at;
                    loop {
                        let at = self.at;
                        let Some(c) = self.peek() else {
                            return Err(self.malformed(
                                open,
                                "\"".to_owned(),
                                "this quote has no end",
                            ));
                        };
                        self.at += c.len_utf8();
                        let escaped = self.peek().filter(|_| c == '\\');
                        match (c, escaped) {
                            ('"', _) => break,
                            (_, Some(next @ ('"' | '\\' | '$' | '`'))) => {
                                push(next, true, at);
                                self.at += 1;
                            }
                            // A long line that goes on in the next one.
                            (_, Some('\n')) => self.at += 1,
                            _ => {
                                self.check_substitution(at, c)?;
                                push(c, true, at);
                            }
                        }
                    }
                }
                '\\' => {
                    self.at = after;
                    match self.peek() {
                        Some('\n') => self.at += 1,
                        Some('\r') if self.starts_with("\r\n") => self.at += 2,
                        Some(next)
                            if is_blank(next) || "'\"\\$`|&;<>()*?[]{}~#!".contains(next) =>
                        {
                            push(next, true, at);
                            self.at += next.len_utf8();
                        }
                        // As in .\build.cmd
                        _ => push('\\', false, at),
                    }
                }
                _ => {
                    self.check_substitution(at, c)?;
                    push(c, false, at);
                    self.at = after;
                }
            }
        }
        Ok(Word { pieces, at: start })
    }

    /// `$` and backticks mean the same inside and outside of double quotes.
    fn check_substitution(&self, at: usize, c: char) -> Parsed<()> {
        if c == '`' {
            let reason = "ash does not put the output of a command into another";
            return Err(self.unsupported(at, "`", reason));
        }
        if c != '$' {
            return Ok(());
        }
        let rest = &self.source[at + 1..];
        let is_word = |c: char| c == '_' || c.is_ascii_alphanumeric();
        let (found, reason) = match rest.chars().next() {
            // `$NAME` and `${NAME}`, but nothing that can hold more words
            Some(c) if self.is_outline && !"('{".contains(c) => return Ok(()),
            Some('{')
                if self.is_outline && rest[1..].trim_start_matches(is_word).starts_with('}') =>
            {
                return Ok(());
            }
            Some('(') => (
                "$(",
                "ash does not put the output of a command into another",
            ),
            Some('{') => ("${", VARIABLE),
            Some('\'') => ("$'", "ash knows no such quotes"),
            Some(c) if is_word(c) => {
                let end = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
                (&self.source[at..at + 1 + end], VARIABLE)
            }
            Some(c) if "@*#?!$-".contains(c) => (&self.source[at..at + 2], VARIABLE),
            _ => return Ok(()),
        };
        Err(self.unsupported(at, found, reason))
    }

    // ----- Problems -----

    fn problem(&self, kind: Kind, at: usize, found: String, reason: &str) -> Problem {
        let before = &self.source[..at];
        let line_start = before.rfind('\n').map_or(0, |index| index + 1);
        Problem {
            kind,
            line: before.matches('\n').count() + 1,
            column: before[line_start..].chars().count() + 1,
            found,
            reason: reason.to_owned(),
        }
    }

    fn unsupported(&self, at: usize, found: &str, reason: &str) -> Problem {
        self.problem(Kind::Unsupported, at, found.to_owned(), reason)
    }

    fn malformed(&self, at: usize, found: String, reason: &str) -> Problem {
        self.problem(Kind::Malformed, at, found, reason)
    }

    /// The word that ends before `at`, for a problem at the end.
    fn last_shown(&self, at: usize) -> String {
        let before = self.source[..at].trim_end();
        let word = before.rsplit(is_blank).next();
        word.unwrap_or_default().to_owned()
    }

    /// From here to the end of the word, as it was written.
    fn word_from(&self, at: usize) -> String {
        let rest = &self.source[at..];
        let end = rest.find(ends_word);
        rest[..end.unwrap_or(rest.len())].to_owned()
    }
}

const TILDE: &str = "ash does not expand a tilde; write the whole path, or quote it";
const VARIABLE: &str = "ash has no variables; put it in single quotes to pass it as it is";

/// Whether the brace at `start` holds `a,b` or `1..3`.
fn has_alternatives(word: &Word, start: usize) -> bool {
    let mut depth = 0;
    let mut has = false;
    for index in start..word.pieces.len() {
        if word.is_plain('{', index) {
            depth += 1;
        } else if word.is_plain('}', index) {
            depth -= 1;
            if depth == 0 {
                return has;
            }
        } else if word.is_plain(',', index)
            || (word.is_plain('.', index) && word.is_plain('.', index + 1))
        {
            has = true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A script in a form that is easy to compare: words in brackets.
    fn shown(source: &str) -> String {
        let script = Script::parse(source).unwrap_or_else(|problem| panic!("{source}: {problem}"));
        let mut out = String::new();
        for step in script.steps {
            out += match step.link {
                Link::Always if out.is_empty() => "",
                Link::Always => " ; ",
                Link::IfOk => " && ",
                Link::IfFailed => " || ",
            };
            let commands: Vec<String> = step.commands.iter().map(command).collect();
            out += &commands.join(" | ");
        }
        out
    }

    fn command(command: &Simple) -> String {
        let mut parts = Vec::new();
        for (name, value) in &command.env {
            parts.push(format!("{name}={}", value.shown()));
        }
        parts.extend(command.argv.iter().map(|arg| format!("[{}]", arg.shown())));
        for redirect in &command.redirects {
            let name = |stream: &Stream| match stream {
                Stream::Out => "1",
                Stream::Err => "2",
            };
            parts.push(match redirect {
                Redirect::Read(path) => format!("<{}", path.shown()),
                Redirect::Write {
                    streams,
                    path,
                    append,
                } => {
                    let streams: String = streams.iter().map(name).collect();
                    let sign = if *append { ">>" } else { ">" };
                    format!("{streams}{sign}{}", path.shown())
                }
                Redirect::Copy { stream, to } => format!("{}>&{}", name(stream), name(to)),
            });
        }
        parts.join(" ")
    }

    #[test]
    fn every_row_of_the_table_of_syntax() {
        for (source, expected) in [
            ("a | b |c", "[a] | [b] | [c]"),
            ("a && b || c", "[a] && [b] || [c]"),
            ("a; b\nc;", "[a] ; [b] ; [c]"),
            ("\n\na\r\n\n b \n", "[a] ; [b]"),
            ("a &&\n b |\n c", "[a] && [b] | [c]"),
            ("a \\\n  b\\\nc", "[a] [bc]"),
            ("a | b && c; d", "[a] | [b] && [c] ; [d]"),
            ("A=1 B='x y' cmd C=2", "A=1 B=x y [cmd] [C=2]"),
            ("A= cmd", "A= [cmd]"),
            ("a > f", "[a] 1>f"),
            ("a >>f b", "[a] [b] 1>>f"),
            ("< in a 2> e 2>>f", "[a] <in 2>e 2>>f"),
            ("a &> f", "[a] 12>f"),
            ("a &>>f", "[a] 12>>f"),
            ("a > f 2>&1", "[a] 1>f 2>&1"),
            ("a 2>&1 > f", "[a] 2>&1 1>f"),
            ("a >&2|b", "[a] 1>&2 | [b]"),
            ("a 1>f 1>&2 0<g", "[a] 1>f 1>&2 <g"),
            // Not a descriptor, but an argument.
            ("echo 2 > f", "[echo] [2] 1>f"),
            ("echo a2>f", "[echo] [a2] 1>f"),
            ("echo '2'>f", "[echo] [2] 1>f"),
        ] {
            assert_eq!(shown(source), expected, "{source:?}");
        }
    }

    #[test]
    fn quotes_and_backslashes() {
        for (source, expected) in [
            (r#"a 'b c' "d e" f\ g"#, "[a] [b c] [d e] [f g]"),
            (r#"a '$x `y` \n' "#, r"[a] [$x `y` \n]"),
            (r#"a "\$x \` \" \\ \n""#, r#"[a] [$x ` " \ \n]"#),
            (r#"a '' "" b''c"#, "[a] [] [] [bc]"),
            (r"a \$x \* \; \'", "[a] [$x] [*] [;] [']"),
            // Paths of Windows
            (
                r".\build.cmd C:\tools\x.exe",
                r"[.\build.cmd] [C:\tools\x.exe]",
            ),
            (r"'\\host\a b\x'", r"[\\host\a b\x]"),
            (r"'C:\a b\x.exe' y", r"[C:\a b\x.exe] [y]"),
            ("a 'x\ny'", "[a] [x\ny]"),
            ("a '漢 字' é", "[a] [漢 字] [é]"),
            // A space that is none for a shell either
            ("a b\u{3000}c", "[a] [b\u{3000}c]"),
        ] {
            assert_eq!(shown(source), expected, "{source:?}");
        }
    }

    #[test]
    fn what_looks_special_but_is_not() {
        for (source, expected) in [
            ("echo a#b", "[echo] [a#b]"),
            ("echo if cd !", "[echo] [if] [cd] [!]"),
            (
                "find . -name x -exec ls {} ';'",
                "[find] [.] [-name] [x] [-exec] [ls] [{}] [;]",
            ),
            (
                "git show HEAD~1 stash@{0}",
                "[git] [show] [HEAD~1] [stash@{0}]",
            ),
            ("[ -f x ]", "[[] [-f] [x] []]"),
            ("grep foo$ x", "[grep] [foo$] [x]"),
            ("grep \"foo$\" x", "[grep] [foo$] [x]"),
            ("a --x=~/y", "[a] [--x=~/y]"),
            // As in a shell, there are no patterns in an assignment.
            ("A=* B={a,b} cmd", "A=* B={a,b} [cmd]"),
            ("'if' x", "[if] [x]"),
            ("echo", "[echo]"),
            (r"C:\tools\x.exe", r"[C:\tools\x.exe]"),
        ] {
            assert_eq!(shown(source), expected, "{source:?}");
        }
    }

    #[test]
    fn everything_else_is_refused_with_its_place() {
        for (source, found, column) in [
            ("echo $HOME", "$HOME", 6),
            ("echo \"a $x b\"", "$x", 9),
            ("echo ${x}", "${", 6),
            ("echo $?", "$?", 6),
            ("echo $(date)", "$(", 6),
            ("echo `date`", "`", 6),
            ("echo \"`date`\"", "`", 7),
            ("echo $'a'", "$'", 6),
            ("ls *.rs", "*", 4),
            ("ls a?", "?", 5),
            ("ls x[ab]c", "[ab]c", 5),
            ("ls {a,b}.rs", "{a,b}.rs", 4),
            ("ls x{1..3}", "{1..3}", 5),
            ("ls ~/x", "~", 4),
            ("A=~/x ls", "~", 3),
            ("PATH=/x:~/y ls", "~", 9),
            ("a & b", "&", 3),
            ("a &", "&", 3),
            ("(a; b)", "(", 1),
            ("a; (b)", "(", 4),
            ("{ a; }", "{", 1),
            ("cat <<EOF", "<<", 5),
            ("cat <<< x", "<<", 5),
            ("diff <(a) b", "<(", 6),
            ("! a", "!", 1),
            ("a # b", "#", 3),
            ("# b", "#", 1),
            ("a |& b", "|&", 3),
            ("a 3> f", "3>", 3),
            ("a 2>&3", "2>&3", 3),
            ("a 2>&-", "2>&-", 3),
            ("a >& f", ">&", 3),
            ("a >| f", ">|", 3),
            ("a <> f", "<>", 3),
            ("a > /dev/fd/3", "/dev/fd/3", 5),
            ("if a; then b; fi", "if", 1),
            ("for f in *.rs; do a; done", "for", 1),
            ("a && while b", "while", 6),
            ("[[ a == b ]]", "[[", 1),
            ("export A=1", "export", 1),
            ("source x", "source", 1),
            ("a; cd b", "cd", 4),
            ("a | cd b", "cd", 5),
            ("漢 $x", "$x", 3),
        ] {
            let problem = Script::parse(source).expect_err(source);
            assert_eq!(problem.kind, Kind::Unsupported, "{source}");
            assert_eq!(
                (&*problem.found, problem.column),
                (found, column),
                "{source}"
            );
            assert_eq!(problem.line, 1);
        }
        let problem = Script::parse("a\n b $x").unwrap_err();
        assert_eq!(
            problem.to_string().split(':').next(),
            Some("`$x` at line 2, column 4")
        );
    }

    #[test]
    fn a_change_of_directory_is_taken_apart() {
        let kind = |source| Script::parse(source).unwrap_err().kind;
        for (source, dir, rest) in [
            ("cd api && cargo test $x", "api", "cargo test $x"),
            ("cd 'a b'; ls", "a b", "ls"),
            (" cd a\nls\nls", "a", "ls\nls"),
            ("cd a", "a", ""),
        ] {
            let (dir, rest) = (dir.to_owned(), rest.to_owned());
            assert_eq!(
                kind(source),
                Kind::ChangeDirectory { dir, rest },
                "{source}"
            );
        }
        for source in ["cd $x && ls", "cd a || ls", "cd", "cd a b", "ls; cd a && b"] {
            assert_eq!(kind(source), Kind::Unsupported, "{source}");
        }
    }

    #[test]
    fn what_no_shell_would_run() {
        for (source, found) in [
            ("", ""),
            ("  \n", ""),
            ("a 'b", "'"),
            ("a \"b", "\""),
            ("a &&", "&&"),
            ("a |", "|"),
            ("| a", "|"),
            ("; a", ";"),
            ("a && ; b", ";"),
            ("a >", ">"),
            ("a > | b", ">"),
            ("A=1", "A=1"),
            ("> f", "f"),
            ("''", "''"),
        ] {
            let problem = Script::parse(source).expect_err(source);
            assert_eq!(problem.kind, Kind::Malformed, "{source}");
            assert_eq!(problem.found, found, "{source}");
        }
    }

    #[test]
    fn each_pipeline_knows_its_text() {
        let script = Script::parse(" a 'b c' | d  && e >f 2>&1 ; g").unwrap();
        let sources: Vec<&str> = script.steps.iter().map(|step| &*step.source).collect();
        assert_eq!(sources, ["a 'b c' | d", "e >f 2>&1", "g"]);
    }

    #[test]
    fn arguments_stay_as_they_are() {
        let words = ["A=1", "B-C=2", "D=3", "$x", "a b", "&&"].map(Text::from);
        let script = Script::from_argv(&words).unwrap();
        let [Simple { env, argv, .. }] = &script.steps[0].commands[..] else {
            panic!("{script:?}")
        };
        assert_eq!(env, &[("A".to_owned(), "1".into())]);
        assert_eq!(argv, &words[1..]);
        assert_eq!(Script::from_argv(&["A=1".into()]), None);
        assert_eq!(Script::from_argv(&[]), None);
    }

    #[test]
    fn no_input_makes_it_panic() {
        let parts = [
            "a", "b c", "'", "\"", "\\", "$", "$x", "`", "|", "&", ";", "\n", "\r\n", ">", "<",
            "2", "&1", "(", "{", "}", ",", "~", "*", "[", "]", "#", "=", "漢", " ", "cd ", "!", "",
        ];
        let mut state = 1_u64;
        for _ in 0..200_000 {
            let mut source = String::new();
            for _ in 0..8 {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                source += parts[(state >> 33) as usize % parts.len()];
            }
            if let Err(problem) = Script::parse(&source) {
                assert!(problem.column >= 1 && !problem.reason.is_empty());
            }
        }
    }

    #[test]
    fn a_script_has_a_nickname() {
        for (line, expected) in [
            ("cargo build --release", "build"),
            ("RUST_LOG=x cargo +nightly test && ls", "test"),
            ("npm run dev", "dev"),
            ("python3 -m pytest", "pytest"),
            ("node ./server.js", "node"),
            ("/usr/bin/make", "make"),
            ("sleep 30", "sleep"),
        ] {
            assert_eq!(Script::parse(line).unwrap().nickname(), expected, "{line}");
        }
        assert_eq!(Script::from_shell(&"a b".into()).nickname(), "sh");
    }
}
