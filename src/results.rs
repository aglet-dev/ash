//! Why tests of Gradle and Maven have failed, as their result files say it.
//!
//! By default, Gradle only prints the kind of the exception and the line of the
//! test. What was expected and what came instead stands in an XML file for each
//! class, in the form of JUnit. The next run overwrites these files, so they are
//! read as soon as the command has ended. What is found is kept beside the log,
//! which stays as the command has written it.
//!
//! A wrong reason costs more than none. So only files count that were written
//! since the command has started, in the folders that the log names, and a test
//! that could be one of several gets no reason.

mod junit;

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::failures::{Failed, Finder, Runner, is_named};
use crate::fold::{self, cut};
use crate::secrets::Secrets;
use crate::voice::name;
use junit::Case;

/// Bytes read of one file, and of all.
const MAX_FILE: u64 = 16 << 20;
const MAX_ALL: u64 = 64 << 20;
const MAX_FILES: usize = 5000;
/// Folders between that of all results and a file.
const MAX_DEPTH: usize = 3;
/// Nobody should wait for this for long.
const MAX_TIME: Duration = Duration::from_secs(2);
/// Longer logs are not looked through.
const MAX_LOG: u64 = 64 << 20;
/// Failed tests that are kept although the log does not name them.
const MAX_UNNAMED: usize = 2000;
/// Lines after the name of a test that can belong to it.
const MAX_BLOCK: usize = 200;
/// The time of a file can be behind the clock by so much.
const BEHIND: Duration = Duration::from_millis(20);

/// Stands before each line of a reason but the first, which says where it is from.
const MORE: &str = "  | ";
/// Fewer characters of a longer reason would say too little.
const MIN_SHOWN: usize = 160;

/// Why one test has failed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reason {
    pub test: String,
    /// The line of the log that names the test, and the last one of those that
    /// follow it directly. 0 if the log does not name it, as with `gradle -q`.
    pub line: usize,
    pub end: usize,
    pub message: String,
    /// The first place in the user's own code, unless the log has it.
    pub at: Option<String>,
    pub causes: Vec<Cause>,
}

/// Another exception that has led to it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause {
    /// As in `java.lang.ArithmeticException: / by zero`
    pub text: String,
    pub at: Option<String>,
}

/// Where the reasons for a log are kept.
fn file_of(log: &Path) -> PathBuf {
    log.with_extension("results.json")
}

/// Those that were found when the command had ended.
pub fn load(log: &Path) -> Vec<Reason> {
    let bytes = fs::read(file_of(log)).ok();
    let reasons = bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    reasons.unwrap_or_default()
}

/// Looks for the reasons of the failed tests in a log, and keeps them beside it.
/// `since` is when the command has started. Returns a note if some are missing.
pub fn collect(log: &Path, since: SystemTime) -> Option<String> {
    let found = Sections::read(log).ok()??;
    let mut files = Files::new(since);
    let (reasons, missing) = found.explain(&mut files);
    let has_nothing = found.tests.is_empty() && reasons.is_empty();
    if !reasons.is_empty() {
        let bytes = serde_json::to_vec(&reasons).ok()?;
        // Without it, the log is shown as it is.
        crate::session::replace(&file_of(log), &bytes).ok()?;
    }
    if missing == 0 && !has_nothing {
        return None;
    }
    let dirs = found.dirs.iter().map(|(_, dir)| dir.display().to_string());
    let mut dirs: Vec<String> = dirs.collect();
    dirs.dedup();
    let more = dirs.len().saturating_sub(3);
    dirs.truncate(3);
    let more = match more {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let have = match missing {
        1 => "1 test has".to_owned(),
        count => format!("{count} tests have"),
    };
    let what = match has_nothing {
        true => "the log does not say which tests have failed".to_owned(),
        false => format!("the log does not say why {have} failed"),
    };
    let why = files.problem.unwrap_or("no result file of this run does");
    Some(match dirs.is_empty() {
        true => format!("{what}, and names no result files"),
        false => format!("{what}, and {why}: {}{more}", dirs.join(", ")),
    })
}

// ----- What the log says -----

/// Every log with a failed test of these tools has one of these.
static HAS_RESULTS: LazyLock<regex::bytes::Regex> = LazyLock::new(|| {
    regex::bytes::Regex::new("There were failing tests|for the individual test results")
        .expect("the pattern is valid")
});
/// What runs tests from here on: a task of Gradle, or a module of Maven.
static SECTION: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^> Task (?P<task>:\S+)|^\[INFO\] --- \S+ (?:\(\S+\) )?@ (?P<module>\S+) ---$")
});
/// Whose result files the next lines name.
static OWNER: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^(?:> )?Execution failed for task '(?P<task>:[^']+)'|^\[ERROR\] Failed to execute goal .* on project (?P<module>[^\s:]+): ",
    )
});
static REPORT: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"There were failing tests\. See the (?:report|results) at: file:(?://)?(?P<url>/\S+)")
});
static REPORTS_DIR: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?:See|refer to) (?P<dir>/.+?) for the individual test results"));
/// How Gradle says it in short: the kind of the exception, and where the test is.
static SHORT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^\s+(?P<kind>[\w.$]+) at (?P<place>[^\s:]+:\d+)$"));
/// How it starts with `exceptionFormat 'full'`.
static FULL: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s+(?P<kind>[\w$]+(?:\.[\w$]+)+)(?::|$)"));
static FRAME: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^\s+at \S.*(?P<place>\([^\s():]+:\d+\))$"));

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

/// A failed test, with what the log says about it.
struct Test {
    name: String,
    runner: Runner,
    section: Option<String>,
    line: usize,
    end: usize,
    /// The kind of the exception and its place, such as `(HostTest.java:5)`, if the
    /// log has them.
    short: Option<(String, String)>,
    /// The same if the log has the whole exception, with every place in it.
    full: Option<(String, Vec<String>)>,
    /// The lines up to the next test.
    said: Vec<String>,
}

/// The parts of a log that matter here.
struct Sections {
    tests: Vec<Test>,
    /// The folders with result files, and whose they are.
    dirs: Vec<(Option<String>, PathBuf)>,
}

impl Sections {
    /// `None` if the log is not that of tests that have failed with these tools.
    fn read(log: &Path) -> io::Result<Option<Self>> {
        if log.metadata()?.len() > MAX_LOG || !has_results(log)? {
            return Ok(None);
        }
        let mut finder = Finder::default();
        let mut sections: Vec<(usize, String)> = Vec::new();
        let (mut dirs, mut owner) = (Vec::new(), None);
        // What follows each line that may name a failed test.
        let mut blocks: HashMap<usize, (usize, Vec<String>)> = HashMap::new();
        let mut open: Option<(usize, bool)> = None;
        fold::each_text_line(log, |number, line| {
            finder.take(number, line);
            if let Some(found) = SECTION.captures(line) {
                let name = found.name("task").or(found.name("module"));
                sections.extend(name.map(|name| (number, name.as_str().to_owned())));
                open = None;
            }
            if let Some(found) = OWNER.captures(line) {
                let name = found.name("task").or(found.name("module"));
                owner = name.map(|name| name.as_str().to_owned());
            }
            if let Some(found) = REPORT.captures(line) {
                dirs.push((owner.take(), results_dir(&decoded(&found["url"]))));
            } else if let Some(found) = REPORTS_DIR.captures(line) {
                dirs.push((owner.take(), PathBuf::from(&found["dir"])));
            }
            if is_named(line) {
                blocks.insert(number, (number, Vec::new()));
                open = Some((number, true));
            } else if let Some((name, is_direct)) = &mut open {
                let (end, said) = blocks.get_mut(name).expect("it was put there");
                *is_direct &= !line.trim().is_empty() && !line.starts_with('[');
                if *is_direct {
                    *end = number;
                }
                if said.len() < MAX_BLOCK {
                    said.push(line.to_owned());
                }
            }
            ControlFlow::Continue(())
        })?;
        let is_jvm = |failed: &Failed| matches!(failed.runner, Runner::Gradle | Runner::Maven);
        let failed = finder.finish().into_iter().filter(is_jvm);
        let tests = failed.map(|failed| {
            let (end, said) = blocks.remove(&failed.line).unwrap_or_default();
            let before = sections.partition_point(|(line, _)| *line < failed.line);
            let short = said.iter().find_map(|line| SHORT.captures(line));
            Test {
                section: before.checked_sub(1).map(|at| sections[at].1.clone()),
                end: end.max(failed.line),
                line: failed.line,
                name: failed.name,
                runner: failed.runner,
                short: short
                    .map(|found| (found["kind"].to_owned(), format!("({})", &found["place"]))),
                full: whole_exception(&said),
                said,
            }
        });
        let tests: Vec<Test> = tests.collect();
        Ok(Some(Self { tests, dirs }))
    }

    /// The reasons, and how many tests are left without one.
    fn explain(&self, files: &mut Files) -> (Vec<Reason>, usize) {
        let (mut reasons, mut missing) = (Vec::new(), 0);
        // Those that nobody can tell apart are looked at together.
        let mut alike: HashMap<_, Vec<&Test>> = HashMap::new();
        // Those that the log names, whether or not the reason is clear.
        let mut named = HashSet::new();
        for test in &self.tests {
            let key = (&test.section, &*test.name, &test.short);
            alike.entry(key).or_default().push(test);
        }
        for tests in alike.values() {
            let (cases, is_sure) = self.cases_of(tests[0], files);
            named.extend(cases.iter().map(|case| case.id));
            let is_same = cases.windows(2).all(|two| two[0].says_the_same(&two[1]));
            // Of one that has run several times, the last files are left.
            let before = tests.len().saturating_sub(cases.len());
            for (index, test) in tests.iter().enumerate() {
                let case = match index.checked_sub(before) {
                    Some(at) if is_same || is_sure && cases.len() == tests.len() - before => {
                        cases.get(at)
                    }
                    _ => None,
                };
                match case.filter(|case| test.is_at(case)) {
                    Some(case) => reasons.extend(case.reason(test)),
                    None => missing += usize::from(!test.has_reason()),
                }
            }
        }
        self.add_unnamed(&named, files, &mut reasons);
        reasons.sort_by_key(|reason| reason.line);
        (reasons, missing)
    }

    /// With `-q`, Gradle does not even name them.
    fn add_unnamed(&self, named: &HashSet<usize>, files: &mut Files, reasons: &mut Vec<Reason>) {
        let mut names: HashMap<(&Path, &str), Vec<&str>> = HashMap::new();
        let mut counts: HashMap<&Path, usize> = HashMap::new();
        for test in &self.tests {
            for dir in self.dirs_of(test) {
                *counts.entry(dir).or_default() += 1;
                for (class, name) in test.names() {
                    names.entry((dir, plain(name))).or_default().push(class);
                }
            }
        }
        for dir in distinct(self.dirs.iter()) {
            files.read(dir);
            // The name of a class for people is not in the file.
            let count = counts.get(dir).copied().unwrap_or_default();
            if count >= files.known[dir].cases.len() {
                continue;
            }
            let is_unnamed = |case: &&Case| {
                let classes = names.get(&(dir, plain(&case.name)));
                let mut classes = classes.into_iter().flatten();
                !named.contains(&case.id) && !classes.any(|class| is_class(class, &case.class))
            };
            let cases = files.known[dir].cases.iter().filter(is_unnamed);
            let left = MAX_UNNAMED.saturating_sub(reasons.len());
            reasons.extend(cases.take(left).filter_map(Case::whole_reason));
        }
    }

    /// Where the results of this test are, as far as the log tells.
    fn dirs_of(&self, test: &Test) -> Vec<&Path> {
        let is_own = |(owner, _): &&(Option<String>, PathBuf)| *owner == test.section;
        match distinct(self.dirs.iter().filter(is_own)) {
            own if own.is_empty() => distinct(self.dirs.iter()),
            own => own,
        }
    }

    /// Every failure in the result files that can be this one, and whether their
    /// names are sure.
    fn cases_of(&self, test: &Test, files: &mut Files) -> (Vec<Case>, bool) {
        let dirs = self.dirs_of(test);
        dirs.iter().for_each(|dir| files.read(dir));
        if files.is_late() {
            return Default::default();
        }
        let folders = || dirs.iter().map(|dir| &files.known[*dir]);
        let clone = |cases: Vec<&Case>| cases.into_iter().cloned().collect();

        let mut named = Vec::new();
        for (class, name) in test.names() {
            let cases = folders().flat_map(|folder| folder.named(name));
            named.extend(cases.map(|case| (class, case)));
        }
        // In a large project, many classes have tests of the same name.
        let whole = named
            .iter()
            .filter(|(class, case)| is_class(class, &case.class) && test.is_where(case));
        let whole: Vec<&Case> = whole.map(|(_, case)| *case).collect();
        if !whole.is_empty() {
            return (clone(whole), true);
        }
        if test.short.is_none() && test.full.is_none() {
            return Default::default();
        }
        // The class can have a name for people.
        let named = named.into_iter().map(|(_, case)| case);
        let named: Vec<&Case> = named.filter(|case| test.is_at(case)).collect();
        if !named.is_empty() {
            return (clone(named), true);
        }
        let cases = folders().flat_map(|folder| &folder.cases);
        (
            clone(cases.filter(|case| test.is_at(case)).collect()),
            false,
        )
    }
}

/// The kind and the places of an exception that Gradle prints as a whole. Its
/// lines are indented, unlike the title above what a test has printed.
fn whole_exception(said: &[String]) -> Option<(String, Vec<String>)> {
    let kind = FULL.captures(said.first()?)?["kind"].to_owned();
    let lines = said.iter().take_while(|line| {
        let is_cause = line.trim_start().starts_with("Caused by:");
        !is_cause && (line.is_empty() || line.starts_with(char::is_whitespace))
    });
    let places = lines.filter_map(|line| Some(FRAME.captures(line)?["place"].to_owned()));
    let places: Vec<String> = places.collect();
    (!places.is_empty()).then_some((kind, places))
}

/// Each folder once.
fn distinct<'a>(dirs: impl Iterator<Item = &'a (Option<String>, PathBuf)>) -> Vec<&'a Path> {
    let mut dirs: Vec<&Path> = dirs.map(|(_, dir)| &**dir).collect();
    dirs.sort_unstable();
    dirs.dedup();
    dirs
}

fn has_results(log: &Path) -> io::Result<bool> {
    let mut file = File::open(log)?;
    let (mut before, mut found) = (Vec::new(), false);
    fold::read_pieces(&mut file, |piece| {
        before.extend_from_slice(piece);
        found = HAS_RESULTS.is_match(&before);
        // It can start in one piece and end in the next.
        before.drain(..before.len().saturating_sub(64));
        match found {
            true => ControlFlow::Break(()),
            false => ControlFlow::Continue(()),
        }
    })?;
    Ok(found)
}

/// `/x/build/reports/tests/test/index.html` belongs to `/x/build/test-results/test`.
fn results_dir(report: &str) -> PathBuf {
    let path = Path::new(report);
    if path.extension().is_none_or(|name| name != "html") {
        return path.to_owned();
    }
    let task = path.parent();
    let build = task.and_then(|task| task.ancestors().nth(3));
    match (task.and_then(Path::file_name), build) {
        (Some(task), Some(build)) => build.join("test-results").join(task),
        _ => path.to_owned(),
    }
}

/// `%20` is a space in the address of a file.
fn decoded(url: &str) -> String {
    let mut bytes = Vec::with_capacity(url.len());
    let mut rest = url.as_bytes();
    while let [first, after @ ..] = rest {
        let digits = after.get(..2).filter(|_| *first == b'%');
        let digits = digits.and_then(|digits| std::str::from_utf8(digits).ok());
        let byte = digits.and_then(|digits| u8::from_str_radix(digits, 16).ok());
        bytes.push(byte.unwrap_or(*first));
        rest = if byte.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Not every version writes `adds()` in both places.
fn plain(name: &str) -> &str {
    name.trim_end_matches("()")
}

impl Test {
    /// Each way to read the name as that of a class and that of a test, which can
    /// have the same signs in it.
    fn names(&self) -> Vec<(&str, &str)> {
        let name = &*self.name;
        let between = match self.runner {
            Runner::Maven => ".",
            _ => " > ",
        };
        let parts = name.match_indices(between);
        let parts = parts.map(|(at, sign)| (&name[..at], &name[at + sign.len()..]));
        // Older versions of Maven write `test(a.B)`.
        let old = name
            .strip_suffix(')')
            .and_then(|name| name.rsplit_once('('));
        let old = old.filter(|_| self.runner == Runner::Maven);
        parts
            .chain(old.map(|(test, class)| (class, test)))
            .collect()
    }

    /// Whether the exception and its place are the same, as far as the log has
    /// them.
    fn is_where(&self, case: &Case) -> bool {
        let short = self.short.as_ref();
        short.is_none_or(|(kind, place)| case.kind == *kind && case.stack.contains(place))
    }

    /// The same, also if the log has the whole exception.
    fn is_at(&self, case: &Case) -> bool {
        let is_same = |(kind, places): &(String, Vec<String>)| {
            case.kind == *kind && places.iter().all(|place| case.stack.contains(place))
        };
        self.is_where(case) && self.full.as_ref().is_none_or(is_same)
    }

    /// Whether the log itself tells more than that the test has failed.
    fn has_reason(&self) -> bool {
        let mut own = self.said.iter().take(self.end - self.line);
        own.next().is_some_and(|first| !SHORT.is_match(first))
    }

    fn says(&self, text: &str) -> bool {
        let first = text.lines().map(str::trim).find(|line| !line.is_empty());
        first.is_some_and(|first| self.said.iter().any(|line| line.contains(first)))
    }
}

/// Whether `a.Outer$Inner` is the class that the log calls `Outer > Inner`.
fn is_class(shown: &str, class: &str) -> bool {
    let simple = class.rsplit('.').next().unwrap_or(class);
    let nested = |name: &str| name.replace('$', " > ");
    let innermost = simple.rsplit('$').next().unwrap_or(simple);
    shown == class
        || shown == simple
        || shown == nested(class)
        || shown == nested(simple)
        || shown.rsplit(" > ").next() == Some(innermost)
}

impl Case {
    /// What the log does not say about the test, if there is anything.
    fn reason(&self, test: &Test) -> Option<Reason> {
        if test.says(&self.message) {
            return None;
        }
        let is_new = |place: &&str| {
            let place = place
                .rsplit_once('(')
                .map(|(_, place)| place.trim_end_matches(')'));
            place.is_some_and(|place| !test.said.iter().any(|line| line.contains(place)))
        };
        let own = |stack: &str| {
            let frame = junit::own_frame(stack, &self.class);
            frame.as_deref().filter(is_new).map(str::to_owned)
        };
        let (first, causes) = junit::causes(&self.stack);
        let causes = causes.into_iter().filter(|(text, _)| !test.says(text));
        let causes = causes.map(|(text, stack)| Cause {
            at: own(stack),
            text,
        });
        let reason = Reason {
            test: test.name.clone(),
            line: test.line,
            end: test.end,
            message: self.message.clone(),
            at: own(first),
            causes: causes.collect(),
        };
        let says_nothing =
            reason.message.is_empty() && reason.at.is_none() && reason.causes.is_empty();
        (!says_nothing).then_some(reason)
    }

    /// All that is known, for a test that the log does not name.
    fn whole_reason(&self) -> Option<Reason> {
        let name = format!("{} > {}", self.class, self.name);
        let nobody = Test {
            name,
            runner: Runner::Gradle,
            section: None,
            line: 0,
            end: 0,
            short: None,
            full: None,
            said: Vec::new(),
        };
        let mut reason = self.reason(&nobody).unwrap_or_else(|| Reason {
            test: nobody.name,
            ..Reason::default()
        });
        reason.message = match self.message.is_empty() {
            true => self.kind.clone(),
            false => format!("{}: {}", self.kind, self.message),
        };
        Some(reason)
    }

    fn says_the_same(&self, other: &Self) -> bool {
        (&self.kind, &self.message, &self.stack) == (&other.kind, &other.message, &other.stack)
    }
}

// ----- Result files -----

/// The failures in the files of a folder.
#[derive(Default)]
struct Folder {
    cases: Vec<Case>,
    /// Their indices, by the name of the test.
    names: HashMap<String, Vec<usize>>,
}

impl Folder {
    fn named(&self, name: &str) -> impl Iterator<Item = &Case> {
        let indices = self.names.get(plain(name)).into_iter().flatten();
        indices.map(|index| &self.cases[*index])
    }
}

/// The result files that were read so far, by their folder.
struct Files {
    since: SystemTime,
    until: Instant,
    known: HashMap<PathBuf, Folder>,
    left: u64,
    /// Failures that were found so far.
    count: usize,
    /// Why something may be missing.
    problem: Option<&'static str>,
}

impl Files {
    fn new(since: SystemTime) -> Self {
        Self {
            since: since.checked_sub(BEHIND).unwrap_or(since),
            until: Instant::now() + MAX_TIME,
            known: HashMap::new(),
            left: MAX_ALL,
            count: 0,
            problem: None,
        }
    }

    fn is_late(&mut self) -> bool {
        let is_late = self.left == 0 || Instant::now() > self.until;
        if is_late {
            self.problem = Some("there is too much in the result files");
        }
        is_late
    }

    fn read(&mut self, dir: &Path) {
        if self.known.contains_key(dir) {
            return;
        }
        let mut found = Vec::new();
        list(dir, 0, &mut found);
        if found.is_empty()
            && let Some(all) = dir.parent().filter(|all| all.ends_with("test-results"))
        {
            // A report can be about the tests of several tasks.
            list(all, 0, &mut found);
        }
        if found.is_empty() {
            self.problem.get_or_insert("there are no result files");
        }
        let count = found.len();
        found.retain(|(_, modified)| *modified >= self.since);
        if found.is_empty() && count > 0 {
            let problem = "the result files are older than this run";
            self.problem.get_or_insert(problem);
        }
        found.sort_unstable();
        let mut folder = Folder::default();
        for (file, _) in found {
            if self.is_late() {
                break;
            }
            match self.read_file(&file) {
                Ok((cases, is_whole)) => {
                    for mut case in cases {
                        case.id = self.count;
                        self.count += 1;
                        let index = folder.cases.len();
                        let name = plain(&case.name).to_owned();
                        folder.names.entry(name).or_default().push(index);
                        folder.cases.push(case);
                    }
                    if !is_whole {
                        self.problem = Some("a result file is too long or damaged");
                    }
                }
                Err(_) => self.problem = Some("a result file cannot be read"),
            }
        }
        self.known.insert(dir.to_owned(), folder);
    }

    /// The failures in it, and whether nothing is wrong with it.
    fn read_file(&mut self, file: &Path) -> io::Result<(Vec<Case>, bool)> {
        let mut bytes = Vec::new();
        let limit = MAX_FILE.min(self.left);
        File::open(file)?.take(limit).read_to_end(&mut bytes)?;
        self.left -= bytes.len() as u64;
        Ok(junit::failures(&String::from_utf8_lossy(&bytes)))
    }
}

/// `TEST-*.xml` with the time of the last change.
fn list(dir: &Path, depth: usize, found: &mut Vec<(PathBuf, SystemTime)>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if found.len() == MAX_FILES {
            return;
        }
        let path = entry.path();
        // Nothing but a file: to open a pipe could take for ever.
        let Ok(metadata) = path.metadata() else {
            continue;
        };
        if metadata.is_dir() && depth < MAX_DEPTH {
            list(&path, depth + 1, found);
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if metadata.is_file()
            && name.starts_with("TEST-")
            && name.ends_with(".xml")
            && let Ok(modified) = metadata.modified()
        {
            found.push((path, modified));
        }
    }
}

// ----- To show them -----

/// The reasons for the tests of a log, as they are printed.
#[derive(Debug, Clone, Default)]
pub struct Shown {
    /// By the line of the test.
    texts: Vec<Text>,
    /// Characters that all of them take, with the title.
    pub chars: usize,
    /// Stands before the tests that the log does not name.
    title: String,
}

#[derive(Debug, Clone)]
pub struct Text {
    line: usize,
    /// The last line of the log that belongs to the test.
    pub end: usize,
    /// Each line of it has a mark.
    pub text: String,
    pub chars: usize,
    pub is_cut: bool,
}

impl Shown {
    pub fn load(log: &Path, secrets: &Secrets) -> Self {
        let text = |mut reason: Reason| {
            // Before each line has a mark, since a value can go over two of them.
            let causes = reason.causes.iter_mut().map(|cause| &mut cause.text);
            for part in causes.chain([&mut reason.message]) {
                *part = secrets.hide(part).into_owned();
            }
            let mut text = reason.text();
            if reason.line == 0 {
                text = format!("{} FAILED\n{text}", reason.test);
            }
            let text = secrets.hide(&text).into_owned();
            Text {
                line: reason.line,
                end: reason.end,
                chars: text.chars().count(),
                text,
                is_cut: false,
            }
        };
        let texts: Vec<Text> = load(log).into_iter().map(text).collect();
        let ash = name();
        let title = match texts.iter().filter(|text| text.line == 0).count() {
            0 => String::new(),
            1 => format!("[{ash}: 1 failed test that only a result file names]\n"),
            count => format!("[{ash}: {count} failed tests that only the result files name]\n"),
        };
        Self::new(texts, title)
    }

    fn new(mut texts: Vec<Text>, title: String) -> Self {
        texts.sort_by_key(|text| text.line);
        let chars: usize = texts.iter().map(|text| text.chars).sum();
        Self {
            chars: chars + title.chars().count(),
            texts,
            title,
        }
    }

    /// What stands before everything else: the tests that the log does not name.
    /// The others are left.
    pub fn split(mut self) -> (Option<(String, Vec<Text>)>, Self) {
        let named = self
            .texts
            .split_off(self.texts.partition_point(|text| text.line == 0));
        let rest = Self::new(named, String::new());
        let first = (!self.title.is_empty()).then_some((self.title, self.texts));
        (first, rest)
    }

    /// Only the tests that the log does not name.
    pub fn unnamed(&self) -> Self {
        let texts = self.texts.iter().filter(|text| text.line == 0);
        Self::new(texts.cloned().collect(), self.title.clone())
    }

    pub fn count(&self) -> usize {
        self.texts.len()
    }

    /// In the order of the log.
    pub fn iter(&self) -> std::slice::Iter<'_, Text> {
        self.texts.iter()
    }

    /// As much of each as fits into so many characters. If that is too little to
    /// say something about each, only the first ones are left.
    pub fn fit(&self, max: usize) -> Self {
        if self.chars <= max {
            return self.clone();
        }
        let max = max.saturating_sub(self.title.chars().count());
        let mut least = 0;
        let has_room = |text: &&Text| {
            least += text.chars.min(MIN_SHOWN);
            least <= max
        };
        let count = self.texts.iter().take_while(has_room).count();
        let mut order: Vec<&Text> = self.texts[..count].iter().collect();
        order.sort_by_key(|text| text.chars);
        let (mut left, mut texts) = (max, Vec::new());
        for (done, whole) in order.into_iter().enumerate() {
            let text = shortened(&whole.text, left / (count - done));
            let chars = text.chars().count();
            left = left.saturating_sub(chars);
            texts.push(Text {
                is_cut: text.len() != whole.text.len(),
                chars,
                text,
                ..*whole
            });
        }
        Self::new(texts, self.title.clone())
    }

    /// What to print for the test in this line.
    pub fn of(&self, line: usize) -> Option<&Text> {
        let at = self.texts.binary_search_by_key(&line, |text| text.line);
        Some(&self.texts[at.ok()?])
    }
}

impl Reason {
    pub fn lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        lines.extend(self.message.lines().map(str::to_owned));
        lines.extend(self.at.iter().map(|at| format!("at {at}")));
        for cause in &self.causes {
            let mut text = cause.text.lines();
            lines.extend(text.next().map(|first| format!("caused by {first}")));
            lines.extend(text.map(str::to_owned));
            lines.extend(cause.at.iter().map(|at| format!("at {at}")));
        }
        lines
    }

    /// The same, where each line says that it is not from the log.
    fn text(&self) -> String {
        let mark = format!("  [{}: result file] ", name());
        let marks = [&*mark].into_iter().chain(std::iter::repeat(MORE));
        let lines = marks.zip(self.lines());
        lines
            .map(|(mark, line)| format!("{mark}{line}\n"))
            .collect()
    }
}

/// The first lines, with a mark if something is missing.
fn shortened(text: &str, max: usize) -> String {
    let mark = format!("{MORE}[{}: cut]\n", name());
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut short = String::new();
    let mut left = max.saturating_sub(mark.len());
    for line in text.split_inclusive('\n') {
        match left.checked_sub(line.chars().count()) {
            Some(rest) => left = rest,
            None if short.is_empty() => {
                // Its mark takes some room as well.
                let room = " [: 9999 characters left out]\n".len() + name().len();
                return cut(line.trim_end(), max.saturating_sub(room)) + "\n";
            }
            None => break,
        }
        short += line;
    }
    short + &mark
}
