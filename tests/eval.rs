//! `ash eval`: scripts that run commands.

mod common;

use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use common::{Output, Workspace, all_gone, finish};
use serde_json::{Value, json};

/// Runs a script that comes from the standard input.
fn script(workspace: &Workspace, options: &[&str], code: &str) -> Output {
    let command = workspace.command(&[&["eval", "-"], options].concat());
    finish(command, code)
}

fn returned(output: &Output) -> Value {
    assert_eq!(output.exit, 0, "{output:?}");
    serde_json::from_str(&output.out).unwrap_or_else(|_| panic!("{output:?}"))
}

/// Criterion 32
#[test]
fn a_script_filters_the_results_of_many_commands() {
    let workspace = Workspace::new();
    for name in ["a", "b", "c"] {
        workspace.run(&["bind", name, name]);
    }
    let code = r"
const results = await Promise.all(ash.slots().map(async ({ name }) => {
  const r = await ash.run(['aid', name === 'b' ? 'fail' : 'args', '3'], { slot: name });
  return { name, code: r.code, slot: r.slot, lines: r.stdout.split('\n').filter(Boolean) };
}));
return results.filter(r => r.code !== 0 || r.name === 'c');
";
    let output = script(&workspace, &[], code);
    let expected = json!([
        { "name": "b", "code": 3, "slot": "b", "lines": [] },
        { "name": "c", "code": 0, "slot": "c", "lines": ["[3]"] },
    ]);
    assert_eq!(returned(&output), expected);
    // In the order of the script, and nothing else
    assert!(
        output.out.starts_with(r#"[{"name":"b","code":3,"#),
        "{}",
        output.out
    );
    assert_eq!(output.error, "");
}

/// Criterion 32: no more than `-j` run at the same time.
#[test]
fn commands_wait_for_their_turn() {
    let workspace = Workspace::new();
    // Each notes when it starts and when it ends.
    let code = r"
const runs = Array.from({ length: 10 }, (_, n) =>
  ash.run(`aid note times start && aid sleep 300 && aid note times end`));
return (await Promise.all(runs)).map(r => r.code);
";
    for (options, limit) in [(&[][..], 4), (&["-j", "2"], 2)] {
        let output = script(&workspace, options, code);
        assert_eq!(returned(&output), json!(vec![0; 10]));
        let (mut running, mut most) = (0, 0);
        for line in workspace.text("times").lines() {
            running += if line == "start" { 1 } else { -1 };
            most = most.max(running);
        }
        assert_eq!((running, most), (0, limit));
        std::fs::remove_file(workspace.path("times")).unwrap();
    }
}

/// Criterion 33
#[test]
fn a_script_ends_at_its_time_limit() {
    let workspace = Workspace::new();
    for (code, stopped) in [
        ("while (true) {}", 0),
        (
            "const f = async () => { while (true) await null; }; await f();",
            0,
        ),
        (
            "try { await ash.run(['aid', 'hold', 'pids', '30000']); } finally { console.log('no'); }",
            1,
        ),
        (
            "await ash.start('srv', ['aid', 'hold', 'pids', '30000']); while (true) {}",
            1,
        ),
        ("return { toJSON() { while (true) {} } };", 0),
    ] {
        let code = format!("console.log('before');\n{code}");
        let output = script(&workspace, &["--timeout", "1", "--json"], &code);
        assert_eq!(output.exit, 124, "{code}: {output:?}");
        let time = output.took.as_millis();
        assert!((950..4000).contains(&time), "{code}: {time}");
        let json = output.json();
        assert_eq!(json["error"]["code"], "script_timeout", "{code}");
        assert_eq!(json["data"]["exit_code"], 124);
        assert_eq!(json["data"]["console"], "before\n", "{code}");
        assert_eq!(
            json["data"]["stopped"].as_array().unwrap().len(),
            stopped,
            "{code}"
        );
    }
    let processes = workspace.noted("pids", 2);
    assert!(all_gone(&processes, Duration::ZERO));
}

/// Criterion 33: the limit of one command is not that of the script.
#[test]
fn a_command_ends_at_its_own_time_limit() {
    let workspace = Workspace::new();
    let code = "
const slow = await ash.run(['aid', 'sleep', '30000'], { timeoutMs: 200 });
const fast = await ash.run(['aid', 'out', 'x'], { timeoutMs: 20000 });
return [slow.code, slow.status, fast.code];
";
    let output = script(&workspace, &[], code);
    assert_eq!(returned(&output), json!([124, "timeout", 0]));
    assert!(output.took < Duration::from_secs(4), "{:?}", output.took);
}

/// Criterion 34
#[test]
fn what_a_command_does_is_a_value_and_no_exception() {
    let workspace = Workspace::new();
    let code = r"
const fields = ({ code, status, stdout, stderr, truncated, jobId }) =>
  ({ code, status, stdout, stderr, truncated, jobId });
return [
  fields(await ash.run('aid out a && aid err b && aid fail 7')),
  (await ash.run(['no-such-program'])).code,
  (await ash.run(['no-such-program'])).notes,
  (await ash.run({ shell: 'kill -9 $$' })).signal,
];
";
    let output = script(&workspace, &[], code);
    let expected = json!([
        {
            "code": 7, "status": "exited", "stdout": "a\n", "stderr": "b\n",
            "truncated": false, "jobId": null,
        },
        127,
        ["command not found: no-such-program"],
        "SIGKILL",
    ]);
    assert_eq!(returned(&output), expected);
    // Both streams are in the log.
    let log = String::from_utf8(workspace.log(1)).unwrap();
    let mut lines: Vec<&str> = log.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["a", "b"]);
    let output = workspace.run(&["log", "1"]);
    assert!(
        output.out.contains("\na\n") && output.out.contains("\nb\n"),
        "{}",
        output.out
    );
}

/// Criterion 34: a command has the same three forms as on the command line.
#[test]
fn the_form_of_a_command_decides_how_it_is_read() {
    let workspace = Workspace::new();
    let code = r"
const out = async (command, options) => (await ash.run(command, options)).stdout;
return [
  await out(['aid', 'args', '$HOME', 'a b', '&&', '', '*', 1, true]),
  await out(`aid args '$HOME' 'a b' && X='1 2' aid env X | aid upper`),
  await out({ shell: 'x=5; aid args $x' }),
  await out(['X=3', 'aid', 'env', 'X'], { env: { X: '4', Y: 5 } }),
  await out(['aid', 'env', 'Y'], { env: { X: '4', Y: 5 } }),
];
";
    let output = script(&workspace, &[], code);
    let expected = json!([
        "[$HOME]\n[a b]\n[&&]\n[]\n[*]\n[1]\n[true]\n",
        "[$HOME]\n[a b]\nX=1 2\n",
        "[5]\n",
        "X=3\n",
        "Y=5\n",
    ]);
    assert_eq!(returned(&output), expected);
}

/// Criterion 34: a call that is wrong throws, and says what to write.
#[test]
fn a_wrong_call_is_an_exception() {
    let workspace = Workspace::new();
    for (call, code, expected) in [
        (
            "ash.run('aid touch ran $X')",
            "unsupported_syntax",
            "{ shell: \"aid touch ran $X\" }",
        ),
        (
            "ash.run('aid touch ran &')",
            "unsupported_syntax",
            "ash.start(NAME, COMMAND)",
        ),
        (
            "ash.run('cd a && aid touch ran')",
            "unsupported_syntax",
            "ash.run(\"aid touch ran\", { cwd: \"a\" })",
        ),
        (
            "ash.run('aid', { slot: 'api' })",
            "slot",
            "ash bind NAME DIR",
        ),
        (
            "ash.run('aid', { cwd: 'nope' })",
            "directory",
            "no such directory: nope",
        ),
        (
            "ash.run('aid', { cwd: 'a', slot: 'a' })",
            "usage",
            "either slot or cwd",
        ),
        (
            "ash.run('aid', { timeout: 3 })",
            "usage",
            "unknown field `timeout`",
        ),
        (
            "ash.run('aid', { timeoutMs: '3' })",
            "usage",
            "invalid type",
        ),
        (
            "ash.run('aid', { timeoutMs: -3 })",
            "usage",
            "timeoutMs has to be",
        ),
        (
            "ash.run('aid', { env: { X: {} } })",
            "usage",
            "env.X has to be a string",
        ),
        ("ash.run()", "usage", "a command is an array"),
        ("ash.run([])", "usage", "a command is an array"),
        ("ash.run('aid', 'a')", "usage", "have to be an object"),
        ("ash.start(['aid'])", "usage", "a job needs a name first"),
        (
            "ash.start('srv', 'aid', { waitPattern: '(' })",
            "usage",
            "no regular expression",
        ),
        ("ash.wait('nope')", "not_found", "has no "),
        ("ash.stop()", "usage", "name or the number"),
        ("ash.log(99)", "not_found", "has no "),
    ] {
        let code_of_script =
            format!("try {{ await {call}; }} catch (e) {{ return [e.code, e.message]; }}");
        let output = script(&workspace, &[], &code_of_script);
        let value = returned(&output);
        assert_eq!(value[0], code, "{call}: {value}");
        let message = value[1].as_str().unwrap();
        assert!(message.contains(expected), "{call}: {message}");
    }
    assert!(!workspace.path("ran").exists() && !workspace.path("a/ran").exists());
}

/// Criterion 35: each kind of failure has a code, and the lines are those of
/// the script.
#[test]
fn a_script_that_fails_says_where() {
    let workspace = Workspace::new();
    for (code, error, expected) in [
        (
            "const a = 1;\nconst b = = 2;",
            "script_syntax",
            "SyntaxError: ",
        ),
        (
            "const a = 1;\nconst b = = 2;",
            "script_syntax",
            "\n    at script:2:11",
        ),
        (
            "if (true) {\n  return 1;",
            "script_syntax",
            "at script:the end, line 2",
        ),
        (
            "import fs from 'fs';",
            "script_syntax",
            "\n    at script:1:",
        ),
        (
            "const f = () => {\n  null.x;\n};\n\nf();",
            "script_exception",
            "at f, script:2:3\n    at script:5:1",
        ),
        ("null.x", "script_exception", "\n    at script:1:1"),
        (
            "\n\nawait ash.run('echo $X');",
            "script_exception",
            "\n    at script:3:",
        ),
        (
            "ash.run('echo $X');\nawait ash.run(['aid']);",
            "script_exception",
            "nobody waited for: Error: ash.run: `$X`",
        ),
        (
            "throw { a: 1 };",
            "script_exception",
            "the script has thrown {\"a\":1}",
        ),
        (
            "await new Promise(() => {});",
            "script_exception",
            "never happens",
        ),
        (
            "setTimeout(() => {}, 1);",
            "script_exception",
            "there are no timers",
        ),
        (
            "const a = {};\na.a = a;\nreturn a;",
            "script_result",
            "no form in JSON: TypeError: ",
        ),
        ("return [1n];", "script_result", "BigInt"),
        (
            "const a = [];\nwhile (true) a.push('x'.repeat(1e5) + a.length);",
            "script_memory",
            "ASH_JS_MEM_MB",
        ),
        (
            "const a = [];\ntry { while (true) a.push({ a }); } finally { a.length = 0; }",
            "script_memory",
            "64 MB",
        ),
    ] {
        let output = script(&workspace, &["--json"], code);
        assert_eq!(output.exit, 1, "{code}: {output:?}");
        let json = output.json();
        assert_eq!(
            (&json["ok"], &json["data"]["exit_code"]),
            (&json!(false), &json!(1))
        );
        assert_eq!(json["error"]["code"], error, "{code}: {json}");
        let message = json["error"]["message"].as_str().unwrap();
        assert!(message.contains(expected), "{code}: {message}");
        // The same as text, with what the script has printed before
        let output = script(&workspace, &[], &format!("console.log('a', [1]); {code}"));
        assert_eq!(output.exit, 1);
        if error == "script_syntax" {
            assert_eq!(output.out, "");
        } else {
            assert_eq!(output.out, "a [1]\n", "{code}");
        }
        assert!(output.error.starts_with("[ash] "), "{output:?}");
    }
}

#[test]
fn the_memory_of_a_script_has_a_limit_that_can_be_set() {
    let workspace = Workspace::new();
    let code = "return 'x'.repeat(100 << 20).length;";
    assert_eq!(script(&workspace, &[], code).exit, 1);
    let mut command = workspace.command(&["eval", code]);
    command.env("ASH_JS_MEM_MB", "300");
    assert_eq!(finish(command, "").out, "104857600\n");
    let mut command = workspace.command(&["eval", code]);
    command.env("ASH_JS_MEM_MB", "0");
    let output = finish(command, "");
    assert!(
        output.exit == 125 && output.error.contains("ASH_JS_MEM_MB"),
        "{output:?}"
    );
}

/// A port that nobody has.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Criterion 36: however the script ends, its jobs do too, unless they are to
/// go on.
#[test]
fn nothing_is_left_that_should_not_be() {
    for (index, (end, exit)) in [
        ("return 1;", 0),
        ("throw new Error('no');", 1),
        ("while (true) {}", 124),
    ]
    .into_iter()
    .enumerate()
    {
        let workspace = Workspace::new();
        let port = free_port();
        let code = format!(
            "
await ash.start('srv', ['aid', 'serve', 'served', '{port}', '0'], {{ waitPort: {port} }});
await ash.start('kept', ['aid', 'hold', 'kept', '60000'], {{ keep: true }});
const left = await ash.run(['aid', 'hold', 'detached', '60000'], {{ detachAfterMs: 100 }});
console.log(left.status, left.code, typeof left.jobId);
ash.run(['aid', 'hold', 'forgotten', '60000']);
ash.run(['aid', 'hold', 'queued', '60000']);
{end}
"
        );
        let output = script(&workspace, &["-j", "1", "--timeout", "3", "--json"], &code);
        assert_eq!(output.exit, exit, "{output:?}");
        let json = output.json();
        assert_eq!(json["data"]["console"], "detached null string\n", "{json}");
        let commands = |key: &str| -> Vec<String> {
            let commands = json["data"][key].as_array().unwrap().iter();
            commands
                .map(|command| command["command"].as_str().unwrap().to_owned())
                .collect()
        };
        let expected = [
            &format!("aid serve served {port} 0"),
            "aid hold forgotten 60000",
            "aid hold queued 60000",
        ];
        assert_eq!(commands("stopped"), expected, "{index}: {json}");
        assert_eq!(json["data"]["stopped"][2]["run"], Value::Null);
        assert_eq!(
            commands("left"),
            ["aid hold kept 60000", "aid hold detached 60000"]
        );

        assert!(all_gone(&workspace.noted("served", 1), Duration::ZERO));
        assert!(TcpStream::connect(("127.0.0.1", port)).is_err());
        assert!(!workspace.path("queued").exists());
        let kept = [workspace.noted("kept", 1), workspace.noted("detached", 1)].concat();
        assert!(kept.iter().all(common::is_running));
        workspace.run(&["end"]);
        assert!(all_gone(&kept, Duration::from_secs(5)));
    }
}

#[test]
fn nothing_is_left_if_ash_is_told_to_stop_or_is_killed() {
    for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGKILL] {
        let workspace = Workspace::new();
        let code = "
console.log('a');
await ash.start('srv', ['aid', 'hold', 'pids', '60000']);
await ash.run(['aid', 'hold', 'pids', '60000']);";
        let mut command = workspace.command(&["eval", code]);
        // A shell ignores it for what runs in its background, and so for tests.
        // SAFETY: only makes a system call.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                Ok(())
            });
        }
        command
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = command.spawn().unwrap();
        let processes = workspace.noted("pids", 2);
        // SAFETY: takes no memory. The process is a child that nobody has waited
        // for.
        unsafe { libc::kill(child.id() as i32, signal) };
        let output = child.wait_with_output().unwrap();
        assert!(all_gone(&processes, Duration::from_secs(5)), "{signal}");
        if signal != libc::SIGKILL {
            assert_eq!(output.status.code(), Some(128 + signal));
            assert_eq!(String::from_utf8_lossy(&output.stdout), "a\n");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains(&format!("ended by signal {signal}")),
                "{error}"
            );
        }
    }
}

#[test]
fn a_script_can_look_after_jobs() {
    let workspace = Workspace::new();
    workspace.run(&["start", "before", "--", "aid", "hold", "before", "60000"]);
    let code = r"
const { name, run, status, pid } = await ash.start('srv', ['aid', 'hold', 'pids', '60000'],
  { cwd: 'a', waitPattern: '^hold' });
const now = await ash.status('srv');
const waited = await ash.wait('srv', { timeoutMs: 50 });
const all = (await ash.status()).map(job => [job.name, job.status]);
const log = await ash.log('srv');
const stopped = await ash.stop(run);
const done = await ash.wait('srv');
const quick = await ash.run(`aid both`);
return {
  start: [name, run, status, typeof pid, now.pid === pid, now.command],
  waited: [waited.status, waited.code, waited.stdout],
  all, log,
  stopped: [stopped.status, stopped.code], done: [done.status, done.code],
  missing: await ash.status('nope'),
  tail: await ash.log(quick.run, 2),
};
";
    let output = script(&workspace, &[], code);
    let value = returned(&output);
    assert_eq!(
        value["start"],
        json!(["srv", 2, "running", "number", true, "aid hold pids 60000"])
    );
    assert_eq!(value["waited"], json!(["running", null, "holding\n"]));
    assert_eq!(
        value["all"],
        json!([["srv", "running"], ["before", "running"]])
    );
    assert_eq!(value["log"], "holding\n");
    assert_eq!(value["stopped"], json!(["stopped", 143]));
    assert_eq!(value["done"], json!(["stopped", 143]));
    assert_eq!(value["missing"], Value::Null);
    assert_eq!(value["tail"].as_str().unwrap().lines().count(), 2);
    assert_eq!(output.error, "");
    // Jobs from before do not end with the script.
    assert!(workspace.noted("before", 1).iter().all(common::is_running));
}

#[test]
fn a_job_that_does_not_get_ready_is_an_exception() {
    let workspace = Workspace::new();
    let port = free_port();
    let code = format!(
        "
const wrong = async (...args) => {{
  try {{ await ash.start(...args); }} catch (e) {{ return [e.code, e.message, typeof e.logPath]; }}
}};
return [
  await wrong('one', 'aid out why && aid fail 4', {{ waitPort: {port} }}),
  await wrong('two', ['aid', 'hold', 'pids', '60000'], {{ waitPort: {port}, waitTimeoutMs: 200, keep: true }}),
  await ash.start('srv', ['aid', 'serve', 'x', '{port}', '0'], {{ waitPort: {port} }}).then(() => 1),
  await wrong('three', ['aid'], {{ waitPort: {port} }}),
  await wrong('srv', ['aid']),
];"
    );
    let output = script(&workspace, &[], &code);
    let value = returned(&output);
    let text = |index: usize| value[index][1].as_str().unwrap();
    assert_eq!(
        (&value[0][0], &value[0][2]),
        (&json!("not_ready"), &json!("string"))
    );
    assert!(
        text(0).contains("ended before it was ready: exit=4\n  why"),
        "{value}"
    );
    assert_eq!(value[1][0], "not_ready");
    assert!(text(1).contains("has been stopped\n  holding"), "{value}");
    assert!(all_gone(&workspace.noted("pids", 1), Duration::ZERO));
    assert_eq!(
        (&value[3][0], &value[4][0]),
        (&json!("port"), &json!("running"))
    );
    assert!(text(4).contains("srv #3 still runs"), "{value}");
}

/// Criterion 37
#[test]
fn a_long_result_goes_to_a_file() {
    let workspace = Workspace::new();
    let code = "console.log('note'); return Array.from({ length: 3000 }, (_, n) => `漢 ${n}`);";
    let output = script(&workspace, &["--max-chars", "1000"], code);
    assert_eq!(output.exit, 0);
    let chars = output.out.chars().count() + output.error.chars().count();
    assert!((900..=1000).contains(&chars), "{chars}");
    assert!(
        output.out.starts_with("[\"漢 0\",\"漢 1\","),
        "{}",
        output.out
    );
    assert!(output.error.contains("no valid JSON"), "{}", output.error);
    let path = |line: &str| line.rsplit(": ").next().unwrap().to_owned();
    let paths: Vec<String> = output.error.lines().map(path).collect();
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), "note\n");
    let whole: Value = serde_json::from_str(&std::fs::read_to_string(&paths[1]).unwrap()).unwrap();
    assert_eq!(whole.as_array().unwrap().len(), 3000);
    assert_eq!(whole[2999], "漢 2999");

    let json = script(&workspace, &["--max-chars", "1000", "--json"], code).json();
    assert_eq!(
        (&json["truncated"], &json["data"]["result"]),
        (&json!(true), &Value::Null)
    );
    assert_eq!(json["data"]["console"], "note\n");
    let log = json["data"]["log"].as_str().unwrap();
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(log).unwrap()).unwrap();
    assert_eq!(kept, whole);

    let raw = script(&workspace, &["--max-chars", "1000", "--raw"], code);
    assert_eq!(serde_json::from_str::<Value>(&raw.out).unwrap(), whole);
}

/// Criterion 37
#[test]
fn a_long_output_of_a_command_is_whole_in_its_log() {
    let workspace = Workspace::new();
    let line = "0123456789abcde\n";
    let text = line.repeat(5_000_000 / line.len());
    workspace.put("text", &text);
    let code = "
const r = await ash.run('aid cat < text');
const log = await ash.log(r.run);
return [r.truncated, r.stdout.length, r.stdout.startsWith('0123'), r.stdout.endsWith('e\\n'), log.length];";
    let output = script(&workspace, &[], code);
    let kept = ((1 << 20) / line.len() - 1) * line.len();
    assert_eq!(returned(&output), json!([true, kept, true, true, kept]));
    assert!(workspace.log(1) == text.as_bytes());
}

#[test]
fn a_script_comes_from_an_argument_a_file_or_the_input() {
    let workspace = Workspace::new();
    let code = "// first\nreturn (await ash.run(['aid', 'pwd'])).stdout.trim(); // last";
    workspace.put("x.js", code);
    let dir = |name: &str| format!("{}\n", json!(workspace.path(name).to_str().unwrap()));
    workspace.run(&["bind", "web", "b"]);
    assert_eq!(workspace.run(&["eval", code, "-C", "a"]).out, dir("a"));
    assert_eq!(
        workspace.run(&["eval", "-f", "x.js", "-s", "web"]).out,
        dir("b")
    );
    workspace.run(&["use", "c"]);
    assert_eq!(script(&workspace, &[], code).out, dir("c"));
    workspace.put("bad.js", "\nnull.x");
    let output = workspace.run(&["eval", "-f", "bad.js"]);
    assert!(
        output.error.ends_with("\n    at bad.js:2:1\n"),
        "{}",
        output.error
    );

    for (args, expected) in [
        (&["eval"][..], "there is no script"),
        (&["eval", "x.js"], "to run it: ash eval -f x.js\n"),
        (&["eval", "-f", "none.js"], "cannot read the script none.js"),
        (&["eval", "-f", "x.js", "return 1"], "cannot be used with"),
        (&["eval", "return", "1"], "unexpected argument"),
        (
            &["eval", "-s", "api", "return 1"],
            "no directory has the name 'api'",
        ),
        (
            &["eval", "-C", "none", "return 1"],
            "no such directory: none",
        ),
    ] {
        let output = workspace.run(args);
        assert_eq!(
            (output.exit, &*output.out),
            (125, ""),
            "{args:?}: {output:?}"
        );
        assert!(
            output.error.contains(expected),
            "{args:?}: {}",
            output.error
        );
    }
}

#[test]
fn without_a_value_the_console_is_the_result() {
    let workspace = Workspace::new();
    let code = "
console.log('a', 1, null, undefined, { b: [1] }, new Error('c'), new Map([[1, 2]]));
console.error('d'); console.table([1]); console.assert(1 > 2, 'e');";
    let output = script(&workspace, &[], code);
    let expected = "a 1 null undefined {\"b\":[1]} Error: c [[1,2]]\nd\n[1]\nAssertion failed: e\n";
    assert_eq!(
        (output.exit, &*output.out, &*output.error),
        (0, expected, "")
    );
    for nothing in ["", "1 + 1", "return undefined", "return () => 1"] {
        let output = script(&workspace, &[], nothing);
        assert_eq!((output.exit, &*output.out), (0, ""));
        assert!(
            output.error.contains("has returned nothing"),
            "{}",
            output.error
        );
    }
    for (value, expected) in [
        ("null", "null\n"),
        ("'a'", "\"a\"\n"),
        ("''", "\"\"\n"),
        ("0", "0\n"),
    ] {
        assert_eq!(
            script(&workspace, &[], &format!("return {value}")).out,
            expected
        );
    }
    // Only what is needed to start commands
    let code = "return ['require', 'process', 'fetch', 'setTimeout', 'std', 'os'].filter(k => k in globalThis);";
    assert_eq!(script(&workspace, &[], code).out, "[]\n");
}

/// The limit of the script is not that of what it leaves in the background.
#[test]
fn a_command_in_the_background_has_a_time_limit_of_its_own() {
    let workspace = Workspace::new();
    let code =
        "return (await ash.run(['aid', 'hold', 'pids', '60000'], { detachAfterMs: 100 })).status;";
    let output = script(&workspace, &["--timeout", "1"], code);
    assert_eq!(output.out, "\"detached\"\n", "{output:?}");
    std::thread::sleep(Duration::from_millis(1300));
    assert!(workspace.noted("pids", 1).iter().all(common::is_running));
    let record = std::fs::read(workspace.session().join("runs/1.json")).unwrap();
    let record: Value = serde_json::from_slice(&record).unwrap();
    assert_eq!(record["job"]["timeout_ms"], 30 * 60 * 1000);
}

#[test]
fn half_an_emoji_does_no_harm() {
    let workspace = Workspace::new();
    let code = r"const s = 'a \u{1F600}'.slice(0, 3); console.log(s);
return [(await ash.run(['aid', 'out', s])).stdout, s];";
    let output = script(&workspace, &["--json"], code);
    assert_eq!(output.exit, 0, "{output:?}");
    assert_eq!(output.json()["data"]["console"], "a \u{FFFD}\n");
}

/// Commands of a script are runs like any other.
#[test]
fn a_command_of_a_script_can_be_read_and_repeated() {
    let workspace = Workspace::new();
    let code = "await ash.run(['aid', 'env', 'X'], { cwd: 'a', env: { X: 'y' } }); return 1;";
    script(&workspace, &[], code);
    assert!(workspace.run(&["log"]).out.contains("\nX=y\n"));
    let output = workspace.run(&["again", "1"]);
    assert!(
        output.out.starts_with("[a] #2 ") && output.out.contains("\nX=y\n"),
        "{}",
        output.out
    );
}

/// Criterion 38
#[test]
fn a_command_reads_the_input_that_it_is_given() {
    let workspace = Workspace::new();
    // Longer than any pipe holds, in both directions
    let code = "
const input = 'secret-input 0123456789\\n'.repeat(10 * 1024 * 1024 / 24);
const all = await ash.run(['cat'], { input });
const count = await ash.run('cat | wc -c', { input });
const both = await ash.run('head -n 1 && cat', { input: 'a\\nb\\n' });
const none = await ash.run(['aid', 'fail', '3'], { input });
const empty = await ash.run(['cat'], { input: '' });
await ash.start('reader', 'cat && aid sleep 1000', { input: 'for a job' });
const read = await ash.wait('reader');
return [
  input.endsWith(all.stdout.slice(-1000)), all.truncated, Number(count.stdout) === input.length,
  both.code, none.code, empty.stdout, read.stdout,
];
";
    let output = script(&workspace, &[], code);
    let expected = json!([true, true, true, 0, 3, "", "for a job"]);
    assert_eq!(returned(&output), expected);
    // Nothing of it is kept but what `cat` has printed.
    let session = workspace.session();
    let mut looked_at = 0;
    for folder in [&session, &session.join("runs"), &session.join("logs")] {
        for entry in std::fs::read_dir(folder).unwrap().flatten() {
            let name = entry.file_name().into_string().unwrap();
            assert!(!name.starts_with("input"), "{name}");
            if entry.path().is_file() && !name.starts_with("1.") {
                let text = std::fs::read_to_string(entry.path()).unwrap();
                assert!(!text.contains("secret-input"), "{name}");
                looked_at += 1;
            }
        }
    }
    assert!(looked_at > 6);
    let again = workspace.run(&["again", "4"]);
    assert_eq!(again.exit, 125);
    assert!(
        again.error.contains("has read an input, which is not kept"),
        "{again:?}"
    );
}

/// Criterion 39: the same as `ard` finds, and what is left out is counted.
#[test]
fn errors_are_those_of_ard() {
    let workspace = Workspace::new();
    let lines = (0..70).map(|n| format!("line {n}\nerror: number {n}\n"));
    workspace.put("log", lines.collect::<String>());
    let code = "
const { errors, moreErrors } = await ash.run('cat log && aid fail 1');
const good = await ash.run(['aid', 'out', 'fine']);
return [errors.length, moreErrors, errors[1], good.errors];
";
    let expected = json!([
        50,
        20,
        { "text": "error: number 1", "logLine": 4, "file": null, "line": null, "column": null },
        [],
    ]);
    assert_eq!(returned(&script(&workspace, &[], code)), expected);
    let log = workspace.text("log");
    let judge = ard::digest::recognise::judge;
    let is_error = |line: &&str| judge(line).rank == ard::digest::recognise::Rank::Error;
    assert_eq!(log.lines().filter(is_error).count(), 70);
}

/// The one that is first is the answer, and the wait for the others ends with
/// the script.
#[test]
fn the_first_of_several_jobs_can_be_waited_for() {
    let workspace = Workspace::new();
    workspace.run(&["start", "stays", "aid hold pids 60000"]);
    let code = "
await ash.start('slow', ['aid', 'hold', 'pids', '60000'], { keep: true });
await ash.start('fast', 'aid sleep 400 && aid fail 3');
const first = await Promise.race(['stays', 'slow', 'fast'].map(name =>
  ash.wait(name).then(result => [name, result.code])));
const after = await ash.run(['aid', 'out', 'x']);
return [first, after.stdout, (await ash.status('slow')).status];
";
    let output = script(&workspace, &["--timeout", "20"], code);
    let expected = json!([["fast", 3], "x\n", "running"]);
    assert_eq!(returned(&output), expected);
    assert!(output.took < Duration::from_secs(5), "{:?}", output.took);
    // To lose the race ends no job.
    let jobs = workspace.noted("pids", 2);
    assert!(jobs.iter().all(common::is_running));
}

/// Criterion 81: the list has every test, also if `errors` ends long before.
#[test]
fn every_failed_test_is_in_the_result() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("src")).unwrap();
    workspace.put("src/lib.rs", "");
    let mut log = String::new();
    for n in 0..70 {
        // Each has several lines that look like errors.
        log += &format!(
            "---- tests::t{n} stdout ----\nthread 'tests::t{n}' panicked at src/lib.rs:{}:9:\n\
             error: a\nerror: b\n\n",
            n + 10
        );
    }
    workspace.put(
        "log",
        log + "\nfailures:\n    tests::t0\n\ntest result: FAILED.\n",
    );
    let code = "
const { errors, moreErrors, failedTests } = await ash.run('cat log && aid fail 1');
const good = await ash.run(['aid', 'out', 'fine']);
return [errors.length, moreErrors > 0, failedTests.length, failedTests[69], good.failedTests];
";
    let last = json!({ "name": "tests::t69", "file": "src/lib.rs", "line": 79, "logLine": 346 });
    let expected = json!([50, true, 70, last, []]);
    assert_eq!(returned(&script(&workspace, &[], code)), expected);
}
