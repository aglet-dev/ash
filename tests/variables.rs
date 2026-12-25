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
    assert_eq!(workspace.run(&["again"]).exit, 1);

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
