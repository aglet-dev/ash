//! What a call prints: text for people and agents, or one JSON object.

use std::io;
use std::path::PathBuf;

use serde::Serialize;

use crate::fold::{self, Body, Kind, plural};
use crate::protocol::{Job, Masked, Outcome, Status};
use crate::text::{ash, ash_words};

/// A longer note is cut, such as one with a whole command line.
const MAX_NOTE: usize = 600;
/// Failed targets that the summary names.
const MAX_NAMED: usize = 20;

/// One target of a call, once its command has ended.
#[derive(Debug, Clone)]
pub struct Target {
    pub run: u64,
    pub label: String,
    /// The name that the directory is bound to.
    pub slot: Option<String>,
    /// The name of a job in the background.
    pub job: Option<String>,
    /// The whole path.
    pub dir: String,
    pub log: PathBuf,
    pub outcome: Outcome,
    /// The limit that it was given.
    pub timeout_ms: Option<u64>,
    /// Shown for a run that was not started by this call.
    pub command: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub target: usize,
    pub total: usize,
}

/// The exit code of the call: that of the first target in the order of the
/// command line that has not succeeded.
pub fn exit_code(targets: &[Target], signal: Option<i32>) -> i32 {
    let failed = targets.iter().find(|target| !target.outcome.is_ok());
    failed.map_or(0, |target| code(&target.outcome, signal))
}

fn code(outcome: &Outcome, signal: Option<i32>) -> i32 {
    use crate::model::exit;
    match (outcome.status, outcome.exit_code, signal) {
        (Status::Interrupted, _, Some(signal)) => exit::SIGNAL_BASE + signal,
        (_, Some(code), _) => code,
        _ => exit::FAILURE,
    }
}

// ----- Text -----

impl Target {
    pub fn new(job: &Job, outcome: Outcome) -> Self {
        Self {
            run: job.run,
            label: job.place.label.clone(),
            slot: job.place.slot.clone(),
            job: job.name.clone(),
            dir: job.place.dir.shown().into_owned(),
            log: job.log.clone().into(),
            outcome,
            timeout_ms: job.timeout_ms,
            command: None,
        }
    }

    /// `[api] #12 /repo/api exit=101 (3.2s)`
    pub fn header(&self) -> String {
        let Self {
            run, label, dir, ..
        } = self;
        let end = self.end();
        let took = match self.outcome.status {
            Status::Queued | Status::Lost => String::new(),
            _ => format!(" ({})", duration(self.outcome.duration_ms)),
        };
        format!("[{label}] #{run} {dir} {end}{took}")
    }

    /// `exit=101`, or what took its place.
    pub fn end(&self) -> String {
        let outcome = &self.outcome;
        match outcome.status {
            Status::Exited => format!("exit={}", outcome.exit_code.unwrap_or_default()),
            Status::Signaled => {
                format!("signal={}", outcome.signal.as_deref().unwrap_or("unknown"))
            }
            Status::Timeout => "timeout".to_owned(),
            Status::SpawnError => "spawn-error".to_owned(),
            Status::Interrupted => "interrupted".to_owned(),
            Status::Stopped => "stopped".to_owned(),
            Status::OutputLimit => "output-limit".to_owned(),
            Status::Lost => "lost".to_owned(),
            Status::Running | Status::Detached => "running".to_owned(),
            Status::Queued => "queued".to_owned(),
        }
    }

    /// Lines of `ash` itself, apart from the output.
    pub fn notes(&self) -> Vec<String> {
        let mut notes = Vec::new();
        for Masked { command, exit_code } in &self.outcome.masked_failures {
            notes.push(format!(
                "`{command}` before a `;` has failed with exit code {exit_code}"
            ));
        }
        if self.outcome.status == Status::Timeout
            && let Some(limit) = self.timeout_ms
        {
            let limit = duration(limit);
            notes.push(format!("ended after {limit}; --timeout sets another limit"));
        }
        if self.outcome.status == Status::OutputLimit {
            notes.push("ended because its log has reached the limit".to_owned());
        }
        notes.extend(self.outcome.notes.iter().cloned());
        for left in &self.outcome.left {
            let count = plural(left.members.len(), "process");
            notes.push(format!(
                "left running in the background: {count} (group {}); to end everything that this \
                 session has started: {}",
                left.group,
                ash("end")
            ));
        }
        let cut = |note: String| ard::budget::elide_middle(&note, MAX_NOTE).replace('\n', " ");
        notes.into_iter().map(cut).collect()
    }

    pub fn kind(&self) -> Kind {
        match self.outcome.is_ok() {
            true => Kind::Success,
            false => Kind::Failure,
        }
    }

    /// What stands before the output.
    pub fn head(&self) -> String {
        let mut head = self.header() + "\n";
        if let Some(command) = &self.command {
            let command = ard::budget::elide_middle(command, MAX_NOTE).replace('\n', " ");
            head += &format!("[ash] Command: {command}\n");
        }
        head
    }

    /// Header, output and notes in at most `max` characters.
    pub fn render(&self, max: usize) -> io::Result<String> {
        let header = self.head();
        let mut notes = String::new();
        for note in self.notes() {
            notes += &format!("[ash] {note}\n");
        }
        let used = header.chars().count() + notes.chars().count();
        if used > max {
            return Ok(self.smallest(max));
        }
        let left = max - used;
        if let Some(body) = fold::whole(&self.log, left)? {
            return Ok(header + &body.text + &notes);
        }
        // The hint is short, but how short depends on what is left out.
        let room = left.saturating_sub(self.hint(&WIDEST).chars().count() + 1);
        let body = fold::fold(&self.log, self.kind(), room)?;
        if !body.is_truncated {
            return Ok(header + &body.text + &notes);
        }
        let hint = self.hint(&Hint::of(&body)) + "\n";
        let text = header + &body.text + &notes + &hint;
        if text.chars().count() > max {
            return Ok(self.smallest(max));
        }
        Ok(text)
    }

    /// Only the header and where to find the rest.
    fn smallest(&self, max: usize) -> String {
        let header = self.header();
        let hint = format!("\n[ash] Full log: {}\n", ash(&format!("log {}", self.run)));
        let room = max.saturating_sub(hint.len());
        if room >= 40 {
            ard::budget::elide_middle(&header, room).into_owned() + &hint
        } else {
            let header = ard::budget::elide_middle(&header, max.saturating_sub(1));
            header.into_owned() + "\n"
        }
    }

    /// `[ash] 2 error lines recognised, all shown. Full log: ash log 12:22-240`
    fn hint(&self, hint: &Hint) -> String {
        let errors = match (hint.errors, self.kind()) {
            _ if hint.is_binary => String::new(),
            (0, Kind::Failure) => {
                "No error line recognised, which does not prove success. ".to_owned()
            }
            (0, Kind::Success) => String::new(),
            (errors, kind) => {
                let shown = match hint.shown {
                    shown if shown == errors => "all".to_owned(),
                    shown => shown.to_string(),
                };
                let odd = match kind {
                    Kind::Success => " although it has succeeded",
                    Kind::Failure => "",
                };
                let errors = plural(errors, "error line");
                format!("{errors} recognised{odd}, {shown} shown. ")
            }
        };
        let log = ash(&format!("log {}", self.run));
        match hint.gap {
            _ if hint.is_binary => format!("[ash] Full log: {}", self.log.display()),
            Some((start, end)) => format!("[ash] {errors}Full log: {log}:{start}-{end}"),
            None => format!("[ash] {errors}Full log: {log} --raw"),
        }
    }
}

/// What the hint depends on.
struct Hint {
    errors: usize,
    shown: usize,
    gap: Option<(usize, usize)>,
    is_binary: bool,
}

/// As long as a hint can get.
const WIDEST: Hint = Hint {
    errors: 99_999_999,
    shown: 88_888_888,
    gap: Some((99_999_999, 99_999_999)),
    is_binary: false,
};

impl Hint {
    fn of(body: &Body) -> Self {
        Self {
            errors: body.error_lines,
            shown: body.error_lines_shown,
            gap: body.gaps.first().copied(),
            is_binary: body.is_binary,
        }
    }
}

fn chars_of(text: &str) -> usize {
    text.chars().count()
}

/// The text of a whole call.
pub fn text(targets: &[Target], budget: Budget) -> io::Result<String> {
    if let [target] = targets {
        return target.render(budget.target.min(budget.total));
    }
    let summary = summary(targets, budget.total);
    // An empty line follows each target.
    let room = budget.total.saturating_sub(summary.chars().count());
    let wanted: Vec<String> = targets
        .iter()
        .map(|target| target.render(budget.target))
        .collect::<io::Result<_>>()?;
    let chars: Vec<usize> = wanted.iter().map(|text| chars_of(text)).collect();
    if chars.iter().sum::<usize>() + targets.len() <= room {
        let texts = wanted.into_iter().map(|text| text + "\n");
        return Ok(texts.collect::<String>() + &summary);
    }

    let least: Vec<usize> = targets
        .iter()
        .zip(&chars)
        .map(|(target, chars)| chars_of(&target.smallest(budget.target)).min(*chars))
        .collect();
    let is_ok = |index: &usize| targets[*index].outcome.is_ok();
    let (ok, failed): (Vec<usize>, Vec<usize>) = (0..targets.len()).partition(is_ok);
    // First a place for each, and then the output of those that have failed. If
    // there are too many, there has to be room to say so.
    let unlisted = |count| format!("[ash] {} not listed\n\n", plural(count, "target"));
    let is_too_much = least.iter().sum::<usize>() + targets.len() > room;
    let reserved = if is_too_much {
        unlisted(targets.len()).len()
    } else {
        0
    };
    let mut left = room.saturating_sub(reserved);
    let mut shares = vec![0; targets.len()];
    for index in failed.iter().chain(&ok) {
        if let Some(rest) = left.checked_sub(least[*index] + 1) {
            (left, shares[*index]) = (rest, least[*index]);
        }
    }
    for group in [&failed, &ok] {
        let listed: Vec<usize> = group
            .iter()
            .copied()
            .filter(|index| shares[*index] > 0)
            .collect();
        share_out(&listed, &chars, &mut shares, &mut left);
    }

    let mut out = String::new();
    for (index, text) in wanted.into_iter().enumerate() {
        let share = shares[index];
        if share == 0 {
            continue;
        }
        out += &match chars_of(&text) <= share {
            true => text,
            false => targets[index].render(share)?,
        };
        out.push('\n');
    }
    let count = shares.iter().filter(|share| **share == 0).count();
    if count > 0 && out.chars().count() + unlisted(count).len() <= room {
        out += &unlisted(count);
    }
    Ok(out + &summary)
}

/// Gives each target the same, but none more than it wants.
fn share_out(group: &[usize], wanted: &[usize], shares: &mut [usize], left: &mut usize) {
    let mut open: Vec<usize> = group.to_vec();
    open.sort_by_key(|index| wanted[*index] - shares[*index]);
    let mut count = open.len();
    for index in open {
        let more = (wanted[index] - shares[index]).min(*left / count);
        shares[index] += more;
        *left -= more;
        count -= 1;
    }
}

/// ```text
/// [ash] 3 targets: 1 ok, 2 failed (api, web)
///       Failed: `ash log 12`, `ash log 13`
/// ```
pub fn summary(targets: &[Target], max: usize) -> String {
    let failed: Vec<&Target> = targets
        .iter()
        .filter(|target| !target.outcome.is_ok())
        .collect();
    let ok = targets.len() - failed.len();
    let mut out = format!("[ash] {} targets: {ok} ok", targets.len());
    if failed.is_empty() {
        return out + "\n";
    }
    out += &format!(", {} failed", failed.len());
    let short = out.clone() + "\n";
    let named = &failed[..failed.len().min(MAX_NAMED)];
    let more = match failed.len() - named.len() {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    let names: Vec<&str> = named.iter().map(|target| &*target.label).collect();
    let logs = named
        .iter()
        .map(|target| format!("`{}`", ash(&format!("log {}", target.run))));
    let logs: Vec<String> = logs.collect();
    out += &format!(" ({}{more})\n", names.join(", "));
    out += &format!("      Failed: {}{more}\n", logs.join(", "));
    if out.chars().count() <= max / 2 {
        out
    } else {
        short
    }
}

/// `slots: api /repo/api | web /repo/web`, with as many items as fit into `max`
/// characters. Nothing if there is none.
pub fn list(name: &str, items: &[String], max: usize) -> String {
    let mut line = format!("{:<6} ", format!("{name}:"));
    let mut left = max.saturating_sub(chars_of(&line) + " | 9999 more\n".len());
    let mut count = 0;
    for item in items {
        let Some(rest) = left.checked_sub(chars_of(item) + 3) else {
            break;
        };
        left = rest;
        line += if count > 0 { " | " } else { "" };
        line += item;
        count += 1;
    }
    match items.len() - count {
        _ if count == 0 => String::new(),
        0 => line + "\n",
        more => line + &format!(" | {more} more\n"),
    }
}

pub fn duration(millis: u64) -> String {
    match millis {
        0..1000 => format!("{millis}ms"),
        1000..60_000 => format!("{}.{}s", millis / 1000, millis % 1000 / 100),
        60_000..3_600_000 => format!("{}m{:02}s", millis / 60_000, millis / 1000 % 60),
        _ => format!("{}h{:02}m", millis / 3_600_000, millis / 60_000 % 60),
    }
}

// ----- JSON -----

#[derive(Debug, Serialize)]
pub struct RunData {
    pub exit_code: i32,
    pub results: Vec<RunResult>,
}

#[derive(Debug, Serialize)]
pub struct RunResult {
    pub run: u64,
    /// The name of a job in the background.
    pub job: Option<String>,
    /// The name that the directory is bound to.
    pub slot: Option<String>,
    pub dir: String,
    pub status: Status,
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
    pub duration_ms: u64,
    pub output: String,
    pub truncated: bool,
    pub omitted_lines: usize,
    pub error_lines: usize,
    pub error_lines_shown: usize,
    pub log: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub masked_failures: Vec<Masked>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// The data, and the command that reads what was left out of the only result
/// that is not whole.
pub fn json(
    targets: &[Target],
    budget: Budget,
    signal: Option<i32>,
) -> io::Result<(RunData, bool, Option<Vec<String>>)> {
    let mut bodies = Vec::new();
    for target in targets {
        bodies.push(fold::fold(&target.log, target.kind(), budget.target)?);
    }
    let wanted: Vec<usize> = bodies
        .iter()
        .map(|body| body.text.chars().count())
        .collect();
    if wanted.iter().sum::<usize>() > budget.total {
        let is_ok = |index: &usize| targets[*index].outcome.is_ok();
        let (ok, failed): (Vec<usize>, Vec<usize>) = (0..targets.len()).partition(is_ok);
        let (mut shares, mut left) = (vec![0; targets.len()], budget.total);
        share_out(&failed, &wanted, &mut shares, &mut left);
        share_out(&ok, &wanted, &mut shares, &mut left);
        for (index, body) in bodies.iter_mut().enumerate() {
            if shares[index] < wanted[index] {
                let target = &targets[index];
                *body = fold::fold(&target.log, target.kind(), shares[index])?;
            }
        }
    }
    let cut: Vec<usize> = (0..bodies.len())
        .filter(|index| bodies[*index].is_truncated)
        .collect();
    let next = match cut[..] {
        [index] => Some(next(targets[index].run, &bodies[index])),
        _ => None,
    };
    let results = targets.iter().zip(bodies).map(|(target, body)| RunResult {
        run: target.run,
        job: target.job.clone(),
        slot: target.slot.clone(),
        dir: target.dir.clone(),
        status: target.outcome.status,
        exit_code: match target.outcome.status {
            Status::Interrupted => signal.map(|_| code(&target.outcome, signal)),
            _ => target.outcome.exit_code,
        },
        signal: target.outcome.signal.clone(),
        duration_ms: target.outcome.duration_ms,
        truncated: body.is_truncated,
        omitted_lines: body.omitted_lines(),
        error_lines: body.error_lines,
        error_lines_shown: body.error_lines_shown,
        output: body.text,
        log: target.log.to_string_lossy().into_owned(),
        masked_failures: target.outcome.masked_failures.clone(),
        notes: target.outcome.notes.clone(),
    });
    let data = RunData {
        exit_code: exit_code(targets, signal),
        results: results.collect(),
    };
    Ok((data, !cut.is_empty(), next))
}

pub fn next(run: u64, body: &Body) -> Vec<String> {
    let run = match body.gaps.first() {
        Some((start, end)) => vec![format!("{run}:{start}-{end}")],
        // A line was cut, or it is no text.
        None => vec![run.to_string(), "--raw".to_owned()],
    };
    let words = ash_words().into_iter().chain(["log".to_owned()]);
    words.chain(run).collect()
}
