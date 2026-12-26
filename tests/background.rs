//! Commands that go on without `ash`: those that take long, and jobs.

mod common;

use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::{Workspace, all_gone, finish, is_running};
use serde_json::Value;

/// The part of a line after some words.
fn after<'a>(text: &'a str, words: &str) -> &'a str {
    let rest = text.split(words).nth(1);
    let rest = rest.unwrap_or_else(|| panic!("{words:?} is not in {text}"));
    rest.split([' ', '`', '\n']).next().unwrap()
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn can_listen(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

// ----- Commands that take long -----

/// Criterion 22
#[test]
fn a_long_command_goes_on_and_nothing_is_lost() {
    let workspace = Workspace::new();
    let line = "aid both && aid sleep 2500 && aid out late && aid fail 7";
    let output = workspace.run(&["run", "-C", "a", "--detach-after", "1s", line]);
    assert_eq!(output.exit, 75, "{output:?}");
    assert!(output.took >= Duration::from_secs(1), "{:?}", output.took);
    assert!(output.took < Duration::from_secs(2), "{:?}", output.took);
    let name = after(&output.out, " DETACHED -> job: ").to_owned();
    assert!(name.starts_with("a-both-"), "{name}");
    // The last 20 lines, and how to go on.
    assert_eq!(
        output
            .body()
            .lines()
            .filter(|line| line.contains("err "))
            .count(),
        10
    );
    for command in ["ash log ", "ash wait ", "ash stop "] {
        assert_eq!(after(&output.out, command), name);
    }

    let waited = workspace.run(&["wait", &name]);
    assert_eq!(waited.exit, 7, "{waited:?}");
    let expected: String = (0..50).map(|n| format!("out {n}\nerr {n}\n")).collect();
    assert_eq!(waited.body(), expected.clone() + "late\n");
    assert_eq!(workspace.log(1), (expected + "late\n").as_bytes());
    let by_number = workspace.run(&["wait", "1"]);
    assert_eq!((by_number.exit, by_number.out), (7, waited.out));
}

/// Criterion 22
#[test]
fn a_short_command_does_not_notice() {
    let workspace = Workspace::new();
    let run = |after: &str| {
        let args = ["run", "--detach-after", after, "aid both; aid fail 3"];
        let output = workspace.run(&args);
        (output.exit, output.body())
    };
    assert_eq!(run("1s"), run("off"));
    assert!(!workspace.run(&["status"]).out.contains("jobs:"));
}

/// Criterion 22: whoever is first, `ash` or the command, the result is right.
#[test]
fn a_thousand_commands_that_end_just_then() {
    const THREADS: usize = 8;
    let workspace = Workspace::new();
    let left = AtomicUsize::new(0);
    thread::scope(|scope| {
        for thread in 0..THREADS {
            let (workspace, left) = (&workspace, &left);
            scope.spawn(move || {
                for round in 0..1000 / THREADS {
                    let millis = 40 + (round * 7 + thread) % 60;
                    let line = format!("aid out start && aid sleep {millis} && aid fail 7 end");
                    let output = workspace.run(&["run", "--detach-after", "80ms", &line]);
                    let run = after(&output.out, "] #");
                    if output.exit == 75 {
                        left.fetch_add(1, Ordering::SeqCst);
                        let output = workspace.run(&["wait", run]);
                        assert_eq!((output.exit, &*output.body()), (7, "start\nend\n"));
                    } else {
                        assert_eq!((output.exit, &*output.body()), (7, "start\nend\n"));
                    }
                    assert_eq!(workspace.log(run.parse().unwrap()), b"start\nend\n");
                }
            });
        }
    });
    let left = left.into_inner();
    println!("{left} of 1000 went to the background");
    assert!((1..1000).contains(&left), "{left}");
}

/// Criterion 23
#[test]
fn the_time_limit_also_holds_in_the_background() {
    let workspace = Workspace::new();
    let line = "aid out before && aid nest pids 60000";
    let args = ["run", "--detach-after", "500ms", "--timeout", "2s", line];
    assert_eq!(workspace.run(&args).exit, 75);
    let processes = workspace.noted("pids", 2);
    // To wait has a limit of its own, and changes nothing.
    let output = workspace.run(&["wait", "1", "--timeout", "300ms"]);
    assert_eq!(output.exit, 75);
    assert!(output.out.contains(" running ("), "{}", output.out);
    assert!(output.out.contains("Stop: `ash stop "), "{}", output.out);
    assert!(processes.iter().all(is_running));
    let output = workspace.run(&["wait", "1"]);
    assert_eq!(output.exit, 124, "{output:?}");
    assert!(output.out.contains(" timeout (2.") || output.out.contains(" timeout (3."));
    assert!(all_gone(&processes, Duration::ZERO));
}

/// Criterion 24
#[test]
fn many_targets_go_on_a_few_at_a_time() {
    let workspace = Workspace::new();
    let mut args = vec!["run".to_owned(), "-j".to_owned(), "2".to_owned()];
    args.extend(["--detach-after".to_owned(), "700ms".to_owned()]);
    for n in 0..8 {
        std::fs::create_dir(workspace.path(&format!("t{n}"))).unwrap();
        args.extend(["-C".to_owned(), format!("t{n}")]);
    }
    args.push("aid hold ../pids 500 && aid touch ../done".to_owned());
    let output = workspace.run(&args);
    assert_eq!(output.exit, 75, "{output:?}");
    assert!(
        output.took < Duration::from_millis(1700),
        "{:?}",
        output.took
    );
    assert!(
        output.out.contains(" QUEUED -> job: t7-hold-"),
        "{}",
        output.out
    );
    let wait = output.out.lines().last().unwrap().trim();
    let wait = wait
        .strip_prefix("Wait:   `ash ")
        .unwrap()
        .trim_end_matches('`');
    assert!(wait.ends_with(" 7 8"), "{wait}");
    let status = workspace.run(&["status"]).out;
    assert!(status.contains(" queued"), "{status}");

    let mut most = 0;
    let start = Instant::now();
    loop {
        let pids = std::fs::read_to_string(workspace.path("pids")).unwrap();
        let pids = pids.lines().map(|pid| pid.parse().unwrap());
        let running = pids
            .map(ash::process::Identity::of)
            .filter(is_running)
            .count();
        most = most.max(running);
        let words: Vec<&str> = wait.split(' ').chain(["--timeout", "1ms"]).collect();
        let output = workspace.run(&words);
        if output.exit != 75 {
            assert_eq!(output.exit, 0, "{output:?}");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(20));
    }
    assert_eq!(most, 2);
    assert_eq!(workspace.noted("pids", 8).len(), 8);
}

/// Criterion 24
#[test]
fn a_failure_and_the_background_are_both_named() {
    let workspace = Workspace::new();
    workspace.put("b/fails", "");
    let shell = "if [ -e fails ]; then echo broken; exit 9; fi; sleep 1";
    let args = ["-C", "a", "-C", "b", "-C", "c", "--detach-after", "300ms"];
    let run =
        |more: &[&str]| workspace.run(&[&["run"], more, &args[..], &["--shell", shell]].concat());
    let output = run(&[]);
    assert_eq!(output.exit, 9, "{output:?}");
    let summary = "[ash] 3 targets: 0 ok, 1 failed (b), 2 in background (a, c)\n      \
                   Failed: `ash log 2`\n      Wait:   `ash wait 1 3`\n";
    assert!(output.out.ends_with(summary), "{}", output.out);
    let json = run(&["--json"]).json();
    assert_eq!(json["next"], serde_json::json!(["ash", "wait", "4", "6"]));
    let results = &json["data"]["results"];
    assert_eq!(json["data"]["exit_code"], 9);
    assert_eq!(
        (&results[0]["status"], &results[0]["exit_code"]),
        (&"detached".into(), &Value::Null)
    );
    assert!(results[0]["job"].as_str().unwrap().starts_with("a-sh-"));
    // However little space there is, the way to go on is there.
    let output = run(&["--max-total-chars", "300"]);
    assert!(output.out.chars().count() <= 300, "{}", output.out);
    assert!(output.out.contains("`ash wait 7 9`"), "{}", output.out);
}

/// Criterion 25
#[test]
fn the_rest_of_a_command_line_still_runs() {
    let workspace = Workspace::new();
    let line = "aid sleep 800 && aid out written > file";
    assert_eq!(
        workspace
            .run(&["run", "--detach-after", "200ms", line])
            .exit,
        75
    );
    assert!(!workspace.path("file").exists());
    assert_eq!(workspace.run(&["wait", "1"]).exit, 0);
    assert_eq!(workspace.text("file"), "written\n");
}

#[test]
fn what_reads_the_input_does_not_go_on_alone() {
    let workspace = Workspace::new();
    let mut command = workspace.command(&["run", "--stdin", "aid sleep 400 && aid cat"]);
    command.env("ASH_DETACH_AFTER", "100ms");
    let output = finish(command, "text\n");
    assert_eq!((output.exit, &*output.body()), (0, "text\n"));
    let output = workspace.run(&["run", "--stdin", "--detach-after", "1s", "aid cat"]);
    assert_eq!(output.exit, 125);
}

#[test]
fn the_same_command_twice_is_mentioned() {
    let workspace = Workspace::new();
    let run = || {
        workspace
            .run(&["run", "--detach-after", "50ms", "aid sleep 2000"])
            .out
    };
    let name = after(&run(), "-> job: ").to_owned();
    let second = run();
    let note = format!("the same command already runs there in the background as {name} #1\n");
    assert!(second.contains(&note), "{second}");
    let output = workspace.run(&["run", "aid out x"]);
    assert!(!output.out.contains("already runs"), "{}", output.out);
    assert_eq!(workspace.run(&["stop", "--all"]).exit, 0);
}

#[test]
fn raw_output_says_apart_that_it_is_not_whole() {
    let workspace = Workspace::new();
    let line = "aid out first && aid sleep 700 && aid out last";
    let output = workspace.run(&["run", "--raw", "--detach-after", "200ms", line]);
    assert_eq!((output.exit, &*output.out), (75, "first\n"));
    assert!(
        output.error.contains("Wait: `ash wait "),
        "{}",
        output.error
    );
    let output = workspace.run(&["wait", "1", "--raw"]);
    assert_eq!((output.exit, &*output.out), (0, "first\nlast\n"));
}

// ----- ash start -----

/// Criterion 26
#[test]
fn the_exit_code_of_a_job_is_kept() {
    let workspace = Workspace::new();
    let output = workspace.run(&["start", "job", "-C", "a", "aid sleep 1000 && aid fail 7"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(output.out.starts_with("[a] #1 ") && output.out.contains(" job: job\n"));
    let status = workspace.run(&["status", "job"]).out;
    assert!(status.starts_with("[ash] job #1: running ("), "{status}");
    assert_eq!(workspace.run(&["wait", "job"]).exit, 7);
    let status = workspace.run(&["status", "job"]).out;
    assert!(status.starts_with("[ash] job #1: exit=7 (1."), "{status}");
    let json = workspace.run(&["status", "1", "--json"]).json();
    assert_eq!(json["data"]["status"], "exited");
    assert_eq!(json["data"]["exit_code"], 7);
    assert_eq!(json["data"]["dir"], workspace.path("a").to_str().unwrap());
}

/// Criterion 26: the same three ways to write a command as with `ash run`
#[test]
fn a_job_takes_the_same_commands() {
    let workspace = Workspace::new();
    let start = |args: &[&str]| workspace.run(&[&["start", "x"], args].concat());
    let output = start(&["--", "aid", "args", "a b", "$HOME", "&&"]);
    assert_eq!(output.exit, 0);
    assert!(
        output.out.contains("\n[a b]\n[$HOME]\n[&&]\n"),
        "{}",
        output.out
    );
    let output = start(&["aid", "args", "--json", "--help"]);
    assert!(
        output.out.contains("\n[--json]\n[--help]\n"),
        "{}",
        output.out
    );
    assert_eq!(start(&["aid out x && aid out y"]).body(), "x\ny\n");
    assert_eq!(start(&["--shell", "aid out \"$((1 + 1))\""]).body(), "2\n");
    let output = start(&["--", "aid out x && aid out y"]);
    assert_eq!(output.exit, 127);
    let hint = "for a command line: ash start x 'aid out x && aid out y'\n";
    assert!(output.out.contains(hint), "{}", output.out);

    for (args, expected) in [
        (
            &["start"][..],
            "a job needs a name before the command: ash start NAME -- PROGRAM",
        ),
        (
            &["start", "--", "aid", "touch", "ran"],
            ": ash start NAME -- aid touch ran\n",
        ),
        (
            &["start", "12", "--", "aid", "touch", "ran"],
            "a job needs a name first",
        ),
        (&["start", "x"], "there is no command to run"),
        (
            &["start", "x", "aid touch ran; echo $X"],
            "ash start x --shell 'aid touch ran; echo $X'\n",
        ),
        (
            &["start", "x", "--wait-pattern", "(", "aid touch ran"],
            "no regular expression",
        ),
        (
            &["start", "x", "--wait-timeout", "3", "aid touch ran"],
            "needs --wait-port, --wait-http or",
        ),
        (
            &["start", "x", "--wait-port", "0", "aid touch ran"],
            "0 is not in 1..=65535",
        ),
        (
            &["start", "x", "-C", "no", "aid touch ran"],
            "no such directory: no",
        ),
    ] {
        let output = workspace.run(args);
        assert_eq!((output.exit, &*output.out), (125, ""), "{args:?}");
        assert!(
            output.error.contains(expected),
            "{args:?}: {}",
            output.error
        );
    }
    assert!(!workspace.path("ran").exists());
}

#[test]
fn a_name_is_free_again_after_its_job() {
    let workspace = Workspace::new();
    assert_eq!(
        workspace.run(&["start", "x", "aid hold pids 60000"]).exit,
        0
    );
    let output = workspace.run(&["start", "x", "aid touch ran"]);
    assert_eq!(output.exit, 125);
    assert!(
        output
            .error
            .contains("x #1 still runs\nto start it anew: ash restart x\nto stop it: ash stop x\n"),
        "{}",
        output.error
    );
    assert!(!workspace.path("ran").exists());
    assert_eq!(workspace.run(&["stop", "x"]).exit, 0);
    assert_eq!(workspace.run(&["start", "x", "aid out second"]).exit, 0);
    assert_eq!(workspace.run(&["log", "x"]).body(), "second\n");
    assert_eq!(workspace.run(&["log", "1"]).body(), "holding\n");

    // Only one of those that come at the same time gets it.
    let calls: Vec<_> = (0..5)
        .map(|_| workspace.command(&["start", "y", "aid sleep 3000"]))
        .map(|mut command| {
            command
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let codes: Vec<_> = calls
        .into_iter()
        .map(|mut call| call.wait().unwrap().code().unwrap())
        .collect();
    assert_eq!(
        codes.iter().filter(|code| **code == 0).count(),
        1,
        "{codes:?}"
    );
    assert_eq!(
        codes.iter().filter(|code| **code == 125).count(),
        4,
        "{codes:?}"
    );
}

/// Criterion 28
#[test]
fn a_job_is_ready_when_its_port_is_open() {
    let workspace = Workspace::new();
    let port = free_port().to_string();
    let start =
        |name: &str, line: &str| workspace.run(&["start", name, "--wait-port", &port, line]);
    let output = start("srv", &format!("aid serve pids {port} 700"));
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(
        output.took >= Duration::from_millis(700),
        "{:?}",
        output.took
    );
    assert!(output.out.contains("[ash] ready after "), "{}", output.out);
    assert!(
        output.out.contains(
            "
starting
"
        ),
        "{}",
        output.out
    );
    assert!(std::net::TcpStream::connect(format!("127.0.0.1:{port}")).is_ok());

    let output = start("other", "aid touch ran");
    assert_eq!(output.exit, 125);
    assert!(
        output.error.contains("is already in use"),
        "{}",
        output.error
    );
    assert!(
        output
            .error
            .contains("it is that of srv #1; to stop it: ash stop 1\n")
    );
    assert!(!workspace.path("ran").exists());
    workspace.run(&["stop", "srv"]);

    // One that ends too early
    let output = start(
        "fails",
        "aid out 'no database' && aid sleep 200 && aid fail 4",
    );
    assert_eq!(output.exit, 4, "{output:?}");
    assert!(output.took < Duration::from_secs(3), "{:?}", output.took);
    assert_eq!(output.body(), "no database\n");
    assert_eq!(start("quits", "aid out bye").exit, 1);

    // One that is not ready goes on.
    let args = [
        "start",
        "slow",
        "--wait-port",
        &port,
        "--wait-timeout",
        "400ms",
        "--json",
    ];
    let output = workspace.run(&[&args[..], &["aid hold pids 60000"]].concat());
    assert_eq!(output.exit, 75);
    let json = output.json();
    let data = &json["data"];
    assert_eq!(
        (&data["ready"], &data["status"]),
        (&false.into(), &"running".into())
    );
    assert_eq!(data["output"], "holding\n");
    let processes = workspace.noted("pids", 2);
    assert_eq!(data["pid"], processes[1].pid);
    assert!(is_running(&processes[1]));
}

#[test]
fn a_job_is_ready_when_it_says_so() {
    let workspace = Workspace::new();
    let port = free_port();
    let line = format!("aid serve pids {port} 300");
    // Without the colours, and also if the line has no end yet.
    let output = workspace.run(&["start", "a", "--wait-pattern", r"^listening on \d+$", &line]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(
        output.out.contains(&format!("\nlistening on {port}\n")),
        "{}",
        output.out
    );
    let shell = "printf 'Continue? '; sleep 60";
    let output = workspace.run(&["start", "b", "--wait-pattern", r"\? $", "--shell", shell]);
    assert_eq!(output.exit, 0, "{output:?}");
    let args = [
        "start",
        "c",
        "--wait-timeout",
        "300ms",
        "--wait-pattern",
        "never",
        "aid hold x 9000",
    ];
    assert_eq!(workspace.run(&args).exit, 75);
}

// ----- ash stop -----

/// Criterion 27
#[test]
fn a_port_is_free_after_the_end_of_its_job() {
    let workspace = Workspace::new();
    let port = free_port();
    let shell = format!("aid serve pids {port} 0 & aid hold pids 60000 & wait");
    let port_option = port.to_string();
    let start = |env: &[(&str, &str)]| {
        let mut command = workspace.command(&[
            "start",
            "srv",
            "--wait-port",
            &port_option,
            "--shell",
            &shell,
        ]);
        command.envs(env.iter().copied());
        let output = finish(command, "");
        assert_eq!(output.exit, 0, "{output:?}");
        assert!(!can_listen(port));
    };
    start(&[]);
    let output = workspace.run(&["stop"]);
    assert_eq!((output.exit, &*output.out), (125, ""));
    assert!(
        output.error.contains("\nash stop srv    # aid serve "),
        "{}",
        output.error
    );
    assert!(!can_listen(port), "it stops nothing without a name");
    let output = workspace.run(&["stop", "srv"]);
    assert_eq!(output.exit, 0);
    assert!(
        output
            .out
            .starts_with("[ash] stopped srv #1, which ran for "),
        "{}",
        output.out
    );
    assert!(can_listen(port));
    assert!(all_gone(&workspace.noted("pids", 2), Duration::ZERO));
    assert!(
        workspace
            .run(&["status", "srv"])
            .out
            .contains(": stopped (")
    );
    assert_eq!(workspace.run(&["wait", "srv"]).exit, 143);
    // Once more is no error.
    let output = workspace.run(&["stop", "srv"]);
    assert_eq!(
        (output.exit, &*output.out),
        (0, "[ash] srv #1 had already ended: stopped\n")
    );

    start(&[]);
    let output = workspace.run(&["end"]);
    assert_eq!(
        output.out,
        "[ash] session=test ended (stopped srv #2)\n[ash] 2 logs stay for 7 days after the run, \
         as in: ash log 2; to delete all: ash end --delete-logs\n"
    );
    assert!(can_listen(port));

    let short = [("ASH_SESSION_TTL", "800ms")];
    start(&short);
    thread::sleep(Duration::from_millis(1000));
    let mut command = workspace.command(&["status"]);
    command.envs(short);
    let _ = finish(command, "");
    let start = Instant::now();
    while !can_listen(port) {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(all_gone(
        &workspace.noted("pids", 6),
        Duration::from_secs(1)
    ));
}

#[test]
fn one_job_of_a_call_can_be_stopped() {
    let workspace = Workspace::new();
    let args = [
        "run",
        "-C",
        "a",
        "-C",
        "b",
        "-C",
        "c",
        "-j",
        "2",
        "--detach-after",
        "300ms",
    ];
    let line = "aid hold pids 1500 && aid touch done";
    assert_eq!(workspace.run(&[&args[..], &[line]].concat()).exit, 75);
    // One that runs, and one that waits for its turn.
    let output = workspace.run(&["stop", "1", "3"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert_eq!(
        output.out.matches("[ash] stopped ").count(),
        2,
        "{}",
        output.out
    );
    let output = workspace.run(&["wait", "1", "2", "3"]);
    assert_eq!(output.exit, 143);
    assert!(
        output.out.contains("3 targets: 1 ok, 2 failed (a, c)\n"),
        "{}",
        output.out
    );
    let is_done = |name: &str| workspace.path(name).join("done").exists();
    assert_eq!(["a", "b", "c"].map(is_done), [false, true, false]);
}

#[test]
fn a_job_has_time_to_clean_up_but_not_for_ever() {
    let workspace = Workspace::new();
    let shell = "trap 'sleep 0.5; echo cleaned; exit 0' TERM; echo set; sleep 60 & wait";
    workspace.run(&["start", "x", "--wait-pattern", "set", "--shell", shell]);
    let output = workspace.run(&["stop", "x"]);
    assert!(output.took < Duration::from_secs(3), "{:?}", output.took);
    assert_eq!(workspace.run(&["log", "x"]).body(), "set\ncleaned\n");
    let shell = "trap '' TERM; echo set; while :; do sleep 0.1; done";
    workspace.run(&["start", "x", "--wait-pattern", "set", "--shell", shell]);
    let output = workspace.run(&["stop", "x", "--grace", "700ms"]);
    assert_eq!(output.exit, 0);
    assert!(
        output.took >= Duration::from_millis(700),
        "{:?}",
        output.took
    );
    assert!(output.took < Duration::from_secs(3), "{:?}", output.took);
    assert!(output.out.contains("stopped x "), "{}", output.out);
}

/// Criterion 27
#[test]
fn what_a_command_has_left_can_be_stopped() {
    let workspace = Workspace::new();
    let shell = "aid hold pids 60000 > hold.log 2>&1 &";
    let output = workspace.run(&["run", "--shell", shell]);
    assert!(output.out.contains("to end: ash stop 1;"), "{}", output.out);
    let processes = workspace.noted("pids", 1);
    let output = workspace.run(&["stop", "1"]);
    assert_eq!(output.exit, 0);
    assert!(
        output.out.contains("ended 1 process that #1 "),
        "{}",
        output.out
    );
    assert!(all_gone(&processes, Duration::ZERO));
}

/// Criterion 27: numbers of processes are used again, and then they belong to
/// somebody else.
#[test]
fn no_signal_goes_to_a_stranger() {
    let workspace = Workspace::new();
    // A stranger does not have the mark of the run.
    workspace.run(&["start", "x", "env -u ASH_RUN aid hold pids 60000"]);
    let processes = workspace.noted("pids", 1);
    let record = workspace.session().join("runs").join("1.json");
    let text = std::fs::read(&record).unwrap();
    let mut changed: Value = serde_json::from_slice(&text).unwrap();
    let later = |value: &mut Value| *value = (value.as_u64().unwrap() + 1).into();
    later(&mut changed["supervisor"]["start_time"]);
    later(&mut changed["groups"][0]["start_time"]);
    std::fs::write(&record, changed.to_string()).unwrap();
    // It is taken for lost, and nothing is there to stop.
    assert_eq!(workspace.run(&["stop", "x"]).exit, 0);
    assert_eq!(workspace.run(&["stop", "--all"]).exit, 0);
    thread::sleep(Duration::from_millis(100));
    assert!(processes.iter().all(is_running));
    std::fs::write(&record, text).unwrap();
    assert_eq!(workspace.run(&["stop", "x"]).exit, 0);
    assert!(all_gone(&processes, Duration::ZERO));
}

/// Nobody looks after such a job any more, but it can still be ended.
#[test]
fn a_job_whose_supervisor_was_killed() {
    let workspace = Workspace::new();
    workspace.run(&["start", "x", "aid nest pids 60000"]);
    let processes = workspace.noted("pids", 2);
    let record = workspace.session().join("runs").join("1.json");
    let record: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    let supervisor = record["supervisor"]["pid"].as_u64().unwrap() as i32;
    // SAFETY: takes numbers only. The process belongs to this test.
    unsafe { libc::kill(supervisor, libc::SIGKILL) };
    let output = workspace.run(&["wait", "x", "--timeout", "5s"]);
    assert_eq!(output.exit, 125, "{output:?}");
    assert!(output.out.contains(" lost\n"), "{}", output.out);
    let status = workspace.run(&["status"]).out;
    assert!(
        status.contains("x #1 lost") && status.contains("left:  #1 "),
        "{status}"
    );
    assert_eq!(workspace.run(&["stop", "x"]).exit, 0);
    assert!(all_gone(&processes, Duration::ZERO));
}

#[test]
fn a_supervisor_that_hangs_does_not_save_its_job() {
    let workspace = Workspace::new();
    workspace.run(&["start", "x", "aid nest pids 60000"]);
    let processes = workspace.noted("pids", 2);
    let record = workspace.session().join("runs").join("1.json");
    let record: Value = serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap();
    let supervisor = record["supervisor"]["pid"].as_u64().unwrap() as i32;
    // SAFETY: takes numbers only. The process belongs to this test.
    unsafe { libc::kill(supervisor, libc::SIGSTOP) };
    let output = workspace.run(&["stop", "x", "--grace", "100ms"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(output.took < Duration::from_secs(5), "{:?}", output.took);
    assert!(all_gone(&processes, Duration::ZERO));
}
