//! What is shown when a command fails again, and `ash again`.

mod common;

use std::fmt::Write;
use std::fs;
use std::time::Duration;

use common::{Output, Workspace, all_gone};

/// What `cargo test` prints: five programs with forty tests each. `failing` has
/// the tests that fail, with the value that they get. `seed` changes what is
/// different each time: the order, line numbers, times and numbers of threads.
fn cargo_test(failing: &[(&str, i32)], seed: usize) -> String {
    let mut text = String::new();
    for (index, module) in ["alpha", "beta", "gamma", "delta", "omega"]
        .iter()
        .enumerate()
    {
        let _ = writeln!(
            text,
            "     Running tests/{module}.rs (target/debug/deps/{module}-7f3a)\n\nrunning 40 tests"
        );
        let mut names: Vec<String> = (0..40).map(|n| format!("{module}::reads_{n:02}")).collect();
        names.rotate_left(seed * 7 % 40);
        let value = |name: &String| failing.iter().find(|(other, _)| other == name);
        for name in &names {
            let result = value(name).map_or("ok", |_| "FAILED");
            let _ = writeln!(text, "test {name} ... {result}");
        }
        let failed: Vec<_> = names.iter().filter_map(value).collect();
        if failed.is_empty() {
            let _ = writeln!(
                text,
                "\ntest result: ok. 40 passed; 0 failed; finished in 0.{seed}1s\n"
            );
            continue;
        }
        text += "\nfailures:\n\n";
        for (name, value) in &failed {
            let (thread, line) = (4000 + seed * 10 + index, 20 + seed);
            let _ = writeln!(
                text,
                "---- {name} stdout ----\n\nthread '{name}' ({thread}) panicked at \
                 tests/{module}.rs:{line}:5:\nassertion `left == right` failed\n  left: {value}\n \
                 right: 7\nnote: run with `RUST_BACKTRACE=1` environment variable to display a \
                 backtrace\n"
            );
        }
        text += "\nfailures:\n";
        for (name, _) in &failed {
            let _ = writeln!(text, "    {name}");
        }
        let _ = writeln!(
            text,
            "\ntest result: FAILED. {} passed; {} failed; finished in 0.{seed}2s\n\nerror: test \
             failed, to rerun pass `--test {module}`",
            40 - failed.len(),
            failed.len()
        );
    }
    text
}

const FAIL: &str = "aid cat < log; aid fail 101";

/// Runs a command that prints this text and fails.
fn fail(workspace: &Workspace, options: &[&str], log: &str) -> Output {
    workspace.put("log", log);
    let output = workspace.run(&[&["run"], options, &[FAIL]].concat());
    assert_eq!(output.exit, 101, "{output:?}");
    output
}

const PARTS: [(&str, i32); 3] = [
    ("alpha::reads_03", 1),
    ("beta::reads_08", 2),
    ("omega::reads_33", 3),
];

fn is_report(output: &Output) -> bool {
    output.out.contains("[ash] same command as #")
}

/// Criterion 29: at least half of the characters are saved, and every test that
/// fails has its name in every output.
#[test]
fn a_failure_that_repeats_takes_less_than_half() {
    let workspace = Workspace::new();
    let (mut short, mut full) = (0, 0);
    for round in 1..=5 {
        let failing = if round <= 2 { &PARTS[..] } else { &PARTS[1..] };
        let log = cargo_test(failing, round);
        let whole = fail(&workspace, &["--session", "full", "--full"], &log);
        assert!(!is_report(&whole), "{}", whole.out);
        let output = fail(&workspace, &[], &log);
        for (name, _) in failing {
            assert!(output.out.contains(name), "{round} {name}: {}", output.out);
        }
        if round > 1 {
            assert!(is_report(&output), "{}", output.out);
            short += output.out.chars().count();
            full += whole.out.chars().count();
        }
    }
    assert!(short * 2 <= full, "{short} of {full}");
}

#[test]
fn a_report_says_what_is_new_and_what_is_gone() {
    let workspace = Workspace::new();
    fail(&workspace, &[], &cargo_test(&PARTS, 1));
    let now = [PARTS[1], PARTS[2], ("gamma::reads_11", 5)];
    let output = fail(&workspace, &[], &cargo_test(&now, 2));
    let (head, rest) = output.out.split_once('\n').unwrap();
    assert!(
        head.contains("] #2 /") && head.contains(" exit=101 ("),
        "{head}"
    );
    let lines = cargo_test(&now, 2).lines().count();
    let start = format!(
        "[ash] same command as #1: 1 new, 2 unchanged, 1 not seen this time; {lines} lines\n"
    );
    assert!(rest.starts_with(&start), "{rest}");
    let new = "---- gamma::reads_11 stdout ----\nthread 'gamma::reads_11' (4022) panicked at \
               tests/gamma.rs:22:5:\nassertion `left == right` failed\n  left: 5\n right: 7\n";
    let (new_part, rest) = rest
        .split_once("unchanged since #1, first line of each:\n")
        .unwrap();
    assert!(new_part.contains(new), "{new_part}");
    let (same, gone) = rest
        .split_once("not seen this time (fixed, or not reached):\n")
        .unwrap();
    for (name, _) in &PARTS[1..] {
        assert!(
            same.contains(&format!("  test {name} ... FAILED\n")),
            "{same}"
        );
    }
    assert!(
        gone.contains("  test alpha::reads_03 ... FAILED\n"),
        "{gone}"
    );
    assert!(gone.ends_with("[ash] full log: ash log 2\n"), "{gone}");
    // The log itself is as always.
    let log = workspace.run(&["log", "2"]);
    assert!(
        !is_report(&log) && log.out.contains("  left: 2\n"),
        "{log:?}"
    );
}

/// Criterion 30: another value in an assertion is a new failure.
#[test]
fn a_value_that_has_changed_is_shown() {
    let workspace = Workspace::new();
    fail(&workspace, &[], &cargo_test(&PARTS, 1));
    let now = [PARTS[0], ("beta::reads_08", 9), PARTS[2]];
    let output = fail(&workspace, &[], &cargo_test(&now, 2));
    assert!(output.out.contains(": 1 new, "), "{}", output.out);
    let new = "---- beta::reads_08 stdout ----\nthread 'beta::reads_08' (4021) panicked at \
               tests/beta.rs:22:5:\nassertion `left == right` failed\n  left: 9\n right: 7\n";
    assert!(output.out.contains(new), "{}", output.out);
    assert!(
        output.out.contains(" 0 not seen this time"),
        "{}",
        output.out
    );

    // Also if it stands apart from the line that is recognised as an error
    let passing = "test that passes\n".repeat(60);
    let jest = |value| {
        format!(
            "{passing}  ● adds\n\n    expect(received)\n\n    Expected: 4\n    Received: {value}\n"
        )
    };
    fail(&workspace, &[], &(jest(3) + "error: 1 test failed\n"));
    let output = fail(&workspace, &[], &(jest(5) + "error: 1 test failed\n"));
    assert!(is_report(&output), "{}", output.out);
    assert!(output.out.contains("    Received: 5\n"), "{}", output.out);

    // Even if nothing says that it is an error
    let odd = |value| format!("{passing}got {value} instead of 4\n{passing}error: 1 of 90\n");
    fail(&workspace, &[], &odd(3));
    let output = fail(&workspace, &[], &odd(5));
    let expected = ": 0 new, 1 unchanged, 0 not seen this time; 122 lines\nnew, but not \
                    recognised as an error:\n  got 5 instead of 4\n";
    assert!(output.out.contains(expected), "{}", output.out);
}

/// What the tool has printed for three tests: `b` and `c` have failed, or only
/// `c`. That of Maven is put together from a longer output.
fn printed(tool: &str, failed: u8) -> String {
    let file = format!(
        "{}/tests/logs/{tool}-{failed}.txt",
        env!("CARGO_MANIFEST_DIR")
    );
    // A short output is shown as a whole.
    "one more line that says nothing\n".repeat(80) + &fs::read_to_string(file).unwrap()
}

/// Criterion 73: a test counts once, wherever its name is printed, and what only
/// counts tests is none.
#[test]
fn each_test_counts_once_and_a_summary_does_not() {
    let changes = [
        ("left: 3", "left: 5"),
        ("3 == 4", "5 == 4"),
        ("expected 3 to be", "expected 5 to be"),
        ("Received: 3", "Received: 5"),
        ("got 3 want", "got 5 want"),
        ("3 !== 4", "5 !== 4"),
        ("3 != 4", "5 != 4"),
        ("was: <4>", "was: <5>"),
        ("AssertionError at", "IllegalStateException at"),
    ];
    let tools = [
        ("bun", "1 fail"),
        ("cargo", "test result: FAILED. 2 passed; 1 failed; "),
        ("go", ""),
        ("gradle", "3 tests completed, 1 failed"),
        ("jest", "Tests:       1 failed, 2 passed, 3 total"),
        ("maven", "[ERROR] Tests run: 3, Failures: 1, "),
        ("mocha", "1 failing"),
        ("node", "# fail 1"),
        ("pytest", " 1 failed, 2 passed in "),
        ("pytestq", "1 failed, 2 passed in "),
        ("spec", "ℹ fail 1"),
        ("unittest", "FAILED (failures=1)"),
        ("vitest", "Tests  1 failed | 2 passed (3)"),
    ];
    let compared = |tool: &str, summary: &str| {
        let workspace = Workspace::new();
        let (two, one) = (printed(tool, 2), printed(tool, 1));
        let run = |log: &str, expected: &str| {
            let out = fail(&workspace, &[], log).out;
            assert!(out.contains(expected), "{tool}, {expected}: {out}");
            out
        };
        run(&two, " exit=101 ");
        let out = run(&one, ": 0 new, 1 unchanged, 1 not seen this time; ");
        assert!(!out.contains("new, but not recognised"), "{tool}: {out}");
        if !summary.is_empty() {
            let (_, changed) = out.split_once("summary, which has changed:\n").unwrap();
            assert!(changed.contains(summary), "{tool}: {out}");
        }
        run(&two, ": 1 new, 1 unchanged, 0 not seen this time; ");
        let out = run(&two, ": 0 new, 2 unchanged, 0 not seen this time; ");
        assert!(!out.contains("has changed"), "{tool}: {out}");
        run(&one, ": 0 new, 1 unchanged, 1 not seen this time; ");
        let mut other = one.clone();
        for (from, to) in changes {
            other = other.replace(from, to);
        }
        assert_ne!(other, one, "{tool}");
        let out = run(&other, ": 1 new, 0 unchanged, 0 not seen this time; ");
        let (_, new) = out.split_once("\nnew:\n").unwrap();
        assert!(
            changes.iter().any(|(_, to)| new.contains(to)),
            "{tool}: {out}"
        );
    };
    // Some versions of Maven have another word before them.
    let maven = printed("maven", 1).replace("[INFO] BUILD", "[ERROR] BUILD");
    assert!(maven.contains("[ERROR] BUILD FAILURE"));
    let workspace = Workspace::new();
    let modules = |time| format!("[ERROR] x ....... FAILURE [  0.{time} s]\n{maven}");
    fail(&workspace, &[], &modules(785));
    let out = fail(&workspace, &[], &modules(1)).out;
    assert!(out.contains(": 0 new, 1 unchanged, 0 not seen"), "{out}");
    std::thread::scope(|scope| {
        for (tool, summary) in tools {
            scope.spawn(move || compared(tool, summary));
        }
    });
}

/// Criterion 73: what is taken for no failure is still shown.
#[test]
fn a_failure_that_only_a_summary_tells_is_not_lost() {
    let workspace = Workspace::new();
    let passing = "one more line that says nothing\n".repeat(80);
    let run = |log: &str| fail(&workspace, &[], &(passing.clone() + log)).out;
    // With nothing but a count, there is nothing to compare.
    run("2 tests failed\n");
    let out = run("1 test failed\n");
    assert!(!out.contains("same command as"), "{out}");
    assert!(out.contains("1 test failed\n"), "{out}");

    // One in a form that nobody knows, next to one that is known
    let known = "error: the first one\n\n";
    run(&(known.to_owned() + "Tests:       1 failed, 1 total\n"));
    let out = run(&format!(
        "(!) second one\n{known}Tests:       2 failed, 2 total\n"
    ));
    for text in [
        ": 0 new, 1 unchanged, 0 not seen",
        "summary, which has changed:\n  Tests:       2 failed, 2 total\n",
        "new, but not recognised as an error:\n  (!) second one\n",
    ] {
        assert!(out.contains(text), "{text}: {out}");
    }
    // The count alone says so as well.
    let out = run(&(known.to_owned() + "Tests:       3 failed, 3 total\n"));
    assert!(out.contains("  Tests:       3 failed, 3 total\n"), "{out}");
    let out = run(&(known.to_owned() + "Tests:       3 failed, 3 total\n"));
    assert!(
        out.contains("summary, as in #5:\n  Tests:       3 failed, 3 total\n"),
        "{out}"
    );

    // A package of Go, a file of Jest and a task of Gradle can fail without the
    // name of a test.
    let go = "--- FAIL: TestA (0.00s)\n    a_test.go:3: no\nFAIL\nFAIL\tdemo/a\t0.01s\n";
    run(go);
    let out = run(&(go.to_owned() + "exit status 3\nFAIL\tdemo/b\t0.01s\n"));
    assert!(out.contains(": 1 new, 1 unchanged, "), "{out}");
    assert!(out.contains("new:\nFAIL\tdemo/b\t0.01s\n"), "{out}");
    let jest = "FAIL ./a.js\n  \u{25cf} adds\n\n    no\n\n";
    run(jest);
    let out = run(&(jest.to_owned() + "FAIL ./b.js\n\nTests: 1 failed, 1 total\n"));
    assert!(out.contains(": 1 new, 1 unchanged, "), "{out}");
    assert!(out.contains("new:\nFAIL ./b.js\n"), "{out}");
    let wrong = "* What went wrong:\nExecution failed for task ':lint'.\n> ";
    let start = format!("{known}> Task :lint FAILED\n\n{wrong}");
    run(&(start.clone() + "3 files are not formatted\n"));
    let out = run(&(start + "4 files are not formatted\n"));
    assert!(out.contains(": 1 new, 1 unchanged, "), "{out}");
    assert!(out.contains("> 4 files are not formatted\n"), "{out}");
}

/// Gradle 9 prints the errors of the compiler twice.
#[test]
fn an_error_of_the_compiler_counts_once() {
    let workspace = Workspace::new();
    let error =
        "/w/Calc.java:1: error: incompatible types\npublic class Calc { }\n             ^\n";
    let gradle = |error: &str| {
        let indented: String = error.lines().map(|line| format!("  {line}\n")).collect();
        let task = "> Task :compileJava UP-TO-DATE\n".repeat(80);
        format!(
            "{task}> Task :compileJava FAILED\n{error}1 error\n\nFAILURE: Build failed with an \
             exception.\n\n* What went wrong:\nExecution failed for task ':compileJava' (registered \
             by plugin class 'x').\n> Compilation failed; see the compiler output below.\n{indented}  \
             1 error\n\n* Try:\n> Check your code and dependencies to fix the compilation \
             error(s)\n\nBUILD FAILED in 735ms\n1 actionable task: 1 executed\n"
        )
    };
    fail(&workspace, &[], &gradle(error));
    let out = fail(&workspace, &[], &gradle(error)).out;
    assert!(out.contains(": 0 new, 1 unchanged, 0 not seen"), "{out}");
    let other = error.replace("types", "values");
    let out = fail(&workspace, &[], &gradle(&other)).out;
    assert!(out.contains(": 1 new, 0 unchanged, 1 not seen"), "{out}");
}

/// What a test of Go has said is no failure if the test has passed.
#[test]
fn only_tests_of_go_that_have_failed_count() {
    let workspace = Workspace::new();
    let passing = "=== RUN   TestX\n    a_test.go:3: tries\n--- PASS: TestX (0.00s)\n".repeat(40);
    let failing = "=== RUN   TestA\n    a_test.go:7: no\n    a_test.go:8: nor this\n--- FAIL: \
                   TestA (0.00s)\nFAIL\nFAIL\tdemo\t0.00s\n";
    fail(&workspace, &[], &(passing.clone() + failing));
    let out = fail(&workspace, &[], &(passing + failing)).out;
    assert!(out.contains(": 0 new, 1 unchanged, 0 not seen"), "{out}");
}

/// Each test counts for itself, also if only its name differs.
#[test]
fn failures_of_gradle_are_told_apart() {
    let workspace = Workspace::new();
    let gradle = |tests: &[u32]| {
        let mut text = "> Task :compileJava UP-TO-DATE\n".repeat(60) + "> Task :test FAILED\n\n";
        for n in tests {
            text += &format!(
                "CalcTest > adds{n}() FAILED\n    java.lang.AssertionError at CalcTest.java:{n}\n\n"
            );
        }
        text + "30 tests completed, 3 failed\n\nBUILD FAILED in 3s\n"
    };
    fail(&workspace, &[], &gradle(&[1, 2, 3]));
    let output = fail(&workspace, &[], &gradle(&[2, 3, 4]));
    assert!(is_report(&output), "{}", output.out);
    let new =
        "new:\n  CalcTest > adds4() FAILED\n    java.lang.AssertionError at CalcTest.java:4\n";
    let new = new.replace("\n  CalcTest", "\nCalcTest");
    assert!(output.out.contains(&new), "{}", output.out);
    for line in [
        "  CalcTest > adds2() FAILED\n",
        "  CalcTest > adds3() FAILED\n",
    ] {
        let (_, unchanged) = output.out.split_once("unchanged since #1").unwrap();
        assert!(unchanged.contains(line), "{}", output.out);
    }
    let gone = "(fixed, or not reached):\n  CalcTest > adds1() FAILED\n";
    assert!(output.out.contains(gone), "{}", output.out);
}

/// Criterion 30: lines, times and the order do not matter.
#[test]
fn what_differs_each_time_is_no_change() {
    let workspace = Workspace::new();
    fail(&workspace, &[], &cargo_test(&PARTS, 1));
    for seed in 2..5 {
        let output = fail(&workspace, &[], &cargo_test(&PARTS, seed));
        let expected = format!(
            "same command as #{}: 0 new, 3 unchanged, 0 not seen",
            seed - 1
        );
        assert!(output.out.contains(&expected), "{}", output.out);
        assert!(!output.out.contains("\nnew:\n"), "{}", output.out);
    }
}

/// Criterion 30: nobody knows whether those that are missing are fixed.
#[test]
fn a_build_that_breaks_off_does_not_look_like_a_fix() {
    let workspace = Workspace::new();
    fail(&workspace, &[], &cargo_test(&PARTS, 1));
    let building = "   Compiling something v1.0.0\n".repeat(200);
    let error = "error[E0308]: mismatched types\n  --> src/a.rs:3:5\n";
    let output = fail(&workspace, &[], &(building + error));
    assert!(
        output
            .out
            .contains("1 new, 0 unchanged, 3 not seen this time"),
        "{}",
        output.out
    );
    assert!(output.out.contains(error), "{}", output.out);
    assert!(
        output
            .out
            .contains("not seen this time (fixed, or not reached):\n"),
        "{}",
        output.out
    );
}

/// Criterion 30, and the other cases in which there is nothing to compare with.
#[test]
fn only_a_failure_is_compared_with_a_failure() {
    let workspace = Workspace::new();
    let log = cargo_test(&PARTS, 1);
    workspace.put("log", &log);
    let line = "aid cat < log; aid wait-or-fail stop 101";
    let run = |options: &[&str]| workspace.run(&[&["run"], options, &[line]].concat());

    // The one before has timed out.
    workspace.put("stop", "");
    assert_eq!(run(&["--timeout", "300ms"]).exit, 124);
    fs::remove_file(workspace.path("stop")).unwrap();
    let output = run(&[]);
    assert!(output.exit == 101 && !is_report(&output), "{}", output.out);
    // Now there is one, and then this one times out itself.
    assert!(is_report(&run(&[])));
    workspace.put("stop", "");
    let output = run(&["--timeout", "300ms"]);
    assert!(output.exit == 124 && !is_report(&output), "{}", output.out);
    fs::remove_file(workspace.path("stop")).unwrap();
    assert!(!is_report(&run(&[])));

    // Switched off, or for a program
    for options in [&["--full"][..], &["--json"], &["--raw"]] {
        let output = run(options);
        assert!(
            !is_report(&output) && output.out.contains("left: 2"),
            "{}",
            output.out
        );
    }
    let mut command = workspace.command(&["run", line]);
    command.env("ASH_DIFF", "off");
    assert!(!is_report(&common::finish(command, "")));
    let mut command = workspace.command(&["run", line]);
    command.env("ASH_DIFF", "no");
    let output = common::finish(command, "");
    assert!(
        output.exit == 125 && output.error.contains("ASH_DIFF"),
        "{output:?}"
    );

    // Another directory or another command has a history of its own.
    fs::write(workspace.path("a/log"), &log).unwrap();
    assert!(!is_report(&run(&["-C", "a"])));
    assert!(is_report(&run(&["-C", "a"])));
    let other = workspace.run(&["run", "aid cat < log; aid fail 102"]);
    assert!(other.exit == 102 && !is_report(&other), "{}", other.out);
    // A success is an answer by itself.
    for _ in 0..2 {
        assert!(!is_report(&workspace.run(&["run", "aid cat < log"])));
    }
    // An output without any error that is recognised
    let plain: String = (0..300).map(|n| format!("step {n}\n")).collect();
    for _ in 0..2 {
        assert!(!is_report(&fail(
            &workspace,
            &["-C", "b", "-C", "."],
            &plain
        )));
    }
}

#[test]
fn variables_are_part_of_the_command() {
    let workspace = Workspace::new();
    workspace.put("log", cargo_test(&PARTS, 1));
    let run = |value: &str| {
        let env = format!("X={value}");
        workspace.run(&["use", ".", "--env", &env]);
        workspace.run(&["run", FAIL])
    };
    assert!(!is_report(&run("1")));
    assert!(!is_report(&run("2")));
    assert!(is_report(&run("2")));
}

#[test]
fn each_target_and_a_job_have_their_own_report() {
    let workspace = Workspace::new();
    for (dir, part) in ["a", "b"].iter().zip(PARTS) {
        fs::write(workspace.path(dir).join("log"), cargo_test(&[part], 1)).unwrap();
    }
    let run = ["run", "-C", "a", "-C", "b", FAIL];
    workspace.run(&run);
    let output = workspace.run(&run);
    for text in ["same command as #1: 0 new", "same command as #2: 0 new"] {
        assert!(output.out.contains(text), "{}", output.out);
    }
    assert!(
        output.out.contains("[ash] 2 targets: 0 ok, 2 failed"),
        "{}",
        output.out
    );

    // `ash wait` prints the same as `ash run` would have.
    let line = "aid cat < log; aid sleep 300; aid fail 101";
    let run = |options: &[&str]| workspace.run(&[&["run", "-C", "a"], options, &[line]].concat());
    assert_eq!(run(&[]).exit, 101);
    assert_eq!(run(&["--detach-after", "50ms"]).exit, 75);
    let output = workspace.run(&["wait", "6"]);
    assert!(
        output.exit == 101 && output.out.contains("same command as #5: 0 new"),
        "{output:?}"
    );
}

// ----- ash again -----

/// The program for the tests under a name that says what it is for.
fn check(workspace: &Workspace) -> String {
    let path = workspace.path(&format!("check{}", std::env::consts::EXE_SUFFIX));
    fs::copy(common::aid(), &path).unwrap();
    path.to_str().unwrap().to_owned()
}

/// Criterion 31
#[test]
fn a_command_runs_again_where_and_how_it_did() {
    let workspace = Workspace::new();
    let first = workspace.run(&[
        "run",
        "-C",
        "a",
        "--timeout",
        "300ms",
        "--",
        "aid",
        "sleep",
        "9000",
    ]);
    assert_eq!(first.exit, 124);
    // From another directory, with the same limit
    let mut command = workspace.command(&["again", "1"]);
    command.current_dir(workspace.path("b"));
    let output = common::finish(command, "");
    assert_eq!(output.exit, 124, "{output:?}");
    let dir = workspace.path("a").display().to_string();
    let head = format!("[a] #2 {dir} timeout (");
    assert!(output.out.starts_with(&head), "{}", output.out);
    assert!(
        output.out.contains("\n[ash] again #1: aid sleep 9000\n"),
        "{}",
        output.out
    );
    // Another limit wins, and the one before counts again after that.
    let output = workspace.run(&["again", "1", "--timeout", "600ms"]);
    assert!(output.out.contains("ended after 600ms"), "{}", output.out);

    // Variables of a command line, and the characters that are shown
    workspace.run(&["--max-chars", "300", "run", "X='a b' aid env X && aid both"]);
    let output = workspace.run(&["again", "4"]);
    assert!(output.out.starts_with(&format!(
        "[{}] #5 ",
        workspace.root.file_name().unwrap().display()
    )));
    assert!(
        output.exit == 0 && output.out.chars().count() <= 300,
        "{output:?}"
    );
    assert!(
        output
            .out
            .contains("[ash] again #4: X='a b' aid env X && aid both\n"),
        "{}",
        output.out
    );
    let log = String::from_utf8(workspace.log(5)).unwrap();
    assert!(log.starts_with("X=a b\n"), "{log}");
}

#[test]
fn all_targets_of_the_last_call_run_again() {
    let workspace = Workspace::new();
    let check = check(&workspace);
    workspace.aid(&["out", "x"]);
    workspace.run(&["run", "-C", "a", "-C", "b", "--", &check, "pwd"]);
    let output = workspace.run(&["again"]);
    for text in [
        "\n[b] #5 ",
        "[a] #4 ",
        &format!("again #2: {check} pwd"),
        &format!("again #3: {check} pwd"),
        "2 targets: 2 ok",
    ] {
        assert!(output.out.contains(text), "{text}: {}", output.out);
    }
    // A number stands for one of them.
    let json = workspace.run(&["again", "3", "--json"]).json();
    assert_eq!(json["command"], "again");
    let results = json["data"]["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    let dir = workspace.path("b").display().to_string();
    assert_eq!(
        (&results[0]["run"], &results[0]["dir"]),
        (&6.into(), &dir.into())
    );
}

/// Criterion 31: a name that stands for another directory does not move the
/// command there.
#[test]
fn a_name_that_was_bound_anew_is_an_error() {
    let workspace = Workspace::new();
    workspace.run(&["bind", "api", "a", "--env", "X=1"]);
    assert!(workspace.run(&["@api", "aid env X"]).out.contains("X=1\n"));
    // The same directory with another value
    workspace.run(&["bind", "api", "a", "--env", "X=2", "--force"]);
    assert!(workspace.run(&["again", "1"]).out.contains("X=2\n"));
    workspace.run(&["bind", "api", "b", "--force"]);
    let output = workspace.run(&["again"]);
    assert_eq!(output.exit, 125, "{output:?}");
    let (a, b) = (workspace.path("a"), workspace.path("b"));
    let expected = format!(
        "[ash] nothing was run: #2 ran in {} as 'api', which now stands for {}\nto run it there: \
         ash run -C {} 'aid env X'\n",
        a.display(),
        b.display(),
        a.display()
    );
    assert_eq!(output.error, expected);
    workspace.run(&["unbind", "api"]);
    let output = workspace.run(&["again", "1", "--json"]);
    assert_eq!(output.exit, 125);
    let json = output.json();
    assert_eq!(json["error"]["code"], "slot");
    let message = json["error"]["message"].as_str().unwrap();
    assert!(message.contains("a name that is gone"), "{message}");
}

#[test]
fn the_directory_and_variables_of_the_session_are_those_of_now() {
    let workspace = Workspace::new();
    workspace.run(&["use", "a", "--env", "X=1"]);
    assert!(
        workspace
            .run(&["run", "aid env X && aid pwd"])
            .out
            .contains("X=1\n")
    );
    workspace.run(&["use", "a", "--env", "X=2"]);
    assert!(workspace.run(&["again", "1"]).out.contains("X=2\n"));
    // Somewhere else, the command still belongs to its own directory.
    workspace.run(&["use", "b", "--env", "X=3"]);
    let output = workspace.run(&["again"]);
    let dir = format!("X=2\n{}\n", workspace.path("a").display());
    assert!(output.out.contains(&dir), "{}", output.out);
    fs::remove_dir(workspace.path("a")).unwrap();
    let output = workspace.run(&["again"]);
    assert!(
        output.exit == 125 && output.error.contains("no such directory"),
        "{output:?}"
    );
}

#[test]
fn a_job_starts_again_under_its_name() {
    let workspace = Workspace::new();
    let start = [
        "start",
        "srv",
        "--wait-pattern",
        "holding",
        "--",
        "aid",
        "hold",
        "pids",
        "60000",
    ];
    assert_eq!(workspace.run(&start).exit, 0);
    let output = workspace.run(&["again", "srv"]);
    assert_eq!(output.exit, 125, "{output:?}");
    assert!(
        output
            .error
            .contains("srv #1 still runs\nto start it anew: ash restart srv\n"),
        "{}",
        output.error
    );
    workspace.run(&["stop", "srv"]);
    let output = workspace.run(&["again", "1"]);
    assert_eq!(output.exit, 0, "{output:?}");
    for text in [
        "running (",
        " job: srv\n",
        "[ash] again #1: aid hold pids 60000\n",
        "[ash] ready after ",
    ] {
        assert!(output.out.contains(text), "{text}: {}", output.out);
    }
    let output = workspace.run(&["again", "srv", "--timeout", "3s"]);
    assert!(
        output.exit == 125 && output.error.contains("srv is a job of 'ash start'"),
        "{output:?}"
    );
    let processes = workspace.noted("pids", 2);
    workspace.run(&["stop", "srv"]);
    assert!(all_gone(&processes, Duration::from_secs(5)));
}

#[test]
fn input_has_to_be_given_again() {
    let workspace = Workspace::new();
    let command = workspace.command(&["run", "--stdin", "--", "aid", "upper"]);
    assert!(common::finish(command, "one\n").out.contains("ONE\n"));
    let output = workspace.run(&["again", "1"]);
    assert!(
        output.exit == 125 && output.error.contains("--stdin"),
        "{output:?}"
    );
    let command = workspace.command(&["again", "1", "--stdin"]);
    assert!(common::finish(command, "two\n").out.contains("TWO\n"));
}

#[test]
fn there_has_to_be_something_to_repeat() {
    let workspace = Workspace::new();
    let output = workspace.run(&["again"]);
    assert_eq!(
        (output.exit, &*output.error),
        (125, "[ash] nothing was run: session test has no runs yet\n")
    );
    workspace.aid(&["out", "x"]);
    for (run, problem) in [
        ("7", "has no run 7; the latest is 1"),
        ("srv", "has no job 'srv'"),
    ] {
        let output = workspace.run(&["again", run]);
        assert!(
            output.exit == 125 && output.error.contains(problem),
            "{output:?}"
        );
    }
}

/// Criterion 88: agents with a workspace each often share a session.
#[test]
fn a_run_of_another_workspace_is_not_repeated() {
    let workspace = Workspace::new();
    let check = check(&workspace);
    // A worktree of Git, a workspace of Jujutsu, and a repository in a worktree.
    fs::write(workspace.path("a/.git"), "gitdir: elsewhere\n").unwrap();
    fs::create_dir_all(workspace.path("b/.jj")).unwrap();
    fs::create_dir_all(workspace.path("a/inner/.git")).unwrap();
    fs::create_dir_all(workspace.path("a/src")).unwrap();
    let ash = |dir: &str, args: &[&str]| {
        let mut command = workspace.command(args);
        command.current_dir(workspace.path(dir));
        common::finish(command, "")
    };
    let repeats = |dir: &str, run: u64, what: &str| {
        let output = ash(dir, &["again"]);
        let expected = format!("[ash] again #{run}: {check} out {what}\n");
        assert!(output.out.contains(&expected), "{expected}{output:?}");
        assert!(output.out.contains(&format!("\n{what}\n")), "{output:?}");
    };
    ash("a", &["run", "--", &check, "out", "from-a"]);
    ash("b", &["run", "--", &check, "out", "from-b"]);
    repeats("a", 1, "from-a");
    repeats("b", 2, "from-b");
    repeats("a/src", 3, "from-a");

    // Somewhere else on purpose, it still belongs to whoever has called it.
    ash(
        "a",
        &[
            "run",
            "-C",
            "../b",
            "-C",
            "../c",
            "--",
            &check,
            "out",
            "over-there",
        ],
    );
    repeats("b", 4, "from-b");
    let dir = |name: &str| workspace.path(name).display().to_string();
    // It also has one of its own, and nothing says which of them is meant.
    let output = ash("a", &["again"]);
    assert_eq!((output.exit, &*output.out), (125, ""));
    for text in [
        "ran in 3 workspaces, ".to_owned(),
        format!(
            "\nash again 7  # as #7 {check} out over-there in {}\n",
            dir("c")
        ),
        format!(
            "\nash again 6  # as #6 {check} out over-there in {}\n",
            dir("b")
        ),
        format!(
            "\nash again 5  # as #5 {check} out from-a in {}\n",
            dir("a")
        ),
    ] {
        assert!(output.error.contains(&text), "{text}: {}", output.error);
    }

    // With nothing of its own, it names what the others have run.
    let output = ash("a/inner", &["again"]);
    assert_eq!((output.exit, &*output.out), (125, ""));
    for text in [
        format!(
            "[ash] nothing was run: no run from {} is known as ",
            dir("a/inner")
        ),
        "\ncalled from elsewhere:\n".to_owned(),
        format!("#8 {check} out from-b in {}\n", dir("b")),
    ] {
        assert!(output.error.contains(&text), "{text}: {}", output.error);
    }
    // The number is enough, and it belongs to this one from then on.
    assert_eq!(ash("a/inner", &["again", "8"]).exit, 0);
    repeats("a/inner", 9, "from-b");
}

/// Criterion 88: two at the same time, again and again.
#[test]
fn two_workspaces_do_not_get_in_each_others_way() {
    let workspace = Workspace::new();
    let check = check(&workspace);
    for dir in ["a", "b"] {
        fs::create_dir(workspace.path(dir).join(".git")).unwrap();
    }
    std::thread::scope(|scope| {
        for dir in ["a", "b"] {
            let (workspace, check) = (&workspace, &check);
            scope.spawn(move || {
                let ash = |args: &[&str]| {
                    let mut command = workspace.command(args);
                    command.current_dir(workspace.path(dir));
                    common::finish(command, "")
                };
                ash(&["run", "--", check, "pwd"]);
                for _ in 0..15 {
                    let output = ash(&["again"]);
                    let expected = format!("\n{}\n", workspace.path(dir).display());
                    assert!(output.out.contains(&expected), "{dir}: {output:?}");
                }
            });
        }
    });
}

/// Criterion 88: without a repository, a directory and those in it belong together,
/// and so do the runs of older versions, which only say where they ran.
#[test]
fn without_a_repository_the_directory_counts() {
    let workspace = Workspace::new();
    let check = check(&workspace);
    let again = |dir: &str| {
        let mut command = workspace.command(&["again"]);
        command.current_dir(workspace.path(dir));
        common::finish(command, "")
    };
    workspace.run(&["run", "-C", "a", "--", &check, "pwd"]);
    assert_eq!(again("b").exit, 0);
    fs::create_dir(workspace.path("a/.git")).unwrap();
    // Called from above, and it ran here.
    assert_eq!(again("a").exit, 0);

    workspace.run(&["end", "--delete-logs"]);
    let mut command = workspace.command(&["run", "--", &check, "pwd"]);
    command.current_dir(workspace.path("b"));
    common::finish(command, "");
    assert_eq!(again("c").exit, 125);
    let record = workspace.session().join("runs/1.json");
    let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    let caller = old["job"].as_object_mut().unwrap().remove("caller");
    assert_eq!(caller.unwrap(), workspace.path("b").to_str().unwrap());
    fs::write(&record, old.to_string()).unwrap();
    assert_eq!(again("c").exit, 125);
    assert!(again("b").out.contains("again #1: "));
}

// ----- Names -----

/// Repositories, two of them with a name, and a call from the first.
fn named() -> (Workspace, String) {
    let workspace = Workspace::new();
    let check = check(&workspace);
    for dir in ["main", "a", "b"] {
        fs::create_dir_all(workspace.path(dir).join(".git")).unwrap();
        fs::create_dir_all(workspace.path(dir).join("sub")).unwrap();
        fs::write(workspace.path(dir).join("code"), format!("{dir} 1\n")).unwrap();
    }
    for name in ["a", "b"] {
        workspace.run(&["bind", name, name]);
    }
    (workspace, check)
}

/// Criterion 93: nobody is told that the tests pass if those were of another one.
#[test]
fn again_does_not_guess_between_names() {
    let (workspace, check) = named();
    let ash = |args: &[&str]| {
        let mut command = workspace.command(args);
        command.current_dir(workspace.path("main"));
        common::finish(command, "")
    };
    let test = ["--", &*check, "print", "code"];
    let tests = |name: &str| ash(&[&[name], &test[..]].concat());
    // One alone is clear, wherever it is.
    tests("@a");
    assert!(ash(&["again"]).out.contains("[ash] again #1: "));
    tests("@b");
    fs::write(workspace.path("a/code"), "a 2\n").unwrap();
    let output = ash(&["again"]);
    let dir = |name: &str| workspace.path(name).display().to_string();
    let expected = format!(
        "[ash] nothing was run: builds or tests ran in 2 workspaces, and nothing says which one \
         is meant\nto repeat the latest of one:\nash @b again  # as #3 {check} print code in {}\n\
         ash @a again  # as #2 {check} print code in {}\n",
        dir("b"),
        dir("a")
    );
    assert_eq!((output.exit, output.error), (125, expected));
    assert_eq!(ash(&["again", "--json"]).json()["error"]["code"], "usage");

    // From anywhere, and with options
    let output = ash(&["@a", "again"]);
    assert!(output.out.contains("[ash] again #2: "), "{output:?}");
    assert!(output.out.contains("\na 2\n"), "{output:?}");
    for args in [
        &["again", "@a"][..],
        &["@a", "again", "--full"],
        &["@a", "--timeout", "1m", "again"],
        &["--max-chars", "900", "@a", "again", "--fail-fast"],
    ] {
        let output = ash(args);
        assert!(output.out.contains("\na 2\n"), "{args:?}: {output:?}");
    }
    let mut command = workspace.command(&["@b", "again"]);
    command.current_dir(workspace.path("a/sub"));
    assert!(common::finish(command, "").out.contains("\nb 1\n"));

    // Those of all are one call. After it, one of them alone could be either.
    ash(&[&["@all"], &test[..]].concat());
    let output = ash(&["again"]);
    assert!(output.out.contains("\na 2\n") && output.out.contains("\nb 1\n"));
    assert!(ash(&["@b", "again"]).out.contains("\nb 1\n"));
    assert_eq!(ash(&["again"]).exit, 125);
    // What has no name has a number.
    ash(&[&["run"], &test[..]].concat());
    let error = ash(&["again"]).error;
    let first = format!(
        "\nash again 15  # as #15 {check} print code in {}\n",
        dir("main")
    );
    assert!(error.contains(&first), "{error}");
}

/// Criterion 94
#[test]
fn again_with_a_name_stays_there() {
    let (workspace, check) = named();
    let run = |args: &[&str]| workspace.run(args);
    let error = |args: &[&str]| {
        let output = run(args);
        assert_eq!((output.exit, &*output.out), (125, ""), "{args:?}");
        output.error
    };
    run(&["@b", "--", &check, "print", "code"]);
    let nothing = error(&["@a", "again"]);
    assert!(nothing.contains("so far, which is '@a'\n"), "{nothing}");
    run(&["@a", "aid out x"]);
    let nothing = error(&["@a", "again"]);
    assert!(
        nothing.contains("no run in '@a' is known as a build"),
        "{nothing}"
    );
    assert!(
        nothing.contains("ash again 2\n") && !nothing.contains("#1"),
        "{nothing}"
    );

    // Below it, in whichever way it was named, and without what changes something
    run(&["run", "-C", "a/sub", "--", &check, "out", "below"]);
    assert!(run(&["@a", "again"]).out.contains("\nbelow\n"));
    run(&["@a/sub", "--", &check, "out", "deeper"]);
    assert!(run(&["@a", "again"]).out.contains("\ndeeper\n"));
    run(&["@a", &format!("{check} out tested && git push nowhere")]);
    let output = run(&["@a", "again"]);
    assert!(output.out.contains(" without git push: "), "{output:?}");
    // What another agent has repeated there is known by that, too.
    for _ in 0..2 {
        let mut command = workspace.command(&["run", "aid out twice"]);
        command.current_dir(workspace.path("a"));
        common::finish(command, "");
    }
    assert!(run(&["@a", "again"]).out.contains("\ntwice\n"));
    // The innermost name counts, also in one repository.
    run(&["bind", "sub", "a/sub"]);
    run(&["@sub", "--", &check, "out", "sub"]);
    assert!(run(&["@a", "again"]).out.contains("\ntwice\n"));
    assert!(run(&["@sub", "again"]).out.contains("\nsub\n"));

    assert!(error(&["@c", "again"]).contains("no directory has the name 'c'"));
    for args in [["@all", "again"], ["@a/sub", "again"]] {
        assert!(error(&args).contains("ash @api again"), "{args:?}");
    }
    // A program of this name
    fs::copy(env!("CARGO_BIN_EXE_aid"), workspace.path("a/again")).unwrap();
    assert_eq!(run(&["@a", "--", "./again", "out", "x"]).body(), "x\n");
    assert_eq!(run(&["@a", "--", "again"]).exit, 127);
    assert_eq!(run(&["run", "-s", "a", "again"]).exit, 127);
}

/// Criterion 95: a directory by its name, as for `ard` and `aed`.
#[test]
fn a_name_can_start_a_directory() {
    let (workspace, _) = named();
    let run = |args: &[&str]| workspace.run(args);
    let dir = |name: &str| workspace.path(name).display().to_string();
    run(&["bind", "a", "a", "--env", "X=1", "--force"]);
    let print = "aid pwd && aid env X";
    for (args, expected) in [
        (&["run", "-C", "@a"][..], "a"),
        (&["run", "-C", "@a/"], "a"),
        (&["run", "-C", "@a/sub"], "a/sub"),
        (&["@a/sub"], "a/sub"),
    ] {
        let output = run(&[args, &[print]].concat());
        let text = format!("{}\nX=1\n", dir(expected));
        assert_eq!(output.body(), text, "{args:?}: {output:?}");
    }
    let json = run(&["run", "-C", "@a/sub", "--json", print]).json();
    let result = &json["data"]["results"][0];
    assert_eq!([&result["slot"], &result["dir"]], ["a", &*dir("a/sub")]);
    // Again with the variables that the name has by then
    run(&["bind", "a", "a", "--env", "X=2", "--force"]);
    let output = run(&["again", "5"]);
    assert!(output.out.contains("\nX=2\n"), "{output:?}");

    let output = run(&["start", "-C", "@a/sub", "job", "--", "aid", "pwd"]);
    assert!(output.out.contains(&dir("a/sub")), "{output:?}");
    run(&["bind", "deep", "@a/sub"]);
    assert_eq!(run(&["@deep", "aid pwd"]).body().trim(), dir("a/sub"));
    run(&["use", "@a/sub"]);
    let output = run(&["run", print]);
    assert_eq!(output.body(), format!("{}\nX=2\n", dir("a/sub")));
    run(&["end"]);

    // Nothing runs if it is not clear.
    run(&["bind", "a", "a"]);
    fs::create_dir(workspace.path("@types")).unwrap();
    for (given, problem) in [
        ("@b", "no directory has the name 'b'; there is a\n"),
        ("@b/sub", "no directory has the name 'b'; there is a\n"),
        ("@a/../b", "'..' cannot follow a name"),
        ("@a/none", "no such directory: @a/none\n"),
        ("@a/code", "not a directory: @a/code\n"),
        ("./@a", "no such directory: ./@a\n"),
    ] {
        let output = run(&["run", "-C", given, "aid touch ran"]);
        assert_eq!(output.exit, 125, "{given}: {output:?}");
        assert!(output.error.contains(problem), "{given}: {}", output.error);
    }
    // A real directory that no name stands for
    let types = run(&["run", "-C", "@types", "aid pwd"]);
    assert_eq!(types.body().trim(), dir("@types"));
    fs::create_dir(workspace.path("@a")).unwrap();
    let output = run(&["run", "-C", "@a", "aid pwd"]);
    assert_eq!(output.exit, 125);
    assert!(
        output.error.contains("for the latter, write ./@a\n"),
        "{output:?}"
    );
    assert_eq!(
        run(&["run", "-C", "./@a", "aid pwd"]).body().trim(),
        dir("@a")
    );
    // This has always been the name.
    assert_eq!(run(&["@a", "aid pwd"]).body().trim(), dir("a"));
}
