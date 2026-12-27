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

// ----- Names of directories -----

/// `ash` is called in the directory `a`, and `b` has the name `lib`. `a`, `b` and
/// `c` have a file `n.txt` each.
fn with_name() -> Workspace {
    let workspace = Workspace::new();
    for dir in ["a", "b", "c"] {
        workspace.put(&format!("{dir}/n.txt"), "old\n");
    }
    let output = finish(in_a(&workspace, &["bind", "lib", "../b"]), "");
    assert_eq!(output.exit, 0, "{output:?}");
    workspace
}

fn in_a(workspace: &Workspace, args: &[&str]) -> Command {
    let mut command = workspace.command(args);
    command.current_dir(workspace.path("a"));
    command
}

/// Runs a script, and returns its value or the error that it throws.
fn call_in_a(workspace: &Workspace, options: &[&str], code: &str) -> Value {
    call_with(
        in_a(workspace, &[&["eval", "-"], options].concat()),
        workspace,
        code,
    )
}

fn call_with(command: Command, workspace: &Workspace, code: &str) -> Value {
    let code = format!(
        "try {{ {code} }} catch (error) {{ return {{ ...error, message: error.message }}; }}"
    );
    let output = finish(command, &code);
    assert!(!workspace.path("a/@lib").exists(), "{output:?}");
    returned(&output)
}

/// What stands in the three files.
fn texts(workspace: &Workspace) -> [String; 3] {
    ["a", "b", "c"].map(|dir| {
        let text = workspace.text(&format!("{dir}/n.txt"));
        text.trim_end().to_owned()
    })
}

const CHANGE: &str =
    "return (await ash.aed(['replace', 'old', 'new', '@lib/n.txt'])).files[0].outcome;";

/// The option that an error suggests.
fn suggested(error: &Value) -> String {
    let message = error["message"].as_str().unwrap();
    let (_, rest) = message.split_once("add --edit ").expect(message);
    let option = rest.split([',', '\n']).next().unwrap();
    assert!(!option.contains('\''), "{option}");
    option.to_owned()
}

/// Criterion 83
#[test]
fn a_name_means_the_same_in_edit_and_in_the_script() {
    let whole = |workspace: &Workspace| workspace.path("b").to_str().unwrap().to_owned();
    for edit in ["@lib/n.txt", "@lib", "@lib/", "../b/n.txt", "../b", ".."] {
        let workspace = with_name();
        let value = call_in_a(&workspace, &["--edit", edit], CHANGE);
        assert_eq!(value, "written", "{edit}");
        assert_eq!(texts(&workspace), ["old", "new", "old"], "{edit}");
    }
    let workspace = with_name();
    let value = call_in_a(&workspace, &["--edit", &whole(&workspace)], CHANGE);
    assert_eq!(value, "written");

    // The other way round, a path in the script and a name in `--edit`
    let workspace = with_name();
    let code = "return (await ash.aed(['replace', 'old', 'new', '../b/n.txt', '--root', '..']))\
                .files[0].outcome;";
    assert_eq!(call_in_a(&workspace, &["--edit", "@lib"], code), "written");

    // From another directory, `--edit` still counts from that of `ash`.
    let workspace = with_name();
    let code = CHANGE.replace("])", "], { cwd: '../c' })");
    let value = call_in_a(&workspace, &["--edit", "@lib/n.txt"], &code);
    assert_eq!(value, "written");
    let code = "return (await ash.aed(['replace', 'new', 'old', 'n.txt'], { slot: 'lib' }))\
                .files[0].outcome;";
    let value = call_in_a(&workspace, &["--edit", "@lib/n.txt"], code);
    assert_eq!(value, "written");
}

/// Criterion 83: before anything is written.
#[test]
fn a_file_with_a_name_is_refused_outside_of_edit() {
    let workspace = with_name();
    for options in [
        &[][..],
        &["--edit", "."],
        &["--edit", "n.txt"],
        &["--edit", "../a"],
        &["--edit", "../c"],
        &["--edit", "@lib/other.txt"],
        &["--edit", "./@lib/n.txt"],
    ] {
        let error = call_in_a(&workspace, options, CHANGE);
        assert_eq!(error["code"], "edit", "{options:?}: {error}");
        assert_eq!(suggested(&error), "@lib/n.txt", "{options:?}");
        assert_eq!(texts(&workspace), ["old", "old", "old"], "{options:?}");
    }
    // One of several, wherever it stands
    for files in [
        "'n.txt', '@lib/n.txt'",
        "'@lib/n.txt', 'n.txt'",
        "'n.txt', '--file', '@lib/n.txt'",
        "'--file=@lib/n.txt', 'n.txt'",
    ] {
        let input = "@@ file *\\n@@ replace all\\nold\\n@@ with\\nnew\\n";
        let code = format!(
            "return (await ash.aed(['apply', {files}], {{ input: '{input}' }})).files.length;"
        );
        let error = call_in_a(&workspace, &["--edit", "."], &code);
        assert_eq!(error["code"], "edit", "{files}: {error}");
        assert_eq!(texts(&workspace), ["old", "old", "old"], "{files}");
    }
    // A file that only the input names is refused by `aed`.
    let code = "return await ash.aed(['apply', 'n.txt'], { input: \
                '@@ file n.txt\\n@@ append\\nx\\n@@ file @lib/n.txt\\n@@ append\\nx\\n' });";
    let error = call_in_a(&workspace, &["--edit", ".", "--edit", "@lib"], code);
    assert_eq!(error["code"], "undeclared_file", "{error}");
    // A link that leads out of the directory
    std::os::unix::fs::symlink(workspace.path("c"), workspace.path("b/link")).unwrap();
    let code = CHANGE.replace("@lib/", "@lib/link/");
    let error = call_in_a(&workspace, &["--edit", "@lib"], &code);
    assert_eq!(error["code"], "edit", "{error}");
    assert_eq!(texts(&workspace), ["old", "old", "old"]);

    // To look needs no permission.
    let code = "return (await ash.aed(['diff', '@lib/n.txt'], { input: '@@ append\\nx\\n' }))\
                .files[0].outcome;";
    assert_eq!(call_in_a(&workspace, &[], code), "planned");
}

/// Criterion 83: also new files, a correction and what takes a change back.
#[test]
fn every_command_of_aed_takes_a_name() {
    let workspace = with_name();
    let edit = ["--edit", ".", "--edit", "@lib"];
    let code = r"
const input = '@@ file *\n@@ replace all\nold\n@@ with\nnew\n';
const both = await ash.aed(['apply', 'n.txt', '@lib/n.txt'], { input });
const made = await ash.aed(['apply', '@lib/d/e.txt'], { input: '@@ create\nx\n' });
let retry;
try { await ash.aed(['apply', '@lib/n.txt'], { input: '@@ replace\nno\n@@ with\nnewer\n' }); }
catch (error) { retry = error.data.retry; }
const corrected = await ash.aed(retry, { input: '@@ replace\nnew\n' });
return [both, made, corrected].map(({ undo, files }) => [undo, files.map(f => f.outcome)]);
";
    let value = call_in_a(&workspace, &edit, code);
    let outcomes = |index: usize| value[index][1].clone();
    assert_eq!(outcomes(0), json!(["written", "written"]), "{value}");
    assert_eq!(outcomes(1), json!(["written"]));
    assert_eq!(outcomes(2), json!(["written"]));
    assert_eq!(texts(&workspace), ["new", "newer", "old"]);
    assert_eq!(workspace.text("b/d/e.txt"), "x\n");

    let undo = |index: usize| format!("return (await ash.aed({})).files.length;", value[index][0]);
    let error = call_in_a(&workspace, &["--edit", "."], &undo(2));
    assert_eq!(error["code"], "edit", "{error}");
    assert_eq!(texts(&workspace), ["new", "newer", "old"]);
    for index in [2, 1, 0] {
        assert!(call_in_a(&workspace, &edit, &undo(index)).is_number());
    }
    assert_eq!(texts(&workspace), ["old", "old", "old"]);
    assert!(!workspace.path("b/d").exists());
}

/// Criterion 84
#[test]
fn a_name_belongs_to_the_session_of_the_script() {
    // The directory of the command has a session of its own, in which the name
    // stands for another directory.
    let workspace = with_name();
    for dir in ["a", "c"] {
        fs::create_dir(workspace.path(dir).join(".git")).unwrap();
    }
    let without_id = |dir: &str, args: &[&str]| {
        let mut command = workspace.command(args);
        command
            .current_dir(workspace.path(dir))
            .env_remove("ASH_SESSION")
            .env_remove("CLAUDE_CODE_SESSION_ID");
        command
    };
    let bound = finish(without_id("a", &["bind", "lib", "../b"]), "");
    assert_eq!(bound.exit, 0, "{bound:?}");
    let bound = finish(without_id("c", &["bind", "lib", "."]), "");
    assert_eq!(bound.exit, 0, "{bound:?}");
    let code = CHANGE.replace("])", "], { cwd: '../c' })");
    let command = without_id("a", &["eval", "--edit", "@lib/n.txt", "-"]);
    assert_eq!(call_with(command, &workspace, &code), "written");
    assert_eq!(texts(&workspace), ["old", "new", "old"]);

    // One that was given as an option
    let bind = ["--session", "other", "bind", "lib", "../c"];
    assert_eq!(finish(in_a(&workspace, &bind), "").exit, 0);
    let command = ["--session", "other", "eval", "--edit", "../c", "-"];
    let command = in_a(&workspace, &command);
    assert_eq!(call_with(command, &workspace, CHANGE), "written");
    assert_eq!(texts(&workspace), ["old", "new", "new"]);
}

/// Criterion 84: `--edit` is what somebody has seen before the script began.
#[test]
fn a_name_that_moves_opens_no_other_directory() {
    let workspace = with_name();
    let code = format!(
        "await ash.run(['ash', 'bind', '--force', 'lib', '../c']);\n{}",
        CHANGE
    );
    let error = call_in_a(&workspace, &["--edit", "@lib"], &code);
    assert_eq!(error["code"], "edit", "{error}");
    // Not the name, which was given already.
    assert_eq!(
        suggested(&error),
        workspace.path("c/n.txt").to_str().unwrap()
    );
    assert_eq!(texts(&workspace), ["old", "old", "old"]);
    let edit = suggested(&error);
    assert_eq!(call_in_a(&workspace, &["--edit", &edit], CHANGE), "written");
    assert_eq!(texts(&workspace), ["old", "old", "new"]);

    // A command that had to wait for its turn is checked when it starts.
    let workspace = with_name();
    let code = format!(
        "const bound = ash.run(['ash', 'bind', '--force', 'lib', '../c']);\n\
         const change = async () => {{ {CHANGE} }};\n\
         const [, value] = await Promise.all([bound, change()]);\n\
         return value;"
    );
    let error = call_in_a(&workspace, &["--edit", "@lib", "-j", "1"], &code);
    assert_eq!(error["code"], "edit", "{error}");
    assert_eq!(texts(&workspace), ["old", "old", "old"]);
}

/// Puts a program `aed` before the real one, which the script can still start.
fn with_other_aed(workspace: &Workspace, command: &mut Command, script: &str) {
    fs::create_dir_all(workspace.path("bin")).unwrap();
    let program = workspace.put("bin/aed", format!("#!/bin/sh\n{script}\n"));
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    fs::set_permissions(program, mode).unwrap();
    let path = command.get_envs().find(|(name, _)| *name == "PATH");
    let path = path.unwrap().1.unwrap().to_str().unwrap().to_owned();
    let path = format!("{}:{path}", workspace.path("bin").display());
    command.env("PATH", path);
}

/// Criterion 84: if a name moves right between the check and the change, the
/// error says what has changed and how to take it back.
#[test]
fn a_change_elsewhere_is_never_passed_over() {
    let workspace = with_name();
    let mut command = in_a(&workspace, &["eval", "--edit", "@lib", "-"]);
    let moves = "PATH=${PATH#*:}\n\
                 case $* in *replace*) ash bind --force lib ../c >&2 ;; esac\n\
                 exec aed \"$@\"";
    with_other_aed(&workspace, &mut command, moves);
    let error = call_with(command, &workspace, CHANGE);
    assert_eq!(error["code"], "edit", "{error}");
    assert_eq!(texts(&workspace), ["old", "old", "new"]);
    let message = error["message"].as_str().unwrap();
    let (what, undo) = message.split_once("\nto take it back, in ").unwrap();
    let file = workspace.path("c/n.txt");
    assert!(what.contains(file.to_str().unwrap()), "{message}");
    let (dir, undo) = undo.split_once(": ").unwrap();
    assert_eq!(dir, workspace.path("a").to_str().unwrap());
    let undone = finish(in_a(&workspace, &["run", undo]), "");
    assert_eq!(undone.exit, 0, "{undone:?}");
    assert_eq!(texts(&workspace), ["old", "old", "old"]);
}

/// Criterion 85
#[test]
fn a_directory_that_looks_like_a_name_is_none() {
    let workspace = Workspace::new();
    fs::create_dir(workspace.path("a/@types")).unwrap();
    workspace.put("a/@types/n.txt", "old\n");
    let change = |file: &str| CHANGE.replace("@lib/n.txt", file);
    for edit in ["@types", "./@types/n.txt", "."] {
        workspace.put("a/@types/n.txt", "old\n");
        for file in ["@types/n.txt", "./@types/n.txt"] {
            let code = change(file).replace("'old', 'new'", "'-E', 'old|new', 'new.'");
            let value = call_in_a(&workspace, &["--edit", edit], &code);
            assert_eq!(value, "written", "{edit} {file}");
        }
    }
    workspace.put("a/@types/n.txt", "old\n");
    for file in ["@types/n.txt", "./@types/n.txt"] {
        let error = call_in_a(&workspace, &["--edit", "x"], &change(file));
        assert_eq!(suggested(&error), file);
    }

    // Both at once: `aed` does not choose, and neither does `--edit`.
    workspace.put("b/n.txt", "old\n");
    let bound = finish(in_a(&workspace, &["bind", "types", "../b"]), "");
    assert_eq!(bound.exit, 0, "{bound:?}");
    let error = call_in_a(&workspace, &["--edit", "."], &change("@types/n.txt"));
    assert_eq!(error["code"], "usage");
    let message = error["message"].as_str().unwrap();
    assert!(message.ends_with("write ./@types"), "{message}");
    let output = finish(
        in_a(&workspace, &["eval", "--edit", "@types", "return 1"]),
        "",
    );
    assert_eq!(output.exit, 125);
    assert!(output.error.contains("write ./@types"), "{output:?}");
    let value = call_in_a(
        &workspace,
        &["--edit", "./@types"],
        &change("./@types/n.txt"),
    );
    assert_eq!(value, "written");
    assert_eq!(workspace.text("b/n.txt"), "old\n");
}

/// Criterion 85
#[test]
fn a_name_that_nobody_knows_is_an_error() {
    let workspace = with_name();
    let code = CHANGE.replace("@lib/", "@no/");
    let error = call_in_a(&workspace, &["--edit", "."], &code);
    assert_eq!(error["code"], "usage");
    let message = error["message"].as_str().unwrap();
    let start = "aed: @no/n.txt: no directory has the name 'no'; there is @lib;";
    assert!(message.starts_with(start), "{message}");
    assert_eq!(error["data"]["problems"][0]["path"], "@no/n.txt");

    for (edit, problem) in [
        (
            "@no",
            "--edit @no: aed: @no: no directory has the name 'no'",
        ),
        ("@lib/../c", "'..' cannot follow a name"),
    ] {
        let output = finish(in_a(&workspace, &["eval", "--edit", edit, "return 1"]), "");
        assert_eq!(output.exit, 125, "{output:?}");
        assert!(output.error.contains(problem), "{output:?}");
    }

    // 0.3.0 takes `@lib` for a directory that is not there yet.
    let old = r#"case $* in *diff*) ;; *) exit 9 ;; esac
echo '{"data":{"files":[{"path":"@lib/x","resolved_path":null,"outcome":"planned"}]},"truncated":false,"next":null,"error":null}'"#;
    for edit in ["@lib", "../b"] {
        let mut command = in_a(&workspace, &["eval", "--edit", edit, "-"]);
        with_other_aed(&workspace, &mut command, old);
        let output = finish(command, CHANGE);
        assert_ne!(output.exit, 0);
        let needs = "names such as @lib need aed 0.4.0 or newer";
        assert!(output.error.contains(needs), "{output:?}");
    }
    let mut command = in_a(&workspace, &["eval", "--edit", "@lib", "-"]);
    command.env("PATH", "/usr/bin:/bin");
    let output = finish(command, CHANGE);
    assert!(
        output.error.contains("command not found: aed"),
        "{output:?}"
    );
    assert_eq!(texts(&workspace), ["old", "old", "old"]);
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
