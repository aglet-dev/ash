//! The names of the tests that a log says have failed, each with its line.
//!
//! Test runners name a failed test in up to four places: when it has run, above
//! what it has to say, in a list at the end, and in a count. This finds each
//! test once, at the line where it says the most. Only forms that leave no doubt
//! are known, so a log without any name proves nothing.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use ard::digest::recognise::actions_time;
use regex::{Regex, RegexSet};

/// Characters of a name.
const MAX_NAME: usize = 200;
/// Lines that the name of a test can take, one for each level.
const MAX_LEVELS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    pub name: String,
    /// Where it says why, as far as that is known.
    pub line: usize,
    /// Whether that follows the line.
    pub has_details: bool,
    pub runner: Runner,
}

/// Who has printed a line. Two forms of the same one can name the same test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Runner {
    Cargo,
    Nextest,
    Pytest,
    Unittest,
    /// The one of Ruby
    TestUnit,
    Go,
    /// With `-json`, which prints an object for each line.
    GoJson,
    Jest,
    Vitest,
    /// Mocha, RSpec, PHPUnit, Playwright, ExUnit and Minitest number failures.
    Numbered,
    Gradle,
    Maven,
    Xctest,
    Swift,
    Tap,
    Dotnet,
    Gtest,
    Ctest,
    Bazel,
    Deno,
    Bun,
    /// Only a cross before a name, which many print besides another form.
    Cross,
}

/// How good the line is as a place to read on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    /// In a list at the end.
    List,
    Result,
    /// What the test has to say follows.
    Detail,
}

/// What it means if a form has the same name twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Again {
    /// Another test, such as one in another package.
    Other,
    Same,
    /// The same, and the later one is the better place.
    Later,
}

struct Form {
    runner: Runner,
    place: Place,
    again: Again,
    /// Has a group `name`.
    pattern: Regex,
}

static FORMS: LazyLock<Vec<Form>> = LazyLock::new(|| {
    use Again::{Later, Other, Same};
    use Place::{Detail, List, Result};
    use Runner::*;
    [
        (Cargo, Result, Other, r"^test (?P<name>.+?)(?: - should panic)? \.\.\. FAILED(?: <.*>)?$"),
        (Cargo, Detail, Other, r"^---- (?P<name>.+) stdout ----$"),
        (
            Nextest,
            Detail,
            Same,
            r"^\s*(?:TRY \d+ )?(?:FAIL|TIMEOUT|ABORT|SIG[A-Z]+|LEAK-FAIL) +\[[^\]]*\](?: +\([^)]*\))? +(?P<name>\S.*)$",
        ),
        (Pytest, List, Same, r"^(?:FAILED|ERROR) (?P<name>\S+\.py(?:::.+?)?)(?: - .*)?$"),
        (Pytest, Result, Same, r"^(?P<name>\S+\.py::.+?) (?:FAILED|ERROR)\s*(?:\[ *\d+%\])?$"),
        (Pytest, Result, Same, r"^\[gw\d+\] \[ *\d+%\] (?:FAILED|ERROR) (?P<name>\S+\.py::.+?)\s*$"),
        (
            Pytest,
            Detail,
            Other,
            r"^_+ (?:ERROR (?:at (?:setup|teardown) of|collecting) )?(?P<name>[^_\s].*?) _+$",
        ),
        (
            Unittest,
            Detail,
            Same,
            r"^(?:FAIL|ERROR): (?P<name>\w+ \(\w+(?:\.\w+)+\).*)$",
        ),
        (
            TestUnit,
            Detail,
            Same,
            r"^(?:Failure|Error): (?P<name>test\S*(?: \S+)*?\([A-Z][\w:]*\))(?::.*)?$",
        ),
        (Go, Detail, Other, r"^\s*--- FAIL: (?P<name>\S+) \([\d.]+s\)$"),
        (GoJson, Result, Other, r#"^\{.*"Action":"fail",.*"Test":"(?P<name>[^"]+)".*\}$"#),
        (Go, Detail, Other, r"^FAIL\t(?P<name>\S+ \[(?:build|setup) failed\])$"),
        (Jest, Detail, Same, r"^\s*● (?P<name>\S.*)$"),
        (Vitest, Detail, Same, r"^\s*FAIL\s+(?:\|[^|]*\| +)?(?P<name>\S+(?: \[[^\]]*\])? > .+)$"),
        (Vitest, Detail, Same, r"^\s*FAIL\s+(?:\|[^|]*\| +)?(?P<name>\S+) \[ .* \]$"),
        // Mocha only names the suite here, so each is a test of its own.
        (Numbered, Detail, Other, r"^\s*\d+\) (?P<name>\S.*?)[ ─]*$"),
        (Numbered, List, Same, r"^rspec \S+ # (?P<name>.+)$"),
        (Gradle, Detail, Other, r"^(?P<name>[^\s>].* > .+) FAILED$"),
        (
            Maven,
            Detail,
            Same,
            r"^\[ERROR\]\s+(?P<name>\S.*?)(?: --)?\s+Time elapsed: .* <<< (?:FAILURE|ERROR)!$",
        ),
        (Xctest, Result, Same, r"^Test [Cc]ase '(?P<name>.+)' failed\b"),
        (
            Swift,
            Detail,
            Same,
            r#"^\S+\s+Test (?P<name>"[^"]+"|\w+\(.*?\)) (?:failed after|recorded an issue)\b"#,
        ),
        (Tap, Detail, Other, r"^\s*not ok \d+(?: -)? (?P<name>\S.*?)(?: # time=.*)?$"),
        (Dotnet, Detail, Same, r"^\s+(?:Failed|X) (?P<name>\S.*?) \[[<\d][^\]]*\]$"),
        (Gtest, Detail, Same, r"^\[  FAILED  \] (?P<name>[\w/]+\.[\w/]+)"),
        (Ctest, Result, Same, r"^\s*\d+/\d+ Test +#\d+: (?P<name>\S+) \.*\*\*\*"),
        (Bazel, Result, Same, r"^(?P<name>//\S+)\s+(?:FAILED|TIMEOUT|NO STATUS)\b"),
        (Deno, Result, Same, r"^(?P<name>\S.*) \.\.\. .*FAILED(?: \(\d+\w+\))$"),
        (Bun, Detail, Same, r"^\(fail\) (?P<name>\S.*?)(?: \[[\d.]+m?s\])?$"),
        (
            Cross,
            Result,
            Later,
            r"^\s*[✕✗✖✘×❌⨯]\s+(?P<name>\S.*?)(?:\s+\(?\d+(?:\.\d+)?\s?m?s\)?)?$",
        ),
    ]
    .map(|(runner, place, again, pattern)| Form {
        runner,
        place,
        again,
        pattern: regex(pattern),
    })
    .into()
});

/// Looks for all of them at once, since most lines have none.
static ANY: LazyLock<RegexSet> = LazyLock::new(|| {
    let patterns = FORMS.iter().map(|form| form.pattern.as_str());
    RegexSet::new(patterns).expect("the patterns are valid")
});

/// Every line with a name has one of these.
static HINT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"FAIL|TIMEOUT|ERROR|Error: test|ABORT|SIG|NO STATUS|[Ff]ail|^---- |^_+ |not ok|● |\d\) |^rspec |issue|\*\*\*|[✕✗✖✘×❌⨯]|^    \S| X ",
    )
});

/// Jest: only then is a dot a failure, and not that of `systemctl`.
static JEST: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^(?:Tests|Test Suites): .*\d+ failed|^\s*FAIL\s+\S+$"));
/// What stands before or after a list of failures with numbers.
static NUMBERED: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^\s*\d+ failing$|^Failures:$|^There (?:was|were) \d+ (?:failure|error)s?:$|^\s+\d+ failed$|^\d+ (?:tests|runs|doctests?, \d+ tests?), .*\d+ failures?",
    )
});
/// Crosses that stand before a count or a heading.
static NO_NAME: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^\d+ (?:problem|error|test|failure|suite|of )|^(?:failing tests|Test run with|Suite |Console\b)",
    )
});

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

/// Whether the line has a form that names a failed test.
pub fn is_named(line: &str) -> bool {
    HINT.is_match(line) && ANY.is_match(line)
}

/// Whether a script says in this line that something has failed, in one of the forms
/// that people use for that without any test runner. `ard` knows many more.
pub fn is_told_by_script(line: &str) -> bool {
    if !SCRIPT_HINT.is_match(line) || NO_SCRIPT.is_match(line) {
        return false;
    }
    SCRIPT.is_match(line)
}

static SCRIPT_HINT: LazyLock<Regex> =
    LazyLock::new(|| regex(r"FAIL|[Ff]ail|KO|NG|失败|失敗|错误|エラー|got|received|timed out|\{"));
static SCRIPT: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new([
        // `parse_header ... FAIL` and `parse_header: failed`
        r"^\s*\S.*?(?:\.{2,}|…|\s-|:|=)\s*(?:FAIL|FAILED|KO|NG|failed)[.!]?$",
        // `[FAIL] parse_header`
        r"^\s*[\[(<](?:FAIL|FAILED|KO|NG|fail|failed)[\])>]:?\s*\S",
        // `Failed: parse_header`, but no number
        r"^\s*(?:FAIL|FAILED|[Ff]ail|[Ff]ailed|KO|NG)(?::|\s+-)\s+[^\s\d\[({-]",
        r"^\s*(?:KO|NG)\s+[^\s\d]\S*$",
        // `Test parse_header failed!` and `parse_header failed`
        r"^\s*(?:[Tt]est|[Cc]ase|[Ss]tep|[Cc]heck)\b.*\s(?:failed|FAILED)[.!]?$",
        r"^\s*[^\s\d]\S*\s(?:failed|FAILED)[.!]?$",
        // The same in Chinese and Japanese
        r"^\s*[\[【]?(?:测试|テスト)?(?:失败|失敗|错误|エラー)[\]】]?\s*[:：]?\s*[^\s\d:：，。]",
        r"^\s*[^\s\d].*(?:失败|失敗)(?:了|しました)?[。.!！]?$",
        // What an assertion says
        r"(?i)\bexpected:? .+ (?:got|received)\b:? ?\S",
        r"^\s*\S.* timed out after \d",
        // Go with `-json`
        r#"^\{.*"Action":"output",.*"OutputType":"error"\}$"#,
    ])
    .expect("the patterns are valid")
});
/// Counts of zero, what went as it should, and the results of `unittest`, whose
/// reasons come later under the same names.
static NO_SCRIPT: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\bas expected\b|\b0\s*\S{0,3}(?:失败|失敗)|没有.*失败|\b(?:0|no|none|not|never) (?:\w+ )?failed\b",
        r"|\bfailed:\s*(?:none|no|false|null|nil)\b|\bxfail|^\w+ \([\w.]+\)(?: \[.*\]| \(.*\))? \.\.\. ",
    ))
});

struct Found {
    runner: Runner,
    place: Place,
    name: String,
    line: usize,
}

/// Takes the lines of a log one after the other.
#[derive(Default)]
pub struct Finder {
    found: Vec<Found>,
    /// By how the forms of the same runner all call the test, and which one with
    /// that name it is.
    index: HashMap<(Runner, String, usize), usize>,
    /// Names by form, with how many there were of each.
    seen: HashMap<(usize, String), usize>,
    /// Of forms in which a name stands for one test: which one it was.
    known: HashMap<(usize, String), usize>,
    /// Each line that names one of them, and which.
    lines: Vec<(usize, usize)>,
    is_jest: bool,
    /// Of Maven, which runs tests of the same name in several.
    module: String,
    /// The line from which on numbers count failures.
    numbered_from: Option<usize>,
    /// The file that Jest tells about.
    file: String,
    /// Inside the last list of `cargo test`.
    in_list: bool,
    /// The last failure with a number, whose name may go on.
    open: Option<(usize, usize, usize)>,
}

impl Finder {
    pub fn take(&mut self, number: usize, line: &str) {
        let without_time;
        let line = match actions_time(line) {
            Some((start, end)) => {
                without_time = [&line[..start], &line[end..]].concat();
                &without_time
            }
            None => line,
        };
        let line = line.trim_end();
        self.go_on(line);
        if NUMBERED.is_match(line) {
            self.numbered_from.get_or_insert(number);
        }
        self.is_jest |= JEST.is_match(line);
        if let Some(goal) = line.strip_prefix("[INFO] --- ")
            && let Some((_, module)) = goal.rsplit_once(" @ ")
        {
            module.clone_into(&mut self.module);
        }
        if std::mem::replace(&mut self.in_list, line == "failures:")
            && let Some(name) = line.strip_prefix("    ").filter(|name| !name.is_empty())
        {
            self.in_list = true;
            self.add_listed(name, number);
            return;
        }
        if !HINT.is_match(line) {
            return;
        }
        if let Some(file) = line.trim_start().strip_prefix("FAIL ") {
            file.trim().clone_into(&mut self.file);
        }
        for index in ANY.matches(line) {
            let form = &FORMS[index];
            let found = form.pattern.captures(line).expect("it has matched");
            self.add(index, number, line, &found["name"]);
        }
    }

    /// The list has every test once more. Only a test that prints its own output
    /// at once has no other line.
    fn add_listed(&mut self, name: &str, line: usize) {
        let index = usize::MAX;
        let nth = self.count(index, name);
        self.put(Runner::Cargo, Place::List, name, name.to_owned(), nth, line);
    }

    fn count(&mut self, form: usize, name: &str) -> usize {
        let count = self.seen.entry((form, name.to_owned())).or_default();
        *count += 1;
        *count - 1
    }

    fn add(&mut self, index: usize, number: usize, line: &str, name: &str) {
        let form = &FORMS[index];
        let mut name = name.trim().to_owned();
        match form.runner {
            Runner::Cross if NO_NAME.is_match(&name) => return,
            Runner::Jest if name == "Console" => return,
            Runner::Jest if name == "Test suite failed to run" => {
                name = format!("{}: {name}", self.file);
            }
            Runner::Tap if name.contains("# TODO") || name.contains("# SKIP") => return,
            Runner::Gradle if name.starts_with("> ") => return,
            _ => {}
        }
        let key = match form.runner {
            // `a.py::TestA::test_b` is `TestA.test_b` above its details.
            Runner::Pytest => match name.split_once(".py::") {
                Some((_, test)) => test.replace("::", "."),
                None => name.clone(),
            },
            Runner::Maven => format!("{} {name}", self.module),
            _ => name.clone(),
        };
        let nth = match form.again {
            Again::Other => self.count(index, &key),
            Again::Same | Again::Later => {
                let whole = match form.runner {
                    Runner::Maven => (index, key.clone()),
                    _ => (index, name.clone()),
                };
                match self.known.get(&whole) {
                    Some(nth) => *nth,
                    None => {
                        let nth = match form.runner {
                            Runner::Pytest => self.count(index, &key),
                            _ => 0,
                        };
                        self.known.insert(whole, nth);
                        nth
                    }
                }
            }
        };
        let place = form.place;
        let at = self.put(form.runner, place, &name, key, nth, number);
        let known = &mut self.found[at];
        if form.again == Again::Later && known.line < number {
            // Named once more, and now with what it has to say.
            (known.line, known.place) = (number, Place::Detail);
        }
        if form.runner == Runner::Numbered && place == Place::Detail {
            let indent = line.len() - line.trim_start().len();
            self.open = Some((at, indent, 0));
        }
    }

    /// Returns where it is.
    fn put(
        &mut self,
        runner: Runner,
        place: Place,
        name: &str,
        key: String,
        nth: usize,
        line: usize,
    ) -> usize {
        let new = self.found.len();
        let at = *self.index.entry((runner, key, nth)).or_insert(new);
        self.lines.push((line, at));
        if at == new {
            self.found.push(Found {
                runner,
                place,
                name: name.to_owned(),
                line,
            });
            return at;
        }
        let known = &mut self.found[at];
        if place > known.place {
            (known.place, known.line) = (place, line);
        }
        if name.len() > known.name.len() {
            name.clone_into(&mut known.name);
        }
        at
    }

    /// Mocha gives each level of a name a line, and Minitest starts with the
    /// kind of the failure.
    fn go_on(&mut self, line: &str) {
        let Some((at, indent, levels)) = self.open.take() else {
            return;
        };
        let own = line.len() - line.trim_start().len();
        let text = line.trim();
        let name = &mut self.found[at].name;
        if matches!(name.as_str(), "Failure:" | "Error:") {
            text.clone_into(name);
            return;
        }
        if name.ends_with(':') || text.is_empty() || own <= indent + 1 || levels == MAX_LEVELS {
            return;
        }
        if let Some(last) = text.strip_suffix(':') {
            *name = format!("{name} > {last}");
        } else if !text.contains(['(', ':', '#', '/']) || text.starts_with('#') {
            // Only a part of the name if one with a colon follows, which is most
            // often so.
            *name = format!("{name} > {text}");
            self.open = Some((at, own, levels + 1));
        }
    }

    /// In the order of the log.
    pub fn finish(self) -> Vec<Failed> {
        self.finish_with_lines().0
    }

    /// The same, and for each line that names one of them, its index.
    pub fn finish_with_lines(self) -> (Vec<Failed>, HashMap<usize, usize>) {
        let runners: HashSet<Runner> = self.found.iter().map(|found| found.runner).collect();
        let is_only_cross = runners.iter().all(|runner| *runner == Runner::Cross);
        let from = self.numbered_from.unwrap_or(usize::MAX);
        let is_numbered = |found: &Found| found.runner == Runner::Numbered;
        let has_later = self
            .found
            .iter()
            .any(|found| is_numbered(found) && found.line > from);
        let counts = |found: &Found| match found.runner {
            Runner::Cross => is_only_cross,
            // It shows what `cargo test` has printed for each.
            Runner::Cargo => !runners.contains(&Runner::Nextest),
            Runner::Jest => self.is_jest,
            // Those before are printed while the tests run.
            Runner::Numbered => from != usize::MAX && (found.line > from || !has_later),
            _ => true,
        };
        let mut counted: Vec<usize> = (0..self.found.len())
            .filter(|at| counts(&self.found[*at]))
            .collect();
        counted.sort_by_key(|at| self.found[*at].line);
        let mut places: HashMap<usize, usize> = HashMap::new();
        places.extend(counted.iter().enumerate().map(|(index, at)| (*at, index)));
        let failed = counted.iter().map(|at| &self.found[*at]);
        let failed: Vec<Failed> = failed
            .map(|found| Failed {
                name: crate::fold::cut(found.name.trim_end_matches(':'), MAX_NAME),
                line: found.line,
                has_details: found.place == Place::Detail,
                runner: found.runner,
            })
            .collect();
        // The others name one of these in another way.
        let mut taken = HashSet::new();
        for (at, found) in self.found.iter().enumerate() {
            if places.contains_key(&at) {
                continue;
            }
            let of = |rank| {
                let mut fits = failed.iter().enumerate();
                fits.find(|(index, failed)| {
                    ends_with(&failed.name, &found.name) == Some(rank) && !taken.contains(index)
                })
            };
            if let Some((index, _)) = of(0).or_else(|| of(1)).or_else(|| of(2)) {
                taken.insert(index);
                places.insert(at, index);
            }
        }
        let lines = self.lines.iter();
        let lines = lines.filter_map(|(line, at)| Some((*line, *places.get(at)?)));
        (failed, lines.collect())
    }
}

/// Whether the last part of a name is this one: 0 if it is the whole name, 1 if
/// it is that of the innermost level, and 2 after a blank or a colon.
fn ends_with(name: &str, last: &str) -> Option<u8> {
    let before = name.strip_suffix(last)?;
    match before.trim_end().chars().next_back() {
        None => Some(0),
        Some('>' | '›') => Some(1),
        _ => before.ends_with([' ', ':']).then_some(2),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(log: &str) -> Vec<(usize, String)> {
        let mut finder = Finder::default();
        for (index, line) in log.lines().enumerate() {
            finder.take(index + 1, line);
        }
        let failed = finder.finish().into_iter();
        failed.map(|failed| (failed.line, failed.name)).collect()
    }

    fn check(name: &str, log: &str, expected: &[(usize, &str)]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|(line, name)| (*line, (*name).to_owned()))
            .collect();
        assert_eq!(found(log), expected, "{name}");
    }

    #[test]
    fn a_test_that_is_named_several_times_counts_once() {
        check(
            "cargo",
            "test a::x ... FAILED\ntest b - should panic ... FAILED\ntest c ... ok\n\nfailures:\n\n\
             ---- a::x stdout ----\nthread 'a::x' panicked at src/a.rs:1:1:\nno\n\n---- b stdout ----\n\
             note: test did not panic\n\nfailures:\n    a::x\n    b\n\ntest result: FAILED.\n",
            &[(7, "a::x"), (11, "b")],
        );
        // Two packages have a test with the same name.
        check(
            "cargo, packages",
            "test x ... FAILED\n\nfailures:\n\n---- x stdout ----\nno\n\nfailures:\n    x\n\n\
             test x ... FAILED\n\nfailures:\n\n---- x stdout ----\nno\n\nfailures:\n    x\n",
            &[(5, "x"), (15, "x")],
        );
        // With --nocapture, only the list has it.
        check(
            "cargo, nocapture",
            "test x ... thread 'x' panicked at a.rs:1:1:\nFAILED\n\nfailures:\n\nfailures:\n    x\n\n",
            &[(7, "x")],
        );
        check(
            "nextest",
            "        PASS [   0.005s] demo a\n        FAIL [   0.005s] (2/3) demo b::c\n\n\
             test b::c ... FAILED\n\n────\n     Summary [ 0.1s] 2 tests run\n        \
             FAIL [   0.005s] (2/3) demo b::c\n",
            &[(2, "demo b::c")],
        );
        check(
            "pytest",
            "a/test_a.py::test_x FAILED   [ 50%]\na/test_b.py::test_x FAILED   [100%]\n\
             ____________ test_x ____________\nE   assert 1\n____________ test_x ____________\n\
             _______ TestA.test_y[a b] _______\n_____ ERROR at setup of test_db _____\n\
             _ _ _ _ _ _ _ _ _\n=== short test summary info ===\n\
             FAILED a/test_a.py::test_x - assert 1\nFAILED a/test_b.py::test_x - assert 1\n\
             FAILED a/test_a.py::TestA::test_y[a b]\nERROR a/test_a.py::test_db - E: x\n",
            &[
                (3, "a/test_a.py::test_x"),
                (5, "a/test_b.py::test_x"),
                (6, "a/test_a.py::TestA::test_y[a b]"),
                (7, "a/test_a.py::test_db"),
            ],
        );
        check(
            "mocha",
            "  sum\n    ✔ adds\n    1) fails\n\n  1 passing (7ms)\n  1 failing\n\n  1) sum\n       \
             of two\n         fails:\n\n      AssertionError: x\n",
            &[(8, "sum > of two > fails")],
        );
        check(
            "node",
            "▶ sum\n  ✖ adds (3.1ms)\n  ✔ other (0.1ms)\n✖ sum (4ms)\n✖ failing tests:\n\n\
             ✖ adds (3.1ms)\n  AssertionError\n",
            &[(4, "sum"), (7, "adds")],
        );
        check(
            "rspec",
            "Failures:\n\n  1) Foo does bar\n     Failure/Error: expect(1).to eq 2\n\n\
             Failed examples:\n\nrspec ./spec/a.rb:3 # Foo does bar\n",
            &[(3, "Foo does bar")],
        );
    }

    #[test]
    fn the_forms_of_common_runners_are_known() {
        for (name, log, expected) in [
            (
                "gradle",
                "> Task :test FAILED\n\nCalcTest > adds() FAILED\n    java.lang.Error at A.java:1\n\
                 CalcTest > adds(int) > [2] 1, 2 FAILED\nCalcTest > other() PASSED\n",
                &[
                    (3, "CalcTest > adds()"),
                    (5, "CalcTest > adds(int) > [2] 1, 2"),
                ][..],
            ),
            (
                "maven",
                "[ERROR] Tests run: 2, Failures: 1 -- Time elapsed: 0.1 s <<< FAILURE! -- in a.B\n\
                 [ERROR] a.B.adds -- Time elapsed: 0.01 s <<< FAILURE!\n\
                 [ERROR] subs(a.B)  Time elapsed: 0.01 s  <<< ERROR!\n",
                &[(2, "a.B.adds"), (3, "subs(a.B)")],
            ),
            (
                "modules of maven, and a test that runs again",
                "[INFO] --- surefire:3.5.2:test (default-test) @ x ---\n\
                 [ERROR] a.B.adds -- Time elapsed: 0.01 s <<< FAILURE!\n\
                 [ERROR] a.B.adds -- Time elapsed: 0.01 s <<< FAILURE!\n\
                 [INFO] --- surefire:3.5.2:test (default-test) @ y ---\n\
                 [ERROR] a.B.adds -- Time elapsed: 0.01 s <<< FAILURE!\n",
                &[(2, "a.B.adds"), (5, "a.B.adds")],
            ),
            (
                "go",
                "=== RUN   TestA\n--- FAIL: TestA (0.00s)\n    --- FAIL: TestA/one (0.00s)\n\
                 FAIL\texample.com/b [build failed]\nFAIL\texample.com/a\t0.1s\n",
                &[
                    (2, "TestA"),
                    (3, "TestA/one"),
                    (4, "example.com/b [build failed]"),
                ],
            ),
            (
                "jest",
                "FAIL src/b.test.js\n  ● Test suite failed to run\n\nFAIL src/a.test.js\n  \
                 ✕ adds (3 ms)\n  ● Console\n  ● sum › adds\n\nSummary of all failing tests\n  \
                 ● sum › adds\n\nTests:       1 failed, 1 total\n",
                &[
                    (2, "src/b.test.js: Test suite failed to run"),
                    (7, "sum › adds"),
                ],
            ),
            (
                "vitest",
                " ❯ a.test.js (2 tests | 1 failed)\n   × adds 3ms\n FAIL  a.test.js > sum > adds\n\
                 FAIL  b.test.js [ b.test.js ]\n",
                &[(3, "a.test.js > sum > adds"), (4, "b.test.js")],
            ),
            (
                "unittest",
                "test_x (a.B.test_x) ... FAIL\n\nFAIL: test_x (a.B.test_x)\n\
                 ERROR: timeout (60s)\n",
                &[(3, "test_x (a.B.test_x)")],
            ),
            (
                "playwright",
                "  1) [chromium] › a.spec.ts:3:1 › opens ─────\n\n    Error: x\n\n  1 failed\n",
                &[(1, "[chromium] › a.spec.ts:3:1 › opens")],
            ),
            (
                "phpunit",
                "There was 1 failure:\n\n1) Tests\\ATest::testB\nFailed asserting\n",
                &[(3, "Tests\\ATest::testB")],
            ),
            (
                "minitest",
                "  1) Failure:\nATest#test_b [a.rb:3]:\nno\n\n2 runs, 2 assertions, 1 failures\n",
                &[(1, "ATest#test_b [a.rb:3]")],
            ),
            (
                "xctest",
                "Test Case '-[A testB]' started.\nTest Case '-[A testB]' failed (0.001 seconds).\n",
                &[(2, "-[A testB]")],
            ),
            (
                "swift",
                "✘ Test adds() recorded an issue at A.swift:1:1: x\n\
                 ✘ Test adds() failed after 0.001 seconds with 1 issue.\n\
                 ✘ Test run with 2 tests failed after 0.002 seconds with 1 issue.\n",
                &[(1, "adds()")],
            ),
            (
                "tap",
                "    not ok 1 - adds\n    ok 2 - subs\nnot ok 1 - sum\nnot ok 3 - x # TODO later\n",
                &[(1, "adds"), (3, "sum")],
            ),
            (
                "dotnet",
                "  Failed Ns.ATests.Adds [12 ms]\n  Error Message:\n",
                &[(1, "Ns.ATests.Adds")],
            ),
            (
                "gtest",
                "[ RUN      ] A.B\n[  FAILED  ] A.B (0 ms)\n[  FAILED  ] 1 test, listed below:\n\
                 [  FAILED  ] A.B\n",
                &[(2, "A.B")],
            ),
            (
                "actions",
                "2026-12-24T10:00:00.1234567Z test x ... FAILED\n",
                &[(1, "x")],
            ),
        ] {
            check(name, log, expected);
        }
    }

    #[test]
    fn what_only_looks_like_a_name_is_none() {
        for log in [
            "● nginx.service - a server\n",
            "  1) install it\n  2) run it\n",
            "✖ 45 problems (30 errors, 15 warnings)\n",
            "    main\n    other\n",
            "Compiling\n> Task :app:test FAILED\nBUILD FAILED in 3s\n",
            "error[E0308]: mismatched types\n",
        ] {
            assert_eq!(found(log), [], "{log}");
        }
    }
}
