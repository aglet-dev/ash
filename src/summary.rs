//! Lines that say that something has failed, but not what: counts of tests and
//! errors, and what a tool prints because another one has failed.
//!
//! None of them is a failure of its own. They are only told apart by their whole
//! form, since a line that is taken for one of them by mistake counts no longer.

use std::sync::LazyLock;

use regex::Regex;

/// What a line says about other lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Summary {
    /// How many have failed, or which part of a build.
    Result,
    /// Nothing that anybody has to see, such as the title of a list, or how long
    /// it took.
    Nothing,
}

/// `None` for every other line.
pub fn of(line: &str) -> Option<Summary> {
    let line = line.trim();
    if RESULT.is_match(line) {
        return Some(Summary::Result);
    }
    NOTHING.is_match(line).then_some(Summary::Nothing)
}

fn whole_line(forms: &[&str]) -> Regex {
    Regex::new(&format!("^(?:{})$", forms.join("|"))).expect("the forms are valid")
}

/// Zero failures are no result here, but nothing.
static RESULT: LazyLock<Regex> = LazyLock::new(|| {
    whole_line(&[
        // cargo and rustc
        r"test result: FAILED\. .*",
        r"error: test failed, to rerun pass .*",
        r"error: (?:\d+ targets? failed:|test run failed|doctest failed.*)",
        r"error: could not compile `.*` .*due to (?:\d+|one|two|three|four|five|six|seven|eight|nine|ten)? ?previous errors?.*",
        r"error: aborting due to .*previous errors?.*",
        r"Summary \[ *[\d.]+s\] .*\b[1-9]\d* (?:failed|timed out).*",
        // pytest, also with -q, and unittest
        r"(?:=+ )?(?:\d+ [a-z]+, )*[1-9]\d* (?:failed|errors?)(?:, \d+ [a-z]+)* in [\d.]+s(?: \([\d:]+\))?(?: =+)?",
        r"FAILED \((?:[a-z ]+=\d+(?:, )?)+\)",
        // Jest and Vitest
        r"(?:Tests|Test Suites|Snapshots): +.*\b[1-9]\d* failed\b.*",
        r"(?:Tests|Test Files|Type Errors|Snapshots|Errors)  +.*\b[1-9]\d* (?:failed|errors?)\b.*",
        r"❯ \S+(?: \|?\S+\|?)? \(\d+ tests?(?: \| \d+ \w+)* \| [1-9]\d* failed.*\).*",
        // Mocha, Playwright, node, Bun, Deno
        r"[1-9]\d* (?:failing|failed|flaky)",
        r"(?:#|ℹ) fail [1-9]\d*",
        r"[1-9]\d* fail",
        r"FAILED \| \d+ passed .*\| [1-9]\d* failed .*",
        // RSpec, Minitest, ExUnit, PHPUnit
        r"(?:\d+ [a-z]+, )*\d+ (?:tests|examples?|runs|assertions|properties), (?:\d+ [a-z]+, )*[1-9]\d* (?:failures?|errors?)(?:, \d+ [a-z ]+)*\.?",
        r"(?:\d+ [a-z]+, )*\d+ (?:tests|examples?|runs|assertions|properties), \d+ failures?, [1-9]\d* errors?(?:, \d+ [a-z ]+)*\.?",
        r"Tests: \d+, Assertions: \d+.*\b(?:Failures|Errors): [1-9].*",
        // Gradle and Maven
        r"\d+ tests? completed, [1-9]\d* failed.*",
        r"BUILD FAILED\b.*",
        r"FAILURE: Build completed with \d+ failures\.",
        r"> Task \S+ FAILED",
        r"\[(?:ERROR|WARNING)\] Tests run: \d+, (?:Failures: [1-9]|Failures: 0, Errors: [1-9]).*",
        r"\[(?:INFO|ERROR)\] BUILD FAILURE",
        r"\[(?:INFO|ERROR)\] .* \.* ?FAILURE \[ *[\d.:]+ (?:s|min|h)\]",
        r"\[ERROR\] Failed to execute goal .*: (?:There (?:are|were) test failures\.?|Compilation failure:?)(?: -> \[Help \d+\])?",
        // .NET, Xcode, GoogleTest, CTest
        r"Failed! +- Failed: .*",
        r"Failed: +[1-9]\d*",
        r"Executed \d+ tests?, with .*\b[1-9]\d* failures? .*",
        r"\*\* (?:TEST|BUILD) FAILED \*\*",
        r"\S+\s+Test run with \d+ tests?.* failed after .*",
        r"\[  FAILED  \] [1-9]\d* tests?, listed below:",
        r"[1-9]\d* FAILED TESTS?",
        r"\d+% tests passed, [1-9]\d* tests? failed out of \d+",
        // Compilers and linters
        r"Found [1-9]\d* errors?\b.*",
        r"[✖✕×] [1-9]\d* problems? \(.*\)",
        r"(?:\d+ warnings? and )?[1-9]\d* errors?(?: generated\.)?",
        // Whatever says no more than a number
        r"(?i)(?:error: )?[1-9]\d* (?:tests?|test cases?|test files?|test suites?|specs?|suites?|checks?)(?: (?:has|have))? failed[.!]?",
        r"(?i)(?:error: )?[1-9]\d* (?:of|out of) \d+ (?:tests?|specs?|suites?|checks?)(?: (?:has|have))? failed[.!]?",
        // What has started the tool
        r"\S*make(?:\[\d+\])?: \*\*\* \[.*\] Error \d+(?: \(ignored\))?",
        r"npm (?:ERR!|error) (?:Test failed\. .*|code ELIFECYCLE|errno \d+|.*Exit status \d+)",
        r"npm (?:ERR!|error) Lifecycle script `.*` failed with error:",
        r"(?:\[?ELIFECYCLE\]?|ERR_PNPM_\w+) .*(?:Command|Test) failed.*",
        r"error Command failed with exit code \d+\.",
        r#"error: script "[^"]*" exited with code \d+"#,
    ])
});

static NOTHING: LazyLock<Regex> = LazyLock::new(|| {
    whole_line(&[
        r"={3,} (?:FAILURES|ERRORS|short test summary info) ={3,}",
        r"FAIL|FAILED|ERRORS?|FAILURES!|(?:failures|Failures|Failed tests|✖ failing tests):",
        r"There (?:was|were) \d+ (?:failure|error)s?:",
        r"exit status \d+",
        r"test result: ok\. .*",
        // Tests that have passed. Others are borders already.
        r"\S+\.py::.+ (?:PASSED|SKIPPED(?: \(.*\))?|XFAIL(?: \(.*\))?|XPASS)(?: +\[ *\d+%\])?",
        r"\[gw\d+\] \[ *\d+%\] (?:PASSED|SKIPPED|XFAIL|XPASS) .*",
        r"\S+ \([\w.]+\) \.\.\. (?:ok|skipped\b.*)",
        r"[^\s>].* > .+ (?:PASSED|SKIPPED)",
        // How far pytest is
        r"(?:\S+\.py )?[.FEsxX]+ +\[ *\d+%\]",
        // node
        r"(?:#|ℹ) (?:tests|suites|pass|fail|cancelled|skipped|todo) \d+",
        r"(?:#|ℹ) duration_ms [\d.]+",
        r"\d+\.\.\d+",
        // Minitest, Bun, Jest and Vitest
        r"\S+#\S+ = [\d.]+ s = [.S]",
        r"Finished in [\d.]+s?, .*",
        r"\d+ (?:pass|skip|todo|expect\(\) calls)",
        r"Snapshots: +0 total",
        r"Time: +[\d.]+ m?s(?:, estimated [\d.]+ m?s)?",
        r"Ran all test suites\b.*",
        r"⎯+ Failed (?:Tests|Suites) \d+ ⎯+",
        r"⎯+(?:\[\d+/\d+\]⎯+)?",
        r"Start at +\d\d:\d\d:\d\d",
        // Gradle and Maven
        r"FAILURE: Build failed with an exception\.",
        r"\d+: Task failed with an exception\.",
        r"\d+ actionable tasks?: .*",
        r"\[ERROR\]",
        r"\[ERROR\] (?:Failures|Errors): *",
        r"\[ERROR\] (?:-> )?\[Help \d+\].*",
        r"\[ERROR\] See .*(?:for the individual test results|\[date\]\.dumpstream)\.",
        r"\[ERROR\] (?:Please refer to|To see the full stack trace|Re-run Maven|For more information about|After correcting the problems).*",
        r"\[ERROR\] +mvn <args> .*",
        r"\[(?:INFO|ERROR)\] (?:Total time|Finished at): .*",
        r"\[(?:INFO|ERROR)\] -+",
        // cargo
        r"For more information about an error, try .*",
        r"Some errors have detailed explanations: .*",
    ])
});

/// Whether a test runner has counted its tests in this line, whatever has come of
/// them.
pub fn is_of_tests(line: &str) -> bool {
    OF_TESTS.is_match(line)
}

static OF_TESTS: LazyLock<Regex> = LazyLock::new(|| {
    let forms = [
        // cargo, nextest, pytest and unittest
        r"test result: (?:ok|FAILED)\. \d+ passed; .*",
        r" *Summary \[ *[\d.]+s\] +\d+ tests? run: .*",
        r"(?:=+ )?(?:\d+ [a-z]+, )*\d+ (?:passed|failed|errors?)(?:, \d+ [a-z]+)* in [\d.]+s(?: \([\d:]+\))?(?: =+)?",
        r"Ran \d+ tests? in [\d.]+s",
        // Go
        r"(?:ok  |FAIL)\t\S+\t.*",
        r"--- (?:PASS|FAIL): \S+ \([\d.]+s\)",
        // Jest, Vitest, Mocha, node, Deno and Bun
        r" *Tests:? +(?:.*\b)?\d+ (?:passed|failed)\b.*",
        r" *\d+ (?:passing|failing)(?: \(.*\))?",
        r"(?:#|ℹ) (?:pass|fail) \d+",
        r"(?:ok|FAILED) \| \d+ passed .*",
        r"Ran \d+ tests? across \d+ files?\..*",
        // RSpec, Minitest, ExUnit and PHPUnit
        r"(?:\d+ [a-z]+, )*\d+ (?:tests|examples?|runs), (?:\d+ [a-z]+, )*\d+ (?:failures?|errors?)\b.*",
        r"OK \(\d+ tests?, .*\)",
        r"Tests: \d+, Assertions: \d+.*",
        // Gradle, Maven, .NET, Xcode, Swift, GoogleTest and CTest
        r"\d+ tests? completed, \d+ failed.*",
        r"(?:\[\w+\] )?Tests run: \d+, Failures: \d+.*",
        r"(?:Passed|Failed)! +- Failed: .*",
        r"\s*Executed \d+ tests?, with .*",
        r"\S+\s+Test run with \d+ tests?.* (?:passed|failed) after .*",
        r"\[==========\] \d+ tests? from .* ran\..*",
        r"\d+% tests passed, \d+ tests? failed out of \d+",
    ];
    whole_line(&forms)
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runner_counts_its_tests() {
        for line in [
            "test result: ok. 12 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
            "     Summary [   0.012s] 3 tests run: 3 passed, 0 skipped",
            "============================== 151 passed in 0.10s ==============================",
            "1 failed, 151 passed in 0.06s",
            "Ran 3 tests in 0.001s",
            "ok  \texample.com/a\t0.012s",
            "Tests:       151 passed, 151 total",
            "      Tests  1 failed | 151 passed (152)",
            "  3 passing (12ms)",
            "# pass 3",
            "Ran 3 tests across 1 file. [12.00ms]",
            "3 examples, 0 failures",
            "OK (3 tests, 3 assertions)",
            "[INFO] Tests run: 4, Failures: 0, Errors: 0, Skipped: 0",
            "[==========] 3 tests from 1 test suite ran. (0 ms total)",
        ] {
            assert!(is_of_tests(line), "{line}");
        }
        for line in [
            "",
            "done",
            "3 files uploaded",
            "ok",
            "error: failed",
            "tests: none",
        ] {
            assert!(!is_of_tests(line), "{line}");
        }
    }

    /// All of these were printed by the tools, apart from their numbers.
    #[test]
    fn what_only_counts_is_told_apart() {
        for line in [
            "test result: FAILED. 150 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
            "error: test failed, to rerun pass `--lib`",
            "error: could not compile `bad` (bin \"bad\") due to 2 previous errors",
            "error: could not compile `a` (lib) due to 1 previous error; 2 warnings emitted",
            "     Summary [   0.012s] 3 tests run: 2 passed, 1 failed, 0 skipped",
            "======================== 1 failed, 151 passed in 0.10s =========================",
            "=========== 2 failed, 1 passed, 3 warnings, 1 error in 62.10s (0:01:02) ===========",
            "1 failed, 151 passed in 0.06s",
            "FAILED (failures=1)",
            "FAILED (failures=1, errors=2, skipped=1)",
            "Test Suites: 1 failed, 1 total",
            "Tests:       1 failed, 151 passed, 152 total",
            " Test Files  1 failed (1)",
            "      Tests  1 failed | 151 passed (152)",
            " ❯ a.test.js (152 tests | 1 failed) 13ms",
            "  1 failing",
            "# fail 1",
            "ℹ fail 1",
            "152 tests completed, 1 failed",
            "BUILD FAILED in 858ms",
            "> Task :app:test FAILED",
            "[ERROR] Tests run: 4, Failures: 4, Errors: 0, Skipped: 0",
            "[ERROR] Tests run: 4, Failures: 0, Errors: 1, Skipped: 0, Time elapsed: 0.006 s <<< FAILURE! -- in a.B",
            "[INFO] BUILD FAILURE",
            "[INFO] x .................................................. FAILURE [  4.731 s]",
            // Of a later version
            "[ERROR] BUILD FAILURE",
            "[ERROR] x .................................................. FAILURE [  0.785 s]",
            "[ERROR] Failed to execute goal org.apache.maven.plugins:maven-surefire-plugin:3.5.2:test (default-test) on project x: There are test failures.",
            "3 examples, 1 failure",
            "3 runs, 3 assertions, 1 failures, 0 errors, 0 skips",
            "3 runs, 3 assertions, 0 failures, 1 errors, 0 skips",
            "Tests: 3, Assertions: 3, Failures: 1.",
            "Found 2 errors in the same file, starting at: a.ts:1",
            "✖ 3 problems (2 errors, 1 warning)",
            "2 errors generated.",
            "make: *** [Makefile:3: t] Error 1",
            "error: 2 tests failed",
            "error: script \"test\" exited with code 1",
        ] {
            assert_eq!(of(line), Some(Summary::Result), "{line}");
        }
    }

    #[test]
    fn what_says_nothing_is_told_apart() {
        for line in [
            "failures:",
            "=================================== FAILURES ===================================",
            "=========================== short test summary info ============================",
            "FAIL",
            "a/test_t.py::test_b[x y] PASSED                                       [ 99%]",
            "......F.                                                                 [100%]",
            "test_b (ut.T.test_b) ... ok",
            "CalcTest > b PASSED",
            "1..152",
            "# tests 152",
            "# fail 0",
            "T#test_b = 0.00 s = .",
            "Finished in 0.005409s, 28099.6814 runs/s, 184.8663 assertions/s.",
            " 151 pass",
            "⎯⎯⎯⎯⎯⎯⎯ Failed Tests 1 ⎯⎯⎯⎯⎯⎯⎯",
            "⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯[1/1]⎯",
            "   Start at  07:11:18",
            "Time:        0.236 s, estimated 1 s",
            "FAILURE: Build failed with an exception.",
            "[ERROR] ",
            "[ERROR] Failures: ",
            "[INFO] ------------------------------------------------------------------------",
            "[ERROR] -> [Help 1]",
            "[ERROR] See /tmp/x/target/surefire-reports for the individual test results.",
            "[ERROR]   mvn <args> -rf :x",
        ] {
            assert_eq!(of(line), Some(Summary::Nothing), "{line}");
        }
    }

    /// Whatever says what has failed, or may say it.
    #[test]
    fn failures_are_no_summary() {
        for line in [
            "",
            "test a ... FAILED",
            "FAILED tests/t.py::test_b - assert 1 == 2",
            "FAIL src/b.test.js > adds",
            "FAIL ./j.spec.js",
            "FAIL\tdemo/b\t0.004s",
            "FAIL\tdemo [build failed]",
            "--- FAIL: TestB (0.00s)",
            "error: could not compile `a` (lib)",
            "error: linking with `cc` failed: exit status: 1",
            "error[E0308]: mismatched types",
            "AssertionError: expected 1 failed to be 2 failed",
            "E       assert '1 failed' == '2 failed'",
            "make: *** No rule to make target 'x'.  Stop.",
            "* What went wrong:",
            "[ERROR] Failed to execute goal a:b:1:run (default) on project x: Command failed. -> [Help 1]",
            "[ERROR]   HostTest.amount:7 expected: <3> but was: <4>",
            "npm error code E404",
            "npm error Missing script: \"tset\"",
            "2 errors in a.c:3",
            "error: 3 files need formatting",
            "check 3 failed",
            "database has failed",
            "test_c (ut.T.test_c) ... FAIL",
            "⎯⎯⎯⎯⎯⎯ Unhandled Errors ⎯⎯⎯⎯⎯⎯",
        ] {
            assert_eq!(of(line), None, "{line}");
        }
    }
}
