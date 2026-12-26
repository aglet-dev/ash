//! `ash log`

use std::io::{self, Seek, Write};
use std::num::NonZeroUsize;

use ash::capture::Part;
use ash::config::{self, Config, RANGE_MAX_CHARS, variable};
use ash::fold::{self, Extent, Keep, plural};
use ash::jobs;
use ash::model::{Envelope, Error};
use ash::output::{self, Target};
use ash::protocol::Status;
use ash::secrets::Secrets;
use ash::text::{ash, ash_words};
use serde::Serialize;

use super::run::copy;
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
    /// First and last line that is shown. `null` if none is, or the whole log or
    /// a choice of its lines.
    start: Option<usize>,
    end: Option<usize>,
    /// Those before are gone, because the log has begun anew.
    first_line: usize,
    /// Where `ash log RUN:N-` goes on with a command that still runs.
    next_line: Option<usize>,
    /// What stands after the last line that has an end, as in `total_lines`.
    unfinished: Option<String>,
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
    // The command was counted when it has ended, so this only costs.
    let printed = Some(0);
    let answer = answer(context, args)?;
    Ok(Response { printed, ..answer })
}

fn answer(context: &Context, args: LogArgs) -> Result<Response, Error> {
    let mut config = Config::resolve(&context.limits, variable)?;
    let session = context.session()?;
    let which = args.which.unwrap_or_default();
    if which.lines.is_some() {
        // Whoever names the lines wants to see them all.
        config.max_chars = config::max_chars(&context.limits, variable, RANGE_MAX_CHARS)?;
    }
    let tail = args.tail.map(NonZeroUsize::get);
    if which.lines.is_some() && tail.is_some() {
        return Err(Error::usage("give either a range of lines or --tail"));
    }
    let is_whole = which.lines.is_none() && tail.is_none();
    let mut log = jobs::log(&session, &which, tail)?;
    let target = &log.target;
    let failed = |error: io::Error| jobs::cannot_read(target, &error);
    let first = log.extent.first;
    let gone = |(start, end): (usize, usize)| match start < first {
        true => format!(
            "[ash] lines {start}-{} are gone, because the log has begun anew\n",
            end.min(first - 1)
        ),
        false => String::new(),
    };
    if args.raw {
        let lines = log.part.filter(|_| !is_whole);
        let lines = lines.map_or((1, usize::MAX), |part| part.lines);
        let gone_out = print_raw(log.files, &target.secrets, lines).map_err(failed)?;
        return Ok(Response {
            error: gone(lines) + &target.raw_note(),
            gone_out,
            ..Response::said(String::new())
        });
    }
    let Some(part) = log.part else {
        if context.is_json {
            let body = target.body(config.max_chars, |_| 0);
            return Ok(log_json(target, &body, None, &log.extent));
        }
        let text = target.render(config.max_chars).map_err(failed)?;
        return Ok(Response::said(text));
    };
    let lines = (part.lines.0.max(first), part.lines.1);
    if context.is_json {
        let body = fold::part(
            &mut log.files,
            &target.secrets,
            lines,
            part.keep,
            config.max_chars,
        );
        let mut body = body.map_err(failed)?;
        body.total_lines = part.total;
        return Ok(log_json(target, &body, Some(lines), &log.extent));
    }

    let mut head = target.head();
    let widest = ash("log 99999999:99999999-99999999");
    let more = format!("[ash] More: {widest} (99999999 error lines)\n");
    let gone = gone(part.lines);
    let is_open = target.is_open();
    let later = match is_open {
        true => target.later(&log.extent),
        false => String::new(),
    };
    let cut = |line: usize| {
        let whole = ash(&format!("log {}:{line} --raw", target.run));
        format!("[ash] Line {line} is too long and was cut; all of it: {whole}\n")
    };
    let used = "[ash] Lines 99999999-99999999 of 99999999\n".len() + more.len();
    let used = used + cut(99_999_999).len();
    let used = used + (head.clone() + &gone + &later).chars().count();
    let room = config.max_chars.saturating_sub(used);
    let body =
        fold::part(&mut log.files, &target.secrets, lines, part.keep, room).map_err(failed)?;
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
    if let Some(line) = body.cut_line {
        text += &cut(line);
    }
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
    let note = target.raw_note();
    if (text.clone() + &note).chars().count() <= config.max_chars {
        text += &note;
    }
    if text.chars().count() > config.max_chars {
        let smallest = plural(used + 100, "character");
        return Err(Error::usage(format!(
            "--max-chars is too small, it takes about {smallest}"
        )));
    }
    Ok(Response::said(text))
}

/// Returns how many bytes that were.
fn print_raw(files: Vec<Part>, secrets: &Secrets, (start, end): (usize, usize)) -> io::Result<u64> {
    let mut out = io::stdout().lock();
    let mut printed = 0;
    for (mut file, first) in files {
        let mut line = first as usize;
        file.rewind()?;
        copy(secrets.reader(file), |bytes| {
            for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
                if (start..=end).contains(&line) {
                    printed += piece.len() as u64;
                    let _ = out.write_all(piece);
                }
                line += usize::from(piece.ends_with(b"\n"));
            }
        })?;
    }
    Ok(printed)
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

fn log_json(
    target: &Target,
    body: &fold::Body,
    part: Option<(usize, usize)>,
    extent: &Extent,
) -> Response {
    let lines = part.map(|part| shown_lines(body, part));
    let lines = lines.filter(|(start, end)| start <= end);
    let is_open = target.is_open();
    let data = LogData {
        run: target.run,
        job: target.job.clone(),
        slot: target.slot.clone(),
        dir: target.dir.clone(),
        command: target
            .secrets
            .hide(target.command.as_deref().unwrap_or_default())
            .into_owned(),
        status: target.outcome.status,
        exit_code: target.outcome.exit_code,
        signal: target.outcome.signal.clone(),
        duration_ms: target.outcome.duration_ms,
        start: lines.map(|(start, _)| start),
        end: lines.map(|(_, end)| end),
        first_line: extent.first,
        next_line: is_open.then_some(extent.last + 1),
        unfinished: extent.unfinished.clone().filter(|_| is_open),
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
        next: body.is_truncated.then(|| match body.cut_line {
            Some(line) if body.gaps.is_empty() => {
                let words = ash_words().into_iter().chain(["log".to_owned()]);
                let rest = [format!("{}:{line}", target.run), "--raw".to_owned()];
                words.chain(rest).collect()
            }
            _ => output::next(target.run, body),
        }),
        ..Envelope::new("log", true, data)
    };
    Response::json(&envelope, 0)
}
