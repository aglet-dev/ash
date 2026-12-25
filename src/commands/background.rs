//! `ash start`, `wait`, `stop`, and `ash status` of one job

use std::io;

use ash::background::{self, Beginning, NewJob, Ready, Stopped};
use ash::config::{self, Config, DEFAULT_READY_WAIT, DEFAULT_WAIT, Overrides};
use ash::fold::plural;
use ash::jobs::{self, variable};
use ash::model::{Envelope, Error, exit};
use ash::output::{self, Budget, RunResult, Target};
use ash::protocol::Status;
use ash::record::Record;
use ash::rerun;
use ash::session::{Id, Session};
use ash::supervisor::STOP_GRACE;
use ash::targets::{self, Aim};
use ash::text::{Text, ash};
use serde::Serialize;

use super::run::{script, show};
use super::{Context, Response};
use crate::cli::{StartArgs, StopArgs, WaitArgs};
use crate::hints;

// ----- ash start -----

/// The `data` object of `ash start --json`.
#[derive(Serialize)]
struct StartData {
    pid: Option<u32>,
    /// `null` if nothing was said about when it is ready.
    ready: Option<bool>,
    waited_ms: u64,
    #[serde(flatten)]
    result: RunResult,
}

pub fn start(
    context: &Context,
    args: StartArgs,
    has_name: bool,
    call: &hints::Call,
) -> Result<Response, Error> {
    let config = Config::resolve(&context.limits, variable)?;
    let mut words: Vec<Text> = args.command.into_iter().map(Text).collect();
    let name = match args.name {
        Some(name) if has_name => name,
        name => {
            // What `clap` took for the name is the program.
            words.splice(0..0, name.map(|name| Text(name.into())));
            let command: Vec<_> = words.iter().map(Text::as_os_str).collect();
            let command = match command.is_empty() {
                true => "PROGRAM".to_owned(),
                false => ash::text::command_line(&command),
            };
            let example = ash(&format!("start NAME -- {command}"));
            let message = format!("a job needs a name before the command: {example}");
            return Err(Error::usage(message));
        }
    };
    let ready = Ready {
        port: args.wait_port,
        pattern: args.wait_pattern,
        timeout_ms: args.wait_timeout.unwrap_or(DEFAULT_READY_WAIT).as_millis() as u64,
    };
    if args.wait_timeout.is_some() && !ready.has_condition() {
        let message = "--wait-timeout needs --wait-port or --wait-pattern";
        return Err(Error::usage(message));
    }
    let slot = args.slot.map(Aim::Slot);
    let aims: Vec<Aim> = args.dir.map(Aim::Dir).or(slot).into_iter().collect();
    let session = context.session()?;
    let script = script(context, &session, &aims, &words, args.shell, call)?;
    let place = targets::resolve(&aims, &session.state()?, &context.current)?;
    let job = NewJob {
        name,
        place: place.into_iter().next().expect("there is one"),
        script,
        ready,
    };
    begin(context, "start", &session, job, &config, |target| {
        call.add_notes(std::slice::from_mut(target), &words);
    })
}

/// Starts a job and prints how it has begun. `amend` adds what only the caller
/// knows.
pub fn begin(
    context: &Context,
    command: &'static str,
    session: &Session,
    job: NewJob,
    config: &Config,
    amend: impl FnOnce(&mut Target),
) -> Result<Response, Error> {
    let has_condition = job.ready.has_condition();
    let started = background::start(job, session)?;
    let record = &started.record;
    let mut target = Target::new(&record.job, record.now());
    amend(&mut target);
    let waited = output::duration(started.waited.as_millis() as u64);
    let pid = record.groups.first().map(|leader| leader.pid);
    let shown_pid = pid.map_or(String::new(), |pid| format!(" (pid {pid})"));
    let (note, exit) = match started.beginning {
        Beginning::Runs if has_condition => (format!("ready after {waited}{shown_pid}"), 0),
        Beginning::Runs => (format!("started in the background{shown_pid}"), 0),
        Beginning::NotReady => (
            format!("not ready after {waited}{shown_pid}"),
            exit::RUNNING,
        ),
        Beginning::Ended => {
            let exit = output::exit_code(std::slice::from_ref(&target), None);
            match exit {
                0 if has_condition => ("ended before it was ready".to_owned(), 1),
                _ => ("ended right after the start".to_owned(), exit),
            }
        }
    };
    target.outcome.notes.push(note);
    let failed = |error: io::Error| jobs::cannot_read(&target, &error);
    if !context.is_json {
        let text = target.render(config.max_chars).map_err(failed)?;
        return Ok(Response {
            exit,
            ..Response::said(text)
        });
    }
    let budget = Budget {
        target: config.max_chars,
        total: config.max_total_chars,
    };
    let targets = std::slice::from_ref(&target);
    let (data, truncated, next) = output::json(targets, budget, None).map_err(failed)?;
    let data = StartData {
        pid,
        ready: has_condition.then_some(started.beginning == Beginning::Runs),
        waited_ms: started.waited.as_millis() as u64,
        result: data.results.into_iter().next().expect("there is one"),
    };
    let envelope = Envelope {
        truncated,
        next,
        ..Envelope::new(command, exit == 0, data)
    };
    Ok(Response::json(&envelope, exit))
}

// ----- ash wait -----

pub fn wait(context: &Context, args: WaitArgs) -> Result<Response, Error> {
    let config = Config::resolve(
        &Overrides {
            max_total_chars: args.max_total_chars,
            ..context.limits.clone()
        },
        variable,
    )?;
    let session = context.session()?;
    if args.jobs.is_empty() {
        return Err(which("wait", &session));
    }
    let limit = args.timeout.unwrap_or(DEFAULT_WAIT);
    let limit = Some(limit).filter(|limit| !limit.is_zero());
    let folder = session.folder_id();
    let records = background::find(&args.jobs, &session)?;
    let records = background::wait(records, limit, &session)?;
    let target = |record: &Record| Target::new(&record.job, record.now());
    let mut call = jobs::Call {
        targets: records.iter().map(target).collect(),
        signal: None,
        folder,
    };
    if config::compares(variable)? && !args.raw && !context.is_json {
        rerun::compare_all(&mut call.targets, &session);
    }
    show(context, "wait", &session, call, &config, args.raw)
}

/// Asks to name a job. To take all of them could stop one by accident.
fn which(command: &str, session: &Session) -> Error {
    let running = background::running(session);
    let line = |record: &Record| {
        let Record { job, .. } = record;
        let id = job.name.clone().unwrap_or_else(|| job.run.to_string());
        let time = output::duration(record.now().duration_ms);
        let command = ash(&format!("{command} {id}"));
        format!("\n{command}    # {} (running {time})", job.script.source())
    };
    let lines: String = running.iter().map(line).collect();
    let message = match running.is_empty() {
        true => format!("name a job to {command}; none is running"),
        false => format!("name a job to {command}, one of these:{lines}"),
    };
    Error::usage(message)
}

// ----- ash stop -----

/// The `data` object of `ash stop --json`.
#[derive(Serialize)]
struct StopData {
    jobs: Vec<StoppedData>,
}

#[derive(Serialize)]
struct StoppedData {
    run: u64,
    job: Option<String>,
    status: Status,
    exit_code: Option<i32>,
    /// Whether it still ran before.
    was_running: bool,
    /// Processes that were ended although the command had ended before.
    left_ended: usize,
}

pub fn stop(context: &Context, args: StopArgs) -> Result<Response, Error> {
    let session = context.session()?;
    let records = match (args.all, args.jobs.is_empty()) {
        (true, _) => {
            let runs = session.runs().into_iter();
            let records = runs.filter_map(|run| session.load(run));
            let is_job = |record: &Record| {
                record.job.name.is_some() && record.is_open() || !record.left().is_empty()
            };
            records.filter(is_job).collect()
        }
        (false, true) => return Err(which("stop", &session)),
        (false, false) => background::find(&args.jobs, &session)?,
    };
    if records.is_empty() {
        let data = StopData { jobs: Vec::new() };
        let text = "[ash] nothing runs in the background\n".to_owned();
        return Ok(context.respond("stop", data, text));
    }
    let grace = args.grace.unwrap_or(STOP_GRACE);
    let stopped = background::stop(records, grace, &session)?;
    let text = stopped.iter().map(line).collect();
    let data = stopped.into_iter().map(|stopped| StoppedData {
        run: stopped.record.job.run,
        status: stopped.record.now().status,
        exit_code: stopped.record.outcome.exit_code,
        job: stopped.record.job.name,
        was_running: stopped.was_running,
        left_ended: stopped.left,
    });
    let data = StopData {
        jobs: data.collect(),
    };
    Ok(context.respond("stop", data, text))
}

fn line(stopped: &Stopped) -> String {
    let record = &stopped.record;
    let title = record.title();
    let target = Target::new(&record.job, record.now());
    let left = plural(stopped.left, "process");
    match (stopped.was_running, stopped.left) {
        (true, _) if target.outcome.status == Status::Stopped => {
            let ran = output::duration(target.outcome.duration_ms);
            format!("[ash] stopped {title}, which ran for {ran}\n")
        }
        // It was faster, or has not let itself be stopped.
        (true, _) => format!("[ash] {title} has ended: {}\n", target.end()),
        (false, 0) => format!("[ash] {title} had already ended: {}\n", target.end()),
        (false, _) => format!("[ash] ended {left} that {title} had left\n"),
    }
}

// ----- ash status JOB -----

/// The `data` object of `ash status JOB --json`.
#[derive(Serialize)]
struct JobData {
    run: u64,
    job: Option<String>,
    slot: Option<String>,
    dir: String,
    command: String,
    status: Status,
    exit_code: Option<i32>,
    signal: Option<String>,
    pid: Option<u32>,
    duration_ms: u64,
    log: String,
}

pub fn status(context: &Context, id: &Id) -> Result<Response, Error> {
    let session = context.session()?;
    let record = session.find(Some(id))?;
    let target = Target::new(&record.job, record.now());
    let is_open = target.is_open();
    let data = JobData {
        run: target.run,
        dir: target.dir.clone(),
        command: record.job.script.source(),
        status: target.outcome.status,
        exit_code: target.outcome.exit_code,
        signal: target.outcome.signal.clone(),
        pid: record
            .groups
            .last()
            .filter(|_| is_open)
            .map(|leader| leader.pid),
        duration_ms: target.outcome.duration_ms,
        log: target.log.to_string_lossy().into_owned(),
        slot: target.slot.clone(),
        job: target.job.clone(),
    };
    let time = match target.outcome.status {
        Status::Queued | Status::Lost => String::new(),
        _ => format!(" ({})", output::duration(data.duration_ms)),
    };
    let pid = data.pid.map_or(String::new(), |pid| format!(" pid {pid}"));
    let mut text = format!("[ash] {}: {}{time}{pid}\n", record.title(), target.end());
    text += &format!("dir:     {}\ncommand: {}\n", data.dir, data.command);
    text += &format!("log:     {}\n", ash(&format!("log {}", target.run)));
    Ok(context.respond("status", data, text))
}
