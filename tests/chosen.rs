//! What `ard` and `aed` print, which `ash` shows as it is. Here, both are a program
//! for tests under their names; `tests/tools.rs` has the real ones.

mod common;

use std::fs;
use std::process::Command;

use common::{Output, Workspace, aid, finish};
use serde_json::json;

/// A workspace where `ard` and `aed` are programs in the folder `bin`, and `check`,
/// whose name says that it is a kind of test.
fn workspace() -> Workspace {
    let workspace = Workspace::new();
    fs::create_dir(workspace.path("bin")).unwrap();
    for tool in ["ard", "aed", "check"] {
        let name = format!("{tool}{}", std::env::consts::EXE_SUFFIX);
        fs::copy(aid(), workspace.path("bin").join(name)).unwrap();
    }
    workspace
}

fn command(workspace: &Workspace, args: &[&str]) -> Command {
    let mut command = workspace.command(args);
    let path = command.get_envs().find(|(name, _)| *name == "PATH");
    let path = path.unwrap().1.unwrap().to_owned();
    let path = [workspace.path("bin")]
        .into_iter()
        .chain(std::env::split_paths(&path));
    command.env("PATH", std::env::join_paths(path).unwrap());
    command
}

fn run(workspace: &Workspace, args: &[&str]) -> Output {
    finish(command(workspace, args), "")
}

/// About a document, whose text has the form of errors.
fn document(lines: usize) -> String {
    let line = |n: usize| match n % 5 {
        0 => format!("error: {n} is what the tool says if the file is missing\n"),
        1 => format!("{n}. FAILED tests are listed with their names, 漢字 included\n"),
        2 => "\n".to_owned(),
        _ => format!("Line {n} of the document says how it works and what it does not do.\n"),
    };
    (1..=lines).map(line).collect()
}

/// What stands below the first line.
fn below(output: &Output) -> &str {
    output.out.split_once('\n').unwrap().1
}

fn length(text: &str) -> usize {
    text.chars().count()
}

fn start(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// Criterion 75
#[test]
fn what_they_print_is_shown_as_it_is() {
    let workspace = workspace();
    let text = document(400);
    assert!((15_000..29_000).contains(&length(&text)));
    let file = workspace.put("doc", &text);
    let path = workspace.path("bin").join("ard");
    let path = path.to_str().unwrap();
    for tool in ["ard", "aed", path] {
        // The second failure is not compared with the first one.
        for code in ["0", "1", "1"] {
            let output = run(&workspace, &["run", "--", tool, "print", &file, code]);
            assert_eq!(output.exit.to_string(), code);
            assert_eq!(below(&output), text, "{tool} {code}");
        }
    }
    let output = run(&workspace, &["again", "9"]);
    assert!(below(&output).ends_with(&text), "{}", output.out);
    let output = run(&workspace, &["log", "1"]);
    assert!(output.out.ends_with(&text), "{}", output.out);

    // Any other program is cut as before.
    for code in ["0", "1"] {
        let output = run(&workspace, &["run", "--", "aid", "print", &file, code]);
        assert!(length(&output.out) < 8000);
        assert!(output.out.contains("recognised"), "{}", output.out);
    }
}

/// Criterion 75
#[test]
fn colours_and_secrets_are_not_shown() {
    let workspace = workspace();
    workspace.put("env", "TOKEN=correct-horse-battery\n");
    let text = document(300);
    let given = format!("\u{1b}[31mkey: correct-horse-battery\u{1b}[0m\r\n{text}");
    let file = workspace.put("doc", given);
    let args = ["run", "--env-file", "env", "--", "ard", "print", &file, "1"];
    for json in [false, true] {
        let output = match json {
            true => run(&workspace, &[&args[..1], &["--json"], &args[1..]].concat()),
            false => run(&workspace, &args),
        };
        assert!(!output.out.contains("correct-horse"), "{}", output.out);
        let shown = match json {
            true => output.json()["data"]["results"][0]["output"]
                .as_str()
                .unwrap()
                .to_owned(),
            false => below(&output).to_owned(),
        };
        assert!(shown.starts_with(&format!("key: ***\n{text}")), "{shown}");
    }
}

/// Follows the commands that `ash` prints, and returns all lines of the document.
fn read_on(workspace: &Workspace, first: &Output) -> String {
    let mut all = String::new();
    let mut out = first.out.clone();
    for _ in 0..20 {
        assert!(length(&out) <= 30_000, "{}", length(&out));
        assert!(!out.contains("recognised") && !out.contains("error lines"));
        let own = |line: &&str| line.starts_with('[');
        let lines = out.lines().filter(|line| !own(line));
        let lines = lines.map(|line| line.to_owned() + "\n");
        all.extend(lines);
        let next = out.lines().filter(own).find_map(|line| {
            let command = line.split_once("ash log ")?.1;
            Some(command.to_owned())
        });
        match next {
            Some(which) => out = run(workspace, &["log", &which]).out,
            None => return all,
        }
    }
    panic!("there is no end");
}

/// Criterion 76
#[test]
fn a_long_one_goes_on_with_the_command_that_is_printed() {
    let workspace = workspace();
    let text = document(3000);
    assert!(length(&text) > 90_000);
    let file = workspace.put("doc", &text);
    for code in ["0", "1"] {
        let output = run(&workspace, &["run", "--", "ard", "print", &file, code]);
        assert!(length(&output.out) > 29_000, "{}", length(&output.out));
        assert!(below(&output).starts_with(&start(&text, 20_000)));
        // `ash log` repeats the command in a line of its own.
        let mark = output.out.lines().rev().nth(1).unwrap();
        assert!(mark.ends_with("-3000 left out]"), "{mark}");
        assert_eq!(read_on(&workspace, &output), text);
    }
    // Whoever gives a limit gets that.
    let mut small = command(&workspace, &["run", "--", "ard", "print", &file]);
    small.env("ASH_MAX_CHARS", "5000");
    let small = finish(small, "").out;
    assert!((4500..=5000).contains(&length(&small)));
    for max in ["60", "200", "3000"] {
        let args = ["run", "--max-chars", max, "--", "ard", "print", &file, "1"];
        for args in [args.to_vec(), [&["run", "--json"], &args[1..]].concat()] {
            let output = run(&workspace, &args);
            let shown = match args[1] {
                "--json" => output.json()["data"]["results"][0]["output"].to_string(),
                _ => output.out,
            };
            assert!(
                length(&shown) <= max.parse::<usize>().unwrap() + 100,
                "{shown}"
            );
        }
    }

    let output = run(
        &workspace,
        &["run", "--json", "--", "ard", "print", &file, "1"],
    );
    let output = output.json();
    let result = &output["data"]["results"][0];
    let counts = ["error_lines", "error_lines_shown"].map(|name| &result[name]);
    assert_eq!(counts, [0, 0]);
    assert_eq!(
        (&output["truncated"], &result["truncated"]),
        (&json!(true), &json!(true))
    );
    let shown = 3000 - result["omitted_lines"].as_u64().unwrap();
    let next = output["next"].as_array().unwrap().last().unwrap();
    let run_number = result["run"].as_u64().unwrap();
    assert_eq!(*next, format!("{run_number}:{}-3000", shown + 1));
}

/// Criterion 76: JSON of these tools is a single line.
#[test]
fn a_line_that_is_too_long_can_be_read_too() {
    let workspace = workspace();
    let file = workspace.put("line", "x".repeat(50_000) + "\n");
    let output = run(&workspace, &["run", "--", "ard", "print", &file]);
    assert!(length(&output.out) <= 30_000);
    assert!(output.out.contains(" characters left out]"));
    assert!(output.out.ends_with("Full log: ash log 1 --raw\n"));
    let whole = run(&workspace, &["log", "1", "--raw"]);
    assert_eq!(length(&whole.out), 50_001);
}

/// Criterion 77
#[test]
fn nothing_else_may_have_a_part_in_it() {
    let workspace = workspace();
    let text = document(200);
    let file = workspace.put("doc", &text);
    let line = |line: &str| {
        let line = line.replace("DOC", &format!("'{file}'"));
        run(&workspace, &["run", &line])
    };
    let output = line("ard print DOC && aed print DOC 1");
    assert_eq!(below(&output), text.repeat(2));
    // The changes for `aed` can come from anything.
    let output = line("aid print DOC | aed cat");
    assert_eq!(below(&output), text);

    for command in [
        "aid out a && ard print DOC 1",
        "aid print DOC 1; ard fail 1",
        "ard print DOC; aid fail 1",
        "ard print DOC 1 | aid cat",
        "aid print DOC 1 | ard cat",
    ] {
        let output = line(command);
        assert!(length(&output.out) <= 8000, "{command}");
        assert!(
            output.out.contains("recognised"),
            "{command}: {}",
            output.out
        );
    }
}

/// Criterion 77
#[cfg(unix)]
#[test]
fn a_text_for_the_shell_can_have_patterns() {
    let workspace = workspace();
    let text = document(300);
    workspace.put("a/one.md", &text);
    for shell in ["ard print a/*.md", "cd a && ard print one.md"] {
        let output = run(&workspace, &["run", "--shell", shell]);
        assert_eq!(below(&output), text, "{shell}");
    }
}

/// Criterion 78
#[test]
fn several_directories_share_the_limit() {
    let workspace = workspace();
    let text = document(150);
    let long = document(1000);
    for dir in ["a", "b", "c"] {
        workspace.put(&format!("{dir}/doc"), &text);
        workspace.put(&format!("{dir}/long"), &long);
    }
    let dirs = ["run", "-C", "a", "-C", "b", "-C", "c", "--", "ard", "print"];
    let output = run(&workspace, &[&dirs[..], &["doc"]].concat());
    assert_eq!(output.out.matches(&text).count(), 3, "{}", output.out);

    let output = run(&workspace, &[&dirs[..], &["long"]].concat());
    assert!((28_000..=30_000).contains(&length(&output.out)));
    assert_eq!(output.out.matches("Full log: ash log ").count(), 3);
    assert_eq!(output.out.matches(&start(&long, 5000)).count(), 3);
    let args = [&["run", "--max-total-chars", "9000"], &dirs[1..], &["long"]].concat();
    assert!(length(&run(&workspace, &args).out) <= 9000);

    let args = [&["run", "--json"], &dirs[1..], &["long"]].concat();
    let output = run(&workspace, &args).json();
    let results = output["data"]["results"].as_array().unwrap();
    let shown = results
        .iter()
        .map(|one| length(one["output"].as_str().unwrap()));
    assert!((28_000..=30_000).contains(&shown.sum::<usize>()));
}

/// Criterion 78
#[test]
fn one_from_the_background_is_shown_in_the_same_way() {
    let workspace = workspace();
    let text = document(300);
    let file = workspace.put("doc", &text);
    let hold = workspace.put("hold", "");
    let line = format!("aed wait-or-fail '{hold}' 0; ard print '{file}' 1");
    let output = run(&workspace, &["run", "--detach-after", "100ms", &line]);
    assert_eq!(output.exit, 75);
    fs::remove_file(&hold).unwrap();
    let output = run(&workspace, &["wait", "1"]);
    assert_eq!(output.exit, 1);
    assert_eq!(below(&output), text);

    let output = run(&workspace, &["start", "doc", "--", "ard", "print", &file]);
    assert_eq!(output.exit, 0, "{output:?}");
    run(&workspace, &["wait", "doc"]);
    let output = run(&workspace, &["log", "doc"]);
    assert!(output.out.contains(&text), "{}", output.out);
}

/// `aed note FILE TEXT` stands for a change: it adds a line each time.
fn changes(workspace: &Workspace) -> usize {
    workspace.text("changed").lines().count()
}

/// Criterion 79
#[test]
fn again_goes_on_with_the_last_other_command() {
    let workspace = workspace();
    run(&workspace, &["run", "--", "check", "out", "older"]);
    run(&workspace, &["run", "--", "check", "out", "tested"]);
    run(&workspace, &["run", "--", "aed", "note", "changed", "x"]);
    run(&workspace, &["run", "ard out a && aed out b | aid cat"]);
    for number in 5..=6 {
        let output = run(&workspace, &["again"]);
        assert_eq!(output.exit, 0, "{output:?}");
        let start = format!(
            "[ash] again #{}: check out tested\n",
            if number == 5 { 2 } else { 5 }
        );
        assert!(below(&output).starts_with(&start), "{}", output.out);
        assert!(output.out.contains("#5 ") || number == 6, "{}", output.out);
    }
    assert_eq!(changes(&workspace), 1);

    // Whoever names it wants it.
    let output = run(&workspace, &["again", "3"]);
    assert!(below(&output).starts_with("[ash] again #3: aed note changed x\n"));
    assert_eq!(changes(&workspace), 2);
}

/// Criterion 79
#[test]
fn again_leaves_out_the_change_of_a_command_line() {
    let workspace = workspace();
    let line = "aed note ../changed x && check note ../tested x";
    let args = ["run", "-j", "1", "-C", "a", "-C", "b", line];
    assert_eq!(run(&workspace, &args).exit, 0);
    for of in [2, 4] {
        let output = run(&workspace, &["again"]);
        assert_eq!(output.exit, 0, "{output:?}");
        let words = if of == 2 { " without aed" } else { "" };
        let command = format!("[ash] again #{of}{words}: check note ../tested x\n");
        assert!(output.out.contains(&command), "{}", output.out);
        assert!(output.out.contains("[a] #") && output.out.contains("[b] #"));
    }
    assert_eq!(changes(&workspace), 2);
    assert_eq!(workspace.text("tested").lines().count(), 6);

    // The change has read the input, so nothing else needs it.
    let line = "aed apply && check out tested";
    let given = finish(command(&workspace, &["run", "--stdin", line]), "x\n");
    assert_eq!(given.exit, 0, "{given:?}");
    let output = run(&workspace, &["again"]);
    assert!(
        output
            .out
            .ends_with("without aed: check out tested\ntested\n"),
        "{output:?}"
    );
}

/// Criterion 79
#[test]
fn again_does_not_guess_what_is_left() {
    let workspace = workspace();
    let nothing = "[ash] nothing was run: ";
    run(&workspace, &["run", "--", "aed", "note", "changed", "x"]);
    let output = run(&workspace, &["again"]);
    let error = "only ard and aed have run so far, which are not repeated\nto run #1 again all \
                 the same: ash again 1\n";
    assert_eq!(
        (output.exit, output.error),
        (125, nothing.to_owned() + error)
    );

    run(&workspace, &["run", "aed note changed x || aid out failed"]);
    let mut run_number = 2;
    if cfg!(unix) {
        let text = "for n in 1; do aed note changed x; done; check out tested";
        run(&workspace, &["run", "--shell", text]);
        run_number = 3;
    }
    let output = run(&workspace, &["again"]);
    assert_eq!(output.exit, 125);
    let start = format!("{nothing}#{run_number} changes something with aed");
    assert!(output.error.starts_with(&start), "{}", output.error);
    let end = format!("ash again {run_number}\n");
    assert!(output.error.ends_with(&end), "{}", output.error);
    assert_eq!(changes(&workspace), run_number);

    // What was before the end of the session belongs to something else.
    run(&workspace, &["run", "--", "check", "out", "tested"]);
    run(&workspace, &["end"]);
    run(&workspace, &["run", "--", "aed", "note", "changed", "x"]);
    let output = run(&workspace, &["again"]);
    assert!(
        output.error.contains("only ard and aed have run"),
        "{output:?}"
    );
}

/// Criterion 87
#[test]
fn again_only_repeats_what_is_known_as_a_build_or_a_test() {
    let workspace = workspace();
    let done = |text: &str| run(&workspace, &["run", text]);
    let again = || run(&workspace, &["again"]);
    // What would add a line each time, and what only looks.
    done("aid note changed x");
    done("ls > files");
    let output = again();
    assert_eq!(output.exit, 125, "{output:?}");
    let error = "[ash] nothing was run: no run so far is known as a build, a test, a check or a \
                 linter\nlatest: #2 ls > files\n        #1 aid note changed x\nto run one of them \
                 again: ash again 1\n";
    assert_eq!(output.error, error);
    assert_eq!(changes(&workspace), 1);

    done("check out tested && aed note changed x");
    done("git push nowhere-at-all");
    let output = again();
    let start = "[ash] again #3 without aed: check out tested\ntested\n";
    assert_eq!(below(&output), start, "{}", output.out);
    assert_eq!(changes(&workspace), 2);

    // What could have been meant is named, once it is newer.
    let output = again();
    assert_eq!(below(&output), "[ash] again #5: check out tested\ntested\n");
    done("aid out other");
    let output = again();
    let note = "newer, but not known as a build or a test: #7 aid out other; to repeat it: ash \
                again 7\n";
    assert!(
        below(&output).starts_with("[ash] again #6: ") && output.out.contains(note),
        "{}",
        output.out
    );
    done("aid out more");
    let json = run(&workspace, &["again", "--json"]).json();
    let notes = json["data"]["results"][0]["notes"].to_string();
    assert!(notes.contains("#9 aid out more"), "{json}");

    // Whoever has repeated it once wants it again.
    assert_eq!(run(&workspace, &["again", "7"]).exit, 0);
    assert!(below(&again()).starts_with("[ash] again #11: aid out other\n"));
    // But not in another directory
    run(&workspace, &["run", "-C", "a", "aid out other"]);
    assert!(below(&again()).starts_with("[ash] again #12: aid out other\n"));
}

/// Criterion 87: a script can have any name, but its output tells.
#[test]
fn again_knows_a_test_by_its_output() {
    let workspace = workspace();
    let log = "x\n\x1b[32mtest result: ok. 3 passed; 0 failed; 0 ignored\x1b[0m\n\n";
    workspace.put("log", "line\n".repeat(60_000) + log);
    run(&workspace, &["run", "aid print log 1"]);
    run(&workspace, &["run", "cat log"]);
    let output = run(&workspace, &["again"]);
    assert!(
        output.out.contains("again #1: aid print log 1\n"),
        "{output:?}"
    );
}

/// Criterion 87
#[test]
fn again_leaves_a_job_to_restart() {
    let workspace = workspace();
    run(&workspace, &["run", "--", "check", "out", "tested"]);
    let start = ["start", "x", "--wait-pattern", "holding", "--"];
    run(
        &workspace,
        &[&start[..], &["aid", "hold", "pids", "60000"]].concat(),
    );
    run(&workspace, &["stop", "x"]);
    run(&workspace, &["again", "x"]);
    run(&workspace, &["stop", "x"]);
    let output = run(&workspace, &["again"]);
    assert!(
        output.out.contains("again #1: check out tested\n"),
        "{output:?}"
    );
}
