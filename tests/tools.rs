//! `ash eval` together with `ard` and `aed`, which have to be on `PATH`.

mod common;

use std::fs;
use std::process::Command;

use common::{Output, Workspace, finish};
use serde_json::{Value, json};

/// A package with a test that fails.
fn package() -> Workspace {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("src")).unwrap();
    workspace.put(
        "Cargo.toml",
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    let code = "pub fn is_full(n: usize, max: usize) -> bool {\n    n > max\n}\n\n\
                #[test]\nfn full() {\n    assert!(is_full(3, 3));\n}\n";
    workspace.put("src/lib.rs", code);
    workspace.put("other.txt", "n > max\n");
    workspace
}

fn script(workspace: &Workspace, options: &[&str], code: &str) -> Output {
    let command = workspace.command(&[&["eval", "-"], options].concat());
    finish(command, code)
}

fn returned(output: &Output) -> Value {
    assert_eq!(output.exit, 0, "{output:?}");
    serde_json::from_str(&output.out).unwrap_or_else(|_| panic!("{output:?}"))
}

/// What a script throws.
fn thrown(workspace: &Workspace, options: &[&str], call: &str) -> Value {
    let code = format!(
        "try {{ return {{ returned: await {call} }}; }}\n\
         catch (error) {{ return {{ ...error, message: error.message }}; }}"
    );
    let output = script(workspace, options, &code);
    let value = returned(&output);
    assert!(value.get("returned").is_none(), "{call}: {value}");
    value
}

/// Criterion 40: the examples of the skill, on a package with an error.
#[test]
fn a_failure_is_found_and_fixed_in_two_calls() {
    let workspace = package();
    let skill = workspace.run(&["skills", "eval"]).out;
    let example = |start: &str| {
        let rest = skill
            .split(start)
            .nth(1)
            .unwrap_or_else(|| panic!("{start}"));
        rest.split("\nEOF\n").next().unwrap().to_owned()
    };
    let found = returned(&script(
        &workspace,
        &[],
        &format!(
            "const test ={}",
            example("ash eval - <<'EOF'\nconst test =")
        ),
    ));
    assert_eq!(found["file"], "src/lib.rs");
    let errors = found["errors"].as_array().unwrap();
    let is_panic = |error: &Value| error.as_str().unwrap().contains("panicked");
    assert!(errors.iter().any(is_panic), "{found}");
    let lines = found["lines"].as_array().unwrap();
    assert!(lines.iter().any(|line| line == "    n > max"), "{found}");

    let fix = example("ash eval --edit src/lib.rs - <<'EOF'\n");
    let done = returned(&script(&workspace, &["--edit", "src/lib.rs"], &fix));
    assert_eq!((&done["code"], &done["errors"]), (&json!(0), &json!([])));
    let diff = done["diffs"][0].as_str().unwrap();
    assert!(diff.contains("\n+    n >= max"), "{diff}");
    assert!(workspace.text("src/lib.rs").contains("n >= max"));
}

/// Criterion 40
#[test]
fn what_a_tool_reports_is_thrown() {
    let workspace = package();
    let error = thrown(&workspace, &[], "ash.ard(['symbol', 'no_such_name'])");
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["message"], "ard: no symbol 'no_such_name' in '.'");
    assert!(error["logPath"].is_string());

    // All that is wrong, and the way to correct it
    let call = "ash.aed(['apply', 'src/lib.rs'], { input: '@@ replace\\nn == max\\n@@ with\\nx' })";
    let error = thrown(&workspace, &["--edit", "src"], call);
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["data"]["problems"].as_array().unwrap().len(), 1);
    let retry = &error["data"]["retry"];
    let code = format!(
        "return (await ash.aed({retry}, {{ input: '@@ replace\\nn > max' }})).files[0].outcome"
    );
    let output = script(&workspace, &["--edit", "src"], &code);
    assert_eq!(returned(&output), "written");

    for (call, message) in [
        (
            "ash.ard('symbol', 'x')",
            "ash.ard: the options have to be an object",
        ),
        (
            "ash.ard('read x | wc')",
            "ash.ard: the first argument is an array, such as \
             ash.ard(['symbol', 'src/a.rs', 'open_file'])",
        ),
        (
            "ash.ard(['read', 'x'], { env: {} })",
            "ash.ard: the options are wrong: unknown field `env`, expected one of `input`, \
             `slot`, `cwd`, `timeoutMs`",
        ),
    ] {
        let error = thrown(&workspace, &[], call);
        assert_eq!(
            (&error["code"], &error["message"]),
            (&"usage".into(), &message.into())
        );
    }
}

/// Criterion 40
#[test]
fn a_tool_that_is_missing_or_another_one_is_named() {
    let workspace = package();
    let call =
        "try { await ash.TOOL(['diff', 'src/lib.rs']); } catch (e) { return [e.code, e.message]; }";
    let run = |tool: &str| {
        let path = format!("{}:/usr/bin:/bin", workspace.path("a").display());
        let mut command = workspace.command(&["eval", "-"]);
        command.env("PATH", path);
        returned(&finish(command, &call.replace("TOOL", tool)))
    };
    for (tool, needs) in [("ard", "ard 0.7.0"), ("aed", "aed 0.3.0")] {
        let install = format!("to install it: https://github.com/aglet-dev/{tool}");
        let message =
            format!("ash.{tool} needs {needs} or newer: command not found: {tool}\n{install}");
        assert_eq!(run(tool), json!(["tool", message]));
    }
    let old = workspace.put("a/ard", "#!/bin/sh\necho 'what is --json?' >&2\nexit 2\n");
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    std::fs::set_permissions(old, mode).unwrap();
    let message = "ash.ard needs ard 0.7.0 or newer, but the ard on PATH answers: what is --json?";
    assert_eq!(run("ard"), json!(["tool", message]));
}

/// Nobody takes a part for everything.
#[test]
fn an_answer_that_was_cut_says_so() {
    let workspace = package();
    let code = "
const part = await ash.ard('read src/lib.rs --max-chars 60');
const rest = await ash.ard(part.next);
const all = await ash.ard(['read', 'src/lib.rs']);
return [part.truncated, part.lines.length + part.remaining_lines, rest.start, all.truncated ?? null];
";
    let value = returned(&script(&workspace, &[], code));
    assert_eq!(value[0], true);
    assert_eq!(value[1], 8);
    assert!(value[2].as_u64().unwrap() > 1, "{value}");
    assert_eq!(value[3], Value::Null);
}

/// Criterion 41
#[test]
fn only_files_that_were_named_change() {
    let workspace = package();
    let before = (workspace.text("src/lib.rs"), workspace.text("other.txt"));
    std::os::unix::fs::symlink(workspace.path("other.txt"), workspace.path("src/link.txt"))
        .unwrap();
    std::fs::create_dir(workspace.path("src/d")).unwrap();

    let replace = |file: &str| format!("ash.aed(['replace', 'n > max', 'x', '{file}'])");
    let error = thrown(&workspace, &[], &replace("src/lib.rs"));
    assert_eq!(error["code"], "edit");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.ends_with("as in: ash eval --edit src/lib.rs -"),
        "{message}"
    );

    for file in [
        "other.txt",
        "src/../other.txt",
        "src/d/../../other.txt",
        "src/link.txt",
        "a/../src/link.txt",
        "new.txt",
        "src/../new.txt",
    ] {
        let error = thrown(&workspace, &["--edit", "src"], &replace(file));
        assert_eq!(error["code"], "edit", "{file}: {error}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("nothing was changed; add --edit "),
            "{message}"
        );
    }
    // From another directory, which is where the paths of `aed` count from
    let call = "ash.aed(['replace', 'n > max', 'x', 'lib.rs'], { cwd: 'src' })";
    let error = thrown(
        &workspace,
        &["--edit", "other.txt", "--edit", "lib.rs"],
        call,
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("add --edit src/lib.rs"),
        "{error}"
    );
    assert_eq!(
        (workspace.text("src/lib.rs"), workspace.text("other.txt")),
        before
    );

    // To look needs no permission, and a file through its other name is the same.
    let code = "
const see = await ash.aed(['diff', 'other.txt'], { input: '@@ replace\\nn > max\\n@@ with\\nx' });
const link = await ash.aed(['replace', 'n > max', 'x', 'src/link.txt']);
const made = await ash.aed(['apply', 'c/new.txt'], { input: '@@ create\\nnew\\n' });
return [see, link, made].map(({ files }) => files[0].outcome);
";
    let output = script(
        &workspace,
        &["--edit", "./a/../other.txt", "--edit", "c"],
        code,
    );
    assert_eq!(returned(&output), json!(["planned", "written", "written"]));
    assert_eq!(workspace.text("other.txt"), "x\n");
    assert_eq!(workspace.text("c/new.txt"), "new\n");
}

/// Criterion 75: what both print with `ash` is what they print without.
#[test]
fn both_are_shown_as_they_are() {
    let workspace = Workspace::new();
    let line = |n: usize| format!("{n}. error: the tool says so if there is no file {n}\n");
    workspace.put("doc.md", (1..=400).map(line).collect::<String>());
    for args in [
        &["ard", "read", "doc.md:1-120"][..],
        &["ard", "read", "no-such-file.md"],
        &["aed", "replace", "400. error", "400. warning", "doc.md"],
        &["aed", "replace", "no such text", "x", "doc.md"],
    ] {
        // `aed` changes the file, so each has its own.
        fs::copy(workspace.path("doc.md"), workspace.path("a/doc.md")).unwrap();
        fs::copy(workspace.path("doc.md"), workspace.path("b/doc.md")).unwrap();
        let alone = Command::new(args[0])
            .args(&args[1..])
            .current_dir(workspace.path("a"))
            .output()
            .unwrap();
        let alone_exit = alone.status.code();
        let alone = [alone.stdout, alone.stderr].concat();
        let alone = String::from_utf8(alone).unwrap();
        assert!(!alone.is_empty(), "{args:?}");
        let output = workspace.run(&[&["run", "-C", "b", "--"], args].concat());
        assert_eq!(Some(output.exit), alone_exit, "{output:?}");
        let (_, shown) = output.out.split_once('\n').unwrap();
        // The name with which `aed` takes back this change is another one.
        let without_name = |text: &str| match text.split_once("(undo: ") {
            Some((start, rest)) => format!("{start}{}", &rest[rest.find(')').unwrap()..]),
            None => text.to_owned(),
        };
        assert_eq!(without_name(shown), without_name(&alone), "{args:?}");
    }
}

#[test]
fn several_paths_need_an_option_each() {
    let workspace = Workspace::new();
    let output = workspace.run(&["eval", "--edit", "a.rs", "b.rs", "return 1"]);
    assert_eq!(output.exit, 125);
    let hint = "--edit takes one path: --edit a.rs --edit b.rs";
    assert!(output.error.contains(hint), "{}", output.error);
}

/// Criterion 79: a change and its test as one call, with the real `aed`.
#[cfg(unix)]
#[test]
fn a_change_is_tested_in_the_same_call() {
    let workspace = package();
    let test = ["run", "--", "cargo", "test", "-q"];
    assert_eq!(workspace.run(&test).exit, 101);
    let ash = env!("CARGO_BIN_EXE_ash");
    let line = |change: &str| {
        let mut command = Command::new("sh");
        let model = workspace.command::<&str>(&[]);
        let text = format!("aed apply src/lib.rs <<'AED' && '{ash}' again\n{change}\nAED");
        command.arg("-c").arg(text).current_dir(&workspace.root);
        for (name, value) in model.get_envs() {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        finish(command, "")
    };
    // Without the change, there is nothing to test.
    let output = line("@@ replace\nno such line\n@@ with\nx");
    assert!(
        output.exit != 0 && !output.out.contains("again #"),
        "{output:?}"
    );
    let output = line("@@ replace\nn > max\n@@ with\nn >= max");
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(
        output.out.contains("[ash] again #1: cargo test -q\n"),
        "{output:?}"
    );

    // One that has gone through `ash` is not made twice either.
    let change = [
        "run",
        "aed replace max limit src/lib.rs --count 2 && cargo test -q",
    ];
    assert_eq!(workspace.run(&change).exit, 0);
    let code = workspace.text("src/lib.rs");
    let output = workspace.run(&["again"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(
        output.out.contains(" without aed: cargo test -q\n"),
        "{output:?}"
    );
    assert_eq!(workspace.text("src/lib.rs"), code);
}
