//! `ash log`: finished runs and those that still run, whole and in parts.

mod common;

use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime};

use common::{Workspace, finish};

fn numbered(lines: std::ops::RangeInclusive<usize>) -> String {
    lines.map(|n| format!("this is line {n}\n")).collect()
}

/// Run 1 has 3000 lines and has failed, and run 2 is short.
fn two_runs() -> Workspace {
    let workspace = Workspace::new();
    let file = workspace.put("lines", numbered(1..=3000));
    workspace.run(&["run", "-C", "a", "--", "aid", "print", &file, "4"]);
    workspace.aid(&["out", "short"]);
    workspace
}

#[test]
fn a_run_is_found_by_its_number() {
    let workspace = two_runs();
    let latest = workspace.run(&["log"]);
    assert_eq!(latest.exit, 0);
    assert!(
        latest.out.contains("] #2 ") && latest.out.contains(" exit=0 "),
        "{}",
        latest.out
    );
    assert!(
        latest
            .out
            .ends_with("[ash] Command: aid out short\nshort\n"),
        "{}",
        latest.out
    );
    assert_eq!(workspace.run(&["log", "2"]).out, latest.out);
    assert_eq!(workspace.run(&["log", "#2"]).out, latest.out);
    // The exit code is not that of the command.
    let first = workspace.run(&["log", "1"]);
    assert_eq!(first.exit, 0);
    assert!(first.out.starts_with("[a] #1 ") && first.out.contains(" exit=4 "));
    assert!(first.out.chars().count() <= 8000);
    let output = workspace.run(&["log", "3"]);
    assert_eq!(output.exit, 125);
    assert_eq!(
        output.error,
        "[ash] session test has no run 3; the latest is 2\n"
    );
    let output = Workspace::new().run(&["log"]);
    assert_eq!(output.error, "[ash] session test has no runs yet\n");
}

#[test]
fn lines_by_their_numbers() {
    let workspace = two_runs();
    let output = workspace.run(&["log", "1:100-102"]);
    assert_eq!(output.body(), numbered(100..=102));
    assert!(
        output.out.contains("\n[ash] Lines 100-102 of 3000\n"),
        "{}",
        output.out
    );
    assert_eq!(workspace.run(&["log", "1:7"]).body(), numbered(7..=7));
    assert_eq!(
        workspace.run(&["log", "1:2999-"]).body(),
        numbered(2999..=3000)
    );
    assert_eq!(workspace.run(&["log", ":1-9"]).body(), "short\n");
    assert_eq!(workspace.run(&["log", "1:3001-3002"]).exit, 125);

    // More than fits: the last line continues.
    let output = workspace.run(&["log", "1:1-3000"]);
    assert!(output.out.chars().count() <= 8000);
    let next = output.out.lines().last().unwrap();
    let next = next.strip_prefix("[ash] More: ash log ").unwrap();
    let (start, end) = next.strip_prefix("1:").unwrap().split_once('-').unwrap();
    let start: usize = start.parse().unwrap();
    assert_eq!((output.body(), end), (numbered(1..=start - 1), "3000"));
    assert!(
        output
            .out
            .contains(&format!("[ash] Lines 1-{} of 3000\n", start - 1))
    );
    let output = workspace.run(&["log", next]);
    assert!(output.body().starts_with(&numbered(start..=start)));
}

#[test]
fn the_end_of_a_log() {
    let workspace = two_runs();
    let output = workspace.run(&["log", "1", "--tail", "2"]);
    assert_eq!(output.body(), numbered(2999..=3000));
    // The end is what was asked for, so the start is left out.
    let output = workspace.run(&["log", "1", "--tail", "2000"]);
    assert!(output.body().ends_with(&numbered(3000..=3000)));
    assert!(output.out.chars().count() <= 8000);
    let next = output.out.lines().last().unwrap();
    assert!(next.starts_with("[ash] More: ash log 1:1001-"), "{next}");
    assert_eq!(
        workspace.run(&["log", "2", "--tail", "99"]).body(),
        "short\n"
    );
    assert_eq!(workspace.run(&["log", "1:1-2", "--tail", "2"]).exit, 125);
}

#[test]
fn raw_and_json() {
    let workspace = Workspace::new();
    let raw = "\u{1b}[31ma\u{1b}[0m\r\nb\nc";
    let file = workspace.put("raw", raw);
    workspace.aid(&["print", &file]);
    assert_eq!(workspace.run(&["log", "--raw"]).out, raw);
    assert_eq!(workspace.run(&["log", "1:2-3", "--raw"]).out, "b\nc");
    assert_eq!(workspace.run(&["log", "--tail", "1", "--raw"]).out, "c");
    let json = workspace.run(&["log", "1:1-2", "--json"]).json();
    let data = &json["data"];
    assert_eq!(
        (&data["output"], &data["total_lines"]),
        (&"a\nb\n".into(), &3.into())
    );
    assert_eq!((&data["start"], &data["end"]), (&1.into(), &2.into()));
    assert_eq!(
        (&data["run"], &data["status"]),
        (&1.into(), &"exited".into())
    );
    let json = workspace.run(&["log", "--json"]).json();
    assert_eq!(
        (&json["data"]["output"], &json["data"]["start"]),
        (&"a\nb\nc\n".into(), &().into())
    );
}

#[test]
fn a_run_that_goes_on() {
    let workspace = Workspace::new();
    let file = workspace.put("lines", numbered(1..=50));
    let line = format!("aid print '{file}' && aid hold pids 2000");
    let mut command = workspace.command(&["run", &line]);
    let mut running = command.stdout(Stdio::null()).spawn().unwrap();
    workspace.noted("pids", 1);
    std::thread::sleep(Duration::from_millis(100));
    let output = workspace.run(&["log"]);
    assert!(output.out.contains(" running ("), "{}", output.out);
    assert_eq!(output.body(), numbered(32..=50) + "holding\n");
    assert_eq!(
        workspace.run(&["log", "--json"]).json()["data"]["status"],
        "running"
    );
    assert!(running.wait().unwrap().success());
    assert!(workspace.run(&["log"]).out.contains(" exit=0 "));
}

#[test]
fn old_logs_are_deleted() {
    let workspace = two_runs();
    let session = workspace.session();
    let old = SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    let age = |name: &str| {
        let file = std::fs::File::options()
            .write(true)
            .open(session.join(name))
            .unwrap();
        file.set_modified(old).unwrap();
    };
    age("logs/1.log");
    age("runs/1.json");
    // It does not look every time.
    workspace.aid(&["out", "x"]);
    assert!(session.join("logs/1.log").exists());
    std::fs::remove_file(session.parent().unwrap().join(".swept")).unwrap();
    // Also from another session
    let mut command = workspace.command(&["run", "--", "aid", "out", "x"]);
    command.env("ASH_SESSION", "other");
    assert_eq!(finish(command, "").exit, 0);
    // Another process deletes them, and nobody waits for it.
    let is_there = |name: &str| session.join(name).exists();
    let start = Instant::now();
    while is_there("logs/1.log") || is_there("runs/1.json") {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(session.join("logs/2.log").exists());
    // Its number is not used again.
    assert!(workspace.aid(&["out", "x"]).out.contains("] #4 "));
}
