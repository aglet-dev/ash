//! `ash use`, `status`, `bind`, `unbind` and `end`

use std::path::{Path, PathBuf};

use ash::cleanup;
use ash::config::Config;
use ash::config::variable;
use ash::fold::plural;
use ash::model::{Error, ErrorCode};
use ash::output::{self, Target};
use ash::protocol::{Left, Status};
use ash::record::Record;
use ash::session::{Expired, Position, Session, Slot, State};
use ash::targets::{Env, directory};
use ash::text::{Text, ash};
use serde::Serialize;

use super::{Context, Response};
use crate::cli::{BindArgs, UseArgs};

/// Runs that `ash status` shows.
const RUNS: usize = 5;
/// Characters shown of a command in a list.
const COMMAND: usize = 60;

// ----- ash use -----

/// The `data` object of `ash use --json`.
#[derive(Serialize)]
struct UseData {
    session: String,
    cwd: String,
    cwd_slot: Option<String>,
    /// Names only, as everywhere.
    env: Vec<String>,
    env_files: Vec<String>,
}

pub fn choose(context: &Context, args: UseArgs) -> Result<Response, Error> {
    let Some(given) = args.dir else {
        return status(context);
    };
    let env = args.env.parse(&context.current)?;
    let session = context.session()?;
    let position = session.update(|state| {
        let position = find(context, state, &given.into(), env)?;
        // Until now, commands ran where they were called.
        let old = state.current.take().or_else(|| {
            let dir = directory(Path::new(""), &context.current).ok()?;
            Some(Position {
                cwd: dir.into(),
                cwd_slot: None,
                env: Env::default(),
            })
        });
        // Going to the same directory again does not forget the one before.
        if let Some(old) = old.filter(|old| old.cwd != position.cwd) {
            state.previous = Some(old);
        }
        state.current = Some(position.clone());
        state.expired = None;
        Ok(position)
    })?;
    let dir = position.cwd.shown().into_owned();
    let text = format!(
        "[ash] session={} cwd={dir}{}\n",
        session.id,
        match (position.env.vars.len(), position.env.files.is_empty()) {
            (0, true) => String::new(),
            (count, true) => format!(" (env: +{count})"),
            _ => shown(&position.env),
        }
    );
    let data = UseData {
        session: session.id,
        cwd: dir,
        cwd_slot: position.cwd_slot,
        env: position.env.names(),
        env_files: position.env.paths(),
    };
    Ok(context.respond("use", data, text))
}

fn find(context: &Context, state: &State, given: &Text, env: Env) -> Result<Position, Error> {
    let text = given.shown();
    if text == "-" {
        let previous = state.previous.clone().ok_or_else(|| {
            let message = "there is no directory to go back to";
            Error::new(ErrorCode::Session, message)
        })?;
        if !previous.cwd.as_path().is_dir() {
            let message = format!("the directory before is gone: {}", previous.cwd.shown());
            return Err(Error::new(ErrorCode::Directory, message));
        }
        let env = if env.is_empty() { previous.env } else { env };
        return Ok(Position { env, ..previous });
    }
    if let Some(name) = text.strip_prefix('@') {
        let place = state.slot(name)?;
        let mut all = place.env;
        all.extend(env);
        return Ok(Position {
            cwd: place.dir,
            cwd_slot: place.slot,
            env: all,
        });
    }
    let path = given.as_path();
    let dir = directory(path, &context.current).map_err(|error| {
        let near = match state.slots.contains_key(&*text) {
            true => format!("\nthe name needs an @: {}", ash(&format!("use @{text}"))),
            false => state.nearby(path),
        };
        Error {
            message: error.message + &near,
            ..error
        }
    })?;
    Ok(Position {
        cwd: dir.into(),
        cwd_slot: None,
        env,
    })
}

// ----- ash bind and unbind -----

/// The `data` object of `ash bind --json` and `ash unbind --json`.
#[derive(Serialize)]
struct SlotData {
    name: String,
    dir: String,
    env: Vec<String>,
    env_files: Vec<String>,
}

impl SlotData {
    fn new(name: &str, slot: &Slot) -> Self {
        Self {
            name: name.to_owned(),
            dir: slot.dir.shown().into_owned(),
            env: slot.env.names(),
            env_files: slot.env.paths(),
        }
    }
}

/// `api /workspace/api (env: PORT)`
fn slot_text(name: &str, slot: &Slot) -> String {
    format!("{name} {}{}", slot.dir.shown(), shown(&slot.env))
}

/// ` (env: PORT; env file: /workspace/.env.local)`
fn shown(env: &Env) -> String {
    let part = |what: &str, items: Vec<String>| {
        (!items.is_empty()).then(|| format!("{what}: {}", items.join(", ")))
    };
    let parts = [part("env", env.names()), part("env file", env.paths())];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    match parts.is_empty() {
        true => String::new(),
        false => format!(" ({})", parts.join("; ")),
    }
}

pub fn bind(context: &Context, args: BindArgs) -> Result<Response, Error> {
    let BindArgs {
        name,
        dir,
        env,
        force,
    } = args;
    let env = env.parse(&context.current)?;
    let session = context.session()?;
    let (slot, note) = session.update(|state| {
        let dir = directory(&dir, &context.current).map_err(|error| Error {
            message: error.message + &state.nearby(&dir),
            ..error
        })?;
        let slot = Slot {
            dir: dir.into(),
            env,
        };
        let old = state.slots.get(&name).filter(|old| **old != slot);
        if let Some(old) = old
            && !force
        {
            let old = slot_text(&name, old);
            let message = format!("the name is taken: {old}\nto replace it, add --force");
            return Err(Error::new(ErrorCode::Slot, message));
        }
        // What `ash use` has chosen does not change behind anybody's back.
        let is_chosen = |position: &Position| position.cwd_slot.as_ref() == Some(&name);
        let note = match old.is_some() && state.current.as_ref().is_some_and(is_chosen) {
            true => format!(
                "[ash] the session stays as it was; to go on with the new one: {}\n",
                ash(&format!("use @{name}"))
            ),
            false => String::new(),
        };
        state.slots.insert(name.clone(), slot.clone());
        if let Some(expired) = &mut state.expired {
            expired.slots.remove(&name);
        }
        Ok((slot, note))
    })?;
    let data = SlotData::new(&name, &slot);
    let text = format!("[ash] bound {}\n{note}", slot_text(&name, &slot));
    Ok(context.respond("bind", data, text))
}

pub fn unbind(context: &Context, name: &str) -> Result<Response, Error> {
    let session = context.session()?;
    let state = session.state()?;
    let missing = || state.unbound(&format!("no directory has the name '{name}'"));
    // Otherwise the attempt alone would create a session.
    if !state.slots.contains_key(name) {
        return Err(missing());
    }
    let slot = session.update(|state| state.slots.remove(name).ok_or_else(missing))?;
    let data = SlotData::new(name, &slot);
    let text = format!("[ash] unbound {}\n", slot_text(name, &slot));
    Ok(context.respond("unbind", data, text))
}

// ----- ash end -----

/// The `data` object of `ash end --json`.
#[derive(Serialize)]
struct EndData {
    session: String,
    stopped: Vec<String>,
    logs_deleted: usize,
    /// The folder with the logs, if there are any, and how many.
    logs_kept: Option<PathBuf>,
    logs: usize,
}

pub fn end(context: &Context, deletes_logs: bool) -> Result<Response, Error> {
    let session = context.session()?;
    let ended = match deletes_logs {
        true => cleanup::delete(&session)?,
        false => cleanup::end(&session)?,
    };
    let mut done = Vec::new();
    if !ended.stopped.is_empty() {
        done.push(format!("stopped {}", ended.stopped.join(", ")));
    }
    if ended.logs_deleted > 0 {
        done.push(format!("deleted {}", plural(ended.logs_deleted, "log")));
    }
    let done = match done.is_empty() {
        true => String::new(),
        false => format!(" ({})", done.join(", ")),
    };
    let mut text = format!("[ash] session={} ended{done}\n", session.id);
    if let Some(latest) = ended.latest {
        let stay = match ended.logs_kept {
            1 => "1 log stays".to_owned(),
            count => format!("{count} logs stay"),
        };
        text += &format!(
            "[ash] {stay} for 7 days after the run, as in: {}; to delete all: {}\n",
            ash(&format!("log {latest}")),
            ash("end --delete-logs")
        );
    }
    let folder = session.log(0).parent().map(PathBuf::from);
    let data = EndData {
        session: session.id,
        stopped: ended.stopped,
        logs_deleted: ended.logs_deleted,
        logs_kept: folder.filter(|_| ended.logs_kept > 0),
        logs: ended.logs_kept,
    };
    Ok(context.respond("end", data, text))
}

// ----- ash status -----

/// The `data` object of `ash status --json`.
#[derive(Serialize)]
struct StatusData {
    session: String,
    cwd: Option<String>,
    cwd_slot: Option<String>,
    env: Vec<String>,
    env_files: Vec<String>,
    slots: Vec<SlotData>,
    /// All that run, and the last ones that have ended.
    jobs: Vec<RunData>,
    left: Vec<LeftData>,
    runs: Vec<RunData>,
    /// How many there are from before the last end, which only have their logs.
    ended_runs: usize,
    /// What the session was about before it expired.
    expired: Option<Expired>,
}

/// Processes that a finished command has left in the background.
#[derive(Serialize)]
struct LeftData {
    run: u64,
    label: String,
    processes: usize,
    group: u32,
    /// Of the first of those that have left the group of their command.
    #[serde(skip_serializing_if = "Option::is_none")]
    program: Option<String>,
}

#[derive(Serialize)]
struct RunData {
    run: u64,
    job: Option<String>,
    slot: Option<String>,
    label: String,
    dir: String,
    command: String,
    status: Status,
    exit_code: Option<i32>,
    duration_ms: u64,
    /// How long one that runs has printed nothing.
    silent_ms: Option<u64>,
}

pub fn status(context: &Context) -> Result<Response, Error> {
    let config = Config::resolve(&context.limits, variable)?;
    let session = context.session()?;
    let state = session.state()?;
    let records: Vec<Record> = session.records().collect();
    let left = left(&session, &records);
    // They come after the others.
    let is_new = |record: &Record| record.job.run >= state.first_run;
    let (new, ended) = records.split_at(records.partition_point(is_new));
    let text = status_text(&session, &state, (new, ended), &left, config.max_chars);
    let place = state.place(&context.current).ok();
    let left = left.into_iter().map(|(record, left)| LeftData {
        run: record.job.run,
        label: record.job.place.label.clone(),
        processes: left.members.len(),
        group: left.group,
        program: left.detached.map(|detached| detached.name),
    });
    let data = StatusData {
        cwd: place.as_ref().map(|place| place.dir.shown().into_owned()),
        cwd_slot: place.as_ref().and_then(|place| place.slot.clone()),
        env: place.as_ref().map_or(Vec::new(), |place| place.env.names()),
        env_files: place.map_or(Vec::new(), |place| place.env.paths()),
        slots: slots(&state),
        left: left.collect(),
        jobs: jobs(new).map(run_data).collect(),
        runs: runs(new).map(run_data).collect(),
        ended_runs: ended.len(),
        session: session.id,
        expired: state.expired,
    };
    Ok(context.respond("status", data, text))
}

/// Those that run in the background, and the last ones that have ended there.
fn jobs(records: &[Record]) -> impl Iterator<Item = &Record> {
    let jobs = records.iter().filter(|record| record.job.name.is_some());
    let mut ended = 0;
    jobs.filter(move |record| {
        ended += usize::from(!record.is_open());
        record.is_open() || ended <= RUNS
    })
}

/// The last of the others.
fn runs(records: &[Record]) -> impl Iterator<Item = &Record> {
    let others = records.iter().filter(|record| record.job.name.is_none());
    others.take(RUNS)
}

fn slots(state: &State) -> Vec<SlotData> {
    let slots = state.slots.iter();
    slots
        .map(|(name, slot)| SlotData::new(name, slot))
        .collect()
}

fn run_data(record: &Record) -> RunData {
    let outcome = record.now();
    let job = &record.job;
    let target = Target::new(job, outcome.clone());
    RunData {
        run: job.run,
        job: job.name.clone(),
        slot: job.place.slot.clone(),
        label: job.place.label.clone(),
        dir: job.place.dir.shown().into_owned(),
        command: target.secrets.hide(&job.script.source()).into_owned(),
        status: outcome.status,
        exit_code: outcome.exit_code,
        duration_ms: outcome.duration_ms,
        silent_ms: target.silent_ms(),
    }
}

/// What commands that have ended have left running.
fn left<'a>(session: &Session, records: &'a [Record]) -> Vec<(&'a Record, Left)> {
    let strays = session.strays(records);
    let of = |record: &'a Record| {
        let strays = strays.iter().filter(|(run, _)| *run == record.job.run);
        let strays: Vec<Left> = strays.map(|(_, left)| left.clone()).collect();
        let left = record.left().into_iter().chain(strays);
        left.map(move |left| (record, left))
    };
    records.iter().flat_map(of).collect()
}

fn status_text(
    session: &Session,
    state: &State,
    (records, ended): (&[Record], &[Record]),
    left: &[(&Record, Left)],
    max: usize,
) -> String {
    let mut text = format!("[ash] session={}", session.id);
    text += &match (&state.expired, &state.current) {
        (Some(expired), None) => match &expired.cwd {
            Some(cwd) => format!(" expired\n{}\n", state.explain(expired, cwd)),
            None => " expired\n".to_owned(),
        },
        (_, Some(position)) => {
            let is_there = position.cwd.as_path().is_dir();
            let gone = if is_there { "" } else { " (gone)" };
            format!(
                " cwd={}{gone}{}\n",
                position.cwd.shown(),
                shown(&position.env)
            )
        }
        (None, None) => " cwd: the current directory, until 'ash use DIR'\n".to_owned(),
    };
    let named = state.slots.iter();
    let named = named.map(|(name, slot)| slot_text(name, slot));
    let lost = state.expired.iter().flat_map(|expired| &expired.slots);
    let lost = lost.map(|(name, dir)| format!("{name} {}", dir.shown()));
    let left = left.iter().map(|(record, left)| {
        let label = &record.job.place.label;
        let count = plural(left.members.len(), "process");
        let program = match &left.detached {
            Some(detached) => format!("{}, ", detached.name),
            None => String::new(),
        };
        let run = record.job.run;
        format!("#{run} {label} {count} ({program}pgid {})", left.group)
    });
    let jobs = jobs(records).map(|record| {
        let target = Target::new(&record.job, record.now());
        let time = output::duration(target.outcome.duration_ms);
        match target.outcome.status {
            Status::Running => {
                let silence = target.silence();
                let silence = silence.map_or(String::new(), |time| format!(" ({time})"));
                format!("{} running {time}{silence}", record.title())
            }
            _ => format!("{} {}", record.title(), target.end()),
        }
    });
    let runs = runs(records).map(|record| {
        let target = Target::new(&record.job, record.now());
        let command = record.job.script.source();
        let command = target.secrets.hide(&command).replace('\n', " ");
        // The end tells apart those that begin in the same way.
        let command = ard::budget::elide_middle(&command, COMMAND);
        format!(
            "#{} {} {} {command}",
            target.run,
            target.label,
            target.end()
        )
    });
    for (name, items) in [
        ("slots", named.collect()),
        ("unbound", lost.collect::<Vec<_>>()),
        ("jobs", jobs.collect()),
        ("left", left.collect()),
        ("runs", runs.collect()),
    ] {
        text += &output::list(name, &items, max.saturating_sub(text.chars().count()));
    }
    if let Some(latest) = ended.first() {
        let count = plural(ended.len(), "run");
        let log = ash(&format!("log {}", latest.job.run));
        let line = format!("older: {count} from before the last end, as in: {log}\n");
        if text.chars().count() + line.chars().count() <= max {
            text += &line;
        }
    }
    text
}
