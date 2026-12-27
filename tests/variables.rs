//! `--env-file`: variables that nobody has to write down.

mod common;

use std::path::Path;

use common::{Workspace, finish};
use serde_json::{Value, json};

/// The value of a variable in what a command has printed.
fn value(workspace: &Workspace, args: &[&str]) -> String {
    let output = workspace.run(args);
    assert_eq!(output.exit, 0, "{args:?}: {output:?}");
    output.body().split_once('=').unwrap().1.to_owned()
}

/// Criterion 44: a leading KEY=VALUE, the file of the command, `--env` of the
/// session or name, its file, and then what `ash` itself has.
#[test]
fn the_nearest_one_wins() {
    let workspace = Workspace::new();
    workspace.put("own", "A=own\n");
    workspace.put("late", "A=late\n");
    workspace.put("base", "A=base\nB=base\nC=base\n");
    workspace.run(&["use", "a", "--env", "B=given", "--env-file", "base"]);
    workspace.run(&["bind", "b", "b", "--env-file", "base", "--env", "B=given"]);
    let both = [&["run"][..], &["run", "-s", "b"]];
    for start in both {
        let get = |more: &[&str], line: &str| value(&workspace, &[start, more, &[line]].concat());
        assert_eq!(get(&[], "aid env A"), "base\n");
        assert_eq!(get(&[], "aid env B"), "given\n");
        assert_eq!(get(&["--env-file", "own"], "aid env A"), "own\n");
        assert_eq!(get(&["--env-file", "own"], "aid env C"), "base\n");
        let two = ["--env-file", "own", "--env-file", "late"];
        assert_eq!(get(&two, "aid env A"), "late\n");
        assert_eq!(get(&["--env-file", "own"], "A=line aid env A"), "line\n");
    }
    // It also wins over what `ash` has, and counts from where `ash` is called.
    let mut command = workspace.command(&["run", "-C", "c", "--env-file", "own", "aid env A"]);
    command.env("A", "outside");
    assert_eq!(finish(command, "").body(), "A=own\n");

    let code = "
const get = async (options) => (await ash.run(['aid', 'env', 'A'], options)).stdout;
return [
  await get({ envFile: 'own' }), await get({ envFile: ['own', 'late'] }),
  await get({ envFile: 'own', env: { A: 'given' } }), await get(),
];
";
    let output = finish(workspace.command(&["eval", "-"]), code);
    let found: Value = serde_json::from_str(&output.out).unwrap_or_else(|_| panic!("{output:?}"));
    assert_eq!(
        found,
        json!(["A=own\n", "A=late\n", "A=given\n", "A=base\n"])
    );
}

/// Criterion 44
#[test]
fn a_file_is_read_at_each_start_and_never_kept() {
    let workspace = Workspace::new();
    workspace.put("vars", "TOKEN='first-secret'\n");
    // Whether it is there, without printing it
    let test = "test \"$TOKEN\" = ";
    let run = |args: &[&str], secret: &str| {
        let shell = format!("{test}{secret}");
        let output = workspace.run(&[args, &["--shell", &shell]].concat());
        assert_eq!(output.exit, 0, "{args:?}: {output:?}");
        output.out + &output.error
    };
    let mut said = run(&["run", "--env-file", "vars"], "first-secret");
    said += &workspace.run(&["use", "a", "--env-file", "vars"]).out;
    said += &run(&["run"], "first-secret");
    said += &workspace.run(&["bind", "b", "b", "--env-file", "vars"]).out;
    let start = ["start", "srv", "--env-file", "vars", "--shell"];
    let start = [&start[..], &["test $TOKEN != old && sleep 600"]].concat();
    said += &workspace.run(&start).out;
    for args in [&["status"][..], &["status", "srv"], &["status", "--json"]] {
        said += &workspace.run(args).out;
    }
    assert!(said.contains("(env file: "), "{said}");

    workspace.put("vars", "TOKEN='second-secret'\n");
    said += &run(&["run"], "second-secret");
    said += &run(&["run", "-s", "b"], "second-secret");
    said += &workspace.run(&["restart", "srv"]).out;
    let text = "test $TOKEN = second-secret";
    assert_eq!(
        workspace
            .run(&["run", "--env-file", "vars", "--shell", text])
            .exit,
        0
    );
    workspace.put("vars", "TOKEN='third-secret'\n");
    assert_eq!(workspace.run(&["again", "1"]).exit, 1);

    // The commands themselves have the first two.
    let is_ours = |line: &&str| !line.contains("test ");
    let said: Vec<&str> = said.lines().filter(is_ours).collect();
    assert!(!said.join("\n").contains("secret"), "{said:?}");
    look_through(&workspace.session(), &|file, text| {
        // Of a record, only the command may have it.
        let found = text.matches("-secret").count();
        let written = text.matches("$TOKEN").count();
        assert!(found <= written * 2, "{}: {text}", file.display());
        assert!(!text.contains("third-secret"), "{}", file.display());
    });
}

fn look_through(folder: &Path, look: &impl Fn(&Path, &str)) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        match path.is_dir() {
            true => look_through(&path, look),
            false => look(&path, &std::fs::read_to_string(&path).unwrap_or_default()),
        }
    }
}

/// Criterion 49: whatever way an output is shown, it does not have the values.
#[test]
fn values_from_a_file_are_hidden() {
    const TOKEN: &str = "tok-4711-abcdef";
    let workspace = Workspace::new();
    workspace.put(
        "vars",
        format!("TOKEN={TOKEN}\nPORT=3000\nKEY='two \"words\" here'\n"),
    );
    let file = ["--env-file", "vars"];
    let line = "aid env TOKEN; aid env PORT; aid env KEY; aid fail 3";
    let expected = "TOKEN=***\nPORT=3000\nKEY=***\n";
    let note = "[ash] *** stands for a value from --env-file; ";
    let mut said = String::new();
    let mut run = |args: &[&str]| {
        let output = workspace.run(args);
        said += &output.out;
        said += &output.error;
        output
    };

    let output = run(&[&["run"], &file[..], &[line]].concat());
    assert_eq!((output.exit, &*output.body()), (3, expected), "{output:?}");
    assert!(output.out.contains(note), "{}", output.out);
    for args in [
        &["log"][..],
        &["log", "1:1-3"],
        &["log", "1", "--tail", "9"],
        &["again", "1"],
    ] {
        let output = run(args);
        assert!(output.out.contains(expected), "{args:?}: {output:?}");
        assert!(output.out.contains(note), "{args:?}: {output:?}");
    }
    for args in [&["log", "1", "--raw"][..], &["again", "1", "--raw"]] {
        let output = run(args);
        assert!(output.out.contains(expected), "{args:?}: {output:?}");
        assert!(output.error.contains(note), "{args:?}: {output:?}");
    }
    let json = run(&["log", "1", "--json"]).json();
    assert_eq!(json["data"]["output"], expected);
    let json = run(&[&["run", "--json"], &file[..], &[line]].concat()).json();
    let result = &json["data"]["results"][0];
    assert_eq!(result["output"], expected);
    assert!(
        result["notes"][0].as_str().unwrap().contains("***"),
        "{result}"
    );

    // A value that the command itself has typed is there as well.
    let output = run(&[
        &["run"],
        &file[..],
        &["--shell", "echo tok-4711-abcdef; exit 1"],
    ]
    .concat());
    assert_eq!(output.body(), "***\n");

    // In the background, and from the variables of a name or the session
    run(&["use", "a", "--env-file", "vars"]);
    run(&["bind", "b", "b", "--env-file", "vars"]);
    for start in [&["run"][..], &["run", "-s", "b"]] {
        assert_eq!(run(&[start, &[line]].concat()).body(), expected);
    }
    run(&[
        "start",
        "srv",
        "aid env TOKEN; aid env KEY; aid sleep 600000",
    ]);
    let output = run(&["wait", "srv", "--timeout", "2s"]);
    assert!(output.out.contains("TOKEN=***\nKEY=***\n"), "{output:?}");
    for args in [
        &["status"][..],
        &["status", "srv"],
        &["status", "srv", "--json"],
        &["status", "--json"],
        &["log", "srv"],
        &["log", "srv", "--raw"],
        &["log", "srv", "--json"],
        &["restart", "srv"],
        &["stop", "srv"],
        &["again", "srv"],
    ] {
        run(args);
    }

    // A program gets what the command has printed, and only its result has none.
    let code = "
const { stdout } = await ash.run(['aid', 'env', 'TOKEN']);
console.log('seen', stdout.trim(), stdout.length);
return { stdout, same: stdout === 'TOKEN=' + ['tok', '4711', 'abcdef'].join('-') + '\\n' };
";
    let script = workspace.put("a/x.js", code);
    let output = run(&["eval", "-f", &script]);
    let result: Value = serde_json::from_str(&output.out).unwrap_or_else(|_| panic!("{output:?}"));
    assert_eq!(result, json!({ "stdout": "TOKEN=***\n", "same": true }));
    let (_, console) = output.error.rsplit_once(' ').unwrap();
    let console = std::fs::read_to_string(console.trim()).unwrap();
    assert_eq!(console, "seen TOKEN=*** 22\n");
    run(&["eval", "--json", "-f", &script]);
    let code =
        "const { stdout } = await ash.run(['aid', 'env', 'TOKEN']); throw new Error(stdout);";
    let output = run(&["eval", "-f", &workspace.put("a/x.js", code)]);
    assert_eq!(output.exit, 1, "{output:?}");

    assert!(!said.contains(TOKEN) && !said.contains("4711"), "{said}");
    // What the command has printed is still in the log.
    assert_eq!(
        workspace.log(1),
        format!("TOKEN={TOKEN}\nPORT=3000\nKEY=two \"words\" here\n").as_bytes()
    );

    // If the file is gone, nobody knows the values any more, and it says so.
    std::fs::remove_file(workspace.path("vars")).unwrap();
    let output = workspace.run(&["log", "1"]);
    assert!(
        output.out.contains("now, so its values are not hidden\n"),
        "{output:?}"
    );
}

/// Criterion 74: neither does it have them in a form that is easily undone.
#[test]
fn encoded_values_are_hidden_too() {
    const TOKEN: &str = "tok/4711+abcdef";
    let workspace = Workspace::new();
    workspace.put("vars", format!("TOKEN={TOKEN}\n"));
    // `me:tok/4711+abcdef`, the same with more text before it as `base64` breaks
    // the lines, in hexadecimal, and in an address
    let encoded = "Basic bWU6dG9rLzQ3MTErYWJjZGVm\n\
        eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHRvay80\n\
        NzExK2FiY2RlZjsgbW9yZQo=\n\
        746f6b2f343731312b616263646566\nhttp://x/?t=tok%2F4711%2Babcdef&u=1\n";
    let expected = "Basic bWU6***\n\
        eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4e***\n\
        ***sgbW9yZQo=\n***\nhttp://x/?t=***&u=1\n";
    workspace.put("log", encoded);
    let line = "aid cat < log; aid fail 3";
    let run = |args: &[&str]| {
        let output = workspace.run(args);
        let said = output.out.clone() + &output.error;
        for part in ["dG9r", "zExK2", "746f6b", "tok%2F"] {
            assert!(!said.contains(part), "{args:?}: {said}");
        }
        (output, said)
    };
    let note = "[ash] *** stands for a value from --env-file; ";
    let (output, said) = run(&["run", "--env-file", "vars", line]);
    assert_eq!((output.exit, &*output.body()), (3, expected), "{output:?}");
    assert!(said.contains(note), "{said}");
    for args in [
        &["log", "1"][..],
        &["log", "1:1-9"],
        &["log", "1", "--raw"],
        &["again", "1"],
        &["again", "1", "--raw"],
    ] {
        let (_, said) = run(args);
        assert!(said.contains(expected), "{args:?}: {said}");
        assert!(said.contains(note), "{args:?}: {said}");
    }
    // The second of two lines alone
    let (_, said) = run(&["log", "1:3"]);
    assert!(said.contains("\n***sgbW9yZQo=\n"), "{said}");
    for args in [&["log", "1", "--json"][..], &["again", "1", "--json"]] {
        let json = run(args).0.json().to_string();
        assert!(json.contains("Basic bWU6***\\n"), "{json}");
    }

    // What has changed since the last time
    let passing = "one more line that says nothing\n".repeat(80);
    workspace.put("log", format!("{passing}error: one\n"));
    run(&["run", "--env-file", "vars", line]);
    workspace.put(
        "log",
        format!("{passing}error: one\n\nerror: two\n{encoded}"),
    );
    let (_, said) = run(&["run", "--env-file", "vars", line]);
    assert!(said.contains("same command as #"), "{said}");
    assert!(said.contains("error: two\nBasic bWU6***\n"), "{said}");

    let code = "
const { stdout } = await ash.run('aid cat < log', { envFile: 'vars' });
console.log(stdout);
return { stdout, has: stdout.includes('eHRvay80') };
";
    let output = finish(workspace.command(&["eval", "-"]), code);
    let said = output.out + &output.error;
    assert!(said.contains("\"has\":true"), "{said}");
    assert!(!said.contains("dG9r") && !said.contains("zExK2"), "{said}");
    assert!(said.contains("***\\n***sgbW9yZQo="), "{said}");
}

/// Criterion 44
#[test]
fn a_directory_on_path_is_a_value_too() {
    let workspace = Workspace::new();
    let folder = workspace.path("a");
    workspace.put("a/tool", "no program");
    workspace.put("vars", format!("PATH={}\n", folder.display()));
    let output = workspace.run(&["run", "--env-file", "vars", "--", "tool"]);
    assert_eq!(output.exit, 126, "{output:?}");
    let expected = "[ash] cannot run tool: what is found on PATH is not executable\n";
    assert!(output.out.contains(expected), "{}", output.out);
}

/// Criterion 44
#[test]
fn a_file_that_is_not_clear_stops_everything() {
    let workspace = Workspace::new();
    workspace.put("good", "A=1\n");
    workspace.put("bad", "A=1\n\nPASSWORD=hunter2$x\n");
    workspace.put("binary", b"A=\xff\n");
    for (file, problem) in [
        ("bad", "bad, line 3: "),
        ("missing", "cannot read --env-file "),
        ("a", "is no regular file"),
        ("binary", "is no text in UTF-8"),
    ] {
        for args in [
            &[
                "run",
                "-C",
                "a",
                "-C",
                "b",
                "--env-file",
                file,
                "aid touch ../ran",
            ][..],
            &["start", "x", "--env-file", file, "aid touch ran"],
            &["use", "a", "--env-file", file],
            &["bind", "x", "a", "--env-file", file],
        ] {
            let output = workspace.run(args);
            assert_eq!((output.exit, &*output.out), (125, ""), "{args:?}");
            assert!(output.error.contains(problem), "{args:?}: {}", output.error);
            assert!(!output.error.contains("hunter2"), "{}", output.error);
        }
    }
    // One of the session that has become bad
    workspace.run(&["use", "a", "--env-file", "good"]);
    workspace.put("good", "A\n");
    let output = workspace.run(&["run", "aid touch ran"]);
    assert_eq!(output.exit, 125, "{output:?}");
    let json = workspace.run(&["run", "--json", "aid touch ran"]).json();
    assert_eq!(json["error"]["code"], "env_file");
    for file in ["ran", "a/ran"] {
        assert!(!workspace.path(file).exists());
    }
}
