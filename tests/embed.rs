//! `ash` inside another program, which is `examples/remote.rs`. It knows neither
//! the program `ash` nor its scripts, so these also run without the feature
//! `eval`, once that example is built without it:
//!
//! ```sh
//! cargo build --no-default-features --example remote
//! cargo test --no-default-features --lib --test embed --test embed_threads --test format
//! ```

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

struct Machine {
    root: PathBuf,
}

/// The program for the tests, whose folder is on `PATH`.
const AID: &str = env!("CARGO_BIN_EXE_aid");

impl Machine {
    fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::SeqCst);
        let root = env::temp_dir().join(format!("arc-embed-{}-{count}", std::process::id()));
        for folder in ["work", "tmp", "home"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        Self {
            root: root.canonicalize().unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let folder = Path::new(AID).parent().unwrap();
        let program = folder.join("examples").join("remote");
        assert!(program.exists(), "cargo build --example remote");
        let path = env::var_os("PATH").unwrap_or_default();
        let path = [folder.to_owned()]
            .into_iter()
            .chain(env::split_paths(&path));
        let mut command = Command::new(program);
        command
            .arg("--state")
            .arg(self.path("state/arc"))
            .args(args)
            .current_dir(self.path("work"))
            .env("PATH", env::join_paths(path).unwrap())
            .env("TMPDIR", self.path("tmp"))
            .env("HOME", self.path("home"))
            .env_remove("XDG_STATE_HOME")
            .stdin(Stdio::null());
        command
    }

    fn try_call(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn call(&self, args: &[&str]) -> String {
        let output = self.try_call(args);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{args:?}: {error}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_str(&self.call(args)).unwrap()
    }

    /// `ash` has a part of its own in the folder of the program.
    fn jobs(&self) -> PathBuf {
        self.path("state/arc/jobs")
    }

    fn record(&self, run: u64) -> PathBuf {
        self.jobs().join(format!("main/runs/{run}.json"))
    }

    fn wait_for(&self, file: &str) {
        let start = Instant::now();
        while !self.path(file).exists() {
            assert!(start.elapsed() < Duration::from_secs(20), "{file}");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        for row in String::from_utf8_lossy(&self.try_call(&["list"]).stdout).lines() {
            let run = row.split(' ').next().unwrap_or_default();
            if row.contains(" running ") {
                self.try_call(&["stop", run]);
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_command_outlives_the_connection() {
    use std::os::unix::process::CommandExt;

    let machine = Machine::new();
    let line = "aid sleep 700 && aid out done > ../late && aid out finished";
    // As over SSH: a session of its own, whose streams go away with it.
    let mut start = machine.command(&["start", ".", "60", line]);
    start.process_group(0).stdout(Stdio::piped());
    let mut start = start.spawn().unwrap();
    let mut row = String::new();
    let mut out = start.stdout.take().unwrap();
    // Until its end, which shows that nothing else holds this stream.
    let begun = Instant::now();
    out.read_to_string(&mut row).unwrap();
    assert!(row.starts_with("1 running "), "{row}");
    assert!(begun.elapsed() < Duration::from_millis(600));
    // What a terminal sends to all of its processes at the end
    let group = -(start.id() as i32);
    // SAFETY: takes numbers only.
    unsafe { libc::kill(group, libc::SIGHUP) };
    start.wait().unwrap();
    assert!(!machine.path("late").exists());

    let text = machine.call(&["wait", "1", "20"]);
    assert!(text.contains(" #1 ") && text.contains(" exit=0 "), "{text}");
    assert!(text.contains("\nfinished\n"), "{text}");
    assert!(machine.path("late").exists());
}

#[test]
fn whenever_the_caller_dies_a_run_is_known_or_has_not_begun() {
    let machine = Machine::new();
    let count = 60;
    let mut known_at_once = 0;
    for index in 0..count {
        let line = format!("aid out x >> ../begun-{index}");
        let mut start = machine.command(&["start", ".", "60", &line]);
        let mut start = start.stdout(Stdio::null()).spawn().unwrap();
        thread::sleep(Duration::from_micros(index * 250));
        start.kill().unwrap();
        start.wait().unwrap();
        // Whoever starts it again if it is not there starts it only once.
        let rows = machine.call(&["list"]);
        known_at_once += usize::from(rows.contains(&line));
    }
    // Those that were just about to begin
    thread::sleep(Duration::from_millis(500));
    let rows = machine.call(&["list"]);
    let mut numbers = Vec::new();
    for row in rows.lines() {
        assert!(row.contains(" exited=0 "), "{row}");
        numbers.push(row.split(' ').next().unwrap().to_owned());
    }
    let known = numbers.len();
    assert_eq!(known, known_at_once);
    numbers.dedup();
    assert_eq!(numbers.len(), known);
    for index in 0..count {
        let begun = fs::read_to_string(machine.path(&format!("begun-{index}")));
        let is_known = rows
            .lines()
            .any(|row| row.ends_with(&format!("begun-{index}")));
        // Once and not twice
        assert_eq!(begun.ok(), is_known.then(|| "x\n".to_owned()), "{index}");
    }
}

#[test]
fn the_time_limit_holds_without_anybody() {
    let machine = Machine::new();
    machine.call(&["start", ".", "1", "aid sleep 30000"]);
    thread::sleep(Duration::from_millis(1500));
    let rows = machine.call(&["list"]);
    assert!(rows.starts_with("1 timeout=124 1"), "{rows}");
    let text = machine.call(&["log", "1"]);
    assert!(
        text.contains("[arc] ended after 1.0s, its time limit\n"),
        "{text}"
    );
}

#[test]
fn a_service_runs_until_it_is_stopped() {
    let machine = Machine::new();
    machine.call(&["start", ".", "-", "aid out ready && aid sleep 600000"]);
    let text = machine.call(&["wait", "1", "1"]);
    assert!(text.contains(" running "), "{text}");
    for hint in [
        "`arc log linux#1 --tail 30`, new lines: `arc log linux#1:2-`",
        "`arc wait linux#1 --timeout 60s`",
        "`arc stop linux#1`",
    ] {
        assert!(text.contains(hint), "{text}");
    }
    let row = machine.call(&["stop", "1"]);
    assert!(row.starts_with("1 stopped=143 "), "{row}");
}

/// Criterion 78: as the program `ash` shows it, with the limit of the caller.
#[test]
fn what_ard_has_chosen_is_shown_as_it_is() {
    let machine = Machine::new();
    let line = |n: usize| format!("error: {n} is what the document says about it\n");
    let text: String = (0..100).map(line).collect();
    assert!((3000..7000).contains(&text.len()));
    fs::write(machine.path("work/doc"), &text).unwrap();
    fs::copy(AID, machine.path("work/ard")).unwrap();
    machine.call(&["start", ".", "60", "./ard print doc 1"]);
    let shown = machine.call(&["wait", "1", "20"]);
    assert!(shown.ends_with(&text), "{shown}");
    let printed = machine.json(&["json", "1"]);
    assert_eq!(printed["output"], *text);
    assert_eq!(printed["error_lines"], 0);
    assert_eq!(printed["truncated"], false);

    machine.call(&["start", ".", "60", "aid print doc 1"]);
    machine.call(&["wait", "2", "20"]);
    let printed = machine.json(&["json", "2"]);
    assert!(printed["error_lines"].as_u64() > Some(0), "{printed}");
}

/// Every hint works as it stands, and nothing says `ash`.
#[test]
fn texts_are_in_the_name_of_the_program() {
    let machine = Machine::new();
    let mut texts = Vec::new();
    machine.call(&["start", ".", "60", "seq 1 5000 && aid nothing-like-that"]);
    texts.push(machine.call(&["wait", "1", "20"]));
    let mut next = "1:1-".to_owned();
    let mut seen = Vec::new();
    loop {
        let text = machine.call(&["log", &next]);
        assert!(text.chars().count() <= 8000);
        let lines = text.lines().filter(|line| !line.starts_with('['));
        seen.extend(lines.map(str::to_owned));
        let more = text
            .lines()
            .find_map(|line| line.strip_prefix("[arc] More: arc log linux#"));
        let more = more.map(str::to_owned);
        texts.push(text);
        match more {
            Some(more) => next = more.split(' ').next().unwrap().to_owned(),
            None => break,
        }
    }
    let expected: Vec<String> = (1..=5000).map(|n| n.to_string()).collect();
    assert_eq!(seen[..5000], expected);
    let raw = machine.call(&["log", "1", "--raw"]);
    let expected: String = expected.iter().map(|line| format!("{line}\n")).collect();
    assert!(raw.starts_with(&expected));

    let odd = "aid out 'error: one' && seq 1 3000 && aid out 'error: two' && aid no";
    machine.call(&["start", ".", "60", odd]);
    let text = machine.call(&["wait", "2", "20"]);
    assert!(text.contains("[arc: lines "), "{text}");
    assert!(text.contains(" Full log: arc log linux#2:"), "{text}");
    texts.push(text);
    machine.call(&["start", ".", "60", "no-such-program"]);
    texts.push(machine.call(&["wait", "3", "20"]));
    for args in [
        &["start", ".", "60", "aid out $HOME"][..],
        &["start", ".", "60", "aid out {a,b}"],
        &["start", "nowhere", "60", "aid out"],
        &["log", "9"],
        &["log", "3:9-10"],
    ] {
        let output = machine.try_call(args);
        assert!(!output.status.success());
        texts.push(String::from_utf8(output.stderr).unwrap());
    }
    for text in texts {
        assert!(text.contains("[arc] "), "{text}");
        let words = text.split(|c: char| !c.is_ascii_alphanumeric());
        assert_eq!(words.filter(|word| *word == "ash").count(), 0, "{text}");
        assert!(!text.contains("--timeout sets"), "{text}");
    }
}

#[test]
fn values_from_files_are_not_shown() {
    let machine = Machine::new();
    let file = machine.path("secrets.env");
    fs::write(
        &file,
        "TOKEN=very-secret-1\nOTHER=very-secret-2\nARC_NODE=x\n",
    )
    .unwrap();
    let file = file.to_str().unwrap();
    // The last one is `me:very-secret-2` in Base64.
    let line = "printenv TOKEN && printenv ARC_NODE && aid out very-secret-2 && aid out bWU6dmVyeS1zZWNyZXQtMg==";
    machine.call(&["start", ".", "60", line, "--env-file", file]);
    let mut texts = vec![machine.call(&["wait", "1", "20"])];
    // The variables of the call win.
    assert!(texts[0].contains("\n***\nlinux\n***\n"), "{}", texts[0]);
    assert!(texts[0].contains("[arc] *** stands for a value"));
    texts.extend([
        machine.call(&["log", "1:1-2"]),
        machine.call(&["log", "1", "--raw"]),
        machine.call(&["json", "1"]),
        machine.call(&["json", "1:3"]),
        machine.call(&["list"]),
    ]);
    for text in &texts {
        assert!(!text.contains("very-secret"), "{text}");
        assert!(!text.contains("dmVye"), "{text}");
        assert!(!text.contains("--env-file"), "{text}");
    }
    let record = fs::read_to_string(machine.record(1)).unwrap();
    assert!(record.contains(file) && !record.contains("very-secret-1"));
    assert_eq!(texts[2], "***\nlinux\n***\nbWU6***\n");

    for (name, content) in [("gone.env", None), ("odd.env", Some("A=$B\n"))] {
        let path = machine.path(name);
        if let Some(content) = content {
            fs::write(&path, content).unwrap();
        }
        let path = path.to_str().unwrap();
        let output = machine.try_call(&["start", ".", "60", "aid out x", "--env-file", path]);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success() && error.contains(path), "{error}");
        assert!(
            !error.contains("env-file") && !error.contains(" ash "),
            "{error}"
        );
    }
    assert_eq!(machine.call(&["list"]).lines().count(), 1);
}

#[test]
fn a_tag_stays_with_its_run_and_is_shown_nowhere() {
    let machine = Machine::new();
    let tag = "tag-of-7 \"x\" \u{6f22}\n";
    machine.call(&["start", ".", "60", "printenv", "--tag", tag]);
    let text = machine.call(&["wait", "1", "20"]);
    let raw = machine.call(&["log", "1", "--raw"]);
    for text in [&text, &raw] {
        assert!(!text.contains("tag-of-7"), "{text}");
    }
    assert_eq!(machine.json(&["json", "1"])["run"]["tag"], tag);
    machine.call(&["start", ".", "60", "aid out x"]);
    assert!(machine.json(&["json", "2"])["run"]["tag"].is_null());
}

#[test]
fn a_service_is_ready_as_it_was_told() {
    let machine = Machine::new();
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = port.local_addr().unwrap().port().to_string();
    let output = machine.try_call(&["start", ".", "-", "aid out x", "--port", &taken]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("is already in use"), "{error}");
    drop(port);
    assert_eq!(machine.call(&["list"]), "");

    let serve = format!("aid serve ../pids {taken} 700");
    let options = ["--port", &taken, "--pattern", "^listening"];
    machine.call(&[&["start", ".", "-", &serve][..], &options].concat());
    // Each of these is another process.
    let early = machine.json(&["ready", "1", "0"]);
    assert_eq!(early["state"], "not_ready", "{early}");
    let ready = machine.json(&["ready", "1", "20"]);
    assert_eq!(ready["state"], "ready", "{ready}");
    let pid = fs::read_to_string(machine.path("pids")).unwrap();
    assert_eq!(ready["run"]["pid"].to_string(), pid.trim());
    assert_eq!(machine.json(&["ready", "1", "20"])["state"], "ready");
    let output = machine.try_call(&["start", ".", "-", "aid out x", "--port", &taken]);
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("to stop it: arc stop linux#1"), "{error}");
    machine.call(&["stop", "1"]);

    let url = format!("http://127.0.0.1:{taken}/");
    machine.call(&["start", ".", "-", "aid out over", "--http", &url]);
    let ended = machine.json(&["ready", "2", "20"]);
    assert_eq!(ended["state"], "ended", "{ended}");
    for options in [["--http", "https://example.com"], ["--pattern", "("]] {
        let args = [&["start", ".", "-", "aid out x"][..], &options].concat();
        let output = machine.try_call(&args);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success() && !error.contains("--"), "{error}");
    }
    assert!(!machine.try_call(&["ready", "9", "1"]).status.success());
    assert_eq!(machine.call(&["list"]).lines().count(), 2);
}

#[test]
fn a_result_has_its_parts_apart() {
    let machine = Machine::new();
    let line = "aid out 'error: one' && seq 1 9000 && aid no";
    machine.call(&["start", ".", "60", line]);
    machine.call(&["wait", "1", "20"]);
    let whole = machine.json(&["json", "1"]);
    let output = whole["output"].as_str().unwrap();
    assert!(!output.contains("[arc] "), "{output}");
    assert!(output.contains("error: one\n") && output.chars().count() <= 8000);
    assert_eq!(whole["run"]["exit_code"], 99);
    assert_eq!(whole["run"]["command"], line);
    assert_eq!(whole["truncated"], true);
    assert_eq!(whole["error_lines"], whole["error_lines_shown"]);
    let more = whole["more"].as_str().unwrap();
    assert!(more.starts_with("arc log linux#1:"), "{more}");
    let lines = machine.json(&["json", "1:3-5"]);
    assert_eq!(lines["output"], "2\n3\n4\n");
    assert_eq!((&lines["start"], &lines["end"]), (&3.into(), &5.into()));
    assert!(lines["more"].is_null() && lines["next_line"].is_null());
    // As many as fit, and where to go on
    let long = machine.json(&["json", "1:3-"]);
    let next = long["end"].as_u64().unwrap() + 1;
    assert_eq!(long["more"], format!("arc log linux#1:{next}-"));

    machine.call(&["start", ".", "60", "no-such-program"]);
    machine.call(&["wait", "2", "20"]);
    let missing = machine.json(&["json", "2"]);
    assert_eq!(missing["notes"][0], "command not found: no-such-program");
    machine.call(&[
        "start",
        ".",
        "-",
        "aid hold ../pids 600000",
        "--pattern",
        "^hold",
    ]);
    machine.json(&["ready", "3", "20"]);
    let open = machine.json(&["json", "3"]);
    assert_eq!(open["output"], "holding\n");
    assert_eq!(open["next_line"], 2);
    assert!(open["run"]["silent_ms"].is_number() && open["run"]["pid"].is_number());
}

/// The program can keep other things in its folder, and `ash` writes nowhere
/// else.
#[test]
fn only_its_own_part_of_the_folder_changes() {
    let machine = Machine::new();
    let own = ["nodes/logs", "nodes/runs", "empty"];
    for folder in own {
        fs::create_dir_all(machine.path("state/arc").join(folder)).unwrap();
    }
    let old = machine.path("state/arc/nodes/logs/1.log");
    let file = fs::File::create(&old).unwrap();
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(90 * 24 * 3600);
    file.set_modified(long_ago).unwrap();
    machine.call(&["start", ".", "60", "aid out x"]);
    machine.call(&["wait", "1", "20"]);
    sweep(&machine);
    assert!(old.exists());
    for folder in own {
        assert!(machine.path("state/arc").join(folder).exists());
    }
    for folder in ["tmp", "home"] {
        let mut entries = fs::read_dir(machine.path(folder)).unwrap();
        assert!(entries.next().is_none(), "{folder}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&machine.jobs()), 0o700);
        assert_eq!(mode(&machine.record(1)), 0o600);
    }
}

/// Looks for old logs now, and not only every ten minutes.
fn sweep(machine: &Machine) {
    let mut sweeper = machine.command(&[]);
    let program = sweeper.get_program().to_owned();
    sweeper = Command::new(program);
    sweeper.arg("__sweep").arg(machine.jobs());
    assert!(sweeper.status().unwrap().success());
}

#[test]
fn nothing_ends_because_nobody_has_asked_for_long() {
    let machine = Machine::new();
    let start = |line: &str| {
        let mut command = machine.command(&["start", ".", "-", line]);
        // Only `ash` itself has variables.
        for (name, value) in [
            ("ASH_SESSION_TTL", "1ms"),
            ("ASH_JOB_TIMEOUT", "1ms"),
            ("ASH_SESSION", "other"),
            ("ASH_MAX_CHARS", "nonsense"),
        ] {
            command.env(name, value);
        }
        assert!(command.output().unwrap().status.success());
    };
    start("aid out x > ../runs && aid sleep 600000");
    start("aid out over");
    machine.wait_for("runs");
    machine.call(&["wait", "2", "20"]);
    let long_ago = std::time::SystemTime::now() - Duration::from_secs(400 * 24 * 3600);
    let main = machine.jobs().join("main");
    for folder in [
        main.clone(),
        main.join("runs"),
        main.join("logs"),
        main.join("state"),
    ] {
        let entries = fs::read_dir(&folder).into_iter().flatten().flatten();
        for path in entries.map(|entry| entry.path()).chain([folder]) {
            if let Ok(file) = fs::File::open(path) {
                file.set_modified(long_ago).unwrap();
            }
        }
    }
    sweep(&machine);
    let rows = machine.call(&["list"]);
    // The other one has ended long ago, and is gone.
    assert!(rows.starts_with("1 running "), "{rows}");
    assert_eq!(rows.lines().count(), 1, "{rows}");
    // Its number does not come again.
    let row = machine.call(&["start", ".", "60", "aid out x"]);
    assert!(row.starts_with("3 running "), "{row}");
}

/// After a new start of the machine, the number of a process means another one.
#[cfg(target_os = "linux")]
#[test]
fn what_ran_before_the_machine_went_down_is_lost() {
    use ash::process::Identity;
    use serde_json::Value;

    let machine = Machine::new();
    machine.call(&["start", ".", "-", "aid out x"]);
    machine.call(&["wait", "1", "20"]);
    let mut stranger = Command::new(AID);
    let mut stranger = stranger.args(["sleep", "600000"]).spawn().unwrap();
    let identity = serde_json::to_value(Identity::of(stranger.id())).unwrap();
    let file = machine.record(1);
    let mut record: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    record["status"] = "running".into();
    record["exit_code"] = Value::Null;
    record["supervisor"] = identity.clone();
    record["groups"] = vec![identity].into();
    let boot = record["boot"].take();
    for (boot, expected) in [(boot, "1 running "), ("another".into(), "1 lost ")] {
        record["boot"] = boot;
        fs::write(&file, record.to_string()).unwrap();
        let rows = machine.call(&["list"]);
        assert!(rows.starts_with(expected), "{rows}");
    }
    machine.call(&["stop", "1"]);
    assert!(stranger.try_wait().unwrap().is_none());
    stranger.kill().unwrap();
    stranger.wait().unwrap();
}

#[test]
fn a_program_that_does_not_call_init_is_told_so() {
    use ash::embed::{Command, Host, init};

    let machine = Machine::new();
    let open = || Host::open(&machine.path("own"), "arc", |hint| hint.verb.to_owned());
    let error = open().err().unwrap();
    assert!(error.message.contains("init"), "{error}");
    assert!(!machine.path("own").exists());
    // It says that it does, but its `main` does not: what is started then is
    // these tests once more, and no supervisor.
    init();
    let host = open().unwrap();
    let error = host.start(Command::line(&machine.root, "aid out x"));
    assert!(error.is_err());
    assert!(host.runs().unwrap().is_empty());
}

/// Files in the form in which the first version with this library has written
/// them. Its service has not lived until now.
#[test]
fn what_an_older_version_has_left_can_be_used() {
    fn copy(from: &Path, to: &Path, change: &dyn Fn(String) -> String) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let to = to.join(path.file_name().unwrap());
            match path.is_dir() {
                true => copy(&path, &to, change),
                false => fs::write(to, change(fs::read_to_string(path).unwrap())).unwrap(),
            }
        }
    }
    let machine = Machine::new();
    let main = machine.jobs().join("main");
    let sample = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/formats/library");
    copy(&sample, &main, &|text| {
        let text = text.replace("@FOLDER@", main.to_str().unwrap());
        text.replace("@WORK@", machine.root.to_str().unwrap())
    });

    let rows = machine.call(&["list"]);
    let rows: Vec<&str> = rows.lines().collect();
    for (row, expected) in rows.iter().zip([
        "6 exited=0 202ms sh -c ",
        "5 stopped=143 4ms sleep 304",
        "4 lost 0ms python3 -m http.server 45873",
        "3 spawn_error=127 0ms no-such-program",
        "2 exited=1 4ms sh -c ",
        "1 exited=0 3ms echo one two && false; true",
    ]) {
        assert!(row.starts_with(expected), "{row}\n{expected}");
    }
    assert_eq!(rows.len(), 6, "{rows:?}");
    assert_eq!(machine.json(&["json", "1"])["run"]["tag"], "request-1");
    assert!(machine.call(&["log", "1"]).contains("one two\n"));
    let text = machine.call(&["log", "2"]);
    assert!(text.contains("[arc: result file] expected:<3>"), "{text}");
    assert_eq!(machine.json(&["ready", "4", "1"])["state"], "ended");
    machine.call(&["stop", "4"]);

    // A log that has begun anew
    let log = |name: &str, text: &str| {
        let path = main.join("logs").join(name);
        fs::write(&path, text).unwrap();
        ash::process::folder_id(&path).unwrap()
    };
    let (older, newer) = (log("5.old.log", "a\nb\n"), log("5.log", "c\n"));
    log(
        "5.lines",
        &serde_json::json!([[older, 7], [newer, 9]]).to_string(),
    );
    let text = machine.call(&["log", "5:8-9"]);
    assert!(text.contains("b\nc\n"), "{text}");

    let row = machine.call(&["start", ".", "60", "aid out x"]);
    assert!(row.starts_with("7 running "), "{row}");
}

#[test]
fn what_a_newer_version_has_written_is_left_to_it() {
    let machine = Machine::new();
    machine.call(&["start", ".", "-", "aid sleep 600000"]);
    machine.call(&["start", ".", "60", "aid out x"]);
    machine.call(&["wait", "2", "20"]);
    let main = machine.jobs().join("main");
    let age = || {
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(400 * 24 * 3600);
        for file in [
            "session.json",
            "lock",
            "runs/1.json",
            "runs/2.json",
            "logs/1.log",
            "runs",
        ] {
            if let Ok(file) = fs::File::open(main.join(file)) {
                file.set_modified(long_ago).unwrap();
            }
        }
    };
    let change = |file: &Path, name: &str, value: serde_json::Value| {
        let text = fs::read(file).unwrap();
        let mut json: serde_json::Value = serde_json::from_slice(&text).unwrap();
        json[name] = value;
        fs::write(file, json.to_string()).unwrap();
        text
    };
    let refused = |args: &[&str], what: &str| {
        let output = machine.try_call(args);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success(), "{args:?}");
        let expected = format!("[arc] only a newer version of arc can read {what}");
        assert!(error.starts_with(&expected), "{error}");
    };

    // Neither forgotten nor taken for one that has ended
    let record = machine.record(1);
    let old = change(&record, "schema", 2.into());
    change(&record, "status", "paused".into());
    for args in [
        &["list"][..],
        &["log", "1"],
        &["stop", "1"],
        &["wait", "1", "1"],
    ] {
        refused(args, "the record of run 1");
    }
    assert!(machine.call(&["log", "2"]).contains("\nx\n"));
    age();
    sweep(&machine);
    assert!(record.exists() && main.join("logs/1.log").exists());
    assert!(!machine.record(2).exists());
    fs::write(&record, old).unwrap();

    // More fields are no reason for that, and stay where they are.
    let state = main.join("session.json");
    change(&record, "more", "x".into());
    change(&state, "more", "x".into());
    let row = machine.call(&["start", ".", "60", "aid out x"]);
    assert!(row.starts_with("3 running "), "{row}");
    assert!(
        fs::read_to_string(&state)
            .unwrap()
            .contains("\"more\": \"x\"")
    );
    assert!(machine.call(&["stop", "1"]).starts_with("1 stopped=143 "));

    // Although nothing runs any more
    machine.call(&["wait", "3", "20"]);
    change(&state, "schema", 2.into());
    let text = fs::read(&state).unwrap();
    refused(&["start", ".", "60", "aid out x"], state.to_str().unwrap());
    age();
    sweep(&machine);
    assert_eq!(fs::read(&state).unwrap(), text);
}
