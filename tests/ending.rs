//! Nothing that `ash` has started is left, however it ends.

mod common;

use std::process::{Child, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::{Workspace, all_gone, finish, is_running};

/// Criterion 7, with programs that start others
#[test]
fn the_time_limit_ends_everything() {
    let workspace = Workspace::new();
    for (file, line, count) in [
        ("one", "aid out before && aid nest one 60000", 2),
        (
            "pipe",
            "aid out before && aid nest pipe 60000 | aid hold pipe 60000",
            3,
        ),
        (
            "list",
            "aid out before && aid hold list 60000 && aid touch after",
            1,
        ),
        (
            "left",
            "aid out before; aid leave left 60000 quiet; aid hold left 60000",
            2,
        ),
    ] {
        let output = workspace.run(&["run", "--timeout", "1", line]);
        assert_eq!(output.exit, 124, "{line}: {output:?}");
        assert!(output.out.contains(" timeout (1."), "{}", output.out);
        assert!(
            output.body().starts_with("before\n"),
            "{line}: {}",
            output.out
        );
        assert!(
            output.took >= Duration::from_secs(1),
            "{line}: {:?}",
            output.took
        );
        assert!(
            output.took < Duration::from_secs(4),
            "{line}: {:?}",
            output.took
        );
        let processes = workspace.noted(file, count);
        assert!(!processes.iter().any(is_running), "{line}");
    }
    assert!(!workspace.path("after").exists());
}

/// Criterion 7 as it is written
#[cfg(unix)]
#[test]
fn the_time_limit_ends_what_a_shell_has_started() {
    // A number that no other process has, to look for.
    let seconds = format!("30.{}", std::process::id());
    let count = || {
        let ps = |args: &[&str]| std::process::Command::new("ps").args(args).output();
        let mut output = ps(&["-axo", "args"]).unwrap();
        if !output.status.success() {
            // That of BusyBox always lists all.
            output = ps(&["-o", "args"]).unwrap();
        }
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let wanted = format!("sleep {seconds}");
        text.lines().filter(|line| *line == wanted).count()
    };
    let workspace = Workspace::new();
    for text in [
        format!("echo before; sleep {seconds} & sleep {seconds}"),
        format!("echo before; sleep {seconds} | sleep {seconds}"),
        format!("echo before && sleep {seconds} && sleep {seconds}"),
        // They do not end when they are asked to.
        format!("trap '' TERM; echo before; sleep {seconds} & sleep {seconds}; sleep {seconds}"),
    ] {
        let call = workspace.command(&["run", "--timeout", "1", "--shell", &text]);
        let call = thread::spawn(move || common::finish(call, ""));
        thread::sleep(Duration::from_millis(600));
        assert!(count() > 0, "{text}");
        let output = call.join().unwrap();
        assert_eq!(
            (output.exit, &*output.body()),
            (124, "before\n"),
            "{text}: {output:?}"
        );
        assert!(
            output.took < Duration::from_secs(4),
            "{text}: {:?}",
            output.took
        );
        assert_eq!(count(), 0, "{text}");
    }
}

/// The time counts from the start of the command, not from that of the call.
#[test]
fn a_command_that_had_to_wait_has_its_whole_time() {
    let workspace = Workspace::new();
    let args = ["-C", "a", "-C", "b", "-j", "1", "--timeout", "1500ms", "--"];
    let output = workspace.run(&[&["run"], &args[..], &["aid", "sleep", "900"]].concat());
    assert_eq!(output.exit, 0, "{output:?}");
}

fn start(workspace: &Workspace, args: &[&str]) -> Child {
    let mut command = workspace.command(args);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.spawn().unwrap()
}

/// Criterion 8
#[test]
fn killing_ash_ends_the_command() {
    let workspace = Workspace::new();
    let mut ash = start(
        &workspace,
        &["run", "aid nest pids 60000 | aid hold pids 60000"],
    );
    let processes = workspace.noted("pids", 3);
    assert!(processes.iter().all(is_running));
    // Neither `ash` nor the supervisor can do anything about it.
    ash.kill().unwrap();
    let killed_at = Instant::now();
    ash.wait().unwrap();
    assert!(all_gone(&processes, Duration::from_secs(3)));
    assert!(
        killed_at.elapsed() < Duration::from_secs(1),
        "{:?}",
        killed_at.elapsed()
    );
    // What it has printed can still be read, and nobody is left.
    let record = workspace.session().join("runs").join("1.json");
    let start = Instant::now();
    loop {
        let record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        if record["status"] == "interrupted" {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "{record}");
        thread::sleep(Duration::from_millis(10));
    }
    let output = workspace.run(&["log"]);
    assert!(output.out.contains(" interrupted "), "{}", output.out);
    assert!(output.body().contains("holding\n"), "{}", output.out);
}

/// The process number of the supervisor, from the record.
fn supervisor(workspace: &Workspace) -> u32 {
    let record = workspace.session().join("runs").join("1.json");
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    record["supervisor"]["pid"].as_u64().unwrap() as u32
}

/// Criterion 8
#[test]
fn killing_the_supervisor_ends_the_command_too() {
    let workspace = Workspace::new();
    let ash = start(
        &workspace,
        &["run", "aid out before && aid nest pids 60000 | aid cat"],
    );
    let processes = workspace.noted("pids", 2);
    // Until its output is in the log
    thread::sleep(Duration::from_millis(200));
    kill(supervisor(&workspace));
    let killed_at = Instant::now();
    let output = ash.wait_with_output().unwrap();
    assert!(
        killed_at.elapsed() < Duration::from_secs(1),
        "{:?}",
        killed_at.elapsed()
    );
    assert_eq!(output.status.code(), Some(125));
    let out = String::from_utf8(output.stdout).unwrap();
    assert!(out.contains(" lost\nbefore\n"), "{out}");
    assert!(all_gone(&processes, Duration::from_secs(1)));
    let output = workspace.run(&["log", "--json"]);
    assert_eq!(output.json()["data"]["status"], "lost");
}

#[cfg(unix)]
fn kill(process: u32) {
    // SAFETY: takes numbers only. The process belongs to this test.
    unsafe { libc::kill(process as i32, libc::SIGKILL) };
}

#[cfg(windows)]
fn kill(process: u32) {
    let process = process.to_string();
    let result = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &process])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
}

/// A supervisor that hangs is as good as none.
#[cfg(unix)]
#[test]
fn a_supervisor_that_does_not_answer_is_given_up() {
    let workspace = Workspace::new();
    let ash = start(&workspace, &["run", "aid nest pids 60000"]);
    let processes = workspace.noted("pids", 2);
    // SAFETY: takes numbers only. Both processes belong to this test.
    unsafe {
        libc::kill(supervisor(&workspace) as i32, libc::SIGSTOP);
        libc::kill(ash.id() as i32, libc::SIGTERM);
    }
    let start = Instant::now();
    let output = ash.wait_with_output().unwrap();
    assert!(
        start.elapsed() > Duration::from_secs(4),
        "{:?}",
        start.elapsed()
    );
    assert!(
        start.elapsed() < Duration::from_secs(8),
        "{:?}",
        start.elapsed()
    );
    assert_eq!(output.status.code(), Some(125));
    assert!(all_gone(&processes, Duration::from_secs(1)));
}

#[cfg(unix)]
#[test]
fn a_signal_ends_the_command_and_shows_its_output() {
    let workspace = Workspace::new();
    for (run, signal) in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
        .into_iter()
        .enumerate()
    {
        let file = format!("pids{run}");
        let line = format!("aid out before && aid nest {file} 60000 && aid touch after");
        let ash = start(&workspace, &["run", &line]);
        let processes = workspace.noted(&file, 2);
        // SAFETY: takes numbers only. The process belongs to this test.
        unsafe { libc::kill(ash.id() as i32, signal) };
        let output = ash.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(128 + signal));
        let out = String::from_utf8(output.stdout).unwrap();
        assert!(
            out.contains(" interrupted ") && out.contains("before\n"),
            "{out}"
        );
        assert!(all_gone(&processes, Duration::from_millis(500)));
    }
    assert!(!workspace.path("after").exists());
}

/// Those that have not started do not start any more.
#[cfg(unix)]
#[test]
fn a_signal_also_reaches_those_that_wait() {
    let workspace = Workspace::new();
    let args = [
        "run", "--json", "-j", "1", "-C", "a", "-C", "b", "--", "aid", "hold", "../pids", "60000",
    ];
    let ash = start(&workspace, &args);
    workspace.noted("pids", 1);
    // SAFETY: takes numbers only. The process belongs to this test.
    unsafe { libc::kill(ash.id() as i32, libc::SIGINT) };
    let output = ash.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["data"]["exit_code"], 130);
    for result in json["data"]["results"].as_array().unwrap() {
        assert_eq!(
            (&result["status"], &result["exit_code"]),
            (&"interrupted".into(), &130.into())
        );
    }
    assert_eq!(workspace.noted("pids", 1).len(), 1);
}

/// Section 4, point 2
#[test]
fn what_still_holds_the_output_is_ended() {
    let workspace = Workspace::new();
    let output = workspace.aid(&["leave", "pids", "60000"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(output.body().contains("left\n"), "{}", output.out);
    assert!(
        output
            .out
            .contains("ended processes that it had left behind"),
        "{}",
        output.out
    );
    assert!(output.took < Duration::from_secs(2), "{:?}", output.took);
    assert!(!workspace.noted("pids", 1).iter().any(is_running));
}

#[test]
fn what_was_put_in_the_background_goes_on() {
    let workspace = Workspace::new();
    let text = match cfg!(windows) {
        true => "start /b aid hold pids 60000 > hold.log 2>&1",
        false => "aid hold pids 60000 > hold.log 2>&1 &",
    };
    let output = workspace.run(&["run", "--shell", text]);
    assert_eq!(output.exit, 0, "{output:?}");
    let processes = workspace.noted("pids", 1);
    if cfg!(windows) {
        // It has inherited the output of `ash` next to its own.
        assert!(!processes.iter().any(is_running));
        return;
    }
    assert!(
        output
            .out
            .contains("left running in the background: 1 process (group "),
        "{}",
        output.out
    );
    assert!(output.took < Duration::from_secs(1), "{:?}", output.took);
    assert!(processes.iter().all(is_running));
    assert_eq!(workspace.text("hold.log"), "holding\n");
    let output = workspace.run(&["end"]);
    assert!(output.out.contains("(stopped #1 "), "{}", output.out);
    assert!(all_gone(&processes, Duration::ZERO));
}

/// Criterion 53: a daemon that begins a session of its own goes on, but it is
/// known, and ends with the session.
#[cfg(unix)]
#[test]
fn a_daemon_is_found_and_ended() {
    let workspace = Workspace::new();
    // One that is not from `ash`, although it looks the same
    let start = |file: &str| {
        let mut command = workspace.command(&["x"]);
        let path = command.get_envs().find(|(name, _)| *name == "PATH");
        let path = path.unwrap().1.unwrap().to_owned();
        command = std::process::Command::new("sh");
        command.env("PATH", path).current_dir(&workspace.root);
        let line = format!("aid escape {file} 60000 > /dev/null 2>&1 &");
        command.args(["-c", &line]).status().unwrap();
        workspace.noted(file, 1)
    };
    let other = start("others");
    let line =
        |file: &str| format!("aid escape {file} 60000 > {file}.log 2>&1 & sleep 0.3; exit 3");
    let output = workspace.run(&["run", "--shell", &line("first")]);
    let first = workspace.noted("first", 1);
    assert_eq!(output.exit, 3, "{output:?}");
    assert!(output.took < Duration::from_secs(2), "{:?}", output.took);
    let note = format!(
        "in a session of its own: aid (pgid {}); ash end ends it",
        first[0].pid
    );
    assert!(output.out.contains(&note), "{note}: {}", output.out);
    assert!(output.out.contains("ash stop 1\n"), "{}", output.out);
    let status = workspace.run(&["status"]).out;
    let expected = format!("(aid, pgid {})", first[0].pid);
    assert!(status.contains(&expected), "{status}");
    let json = workspace.run(&["status", "--json"]).json();
    assert_eq!(json["data"]["left"][0]["program"], "aid");

    // Each run has its own, and `ash stop` ends those of one.
    workspace.run(&["run", "--shell", &line("second")]);
    let second = workspace.noted("second", 1);
    let output = workspace.run(&["stop", "1"]);
    assert!(
        output.out.contains("ended 1 process that #1 "),
        "{output:?}"
    );
    assert!(all_gone(&first, Duration::ZERO));
    assert!(second.iter().chain(&other).all(is_running));

    // What the daemon starts later belongs to its run, and what `ash` starts in
    // a command does not belong to that command.
    let inner = env!("CARGO_BIN_EXE_ash");
    let text = format!(
        "ASH_SESSION=inner {inner} start srv 'aid hold inner 60000' > /dev/null; \
         (sleep 1; aid escape late 60000) > /dev/null 2>&1 &"
    );
    let output = workspace.run(&["start", "x", "--shell", &text]);
    assert_eq!(output.exit, 0, "{output:?}");
    let late = workspace.noted("late", 1);
    let inner = workspace.noted("inner", 1);
    let status = workspace.run(&["status"]).out;
    assert!(
        status.contains(&format!("(aid, pgid {})", late[0].pid)),
        "{status}"
    );
    assert!(!status.contains("(ash, "), "{status}");
    workspace.run(&["end"]);
    assert!(all_gone(&second, Duration::ZERO) && all_gone(&late, Duration::ZERO));
    assert!(inner.iter().chain(&other).all(is_running), "{status}");
    let mut command = workspace.command(&["end"]);
    command.env("ASH_SESSION", "inner");
    finish(command, "");
    assert!(all_gone(&inner, Duration::ZERO));
    other
        .iter()
        .for_each(|process| ash::process::kill(*process));
}

/// A text for the shell with one process that is meant to go on, and one that is
/// not, each in the background with its output elsewhere. Then it does the rest.
#[cfg(unix)]
fn with_wish(name: &str, rest: &str) -> String {
    format!(
        "env -u ASH_RUN aid hold {name}-kept 60000 > /dev/null 2>&1 &
         aid hold {name}-ended 60000 > /dev/null 2>&1 &
         while [ ! -s {name}-kept ] || [ ! -s {name}-ended ]; do sleep 0.01; done
         {rest}"
    )
}

/// Criterion 86: whatever ends the others, a process that was started without the
/// variable of `ash` goes on, and nothing says that it was ended.
#[cfg(unix)]
#[test]
fn a_process_can_outlive_the_session() {
    let workspace = Workspace::new();
    let mut kept = Vec::new();
    let mut check = |name: &str| {
        let ended = workspace.noted(&format!("{name}-ended"), 1);
        assert!(all_gone(&ended, Duration::from_secs(5)), "{name}");
        kept.extend(workspace.noted(&format!("{name}-kept"), 1));
        assert!(kept.iter().all(is_running), "{name}");
    };
    // It ends with the command, which has nothing else to do.
    let shell = |name: &str| ["run".into(), "--shell".into(), with_wish(name, "")];
    let one = "left running in the background: 1 process (group ";
    let output = workspace.run(&shell("end"));
    assert!(output.out.contains(one), "{}", output.out);
    let status = workspace.run(&["status"]).out;
    assert!(status.contains(" 1 process "), "{status}");
    let output = workspace.run(&["end"]);
    assert!(output.out.contains("(stopped #1 "), "{}", output.out);
    check("end");

    workspace.run(&shell("stop"));
    let output = workspace.run(&["stop", "2"]);
    assert!(
        output.out.contains("ended 1 process that #2 "),
        "{output:?}"
    );
    check("stop");

    // While the command still runs
    let line = with_wish("limit", "aid sleep 60000");
    let args = ["run", "--timeout", "1s", "--detach-after", "off", "--shell"];
    let output = workspace.run(&[&args[..], &[&line]].concat());
    assert_eq!(output.exit, 124, "{output:?}");
    check("limit");
    let line = with_wish("job", "aid sleep 60000");
    workspace.run(&[
        "start",
        "job",
        "--wait-pattern",
        "x",
        "--wait-timeout",
        "1s",
        "--shell",
        &line,
    ]);
    workspace.noted("job-ended", 1);
    let output = workspace.run(&["end"]);
    assert!(output.out.contains("(stopped job #"), "{}", output.out);
    check("job");

    let expiring = |args: &[&str]| {
        let mut command = workspace.command(args);
        command.env("ASH_SESSION_TTL", "1s");
        finish(command, "")
    };
    expiring(&["run", "--shell", &with_wish("time", "")]);
    std::thread::sleep(Duration::from_millis(1200));
    expiring(&["status"]);
    check("time");

    // Nothing is left, so nothing is said.
    let shell = "env -u ASH_RUN aid hold alone 60000 > /dev/null 2>&1 &
                 while [ ! -s alone ]; do sleep 0.01; done";
    let output = workspace.run(&["run", "--shell", shell]);
    assert!(!output.out.contains("left running"), "{}", output.out);
    let status = workspace.run(&["status"]).out;
    assert!(!status.contains("left:"), "{status}");
    let output = workspace.run(&["end"]);
    assert!(!output.out.contains("stopped"), "{}", output.out);
    kept.extend(workspace.noted("alone", 1));
    assert!(kept.iter().all(is_running));
    kept.iter().for_each(|process| ash::process::kill(*process));
}

/// Criterion 86: the wish is for a process in the background that `ash` need not
/// wait for, and one that has no variables at all has none.
#[cfg(unix)]
#[test]
fn a_command_itself_does_not_outlive_its_limit() {
    let workspace = Workspace::new();
    let limited = |args: &[&str]| {
        let options = ["run", "--timeout", "1s", "--detach-after", "off"];
        let output = workspace.run(&[&options, args].concat());
        assert_eq!(output.exit, 124, "{output:?}");
        assert!(output.took < Duration::from_secs(4), "{:?}", output.took);
    };
    let inner = "aid hold direct 60000 > /dev/null 2>&1 & aid hold direct 60000";
    limited(&["--", "env", "-u", "ASH_RUN", "sh", "-c", inner]);
    assert!(all_gone(&workspace.noted("direct", 2), Duration::ZERO));
    limited(&["--shell", "env -u ASH_RUN aid hold waited 60000; aid out x"]);
    assert!(all_gone(&workspace.noted("waited", 1), Duration::ZERO));

    let output = workspace.run(&["run", "--shell", "env -u ASH_RUN aid hold holds 60000 &"]);
    assert!(output.out.contains("still held its output"), "{output:?}");
    assert!(output.took < Duration::from_secs(4), "{:?}", output.took);
    assert!(all_gone(&workspace.noted("holds", 1), Duration::ZERO));

    let shell = "env -i PATH=\"$PATH\" aid hold cleared 60000 > /dev/null 2>&1 &
                 while [ ! -s cleared ]; do sleep 0.01; done";
    let output = workspace.run(&["run", "--shell", shell]);
    assert!(output.out.contains("left running"), "{}", output.out);
    workspace.run(&["end"]);
    assert!(all_gone(&workspace.noted("cleared", 1), Duration::ZERO));
}

/// Nobody waits for a process that has left its group and holds the output.
#[cfg(unix)]
#[test]
fn an_escaped_process_does_not_hold_ash() {
    let workspace = Workspace::new();
    let output = workspace.run(&[
        "run",
        "--shell",
        "aid escape pids 4000 & sleep 0.3; echo end",
    ]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(output.body().ends_with("end\n"), "{}", output.out);
    assert!(
        output.out.contains("in a session of its own: aid (pgid "),
        "{}",
        output.out
    );
    assert!(output.took < Duration::from_secs(2), "{:?}", output.took);
    assert!(all_gone(
        &workspace.noted("pids", 1),
        Duration::from_secs(10)
    ));
}
