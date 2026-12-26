//! `ash log`

use std::io::{self, Write};
use std::num::NonZeroUsize;

use ash::config::{self, Config, RANGE_MAX_CHARS, variable};
use ash::excerpt;
use ash::fold::{self, Extent};
use ash::jobs;
use ash::model::{Envelope, Error};
use ash::output::{self, Target};
use ash::protocol::Status;
use ash::text::ash_words;
use serde::Serialize;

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
    if args.raw {
        let lines = log.part.filter(|_| !is_whole);
        let lines = lines.map_or((1, usize::MAX), |part| part.lines);
        let mut out = io::stdout().lock();
        let gone_out = excerpt::raw(log.files, &target.secrets, lines, |bytes| {
            let _ = out.write_all(bytes);
        });
        let gone_out = gone_out.map_err(failed)?;
        return Ok(Response {
            error: excerpt::gone(lines, &log.extent) + &target.raw_note(),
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
    if context.is_json {
        let lines = (part.lines.0.max(log.extent.first), part.lines.1);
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

    Ok(Response::said(excerpt::text(
        &mut log,
        part,
        config.max_chars,
    )?))
}

fn log_json(
    target: &Target,
    body: &fold::Body,
    part: Option<(usize, usize)>,
    extent: &Extent,
) -> Response {
    let lines = part.map(|part| excerpt::shown_lines(body, part));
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
