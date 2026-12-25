//! `ash stats`: only numbers are kept, and they are right.

mod common;

use common::{Workspace, finish};
use serde_json::Value;

fn data(workspace: &Workspace) -> Value {
    let output = workspace.run(&["stats", "--json"]);
    assert_eq!(output.exit, 0, "{output:?}");
    output.json()["data"].clone()
}

/// Criterion 51
#[test]
fn what_is_printed_and_shown_is_counted() {
    let workspace = Workspace::new();
    let nothing = workspace.run(&["stats"]);
    assert!(
        nothing
            .out
            .starts_with("[ash] nothing was counted so far\n")
    );
    // Neither this nor `ash status` counts.
    workspace.run(&["status"]);
    assert_eq!(data(&workspace)["total"]["calls"], 0);

    let text = "a secret line\n".repeat(5000);
    let file = workspace.put("private-name", &text);
    let (mut printed, mut shown) = (0, 0);
    for code in ["0", "1"] {
        let output = workspace.aid(&["print", &file, code]);
        printed += text.len();
        shown += output.out.len();
    }
    let raw = workspace.run(&["run", "--raw", "--", "aid", "print", &file]);
    printed += text.len();
    shown += raw.out.len();
    let code = "await ash.run(['aid', 'print', 'private-name']); return 1";
    let eval = workspace.run(&["eval", code]);
    assert_eq!(eval.exit, 0, "{eval:?}");
    printed += text.len();
    shown += eval.out.len() + eval.error.len();
    // It is counted when it has ended, and only then.
    let start = workspace.run(&["run", "--detach-after", "50ms", "--", "aid", "sleep", "400"]);
    assert_eq!(start.exit, 75, "{start:?}");
    let wait = workspace.run(&["wait", "5"]);
    shown += start.out.len() + wait.out.len();
    for args in [
        &["log", "1"][..],
        &["log", "1", "--raw"],
        &["log", "1", "--json"],
    ] {
        let output = workspace.run(args);
        shown += output.out.len() + output.error.len();
    }

    let found = data(&workspace);
    for part in ["total", "today", "last_7_days", "last_30_days"] {
        assert_eq!(found[part]["calls"], 9, "{found}");
        assert_eq!(found[part]["printed_bytes"], printed, "{found}");
        assert_eq!(found[part]["shown_bytes"], shown, "{found}");
    }
    assert_eq!(found["commands"]["run"]["calls"], 4);
    assert_eq!(found["commands"]["log"]["printed_bytes"], 0);
    let output = workspace.run(&["stats"]);
    assert!(output.out.contains(": 9 calls, "), "{}", output.out);

    // Nothing else than numbers is there.
    let file = workspace.text("state/ash/stats");
    let is_known =
        |word: &str| word.parse::<u64>().is_ok() || ["run", "wait", "eval", "log"].contains(&word);
    assert!(file.split_whitespace().all(is_known), "{file}");
}

/// Criterion 51
#[test]
fn it_can_be_switched_off_and_never_fails_a_command() {
    let workspace = Workspace::new();
    let run = |name: &str, value: &str| {
        let mut command = workspace.command(&["run", "--", "aid", "out", "x"]);
        command.env(name, value);
        let output = finish(command, "");
        assert_eq!((output.exit, &*output.body()), (0, "x\n"), "{output:?}");
        assert_eq!(output.error, "");
    };
    run("ASH_STATS", "off");
    assert!(!workspace.path("state").exists());
    // No folder can be made there.
    workspace.put("file", "");
    run("XDG_STATE_HOME", workspace.path("file").to_str().unwrap());
    let mut command = workspace.command(&["stats"]);
    command.env("ASH_STATS", "off");
    let output = finish(command, "");
    assert!(output.out.contains("ASH_STATS is off"), "{output:?}");
}
