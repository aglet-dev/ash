//! What a server or another long command needs: its new lines, to start it anew,
//! to know when it answers, and how long it has been silent.

mod common;

use std::net::{TcpListener, TcpStream};
use std::time::{Duration, SystemTime};

use common::{Output, Workspace, all_gone, finish};
use serde_json::{Value, json};

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// The number at which `ash log RUN:N-` goes on, if that is in the output.
fn next(output: &Output) -> Option<usize> {
    let rest = output.out.split("ash log 1:").nth(1)?;
    rest.split('-').next()?.parse().ok()
}

// ----- New lines -----

/// Criterion 42
#[test]
fn whoever_follows_the_printed_commands_reads_each_line_once() {
    let workspace = Workspace::new();
    // Each line comes in two pieces, with a moment between them.
    let code = "n=1; while [ $n -le 400 ]; do printf \"line $n \"; [ $((n % 7)) = 0 ] && sleep 0.01; \
                echo \"ends $n\"; n=$((n + 1)); done; printf 'no end'";
    let output = workspace.run(&["start", "srv", "--shell", code]);
    assert!(output.out.contains("new lines: `ash log 1:"), "{output:?}");
    let mut line = 1;
    let mut all = String::new();
    let mut looks = 0;
    loop {
        // Small enough that not all that is new fits each time
        let output = workspace.run(&["log", &format!("1:{line}-"), "--max-chars", "1500"]);
        assert_eq!(output.exit, 0, "{output:?}");
        let body = output.out.lines().skip(2);
        let body = body.filter(|line| !line.starts_with("[ash] "));
        body.for_each(|line| all += &format!("{line}\n"));
        looks += 1;
        match next(&output) {
            Some(next) => line = next,
            None => break,
        }
    }
    let expected: String = (1..=400).map(|n| format!("line {n} ends {n}\n")).collect();
    assert_eq!(all, expected + "no end\n");
    assert!(looks > 5, "{looks}");

    // Everything was read, and the number after the last line is no mistake.
    let output = workspace.run(&["log", "srv:402-"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(
        output.out.ends_with("[ash] nothing new after line 401\n"),
        "{}",
        output.out
    );
    assert_eq!(workspace.run(&["log", "srv:403-"]).exit, 125);
}

/// Criterion 42: a question has no end, but somebody has to see it.
#[test]
fn a_line_without_an_end_is_shown_apart() {
    let workspace = Workspace::new();
    let code = "echo one; echo two; printf 'Name: '; sleep 600";
    workspace.run(&["start", "asks", "--wait-pattern", "Name", "--shell", code]);
    let expected = "one\ntwo\n[ash] line 3 has no end yet: Name: \n";
    for args in [
        &["log", "asks"][..],
        &["log", "1:1-"],
        &["wait", "asks", "--timeout", "10ms"],
    ] {
        let output = workspace.run(args);
        assert!(output.out.contains(expected), "{args:?}: {}", output.out);
        assert_eq!(next(&output), Some(3), "{args:?}: {}", output.out);
    }
    let output = workspace.run(&["log", "1:3-"]);
    assert!(
        output
            .out
            .contains("[ash] nothing new after line 2\n[ash] line 3 has no end yet: Name: \n"),
        "{}",
        output.out
    );
    let json = workspace.run(&["wait", "asks", "--timeout", "10ms", "--json"]);
    assert_eq!(json.json()["data"]["results"][0]["next_line"], 3);
    assert_eq!(
        workspace.run(&["status", "asks", "--json"]).json()["data"]["next_line"],
        3
    );
}

/// Criterion 42: the numbers count from the start of the job.
#[test]
fn numbers_of_lines_stay_when_the_log_begins_anew() {
    let workspace = Workspace::new();
    // More than twice as much as one file has
    let line = "x".repeat(990);
    let code = format!("awk 'BEGIN {{ for (n = 1; n <= 120000; n++) print n, \"{line}\" }}'");
    workspace.run(&["start", "loud", "--shell", &code]);
    assert_eq!(workspace.run(&["wait", "loud", "--json"]).exit, 0);
    let shown = |range: &str, option: Option<&str>| {
        let output = workspace.run(&[&["log", range][..], option.as_slice()].concat());
        assert_eq!(output.exit, 0, "{output:?}");
        output.out
    };
    let first = |line: &str| line.split(' ').next().unwrap().parse().unwrap();
    let numbers = |text: String| -> Vec<usize> { text.lines().map(first).collect() };
    let last = shown("1:119999-120000", Some("--raw"));
    assert_eq!(numbers(last), [119_999, 120_000]);
    // In the older file
    let older = shown("1:60000-60002", None);
    let is_line = |line: &&str| line.starts_with('6');
    let older: Vec<usize> = older.lines().filter(is_line).map(first).collect();
    assert_eq!(older, [60_000, 60_001, 60_002]);
    let text = shown("1:100-105", None);
    assert!(
        text.contains("[ash] lines 100-105 are gone, because the log has begun anew\n"),
        "{text}"
    );
    assert!(!text.contains("nothing new"), "{text}");
    let raw = workspace.run(&["log", "1:100-105", "--raw"]);
    assert_eq!((raw.exit, &*raw.out), (0, ""));
    assert!(raw.error.contains("lines 100-105 are gone"), "{raw:?}");
    let json = workspace.run(&["log", "1:100-105", "--json"]).json();
    let data = &json["data"];
    assert_eq!(
        (&data["start"], &data["output"]),
        (&Value::Null, &json!(""))
    );
    let first = data["first_line"].as_u64().unwrap();
    assert!((1_000..60_000).contains(&first), "{json}");
    // All of it as it came is all that is still there.
    let raw = workspace.run(&["log", "1", "--raw"]);
    assert_eq!(raw.out.lines().count() as u64, 120_001 - first);
    assert!(raw.out.starts_with(&format!("{first} xxx")));
}

/// What stands in the older part is missing in the result, which has to say so.
#[test]
fn a_result_tells_what_is_in_the_older_part_of_the_log() {
    let workspace = Workspace::new();
    for (name, exit) in [("fails", 4), ("works", 0)] {
        let code = format!("yes 'error: boom' | head -c 52428800; echo; echo last; exit {exit}");
        workspace.run(&["start", name, "--shell", &code]);
        let output = workspace.run(&["wait", name]);
        assert_eq!(output.exit, exit, "{output:?}");
        let body = output.out.lines().skip(1);
        let body: Vec<&str> = body
            .filter(|line| !line.starts_with("[ash] Command"))
            .collect();
        assert!(body[0].starts_with("[ash: lines 1-"), "{}", output.out);
        assert!(body.contains(&"last"), "{}", output.out);
        assert!(output.out.contains("Full log: ash log "), "{}", output.out);
        let json = workspace.run(&["wait", name, "--json"]).json();
        assert_eq!(json["data"]["results"][0]["truncated"], true, "{name}");
    }
}

/// `ash.run` keeps both streams apart, and the log only gets whole lines.
#[test]
fn a_command_of_a_script_that_goes_on_is_followed_as_well() {
    let workspace = Workspace::new();
    let code = "const r = await ash.run({ shell: 'echo a; printf Name:; sleep 600' }, \
                { detachAfterMs: 1000 }); return r.jobId;";
    let output = workspace.run(&["eval", code]);
    assert_eq!(output.exit, 0, "{output:?}");
    for args in [&["log", "1"][..], &["status", "1"]] {
        let output = workspace.run(args);
        let expected = "[ash] line 2 has no end yet: Name:\n";
        assert!(output.out.contains(expected), "{args:?}: {}", output.out);
    }
    let logs = workspace.session().join("logs");
    let age = |name: &str, seconds: u64| {
        let file = std::fs::File::options().append(true).open(logs.join(name));
        let time = SystemTime::now() - Duration::from_secs(seconds);
        file.unwrap().set_modified(time).unwrap();
    };
    age("1.log", 95);
    age("1.err.log", 95);
    assert!(!workspace.run(&["status"]).out.contains("no output"));
    age("1.out.log", 40);
    let status = workspace.run(&["status"]).out;
    assert!(status.contains("(no output for 40."), "{status}");
}

// ----- ash restart -----

/// Criterion 43
#[test]
fn a_server_starts_anew_as_it_was() {
    let workspace = Workspace::new();
    let port = free_port().to_string();
    workspace.run(&["use", "a", "--env", "WHO=first"]);
    let line = format!("aid env WHO && aid serve pids {port} 200");
    let start = ["start", "srv", "--wait-port", &port, &line];
    assert_eq!(workspace.run(&start).exit, 0);
    // What the session has now does not count.
    workspace.run(&["use", "b", "--env", "WHO=second"]);
    std::fs::rename(workspace.path("a/pids"), workspace.path("old")).unwrap();

    let output = workspace.run(&["restart", "srv"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(output.out.starts_with("[a] #2 "), "{}", output.out);
    assert!(
        output.out.contains("[ash] stopped srv #1, which ran for "),
        "{}",
        output.out
    );
    assert!(output.out.contains("[ash] ready after "), "{}", output.out);
    assert!(output.out.contains("\nWHO=first\n"), "{}", output.out);
    assert!(all_gone(&workspace.noted("old", 1), Duration::ZERO));
    assert!(TcpStream::connect(format!("127.0.0.1:{port}")).is_ok());
    let old = workspace.run(&["restart", "1"]);
    assert_eq!(old.exit, 125);
    assert!(old.error.contains("srv is now #2"), "{}", old.error);

    // One that has ended only starts.
    workspace.run(&["stop", "srv"]);
    let output = workspace.run(&["restart", "srv", "--json"]);
    assert_eq!(output.exit, 0, "{output:?}");
    let data = &output.json()["data"];
    assert_eq!((&data["run"], &data["stopped_run"]), (&json!(3), &json!(2)));
    assert_eq!(data["ready"], true);
}

/// The variables of the shell are not kept, so somebody has to give them again.
#[test]
fn a_variable_of_the_caller_that_is_missing_is_named() {
    let workspace = Workspace::new();
    let mut command = workspace.command(&["start", "srv", "aid hold pids 60000"]);
    command.env("PORT", "a-value");
    assert_eq!(finish(command, "").exit, 0);
    let output = workspace.run(&["restart", "srv"]);
    assert_eq!(output.exit, 0, "{output:?}");
    let expected = "[ash] whoever started it had PORT, which is not set now; if the job needs it: \
                    PORT=VALUE ash restart srv\n";
    assert!(output.out.contains(expected), "{}", output.out);
    assert!(!output.out.contains("a-value"));
    let record = std::fs::read_to_string(workspace.session().join("runs/1.json")).unwrap();
    assert!(record.contains("PORT") && !record.contains("a-value"));
    let output = workspace.run(&["restart", "srv"]);
    assert!(!output.out.contains("PORT"), "{}", output.out);
}

/// Criterion 43
#[test]
fn nothing_is_stopped_that_could_not_start_again() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("gone")).unwrap();
    let env = workspace.put("vars", "A=1\n");
    let hold = "aid hold pids 60000";
    workspace.run(&["start", "dir", "-C", "gone", "aid hold ../pids 60000"]);
    workspace.run(&["start", "vars", "--env-file", "vars", hold]);
    let processes = workspace.noted("pids", 2);
    std::fs::rename(workspace.path("gone"), workspace.path("moved")).unwrap();
    std::fs::write(env, "A=$B\n").unwrap();
    for (name, problem) in [("dir", "no such directory"), ("vars", "vars, line 1: ")] {
        let output = workspace.run(&["restart", name]);
        assert_eq!(output.exit, 125, "{output:?}");
        assert!(output.error.contains(problem), "{}", output.error);
        assert!(!output.error.contains("$B"), "{}", output.error);
    }
    assert!(processes.iter().all(common::is_running));

    // A run in the foreground is no job, and one that went to the background is.
    workspace.aid(&["out", "x"]);
    let output = workspace.run(&["restart", "3"]);
    assert_eq!(output.exit, 125);
    assert!(output.error.contains("ash again 3"), "{}", output.error);
    let output = workspace.run(&["run", "--detach-after", "50ms", hold]);
    assert_eq!(output.exit, 75, "{output:?}");
    let output = workspace.run(&["restart", "4"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(output.out.contains("[ash] stopped "), "{}", output.out);
    let nothing = workspace.run(&["restart"]);
    assert_eq!(nothing.exit, 125);
    assert!(
        nothing.error.contains("ash restart dir"),
        "{}",
        nothing.error
    );
}

/// Criterion 43
#[test]
fn a_job_that_does_not_start_again_says_what_has_become_of_the_old_one() {
    let workspace = Workspace::new();
    let port = free_port();
    workspace.put("go", "");
    let line = format!("test -e go && aid serve pids {port} 0");
    let port = port.to_string();
    workspace.run(&["start", "srv", "--wait-port", &port, &line]);
    std::fs::remove_file(workspace.path("go")).unwrap();
    let output = workspace.run(&["restart", "srv"]);
    assert_eq!(output.exit, 1, "{output:?}");
    assert!(
        output.out.contains("[ash] stopped srv #1"),
        "{}",
        output.out
    );
    assert!(output.out.contains("[ash] ended "), "{}", output.out);

    // Another program takes the port in the meantime.
    workspace.put("go", "");
    assert_eq!(workspace.run(&["restart", "srv"]).exit, 0);
    workspace.run(&["stop", "srv"]);
    let _other = TcpListener::bind(format!("127.0.0.1:{port}")).unwrap();
    let output = workspace.run(&["restart", "srv"]);
    assert_eq!(output.exit, 125, "{output:?}");
    assert!(
        output
            .error
            .contains("is stopped, and nothing runs in its place: port "),
        "{}",
        output.error
    );
}

// ----- --wait-http -----

/// Criterion 45
#[test]
fn a_server_is_ready_when_it_answers_well() {
    let workspace = Workspace::new();
    let port = free_port();
    let url = format!("http://127.0.0.1:{port}/health?a=b");
    // It hangs once, which must not keep the others from being asked.
    for (name, answers) in [("fails", "503 404 302"), ("hangs", "hang 200")] {
        let line = format!("aid http {port} {answers}");
        let output = workspace.run(&["start", name, "--wait-http", &url, &line]);
        assert_eq!(output.exit, 0, "{output:?}");
        assert!(output.out.contains("[ash] ready after "), "{}", output.out);
        let log = String::from_utf8(workspace.run(&["log", name, "--raw"]).out.into()).unwrap();
        assert!(log.starts_with("GET /health?a=b HTTP/1.1\n"), "{log}");
        assert_eq!(
            log.lines().count(),
            answers.matches(' ').count() + usize::from(name == "fails")
        );
        workspace.run(&["stop", name]);
    }
}

/// Criterion 45
#[test]
fn a_server_that_never_answers_well_keeps_nobody() {
    let workspace = Workspace::new();
    for (answer, note) in [
        ("hang", " has not answered"),
        ("500", " has answered with 500"),
    ] {
        let port = free_port();
        let url = format!("http://localhost:{port}/");
        let line = format!("aid http {port} {answer}");
        let start = [
            "start",
            "srv",
            "--wait-http",
            &url,
            "--wait-timeout",
            "700ms",
            &line,
        ];
        let output = workspace.run(&start);
        assert_eq!(output.exit, 75, "{output:?}");
        assert!(
            output.took >= Duration::from_millis(700),
            "{:?}",
            output.took
        );
        assert!(output.took < Duration::from_secs(3), "{:?}", output.took);
        assert!(
            output.out.contains(&format!("; {url}{note}\n")),
            "{}",
            output.out
        );
        // Its port was taken before.
        let output = workspace.run(&["start", "other", "--wait-http", &url, "aid touch ran"]);
        assert_eq!(output.exit, 125, "{output:?}");
        assert!(
            output.error.contains("is already in use"),
            "{}",
            output.error
        );
        workspace.run(&["stop", "srv"]);
    }
    for url in ["https://localhost/", "http://example.com/", "localhost:80"] {
        let output = workspace.run(&["start", "srv", "--wait-http", url, "aid touch ran"]);
        assert_eq!(output.exit, 125, "{output:?}");
    }
    assert!(!workspace.path("ran").exists());

    let port = free_port();
    let code = format!(
        "const job = await ash.start('a', ['aid', 'http', '{port}', '503', '200'],
  {{ waitHttp: 'http://127.0.0.1:{port}/' }});
await ash.stop('a');
try {{
  await ash.start('b', ['aid', 'http', '{port}', '503'],
    {{ waitHttp: 'http://127.0.0.1:{port}/', waitTimeoutMs: 300 }});
}} catch (error) {{ return [job.status, error.code, error.message]; }}"
    );
    let output = finish(workspace.command(&["eval", "-"]), &code);
    let value: Value = serde_json::from_str(&output.out).unwrap();
    assert_eq!(
        (&value[0], &value[1]),
        (&json!("running"), &json!("not_ready"))
    );
    assert!(
        value[2]
            .as_str()
            .unwrap()
            .contains(" has answered with 503"),
        "{value}"
    );
}

// ----- Silence -----

/// Criterion 47
#[test]
fn a_command_that_prints_nothing_says_for_how_long() {
    let workspace = Workspace::new();
    for name in ["quiet", "busy"] {
        workspace.run(&["start", name, "aid hold pids 60000"]);
    }
    let processes = workspace.noted("pids", 2);
    // As if it had printed something for the last time 95 seconds ago
    let log = std::fs::File::options()
        .append(true)
        .open(workspace.session().join("logs/1.log"))
        .unwrap();
    log.set_modified(SystemTime::now() - Duration::from_secs(95))
        .unwrap();
    let status = workspace.run(&["status"]).out;
    assert!(status.contains("quiet #1 running "), "{status}");
    assert_eq!(
        status.matches("(no output for 1m35s)").count(),
        1,
        "{status}"
    );
    let one = workspace.run(&["status", "quiet"]).out;
    assert!(one.contains(", no output for 1m35s\n"), "{one}");
    let output = workspace.run(&["wait", "quiet", "busy", "--timeout", "10ms"]);
    assert_eq!(output.exit, 75);
    assert_eq!(
        output.out.matches("[ash] no output for 1m35s\n").count(),
        1,
        "{}",
        output.out
    );
    let json = workspace.run(&["status", "--json"]).json();
    let silent = |index: usize| json["data"]["jobs"][index]["silent_ms"].as_u64().unwrap();
    assert!(silent(0) < 30_000 && silent(1) >= 95_000, "{json}");
    assert!(processes.iter().all(common::is_running));
}
