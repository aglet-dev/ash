//! Calls that get in each other's way, and other rare cases.

mod common;

use std::fs;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use ash::process::Identity;
use common::{Output, Workspace, all_gone, finish, is_running};
use serde_json::Value;

/// Runs `ash` in another thread.
fn at_the_same_time<T: Send>(
    workspace: &Workspace,
    args: &[&str],
    meanwhile: impl FnOnce() -> T,
) -> (Output, T) {
    thread::scope(|scope| {
        let call = scope.spawn(|| workspace.run(args));
        let result = meanwhile();
        (call.join().unwrap(), result)
    })
}

/// Waits until the file is there.
fn wait_for(workspace: &Workspace, name: &str) {
    let start = Instant::now();
    while !workspace.path(name).exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "{name}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn record(workspace: &Workspace, run: u64) -> Value {
    let path = workspace.session().join("runs").join(format!("{run}.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// Numbers begin anew once the session is deleted, and must not be mixed up.
#[test]
fn a_call_that_waits_does_not_take_the_result_of_another_run() {
    let workspace = Workspace::new();
    workspace.run(&["start", "old", "--", "aid", "hold", "old", "60000"]);
    let (waited, ()) = at_the_same_time(&workspace, &["wait", "1"], || {
        thread::sleep(Duration::from_millis(300));
        workspace.run(&["end", "--delete-logs"]);
        let new = workspace.run(&["run", "--", "aid", "fail", "9", "NEW"]);
        assert!(new.exit == 9 && new.out.contains("] #1 "), "{new:?}");
    });
    assert_eq!((waited.exit, &*waited.out), (125, ""), "{waited:?}");
    assert!(
        waited.error.contains("the session was deleted"),
        "{waited:?}"
    );

    // The same for a call that runs a command
    let (first, second) = at_the_same_time(
        &workspace,
        &["run", "--", "aid", "hold", "run", "60000"],
        || {
            wait_for(&workspace, "run");
            workspace.run(&["end", "--delete-logs"]);
            workspace.aid(&["out", "SECOND"])
        },
    );
    assert!(second.out.contains("SECOND"));
    assert_ne!(first.exit, 0);
    assert!(!first.out.contains("SECOND"), "{first:?}");
    assert!(
        first.out.contains("the session was deleted meanwhile"),
        "{first:?}"
    );
}

/// A session that only ends keeps what other calls wait for.
#[test]
fn a_call_that_waits_gets_what_was_printed_until_the_end() {
    let workspace = Workspace::new();
    let line = "aid out before && aid hold run 60000";
    let (first, ()) = at_the_same_time(&workspace, &["run", line], || {
        wait_for(&workspace, "run");
        let waiting = || workspace.run(&["wait", "1"]);
        let (waited, ended) = thread::scope(|scope| {
            let waited = scope.spawn(waiting);
            thread::sleep(Duration::from_millis(200));
            let ended = workspace.run(&["end"]);
            (waited.join().unwrap(), ended)
        });
        assert!(ended.out.contains("(stopped #1 "), "{ended:?}");
        assert_eq!(waited.exit, 143, "{waited:?}");
        assert!(waited.out.contains("before\n"), "{waited:?}");
    });
    assert_eq!(first.exit, 143, "{first:?}");
    assert!(first.out.contains("before\n"), "{first:?}");
    assert!(workspace.run(&["log", "1"]).out.contains("before\n"));
}

/// A supervisor that still ends its command touches nothing of the session that
/// has taken the place of its own.
#[test]
fn a_new_session_is_not_mixed_with_the_old_one() {
    for (args, new) in [
        (&["end"][..], "new #2"),
        (&["end", "--delete-logs"], "new #1"),
    ] {
        is_not_mixed(args, new);
    }
}

fn is_not_mixed(end: &[&str], title: &str) {
    let workspace = Workspace::new();
    let slow = "trap 'sleep 1; exit 0' TERM; echo > slow; while :; do sleep 0.05; done";
    workspace.run(&["start", "old", "--shell", slow]);
    wait_for(&workspace, "slow");
    let (ended, ()) = at_the_same_time(&workspace, end, || {
        thread::sleep(Duration::from_millis(300));
        workspace.run(&["start", "new", "--", "aid", "hold", "new", "60000"]);
    });
    assert_eq!(ended.exit, 0, "{ended:?}");
    let status = workspace.run(&["status"]);
    let running = format!("jobs:  {title} running");
    assert!(status.out.contains(&running), "{}", status.out);
    let new = workspace.noted("new", 1);
    assert!(is_running(&new[0]));
    assert!(
        workspace
            .run(&["stop", "new"])
            .out
            .contains(&format!("stopped {title}"))
    );
    assert!(all_gone(&new, Duration::ZERO));
}

/// The next folder often gets the number of one that was just deleted.
#[test]
fn a_folder_is_not_taken_for_an_earlier_one() {
    use ash::process::{file_id, folder_id};

    let workspace = Workspace::new();
    let path = workspace.path("again");
    let mut ids = std::collections::HashSet::new();
    for _ in 0..20 {
        std::fs::create_dir(&path).unwrap();
        let id = folder_id(&path).unwrap();
        assert_eq!(file_id(&std::fs::File::open(&path).unwrap()), Some(id));
        assert_ne!(id.2, 0, "when it was created is not known");
        assert!(ids.insert(id), "{ids:?}");
        std::fs::remove_dir(&path).unwrap();
        // The system counts time in steps of up to 10 ms.
        thread::sleep(Duration::from_millis(11));
    }
}

#[test]
fn many_calls_that_run_and_end_do_not_fail() {
    let workspace = Workspace::new();
    let results: Vec<Output> = thread::scope(|scope| {
        let run = |n: usize| match n % 12 {
            5 => workspace.run(&["end"]),
            11 => workspace.run(&["end", "--delete-logs"]),
            _ => workspace.aid(&["fail", "3", "text"]),
        };
        let calls: Vec<_> = (0..36).map(|n| scope.spawn(move || run(n))).collect();
        calls.into_iter().map(|call| call.join().unwrap()).collect()
    });
    for (n, result) in results.iter().enumerate() {
        if n % 6 == 5 {
            assert_eq!(result.exit, 0, "{result:?}");
            continue;
        }
        // It has run, or was ended, and says so if its output is gone.
        let is_ended = result.out.contains("the session was ended")
            || result.out.contains("the session was deleted")
            || result.exit == 143;
        assert!(is_ended || result.exit == 3, "{result:?}");
        assert!(is_ended || result.out.contains("text"), "{result:?}");
    }
}

/// What a process has started after its command had ended belongs to it too.
#[test]
fn later_descendants_end_with_the_others() {
    for end in [&["stop", "1"][..], &["end"]] {
        let workspace = Workspace::new();
        let text = "(sleep 0.4; aid hold pids 60000 & sleep 0.2) > /dev/null 2>&1 &";
        let output = workspace.run(&["run", "--shell", text]);
        assert!(
            output.out.contains("left running in the background"),
            "{output:?}"
        );
        let processes = workspace.noted("pids", 1);
        thread::sleep(Duration::from_millis(500));
        assert!(is_running(&processes[0]));
        let status = workspace.run(&["status"]);
        assert!(status.out.contains("1 process"), "{}", status.out);
        workspace.run(end);
        assert!(all_gone(&processes, Duration::from_secs(5)), "{end:?}");
    }
}

/// While one part of a pipeline waits for a file, the time can run out.
#[test]
fn nothing_starts_after_the_time_limit() {
    let workspace = Workspace::new();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(workspace.path("fifo"))
            .status()
            .unwrap()
            .success()
    );
    let line = "aid cat < fifo | aid touch started | aid sleep 60000";
    let output = workspace.run(&["run", "--timeout", "300ms", line]);
    assert_eq!(output.exit, 124, "{output:?}");
    assert!(output.took < Duration::from_secs(2), "{:?}", output.took);
    assert!(!workspace.path("started").exists());
}

/// Nor does a job that waits for one keep others from using the session.
#[test]
fn a_job_that_cannot_start_yet_blocks_nobody() {
    let workspace = Workspace::new();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(workspace.path("fifo"))
            .status()
            .unwrap()
            .success()
    );
    let started = workspace.run(&["start", "waits", "aid cat < fifo"]);
    assert_eq!(started.exit, 0, "{started:?}");
    assert!(started.took < Duration::from_secs(2), "{:?}", started.took);
    let output = workspace.aid(&["out", "x"]);
    assert!(output.took < Duration::from_secs(1), "{:?}", output.took);
    let output = workspace.run(&["stop", "waits"]);
    assert!(output.out.contains("stopped waits #1"), "{output:?}");
}

/// Such as a program that has started an agent with `nohup` or a shell with a
/// `trap`.
#[test]
fn signals_that_are_ignored_outside_do_not_protect_a_job() {
    let workspace = Workspace::new();
    let mut command = workspace.command(&["-c"]);
    let ash = command.get_program().to_owned();
    let mut shell = std::process::Command::new("sh");
    shell
        .args([
            "-c",
            "trap '' TERM USR1 HUP INT; \"$0\" start srv -- aid hold pids 60000",
        ])
        .arg(ash);
    shell.current_dir(&workspace.root).stdin(Stdio::null());
    for (name, value) in command.get_envs() {
        match value {
            Some(value) => shell.env(name, value),
            None => shell.env_remove(name),
        };
    }
    command = shell;
    assert_eq!(finish(command, "").exit, 0);
    let processes = workspace.noted("pids", 1);
    let output = workspace.run(&["stop", "srv"]);
    assert!(output.out.contains("stopped srv #1"), "{output:?}");
    assert!(output.took < Duration::from_secs(3), "{:?}", output.took);
    assert!(all_gone(&processes, Duration::ZERO));
}

/// If `ash` is told to stop while it leaves a command, that is no job.
#[test]
fn a_signal_while_a_command_goes_to_the_background() {
    let workspace = Workspace::new();
    let mut command = workspace.command(&[
        "run",
        "--detach-after",
        "400ms",
        "--",
        "aid",
        "hold",
        "pids",
        "60000",
    ]);
    let child = command.stdout(Stdio::piped()).spawn().unwrap();
    let processes = workspace.noted("pids", 1);
    let supervisor = record(&workspace, 1)["supervisor"]["pid"].as_u64().unwrap();
    let supervisor = Identity::of(supervisor as u32);
    // It answers late.
    assert!(ash::process::signal(supervisor, libc::SIGSTOP));
    thread::sleep(Duration::from_millis(700));
    assert!(ash::process::signal(
        Identity::of(child.id()),
        libc::SIGTERM
    ));
    thread::sleep(Duration::from_millis(100));
    assert!(ash::process::signal(supervisor, libc::SIGCONT));
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert_eq!(output.status.code(), Some(128 + libc::SIGTERM), "{text}");
    assert!(text.contains(" interrupted ("), "{text}");
    assert!(all_gone(&processes, Duration::ZERO));
}

/// The one that comes too late must not say that nothing runs.
#[test]
fn two_calls_start_a_job_anew() {
    let workspace = Workspace::new();
    workspace.run(&["start", "srv", "aid hold pids 60000"]);
    for _ in 0..5 {
        let restart = || workspace.run(&["restart", "srv"]);
        let outputs = thread::scope(|scope| {
            [scope.spawn(restart), scope.spawn(restart)].map(|call| call.join().unwrap())
        });
        assert!(outputs.iter().any(|output| output.exit == 0), "{outputs:?}");
        for output in outputs.iter().filter(|output| output.exit != 0) {
            // The other one was first, or has stopped the one of this call.
            assert!([125, 143].contains(&output.exit), "{output:?}");
            assert!(!output.error.contains("nothing runs"), "{output:?}");
        }
        let status = workspace.run(&["status", "srv"]).out;
        assert!(status.contains(": running ("), "{status}");
    }
}
