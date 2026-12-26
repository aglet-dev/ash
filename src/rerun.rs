//! A command that runs again: `ash again`, and what has changed when it fails
//! again.
//!
//! The unit is one failure: a line that is recognised as an error, with the
//! lines that belong to it. Nobody knows whether the reader still sees what was
//! printed before, so a report also names every failure that is as it was.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::fold::{self, plural};
use crate::model::{Error, ErrorCode};
use crate::output::{Standing, Target};
use crate::protocol::{Job, Status};
use crate::record::Record;
use crate::results::Shown as Reasons;
use crate::secrets::Secrets;
use crate::session::{Id, Position, Session, State};
use crate::targets::{Origin, Place, directory};
use crate::text::{ash, command_line};
use crate::voice::name;

/// Runs that are looked at to find the same command.
const MAX_LOOKED_AT: usize = 200;
/// Longer logs are not compared. They would have to be held as a whole.
const MAX_LOG_BYTES: u64 = 16 << 20;
/// Lines after an error that belong to it, unless they are errors themselves.
const MAX_CONTEXT: usize = 12;
/// Lines shown of what follows a failure.
const MAX_REST: usize = 40;
/// Failures listed that were not seen again.
const MAX_GONE: usize = 20;
/// Lines listed that are new, but belong to no failure.
const MAX_OTHERS: usize = 10;
/// Characters shown of a line of a new failure, and of the line that stands for
/// a known one.
const MAX_LINE: usize = 300;
const MAX_NAME: usize = 120;

/// Finds out for each target what has changed. Without that, its output is
/// shown.
pub fn compare_all(targets: &mut [Target], session: &Session) {
    let Ok(State { first_run, .. }) = session.state() else {
        return;
    };
    for target in targets {
        if target.standing() == Standing::Failed
            && let Some(record) = session.load(target.run)
        {
            let secrets = &target.secrets;
            let changes = report(&record, session, first_run, secrets);
            target.changes = changes.ok().flatten();
        }
    }
}

/// What has changed since the last run of the same command. `None` if there is
/// nothing to compare with, or not for sure.
fn report(
    record: &Record,
    session: &Session,
    first_run: u64,
    secrets: &Secrets,
) -> io::Result<Option<String>> {
    let has_failed = |record: &Record| {
        record.outcome.status == Status::Exited && record.outcome.exit_code != Some(0)
    };
    if !has_failed(record) {
        return Ok(None);
    }
    // One that has been stopped or that went well says nothing about the
    // failures of this one.
    let Some(before) = before(record, session, first_run).filter(has_failed) else {
        return Ok(None);
    };
    let dir = record.job.place.dir.shown();
    let read = |record: &Record| Log::read(record.job.log.as_path(), secrets, &dir);
    let (Some(old), Some(new)) = (read(&before)?, read(record)?) else {
        return Ok(None);
    };
    Ok(Some(compare(&old, &new, before.job.run)))
}

/// The latest earlier run of the same command that has ended. Whoever goes on
/// after the end of a session has most likely not seen what was before.
fn before(record: &Record, session: &Session, first_run: u64) -> Option<Record> {
    let job = &record.job;
    let runs = session.runs().into_iter();
    let runs = runs.filter(|run| (first_run..job.run).contains(run));
    let mut records = runs.take(MAX_LOOKED_AT).filter_map(|run| session.load(run));
    let is_same = |other: &Record| {
        other.job.script == job.script
            && other.job.place.dir == job.place.dir
            && other.job.place.env == job.place.env
            && other.job.place.own_env == job.place.own_env
    };
    records.find(|record| is_same(record) && !record.is_open())
}

// ----- ash again -----

/// The runs that `ash again` repeats: that one, or all of the latest call since
/// the session has begun. An older one may belong to another task.
pub fn chosen(id: Option<&Id>, session: &Session, first_run: u64) -> Result<Vec<Record>, Error> {
    let last = session.find(id)?;
    let Job { run, call, .. } = last.job;
    if id.is_none() && run < first_run {
        let message = format!(
            "nothing has run since the session has ended\nto repeat an earlier run: {}",
            ash(&format!("again {run}"))
        );
        return Err(Error::new(ErrorCode::NotFound, message));
    }
    if id.is_some() || call == run {
        return Ok(vec![last]);
    }
    let others = (call..run).filter_map(|run| session.load(run));
    let others = others.filter(|record| record.job.call == call);
    Ok(others.chain([last]).collect())
}

/// Where a command runs again: in the same directory, with the variables that
/// its name or the session has now.
pub fn place(job: &Job, state: &State) -> Result<Place, Error> {
    let place = &job.place;
    let is_here = |current: &Position| current.cwd == place.dir;
    let now = match (place.origin, &place.slot) {
        (Origin::Slot, Some(name)) => {
            let shown = place.dir.shown();
            let why = |now: &str| {
                let args = [
                    "run".to_owned(),
                    "-C".to_owned(),
                    shown.clone().into_owned(),
                ];
                let args = args.into_iter().chain(job.script.words());
                let command = ash(&command_line(&args.collect::<Vec<_>>()));
                format!(
                    "#{} ran in {shown} as '{name}', {now}\nto run it there: {command}",
                    job.run
                )
            };
            let slot = state.slots.get(name);
            match slot {
                Some(slot) if slot.dir == place.dir => state.slot(name),
                Some(slot) => {
                    let now = format!("which now stands for {}", slot.dir.shown());
                    Err(Error::new(ErrorCode::Slot, why(&now)))
                }
                None => Err(Error::new(ErrorCode::Slot, why("a name that is gone"))),
            }
        }
        (Origin::Session, _) if state.current.as_ref().is_some_and(is_here) => {
            state.place(place.dir.as_path())
        }
        _ => directory(place.dir.as_path(), Path::new("/")).map(|_| place.clone()),
    }?;
    let own_env = place.own_env.clone();
    Ok(Place { own_env, ..now })
}

// ----- What has changed -----

fn compare(old: &Log, new: &Log, before: u64) -> String {
    let mut known: HashMap<&[String], VecDeque<&Failure>> = HashMap::new();
    for failure in &old.failures {
        known.entry(&failure.key).or_default().push_back(failure);
    }
    let (mut changed, mut same) = (Vec::new(), Vec::new());
    for failure in &new.failures {
        let found = known.get_mut(&failure.key[..]);
        match found.and_then(VecDeque::pop_front) {
            None => changed.push(failure.lines.clone()),
            Some(twin) => {
                // What follows may hold the values that were compared.
                let differs = |line: &Line| !old.seen.contains(&line.key);
                let has_lost = |line: &Line| !new.seen.contains(&line.key);
                match failure.rest.iter().any(differs) || twin.rest.iter().any(has_lost) {
                    true => changed.push(failure.with_rest(differs)),
                    false => same.push(failure.title()),
                }
            }
        }
    }
    let gone: Vec<String> = old
        .failures
        .iter()
        .filter(|failure| {
            let left = known.get_mut(&failure.key[..]);
            let left = left.filter(|left| left.iter().any(|other| std::ptr::eq(*other, *failure)));
            // One that has only changed is among the new ones.
            left.is_some()
                && !new.seen.contains(&failure.key[0])
                && !failure
                    .result()
                    .is_some_and(|result| new.seen.contains(&result))
        })
        .map(Failure::title)
        .collect();

    let mut text = format!(
        "[{}] same command as #{before}: {} new, {} unchanged, {} not seen this time; {}\n",
        name(),
        changed.len(),
        same.len(),
        gone.len(),
        plural(new.total, "line")
    );
    if !changed.is_empty() {
        text += "new:\n";
        for line in changed.iter().flatten() {
            text += &fold::cut(line, MAX_LINE);
            text.push('\n');
        }
    }
    // A tool may report a failure in a form that nobody knows.
    let others = new.others.iter();
    let others = others.filter(|line| !old.seen.contains(&line.key));
    let others: Vec<String> = others.map(|line| line.text.clone()).collect();
    if !others.is_empty() {
        text += "new, but not recognised as an error:\n";
        text += &list(&others, MAX_OTHERS);
    }
    if !same.is_empty() {
        let _ = writeln!(text, "unchanged since #{before}, first line of each:");
        text += &list(&same, usize::MAX);
    }
    if !gone.is_empty() {
        text += "not seen this time (fixed, or not reached):\n";
        text += &list(&gone, MAX_GONE);
    }
    text
}

/// One line for each, and equal ones only once.
fn list(lines: &[String], max: usize) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for line in lines {
        let line = line.trim();
        let place = *places.entry(line).or_insert(counts.len());
        match counts.get_mut(place) {
            Some((_, count)) => *count += 1,
            None => counts.push((line, 1)),
        }
    }
    let mut text = String::new();
    for (line, count) in counts.iter().take(max) {
        let times = match count {
            1 => String::new(),
            count => format!(" [{}: {count} times]", name()),
        };
        let _ = writeln!(text, "  {}{times}", fold::cut(line, MAX_NAME));
    }
    if let Some(more) = counts.len().checked_sub(max).filter(|more| *more > 0) {
        let _ = writeln!(text, "  [{}: {more} more]", name());
    }
    text
}

// ----- Failures in a log -----

struct Log {
    failures: Vec<Failure>,
    /// Lines that belong to none of them, apart from tests that have passed.
    others: Vec<Line>,
    /// Every line, in the form in which lines are compared.
    seen: HashSet<String>,
    total: usize,
}

struct Failure {
    lines: Vec<String>,
    /// The same lines, in the form in which they are compared.
    key: Vec<String>,
    /// What follows until the next failure or the next test. It is not sure
    /// whether that belongs to this one.
    rest: Vec<Line>,
    /// Whether it starts with the name of a test. Then every error up to the
    /// next border belongs to it.
    has_heading: bool,
}

struct Line {
    text: String,
    key: String,
}

impl Failure {
    /// The line that stands for it: the first one, unless that is the same for
    /// every error in Python.
    fn title(&self) -> String {
        let is_general = self.lines[0].trim_start().starts_with("Traceback (");
        let last = self.lines.last().filter(|_| is_general);
        self.result()
            .unwrap_or_else(|| last.unwrap_or(&self.lines[0]).clone())
    }

    /// `test a ... FAILED` for `---- a stdout ----`
    fn result(&self) -> Option<String> {
        let name = self.lines[0].strip_prefix("---- ")?;
        let name = name.strip_suffix(" stdout ----")?;
        Some(format!("test {name} ... FAILED"))
    }

    /// Its lines, and those after it up to the last one that differs.
    fn with_rest(&self, differs: impl Fn(&Line) -> bool) -> Vec<String> {
        let end = self.rest.iter().rposition(&differs).map_or(0, |at| at + 1);
        let end = if end == 0 { self.rest.len() } else { end };
        let rest = &self.rest[..end];
        let chosen: Vec<&Line> = match rest.len() <= MAX_REST {
            true => rest.iter().collect(),
            false => rest.iter().filter(|line| differs(line)).collect(),
        };
        let more = chosen.len().saturating_sub(MAX_REST);
        let chosen = chosen.iter().take(MAX_REST).map(|line| line.text.clone());
        let mut lines: Vec<String> = self.lines.iter().cloned().chain(chosen).collect();
        if more > 0 {
            lines.push(format!("[{}: {} left out]", name(), plural(more, "line")));
        }
        lines
    }
}

/// What the next line of a log belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The last failure.
    Failure,
    /// What follows it.
    Rest,
    /// Something that has nothing to do with it, such as another test.
    Other,
}

impl Log {
    /// `None` if the log is too long, no text, or without a line that is
    /// recognised as an error.
    fn read(path: &Path, secrets: &Secrets, dir: &str) -> io::Result<Option<Self>> {
        let Some(mut lines) = fold::judged_lines(path, secrets, MAX_LOG_BYTES)? else {
            return Ok(None);
        };
        let total = lines.len();
        // Another value may only stand in a result file.
        for reason in Reasons::load(path, secrets).iter().rev() {
            let more = reason.text.lines().map(|line| (line.to_owned(), false));
            let end = reason.end.min(lines.len());
            lines.splice(end..end, more);
        }
        let mut log = Self {
            failures: Vec::new(),
            others: Vec::new(),
            seen: HashSet::new(),
            total,
        };
        let (mut part, mut has_gap, mut context) = (Part::Other, false, 0);
        for (text, is_error) in lines {
            if text.trim().is_empty() {
                has_gap = true;
                continue;
            }
            let has_gap = std::mem::take(&mut has_gap);
            let key = comparable(&text, dir);
            log.seen.insert(key.clone());
            let is_heading = HEADING.is_match(&text);
            let is_error = is_error || is_heading;
            let is_border = is_heading || BORDER.is_match(&text);
            let last = log.failures.last_mut();
            if is_error && !BANNER.is_match(&text) {
                let fits = |last: &Failure| match part {
                    Part::Failure => last.has_heading || !last.is_like(&text, &key),
                    Part::Rest => last.has_heading,
                    Part::Other => false,
                };
                match last.filter(|last| !is_border && fits(last)) {
                    Some(last) => {
                        // What stands between them belongs to it too.
                        for line in last.rest.drain(..) {
                            last.lines.push(line.text);
                            last.key.push(line.key);
                        }
                        last.lines.push(text);
                        last.key.push(key);
                    }
                    None => log.failures.push(Failure {
                        lines: vec![text],
                        key: vec![key],
                        rest: Vec::new(),
                        has_heading: is_heading,
                    }),
                }
                context = 0;
                part = match is_border && !is_heading {
                    true => Part::Rest,
                    false => Part::Failure,
                };
                continue;
            }
            if is_border {
                part = Part::Other;
            } else if part == Part::Failure && (has_gap || context == MAX_CONTEXT) {
                part = Part::Rest;
            }
            match (part, last) {
                (Part::Failure, Some(last)) => {
                    context += 1;
                    last.lines.push(text);
                    last.key.push(key);
                }
                (Part::Rest, Some(last)) => last.rest.push(Line { text, key }),
                _ if !is_border => log.others.push(Line { text, key }),
                _ => {}
            }
        }
        // Rust names a test twice: with its result, and before what it has said.
        let details: HashSet<String> = log.failures.iter().filter_map(Failure::result).collect();
        log.failures
            .retain(|failure| failure.has_heading || !details.contains(&failure.key[0]));
        Ok((!log.failures.is_empty()).then_some(log))
    }
}

impl Failure {
    /// Whether the line looks like the one that this failure starts with, as in
    /// a list of errors. Then it stands for another one.
    fn is_like(&self, text: &str, key: &str) -> bool {
        let first = |key: &str| key.split(' ').next().unwrap_or_default().to_owned();
        let indent = |text: &str| text.len() - text.trim_start().len();
        let (own, other) = (first(&self.key[0]), first(key));
        // pytest starts every line of an explanation with it.
        let is_same = own == other && own != "E";
        let is_place = |word: &str| PLACE.is_match(word);
        (is_same || is_place(&own) && is_place(&other)) && indent(&self.lines[0]) == indent(text)
    }
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

/// The name of a test that has failed, before what it has to say.
static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"^(?:---- .+ ----$|_{3,} .+ _{3,}$|\s*● |not ok |\s*--- FAIL: |(?:FAIL|ERROR): \w+ \(|\s*\d+\) ",
        // Gradle, Vitest, Maven
        r"|[^\s>].* > .+ FAILED$|\s*FAIL\s+\S.* > |\[ERROR\] .* <<< (?:FAILURE|ERROR)!$)",
    ))
});

/// Where a failure ends: results of tests, and lines between parts of a log.
static BORDER: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"^(?:test .* \.\.\. |test result: |failures:$|ok\s|(?:PASS|FAIL|FAILED)\b|=== |={5,}",
        r"|\s*--- |\s*[✓✔✕✗✘√×] |[= ]*\d+ (?:tests? )?(?:failed|passed|failing|passing)|Ran \d",
        // Gradle, Maven
        r"|\d+ tests? completed\b|BUILD (?:FAILED|SUCCESSFUL)\b|FAILURE: |> Task |\[\w+\] (?:Tests run|Results|BUILD)\b)",
    ))
});

/// Tells that something has failed, but not what.
static BANNER: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(?:={3,} (?:FAILURES|ERRORS) ={3,}|FAIL|FAILED|ERRORS?|failures:)$"));

/// The start of `src/a.rs:N: ...`, once it can be compared.
static PLACE: LazyLock<Regex> = LazyLock::new(|| regex(r"^\S+\.\w+(?::N|\(N)"));

// ----- What counts as the same -----

/// A line without what is different in each run although nothing has changed:
/// line numbers, times, addresses, numbers of threads and temporary paths.
/// Every other difference counts.
fn comparable(line: &str, dir: &str) -> String {
    let mut text = line.replace(dir, ".");
    if TEMPORARY.is_match(&text) {
        let name = |found: &Captures| match found.name("name") {
            Some(name) => format!("TMP/{}", name.as_str()),
            None => "TMP".to_owned(),
        };
        text = TEMPORARY.replace_all(&text, name).into_owned();
    }
    // Most lines have nothing of all this.
    if text.contains(|c: char| c.is_ascii_digit()) {
        for (pattern, by) in &*VARIABLE {
            if let std::borrow::Cow::Owned(changed) = pattern.replace_all(&text, *by) {
                text = changed;
            }
        }
        if TIMES.is_match(&text) {
            text = TIME.replace_all(&text, "TIME").into_owned();
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Below a folder with a name that is new each time, the name of a file still
/// tells something.
static TEMPORARY: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?:/private)?(?:/var)?/(?:tmp|folders)(?:/[^\s/:'"`),]+)+?(?:/(?P<name>[^\s/:'"`),]+\.[A-Za-z]{1,5}))?(?P<end>$|[\s:'"`),])"#,
    )
});

static VARIABLE: LazyLock<Vec<(Regex, &str)>> = LazyLock::new(|| {
    let time = r"\d+(?:\.\d+)?\s?(?:ns|µs|us|ms|s|m|secs?|seconds?|milliseconds|minutes?)\b";
    [
        (r"\b0x[0-9a-fA-F]+", "0xN"),
        // A time at the start, as in most logs of servers
        (
            r"^(\W?)(?:\d{4}[-/]\d\d[-/]\d\d[T ])?\d\d:\d\d:\d\d(?:[.,]\d+)?(?:Z|[+-]\d\d:?\d\d)?",
            "${1}WHEN",
        ),
        (r"(\bthread '[^']*') \(\d+\)", "$1 (N)"),
        (r"\b(goroutine|[Tt]hread[- #]|tid[ =:])\s?\d+\b", "${1}N"),
        // `a.rs:3:5`, `a.ts(3,5)`, `line 3`, `3:5 error`, `3 | let x`
        (r"(\.[A-Za-z]\w*):\d+(?::\d+)?\b", "$1:N"),
        (r"(\.[A-Za-z]\w*)\(\d+(?:, ?\d+)?\)", "$1(N)"),
        (r"\b([Ll]ine) \d+\b", "$1 N"),
        (r"\b(duration_ms\W+)\d+(?:\.\d+)?", "${1}N"),
        (r"^\s*\d+:\d+(\s)", "N:N$1"),
        (r"^(\s*>?)\s*\d+ *\|", "$1 |"),
        // Only where it says how long something took, not in a comparison
        (&format!(r"\((?:in )?{time}\)"), "(TIME)"),
        (&format!(r"\b(in|after|took) {time}"), "$1 TIME"),
        (&format!(r"\t{time}$"), "\tTIME"),
        (&format!(r"^(\s*[✓✔✕✗✘√×] .*) {time}$"), "$1 TIME"),
    ]
    .map(|(pattern, by)| (regex(pattern), by))
    .into()
});

/// Lines that are only about times, such as `Time: 0.5 s, estimated 1 s`.
static TIMES: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^\s*(?i:time|duration|finished|ran|real|user|sys)\b"));

static TIME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"\b(?:\d+m)?\d+(?:\.\d+)?\s?(?:ns|µs|us|ms|s|m|secs?|seconds?|minutes?)\b")
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_varies_by_itself_is_ignored() {
        for (one, other) in [
            ("src/a.rs:3:5: no", "src/a.rs:40:15: no"),
            (
                "thread 'x' (12) panicked at a.rs:1:1:",
                "thread 'x' (9) panicked at a.rs:1:2:",
            ),
            ("--- FAIL: TestX (0.00s)", "--- FAIL: TestX (1.25s)"),
            ("FAIL\tpkg\t0.005s", "FAIL\tpkg\t1.2s"),
            ("2 failed in 0.12s", "2 failed in 11.02s"),
            ("at 0x7ffe01", "at 0x7ffe99"),
            ("open /tmp/tmpab12/x.json: no", "open /tmp/tmpzz/x.json: no"),
            (
                "in /private/var/folders/a1/b2/T/x1",
                "in /private/var/folders/a1/b2/T/y2",
            ),
            (
                "  File \"a.py\", line 3, in f",
                "  File \"a.py\", line 12, in f",
            ),
            ("  9 |   let x", " 10 |   let x"),
            (
                "2026-01-02T03:04:05.1Z ERROR x",
                "2026-01-02T03:05:05.7Z ERROR x",
            ),
            ("/repo/a: no", "./a: no"),
            (
                "Duration  312ms (setup 3ms)",
                "Duration  300ms (setup 10ms)",
            ),
        ] {
            let comparable = |line| comparable(line, "/repo");
            assert_eq!(comparable(one), comparable(other));
        }
        for (one, other) in [
            ("  left: 3", "  left: 4"),
            ("  left: 3s", "  left: 4s"),
            ("assert 30ms == 31ms", "assert 30ms == 32ms"),
            ("expected (3, 4)", "expected (3, 5)"),
            ("test a ... FAILED", "test b ... FAILED"),
            ("listens on 127.0.0.1:80", "listens on 127.0.0.1:81"),
            ("2 failed in 0.12s", "3 failed in 0.12s"),
            ("open /tmp/tmpab12/x.json", "open /tmp/tmpab12/y.json"),
            ("/repo/a: no", "/repo/b: no"),
        ] {
            let comparable = |line| comparable(line, "/repo");
            assert_ne!(comparable(one), comparable(other));
        }
    }
}
