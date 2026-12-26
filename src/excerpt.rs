//! Parts of a log, for somebody who has asked for them: some of its lines within
//! a limit, or just as they are.

use std::io::{self, Seek};
use std::ops::ControlFlow;

use crate::capture::Part;
use crate::fold::{self, Extent, Keep, plural};
use crate::jobs;
use crate::model::Error;
use crate::output::own_line;
use crate::secrets::Secrets;
use crate::voice::{self, command};

/// Says so if the first of these lines are not there any more.
pub fn gone((start, end): (usize, usize), extent: &Extent) -> String {
    let first = extent.first;
    match start < first {
        true => own_line(&format!(
            "lines {start}-{} are gone, because the log has begun anew",
            end.min(first - 1)
        )),
        false => String::new(),
    }
}

/// Lines with a header, in at most `max` characters, and how to read on.
pub fn text(log: &mut jobs::Log, part: jobs::Part, max: usize) -> Result<String, Error> {
    let target = &log.target;
    let lines = (part.lines.0.max(log.extent.first), part.lines.1);
    let mut head = target.head();
    let widest = command("log", 99_999_999, ":99999999-99999999");
    let more = own_line(&format!("More: {widest} (99999999 error lines)"));
    let gone = gone(part.lines, &log.extent);
    let is_open = target.is_open();
    let later = match is_open {
        true => target.later(&log.extent),
        false => String::new(),
    };
    let cut = |line: usize| {
        let whole = command("log", target.run, &format!(":{line} --raw"));
        own_line(&format!(
            "Line {line} is too long and was cut; all of it: {whole}"
        ))
    };
    let used = own_line("Lines 99999999-99999999 of 99999999").len() + more.len();
    let used = used + cut(99_999_999).len();
    let used = used + (head.clone() + &gone + &later).chars().count();
    let room = max.saturating_sub(used);
    let body = fold::part(&mut log.files, &target.secrets, lines, part.keep, room)
        .map_err(|error| jobs::cannot_read(target, &error))?;
    head += &gone;
    if lines.0 > lines.1 {
        if gone.is_empty() {
            head += &own_line(&format!("nothing new after line {}", part.total));
        }
    } else {
        let (start, end) = shown_lines(&body, lines);
        let lines = match start == end {
            true => format!("Line {start}"),
            false => format!("Lines {start}-{end}"),
        };
        head += &own_line(&format!("{lines} of {}", part.total));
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
        let next = command("log", target.run, &format!(":{start}-{end}"));
        let errors = body.error_lines - body.error_lines_shown;
        let errors = match errors {
            0 => String::new(),
            errors => format!(" ({})", plural(errors, "error line")),
        };
        text += &own_line(&format!("More: {next}{errors}"));
    }
    if gap.is_none() || part.keep == Keep::End {
        text += &later;
    }
    let note = target.raw_note();
    if (text.clone() + &note).chars().count() <= max {
        text += &note;
    }
    if text.chars().count() > max {
        let smallest = plural(used + 100, "character");
        return Err(Error::usage(match voice::is_own() {
            true => format!("--max-chars is too small, it takes about {smallest}"),
            false => format!("there is too little room, it takes about {smallest}"),
        }));
    }
    Ok(text)
}

/// The lines of a log as the command has printed them, apart from what nobody may
/// see. Returns how many bytes that were.
pub fn raw(
    files: Vec<Part>,
    secrets: &Secrets,
    (start, end): (usize, usize),
    mut out: impl FnMut(&[u8]),
) -> io::Result<u64> {
    let mut printed = 0;
    for (mut file, first) in files {
        let mut line = first as usize;
        file.rewind()?;
        let mut file = secrets.reader(file);
        fold::read_pieces(&mut file, |bytes| {
            for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
                if (start..=end).contains(&line) {
                    printed += piece.len() as u64;
                    out(piece);
                }
                line += usize::from(piece.ends_with(b"\n"));
            }
            ControlFlow::Continue(())
        })?;
    }
    Ok(printed)
}

/// First and last line that is in the text.
pub fn shown_lines(body: &fold::Body, (mut start, mut end): (usize, usize)) -> (usize, usize) {
    for (first, last) in &body.gaps {
        if *first == start {
            start = last + 1;
        } else {
            end = first - 1;
        }
    }
    (start, end)
}
