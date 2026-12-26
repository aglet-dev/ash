//! Reads the failures from a result file in the form of JUnit.
//!
//! Only as much of XML is known as these files have. Nothing in them can make
//! this read another file or use much memory: a file with definitions of its own
//! is refused, and names of entities that are not known stay as they are.

use std::borrow::Cow;

use crate::voice::name;

/// Characters and lines that are kept of one message.
const MAX_MESSAGE: usize = 4000;
const MAX_LINES: usize = 40;
/// Exceptions that are kept of those that have led to another.
const MAX_CAUSES: usize = 3;
/// Failures that a single test can have.
const MAX_FAILURES: usize = 5;

/// A test that has failed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Case {
    /// Tells it from others that look the same.
    pub id: usize,
    pub name: String,
    pub class: String,
    /// The class of the exception.
    pub kind: String,
    /// Without that class, and empty if the exception has none.
    pub message: String,
    /// The exception as Java prints it.
    pub stack: String,
}

/// The failures up to the end or to the first mistake, and whether there is none.
pub fn failures(xml: &str) -> (Vec<Case>, bool) {
    let mut reader = Reader { rest: xml };
    let mut found = Vec::new();
    // The test that is open, and its failures.
    let mut test: Option<(Case, Vec<Case>)> = None;
    // The failure that is open, with its text.
    let mut open: Option<(Case, Option<String>)> = None;
    let (mut depth, mut has_begun) = (0_usize, false);
    loop {
        match reader.next() {
            Ok(None) => return (found, has_begun && depth == 0),
            Err(Broken) => return (found, false),
            Ok(Some(Piece::Open { name, inside, ends })) => {
                depth += usize::from(!ends);
                has_begun = true;
                let attribute = |wanted| attribute(inside, wanted).unwrap_or_default();
                match name {
                    "testcase" => {
                        let case = Case {
                            name: attribute("name"),
                            class: attribute("classname"),
                            ..Case::default()
                        };
                        test = (!ends).then(|| (case, Vec::new()));
                    }
                    "failure" | "error" if let Some((case, _)) = &test => {
                        let case = Case {
                            kind: attribute("type"),
                            message: attribute("message"),
                            ..case.clone()
                        };
                        open = Some((case, Some(String::new())));
                    }
                    _ => {}
                }
                if ends && matches!(name, "failure" | "error") {
                    close(&mut open, &mut test);
                }
            }
            Ok(Some(Piece::Close(name))) => {
                depth = depth.saturating_sub(1);
                match name {
                    "failure" | "error" => close(&mut open, &mut test),
                    "testcase" => {
                        let failures = test.take().map_or(Vec::new(), |(_, failures)| failures);
                        found.extend(together(failures));
                    }
                    _ => {}
                }
            }
            Ok(Some(Piece::Text(text))) => {
                if let Some((_, Some(stack))) = &mut open {
                    *stack += &text;
                }
            }
        }
    }
}

/// Puts a failure to those of its test.
fn close(open: &mut Option<(Case, Option<String>)>, test: &mut Option<(Case, Vec<Case>)>) {
    let (Some((mut case, stack)), Some((_, failures))) = (open.take(), test.as_mut()) else {
        return;
    };
    case.stack = stack.unwrap_or_default().trim().to_owned();
    if case.message.is_empty() {
        // Some only have the text.
        let end = start_of_stack(&case.stack);
        case.message = case.stack[..end].to_owned();
    }
    if case.kind.is_empty() {
        let kind = case.stack.split([':', '\n']).next().unwrap_or_default();
        kind.trim().clone_into(&mut case.kind);
    }
    case.message = short(without_kind(&case.message, &case.kind));
    if failures.len() < MAX_FAILURES {
        failures.push(case);
    }
}

/// A test can go on after a failure. Then it still counts as one.
fn together(failures: Vec<Case>) -> Option<Case> {
    let mut failures = failures.into_iter();
    let mut first = failures.next()?;
    for other in failures {
        let message = match other.message.is_empty() {
            true => &other.kind,
            false => &other.message,
        };
        first.message += &format!("\nand: {message}");
    }
    Some(first)
}

/// Gradle writes `java.lang.AssertionError: no` as the message, and Maven `no`.
fn without_kind<'a>(message: &'a str, kind: &str) -> &'a str {
    let message = message.trim();
    match message.strip_prefix(kind) {
        Some("") => "",
        Some(rest) => rest.strip_prefix(':').map_or(message, str::trim),
        None => message,
    }
}

/// Without empty lines, and not more than somebody would read.
fn short(message: &str) -> String {
    let lines = message.lines().map(str::trim_end);
    let lines: Vec<&str> = lines.filter(|line| !line.is_empty()).collect();
    let more = lines.len().saturating_sub(MAX_LINES);
    let mut text = lines[..lines.len() - more].join("\n");
    if let Some((end, _)) = text.char_indices().nth(MAX_MESSAGE) {
        text.truncate(end);
        text += &format!(" [{}: cut]", name());
    } else if more > 0 {
        text += &format!("\n[{}: {more} more lines]", name());
    }
    text
}

/// Where the first line of a stack begins, such as `\tat a.B.c(B.java:1)`.
fn start_of_stack(text: &str) -> usize {
    let is_frame = |line: &str| {
        let line = line.trim_start();
        line.starts_with("at ") && line.trim_end().ends_with(')')
    };
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if is_frame(line) {
            return start;
        }
        start += line.len();
    }
    text.len()
}

/// The part of the first exception, and the text and the part of each one that has
/// led to it.
pub fn causes(stack: &str) -> (&str, Vec<(String, &str)>) {
    const START: &str = "\nCaused by: ";
    let mut parts = stack.split(START);
    let first = parts.next().unwrap_or_default();
    let causes = parts.map(|part| (short(&part[..start_of_stack(part)]), part));
    let mut causes: Vec<_> = causes.collect();
    // The last one is where it all began.
    causes.drain(..causes.len().saturating_sub(MAX_CAUSES));
    (first, causes)
}

/// The first place in the code that the test belongs to, by its package:
/// `a.b.Calc.div(Calc.java:3)`.
pub fn own_frame(stack: &str, class: &str) -> Option<String> {
    let package = class.rsplit_once('.').map(|(package, _)| package);
    // `com.example` for `com.example.calc.CalcTest`
    let root = package.map(|package| match package.match_indices('.').nth(1) {
        Some((end, _)) => &package[..end],
        None => package,
    });
    let frames = stack
        .lines()
        .filter_map(|line| line.trim().strip_prefix("at "));
    let is_own = |frame: &&str| {
        let Some((method, _)) = frame.split_once('(') else {
            return false;
        };
        let of = method.rsplit_once('.').map_or("", |(of, _)| of);
        match root {
            Some(root) => of
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('.')),
            // Everything else has a package or a module.
            None => !of.contains(['.', '/']),
        }
    };
    let has_line = |frame: &&str| {
        frame
            .trim_end_matches(')')
            .ends_with(|c: char| c.is_ascii_digit())
    };
    // As in `app//com.example.Calc`, with the name of a class loader
    let frames = frames.map(|frame| frame.split_once("//").map_or(frame, |(_, frame)| frame));
    frames.filter(is_own).find(has_line).map(str::to_owned)
}

// ----- XML -----

/// The file is no XML, or not of a kind that is read here.
#[derive(Debug)]
struct Broken;

enum Piece<'a> {
    /// With what stands behind the name, and whether it ends at once.
    Open {
        name: &'a str,
        inside: &'a str,
        ends: bool,
    },
    Close(&'a str),
    Text(Cow<'a, str>),
}

struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    /// What stands before `end`, which is taken as well.
    fn until(&mut self, end: &str) -> Result<&'a str, Broken> {
        let (before, after) = self.rest.split_once(end).ok_or(Broken)?;
        self.rest = after;
        Ok(before)
    }

    fn next(&mut self) -> Result<Option<Piece<'a>>, Broken> {
        loop {
            if self.rest.is_empty() {
                return Ok(None);
            }
            if !self.rest.starts_with('<') {
                let end = self.rest.find('<').unwrap_or(self.rest.len());
                let (text, rest) = self.rest.split_at(end);
                self.rest = rest;
                return Ok(Some(Piece::Text(unescaped(text))));
            }
            if self.take("<!--") {
                self.until("-->")?;
            } else if self.take("<![CDATA[") {
                return Ok(Some(Piece::Text(self.until("]]>")?.into())));
            } else if self.take("<?") {
                self.until("?>")?;
            } else if self.take("<!") {
                return Err(Broken);
            } else if self.take("</") {
                return Ok(Some(Piece::Close(self.until(">")?.trim())));
            } else {
                self.rest = &self.rest[1..];
                return self.open().map(Some);
            }
        }
    }

    fn take(&mut self, start: &str) -> bool {
        let rest = self.rest.strip_prefix(start);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    fn open(&mut self) -> Result<Piece<'a>, Broken> {
        let mut quote = None;
        let end = self.rest.find(|c| match quote {
            Some(_) => {
                quote = quote.filter(|quote| *quote != c);
                false
            }
            None => {
                quote = Some(c).filter(|c| matches!(c, '"' | '\''));
                c == '>'
            }
        });
        let end = end.ok_or(Broken)?;
        let tag = &self.rest[..end];
        self.rest = &self.rest[end + 1..];
        let (tag, ends) = match tag.strip_suffix('/') {
            Some(tag) => (tag, true),
            None => (tag, false),
        };
        let end = tag.find(char::is_whitespace).unwrap_or(tag.len());
        let (name, inside) = tag.split_at(end);
        match name.is_empty() {
            true => Err(Broken),
            false => Ok(Piece::Open { name, inside, ends }),
        }
    }
}

fn attribute(inside: &str, wanted: &str) -> Option<String> {
    let mut rest = inside;
    loop {
        let (name, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, after) = after[1..].split_once(quote)?;
        if name.trim() == wanted {
            return Some(unescaped(value).into_owned());
        }
        rest = after;
    }
}

fn unescaped(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('&') {
        out += before;
        let end = after.bytes().take(10).position(|byte| byte == b';');
        let sign = end.and_then(|end| {
            let name = &after[..end];
            let number =
                name.strip_prefix('#')
                    .and_then(|number| match number.strip_prefix(['x', 'X']) {
                        Some(number) => u32::from_str_radix(number, 16).ok(),
                        None => number.parse().ok(),
                    });
            let sign = match name {
                "lt" => Some('<'),
                "gt" => Some('>'),
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => number.and_then(char::from_u32),
            };
            sign.map(|sign| (sign, end))
        });
        match sign {
            Some((sign, end)) => {
                out.push(sign);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    (out + rest).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRADLE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="com.x.HostTest" tests="4">
  <properties/>
  <testcase name="ok" classname="com.x.HostTest" time="0.0"/>
  <testcase name="a[1 &gt; x]" classname="com.x.HostTest" time="0.0">
    <failure message="java.lang.AssertionError: amount expected:&lt;3&gt; &amp;&#10;&#x4e2d; &unknown;" type="java.lang.AssertionError">java.lang.AssertionError: amount
	at org.junit.Assert.fail(Assert.java:89)
	at com.x.inner.Calc.div(Calc.java:3)
	at com.x.HostTest.a(HostTest.java:9)
</failure>
  </testcase>
  <testcase name="b" classname="com.x.HostTest" time="0.0">
    <error message="java.lang.IllegalStateException" type="java.lang.IllegalStateException"/>
  </testcase>
  <system-out><![CDATA[<testcase name="fake"><failure message="x"> ]]]]><![CDATA[>]]></system-out>
</testsuite>"#;

    #[test]
    fn failures_with_their_messages() {
        let (found, is_whole) = failures(GRADLE);
        assert!(is_whole);
        let texts: Vec<_> = found
            .iter()
            .map(|case| (&*case.name, &*case.message))
            .collect();
        let message = "amount expected:<3> &\n\u{4e2d} &unknown;";
        assert_eq!(texts, [("a[1 > x]", message), ("b", "")]);
        assert_eq!(found[0].class, "com.x.HostTest");
        assert_eq!(
            own_frame(&found[0].stack, "com.x.HostTest").as_deref(),
            Some("com.x.inner.Calc.div(Calc.java:3)")
        );
    }

    #[test]
    fn maven_has_the_kind_apart() {
        let xml = r"<testsuite><testcase name='a' classname='B'>
            <failure message='no: 1' type='X'><![CDATA[X: no: 1
	at java.base/java.lang.Thread.run(Thread.java:1)
	at app//B.a(B.java:5)
Caused by: Y: second
of two lines
	at C.c(C.java:7)
	... 5 more]]></failure><system-out>x</system-out></testcase>
            <testcase name='c' classname='B'><failure>Z: only text
	at B.c(B.java:6)</failure><failure message='again' type='Z'/></testcase></testsuite>";
        let (found, is_whole) = failures(xml);
        assert!(is_whole);
        assert_eq!((&*found[0].kind, &*found[0].message), ("X", "no: 1"));
        let (first, more) = causes(&found[0].stack);
        assert_eq!(own_frame(first, "B").as_deref(), Some("B.a(B.java:5)"));
        assert_eq!(more[0].0, "Y: second\nof two lines");
        assert_eq!(own_frame(more[0].1, "B").as_deref(), Some("C.c(C.java:7)"));
        assert_eq!(
            (&*found[1].kind, &*found[1].message),
            ("Z", "only text\nand: again")
        );
    }

    #[test]
    fn a_damaged_file_has_what_stands_before() {
        let end = GRADLE.find("<testcase name=\"b\"").unwrap() + 20;
        let (found, is_whole) = failures(&GRADLE[..end]);
        assert_eq!((found.len(), is_whole), (1, false));
        // Cut at any place, it is read without a panic.
        let ends = (0..GRADLE.len()).filter(|end| GRADLE.is_char_boundary(*end));
        assert!(ends.into_iter().all(|end| !failures(&GRADLE[..end]).1));
        for text in [
            "", "no xml", "<", "<a", "<a b='>", "< >", "</a>x<!", "&&&#;",
        ] {
            assert!(failures(text).0.is_empty(), "{text}");
        }
    }

    /// Definitions could name other files, or grow without an end.
    #[test]
    fn definitions_are_refused() {
        let xml = "<!DOCTYPE x [<!ENTITY a \"aaaa\"><!ENTITY b SYSTEM \"file:///etc/passwd\">]>\
                   <testsuite><testcase name='a' classname='B'><failure message='&a;&b;'/>\
                   </testcase></testsuite>";
        assert_eq!(failures(xml), (Vec::new(), false));
    }
}
