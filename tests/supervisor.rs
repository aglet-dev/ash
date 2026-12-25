//! The connection to the supervisor, as `ash` uses it and as later versions
//! will: they can leave while a command goes on.

mod common;

use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ash::capture::{Mode, stream_log};
use ash::cmdline::Script;
use ash::protocol::{Job, Outcome, Reply, Request, Start, State, Status, receive, send};
use common::{Workspace, aid, all_gone, is_running};

struct Supervisor {
    process: Child,
    to: Option<ChildStdin>,
    from: ChildStdout,
}

impl Supervisor {
    fn start(jobs: Vec<Job>, concurrency: usize) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_ash"))
            .arg(ash::supervisor::COMMAND)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut to = process.stdin.take().unwrap();
        send(&mut to, &Request::Start(Start { jobs, concurrency })).unwrap();
        Self {
            from: process.stdout.take().unwrap(),
            to: Some(to),
            process,
        }
    }

    fn send(&mut self, request: &Request) {
        // It may just have ended.
        let _ = send(self.to.as_mut().unwrap(), request);
    }

    /// The answer that ends the call, after which there is no other.
    fn answer(&mut self) -> Reply {
        loop {
            match receive(&mut self.from)
                .unwrap()
                .expect("there is an answer")
            {
                Reply::Started { .. } => {}
                answer => return answer,
            }
        }
    }

    fn wait(mut self) {
        drop(self.to.take());
        let mut rest = Vec::new();
        self.from.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"", "nothing follows the answer");
        assert!(self.process.wait().unwrap().success());
    }
}

/// `aid` stands for the whole path of the program, since the supervisor has the
/// `PATH` of this test.
fn job(workspace: &Workspace, run: u64, line: &str, capture: Mode) -> Job {
    let line = line.replace("aid ", &format!("'{}' ", aid().display()));
    let path = |name: String| workspace.path(&name).into_os_string();
    Job {
        run,
        label: "a".to_owned(),
        dir: path("a".to_owned()).into(),
        script: Script::parse(&line).unwrap(),
        timeout_ms: Some(20_000),
        capture,
        takes_stdin: false,
        log: path(format!("{run}.log")).into(),
        record: path(format!("{run}.json")).into(),
        log_limit: 1 << 30,
    }
}

fn record(workspace: &Workspace, run: u64) -> Option<Outcome> {
    let text = fs::read(workspace.path(&format!("{run}.json"))).ok()?;
    serde_json::from_slice(&text).ok()
}

#[test]
fn a_command_goes_on_after_ash_has_left() {
    let workspace = Workspace::new();
    let lines = [
        "aid hold pids 700 && aid out later && aid fail 7",
        "aid out queued",
        "aid out done",
    ];
    let mut jobs = lines
        .map(|line| job(&workspace, 0, line, Mode::Merged))
        .to_vec();
    for (run, job) in (1..).zip(&mut jobs) {
        let path = |end: &str| workspace.path(&format!("{run}.{end}")).into_os_string();
        (job.run, job.log, job.record) = (run, path("log").into(), path("json").into());
    }
    let done = jobs.remove(2);
    jobs.insert(0, done);
    let mut supervisor = Supervisor::start(jobs, 1);
    let processes = workspace.noted("a/pids", 1);
    supervisor.send(&Request::Detach);
    let Reply::Detached { jobs } = supervisor.answer() else {
        panic!("it was still running");
    };
    assert!(
        matches!(&jobs[0], State::Ended(outcome) if outcome.is_ok()),
        "{jobs:?}"
    );
    assert_eq!(jobs[1..], [State::Running, State::Queued]);
    // The connection closes, and nothing is ended by that.
    let (mut process, to, from) = (supervisor.process, supervisor.to, supervisor.from);
    drop((to, from));
    thread::sleep(Duration::from_millis(200));
    assert!(processes.iter().all(is_running));
    process.wait().unwrap();
    let outcome = record(&workspace, 1).unwrap();
    assert_eq!(
        (outcome.status, outcome.exit_code),
        (Status::Exited, Some(7))
    );
    assert_eq!(workspace.text("1.log"), "holding\nlater\n");
    assert_eq!(workspace.text("2.log"), "queued\n");
    assert!(record(&workspace, 2).unwrap().is_ok());
}

/// Whoever is first, the result is known: either it is the answer, or it is in
/// the record afterwards.
#[test]
fn leaving_just_when_the_command_ends() {
    let workspace = Workspace::new();
    let (mut ended, mut left) = (0, 0);
    for run in 1..=200 {
        let line = "aid out start && aid sleep 10 && aid fail 7 end";
        let mut supervisor = Supervisor::start(vec![job(&workspace, run, line, Mode::Merged)], 1);
        // Around the time that it takes
        thread::sleep(Duration::from_micros(10_000 + run * 80));
        supervisor.send(&Request::Detach);
        match supervisor.answer() {
            Reply::Done { outcomes } => {
                ended += 1;
                assert_eq!(outcomes[0].exit_code, Some(7));
                // It comes last: everything is written.
                assert_eq!(record(&workspace, run).unwrap(), outcomes[0]);
                assert_eq!(workspace.text(&format!("{run}.log")), "start\nend\n");
            }
            Reply::Detached { .. } => left += 1,
            Reply::Started { .. } => unreachable!(),
        }
        supervisor.wait();
        assert_eq!(record(&workspace, run).unwrap().exit_code, Some(7));
        assert_eq!(workspace.text(&format!("{run}.log")), "start\nend\n");
    }
    println!("{ended} ended first, {left} left first");
}

#[test]
fn a_connection_that_closes_too_early_ends_the_command() {
    let workspace = Workspace::new();
    let supervisor = Supervisor::start(
        vec![job(&workspace, 1, "aid nest pids 60000", Mode::Merged)],
        1,
    );
    let processes = workspace.noted("a/pids", 2);
    let start = Instant::now();
    let Supervisor {
        mut process,
        to,
        from,
    } = supervisor;
    drop((to, from));
    process.wait().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "{:?}",
        start.elapsed()
    );
    assert!(all_gone(&processes, Duration::from_millis(200)));
    assert_eq!(record(&workspace, 1).unwrap().status, Status::Interrupted);
}

#[test]
fn both_streams_can_be_kept_apart() {
    let workspace = Workspace::new();
    let line = "aid both && aid err last 2>&1";
    let mut supervisor = Supervisor::start(vec![job(&workspace, 1, line, Mode::Split)], 1);
    assert!(matches!(supervisor.answer(), Reply::Done { outcomes } if outcomes[0].is_ok()));
    supervisor.wait();
    let numbered = |name: &str| -> String { (0..50).map(|n| format!("{name} {n}\n")).collect() };
    let read = |path: &Path| fs::read_to_string(path).unwrap();
    let log = workspace.path("1.log");
    assert_eq!(read(&stream_log(&log, "out")), numbered("out") + "last\n");
    assert_eq!(read(&stream_log(&log, "err")), numbered("err"));
    let mut lines: Vec<String> = read(&log).lines().map(str::to_owned).collect();
    lines.sort();
    let expected = numbered("out") + "last\n" + &numbered("err");
    let mut expected: Vec<String> = expected.lines().map(str::to_owned).collect();
    expected.sort();
    assert_eq!(lines, expected);
}
