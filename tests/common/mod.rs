//! Runs `ash` in a folder of its own, with a session of its own.
#![allow(dead_code)]

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use ash::capture::Mode;
use ash::cmdline::Script;
use ash::process::Identity;
use ash::protocol::{Job, LogLimit};
use ash::targets::Place;
use serde_json::Value;

pub struct Workspace {
    pub root: PathBuf,
}

#[derive(Debug)]
pub struct Output {
    pub exit: i32,
    pub out: String,
    pub error: String,
    pub took: Duration,
}

impl Output {
    pub fn json(&self) -> Value {
        assert_eq!(self.error, "", "{}", self.out);
        let mut lines = self.out.lines();
        let json = serde_json::from_str(lines.next().unwrap()).unwrap();
        assert_eq!(lines.next(), None, "{}", self.out);
        json
    }

    /// The lines without those of `ash`.
    pub fn body(&self) -> String {
        let is_own = |line: &&str| !line.starts_with('[');
        let lines = self.out.lines().filter(is_own);
        lines.map(|line| format!("{line}\n")).collect()
    }
}

/// The program for the tests, whose folder is on `PATH`.
pub fn aid() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_aid"))
}

impl Workspace {
    /// Has the directories `a`, `b` and `c`.
    pub fn new() -> Self {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let count = COUNT.fetch_add(1, Ordering::SeqCst);
        let name = format!("ash-test-{}-{count}", std::process::id());
        let root = env::temp_dir().join(name);
        for folder in ["a", "b", "c", "tmp"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        // The same form that `ash` prints.
        let root = ash::targets::whole_path(&root).unwrap();
        Self { root }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn put(&self, name: &str, text: impl AsRef<[u8]>) -> String {
        let path = self.path(name);
        fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    }

    pub fn text(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    pub fn command<S: AsRef<OsStr>>(&self, args: &[S]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ash"));
        let path = env::var_os("PATH").unwrap_or_default();
        let path = [aid().parent().unwrap().to_owned()]
            .into_iter()
            .chain(env::split_paths(&path));
        command
            .args(args)
            .current_dir(&self.root)
            .env("PATH", env::join_paths(path).unwrap())
            .env("ASH_SESSION", "test")
            .stdin(Stdio::null());
        for name in ["TMPDIR", "TMP", "TEMP"] {
            command.env(name, self.path("tmp"));
        }
        // Not among the numbers of whoever runs the tests
        command.env("XDG_STATE_HOME", self.path("state"));
        for name in [
            "ASH_MAX_CHARS",
            "ASH_MAX_TOTAL_CHARS",
            "ASH_TIMEOUT",
            "ASH_CONCURRENCY",
            "ASH_SESSION_TTL",
            "ASH_DETACH_AFTER",
            "ASH_JOB_TIMEOUT",
            "ASH_DIFF",
            "ASH_STATS",
            "ASH_RUN",
        ] {
            command.env_remove(name);
        }
        command
    }

    pub fn run<S: AsRef<OsStr>>(&self, args: &[S]) -> Output {
        finish(self.command(args), "")
    }

    /// `ash run -- aid ...` in the root.
    pub fn aid(&self, args: &[&str]) -> Output {
        self.run(&[&["run", "--", "aid"], args].concat())
    }

    /// `ash run 'LINE'` in the root.
    pub fn line(&self, line: &str) -> Output {
        self.run(&["run", line])
    }

    /// The folder of the session.
    pub fn session(&self) -> PathBuf {
        let mut entries = fs::read_dir(self.path("tmp")).unwrap();
        let folder = entries.next().unwrap().unwrap().path();
        assert!(entries.next().is_none());
        folder.join("test")
    }

    pub fn log(&self, run: u64) -> Vec<u8> {
        fs::read(self.session().join("logs").join(format!("{run}.log"))).unwrap()
    }

    /// The processes that have left their number in a file, once there are so
    /// many of them.
    pub fn noted(&self, file: &str, count: usize) -> Vec<Identity> {
        let start = Instant::now();
        loop {
            let text = fs::read_to_string(self.path(file)).unwrap_or_default();
            let found: Vec<u32> = text.lines().map(|line| line.parse().unwrap()).collect();
            if found.len() >= count {
                return found.into_iter().map(Identity::of).collect();
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{text:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        // A test that has failed may have left something.
        let roots = fs::read_dir(self.path("tmp"))
            .into_iter()
            .flatten()
            .flatten();
        for session in roots.flat_map(|root| fs::read_dir(root.path()).into_iter().flatten()) {
            let id = session.map(|session| session.file_name().into_string().unwrap());
            if let Ok(id) = id.as_deref()
                && !id.starts_with(['.', '~'])
            {
                self.run(&["--session", id, "end"]);
            }
        }
        // Windows keeps files that a process has just had open.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.root).is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// A job for a supervisor in the directory `a`, with its log and its record in
/// the root. `aid` stands for the whole path of the program, since the
/// supervisor has the `PATH` of this test.
pub fn job(workspace: &Workspace, run: u64, line: &str, capture: Mode) -> Job {
    let line = line.replace("aid ", &format!("'{}' ", aid().display()));
    let path = |name: String| workspace.path(&name).into_os_string();
    Job {
        run,
        call: run,
        name: None,
        place: Place::new(workspace.path("a")),
        script: Script::parse(&line).unwrap(),
        options: Default::default(),
        timeout_ms: Some(20_000),
        capture,
        takes_stdin: false,
        log: path(format!("{run}.log")).into(),
        record: path(format!("{run}.json")).into(),
        log_limit: LogLimit::End(1 << 30),
        ready: None,
        tag: None,
        inherited: Vec::new(),
        caller: None,
    }
}

pub fn finish(mut command: Command, input: &str) -> Output {
    if !input.is_empty() {
        command.stdin(Stdio::piped());
    }
    let start = Instant::now();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    // One after the other: on macOS, a child that starts at the same moment could
    // get the pipes of this one, and a server would hold them until it ends.
    let mut child = ash::process::spawn(&mut command).unwrap();
    if let Some(mut to) = child.stdin.take() {
        let _ = to.write_all(input.as_bytes());
    }
    let output = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    Output {
        exit: exit_code(output.status),
        out: text(output.stdout),
        error: text(output.stderr),
        took: start.elapsed(),
    }
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(-1)
}

/// Whether the process is still there. One that is only kept for its parent does
/// not count.
pub fn is_running(process: &Identity) -> bool {
    process.start_time != 0 && ash::process::is_running(*process)
}

/// Waits until all are gone.
pub fn all_gone(processes: &[Identity], limit: Duration) -> bool {
    let start = Instant::now();
    while processes.iter().any(is_running) {
        if start.elapsed() > limit {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}
