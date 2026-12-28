//! What calls share: the directory, the names of others, and how a session ends.

mod common;

use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use common::{Output, Workspace, all_gone, finish, is_running};
use serde_json::Value;

/// A call in another session, or with other variables.
fn run_with(workspace: &Workspace, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut command = workspace.command(args);
    command.envs(env.iter().copied());
    finish(command, "")
}

fn state(workspace: &Workspace) -> Value {
    let text = std::fs::read(workspace.session().join("session.json")).unwrap();
    serde_json::from_slice(&text).unwrap()
}

fn shown(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

// ----- ash use -----

/// Criterion 16
#[test]
fn the_directory_holds_for_later_calls() {
    let workspace = Workspace::new();
    std::fs::create_dir(workspace.path("a/sub")).unwrap();
    let a = shown(&workspace.path("a"));
    let output = workspace.run(&["use", "a", "--env", "A=1"]);
    let expected = format!("[ash] session=test cwd={a} (env: +1)\n");
    assert_eq!((output.exit, output.out), (0, expected));
    let place = || workspace.line("aid pwd && aid env A").body();
    assert_eq!(place(), format!("{a}\nA=1\n"));

    let output = workspace.line("cd sub");
    assert_eq!(output.exit, 125);
    let sub = shown(&workspace.path("a/sub"));
    let hint = format!(
        "use: ash run -C {sub} -- PROGRAM\nor, for all commands that follow: ash use {sub}\n"
    );
    assert!(output.error.ends_with(&hint), "{}", output.error);
    assert_eq!(workspace.run(&["run", "--shell", "cd sub"]).exit, 0);
    assert_eq!(place(), format!("{a}\nA=1\n"));

    // Each `use` replaces all variables, and `use -` brings them back.
    assert_eq!(workspace.run(&["use", "b", "--env", "B=2"]).exit, 0);
    let b = shown(&workspace.path("b"));
    assert_eq!(place(), format!("{b}\nA=(none)\n"));
    assert_eq!(workspace.run(&["use", "-"]).exit, 0);
    assert_eq!(place(), format!("{a}\nA=1\n"));
    assert_eq!(workspace.run(&["use", "-"]).exit, 0);
    assert_eq!(place(), format!("{b}\nA=(none)\n"));
}

#[test]
fn a_directory_that_cannot_be_used_changes_nothing() {
    let workspace = Workspace::new();
    let output = workspace.run(&["use", "-"]);
    assert_eq!(output.exit, 125);
    assert!(output.error.contains("no directory to go back to"));
    // The one before the first is where `ash` was called.
    workspace.run(&["use", "b"]);
    let output = workspace.run(&["use", "-"]);
    assert!(
        output
            .out
            .ends_with(&format!("cwd={}\n", workspace.root.display()))
    );
    workspace.run(&["use", "a"]);
    std::fs::create_dir(workspace.path("a/sub")).unwrap();
    let before = state(&workspace);
    for (args, expected) in [
        (&["use", "missing"][..], "no such directory: missing\n"),
        (&["use", "sub"], "the session has "),
        (&["use", "@api"], "no directory has the name 'api'"),
        (
            &["use", "b", "--env", "x"],
            "does not have the form KEY=VALUE",
        ),
        (&["use", "b", "c"], "unexpected argument"),
    ] {
        let output = workspace.run(args);
        assert_eq!((output.exit, &*output.out), (125, ""), "{args:?}");
        assert!(
            output.error.contains(expected),
            "{args:?}: {}",
            output.error
        );
        assert_eq!(state(&workspace), before, "{args:?}");
    }
    // Nothing runs in another place if it goes away.
    std::fs::remove_dir_all(workspace.path("a")).unwrap();
    let output = workspace.aid(&["touch", "ran"]);
    assert_eq!(output.exit, 125);
    assert!(
        output
            .error
            .contains("the directory of the session is gone")
    );
    assert!(!workspace.path("ran").exists());
}

#[test]
fn a_directory_of_the_command_line_wins() {
    let workspace = Workspace::new();
    workspace.run(&["use", "a", "--env", "X=session"]);
    workspace.run(&["bind", "b", "b", "--env", "X=slot"]);
    let env = |args: &[&str]| {
        let command = ["--", "aid", "env", "X"];
        workspace.run(&[&["run"], args, &command].concat()).body()
    };
    assert_eq!(env(&[]), "X=session\n");
    assert_eq!(env(&["-C", "c"]), "X=(none)\n");
    assert_eq!(env(&["-s", "b"]), "X=slot\n");
    let output = workspace.run(&["@b", "X=command aid env X"]);
    assert_eq!(output.body(), "X=command\n");
    // Those of the name come along, and `--env` wins over them.
    workspace.run(&["use", "@b", "--env", "Y=1"]);
    assert_eq!(env(&[]), "X=slot\n");
    workspace.run(&["use", "@b", "--env", "X=use"]);
    assert_eq!(env(&[]), "X=use\n");
}

// ----- Sessions apart -----

/// Criterion 17
#[test]
fn sessions_do_not_touch_each_other() {
    let workspace = Workspace::new();
    let (one, two) = ([("ASH_SESSION", "one")], [("ASH_SESSION", "two")]);
    thread::scope(|scope| {
        for (env, dir) in [(&one, "a"), (&two, "b")] {
            let workspace = &workspace;
            scope.spawn(move || {
                for _ in 0..10 {
                    assert_eq!(run_with(workspace, env, &["use", dir]).exit, 0);
                    let output = run_with(workspace, env, &["run", "--", "aid", "pwd"]);
                    assert_eq!(output.body().trim(), shown(&workspace.path(dir)));
                }
            });
        }
    });
    for (env, dir) in [(&one, "a"), (&two, "b")] {
        assert_eq!(run_with(&workspace, env, &["bind", "api", dir]).exit, 0);
    }
    for (env, dir) in [(&one, "a"), (&two, "b")] {
        let output = run_with(&workspace, env, &["@api", "--", "aid", "pwd"]);
        assert_eq!(output.body().trim(), shown(&workspace.path(dir)));
    }
    let output = run_with(&workspace, &one, &["bind", "api", "c"]);
    assert_eq!(output.exit, 125);
    let a = shown(&workspace.path("a"));
    assert!(
        output
            .error
            .contains(&format!("the name is taken: api {a}\n")),
        "{}",
        output.error
    );
    let output = run_with(&workspace, &one, &["@api", "--", "aid", "pwd"]);
    assert_eq!(output.body().trim(), a);
}

#[test]
fn the_option_wins_over_the_variable() {
    let workspace = Workspace::new();
    workspace.run(&["--session", "other", "use", "a"]);
    let output = workspace.run(&["use", "b", "--session", "third"]);
    assert!(
        output.out.starts_with("[ash] session=third "),
        "{}",
        output.out
    );
    assert_eq!(
        workspace.aid(&["pwd"]).body().trim(),
        shown(&workspace.root)
    );
    let args = ["run", "--session", "other", "--", "aid", "fail", "3", "x"];
    let output = workspace.run(&args);
    assert_eq!(output.exit, 3);
    assert!(output.out.contains(&shown(&workspace.path("a"))));
    // What it prints leads back to the same session.
    let args = [
        "--session",
        "other",
        "--max-chars",
        "120",
        "run",
        "aid both; aid fail 1",
    ];
    let output = workspace.run(&args);
    assert!(
        output.out.contains("ash --session other log 2"),
        "{}",
        output.out
    );
    let json = workspace.run(&[&["--json"], &args[..]].concat()).json();
    assert_eq!(json["next"][2], "other", "{json}");
    assert_eq!(workspace.run(&["--session", "a/b", "status"]).exit, 125);
}

// ----- Names -----

/// Criterion 18
#[test]
fn names_stand_for_directories_with_variables() {
    let workspace = Workspace::new();
    let (a, b) = (workspace.path("a"), workspace.path("b"));
    let output = workspace.run(&["bind", "api", "a", "--env", "V=secret a", "--env", "W=1"]);
    assert_eq!(
        output.out,
        format!("[ash] bound api {} (env: V, W)\n", a.display())
    );
    workspace.run(&["bind", "web", "b", "--env", "V=secret b"]);
    let of_api = format!("{}\nV=secret a\n", a.display());
    let of_web = format!("{}\nV=secret b\n", b.display());
    let line = "aid pwd && aid env V";
    for args in [&["@api", line][..], &["run", "-s", "api", line]] {
        let output = workspace.run(args);
        assert!(output.out.starts_with("[api] #"), "{}", output.out);
        assert_eq!(output.body(), of_api, "{args:?}");
    }
    let output = workspace.run(&["@all", line]);
    assert_eq!(output.body(), format!("{of_api}\n{of_web}\n"));
    let json = workspace
        .run(&["@api", "--json", "--", "aid", "out", "x"])
        .json();
    assert_eq!(json["data"]["results"][0]["slot"], "api");

    for args in [
        &["use", "@api"][..],
        &["status"],
        &["status", "--json"],
        &["bind", "web", "c"],
    ] {
        let output = workspace.run(args);
        let text = output.out + &output.error;
        assert!(!text.contains("secret"), "{args:?}: {text}");
    }

    // The three ways to write a command, as with `ash run`
    for name in ["@api", "@all"] {
        let output = workspace.run(&[name, "--", "aid", "args", "a b", "$HOME", "&&"]);
        assert!(
            output.out.contains("\n[a b]\n[$HOME]\n[&&]\n"),
            "{}",
            output.out
        );
        let output = workspace.run(&[name, "aid out x && aid out y"]);
        assert!(output.body().starts_with("x\ny\n"), "{}", output.out);
        let output = workspace.run(&[name, "--shell", "aid out \"$V\""]);
        assert!(output.body().starts_with("secret a\n"), "{}", output.out);
        let output = workspace.run(&[name, "--", "aid out x && aid out y"]);
        assert_eq!(output.exit, 127);
    }

    assert_eq!(workspace.run(&["unbind", "api"]).exit, 0);
    let output = workspace.run(&["@api", "--", "aid", "touch", "ran"]);
    assert_eq!(output.exit, 125);
    assert!(output.error.contains("there is web\n"), "{}", output.error);
    assert_eq!(workspace.run(&["unbind", "api"]).exit, 125);
    workspace.run(&["unbind", "web"]);
    let output = workspace.run(&["@all", "--", "aid", "touch", "ran"]);
    assert_eq!(output.exit, 125);
    assert!(
        output.error.contains("no directory has a name\n"),
        "{}",
        output.error
    );
}

#[test]
fn targets_run_in_the_order_of_the_command_line() {
    let workspace = Workspace::new();
    workspace.run(&["bind", "x", "b"]);
    workspace.run(&["bind", "same", "b"]);
    workspace.run(&["bind", "other", "b", "--env", "X=1"]);
    let labels = |args: &[&str]| {
        let args = [&["run", "--json"], args, &["--", "aid", "out", "x"]].concat();
        let json = workspace.run(&args).json();
        let results = json["data"]["results"].as_array().unwrap().iter();
        let name = |result: &Value| match result["slot"].as_str() {
            Some(slot) => slot.to_owned(),
            None => result["dir"]
                .as_str()
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .to_owned(),
        };
        results.map(name).collect::<Vec<_>>()
    };
    assert_eq!(labels(&["-C", "c", "-s", "x", "-C", "a"]), ["c", "x", "a"]);
    assert_eq!(labels(&["-s", "x", "-C", "c"]), ["x", "c"]);
    // The same directory counts once, but not with other variables.
    assert_eq!(labels(&["-C", "c", "--all"]), ["c", "other", "same"]);
}

#[test]
fn a_name_is_not_replaced_by_accident() {
    let workspace = Workspace::new();
    workspace.run(&["bind", "x", "a", "--env", "V=1"]);
    assert_eq!(
        workspace
            .run(&["bind", "x", "./b/../a", "--env", "V=1"])
            .exit,
        0
    );
    for args in [&["bind", "x", "a"][..], &["bind", "x", "b", "--env", "V=1"]] {
        assert_eq!(workspace.run(args).exit, 125, "{args:?}");
    }
    workspace.run(&["use", "@x"]);
    let output = workspace.run(&["bind", "x", "b", "--force"]);
    assert_eq!(output.exit, 0);
    assert!(
        output
            .out
            .contains("to go on with the new one: ash use @x\n"),
        "{}",
        output.out
    );
    // Until then, the session is where it was, under the name of the directory.
    let output = workspace.aid(&["env", "V"]);
    assert!(output.out.starts_with("[a] #"), "{}", output.out);
    assert_eq!(output.body(), "V=1\n");
    for name in ["all", "Api", "12", "-x", "a b", "", "a/b"] {
        let output = workspace.run(&["bind", name, "a"]);
        assert_eq!(output.exit, 125, "{name}");
    }
}

/// Criterion 19
#[test]
fn calls_at_the_same_time_lose_nothing() {
    let workspace = Workspace::new();
    let start = |args: &[&str]| {
        let mut command = workspace.command(args);
        command.stdout(Stdio::null()).spawn().unwrap()
    };
    let names: Vec<String> = (0..20).map(|n| format!("name{n}")).collect();
    let mut calls: Vec<_> = names
        .iter()
        .map(|name| start(&["bind", name, "a"]))
        .collect();
    while calls
        .iter_mut()
        .any(|call| call.try_wait().unwrap().is_none())
    {
        if workspace.path("tmp").read_dir().unwrap().next().is_some()
            && let Ok(text) = std::fs::read(workspace.session().join("session.json"))
        {
            assert!(serde_json::from_slice::<Value>(&text).is_ok());
        }
    }
    let state = state(&workspace);
    let slots = state["slots"].as_object().unwrap();
    assert_eq!(slots.len(), 20, "{slots:?}");
    assert!(names.iter().all(|name| slots.contains_key(name)));
}

// ----- ash status -----

#[test]
fn the_state_at_a_glance() {
    let workspace = Workspace::new();
    let output = workspace.run(&["status"]);
    assert_eq!(output.exit, 0);
    assert!(
        output
            .out
            .starts_with("[ash] session=test cwd: the current directory")
    );
    // Looking alone creates nothing.
    assert!(!workspace.session().exists());

    let (a, b) = (workspace.path("a"), workspace.path("b"));
    workspace.run(&["use", "a", "--env", "X=1"]);
    workspace.run(&["bind", "web", "b", "--env", "PORT=3000"]);
    workspace.run(&["@web", "--", "aid", "fail", "3"]);
    workspace.run(&["run", "aid out x && aid out y"]);
    let output = workspace.run(&["status"]);
    let expected = format!(
        "[ash] session=test cwd={} (env: X)\n\
         slots: web {} (env: PORT)\n\
         runs:  #2 a exit=0 aid out x && aid out y | #1 web exit=3 aid fail 3\n",
        a.display(),
        b.display()
    );
    assert_eq!(output.out, expected);
    assert_eq!(workspace.run(&["use"]).out, expected);
    let json = workspace.run(&["status", "--json"]).json();
    let data = &json["data"];
    assert_eq!(data["cwd"], shown(&a));
    assert_eq!(data["runs"][1]["exit_code"], 3);
    assert_eq!(data["slots"][0]["env"][0], "PORT");

    for n in 0..60 {
        workspace.run(&["bind", &format!("slot-{n}"), "c"]);
    }
    let output = workspace.run(&["status", "--max-chars", "900"]);
    assert!(output.out.chars().count() <= 900, "{}", output.out);
    assert!(output.out.contains(" more\n"), "{}", output.out);
}

// ----- The end of a session -----

/// Criterion 21
#[test]
fn the_end_leaves_nothing() {
    let workspace = Workspace::new();
    workspace.run(&["use", "a"]);
    workspace.aid(&["out", "x"]);
    workspace.run(&["run", "-C", ".", "--", "aid", "fail", "3", "reason"]);
    // One that another call still waits for, and one that was left on purpose.
    let mut command = workspace.command(&["run", "-C", ".", "aid nest pids 60000; aid touch no"]);
    let waiting = command.stdout(Stdio::piped()).spawn().unwrap();
    workspace.noted("pids", 2);
    let shell = "aid hold ../pids 60000 > hold.log 2>&1 &";
    let output = workspace.run(&["run", "--shell", shell]);
    assert!(
        output
            .out
            .contains("left running in the background: 1 process"),
        "{}",
        output.out
    );
    let processes = workspace.noted("pids", 3);
    assert!(processes.iter().all(is_running));
    let status = workspace.run(&["status"]).out;
    assert!(
        status.contains("\nleft:  #4 a 1 process (pgid "),
        "{status}"
    );

    let output = workspace.run(&["end"]);
    assert_eq!(output.exit, 0, "{output:?}");
    assert!(output.out.contains("ended (stopped #3 "), "{}", output.out);
    assert!(
        output.out.ends_with(
            ", #4 a)\n[ash] 4 logs stay for 7 days after the run, as in: ash log 4; to delete all: \
             ash end --delete-logs\n"
        ),
        "{}",
        output.out
    );
    assert!(all_gone(&processes, Duration::ZERO));
    let waiting = waiting.wait_with_output().unwrap();
    assert_eq!(waiting.status.code(), Some(143));
    assert!(
        String::from_utf8(waiting.stdout)
            .unwrap()
            .contains(" stopped (")
    );
    assert!(!workspace.path("no").exists());

    // Every log is there, and those before the end are no part of the session.
    assert!(workspace.run(&["log", "2"]).out.ends_with("\nreason\n"));
    assert_eq!(workspace.run(&["log", "1:1"]).body(), "x\n");
    assert_eq!(workspace.run(&["log", "2", "--raw"]).out, "reason\n");
    let expected = "[ash] session=test cwd: the current directory, until 'ash use DIR'\n\
                    older: 4 runs from before the last end, as in: ash log 4\n";
    assert_eq!(workspace.run(&["status"]).out, expected);

    // As if `use` had never been called, but no number comes twice.
    let output = workspace.aid(&["pwd"]);
    assert!(output.out.contains("] #5 "), "{}", output.out);
    assert_eq!(output.body().trim(), shown(&workspace.root));
    let folder = workspace.session();
    let json = workspace.run(&["end", "--json"]).json();
    assert_eq!(
        (&json["data"]["logs"], &json["data"]["logs_kept"]),
        (&5.into(), &shown(&folder.join("logs")).into())
    );
    // An old option says what happens anyway.
    let output = workspace.run(&["end", "--keep-logs"]);
    assert!(
        output.out.contains("ended\n[ash] 5 logs stay"),
        "{output:?}"
    );
    assert_eq!(
        workspace.run(&["end", "--keep-logs", "--delete-logs"]).exit,
        125
    );

    let output = workspace.run(&["end", "--delete-logs"]);
    assert_eq!(output.out, "[ash] session=test ended (deleted 5 logs)\n");
    assert!(!folder.exists());
    assert_eq!(workspace.run(&["log", "2"]).exit, 125);
    // Nothing of a session without a run is worth keeping.
    workspace.run(&["use", "a"]);
    let output = workspace.run(&["end"]);
    assert_eq!(
        (output.exit, &*output.out),
        (0, "[ash] session=test ended\n")
    );
    assert!(!folder.exists());
}

/// What was forgotten is not used by accident, but every run can be named.
#[test]
fn runs_from_before_the_end() {
    let workspace = Workspace::new();
    workspace.run(&["use", "a", "--env", "X=1"]);
    workspace.run(&["bind", "web", "b"]);
    let test = ["--", "aid", "fail", "3", "error: x"];
    workspace.run(&[&["run"], &test[..]].concat());
    workspace.run(&[&["@web"], &test[..]].concat());
    workspace.run(&["start", "srv", "--", "aid", "out", "served"]);
    workspace.run(&["end"]);

    // A name stands for a new job, so it does not lead to an old one.
    for command in ["log", "wait", "stop", "restart", "status"] {
        let output = workspace.run(&[command, "srv"]);
        assert_eq!(output.exit, 125, "{command}");
        assert_eq!(
            output.error,
            "[ash] session test has no job 'srv' any more; it was #3, before the session has \
             ended\nto see its log: ash log 3\n",
            "{command}"
        );
    }
    assert!(workspace.run(&["log", "3"]).out.contains("served\n"));
    assert_eq!(workspace.run(&["wait", "1"]).exit, 3);

    let output = workspace.run(&["again"]);
    assert_eq!(output.exit, 125);
    assert!(
        output.error.ends_with(
            "nothing has run since the session has ended\nto repeat an earlier run: ash again 3\n"
        ),
        "{}",
        output.error
    );
    // The same command again is shown as if it were the first time.
    let output = workspace.run(&[&["run", "-C", "a"], &test[..]].concat());
    assert!(!output.out.contains("same command"), "{}", output.out);
    // A run that is named runs where it did, with the variables of then.
    let output = workspace.run(&["again", "1"]);
    assert!(output.out.starts_with("[a] #5 "), "{}", output.out);
    assert!(output.out.contains("[ash] again #1: "), "{}", output.out);
    let output = workspace.run(&["again", "2"]);
    assert!(
        output.error.contains("ran in ") && output.error.contains("a name that is gone"),
        "{}",
        output.error
    );
    // The name is free for a new job, and an old one can take it.
    let output = workspace.run(&["restart", "3"]);
    assert!(output.out.contains("] #6 "), "{output:?}");
    assert!(workspace.run(&["log", "srv"]).out.contains("] #6 "));
    let status = workspace.run(&["status"]).out;
    assert!(status.contains("jobs:  srv #6 exit=0\n"), "{status}");
    assert!(
        status.contains("\nolder: 3 runs from before the last end, as in: ash log 3\n"),
        "{status}"
    );
    let jobs = workspace.run(&["eval", "return (await ash.status()).map(job => job.run)"]);
    assert_eq!(jobs.out, "[6]\n");
}

/// The end of a session was interrupted, or nobody has come back to it.
#[test]
fn what_an_end_has_left_over_is_cleaned_up() {
    let workspace = Workspace::new();
    workspace.run(&["start", "old", "--", "aid", "hold", "old", "60000"]);
    let old = workspace.noted("old", 1);
    let path = workspace.session().join("session.json");
    let mut state = state(&workspace);
    state["first_run"] = 2.into();
    state["jobs"] = Value::Object(Default::default());
    std::fs::write(&path, state.to_string()).unwrap();
    workspace.run(&["start", "new", "--", "aid", "hold", "new", "60000"]);
    let new = workspace.noted("new", 1);
    let sweep = || {
        std::fs::remove_file(
            workspace
                .path("tmp")
                .read_dir()
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path()
                .join(".swept"),
        )
        .unwrap();
        let other = [("ASH_SESSION", "other")];
        run_with(&workspace, &other, &["status"]);
    };
    sweep();
    assert!(all_gone(&old, Duration::from_secs(5)));
    assert!(is_running(&new[0]));
    let start = Instant::now();
    while !workspace.run(&["log", "1"]).out.contains(" stopped ") {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }

    // Once its last log is gone, so is the session.
    workspace.run(&["end"]);
    let folder = workspace.session();
    let old = std::time::SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
    for name in ["logs", "runs"] {
        for entry in std::fs::read_dir(folder.join(name)).unwrap().flatten() {
            let file = std::fs::File::options().write(true).open(entry.path());
            file.unwrap().set_modified(old).unwrap();
        }
    }
    sweep();
    let start = Instant::now();
    while folder.exists() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
}

/// Nothing is ended that only has the number of a process of `ash`.
#[test]
fn a_process_with_a_used_number_is_left_alone() {
    let workspace = Workspace::new();
    // Nor does it have the mark of the run.
    let shell = "env -i PATH=\"$PATH\" aid hold pids 60000 > hold.log 2>&1 &";
    workspace.run(&["run", "--shell", shell]);
    let processes = workspace.noted("pids", 1);
    let record = workspace.session().join("runs").join("1.json");
    let text = std::fs::read(&record).unwrap();
    let mut changed: Value = serde_json::from_slice(&text).unwrap();
    let member = &mut changed["left"][0]["members"][0]["start_time"];
    *member = (member.as_u64().unwrap() + 1).into();
    changed["left"][0]["supervisor"]["pid"] = 1.into();
    std::fs::write(&record, changed.to_string()).unwrap();
    assert!(!workspace.run(&["status"]).out.contains("left:"));
    // Another session has the right record.
    let copy = workspace.session().with_file_name("copy");
    std::fs::create_dir_all(copy.join("runs")).unwrap();
    std::fs::write(copy.join("runs").join("1.json"), &text).unwrap();
    let output = workspace.run(&["end"]);
    assert!(
        output.out.starts_with("[ash] session=test ended\n"),
        "{output:?}"
    );
    assert!(processes.iter().all(is_running));
    let output = run_with(&workspace, &[("ASH_SESSION", "copy")], &["end"]);
    assert!(output.out.contains("(stopped #1 "), "{}", output.out);
    assert!(all_gone(&processes, Duration::ZERO));
}

// ----- Workspaces that share a session -----

/// Two repositories, one inside of the first, and one directory outside of any.
fn workspaces() -> Workspace {
    let workspace = Workspace::new();
    for dir in ["a/src", "a/inner/.git", "b/.jj", "b/src"] {
        std::fs::create_dir_all(workspace.path(dir)).unwrap();
    }
    std::fs::write(workspace.path("a/.git"), "gitdir: elsewhere\n").unwrap();
    workspace
}

fn call_from(workspace: &Workspace, dir: &str, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut command = workspace.command(args);
    command.current_dir(workspace.path(dir));
    command.envs(env.iter().copied());
    finish(command, "")
}

/// Criterion 91
#[test]
fn each_workspace_has_a_directory_of_its_own() {
    let workspace = workspaces();
    let ash = |dir: &str, args: &[&str]| call_from(&workspace, dir, &[], args);
    let dir = |name: &str| shown(&workspace.path(name));
    let runs_in = |from: &str, expected: &str| {
        let output = ash(from, &["run", "--", "aid", "pwd"]);
        assert_eq!(output.body().trim(), dir(expected), "{from}: {output:?}");
    };
    ash("a", &["use", "src", "--env", "X=from-a"]);
    runs_in("a", "a/src");
    // From anywhere in it
    runs_in("a/src", "a/src");
    // Not from others, which have none
    runs_in("b", "b");
    runs_in("b/src", "b/src");
    runs_in("a/inner", "a/inner");
    let output = ash("b", &["run", "--", "aid", "env", "X"]);
    assert!(!output.out.contains("from-a"), "{output:?}");
    let output = ash("b", &["status"]);
    let none = "[ash] session=test cwd: the current directory, ";
    assert!(output.out.starts_with(none), "{}", output.out);
    let output = ash("b", &["use", "-"]);
    assert_eq!(output.exit, 125);
    assert!(output.error.contains("no directory to go back to"));

    // Into another one on purpose, which stays as it is
    ash("b", &["use", "src"]);
    ash("a", &["use", "../b"]);
    runs_in("a", "b");
    runs_in("b", "b/src");
    let json = ash("a", &["status", "--json"]).json();
    assert_eq!(json["data"]["cwd"], dir("b"));
    let json = ash("b", &["status", "--json"]).json();
    assert_eq!(json["data"]["cwd"], dir("b/src"));

    // Each goes back to where it was itself.
    assert_eq!(ash("b", &["use", "-"]).exit, 0);
    runs_in("b", "b");
    assert_eq!(ash("a", &["use", "-"]).exit, 0);
    let output = ash("a", &["run", "aid pwd && aid env X"]);
    assert_eq!(output.body(), format!("{}\nX=from-a\n", dir("a/src")));

    // Names are there for all.
    ash("a", &["bind", "web", "../c"]);
    ash("b", &["use", "@web"]);
    runs_in("b", "c");
    runs_in("a", "a/src");
    ash("b", &["end"]);
    runs_in("a", "a");
}

/// Criterion 91: the same command as before, wherever others have gone.
#[test]
fn ash_again_goes_by_the_directory_of_its_workspace() {
    let workspace = workspaces();
    let ash = |dir: &str, args: &[&str]| call_from(&workspace, dir, &[], args);
    let check = workspace.path("check");
    std::fs::copy(env!("CARGO_BIN_EXE_aid"), &check).unwrap();
    let check = shown(&check);
    ash("a", &["use", "src", "--env", "X=1"]);
    ash("a", &["run", "--", &check, "env", "X"]);
    // Both have chosen the same one, with other variables.
    ash("b", &["use", "../a/src", "--env", "X=2"]);
    let output = ash("a", &["again"]);
    assert!(output.out.contains("\nX=1\n"), "{output:?}");
    ash("a", &["use", "src", "--env", "X=3"]);
    let output = ash("a", &["again"]);
    assert!(output.out.contains("\nX=3\n"), "{output:?}");
}

/// Criterion 91: without a repository, nothing says whose call it is.
#[test]
fn a_directory_chosen_outside_of_any_repository() {
    let workspace = workspaces();
    let ash = |dir: &str, args: &[&str]| call_from(&workspace, dir, &[], args);
    let place = |from: &str| {
        let output = ash(from, &["run", "--", "aid", "pwd"]);
        output.body().trim().to_owned()
    };
    let dir = |name: &str| shown(&workspace.path(name));
    // It goes by what was chosen last, wherever that was,
    ash("a", &["use", "src"]);
    ash("b", &["use", "src"]);
    assert_eq!([place("c"), place(".")], [dir("b/src"), dir("b/src")]);
    // until something is chosen there.
    ash(".", &["use", "c"]);
    ash("a", &["use", "."]);
    assert_eq!([place("c"), place(".")], [dir("c"), dir("c")]);

    // In a repository, it only counts if it is about that one.
    ash(".", &["end"]);
    ash(".", &["use", "a/src", "--env", "X=1"]);
    let output = ash("a", &["run", "aid pwd && aid env X"]);
    assert_eq!(output.body(), format!("{}\nX=1\n", dir("a/src")));
    assert_eq!(place("b"), dir("b"));
    assert_eq!(place("a/inner"), dir("a/inner"));
}

/// Criterion 91: versions before 0.6.5 share the files of a session with this one.
#[test]
fn older_versions_and_this_one_go_by_each_others_directory() {
    let workspace = workspaces();
    let ash = |dir: &str, args: &[&str]| call_from(&workspace, dir, &[], args);
    let place = |from: &str| {
        let output = ash(from, &["run", "--", "aid", "pwd"]);
        output.body().trim().to_owned()
    };
    let dir = |name: &str| shown(&workspace.path(name));
    let change = |change: &dyn Fn(&mut Value)| {
        let mut state = state(&workspace);
        change(&mut state);
        std::fs::write(workspace.session().join("session.json"), state.to_string()).unwrap();
    };
    ash("a", &["use", "src"]);
    // They read what was chosen last, and write nothing about from where.
    let new = state(&workspace);
    assert_eq!(new["current"]["cwd"], dir("a/src"));
    assert_eq!(new["previous"]["cwd"], dir("a"));
    change(&|state| {
        state.as_object_mut().unwrap().remove("choices").unwrap();
    });
    for from in ["a", "b", "c"] {
        assert_eq!(place(from), dir("a/src"));
    }
    assert_eq!(ash("b", &["use", "-"]).exit, 0);
    assert_eq!(place("b"), dir("a"));
    // The workspace that it is in keeps it.
    assert_eq!(place("a"), dir("a/src"));
    assert_eq!(place("a/inner"), dir("a/inner"));
    change(&|state| {
        state["choices"].as_array_mut().unwrap().remove(0);
    });

    // One chooses while this one has a directory in `b`.
    change(&|state| {
        state["previous"] = state["current"].clone();
        state["current"] = serde_json::json!({"cwd": dir("c"), "cwd_slot": null});
    });
    assert_eq!([place("a"), place("b")], [dir("c"), dir("a")]);
    assert_eq!(ash("a", &["use", "-"]).exit, 0);
    assert_eq!(place("a"), dir("a"));
}

/// Criterion 92: nothing but the directory says which session it is.
#[test]
fn a_workspace_without_git_has_one_session() {
    let workspace = workspaces();
    let ash = |dir: &str, args: &[&str]| {
        let mut command = workspace.command(args);
        command.current_dir(workspace.path(dir));
        for name in ["ASH_SESSION", "CLAUDE_CODE_SESSION_ID"] {
            command.env_remove(name);
        }
        finish(command, "")
    };
    let dir = |name: &str| shown(&workspace.path(name));
    ash("b", &["bind", "c", "../c"]);
    ash("b", &["use", "src"]);
    for from in ["b", "b/src"] {
        let output = ash(from, &["run", "--", "aid", "pwd"]);
        assert_eq!(output.body().trim(), dir("b/src"), "{from}: {output:?}");
        let output = ash(from, &["@c", "--", "aid", "pwd"]);
        assert_eq!(output.body().trim(), dir("c"), "{from}: {output:?}");
    }
    // Another one has its own.
    let output = ash("a/src", &["@c", "--", "aid", "pwd"]);
    assert_eq!(output.exit, 125, "{output:?}");
    for from in ["b/src", "a"] {
        ash(from, &["end", "--delete-logs"]);
    }
}

/// Criterion 91
#[test]
fn each_workspace_hears_of_its_own_expired_directory() {
    let workspace = workspaces();
    let ash = |dir: &str, args: &[&str]| call_from(&workspace, dir, &SHORT, args);
    let dir = |name: &str| shown(&workspace.path(name));
    let pwd = ["run", "--", "aid", "pwd"];
    ash("a", &["use", "src", "--env", "X=secret"]);
    ash("b", &["use", "src"]);
    thread::sleep(Duration::from_millis(1200));
    let refuses = |from: &str, hint: &str| {
        let output = ash(from, &pwd);
        assert_eq!(output.exit, 125, "{output:?}");
        let hint = format!("to go on there: ash use {hint}\n");
        assert!(output.error.ends_with(&hint), "{}", output.error);
    };
    let (a, b) = (dir("a/src"), dir("b/src"));
    refuses("a", &format!("{a} --env X=VALUE"));
    refuses("b", &b);
    let status = ash("b", &["status", "--json"]).json();
    assert_eq!(status["data"]["expired"]["cwd"], b);
    // Nothing of the others is shown, and what has none runs where it is.
    assert!(!status.to_string().contains(&a), "{status}");
    assert_eq!(ash("a/inner", &pwd).body().trim(), dir("a/inner"));
    // That one goes on does not make the other go astray.
    assert_eq!(ash("a", &["use", "src"]).exit, 0);
    assert_eq!(ash("a", &pwd).body().trim(), a);
    refuses("b", &b);
    // An older version would stop at this, although there is a directory again.
    assert_eq!(state(&workspace)["expired"]["cwd"], Value::Null);
    assert_eq!(ash("b", &["use", "src"]).exit, 0);
    assert_eq!(ash("b", &pwd).body().trim(), b);
    assert_eq!(state(&workspace)["expired"], Value::Null);
}

/// Criterion 91: two at the same time, again and again.
#[test]
fn two_workspaces_choose_at_the_same_time() {
    let workspace = workspaces();
    thread::scope(|scope| {
        for name in ["a", "b"] {
            let workspace = &workspace;
            scope.spawn(move || {
                for at in 0..20 {
                    let dir = if at % 2 == 0 { "src" } else { "." };
                    let args = ["use", dir, "--env", &format!("X={name}{at}")];
                    assert_eq!(call_from(workspace, name, &[], &args).exit, 0);
                    let args = ["run", "aid pwd && aid env X"];
                    let output = call_from(workspace, name, &[], &args);
                    let dir = workspace.path(name).join(dir).canonicalize().unwrap();
                    let expected = format!("{}\nX={name}{at}\n", shown(&dir));
                    assert_eq!(output.body(), expected);
                }
            });
        }
    });
}

const SHORT: [(&str, &str); 1] = [("ASH_SESSION_TTL", "1s")];

/// Criterion 20
#[test]
fn an_expired_session_does_not_run_in_another_directory() {
    let workspace = Workspace::new();
    let run = |args: &[&str]| run_with(&workspace, &SHORT, args);
    run(&["use", "a", "--env", "X=secret"]);
    run(&["bind", "web", "b"]);
    run(&["run", "--shell", "aid hold ../pids 60000 > hold.log 2>&1 &"]);
    let processes = workspace.noted("pids", 1);
    thread::sleep(Duration::from_millis(1200));

    let a = shown(&workspace.path("a"));
    // Again and again, until somebody decides.
    for _ in 0..2 {
        let output = run(&["run", "--", "aid", "touch", "../ran"]);
        assert_eq!(output.exit, 125, "{output:?}");
        let hint = format!("to go on there: ash use {a} --env X=VALUE\n");
        assert!(
            output
                .error
                .contains("was not used for 1.0s and has expired, and #1 a was stopped")
        );
        assert!(output.error.ends_with(&hint), "{}", output.error);
    }
    let output = run(&["run", "--json", "--", "aid", "touch", "../ran"]);
    assert_eq!(output.json()["error"]["code"], "expired");
    let output = run(&["@web", "--", "aid", "touch", "ran"]);
    assert!(
        output.error.contains("to bind it again: ash bind web "),
        "{}",
        output.error
    );
    assert!(!workspace.path("ran").exists() && !workspace.path("b/ran").exists());
    let output = run(&["status"]);
    assert!(
        output.out.contains(&a) && output.out.contains("\nunbound: web "),
        "{}",
        output.out
    );
    // Another process ends what was left.
    assert!(all_gone(&processes, Duration::from_secs(5)));

    // A command that does not need it runs, and `use` clears it up.
    assert_eq!(run(&["run", "-C", "c", "--", "aid", "out", "x"]).exit, 0);
    assert_eq!(run(&["run", "--", "aid", "pwd"]).exit, 125);
    assert_eq!(run(&["use", &a]).exit, 0);
    assert_eq!(run(&["run", "--", "aid", "pwd"]).body().trim(), a);
}

#[test]
fn a_session_without_a_directory_just_starts_again() {
    let workspace = Workspace::new();
    let run = |args: &[&str]| run_with(&workspace, &SHORT, args);
    run(&["run", "--", "aid", "out", "x"]);
    thread::sleep(Duration::from_millis(1200));
    let output = run(&["run", "--", "aid", "pwd"]);
    assert_eq!(output.body().trim(), shown(&workspace.root));
    // The log of the first one is still there.
    assert!(output.out.contains("] #2 "), "{}", output.out);
    assert_eq!(run(&["log", "1:1"]).body(), "x\n");
}

#[test]
fn a_session_in_use_does_not_expire() {
    let workspace = Workspace::new();
    let run = |args: &[&str]| run_with(&workspace, &SHORT, args);
    run(&["use", "a"]);
    // Every command counts, also one that changes nothing.
    for _ in 0..4 {
        thread::sleep(Duration::from_millis(400));
        assert_eq!(run(&["status"]).exit, 0);
    }
    assert_eq!(run(&["run", "--", "aid", "out", "x"]).exit, 0);
    // One that another call waits for counts all the time.
    let mut command = workspace.command(&["run", "--", "aid", "sleep", "2500"]);
    let mut waiting = command.envs(SHORT).stdout(Stdio::null()).spawn().unwrap();
    thread::sleep(Duration::from_millis(1500));
    assert_eq!(run(&["run", "--", "aid", "out", "x"]).exit, 0);
    assert!(waiting.wait().unwrap().success());
    // And `off` is for ever.
    let off = [("ASH_SESSION_TTL", "off")];
    run_with(&workspace, &off, &["use", "b"]);
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(workspace.aid(&["out", "x"]).exit, 0);
}

/// Each session goes by its own limit, whoever cleans up.
#[test]
fn other_sessions_are_cleaned_up_by_their_own_limit() {
    let workspace = Workspace::new();
    let short = [("ASH_SESSION", "short"), SHORT[0]];
    run_with(&workspace, &short, &["use", "a"]);
    let shell = "aid hold ../pids 60000 > hold.log 2>&1 &";
    run_with(&workspace, &short, &["run", "--shell", shell]);
    let long = [("ASH_SESSION", "long")];
    run_with(&workspace, &long, &["use", "b"]);
    let processes = workspace.noted("pids", 1);
    thread::sleep(Duration::from_millis(1200));
    let root = workspace.session().parent().unwrap().to_owned();
    let is_expired = |name: &str| {
        let text = std::fs::read(root.join(name).join("session.json")).unwrap();
        let state: Value = serde_json::from_slice(&text).unwrap();
        state["expired"].is_object()
    };
    // It does not look every time.
    run_with(&workspace, &long, &["status"]);
    thread::sleep(Duration::from_millis(200));
    assert!(!is_expired("short"));
    std::fs::remove_file(root.join(".swept")).unwrap();
    // This limit is for the session of this call alone.
    let other = [("ASH_SESSION", "other"), ("ASH_SESSION_TTL", "1ms")];
    run_with(&workspace, &other, &["status"]);
    assert!(all_gone(&processes, Duration::from_secs(5)));
    assert!(is_expired("short") && !is_expired("long"));
    // Its files are gone too, once that is done.
    let start = Instant::now();
    let has_rest = || {
        let entries = std::fs::read_dir(&root).unwrap().flatten();
        entries
            .into_iter()
            .any(|entry| entry.file_name().to_string_lossy().starts_with('~'))
    };
    while has_rest() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_damaged_state_stops_everything() {
    let workspace = Workspace::new();
    workspace.run(&["use", "a"]);
    let path = workspace.session().join("session.json");
    std::fs::write(&path, "{\"schema\": 1").unwrap();
    let output = workspace.aid(&["touch", "ran"]);
    assert_eq!(output.exit, 125);
    assert!(
        output.error.contains("to start it anew: ash end\n"),
        "{}",
        output.error
    );
    assert!(!workspace.path("ran").exists());
    assert_eq!(workspace.run(&["end"]).exit, 0);
    assert_eq!(workspace.aid(&["out", "x"]).exit, 0);
}
