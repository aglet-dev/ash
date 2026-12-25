//! `--fail-fast`: the first failure ends the other commands of the call.

mod common;

use std::time::Duration;

use common::{Workspace, all_gone};
use serde_json::Value;

/// Eight directories: the first command holds, the second fails after a moment,
/// and the others wait for their turn.
fn targets(workspace: &Workspace) -> Vec<String> {
    let mut args = Vec::new();
    for n in 1..=8 {
        let name = format!("t{n}");
        std::fs::create_dir(workspace.path(&name)).unwrap();
        args.extend(["-C".to_owned(), name]);
    }
    args
}

const LINE: &str = "case \"$PWD\" in *t1) echo begins; exec aid hold ../pids 60000;; \
                    *t2) sleep 0.5; exit 7;; *) echo x >> ../ran;; esac";

/// Criterion 46
#[test]
fn the_first_failure_ends_the_others() {
    let workspace = Workspace::new();
    let targets = targets(&workspace);
    let run = |options: &[&str]| {
        let targets = targets.iter().map(String::as_str);
        let args: Vec<&str> = ["run", "-j", "2", "--shell", LINE]
            .into_iter()
            .chain(targets)
            .chain(options.iter().copied())
            .collect();
        workspace.run(&args)
    };
    let output = run(&["--fail-fast"]);
    assert_eq!(output.exit, 7, "{output:?}");
    assert!(output.took < Duration::from_secs(5), "{:?}", output.took);
    assert!(all_gone(&workspace.noted("pids", 1), Duration::ZERO));
    assert!(!workspace.path("ran").exists());
    let text = &output.out;
    assert!(
        text.contains(
            "[ash] 8 targets: 0 ok, 1 failed (t2), 7 cancelled (t1, t3, t4, t5, t6, t7, t8)\n"
        ),
        "{text}"
    );
    // What it had printed until then is there.
    assert!(
        text.contains("begins\nholding\n[ash] ended, because another command"),
        "{text}"
    );
    assert_eq!(
        text.matches("[ash] not started, because another").count(),
        6,
        "{text}"
    );

    let json = run(&["--fail-fast", "--json"]).json();
    assert_eq!(json["data"]["exit_code"], 7);
    let status = |index: usize| &json["data"]["results"][index]["status"];
    assert_eq!(
        (status(0), status(1), status(7)),
        (&"cancelled".into(), &"exited".into(), &"cancelled".into())
    );
    assert_eq!(json["data"]["results"][0]["exit_code"], Value::Null);

    // One of them alone is no success either, and the call can be repeated.
    let first = json["data"]["results"][0]["run"].to_string();
    assert_eq!(workspace.run(&["wait", &first]).exit, 143);
    let again = workspace.run(&["again"]);
    assert_eq!(again.exit, 7, "{again:?}");
    assert!(again.out.contains("7 cancelled"), "{}", again.out);

    // Without the option, all of them run.
    let output = run(&["--timeout", "2"]);
    assert_eq!(output.exit, 124, "{output:?}");
    assert_eq!(workspace.text("ran"), "x\n".repeat(6));
}

/// Criterion 46: also without `ash`.
#[test]
fn it_goes_on_in_the_background() {
    let workspace = Workspace::new();
    let targets = targets(&workspace);
    let mut args = vec![
        "run",
        "-j",
        "2",
        "--fail-fast",
        "--detach-after",
        "50ms",
        "--shell",
        LINE,
    ];
    args.extend(targets.iter().map(String::as_str));
    let output = workspace.run(&args);
    assert_eq!(output.exit, 75, "{output:?}");
    let runs: Vec<String> = (1..=8).map(|run| run.to_string()).collect();
    let mut wait = vec!["wait"];
    wait.extend(runs.iter().map(String::as_str));
    let output = workspace.run(&wait);
    assert_eq!(output.exit, 7, "{output:?}");
    assert!(output.out.contains("7 cancelled"), "{}", output.out);
    assert!(all_gone(&workspace.noted("pids", 1), Duration::ZERO));
    assert!(!workspace.path("ran").exists());
}

/// A command that somebody stops says nothing about the others.
#[test]
fn a_command_that_was_stopped_is_no_failure() {
    let workspace = Workspace::new();
    let line = "aid hold ../pids 1500 && aid touch done";
    let args = [
        "run",
        "--fail-fast",
        "--detach-after",
        "50ms",
        "-C",
        "a",
        "-C",
        "b",
        line,
    ];
    assert_eq!(workspace.run(&args).exit, 75);
    workspace.noted("pids", 2);
    workspace.run(&["stop", "1"]);
    assert_eq!(workspace.run(&["wait", "2"]).exit, 0);
    assert!(workspace.path("b/done").exists());
}
