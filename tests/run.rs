//! Directories, arguments, exit codes and input of `ash run`.

mod common;

use std::fs;
use std::time::Duration;

use common::{Workspace, aid, finish};

/// The headers, without the number of the run and the time.
fn headers(out: &str) -> Vec<String> {
    let is_header = |line: &&str| line.contains("] #");
    let short = |line: &str| {
        let words: Vec<&str> = line.split(' ').collect();
        let end = words[3..].iter().take_while(|word| !word.starts_with('('));
        let end: Vec<&str> = end.copied().collect();
        format!("{} {} {}", words[0], words[2], end.join(" "))
    };
    out.lines().filter(is_header).map(short).collect()
}

/// Criterion 1
#[test]
fn several_directories_stay_apart() {
    let workspace = Workspace::new();
    let args = ["run", "-C", "a", "-C", "b", "-C", "c", "--"];
    // The later a directory is named, the earlier it is done.
    for (name, millis, code) in [("a", 600, 0), ("b", 300, 7), ("c", 0, 3)] {
        let lines = [
            format!("aid out {name}1"),
            format!("aid sleep {millis}"),
            format!("aid err {name}2"),
        ];
        let text = if cfg!(windows) {
            format!("@echo off\r\n{}\r\nexit /b {code}\r\n", lines.join("\r\n"))
        } else {
            format!("#!/bin/sh\n{}\nexit {code}\n", lines.join("\n"))
        };
        workspace.put(&format!("{name}/go.cmd"), &text);
        workspace.put(&format!("{name}/go"), &text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(workspace.path(&format!("{name}/go")), mode).unwrap();
        }
    }
    let script = if cfg!(windows) { ".\\go.cmd" } else { "./go" };
    let output = workspace.run(&[&args[..], &[script]].concat());
    assert_eq!(
        output.exit, 7,
        "the first failure of the command line: {output:?}"
    );
    let expected = [("a", "exit=0"), ("b", "exit=7"), ("c", "exit=3")];
    let expected = expected.map(|(name, end)| {
        let dir = workspace.path(name);
        format!("[{name}] {} {end}", dir.display())
    });
    assert_eq!(headers(&output.out), expected);
    assert_eq!(
        output.body().replace("\n\n", "\n"),
        "a1\na2\nb1\nb2\nc1\nc2\n      Failed: `ash log 2`, `ash log 3`\n"
    );
    assert!(
        output
            .out
            .contains("\n[ash] 3 targets: 1 ok, 2 failed (b, c)\n"),
        "{}",
        output.out
    );
    // They ran at the same time.
    assert!(
        output.took < Duration::from_millis(3000),
        "{:?}",
        output.took
    );
}

/// Criterion 2
#[test]
fn one_missing_directory_stops_everything() {
    let workspace = Workspace::new();
    workspace.put("file", "");
    let output = workspace.run(&[
        "run", "-C", "a", "-C", "missing", "-C", "b", "-C", "file", "--", "aid", "touch", "ran",
    ]);
    assert_eq!(output.exit, 125);
    assert_eq!(output.out, "");
    assert_eq!(
        output.error,
        "[ash] nothing was run: no such directory: missing\nnot a directory: file\n"
    );
    assert!(!workspace.path("a/ran").exists() && !workspace.path("b/ran").exists());
}

#[test]
fn the_same_directory_counts_once() {
    let workspace = Workspace::new();
    let output = workspace.run(&[
        "run", "-C", "a", "-C", "b/../a", "-C", "./a/", "--", "aid", "pwd",
    ]);
    assert_eq!(headers(&output.out).len(), 1, "{}", output.out);
    assert_eq!(output.body().trim(), workspace.path("a").to_str().unwrap());
}

/// Criterion 3
#[test]
fn arguments_arrive_as_they_are() {
    let workspace = Workspace::new();
    let odd = [
        "a b", "$HOME", "&&", "", "*", "it's", "\"q\"", "a\\", "漢", "-x", "--help", "--",
    ];
    let expected: String = odd.iter().map(|arg| format!("[{arg}]\n")).collect();
    let args = [&["run", "-C", "a", "--", "aid", "args"], &odd[..]].concat();
    let output = workspace.run(&[&args[..], &["--json"]].concat());
    // `--json` after the command is not for `ash` either.
    let printed = output.out.split_once('\n').unwrap().1;
    assert_eq!(printed, expected.clone() + "[--json]\n");
    let args = [&["run", "-C", "a", "aid", "args"], &odd[..]].concat();
    let output = workspace.run(&args);
    assert_eq!(output.out.split_once('\n').unwrap().1, expected);
}

/// Criterion 3
#[test]
fn a_program_whose_path_has_spaces() {
    let workspace = Workspace::new();
    fs::create_dir(workspace.path("with space")).unwrap();
    let program = workspace
        .path("with space")
        .join(aid().file_name().unwrap());
    fs::copy(aid(), &program).unwrap();
    let program = program.to_str().unwrap();

    // Alone after `--`, without arguments: it says that it does not know them.
    let output = workspace.run(&["run", "--", program]);
    assert_eq!(output.exit, 99, "{output:?}");
    let output = workspace.run(&["run", &format!("'{program}' out hello")]);
    assert_eq!((output.exit, &*output.body()), (0, "hello\n"));

    // The wrong way round. Nothing runs, and the hint works.
    let output = workspace.run(&["run", program]);
    assert_eq!(output.exit, 127, "{output:?}");
    let hint = "[ash] if it is the path of a program: ash run -- ";
    assert!(output.out.contains(hint), "{}", output.out);

    let output = workspace.run(&["run", "-C", "a", "--", "aid touch x && aid touch y"]);
    assert_eq!(output.exit, 127);
    let hint = "for a command line: ash run -C a 'aid touch x && aid touch y'\n";
    let hint = if cfg!(windows) {
        hint.replace('\'', "\"")
    } else {
        hint.to_owned()
    };
    assert!(output.out.contains(&hint), "{}", output.out);
    assert!(!workspace.path("a/x").exists());
}

#[test]
fn variables_before_the_program() {
    let workspace = Workspace::new();
    let output = workspace.run(&["run", "--", "X=1 2", "aid", "env", "X"]);
    assert_eq!(output.body(), "X=1 2\n");
    // The program is looked up with the `PATH` that it gets.
    let output = workspace.run(&["run", "--", "PATH=nowhere", "aid", "env", "PATH"]);
    assert_eq!(output.exit, 127);
    let output = workspace.run(&["run", "--", "X=1"]);
    assert_eq!(output.exit, 125);
    assert!(
        output.error.contains("there is no command to run"),
        "{}",
        output.error
    );
}

#[test]
fn a_program_that_cannot_run() {
    let workspace = Workspace::new();
    let output = workspace.run(&["run", "--", "no-such-program", "x"]);
    assert_eq!(output.exit, 127);
    assert_eq!(
        headers(&output.out)[0].split(' ').next_back(),
        Some("spawn-error")
    );
    assert!(
        output
            .out
            .contains("[ash] command not found: no-such-program\n")
    );
    let output = workspace.run(&["run", "--json", "--", "no-such-program"]);
    let result = &output.json()["data"]["results"][0];
    assert_eq!(
        (&result["status"], &result["exit_code"]),
        (&"spawn_error".into(), &127.into())
    );
    #[cfg(unix)]
    {
        workspace.put("a/data", "text");
        let output = workspace.run(&["run", "-C", "a", "--", "./data"]);
        assert_eq!(output.exit, 126, "{output:?}");
        assert!(output.out.contains("is not executable"), "{}", output.out);
        let output = workspace.run(&["run", "--", "./a"]);
        assert_eq!(output.exit, 126, "{output:?}");
    }
}

/// As every shell does.
#[cfg(unix)]
#[test]
fn a_script_without_an_interpreter_runs_in_sh() {
    use std::os::unix::fs::PermissionsExt;

    let workspace = Workspace::new();
    let script = workspace.put("a/x", "echo \"$1\" in $(basename \"$PWD\")\n");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let output = workspace.run(&["run", "-C", "a", "--", "./x", "a b"]);
    assert_eq!(
        (output.exit, &*output.body()),
        (0, "a b in a\n"),
        "{output:?}"
    );
}

/// Criterion 13
#[test]
fn a_command_has_no_input() {
    let workspace = Workspace::new();
    let mut command = workspace.command(&["run", "--", "aid", "cat"]);
    // Even if `ash` has one that stays open.
    command.stdin(std::process::Stdio::piped());
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.take();
    let output = child.wait_with_output().unwrap();
    drop(input);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        output.stdout.iter().filter(|byte| **byte == b'\n').count(),
        1
    );
}

#[test]
fn a_command_can_have_the_input_of_ash() {
    let workspace = Workspace::new();
    let run = |args: &[&str]| finish(workspace.command(args), "one\ntwo\n");
    let output = run(&["run", "--stdin", "--", "aid", "cat"]);
    assert_eq!(output.body(), "one\ntwo\n");
    let output = run(&["run", "--stdin", "aid upper | aid cat"]);
    assert_eq!(output.body(), "ONE\nTWO\n");
    let output = run(&["run", "--stdin", "-C", "a", "-C", "b", "--", "aid", "cat"]);
    assert_eq!(output.exit, 125);
}

#[test]
fn the_shell_of_the_system() {
    let workspace = Workspace::new();
    let text = match cfg!(windows) {
        true => "for %i in (1 2) do @aid out \"n %i\"",
        false => "for i in 1 2; do aid out \"n $i\"; done",
    };
    let output = workspace.run(&["run", "--shell", text]);
    assert_eq!(
        (output.exit, &*output.body()),
        (0, "n 1\nn 2\n"),
        "{output:?}"
    );
}

#[test]
fn no_more_run_at_once_than_allowed() {
    let workspace = Workspace::new();
    let args = [
        "run", "-C", "a", "-C", "b", "-C", "c", "-j", "1", "--", "aid", "sleep", "300",
    ];
    let output = workspace.run(&args);
    assert_eq!(output.exit, 0);
    assert!(
        output.took >= Duration::from_millis(900),
        "{:?}",
        output.took
    );
}

#[test]
fn an_unknown_option_is_not_a_program() {
    let workspace = Workspace::new();
    for option in ["--nope", "-x", "--detach-after"] {
        let output = workspace.run(&["run", option, "5", "--", "aid", "touch", "ran"]);
        assert_eq!(output.exit, 125, "{option}");
        assert!(output.error.contains(option), "{}", output.error);
    }
    assert!(!workspace.path("ran").exists());
}

#[test]
fn a_session_with_a_bad_name_is_refused() {
    let workspace = Workspace::new();
    let mut command = workspace.command(&["run", "--", "aid", "touch", "ran"]);
    command.env("ASH_SESSION", "../x");
    let output = finish(command, "");
    assert_eq!(output.exit, 125);
    assert!(output.error.contains("ASH_SESSION"), "{}", output.error);
    assert!(!workspace.path("ran").exists());
}

/// Others may write to the folder for temporary files.
#[cfg(unix)]
#[test]
fn a_folder_of_somebody_else_is_not_used() {
    use std::os::unix::fs::{MetadataExt, symlink};

    let workspace = Workspace::new();
    let user = fs::metadata(&workspace.root).unwrap().uid();
    let folder = workspace.path("tmp").join(format!("ash-{user}"));
    symlink(workspace.path("a"), &folder).unwrap();
    let output = workspace.aid(&["touch", "ran"]);
    assert_eq!(output.exit, 125, "{output:?}");
    assert!(!workspace.path("ran").exists() && !workspace.path("a/test").exists());
    fs::remove_file(&folder).unwrap();
    assert_eq!(workspace.aid(&["out", "x"]).exit, 0);
    let mode = |name: &str| fs::metadata(folder.join(name)).unwrap().mode() & 0o777;
    assert_eq!(
        (mode(""), mode("test"), mode("test/logs/1.log")),
        (0o700, 0o700, 0o600)
    );
}

#[test]
fn calls_at_the_same_time_get_different_numbers() {
    let workspace = Workspace::new();
    let calls: Vec<_> = (0..20)
        .map(|_| {
            let mut command = workspace.command(&["run", "--json", "--", "aid", "out", "x"]);
            command
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    let mut numbers: Vec<u64> = calls
        .into_iter()
        .map(|call| {
            let output = call.wait_with_output().unwrap();
            let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            json["data"]["results"][0]["run"].as_u64().unwrap()
        })
        .collect();
    numbers.sort_unstable();
    assert_eq!(numbers, (1..=20).collect::<Vec<_>>());
}
