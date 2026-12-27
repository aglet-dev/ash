//! What a test runner prints around tests that have passed. If all have, one line
//! can stand for it.
//!
//! This only knows whole lines whose form leaves no doubt. Every other line stays,
//! such as a warning, a test that was ignored, or what a test has printed.

use std::sync::LazyLock;

use regex::Regex;

use crate::condense::Item;
use crate::failures::Finder;
use crate::fold::plural;
use crate::summary::{self, Summary};
use crate::voice::name;

/// What these lines have counted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// The first and the last line that it stands for.
    lines: (usize, usize),
    /// Lines of tests that have passed.
    passed: usize,
    /// Results of `cargo test`, one for each program with tests, added up.
    results: usize,
    counts: [usize; 4],
    /// Packages of Go.
    packages: usize,
}

/// `test result: ok. 12 passed; 0 failed; 1 ignored; 0 measured; 3 filtered out; ...`
static RESULT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^test result: ok\. (\d+) passed; 0 failed(?:; (\d+) ignored)?(?:; (\d+) measured)?(?:; (\d+) filtered out)?(?:; finished in [\d.]+s)?$",
    )
});
/// What the numbers in it are called.
const COUNTED: [&str; 4] = ["passed", "ignored", "measured", "filtered out"];

/// `ok  example.com/a  0.012s`, with tabs between them.
static PACKAGE: LazyLock<Regex> = LazyLock::new(|| regex(r"^ok  \t\S+\t(?:[\d.]+s|\(cached\))$"));

static AROUND: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        // cargo
        r"^     Running (?:unittests |tests/|benches/|examples/)?\S+ \(\S+\)$|^   Doc-tests \S+$",
        r"|^running \d+ tests?$",
        // Go
        r"|^\?   \t\S+\t\[no test files\]$|^PASS$",
        // Jest, and how far pytest is
        r"|^PASS \S+(?: \([\d.]+ m?s\))?$|^(?:\S+\.py )?\.+ +\[ *\d+%\]$",
        // Maven, for each class
        r"|^\[INFO\] Running [\w.$]+$",
        r"|^\[INFO\] Tests run: \d+, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: .* in \S+$",
    ))
});

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

/// A script may have swallowed it.
fn has_failure(lines: &[String]) -> bool {
    let mut finder = Finder::default();
    for (index, line) in lines.iter().enumerate() {
        finder.take(index, line);
    }
    let is_result = |line: &String| summary::of(line) == Some(Summary::Result);
    !finder.finish().is_empty() || lines.iter().any(is_result)
}

impl Tally {
    /// Finds these lines in the log of a success, and marks their items. `None` if
    /// there are none, or if a test has failed all the same.
    pub fn take(lines: &[String], items: &mut [Item]) -> Option<Self> {
        let is_about = |item: &Item| {
            let line = &lines[item.first];
            item.is_about_passed || PACKAGE.is_match(line) || AROUND.is_match(line)
        };
        if !items.iter().any(is_about) || has_failure(lines) {
            return None;
        }
        let mut tally = Self::default();
        let is_result = |item: &&Item| RESULT.is_match(&lines[item.first]);
        // The only one says it best.
        let is_only_result = items.iter().filter(is_result).take(2).count() < 2;
        for item in items.iter_mut().filter(|item| item.alike.is_none()) {
            let line = &lines[item.first];
            tally.passed += item.passed;
            if let Some(found) = RESULT.captures(line).filter(|_| !is_only_result) {
                tally.results += 1;
                for (count, found) in tally.counts.iter_mut().zip(found.iter().skip(1)) {
                    *count += found.map_or(0, |found| found.as_str().parse().unwrap_or(0));
                }
                item.is_about_passed = true;
            } else if PACKAGE.is_match(line) {
                tally.packages += 1;
                item.is_about_passed = true;
            } else {
                item.is_about_passed |= AROUND.is_match(line);
            }
        }
        // Empty lines beside them have nothing left to part.
        for backwards in [false, true] {
            let mut is_beside = false;
            let mut mark = |item: &mut Item| match lines[item.first].trim().is_empty() {
                true => item.is_about_passed |= is_beside,
                false => is_beside = item.is_about_passed,
            };
            match backwards {
                false => items.iter_mut().for_each(&mut mark),
                true => items.iter_mut().rev().for_each(&mut mark),
            }
        }
        let mut about = items.iter().filter(|item| item.is_about_passed);
        let first = about.next()?;
        let last = about.next_back().unwrap_or(first);
        tally.lines = (first.first, last.last);
        Some(tally)
    }

    /// `[ash: 437 tests passed in 23 test programs, 2 ignored; lines 3-628 left out]`,
    /// where `first` is the number of the first line of the log.
    pub fn text(&self, first: usize) -> String {
        let mut parts = Vec::new();
        if self.results > 0 {
            let programs = plural(self.results, "test program");
            let mut text = format!("{} passed in {programs}", plural(self.counts[0], "test"));
            for (count, what) in self.counts.iter().zip(COUNTED).skip(1) {
                if *count > 0 {
                    text += &format!(", {count} {what}");
                }
            }
            parts.push(text);
        } else if self.passed > 0 {
            parts.push(format!("{} passed", plural(self.passed, "test")));
        }
        if self.packages > 0 {
            parts.push(format!("{} passed", plural(self.packages, "package")));
        }
        if parts.is_empty() {
            parts.push("tests passed".to_owned());
        }
        let (from, to) = (first + self.lines.0, first + self.lines.1);
        let (ash, parts) = (name(), parts.join(", "));
        format!("[{ash}: {parts}; their output in lines {from}-{to} is left out]\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::condense::condense;

    /// The lines that stay, and the one that stands for the others.
    fn left(log: &str) -> String {
        let lines: Vec<String> = log.lines().map(str::to_owned).collect();
        let mut items = condense(&lines);
        let tally = Tally::take(&lines, &mut items);
        let stays = items.iter().filter(|item| !item.is_about_passed);
        let mut text: String = stays.map(|item| lines[item.first].clone() + "\n").collect();
        text += &tally.map_or(String::new(), |tally| tally.text(1));
        text
    }

    #[test]
    fn one_line_stands_for_tests_that_have_passed() {
        let cargo = "     Running unittests src/lib.rs (target/debug/deps/a-1f)\n\nrunning 5 tests\n\
                     test a ... ok\ntest b ... ok\ntest c ... ignored, slow\ntest d ... ok\n\
                     test e ... ok\n\n\
                     test result: ok. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; \
                     finished in 0.01s\n\n";
        let doc = "   Doc-tests a\n\nrunning 0 tests\n\n\
                   test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 3 filtered out; \
                   finished in 0.00s\n\n";
        for (name, log, expected) in [
            (
                "cargo",
                format!("warning: unused\n --> a.rs:1:1\n\n    Finished in 1s\n{cargo}{doc}"),
                "warning: unused\n --> a.rs:1:1\n\n    Finished in 1s\ntest c ... ignored, slow\n\
                 [ash: 4 tests passed in 2 test programs, 1 ignored, 3 filtered out; their output \
                 in lines 5-21 is left out]\n",
            ),
            // The line of the tool itself says it all.
            (
                "cargo, one program",
                format!("{cargo}done\n"),
                "test c ... ignored, slow\n\
                 test result: ok. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; \
                 finished in 0.01s\n\ndone\n\
                 [ash: 4 tests passed; their output in lines 1-9 is left out]\n",
            ),
            (
                "go",
                "ok  \tx/a\t0.01s\n?   \tx/b\t[no test files]\nok  \tx/c\t(cached)\n\
                 ok  \tx/d\t0.1s\tcoverage: 80.0% of statements\n\
                 ok  \tx/e\t0.1s [no tests to run]\n"
                    .to_owned(),
                "ok  \tx/d\t0.1s\tcoverage: 80.0% of statements\nok  \tx/e\t0.1s [no tests to run]\n\
                 [ash: 2 packages passed; their output in lines 1-3 is left out]\n",
            ),
            (
                "jest",
                "PASS src/a.test.js\nPASS src/b.test.js (5.1 s)\n  ● Console\n\n    console.log\n\n\
                 Tests:       9 passed, 9 total\n"
                    .to_owned(),
                "  ● Console\n\n    console.log\n\nTests:       9 passed, 9 total\n\
                 [ash: tests passed; their output in lines 1-2 is left out]\n",
            ),
            (
                "pytest",
                "collected 9 items\n\ntests/test_a.py ...   [ 33%]\ntests/test_b.py ..s.   [ 77%]\n\
                 ..   [100%]\n\n===== 8 passed, 1 skipped in 0.1s =====\n"
                    .to_owned(),
                "collected 9 items\ntests/test_b.py ..s.   [ 77%]\n\
                 ===== 8 passed, 1 skipped in 0.1s =====\n\
                 [ash: tests passed; their output in lines 2-6 is left out]\n",
            ),
            (
                "maven",
                "[INFO] Running a.B\n\
                 [INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.1 s -- in a.B\n\
                 [INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 0\n[INFO] BUILD SUCCESS\n"
                    .to_owned(),
                "[INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 0\n[INFO] BUILD SUCCESS\n\
                 [ash: tests passed; their output in lines 1-2 is left out]\n",
            ),
        ] {
            assert_eq!(left(&log), expected, "{name}");
        }
    }

    #[test]
    fn a_log_with_a_failure_or_without_tests_stays() {
        for log in [
            "running 1 test\ntest a ... FAILED\n\nrunning 1 test\n",
            "running 1 test\n\ntest result: FAILED. 0 passed; 1 failed\n",
            "PASS a.test.js\nTests:       1 failed, 9 passed, 10 total\n",
            "   Compiling a v0.1.0\n\n    Finished in 1s\n",
            "     Running a script\nok  a 1s\n",
        ] {
            assert_eq!(left(log), log);
        }
    }
}
