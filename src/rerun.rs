//! A command that runs again: `ash again`, and what has changed when it fails
//! again.
//!
//! The unit is one failure: a line that is recognised as an error, with the
//! lines that belong to it. A test that has failed is one, however often its name
//! is printed. What only counts failures is none, but is shown as well. Nobody
//! knows whether the reader still sees what was printed before, so a report also
//! names every failure that is as it was.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::io;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::chosen::{self, Repeated, Rest};
use crate::failures::{Failed, Finder, Runner, is_told_by_script};
use crate::fold::{self, plural};
use crate::model::{Error, ErrorCode};
use crate::output::{Standing, Target};
use crate::protocol::{Job, Status};
use crate::record::Record;
use crate::results::Shown as Reasons;
use crate::secrets::Secrets;
use crate::session::{Id, Position, Session, Slot, State, workspace};
use crate::summary::{self, Summary};
use crate::targets::{Origin, Place, directory};
use crate::text::{ash, command_line, listed};
use crate::voice::name;

/// Runs that are looked at to find the same command.
const MAX_LOOKED_AT: usize = 200;
/// Longer logs are not compared. They would have to be held as a whole.
const MAX_LOG_BYTES: u64 = 16 << 20;
/// Lines after an error that belong to it, unless they are errors themselves.
const MAX_CONTEXT: usize = 12;
/// Lines shown of what follows a failure.
const MAX_REST: usize = 40;
/// Failures listed that were not seen again.
const MAX_GONE: usize = 20;
/// Lines listed that are new, but belong to no failure.
const MAX_OTHERS: usize = 10;
/// Runs listed if none can be repeated.
const MAX_LATEST: usize = 5;
/// Of a log, to see whether it is that of a test.
const MAX_END_BYTES: u64 = 256 << 10;
/// Lines listed that only count failures.
const MAX_SUMMARIES: usize = 10;
/// Characters shown of a line of a new failure, and of the line that stands for
/// a known one.
const MAX_LINE: usize = 300;
/// Up to so many characters, the lines of new failures are shown whole.
const MAX_NEW: usize = 4000;
const MAX_NAME: usize = 120;

/// Finds out for each target what has changed. Without that, its output is
/// shown.
pub fn compare_all(targets: &mut [Target], session: &Session) {
    let Ok(State { first_run, .. }) = session.state() else {
        return;
    };
    for target in targets {
        if target.standing() == Standing::Failed
            && !target.is_chosen
            && let Some(record) = session.load(target.run)
        {
            let secrets = &target.secrets;
            let changes = report(&record, session, first_run, secrets);
            target.changes = changes.ok().flatten();
        }
    }
}

/// What has changed since the last run of the same command. `None` if there is
/// nothing to compare with, or not for sure.
fn report(
    record: &Record,
    session: &Session,
    first_run: u64,
    secrets: &Secrets,
) -> io::Result<Option<String>> {
    let has_failed = |record: &Record| {
        record.outcome.status == Status::Exited && record.outcome.exit_code != Some(0)
    };
    if !has_failed(record) {
        return Ok(None);
    }
    // One that has been stopped or that went well says nothing about the
    // failures of this one.
    let Some(before) = before(record, session, first_run).filter(has_failed) else {
        return Ok(None);
    };
    let dir = record.job.place.dir.shown();
    let read = |record: &Record| Log::read(record.job.log.as_path(), secrets, &dir);
    let (Some(old), Some(new)) = (read(&before)?, read(record)?) else {
        return Ok(None);
    };
    Ok(Some(compare(&old, &new, before.job.run)))
}

/// The latest earlier run of the same command that has ended. Whoever goes on
/// after the end of a session has most likely not seen what was before.
fn before(record: &Record, session: &Session, first_run: u64) -> Option<Record> {
    let job = &record.job;
    let runs = session.runs().into_iter();
    let runs = runs.filter(|run| (first_run..job.run).contains(run));
    let mut records = runs.take(MAX_LOOKED_AT).filter_map(|run| session.load(run));
    let is_same = |other: &Record| {
        other.job.script == job.script
            && other.job.place.dir == job.place.dir
            && other.job.place.env == job.place.env
            && other.job.place.own_env == job.place.own_env
            // Whoever works in another workspace has not seen what this one has.
            && (other.job.caller == job.caller || other.job.caller.is_none())
    };
    records.find(|record| is_same(record) && !record.is_open())
}

// ----- ash again -----

/// What `ash again` repeats.
pub struct Chosen {
    /// The runs of one call. The script of each is what runs now.
    pub records: Vec<Record>,
    /// The steps that were left out, because they change something.
    pub without: Vec<String>,
    /// What else could have been meant.
    pub note: Option<String>,
}

/// How somebody says what to repeat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Which {
    /// The latest build, test or the like.
    Latest,
    /// The latest of those that ran in the directory with this name.
    In(String),
    /// This one, whatever it is.
    Run(Id),
}

/// The runs that `ash again` repeats, each with what is to run of it: that one as
/// it was, or all of the latest call since the session has begun that was a build, a
/// test or the like. An older one may belong to another task, and one from another
/// workspace to another agent.
///
/// Without a number, it goes on after a change. So whatever else has run since does
/// not count, and nothing that changes something happens twice. If tests ran in
/// several areas, nothing says where the change was, and those of another one could
/// pass without it.
pub fn chosen(which: &Which, session: &Session, state: &State) -> Result<Chosen, Error> {
    if let Which::Run(id) = which {
        return Ok(Chosen {
            records: vec![session.find(Some(id))?],
            without: Vec::new(),
            note: None,
        });
    }
    let wanted = match which {
        Which::In(name) => Some(state.slot(name)?),
        _ => None,
    };
    let latest = session.find(None)?.job.run;
    if latest < state.first_run {
        let message = format!(
            "nothing has run since the session has ended\nto repeat an earlier run: {}",
            again(latest)
        );
        return Err(Error::new(ErrorCode::NotFound, message));
    }
    // Those that were passed over, with whether they could have been meant.
    let mut others: Vec<(Record, bool)> = Vec::new();
    let mut elsewhere: Vec<Record> = Vec::new();
    let mut calls = calls(session, state.first_run);
    while let Some(records) = calls.next() {
        let mut records = records?;
        match &wanted {
            // Wherever it was called from
            Some(place) => {
                records.retain(|record| area(record, state) == Some(place.dir.as_path()));
            }
            None if !records.iter().any(|record| session.is_own(&record.job)) => {
                elsewhere.extend(records.pop());
                continue;
            }
            None => {}
        }
        let Some(last) = records.last() else {
            continue;
        };
        let run = last.job.run;
        let Rest { script, without } = match judge(last, session, state.first_run) {
            Judged::Known(rest) => rest,
            Judged::Possible => {
                others.extend(records.pop().map(|last| (last, true)));
                continue;
            }
            Judged::Nothing => {
                others.extend(records.pop().map(|last| (last, false)));
                continue;
            }
            Judged::Unclear(without) => {
                let without = listed(&without);
                let message = format!(
                    "#{run} changes something with {without}, and what is left of it without \
                     that is not clear\nto run all of it again, with the change: {}",
                    again(run)
                );
                return Err(Error::usage(message));
            }
        };
        if wanted.is_none() {
            let areas = areas(&records, calls, session, state);
            if !areas.is_empty() {
                return Err(Error::usage(choice(&areas, state)));
            }
        }
        if !without.is_empty() {
            for Record { job, .. } in &mut records {
                job.takes_stdin &= !chosen::takes_input(&job.script);
                job.script.clone_from(&script);
            }
        }
        let newer = others.iter().find(|(_, is_possible)| *is_possible);
        let note = newer.map(|(newer, _)| {
            format!(
                "newer, but not known as a build or a test: {}; to repeat it: {}",
                shown(newer),
                again(newer.job.run)
            )
        });
        return Ok(Chosen {
            records,
            without,
            note,
        });
    }
    let place = wanted.as_ref();
    let message = nothing_to_repeat(&others, elsewhere, session, place);
    Err(Error::new(ErrorCode::NotFound, message))
}

/// The calls since the session has begun, the latest first, each with its runs in
/// their order.
fn calls(session: &Session, first_run: u64) -> impl Iterator<Item = Result<Vec<Record>, Error>> {
    let runs = session.runs().into_iter();
    let mut runs = runs.take_while(move |run| *run >= first_run).peekable();
    std::iter::from_fn(move || {
        let last = match session.find(Some(&Id::Number(runs.next()?))) {
            Ok(last) => last,
            Err(error) => return Some(Err(error)),
        };
        // It has the number of its first run.
        let call = last.job.call;
        let mut records = vec![last];
        while let Some(run) = runs.next_if(|run| *run >= call) {
            let record = session.load(run);
            records.extend(record.filter(|record| record.job.call == call));
        }
        records.reverse();
        Some(Ok(records))
    })
}

/// What a run is to `ash again` without a number.
enum Judged {
    /// A build, a test or the like, with what is left of it.
    Known(Rest),
    /// Maybe one
    Possible,
    Nothing,
    /// What is left is not clear without these steps, which change something.
    Unclear(Vec<String>),
}

fn judge(record: &Record, session: &Session, first_run: u64) -> Judged {
    match chosen::repeated(&record.job.script) {
        Repeated::Known(rest) => Judged::Known(rest),
        // What `ash start` runs is a server most of the time.
        Repeated::Unknown(rest)
            if record.job.ready.is_none()
                && (has_run_before(record, &rest, session, first_run) || has_tested(record)) =>
        {
            Judged::Known(rest)
        }
        Repeated::Unknown(_) => Judged::Possible,
        Repeated::Nothing => Judged::Nothing,
        Repeated::Unclear(without) => Judged::Unclear(without),
    }
}

/// What a run was about: the innermost directory around it that has a name or is the
/// top of a repository. Without either, nothing says where the work ends.
fn area<'a>(record: &'a Record, state: &'a State) -> Option<&'a Path> {
    let dir = record.job.place.dir.as_path();
    let named = state.slots.values().map(|slot| slot.dir.as_path());
    let named = named.filter(|named| dir.starts_with(named));
    let around = named.chain(workspace(dir));
    around.max_by_key(|dir| dir.components().count())
}

/// The latest run of each area in which something ran that could be meant: those of
/// the call that was found, and of the older ones. None if that call was about all of
/// them.
fn areas(
    found: &[Record],
    older: impl Iterator<Item = Result<Vec<Record>, Error>>,
    session: &Session,
    state: &State,
) -> Vec<Record> {
    let is_new = |areas: &[Record], record: &Record| {
        let is_same = |other: &Record| area(other, state) == area(record, state);
        !areas.iter().any(is_same)
    };
    let mut areas: Vec<Record> = Vec::new();
    for record in found.iter().rev() {
        if is_new(&areas, record) {
            areas.push(record.clone());
        }
    }
    let known = areas.len();
    for mut records in older.flatten() {
        if !records.iter().any(|record| session.is_own(&record.job)) {
            continue;
        }
        records.retain(|record| is_new(&areas, record));
        let judged = records.last();
        let judged = judged.map(|last| judge(last, session, state.first_run));
        if !matches!(judged, Some(Judged::Known(_) | Judged::Unclear(_))) {
            continue;
        }
        for record in records.into_iter().rev() {
            if is_new(&areas, &record) {
                areas.push(record);
            }
        }
    }
    match areas.len() == known {
        true => Vec::new(),
        false => areas,
    }
}

/// Lets somebody choose one of the areas.
fn choice(areas: &[Record], state: &State) -> String {
    let lines = areas.iter().map(|record| {
        let place = &record.job.place;
        let is_it = |slot: &Slot| Some(slot.dir.as_path()) == area(record, state);
        let own = place.slot.as_ref();
        let own = own.filter(|name| state.slots.get(*name).is_some_and(is_it));
        let named = || state.slots.iter().find(|(_, slot)| is_it(slot));
        let name = own.or_else(|| named().map(|(name, _)| name));
        let command = match name {
            Some(name) => ash(&format!("@{name} again")),
            None => again(record.job.run),
        };
        format!("{command}  # as {} in {}", shown(record), place.dir.shown())
    });
    format!(
        "builds or tests ran in {} workspaces, and nothing says which one is meant\nto repeat the \
         latest of one:\n{}",
        areas.len(),
        lines.collect::<Vec<_>>().join("\n")
    )
}

fn again(run: u64) -> String {
    ash(&format!("again {run}"))
}

/// What it was, in one short line.
fn shown(record: &Record) -> String {
    let source = record.job.script.source().replace('\n', " ");
    let source = Secrets::of(&record.job.place).hide(&source).into_owned();
    let source = ard::budget::elide_middle(&source, MAX_NAME);
    format!("#{} {source}", record.job.run)
}

fn nothing_to_repeat(
    others: &[(Record, bool)],
    mut elsewhere: Vec<Record>,
    session: &Session,
    place: Option<&Place>,
) -> String {
    // Those of `ard` and `aed` say less than any other.
    let is_other = |(record, _): &&(Record, bool)| !chosen::is_all_theirs(&record.job.script);
    let mut latest: Vec<&(Record, bool)> = others.iter().filter(is_other).collect();
    // Of another workspace, only what could be meant.
    elsewhere.retain(|record| chosen::repeated(&record.job.script) != Repeated::Nothing);
    let mut seen = HashSet::new();
    elsewhere.retain(|Record { job, .. }| {
        seen.insert((job.script.source(), job.place.dir.shown().into_owned()))
    });
    elsewhere.truncate(MAX_LATEST);
    let best = latest.iter().find(|(_, is_possible)| *is_possible);
    let best = best.map(|(record, _)| record).or(elsewhere.first());
    let best = best.or(latest.first().map(|(record, _)| record));
    let Some(best) = best.map(|record| record.job.run) else {
        let own = |(record, _): &(Record, bool)| record.job.run;
        return match others.first().map(own) {
            Some(run) => format!(
                "only ard and aed have run so far, which are not repeated\nto run #{run} again all \
                 the same: {}",
                again(run)
            ),
            None => match place {
                Some(Place { label, dir, .. }) => {
                    format!(
                        "nothing has run in {} so far, which is '@{label}'",
                        dir.shown()
                    )
                }
                None => "nothing that can be repeated has run so far".to_owned(),
            },
        };
    };
    latest.truncate(MAX_LATEST);
    let mut text = match &session.caller {
        _ if let Some(Place { label, .. }) = place => {
            format!("no run in '@{label}' is known as a build, a test, a check or a linter")
        }
        Some(caller) if !elsewhere.is_empty() => format!(
            "no run from {} is known as a build, a test, a check or a linter",
            caller.shown()
        ),
        _ => "no run so far is known as a build, a test, a check or a linter".to_owned(),
    };
    let list = |title: &str, lines: Vec<String>| match lines.is_empty() {
        true => String::new(),
        false => format!("\n{title}{}", lines.join("\n        ")),
    };
    let own = latest.iter().map(|(record, _)| shown(record));
    text += &list("latest: ", own.collect());
    let others = elsewhere.iter().map(|record| {
        let dir = record.job.place.dir.shown();
        format!("{} in {dir}", shown(record))
    });
    text += &list("called from elsewhere:\n        ", others.collect());
    text + &format!("\nto run one of them again: {}", again(best))
}

/// Whether the same has run twice in this directory. Then somebody has repeated it on
/// purpose, such as with its number.
fn has_run_before(record: &Record, rest: &Rest, session: &Session, first_run: u64) -> bool {
    let is_same = |other: &Record| {
        let job = &other.job;
        job.place.dir == record.job.place.dir
            && (session.is_own(job) || job.caller == record.job.caller)
            && job.call != record.job.call
            && match chosen::repeated(&job.script) {
                Repeated::Unknown(other) => other.script == rest.script,
                _ => false,
            }
    };
    let runs = session.runs().into_iter();
    let runs = runs.filter(|run| (first_run..record.job.run).contains(run));
    let mut records = runs.take(MAX_LOOKED_AT).filter_map(|run| session.load(run));
    records.any(|other| is_same(&other))
}

/// Whether the output ends with what a test runner says when it is done, such as that
/// of a script with any name.
fn has_tested(record: &Record) -> bool {
    let end = fold::plain_end(record.job.log.as_path(), MAX_END_BYTES);
    end.is_ok_and(|(text, _)| text.lines().any(summary::is_of_tests))
}

/// Where a command runs again: in the same directory, with the variables that
/// its name or the session has now.
pub fn place(job: &Job, state: &State) -> Result<Place, Error> {
    let place = &job.place;
    let is_here = |current: &Position| current.cwd == place.dir;
    let now = match (place.origin, &place.slot) {
        (Origin::Slot, Some(name)) => {
            let shown = place.dir.shown();
            let why = |now: &str| {
                let args = [
                    "run".to_owned(),
                    "-C".to_owned(),
                    shown.clone().into_owned(),
                ];
                let args = args.into_iter().chain(job.script.words());
                let command = ash(&command_line(&args.collect::<Vec<_>>()));
                format!(
                    "#{} ran in {shown} as '{name}', {now}\nto run it there: {command}",
                    job.run
                )
            };
            let slot = state.slots.get(name);
            match slot {
                // The directory itself, or one below it as in `@api/src`
                Some(slot) if place.dir.as_path().starts_with(slot.dir.as_path()) => {
                    let rest = place.dir.as_path().strip_prefix(slot.dir.as_path());
                    state.slot(name)?.within(rest.unwrap_or(Path::new("")))
                }
                Some(slot) => {
                    let now = format!("which now stands for {}", slot.dir.shown());
                    Err(Error::new(ErrorCode::Slot, why(&now)))
                }
                None => Err(Error::new(ErrorCode::Slot, why("a name that is gone"))),
            }
        }
        (Origin::Session, _) if state.current().is_some_and(is_here) => {
            state.place(place.dir.as_path())
        }
        _ => directory(place.dir.as_path(), Path::new("/")).map(|_| place.clone()),
    }?;
    let own_env = place.own_env.clone();
    Ok(Place { own_env, ..now })
}

// ----- What has changed -----

fn compare(old: &Log, new: &Log, before: u64) -> String {
    let twins = twins(old, new);
    let (mut changed, mut same) = (Vec::new(), Vec::new());
    for (failure, twin) in new.failures.iter().zip(&twins) {
        // What follows may hold the values that were compared.
        let differs = |line: &Line| !old.seen.contains(&line.key);
        let has_lost = |line: &Line| !new.seen.contains(&line.key);
        match twin.map(|at| &old.failures[at]) {
            Some(twin) if twin.says_the_same(failure) => {
                match failure.rest.iter().any(differs) || twin.rest.iter().any(has_lost) {
                    true => changed.push(failure.with_rest(differs)),
                    false => same.push(failure.title()),
                }
            }
            _ => changed.push(failure.whole()),
        }
    }
    let has_twin: HashSet<usize> = twins.into_iter().flatten().collect();
    let gone: Vec<String> = old
        .failures
        .iter()
        .enumerate()
        .filter(|(at, failure)| {
            // One that has only changed is among the new ones.
            !has_twin.contains(at)
                && (failure.test.is_some() || !new.seen.contains(&failure.key[0]))
        })
        .map(|(_, failure)| failure.title())
        .collect();

    let mut text = format!(
        "[{}] same command as #{before}: {} new, {} unchanged, {} not seen this time; {}\n",
        name(),
        changed.len(),
        same.len(),
        gone.len(),
        plural(new.total, "line")
    );
    if !changed.is_empty() {
        text += "new:\n";
        // What is new may stand at the end of a long line.
        let chars: usize = changed
            .iter()
            .flatten()
            .map(|line| line.chars().count())
            .sum();
        let width = if chars <= MAX_NEW {
            usize::MAX
        } else {
            MAX_LINE
        };
        for line in changed.iter().flatten() {
            text += &fold::cut(line, width);
            text.push('\n');
        }
    }
    // They may count one more than were found.
    let (as_before, summaries): (Vec<&Line>, Vec<&Line>) = new
        .summaries
        .iter()
        .partition(|line| old.seen.contains(&line.key));
    let texts = |lines: Vec<&Line>| -> Vec<String> {
        lines.into_iter().map(|line| line.text.clone()).collect()
    };
    if !summaries.is_empty() {
        text += "summary, which has changed:\n";
        text += &list(&texts(summaries), MAX_SUMMARIES);
    }
    // A tool may report a failure in a form that nobody knows.
    let others = new.others.iter();
    let others = others.filter(|line| !old.seen.contains(&line.key));
    let others: Vec<String> = others.map(|line| line.text.clone()).collect();
    if !others.is_empty() {
        text += "new, but not recognised as an error:\n";
        text += &list(&others, MAX_OTHERS);
    }
    if !same.is_empty() {
        let _ = writeln!(text, "unchanged since #{before}, first line of each:");
        text += &list(&same, usize::MAX);
    }
    if !gone.is_empty() {
        text += "not seen this time (fixed, or not reached):\n";
        text += &list(&gone, MAX_GONE);
    }
    if !as_before.is_empty() {
        let _ = writeln!(text, "summary, as in #{before}:");
        text += &list(&texts(as_before), MAX_SUMMARIES);
    }
    text
}

/// For each failure the one of the last time: first those that say the same, then
/// those of the same test.
fn twins(old: &Log, new: &Log) -> Vec<Option<usize>> {
    let mut known: HashMap<(&Option<Test>, &[String]), VecDeque<usize>> = HashMap::new();
    for (at, failure) in old.failures.iter().enumerate() {
        let key = (&failure.test, &failure.key[..]);
        known.entry(key).or_default().push_back(at);
    }
    let mut twins: Vec<Option<usize>> = Vec::new();
    for failure in &new.failures {
        let found = known.get_mut(&(&failure.test, &failure.key[..]));
        twins.push(found.and_then(VecDeque::pop_front));
    }
    let taken: HashSet<usize> = twins.iter().copied().flatten().collect();
    let mut left: HashMap<&Test, VecDeque<usize>> = HashMap::new();
    for (at, failure) in old.failures.iter().enumerate() {
        if let Some(test) = failure.test.as_ref().filter(|_| !taken.contains(&at)) {
            left.entry(test).or_default().push_back(at);
        }
    }
    for (failure, twin) in new.failures.iter().zip(&mut twins) {
        if let Some(test) = failure.test.as_ref().filter(|_| twin.is_none()) {
            *twin = left.get_mut(test).and_then(VecDeque::pop_front);
        }
    }
    twins
}

/// One line for each, and equal ones only once.
fn list(lines: &[String], max: usize) -> String {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for line in lines {
        let line = line.trim();
        let place = *places.entry(line).or_insert(counts.len());
        match counts.get_mut(place) {
            Some((_, count)) => *count += 1,
            None => counts.push((line, 1)),
        }
    }
    let mut text = String::new();
    for (line, count) in counts.iter().take(max) {
        let times = match count {
            1 => String::new(),
            count => format!(" [{}: {count} times]", name()),
        };
        let _ = writeln!(text, "  {}{times}", fold::cut(line, MAX_NAME));
    }
    if let Some(more) = counts.len().checked_sub(max).filter(|more| *more > 0) {
        let _ = writeln!(text, "  [{}: {more} more]", name());
    }
    text
}

// ----- Failures in a log -----

struct Log {
    failures: Vec<Failure>,
    /// Lines that only say how many failures there are, or where.
    summaries: Vec<Line>,
    /// Lines that belong to none of them, apart from tests that have passed.
    others: Vec<Line>,
    /// Every line, in the form in which lines are compared.
    seen: HashSet<String>,
    total: usize,
}

#[derive(Default)]
struct Failure {
    lines: Vec<String>,
    /// The same lines, in the form in which they are compared.
    key: Vec<String>,
    /// What follows until the next failure or the next test. It is not sure
    /// whether that belongs to this one.
    rest: Vec<Line>,
    /// Whether it starts with the name of a test. Then every error up to the
    /// next border belongs to it.
    has_heading: bool,
    /// The number of its first line.
    at: usize,
    test: Option<Test>,
    /// Other lines that name the same test, such as the list at the end.
    also: Vec<Line>,
}

/// A test that has failed. Several can have the same name.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Test {
    runner: Runner,
    name: String,
    /// Whether what it has to say stands in the lines of the failure.
    has_details: bool,
}

struct Line {
    text: String,
    key: String,
}

impl Failure {
    /// The line that stands for it: the first one, unless that is the same for
    /// every error in Python, or has only a part of the name.
    fn title(&self) -> String {
        if let Some(test) = &self.test
            && (!self.lines[0].contains(&test.name) || test.runner == Runner::Pytest)
        {
            // The list of pytest says the most in one line.
            let is_listed = |line: &&Line| line.text.starts_with(&format!("FAILED {}", test.name));
            if let Some(line) = self.also.iter().find(is_listed) {
                return line.text.clone();
            }
            if self.lines[0].contains(&test.name) {
                return self.lines[0].clone();
            }
            let whole = self.also.iter().find(|line| line.text.contains(&test.name));
            return whole.map_or(&test.name, |line| &line.text).clone();
        }
        let is_general = self.lines[0].trim_start().starts_with("Traceback (");
        let last = self.lines.last().filter(|_| is_general);
        self.result()
            .unwrap_or_else(|| last.unwrap_or(&self.lines[0]).clone())
    }

    /// `test a ... FAILED` for `---- a stdout ----`
    fn result(&self) -> Option<String> {
        let name = self.lines[0].strip_prefix("---- ")?;
        let name = name.strip_suffix(" stdout ----")?;
        Some(format!("test {name} ... FAILED"))
    }

    fn says_the_same(&self, other: &Self) -> bool {
        let has_details = self.test.as_ref().is_none_or(|test| test.has_details);
        let also = |failure: &Self| -> Vec<String> {
            let keys = failure.also.iter().map(|line| line.key.clone());
            keys.collect()
        };
        self.key == other.key && (has_details || also(self) == also(other))
    }

    /// Its lines, and the one with its whole name if that is not among them.
    fn whole(&self) -> Vec<String> {
        let mut lines = self.lines.clone();
        if let Some(test) = &self.test {
            let title = self.title();
            let is_there = |line: &String| *line == title || line.contains(&test.name);
            // All that is said of it may stand in the others.
            let also = self.also.iter().map(|line| line.text.clone());
            let also: Vec<String> = also.filter(|_| !test.has_details).collect();
            lines.extend(also);
            if !lines.iter().any(is_there) {
                lines.push(title);
            }
        }
        lines
    }

    /// Its lines, and those after it up to the last one that differs.
    fn with_rest(&self, differs: impl Fn(&Line) -> bool) -> Vec<String> {
        let end = self.rest.iter().rposition(&differs).map_or(0, |at| at + 1);
        let end = if end == 0 { self.rest.len() } else { end };
        let rest = &self.rest[..end];
        let chosen: Vec<&Line> = match rest.len() <= MAX_REST {
            true => rest.iter().collect(),
            false => rest.iter().filter(|line| differs(line)).collect(),
        };
        let more = chosen.len().saturating_sub(MAX_REST);
        let chosen = chosen.iter().take(MAX_REST).map(|line| line.text.clone());
        let mut lines: Vec<String> = self.whole().into_iter().chain(chosen).collect();
        if more > 0 {
            lines.push(format!("[{}: {} left out]", name(), plural(more, "line")));
        }
        lines
    }

    fn starts_with(&self, start: &str) -> bool {
        self.lines[0].trim_start().starts_with(start)
    }

    /// Takes over what stands before the name of a test, as Go prints it.
    fn take_before(&mut self, before: Vec<Self>) {
        for failure in before {
            self.lines.extend(failure.lines);
            self.key.extend(failure.key);
            for line in failure.rest {
                self.lines.push(line.text);
                self.key.push(line.key);
            }
        }
    }
}

/// What the next line of a log belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The last failure.
    Failure,
    /// What follows it.
    Rest,
    /// Something that has nothing to do with it, such as another test.
    Other,
}

impl Log {
    /// `None` if the log is too long, no text, or without a line that is
    /// recognised as an error and says what has failed.
    fn read(path: &Path, secrets: &Secrets, dir: &str) -> io::Result<Option<Self>> {
        let Some(mut lines) = fold::judged_lines(path, secrets, MAX_LOG_BYTES)? else {
            return Ok(None);
        };
        let total = lines.len();
        // Another value may only stand in a result file.
        for reason in Reasons::load(path, secrets).iter().rev() {
            let more = reason.text.lines().map(|line| (line.to_owned(), false));
            let end = reason.end.min(lines.len());
            lines.splice(end..end, more);
        }
        let mut finder = Finder::default();
        for (at, (text, _)) in lines.iter().enumerate() {
            finder.take(at, text);
        }
        let (tests, named) = finder.finish_with_lines();
        let mut log = Self {
            failures: Vec::new(),
            summaries: Vec::new(),
            others: Vec::new(),
            seen: HashSet::new(),
            total,
        };
        let (mut part, mut has_gap, mut context) = (Part::Other, false, 0);
        // The failures from here on belong to the test of Go that runs.
        let mut from = None;
        for (at, (text, is_error)) in lines.into_iter().enumerate() {
            if text.trim().is_empty() {
                has_gap = true;
                continue;
            }
            let has_gap = std::mem::take(&mut has_gap);
            let key = comparable(&text, dir);
            log.seen.insert(key.clone());
            if text == RUST_NOTE {
                continue;
            }
            if let Some(summary) = summary::of(&text) {
                part = Part::Other;
                if summary == Summary::Result {
                    log.summaries.push(Line { text, key });
                }
                continue;
            }
            let is_heading = HEADING.is_match(&text);
            let is_named = named.contains_key(&at);
            // Bun names a test after what it has to say, and has no other word for it.
            let is_bun = named
                .get(&at)
                .is_some_and(|test| tests[*test].runner == Runner::Bun);
            let is_error = is_error || is_heading || is_bun;
            let is_border = is_heading || BORDER.is_match(&text);
            if text.starts_with("=== RUN ") {
                from = Some(log.failures.len());
            } else if GO_PASSED.is_match(&text)
                && let Some(from) = from.take()
            {
                // What a test has said that went well.
                for failure in log.failures.split_off(from.min(log.failures.len())) {
                    let lines = failure.lines.into_iter().zip(failure.key);
                    let lines = lines.map(|(text, key)| Line { text, key });
                    log.others.extend(lines.chain(failure.rest));
                }
            }
            let last = log.failures.last_mut();
            if is_error {
                let fits = |last: &Failure| match part {
                    // Each of them stands for a failure of its own.
                    _ if !last.has_heading && is_told_by_script(&text) => false,
                    Part::Failure => last.has_heading || !last.is_like(&text, &key),
                    Part::Rest => last.has_heading,
                    Part::Other => false,
                };
                match last.filter(|last| !is_border && !is_named && fits(last)) {
                    Some(last) => {
                        // What stands between them belongs to it too.
                        for line in last.rest.drain(..) {
                            last.lines.push(line.text);
                            last.key.push(line.key);
                        }
                        last.lines.push(text);
                        last.key.push(key);
                    }
                    None => {
                        let mut failure = Failure {
                            lines: vec![text],
                            key: vec![key],
                            has_heading: is_heading,
                            at,
                            ..Failure::default()
                        };
                        if failure.starts_with("--- FAIL: ")
                            && let Some(from) = from.take()
                        {
                            let from = from.min(log.failures.len());
                            failure.take_before(log.failures.split_off(from));
                        }
                        let before = log.failures.last();
                        if is_bun && before.is_some_and(|before| !named.contains_key(&before.at)) {
                            failure.take_before(log.failures.split_off(log.failures.len() - 1));
                        }
                        log.failures.push(failure);
                    }
                }
                context = 0;
                // What follows only belongs to the line where a test says why.
                let is_other = named.get(&at).is_some_and(|test| tests[*test].line != at);
                part = match (is_border || is_other) && !is_heading {
                    _ if is_bun => Part::Other,
                    true => Part::Rest,
                    false => Part::Failure,
                };
                continue;
            }
            if is_border {
                part = Part::Other;
            } else if part == Part::Failure && (has_gap || context == MAX_CONTEXT) {
                part = Part::Rest;
            }
            match (part, last) {
                (Part::Failure, Some(last)) => {
                    context += 1;
                    last.lines.push(text);
                    last.key.push(key);
                }
                (Part::Rest, Some(last)) => last.rest.push(Line { text, key }),
                _ if !is_border => log.others.push(Line { text, key }),
                _ => {}
            }
        }
        log.name(&tests, &named);
        log.drop_repeats();
        Ok((!log.failures.is_empty()).then_some(log))
    }

    /// Makes one failure of all that name the same test.
    fn name(&mut self, tests: &[Failed], named: &HashMap<usize, usize>) {
        let is_best = |failure: &Failure| {
            let index = named.get(&failure.at);
            index.is_some_and(|index| tests[*index].line == failure.at)
        };
        let all = std::mem::take(&mut self.failures);
        let mut best: HashMap<usize, usize> = HashMap::new();
        for (at, failure) in all.iter().enumerate() {
            if let Some(index) = named.get(&failure.at) {
                let known = best.entry(*index).or_insert(at);
                if is_best(failure) {
                    *known = at;
                }
            }
        }
        let mut also: HashMap<usize, Vec<Line>> = HashMap::new();
        let mut places: HashMap<usize, usize> = HashMap::new();
        for (at, mut failure) in all.into_iter().enumerate() {
            let index = named.get(&failure.at).copied();
            if let Some(index) = index {
                if best[&index] != at {
                    let mut lines = failure.lines.into_iter().zip(failure.key);
                    let mut line = || lines.next().map(|(text, key)| Line { text, key });
                    also.entry(index).or_default().extend(line());
                    // Most often what is said at the best place as well
                    let more = std::iter::from_fn(line);
                    self.others.extend(more.chain(failure.rest));
                    continue;
                }
                let test = &tests[index];
                failure.test = Some(Test {
                    runner: test.runner,
                    name: test.name.clone(),
                    has_details: test.has_details,
                });
                places.insert(index, self.failures.len());
            }
            self.failures.push(failure);
        }
        for (index, lines) in also {
            self.failures[places[&index]].also = lines;
        }
        // One that is only named in the list at the end of `cargo test`.
        for (index, test) in tests.iter().enumerate() {
            if places.contains_key(&index) || test.runner != Runner::Cargo {
                continue;
            }
            let has_name = |line: &String| {
                let mut words = line.split([' ', '\'', '(', ')']);
                words.any(|word| word == test.name)
            };
            let mut unnamed = self.failures.iter_mut();
            let found = unnamed
                .find(|failure| failure.test.is_none() && failure.lines.iter().any(has_name));
            let test = Test {
                runner: test.runner,
                name: test.name.clone(),
                has_details: test.has_details,
            };
            let line = format!("test {} ... FAILED", test.name);
            match found {
                Some(found) => found.test = Some(test),
                None => self.failures.push(Failure {
                    key: vec![line.clone()],
                    lines: vec![line],
                    at: tests[index].line,
                    test: Some(test),
                    ..Failure::default()
                }),
            }
        }
    }

    /// Takes out what is only there because of another failure, and names no
    /// other one.
    fn drop_repeats(&mut self) {
        let all = std::mem::take(&mut self.failures);
        // The first failure that has each line
        let mut first: HashMap<String, usize> = HashMap::new();
        for (at, failure) in all.iter().enumerate() {
            for key in &failure.key {
                first.entry(key.clone()).or_insert(at);
            }
        }
        let repeats = (0..all.len()).map(|at| is_repeat(&all, at, &first));
        let repeats: Vec<bool> = repeats.collect();
        for (at, (mut failure, is_repeat)) in all.into_iter().zip(repeats).enumerate() {
            if !is_repeat {
                self.failures.push(failure);
                continue;
            }
            // Of Gradle, the second line says which task it was.
            let is_title = failure.starts_with("* What went wrong:");
            // Another error may follow it, or the same ones once more.
            let own = if is_title { 3 } else { 1 };
            let more = failure.lines.split_off(own).into_iter();
            let more = more.zip(failure.key.split_off(own));
            let (lines, key): (Vec<_>, Vec<_>) = more.filter(|(_, key)| first[key] == at).unzip();
            match lines.iter().any(|line| fold::is_error(line)) {
                true => self.failures.push(Failure {
                    lines,
                    key,
                    rest: failure.rest,
                    at: failure.at + own,
                    ..Failure::default()
                }),
                false => {
                    let lines = lines.into_iter().zip(key);
                    let lines = lines.map(|(text, key)| Line { text, key });
                    self.others.extend(lines.chain(failure.rest));
                }
            }
            let line = usize::from(is_title);
            self.summaries.push(Line {
                text: failure.lines.swap_remove(line),
                key: failure.key.swap_remove(line),
            });
        }
        // What a list says of a test stands above, where its lines are.
        let tests = self
            .failures
            .iter()
            .filter(|failure| failure.test.is_some());
        let said: HashSet<&String> = tests.flat_map(|failure| &failure.lines).collect();
        let is_new = |line: &Line| {
            if said.contains(&line.text) {
                return false;
            }
            let listed = MAVEN_LISTED.captures(&line.text);
            let listed = listed.as_ref().and_then(|found| found.name("text"));
            let text = match listed {
                Some(text) => Some(text.as_str()),
                // The reason that Vitest prints below a cross
                None => line.text.trim_start().strip_prefix("→ "),
            };
            text.is_none_or(|text| !said.iter().any(|line| line.contains(text)))
        };
        self.summaries.retain(is_new);
        self.others.retain(is_new);
    }
}

/// Only stands below the first panic of a program, whichever test that is.
const RUST_NOTE: &str =
    "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace";

/// Whether this one only tells that others have failed, and they are there.
fn is_repeat(all: &[Failure], at: usize, first: &HashMap<String, usize>) -> bool {
    let failure = &all[at];
    let line = &*failure.lines[0];
    let is_test = |other: &Failure| other.test.is_some();
    if let Some(name) = MAVEN_LISTED.captures(line) {
        // `HostTest.amount:7 ...` for the test `com.x.HostTest.amount`
        let name = format!(".{}", &name["name"]);
        return all[..at].iter().any(|other| {
            let test = other.test.as_ref();
            test.is_some_and(|test| {
                let whole = test.name.split(['(', '{', '[']).next().unwrap_or_default();
                test.runner == Runner::Maven && format!(".{whole}").ends_with(&name)
            })
        });
    }
    if line.starts_with("* What went wrong:") {
        // The title, the task, and this
        let reason = failure.lines.get(2);
        return reason.is_some_and(|line| IS_ABOVE.is_match(line)) && at > 0;
    }
    if GO_PACKAGE.is_match(line) {
        let before = all[..at].iter().rev();
        let mut own = before.take_while(|other| !GO_PACKAGE.is_match(&other.lines[0]));
        return own.any(|other| is_test(other) || PLACE.is_match(&other.key[0]));
    }
    if JEST_FILE.is_match(line) {
        // Its tests follow.
        return all.get(at + 1).is_some_and(is_test);
    }
    if line.starts_with("[ERROR] ") && failure.test.is_none() {
        // Maven repeats the errors of the compiler.
        return first[&failure.key[0]] < at;
    }
    false
}

impl Failure {
    /// Whether the line looks like the one that this failure starts with, as in
    /// a list of errors. Then it stands for another one.
    fn is_like(&self, text: &str, key: &str) -> bool {
        let first = |key: &str| key.split(' ').next().unwrap_or_default().to_owned();
        let indent = |text: &str| text.len() - text.trim_start().len();
        let (own, other) = (first(&self.key[0]), first(key));
        // pytest starts every line of an explanation with it.
        let is_same = own == other && own != "E";
        let is_place = |word: &str| PLACE.is_match(word);
        (is_same || is_place(&own) && is_place(&other)) && indent(&self.lines[0]) == indent(text)
    }
}

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("the pattern is valid")
}

/// The name of a test that has failed, before what it has to say.
static HEADING: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"^(?:---- .+ ----$|_{3,} .+ _{3,}$|\s*● |not ok |\s*--- FAIL: |(?:FAIL|ERROR): \w+ \(|\s*\d+\) ",
        // Gradle, Vitest, Maven
        r"|[^\s>].* > .+ FAILED$|\s*FAIL\s+\S.* > |\[ERROR\] .* <<< (?:FAILURE|ERROR)!$)",
    ))
});

/// Where a failure ends: results of tests, and lines between parts of a log.
static BORDER: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"^(?:test .* \.\.\. |test result: |failures:$|ok\s|(?:PASS|FAIL|FAILED)\b|=== |={5,}",
        r"|\s*--- |\s*[✓✔✕✗✘√×] |[= ]*\d+ (?:tests? )?(?:failed|passed|failing|passing)|Ran \d",
        // Gradle, Maven
        r"|\d+ tests? completed\b|BUILD (?:FAILED|SUCCESSFUL)\b|FAILURE: |> Task |\[\w+\] (?:Tests run|Results|BUILD)\b)",
    ))
});

/// Go: the result of a package, whose tests stand before it.
static GO_PACKAGE: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^FAIL\t\S+(?:\t[\d.]+s| \[(?:build|setup) failed\])$"));
static GO_PASSED: LazyLock<Regex> = LazyLock::new(|| regex(r"^--- (?:PASS|SKIP): "));

/// Jest: the file whose tests follow.
static JEST_FILE: LazyLock<Regex> = LazyLock::new(|| regex(r"^\s*FAIL \S+(?: \([\d.]+ m?s\))?$"));

/// Maven: a test in the list at the end of a module.
static MAVEN_LISTED: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^\[ERROR\] {2,}(?P<name>[\w$]+\.[\w$]+)(?::\d+|->| »)(?: (?P<text>\S.*))?")
});

/// Gradle: the reason why a task has failed stands in its output.
static IS_ABOVE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"^\s*> (?:There were failing tests\b|Compilation (?:failed; see|error\. See)\b)")
});

/// The start of `src/a.rs:N: ...`, once it can be compared.
static PLACE: LazyLock<Regex> = LazyLock::new(|| regex(r"^\S+\.\w+(?::N|\(N)"));

// ----- What counts as the same -----

/// A line without what is different in each run although nothing has changed:
/// line numbers, times, addresses, numbers of threads and temporary paths.
/// Every other difference counts.
fn comparable(line: &str, dir: &str) -> String {
    let mut text = line.replace(dir, ".");
    if TEMPORARY.is_match(&text) {
        let name = |found: &Captures| match found.name("name") {
            Some(name) => format!("TMP/{}", name.as_str()),
            None => "TMP".to_owned(),
        };
        text = TEMPORARY.replace_all(&text, name).into_owned();
    }
    // Most lines have nothing of all this.
    if text.contains(|c: char| c.is_ascii_digit()) {
        for (pattern, by) in &*VARIABLE {
            if let std::borrow::Cow::Owned(changed) = pattern.replace_all(&text, *by) {
                text = changed;
            }
        }
        if TIMES.is_match(&text) {
            text = TIME.replace_all(&text, "TIME").into_owned();
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Below a folder with a name that is new each time, the name of a file still
/// tells something.
static TEMPORARY: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r#"(?:/private)?(?:/var)?/(?:tmp|folders)(?:/[^\s/:'"`),]+)+?(?:/(?P<name>[^\s/:'"`),]+\.[A-Za-z]{1,5}))?(?P<end>$|[\s:'"`),])"#,
    )
});

static VARIABLE: LazyLock<Vec<(Regex, &str)>> =
    LazyLock::new(|| {
        let time = r"\d+(?:\.\d+)?\s?(?:ns|µs|us|ms|s|m|secs?|seconds?|milliseconds|minutes?)\b";
        [
        (r"\b0x[0-9a-fA-F]+", "0xN"),
        // A time at the start, as in most logs of servers
        (
            r"^(\W?)(?:\d{4}[-/]\d\d[-/]\d\d[T ])?\d\d:\d\d:\d\d(?:[.,]\d+)?(?:Z|[+-]\d\d:?\d\d)?",
            "${1}WHEN",
        ),
        (r"(\bthread '[^']*') \(\d+\)", "$1 (N)"),
        (r"\b(goroutine|[Tt]hread[- #]|tid[ =:])\s?\d+\b", "${1}N"),
        // Of a list, and how far the tests are
        (r"^(\s*not ok) \d+\b", "$1 N"),
        (r"^\s*\d+\) ", "N) "),
        (r"(\.py::.*) \[ *\d+%\]$", "$1 [N%]"),
        (r"^\[gw\d+\] \[ *\d+%\]", "[gwN]"),
        (
            &format!(r"^(\s*[A-Z][A-Za-z-]+) +\[ *{time}\](?: +\([ \d]+/\d+\))?"),
            "$1 [TIME]",
        ),
        (&format!(r"^(\[(?:INFO|ERROR)\] .*) \[ *{time}\]$"), "$1 [TIME]"),
        (&format!(r"\b(Time elapsed:) {time}"), "$1 TIME"),
        (&format!(r"^(\(fail\) .*) \[{time}\]$"), "$1 [TIME]"),
        // `a.rs:3:5`, `a.ts(3,5)`, `line 3`, `3:5 error`, `3 | let x`
        (r"(\.[A-Za-z]\w*):\d+(?::\d+)?\b", "$1:N"),
        (r"(\.[A-Za-z]\w*)\(\d+(?:, ?\d+)?\)", "$1(N)"),
        (r"\b([Ll]ine) \d+\b", "$1 N"),
        (r"\b(duration_ms\W+)\d+(?:\.\d+)?", "${1}N"),
        (r"^\s*\d+:\d+(\s)", "N:N$1"),
        (r"^(\s*>?)\s*\d+ *\|", "$1 |"),
        // Only where it says how long something took, not in a comparison
        (&format!(r"\((?:in )?{time}\)"), "(TIME)"),
        (&format!(r"\b(in|after|took) {time}"), "$1 TIME"),
        (&format!(r"\t{time}$"), "\tTIME"),
        (&format!(r"^(\s*[✓✔✕✗✘√×❯] .*) {time}$"), "$1 TIME"),
        // Vitest: `Duration  142ms (tests 44%, import 29%)`, in any order
        (&format!(r"^\s*Duration +{time} \(.*%.*\)$"), "Duration"),
    ]
    .map(|(pattern, by)| (regex(pattern), by))
    .into()
    });

/// Lines that are only about times, such as `Time: 0.5 s, estimated 1 s`.
static TIMES: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^\s*(?i:time|duration|finished|ran|real|user|sys)\b"));

static TIME: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"\b(?:\d+m)?\d+(?:\.\d+)?\s?(?:ns|µs|us|ms|s|m|secs?|seconds?|minutes?)\b")
});

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_varies_by_itself_is_ignored() {
        for (one, other) in [
            ("src/a.rs:3:5: no", "src/a.rs:40:15: no"),
            (
                "thread 'x' (12) panicked at a.rs:1:1:",
                "thread 'x' (9) panicked at a.rs:1:2:",
            ),
            ("--- FAIL: TestX (0.00s)", "--- FAIL: TestX (1.25s)"),
            ("FAIL\tpkg\t0.005s", "FAIL\tpkg\t1.2s"),
            ("2 failed in 0.12s", "2 failed in 11.02s"),
            ("at 0x7ffe01", "at 0x7ffe99"),
            ("open /tmp/tmpab12/x.json: no", "open /tmp/tmpzz/x.json: no"),
            (
                "in /private/var/folders/a1/b2/T/x1",
                "in /private/var/folders/a1/b2/T/y2",
            ),
            (
                "  File \"a.py\", line 3, in f",
                "  File \"a.py\", line 12, in f",
            ),
            ("  9 |   let x", " 10 |   let x"),
            (
                "2026-01-02T03:04:05.1Z ERROR x",
                "2026-01-02T03:05:05.7Z ERROR x",
            ),
            ("/repo/a: no", "./a: no"),
            (
                "Duration  312ms (setup 3ms)",
                "Duration  300ms (setup 10ms)",
            ),
        ] {
            let comparable = |line| comparable(line, "/repo");
            assert_eq!(comparable(one), comparable(other));
        }
        for (one, other) in [
            ("  left: 3", "  left: 4"),
            ("  left: 3s", "  left: 4s"),
            ("assert 30ms == 31ms", "assert 30ms == 32ms"),
            ("expected (3, 4)", "expected (3, 5)"),
            ("test a ... FAILED", "test b ... FAILED"),
            ("listens on 127.0.0.1:80", "listens on 127.0.0.1:81"),
            ("2 failed in 0.12s", "3 failed in 0.12s"),
            ("open /tmp/tmpab12/x.json", "open /tmp/tmpab12/y.json"),
            ("/repo/a: no", "/repo/b: no"),
        ] {
            let comparable = |line| comparable(line, "/repo");
            assert_ne!(comparable(one), comparable(other));
        }
    }
}
