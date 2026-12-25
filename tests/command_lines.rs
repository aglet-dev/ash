//! What a command line does, once it is read. How it is read is tested in
//! `src/cmdline.rs`.

mod common;

use common::Workspace;

/// Criterion 4: every row of the table of syntax, on every system the same.
#[test]
fn every_kind_of_syntax_does_what_a_shell_does() {
    let workspace = Workspace::new();
    workspace.put("in", "from a file\n");
    for (line, expected) in [
        ("aid out x | aid upper", "X\n"),
        ("aid out x | aid upper | aid cat", "X\n"),
        ("aid out a && aid out b", "a\nb\n"),
        ("aid fail 1 && aid out b || aid out c", "c\n"),
        // From left to right, and not `&&` first
        ("aid out a || aid out b && aid out c", "a\nc\n"),
        ("aid out a; aid out b\naid out c", "a\nb\nc\n"),
        ("aid out a | aid upper && aid out b | aid upper", "A\nB\n"),
        ("X=1 Y='2 3' aid env Y && aid env X", "Y=2 3\nX=(none)\n"),
        ("aid cat < in", "from a file\n"),
        ("aid cat < in | aid upper", "FROM A FILE\n"),
        // What is redirected does not go to the pipe.
        ("aid err x 2>&1 | aid upper", "X\n"),
        ("aid err x | aid upper", "x\n"),
        ("aid out x >&2 | aid upper", "x\n"),
        (
            "aid args 'a b' \"c d\" e\\ f ''",
            "[a b]\n[c d]\n[e f]\n[]\n",
        ),
        (
            "aid args '$HOME' \"\\$x\" '*' \\*",
            "[$HOME]\n[$x]\n[*]\n[*]\n",
        ),
        ("aid args .\\build.cmd C:\\x", "[.\\build.cmd]\n[C:\\x]\n"),
    ] {
        let output = workspace.line(line);
        // Every line that is printed starts with something else.
        let printed = output.out.split_once('\n').unwrap().1;
        assert_eq!(printed, expected, "{line}: {output:?}");
        assert_eq!(output.exit, 0, "{line}");
    }
}

/// Criterion 4
#[test]
fn files_get_what_a_shell_would_write_to_them() {
    let workspace = Workspace::new();
    for (line, file, shown) in [
        ("aid out x > f", "x\n", ""),
        ("aid out x > f; aid out y >> f", "x\ny\n", ""),
        ("aid out x > f; aid out y > f", "y\n", ""),
        ("aid err x 2> f", "x\n", ""),
        ("aid err x 2> f; aid err y 2>> f", "x\ny\n", ""),
        ("aid out x 2> f", "", "x\n"),
        ("aid err x > f", "", "x\n"),
        ("aid err x &> f; aid out y &>> f", "x\ny\n", ""),
        // The order counts.
        ("aid err x > f 2>&1", "x\n", ""),
        ("aid err x 2>&1 > f", "", "x\n"),
        ("aid out x 2>&1 > f", "x\n", ""),
        ("aid out x > /dev/null 2> f", "", ""),
        ("aid out x > /dev/stderr 2> f", "", "x\n"),
        ("aid out x 2> f > /dev/stderr", "x\n", ""),
        ("aid out x > f | aid cat", "x\n", ""),
        // All files are made, and the last one is used.
        ("aid out x > g > f", "x\n", ""),
    ] {
        let _ = std::fs::remove_file(workspace.path("a/f"));
        let output = workspace.run(&["run", "-C", "a", line]);
        assert_eq!(output.exit, 0, "{line}: {output:?}");
        assert_eq!(workspace.text("a/f"), file, "{line}");
        assert_eq!(output.out.split_once('\n').unwrap().1, shown, "{line}");
    }
    assert_eq!(workspace.text("a/g"), "");
}

/// Criterion 4: both streams of one program in one file keep their order.
#[test]
fn two_streams_share_one_file() {
    let workspace = Workspace::new();
    let output = workspace.line("aid both > f 2>&1 && aid both");
    assert_eq!(output.exit, 0);
    let expected: String = (0..50).map(|n| format!("out {n}\nerr {n}\n")).collect();
    assert_eq!(workspace.text("f"), expected);
    // So does the log.
    assert_eq!(String::from_utf8(workspace.log(1)).unwrap(), expected);
}

#[test]
fn a_file_that_cannot_be_opened_is_a_failure() {
    let workspace = Workspace::new();
    let output = workspace.line("aid touch ran > no/such/file || aid out next");
    assert_eq!((output.exit, &*output.body()), (0, "next\n"));
    assert!(
        output.out.contains("[ash] cannot open no/such/file: "),
        "{}",
        output.out
    );
    assert!(!workspace.path("ran").exists());
    let output = workspace.line("aid cat < missing");
    assert_eq!(output.exit, 1, "{output:?}");
}

/// Criterion 5
#[test]
fn a_pipeline_fails_if_one_of_its_commands_does() {
    let workspace = Workspace::new();
    for (line, exit) in [
        ("aid fail 3 | aid cat", 3),
        ("aid out x | aid fail 4", 4),
        // The rightmost one counts.
        ("aid fail 3 | aid fail 4 | aid cat", 4),
        ("aid out x | aid cat", 0),
        ("aid fail 3 | aid cat && aid out no", 3),
        ("aid fail 3 | aid cat || aid out yes", 0),
        ("no-such-program | aid cat", 127),
        ("aid out x | no-such-program", 127),
    ] {
        let output = workspace.line(line);
        assert_eq!(output.exit, exit, "{line}: {output:?}");
    }
}

/// Criterion 5
#[cfg(unix)]
#[test]
fn a_writer_whose_reader_has_enough_has_not_failed() {
    let workspace = Workspace::new();
    let output = workspace.line("aid flood | aid head");
    assert_eq!((output.exit, &*output.body()), (0, "y\n"), "{output:?}");
    // At the end of a pipeline, nobody has stopped reading.
    let output = workspace.run(&["run", "--shell", "kill -PIPE $$"]);
    assert_eq!(output.exit, 128 + libc::SIGPIPE);
}

/// Criterion 5
#[test]
fn a_failure_before_a_semicolon_is_mentioned() {
    let workspace = Workspace::new();
    let output = workspace.line("aid fail 3; aid out done");
    assert_eq!(output.exit, 0);
    let note = "[ash] `aid fail 3` before a `;` has failed with exit code 3\n";
    assert!(output.out.ends_with(note), "{}", output.out);
    let output = workspace.run(&[
        "run",
        "--json",
        "aid fail 3\naid fail 4 || aid out done; aid fail 5",
    ]);
    let json = output.json();
    let result = &json["data"]["results"][0];
    assert_eq!(output.exit, 5);
    let masked = serde_json::json!([{ "command": "aid fail 3", "exit_code": 3 }]);
    assert_eq!(result["masked_failures"], masked);
    // Without one, the field is not there.
    let json = workspace
        .run(&["run", "--json", "aid fail 3 || aid out x"])
        .json();
    assert!(json["data"]["results"][0].get("masked_failures").is_none());
}

/// Criterion 6: each kind of syntax that `ash` does not have.
#[test]
fn nothing_runs_if_any_part_is_out_of_reach() {
    let workspace = Workspace::new();
    for (rest, found, column) in [
        ("aid out $HOME", "$HOME", 28),
        ("aid out $(aid out x)", "$(", 28),
        ("aid out `aid out x`", "`", 28),
        ("aid out *", "*", 28),
        ("aid out a?", "?", 29),
        ("aid out [ab]", "[ab]", 28),
        ("aid out {a,b}", "{a,b}", 28),
        ("aid out ~", "~", 28),
        ("aid out x & aid out y", "&", 30),
        ("(aid out x)", "(", 20),
        ("{ aid out x; }", "{", 20),
        ("aid cat << EOF", "<<", 28),
        ("! aid out x", "!", 20),
        ("aid out x # comment", "#", 30),
        ("aid out x |& aid cat", "|&", 30),
        ("aid out x 3> f", "3>", 30),
        ("if aid out x; then aid out y; fi", "if", 20),
        ("for f in a b; do aid out f; done", "for", 20),
        ("export X=1", "export", 20),
        ("source file", "source", 20),
        ("cd a && aid touch ran", "cd", 20),
    ] {
        let line = format!("aid touch ran   && {rest}");
        let output = workspace.run(&["run", "-C", "b", &line]);
        assert_eq!(output.exit, 125, "{line}");
        assert_eq!(output.out, "");
        let place = format!("[ash] nothing was run: `{found}` at column {column}: ");
        assert!(output.error.starts_with(&place), "{line}: {}", output.error);
        // The whole command, with its options
        let use_shell = "\na shell can run it: ash run -C b --shell ";
        let in_file = "\nto leave it running, send its output to a file: ash run -C b --shell ";
        let hint = match found {
            "&" if cfg!(windows) => "; to run one after the other, write ';'",
            "&" => in_file,
            _ => use_shell,
        };
        assert!(output.error.contains(hint), "{line}: {}", output.error);
        assert!(!workspace.path("b/ran").exists(), "{line}");
    }
}

/// Criterion 6
#[test]
fn a_change_of_directory_becomes_an_option() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("a/sub")).unwrap();
    let output = workspace.run(&["run", "--timeout", "9", "cd a/sub && aid touch ran"]);
    assert_eq!(output.exit, 125);
    let hint = if cfg!(windows) {
        "use: ash run --timeout 9 -C a/sub \"aid touch ran\"\n"
    } else {
        "use: ash run --timeout 9 -C a/sub 'aid touch ran'\n"
    };
    assert!(output.error.ends_with(hint), "{}", output.error);
    assert!(!workspace.path("a/sub/ran").exists() && !workspace.path("ran").exists());
    let output = workspace.run(&["run", "-C", "a", "cd sub"]);
    let dir = std::path::Path::new("a").join("sub");
    let hint = format!("use: ash run -C {} -- PROGRAM\n", dir.display());
    assert!(
        output.error.replace('"', "").ends_with(&hint),
        "{}",
        output.error
    );
}

#[test]
fn a_mistake_that_no_shell_would_take() {
    let workspace = Workspace::new();
    for line in ["aid out 'x", "aid out x &&", "| aid cat", "", "aid out x >"] {
        let output = workspace.line(line);
        assert_eq!(output.exit, 125, "{line}");
        assert!(
            !output.error.contains("--shell"),
            "{line}: {}",
            output.error
        );
    }
}

/// Criterion 4: what this version of `sh` does with the same text. `ash` differs
/// in backslashes before letters and in the exit code of a pipeline.
#[cfg(unix)]
#[test]
fn a_real_shell_does_the_same() {
    let lines = [
        "aid out x | aid upper | aid cat",
        "aid fail 1 && aid out b || aid out c",
        "aid out a || aid out b && aid out c",
        "aid fail 2; aid out b\naid out a && aid fail 3",
        "aid out a | aid upper && aid out b | aid upper; aid fail 4",
        "X=1 Y='2 3' aid env Y && aid env X",
        "aid cat < in | aid upper > f",
        "aid err x 2>&1 | aid upper",
        "aid args 'a b' \"c d\" e\\ f '' \"\\$x\" \\* a#b {} x\\\ny",
        "aid err x > f 2>&1",
        "aid err x 2>&1 > f",
        "aid out x 2> f > /dev/stderr",
        "aid out x > g > f; aid out y >> f; aid err z 2>> f",
        "X=* aid env X",
        "aid cat < missing || aid out no",
        "aid out x > no/such/f && aid out no",
    ];
    let workspace = Workspace::new();
    for line in lines {
        let mut results = Vec::new();
        for option in ["--stdin", "--shell"] {
            for file in ["f", "g"] {
                let _ = std::fs::remove_file(workspace.path(&format!("a/{file}")));
            }
            workspace.put("a/in", "from a file\n");
            let output = workspace.run(&["run", "--raw", "-C", "a", option, line]);
            let file = |name| std::fs::read(workspace.path(name)).ok();
            // The message of a shell about a file that it cannot open is its own.
            let is_message = |text: &&str| text.contains("missing") || text.contains("no/such");
            let shown = output.out.lines().filter(|text| !is_message(text));
            let shown: Vec<String> = shown.map(str::to_owned).collect();
            // Any failure to open a file is 1 for `ash`, and 2 for some shells.
            let is_opened = !is_message(&line);
            let exit = if is_opened {
                output.exit
            } else {
                output.exit.min(1)
            };
            results.push((exit, shown, file("a/f"), file("a/g")));
        }
        assert_eq!(results[0], results[1], "{line}");
    }
}
