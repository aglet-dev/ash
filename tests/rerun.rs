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
        "[ash] same command as #1: 2 new, 7 unchanged, 2 not seen this time; {lines} lines\n"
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
            "same command as #{}: 0 new, 9 unchanged, 0 not seen",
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
            .contains("1 new, 0 unchanged, 9 not seen this time"),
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
    let mut command = workspace.command(&["again"]);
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
    let output = workspace.run(&["again"]);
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
    workspace.aid(&["out", "x"]);
    workspace.run(&["run", "-C", "a", "-C", "b", "--", "aid", "pwd"]);
    let output = workspace.run(&["again"]);
    for text in [
        "\n[b] #5 ",
        "[a] #4 ",
        "again #2: aid pwd",
        "again #3: aid pwd",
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
    assert!(workspace.run(&["again"]).out.contains("X=2\n"));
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
    assert!(workspace.run(&["again"]).out.contains("X=2\n"));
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
    let output = workspace.run(&["again"]);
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
    let output = workspace.run(&["again"]);
    assert!(
        output.exit == 125 && output.error.contains("--stdin"),
        "{output:?}"
    );
    let command = workspace.command(&["again", "--stdin"]);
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
