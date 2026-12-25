//! `ash log`

use std::io::{self, Write};
use std::num::NonZeroUsize;

use ash::capture::open_log;
use ash::config::Config;
use ash::fold::{self, Keep, plural};
use ash::jobs::{self, variable};
use ash::model::{Envelope, Error};
use ash::output::{self, Target};
use ash::protocol::Status;
use ash::text::ash;
use serde::Serialize;

use super::run::{copy, copy_log};
use super::{Context, Response};
use crate::cli::LogArgs;

/// The `data` object of `ash log --json`.
#[derive(Serialize)]
struct LogData {
    run: u64,
    job: Option<String>,
    slot: Option<String>,
    dir: String,
    command: String,
    status: Status,
    exit_code: Option<i32>,
    signal: Option<String>,
    duration_ms: u64,
    /// First and last line that is shown. `null` if the whole log is, or a
    /// choice of its lines.
    start: Option<usize>,
    end: Option<usize>,
    /// Those that have an end, as long as the command runs.
    total_lines: usize,
    output: String,
    truncated: bool,
    omitted_lines: usize,
    error_lines: usize,
    error_lines_shown: usize,
    log: String,
}

pub fn log(context: &Context, args: LogArgs) -> Result<Response, Error> {
    let config = Config::resolve(&context.limits, variable)?;
    let session = context.session()?;
    let which = args.which.unwrap_or_default();
    let tail = args.tail.map(NonZeroUsize::get);
    if which.lines.is_some() && tail.is_some() {
        return Err(Error::usage("give either a range of lines or --tail"));
    }
    if args.raw && which.lines.is_none() && tail.is_none() {
        let log = jobs::log(&session, &which, None)?;
        let mut out = io::stdout().lock();
        copy_log(&log.target, |bytes| drop(out.write_all(bytes)))
            .map_err(|error| jobs::cannot_read(&log.target, &error))?;
        return Ok(Response::said(String::new()));
    }
    let log = jobs::log(&session, &which, tail)?;
    let target = &log.target;
    let failed = |error: io::Error| jobs::cannot_read(target, &error);
    let Some(part) = log.part else {
        if context.is_json {
            let body = fold::fold(&target.log, target.kind(), config.max_chars).map_err(failed)?;
            return Ok(log_json(target, &body, None));
        }
        let text = target.render(config.max_chars).map_err(failed)?;
        return Ok(Response::said(text));
    };
    if args.raw {
        let mut out = io::stdout().lock();
        let (start, end) = part.lines;
        for (file, first) in open_log(&target.log).map_err(failed)? {
            let mut line = first as usize;
            copy(file, |bytes| {
                for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
                    if (start..=end).contains(&line) {
                        let _ = out.write_all(piece);
                    }
                    line += usize::from(piece.ends_with(b"\n"));
                }
            })
            .map_err(failed)?;
        }
        return Ok(Response::said(String::new()));
    }
    if context.is_json {
        let lines = (part.lines.0.max(log.extent.first), part.lines.1);
        let body = fold::part(&target.log, lines, part.keep, config.max_chars);
        let mut body = body.map_err(failed)?;
        body.total_lines = part.total;
        return Ok(log_json(target, &body, Some(jobs::Part { lines, ..part })));
    }

    let mut head = target.head();
    let widest = ash("log 99999999:99999999-99999999");
    let more = format!("[ash] More: {widest} (99999999 error lines)\n");
    let first = log.extent.first;
    let gone = match part.lines.0 < first {
        true => format!(
            "[ash] lines {}-{} are gone, because the log has begun anew\n",
            part.lines.0,
            part.lines.1.min(first - 1)
        ),
        false => String::new(),
    };
    let is_open = target.is_open();
    let later = match is_open {
        true => target.later(&log.extent),
        false => String::new(),
    };
    let used = "[ash] Lines 99999999-99999999 of 99999999\n".len() + more.len();
    let used = used + (head.clone() + &gone + &later).chars().count();
    let room = config.max_chars.saturating_sub(used);
    let lines = (part.lines.0.max(first), part.lines.1);
    let body = fold::part(&target.log, lines, part.keep, room).map_err(failed)?;
    head += &gone;
    if lines.0 > lines.1 {
        if gone.is_empty() {
            head += &format!("[ash] nothing new after line {}\n", part.total);
        }
    } else {
        let (start, end) = shown_lines(&body, lines);
        let lines = match start == end {
            true => format!("Line {start}"),
            false => format!("Lines {start}-{end}"),
        };
        head += &format!("[ash] {lines} of {}\n", part.total);
    }
    let mut text = head + &body.text;
    let gap = body.gaps.first().copied();
    if let Some((start, end)) = gap {
        // With what comes until then, if that was asked for
        let end = if part.goes_on {
            String::new()
        } else {
            end.to_string()
        };
        let next = ash(&format!("log {}:{start}-{end}", target.run));
        let errors = body.error_lines - body.error_lines_shown;
        let errors = match errors {
            0 => String::new(),
            errors => format!(" ({})", plural(errors, "error line")),
        };
        text += &format!("[ash] More: {next}{errors}\n");
    }
    if gap.is_none() || part.keep == Keep::End {
        text += &later;
    }
    if text.chars().count() > config.max_chars {
        let smallest = plural(used + 100, "character");
        return Err(Error::usage(format!(
            "--max-chars is too small, it takes about {smallest}"
        )));
    }
    Ok(Response::said(text))
}

/// First and last line that is in the text.
fn shown_lines(body: &fold::Body, (mut start, mut end): (usize, usize)) -> (usize, usize) {
    for (first, last) in &body.gaps {
        if *first == start {
            start = last + 1;
        } else {
            end = first - 1;
        }
    }
    (start, end)
}

fn log_json(target: &Target, body: &fold::Body, part: Option<jobs::Part>) -> Response {
    let lines = part.map(|part| shown_lines(body, part.lines));
    let data = LogData {
        run: target.run,
        job: target.job.clone(),
        slot: target.slot.clone(),
        dir: target.dir.clone(),
        command: target.command.clone().unwrap_or_default(),
        status: target.outcome.status,
        exit_code: target.outcome.exit_code,
        signal: target.outcome.signal.clone(),
        duration_ms: target.outcome.duration_ms,
        start: lines.map(|(start, _)| start),
        end: lines.map(|(_, end)| end),
        total_lines: body.total_lines,
        output: body.text.clone(),
        truncated: body.is_truncated,
        omitted_lines: body.omitted_lines(),
        error_lines: body.error_lines,
        error_lines_shown: body.error_lines_shown,
        log: target.log.to_string_lossy().into_owned(),
    };
    let envelope = Envelope {
        truncated: body.is_truncated,
        next: body.is_truncated.then(|| output::next(target.run, body)),
        ..Envelope::new("log", true, data)
    };
    Response::json(&envelope, 0)
}
