//! Makes a log fit into a number of characters.
//!
//! What is short is shown as a whole. Of the rest, `focus` shows what matters,
//! by the errors that `ard` recognises. That holds the log in memory, so a very
//! long one is read piece by piece instead.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use ard::budget::clip_line;
use ard::config as ard_config;
use ard::digest::recognise::{self, Rank};
use serde::Deserialize;

use crate::capture::{Part, open_log};
use crate::failures::{self, Finder};
use crate::focus::{self, Whole};
use crate::results::{Shown as Reasons, Text as ReasonText};
use crate::secrets::Secrets;
use crate::voice::name;

/// Of a longer line, the rest is only counted.
const MAX_LINE_BYTES: usize = 1 << 20;
/// Characters shown of a line in an output that is cut.
pub const MAX_LINE_CHARS: usize = 300;
/// Lines shown of a success that is too long.
pub const SUCCESS_LINES: usize = 20;
/// The mark for lines that are left out, at its longest.
pub const MARK: usize = 100;
/// An output of so many characters is shown as it is. To leave out a part of it
/// saves little, and may cost another call.
pub const SHORT: usize = 2000;
/// Longer logs are not held in memory.
const MAX_WHOLE: u64 = 8 << 20;

/// The part of a log that is shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Body {
    /// Ends with a line break, unless it is empty.
    pub text: String,
    pub is_truncated: bool,
    pub total_lines: usize,
    /// First and last line of each part that is left out.
    pub gaps: Vec<(usize, usize)>,
    /// Lines recognised as errors in the whole log, and those shown.
    pub error_lines: usize,
    pub error_lines_shown: usize,
    /// The log is no text, and only its size is shown.
    pub is_binary: bool,
    /// Whether nothing is left out but tests that have passed and calls inside
    /// of libraries.
    pub is_nearly_whole: bool,
    /// Tests that the log names as failed, and those that are neither shown nor
    /// listed.
    pub failed_tests: usize,
    pub unlisted: usize,
    /// Characters that it would take to list these too.
    pub unlisted_chars: usize,
    /// Characters of the reasons from result files that are shown, which are not
    /// in the log, and how many of them are whole.
    pub added: usize,
    pub whole_reasons: usize,
    /// Those that are not, and the characters that all of them take.
    pub reasons_left_out: usize,
    pub reason_chars: usize,
    /// The first line of which only a part is shown, if a range was asked for.
    pub cut_line: Option<usize>,
    /// The first error that is shown without its end.
    pub cut_error: Option<usize>,
    /// Why this is not what it should be, if choosing the lines has failed.
    pub problem: Option<String>,
}

impl Body {
    pub fn omitted_lines(&self) -> usize {
        self.gaps.iter().map(|(start, end)| end - start + 1).sum()
    }

    /// The longest part that is left out.
    pub fn gap(&self) -> Option<(usize, usize)> {
        let gaps = self.gaps.iter().rev().copied();
        gaps.max_by_key(|(start, end)| end - start)
    }

    /// The same for an output in which nobody looks for errors.
    pub fn without_errors(self) -> Self {
        Self {
            error_lines: 0,
            error_lines_shown: 0,
            ..self
        }
    }

    /// Marks lines that are left out.
    pub fn push_mark(&mut self, (start, end): (usize, usize), errors: usize, passed: usize) {
        let lines = match start == end {
            true => format!("line {start}"),
            false => format!("lines {start}-{end}"),
        };
        let mut what = String::new();
        if errors > 0 {
            what += &format!(", {}", plural(errors, "error line"));
        }
        if passed > 0 {
            what += &format!(", {}", plural(passed, "passed test"));
        }
        let ash = name();
        self.text += &format!("[{ash}: {lines} left out{what}]\n");
        self.is_truncated = true;
    }

    /// Why a test has failed, from a result file.
    pub fn push_reason(&mut self, reason: &ReasonText) {
        self.text += &reason.text;
        self.added += reason.chars;
        self.whole_reasons += usize::from(!reason.is_cut);
    }

    /// Tests that have failed, but that the log does not name.
    fn push_unnamed(&mut self, tests: Option<(String, Vec<ReasonText>)>) {
        let Some((title, tests)) = tests else {
            return;
        };
        self.text += &title;
        self.added += title.chars().count();
        tests.iter().for_each(|test| self.push_reason(test));
    }

    /// The same for tests that have passed, with others between them.
    pub fn push_passed(&mut self, (start, end): (usize, usize), count: usize) {
        let tests = plural(count, "passed test");
        let ash = name();
        self.text += &format!("[{ash}: {tests} in lines {start}-{end} left out]\n");
        self.is_truncated = true;
    }
}

/// How the command has ended decides what is worth showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Success,
    Failure,
}

/// The whole log, if it is text of at most `max` characters.
pub fn whole(log: &Path, secrets: &Secrets, max: usize) -> io::Result<Option<Body>> {
    whole_with(&Reasons::default(), log, secrets, max)
}

/// The same with the reasons of failed tests, if not even they are too much.
fn whole_with(
    reasons: &Reasons,
    log: &Path,
    secrets: &Secrets,
    max: usize,
) -> io::Result<Option<Body>> {
    if is_binary(log)? || first_line(log)? > 1 {
        return Ok(None);
    }
    let Some(mut left) = max.checked_sub(reasons.chars) else {
        return Ok(None);
    };
    let mut body = Body::default();
    let (first, reasons) = reasons.clone().split();
    body.push_unnamed(first);
    let mut is_whole = true;
    let mut open = None;
    each_line(log, secrets, |number, line| {
        let chars = line.text.chars().count() + 1;
        if chars > left || line.dropped_chars > 0 {
            is_whole = false;
            return ControlFlow::Break(());
        }
        left -= chars;
        body.total_lines = number;
        body.error_lines += usize::from(is_error(&line.text));
        body.text += &line.text;
        body.text.push('\n');
        open = reasons.of(number).or(open);
        if let Some(reason) = open.take_if(|reason| reason.end <= number) {
            body.push_reason(reason);
        }
        ControlFlow::Continue(())
    })?;
    body.error_lines_shown = body.error_lines;
    Ok(is_whole.then_some(body))
}

/// The log in at most `max` characters, together with `hint`, which stands
/// below anything that is not whole.
pub fn fold(
    log: &Path,
    secrets: &Secrets,
    kind: Kind,
    max: usize,
    hint: impl Fn(&Body) -> usize,
) -> io::Result<Body> {
    let reasons = Reasons::load(log, secrets);
    let whole = whole_with(&reasons, log, secrets, max)?;
    if let Some(body) = &whole
        && body.text.chars().count() - body.added <= SHORT
    {
        return Ok(whole.unwrap_or_default());
    }
    if is_binary(log)? {
        let size = log.metadata()?.len();
        let text = format!("[{}: binary output, {size} bytes]\n", name());
        return Ok(Body {
            text: if text.len() <= max {
                text
            } else {
                String::new()
            },
            is_truncated: true,
            is_binary: true,
            ..Body::default()
        });
    }
    let folded = guarded(|| focused(&reasons, log, secrets, kind, max, &hint));
    better(folded, whole, log, secrets, max, hint)
}

/// The log as it is, but for colours and secrets, or as much of its beginning as
/// fits into `max` characters together with `hint`. Nobody looks for errors in it.
/// `None` if it is no text, or the log of a service that has begun anew.
pub fn as_it_is(
    log: &Path,
    secrets: &Secrets,
    max: usize,
    hint: impl Fn(&Body) -> usize,
) -> io::Result<Option<Body>> {
    if is_binary(log)? || first_line(log)? > 1 {
        return Ok(None);
    }
    let mut parts = open_log(log)?;
    let mut fit = |max| part(&mut parts, secrets, (1, usize::MAX), Keep::Start, max);
    let whole = fit(max)?;
    if !whole.is_truncated {
        return Ok(Some(whole.without_errors()));
    }
    // How long the hint is depends on what is left out.
    let widest = Body {
        gaps: vec![(99_999_999, 199_999_999)],
        is_truncated: true,
        ..Body::default()
    };
    let mut body = fit(max.saturating_sub(hint(&widest) + MARK))?.without_errors();
    // Its own words on how to read on are at the end, and come with the rest.
    if let Some(gap) = body.gaps.first().copied() {
        body.push_mark(gap, 0, 0);
    }
    if body.text.chars().count() > max {
        body.text.clear();
    }
    Ok(Some(body))
}

/// The folded log, or the whole one if that is hardly longer. Whatever has gone
/// wrong with the first, the output has to be seen.
fn better(
    folded: Result<Body, String>,
    whole: Option<Body>,
    log: &Path,
    secrets: &Secrets,
    max: usize,
    hint: impl Fn(&Body) -> usize,
) -> io::Result<Body> {
    match (folded, whole) {
        (Ok(body), Some(whole)) => {
            // What says less than the command must be shorter, and what may be
            // missed must save a good part.
            let all = whole.text.chars().count() - whole.added;
            let most = match body.is_nearly_whole {
                true => all * 9 / 10,
                false => all * 3 / 4,
            };
            let chars = body.text.chars().count() - body.added + hint(&body);
            Ok(if chars <= most { body } else { whole })
        }
        (Ok(body), None) => Ok(body),
        (Err(problem), whole) => {
            let body = match whole {
                Some(whole) => whole,
                None => {
                    let room = max.saturating_sub(WIDEST_HINT);
                    ends(
                        log,
                        secrets,
                        room,
                        room.saturating_sub(MARK) / 5,
                        usize::MAX,
                    )?
                }
            };
            Ok(Body {
                problem: Some(problem),
                ..body
            })
        }
    }
}

/// The characters that a hint takes at most.
const WIDEST_HINT: usize = 200;

/// Runs this, and turns a panic in it into its message.
fn guarded(fold: impl FnOnce() -> io::Result<Body>) -> Result<Body, String> {
    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let result = panic::catch_unwind(AssertUnwindSafe(fold));
    panic::set_hook(hook);
    match result {
        Ok(Ok(body)) => Ok(body),
        Ok(Err(error)) => Err(error.to_string()),
        Err(panic) => {
            let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned());
            let text = text.or_else(|| panic.downcast_ref::<String>().cloned());
            Err(text.unwrap_or_else(|| "a panic".to_owned()))
        }
    }
}

/// What matters of a log, with room for a hint in at most `max` characters.
fn focused(
    reasons: &Reasons,
    log: &Path,
    secrets: &Secrets,
    kind: Kind,
    max: usize,
    hint: &impl Fn(&Body) -> usize,
) -> io::Result<Body> {
    let fold = |room: usize, reasons: &Reasons| match read_whole(log, secrets)? {
        Some(whole) if kind == Kind::Success => Ok(whole.of_success(room)),
        Some(whole) => Ok(whole.of_failure(room, reasons)),
        None => piecewise(reasons, log, secrets, kind, room),
    };
    let fold = |room: usize| {
        let (unnamed, named) = reasons.clone().split();
        if kind == Kind::Success {
            return fold(room, &named);
        }
        let mut body = Body::default();
        let count = unnamed.as_ref().map_or(0, |(_, tests)| tests.len());
        if count > 0 {
            let max = if named.count() > 0 {
                room / 4
            } else {
                room / 2
            };
            body.push_unnamed(reasons.unnamed().fit(max).split().0);
        }
        let rest = fold(room - body.text.chars().count(), &named)?;
        let whole_reasons = body.whole_reasons + rest.whole_reasons;
        let reasons_left_out = reasons.count().saturating_sub(whole_reasons);
        io::Result::Ok(Body {
            text: body.text + &rest.text,
            added: body.added + rest.added,
            whole_reasons,
            reasons_left_out,
            reason_chars: reasons.chars,
            failed_tests: rest.failed_tests + count,
            is_truncated: rest.is_truncated || reasons_left_out > 0,
            ..rest
        })
    };
    // How long the hint is depends on what is left out.
    let widest = Body {
        error_lines: 99_999_999,
        error_lines_shown: 88_888_888,
        unlisted: usize::from(kind == Kind::Failure) * 99_999,
        unlisted_chars: 9_999_999,
        reasons_left_out: reasons.count() * 10,
        reason_chars: 9_999_999,
        cut_error: (kind == Kind::Failure).then_some(99_999_999),
        gaps: vec![(99_999_999, 199_999_999)],
        is_truncated: true,
        ..Body::default()
    };
    let is_right = |body: &Body| body.text.chars().count() + hint(body) <= max;
    // Most often, no test is missing in the list.
    let usual = Body {
        unlisted: 0,
        reasons_left_out: 0,
        ..widest.clone()
    };
    let body = fold(max.saturating_sub(hint(&usual)))?;
    match is_right(&body) {
        true => Ok(body),
        false => fold(max.saturating_sub(hint(&widest))),
    }
}

/// `None` if the log is too long for that.
fn read_whole(log: &Path, secrets: &Secrets) -> io::Result<Option<Whole>> {
    let Some(file) = open(log)? else {
        return Ok(None);
    };
    if file.metadata()?.len() > MAX_WHOLE {
        return Ok(None);
    }
    let mut whole = Whole {
        first: first_line(log)?,
        lines: Vec::new(),
        errors: Vec::new(),
    };
    each_line(log, secrets, |_, line| {
        let mut text = line.text.into_owned();
        if let Some(lost) = line.overwritten {
            text = match text.trim().is_empty() {
                true => lost,
                false => format!("{lost} \u{240d} {text}"),
            };
        }
        if line.dropped_chars > 0 {
            text += &left_out(line.dropped_chars);
        }
        whole.errors.push(is_error(&text));
        whole.lines.push(text);
        ControlFlow::Continue(())
    })?;
    Ok(Some(whole))
}

/// The same without holding the log in memory.
fn piecewise(
    reasons: &Reasons,
    log: &Path,
    secrets: &Secrets,
    kind: Kind,
    max: usize,
) -> io::Result<Body> {
    if kind == Kind::Success {
        let mut body = ends(log, secrets, max, 0, SUCCESS_LINES)?;
        // The other way round, a script may have swallowed a failure.
        if let Some(chosen) = choose(secrets.reader(File::open(log)?), max) {
            body.error_lines = chosen.error_lines.max(body.error_lines_shown);
        }
        return Ok(body);
    }
    let mut finder = Finder::default();
    each_line(log, secrets, |number, line| {
        finder.take(number, &line.text);
        ControlFlow::Continue(())
    })?;
    let failed = finder.finish();
    // Their details may be shown as well, but nobody knows before.
    let names = focus::list(&failed, &Default::default(), reasons, max * 3 / 4);
    let room = max - names.text.chars().count();
    let mut body = match digest(log, secrets, room) {
        Some(body) if body.error_lines > 0 => body,
        _ => ends(
            log,
            secrets,
            room,
            room.saturating_sub(MARK) / 5,
            usize::MAX,
        )?,
    };
    names.add_to(&mut body);
    body.failed_tests = failed.len();
    Ok(body)
}

/// Every line, with whether it is recognised as an error. `None` for a log that
/// is no text or longer than `max` bytes.
pub fn judged_lines(
    log: &Path,
    secrets: &Secrets,
    max: u64,
) -> io::Result<Option<Vec<(String, bool)>>> {
    let size = match open(log)? {
        Some(file) => file.metadata()?.len(),
        None => 0,
    };
    if size > max || is_binary(log)? {
        return Ok(None);
    }
    let (mut lines, mut is_whole) = (Vec::new(), true);
    each_line(log, secrets, |_, line| {
        is_whole &= line.dropped_chars == 0;
        lines.push((line.text.to_string(), is_error(&line.text)));
        ControlFlow::Continue(())
    })?;
    Ok(is_whole.then_some(lines))
}

/// Each line as text with its number, unless the log is none.
pub fn each_text_line(
    log: &Path,
    mut sink: impl FnMut(usize, &str) -> ControlFlow<()>,
) -> io::Result<()> {
    if is_binary(log)? {
        return Ok(());
    }
    each_line(log, &Secrets::default(), |number, line| {
        sink(number, &line.text)
    })
}

/// The last `max` bytes of a log as text, otherwise as it is, and whether more
/// stands before that.
pub fn plain_end(log: &Path, max: u64) -> io::Result<(String, bool)> {
    let Some(mut file) = open(log)? else {
        return Ok(Default::default());
    };
    let size = file.metadata()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(max)))?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes)?;
    if size > max {
        // Half a line would only mislead, unless there is no other.
        let start = bytes.iter().position(|byte| *byte == b'\n');
        let start = start.filter(|start| start + 1 < bytes.len());
        bytes.drain(..start.map_or(0, |start| start + 1));
    }
    let ends_line = bytes.last() == Some(&b'\n');
    let mut text = String::with_capacity(bytes.len());
    let mut splitter = Splitter::default();
    let mut push = |line: Line| {
        text += &line.text;
        text.push('\n');
        ControlFlow::Continue(())
    };
    let _ = splitter.push(&bytes, &mut push);
    splitter.finish(&mut push);
    if !ends_line {
        text.pop();
    }
    Ok((text, size > max))
}

/// The line, without its end if it has more characters than `max`.
pub fn cut(line: &str, max: usize) -> String {
    let clipped = clip_line(line, max);
    match clipped.truncated_chars {
        0 => line.to_owned(),
        cut => clipped.text.to_owned() + &left_out(cut),
    }
}

/// Marks a line of which a part is missing.
fn left_out(chars: usize) -> String {
    format!(" [{}: {chars} characters left out]", name())
}

/// Whether the line has a form that tools use to report an error.
pub fn is_error(line: &str) -> bool {
    is_known_to_ard(line) || failures::is_told_by_script(line)
}

/// Whether `ard` finds the line by itself, when it chooses among them.
pub fn is_known_to_ard(line: &str) -> bool {
    recognise::judge(line).rank == Rank::Error
}

// ----- By the errors -----

fn limits(max: usize) -> ard_config::Config {
    ard_config::Config {
        max_chars: max.try_into().unwrap_or(ard_config::DEFAULT_MAX_CHARS),
        max_line_len: ard_config::DEFAULT_MAX_LINE_LEN,
        max_matches: ard_config::DEFAULT_MAX_MATCHES,
        passthrough: false,
        // Their numbers would cost a part of the budget.
        no_line_numbers: true,
        raw: false,
    }
}

/// `ard` hands out the lines it has chosen only as JSON.
#[derive(Deserialize)]
struct Envelope {
    data: Chosen,
}

#[derive(Deserialize)]
pub struct Chosen {
    total_lines: usize,
    pub error_lines: usize,
    error_lines_shown: usize,
    pub lines: Vec<ChosenLine>,
    left_out: Vec<LeftOut>,
}

/// A line, or several equal ones.
#[derive(Deserialize)]
pub struct ChosenLine {
    pub n: usize,
    pub count: usize,
    col: usize,
    text: String,
    truncated_chars: usize,
}

#[derive(Deserialize)]
struct LeftOut {
    start: usize,
    end: usize,
    errors: usize,
}

impl ChosenLine {
    pub fn is_cut(&self) -> bool {
        self.col > 1 || self.truncated_chars > 0
    }

    /// With the line break.
    pub fn shown(&self) -> String {
        let mut shown = String::new();
        if self.col > 1 {
            shown += left_out(self.col - 1).trim_start();
            shown.push(' ');
        }
        shown += &self.text;
        if self.truncated_chars > 0 {
            shown += &left_out(self.truncated_chars);
        }
        shown.push('\n');
        shown
    }
}

/// The lines that `ard` chooses for so much room, or `None` if it cannot.
pub fn choose(from: impl Read, room: usize) -> Option<Chosen> {
    if room == 0 {
        return None;
    }
    let digest = ard::digest::read_stream(from, &limits(room)).ok()?;
    let json = digest.to_envelope(None, &ard_config::Overrides::default());
    let json = serde_json::to_value(&json).ok()?;
    let Envelope { data } = serde_json::from_value(json).ok()?;
    Some(data)
}

/// `None` if `ard` cannot read the log, or not in so little space.
fn digest(log: &Path, secrets: &Secrets, max: usize) -> Option<Body> {
    let mut room = max;
    let before = first_line(log).ok()? - 1;
    for _ in 0..6 {
        let chosen = choose(secrets.reader(open(log).ok()??), room)?;
        let body = lay_out(chosen, before);
        let chars = body.text.chars().count();
        if chars <= max {
            return Some(body);
        }
        // The marks of `ash` can be longer than those that `ard` counts.
        room = room.checked_sub(chars - max).filter(|room| *room > 0)?;
    }
    None
}

/// `before` is the number of lines before those that `ard` has seen.
fn lay_out(data: Chosen, before: usize) -> Body {
    let mut body = Body {
        total_lines: before + data.total_lines,
        error_lines: data.error_lines,
        error_lines_shown: data.error_lines_shown,
        ..Body::default()
    };
    let mut left_out = data.left_out;
    if before > 0 {
        // Lines that `ard` has not seen, together with those that follow.
        match left_out.first_mut().filter(|gap| gap.start == 1) {
            Some(gap) => {
                let (end, errors) = (before + gap.end, gap.errors);
                push_gap(&mut body, 1, end, errors);
                left_out.remove(0);
            }
            None => push_gap(&mut body, 1, before, 0),
        }
    }
    let mut gaps = left_out.into_iter().peekable();
    for line in data.lines {
        while let Some(gap) = gaps.next_if(|gap| gap.start < line.n) {
            push_gap(&mut body, before + gap.start, before + gap.end, gap.errors);
        }
        let shown = line.shown();
        body.is_truncated |= line.is_cut();
        body.text += &shown;
        let more = line.count - 1;
        let number = before + line.n;
        let note = format!("[{}: line {number} repeated {more} more times]\n", name());
        if more > 0 && note.len() < more * shown.len() {
            body.text += &note;
        } else {
            (0..more).for_each(|_| body.text += &shown);
        }
    }
    for gap in gaps {
        push_gap(&mut body, before + gap.start, before + gap.end, gap.errors);
    }
    body
}

fn push_gap(body: &mut Body, start: usize, end: usize, errors: usize) {
    body.push_mark((start, end), errors, 0);
    body.gaps.push((start, end));
}

pub fn plural(count: usize, noun: &str) -> String {
    let ending = match count {
        1 => "",
        _ if noun.ends_with('s') => "es",
        _ => "s",
    };
    format!("{count} {noun}{ending}")
}

// ----- By the beginning and the end -----

/// The lines at both ends of a log. The beginning takes at most `head`
/// characters, and the end what is left, but no more than `max_tail` lines.
fn ends(
    log: &Path,
    secrets: &Secrets,
    max: usize,
    head: usize,
    max_tail: usize,
) -> io::Result<Body> {
    let before = first_line(log)? - 1;
    let marks = if before > 0 { 2 * MARK } else { MARK };
    let room = max.saturating_sub(marks);
    let width = MAX_LINE_CHARS.min(room.saturating_sub(MARK) / 2);
    let mut start = Vec::new();
    let mut end: VecDeque<Shown> = VecDeque::new();
    let (mut start_cost, mut end_cost) = (0, 0);
    let mut total = before;
    each_line(log, secrets, |number, line| {
        total = number;
        let line = Shown::new(&line, width);
        if before + start.len() + 1 == total && start_cost + line.cost <= head {
            start_cost += line.cost;
            start.push(line);
            return ControlFlow::Continue(());
        }
        end_cost += line.cost;
        end.push_back(line);
        while end_cost > room - start_cost || end.len() > max_tail {
            end_cost -= end.pop_front().map_or(0, |line| line.cost);
        }
        ControlFlow::Continue(())
    })?;
    let mut body = Body {
        total_lines: total,
        ..Body::default()
    };
    let shown = before + start.len() + end.len();
    let gap = (shown < total).then(|| (before + start.len() + 1, total - end.len()));
    let gap = match gap {
        Some((_, last)) if start.is_empty() => Some((1, last)),
        _ if before > 0 => {
            push_gap(&mut body, 1, before, 0);
            gap
        }
        _ => gap,
    };
    for line in &start {
        line.push(&mut body);
    }
    if let Some((first, last)) = gap {
        push_gap(&mut body, first, last, 0);
    }
    for line in &end {
        line.push(&mut body);
    }
    if body.text.chars().count() > max {
        body.text.clear();
    }
    Ok(body)
}

/// A line that may be shown, without its end if it is too long.
struct Shown {
    text: String,
    is_cut: bool,
    is_error: bool,
    /// Characters, with the line break.
    cost: usize,
}

impl Shown {
    fn new(line: &Line, width: usize) -> Self {
        let clipped = clip_line(&line.text, width);
        let cut = clipped.truncated_chars + line.dropped_chars;
        let mut text = clipped.text.to_owned();
        if cut > 0 {
            text += &left_out(cut);
        }
        Self {
            is_cut: cut > 0,
            is_error: is_error(&line.text),
            cost: text.chars().count() + 1,
            text,
        }
    }

    fn push(&self, body: &mut Body) {
        body.text += &self.text;
        body.text.push('\n');
        body.is_truncated |= self.is_cut;
        body.error_lines += usize::from(self.is_error);
        body.error_lines_shown += usize::from(self.is_error);
    }
}

// ----- A part by its line numbers -----

/// Which end of the lines to keep if not all of them fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    Start,
    End,
}

/// Lines `start` to `end`, or as many of them as fit. Nothing is marked in the
/// text: `gaps` tells what is missing.
pub fn part(
    parts: &mut [Part],
    secrets: &Secrets,
    (start, end): (usize, usize),
    keep: Keep,
    max: usize,
) -> io::Result<Body> {
    let mut lines: VecDeque<Shown> = VecDeque::new();
    let (mut cost, mut first) = (0, start);
    let (mut total, mut errors, mut is_full) = (0, 0, false);
    let mut take = |number, line: Line| {
        total = number;
        if number < start || number > end {
            return ControlFlow::Continue(());
        }
        errors += usize::from(is_error(&line.text));
        if is_full {
            return ControlFlow::Continue(());
        }
        // A single line may take all there is.
        let is_short = line.dropped_chars == 0 && line.text.chars().count() < max;
        let width = if is_short {
            max
        } else {
            max.saturating_sub(MARK)
        };
        let line = Shown::new(&line, width);
        if keep == Keep::Start && cost + line.cost > max {
            is_full = true;
            return ControlFlow::Continue(());
        }
        cost += line.cost;
        lines.push_back(line);
        while cost > max {
            cost -= lines.pop_front().map_or(0, |line| line.cost);
            first += 1;
        }
        ControlFlow::Continue(())
    };
    for part in parts {
        read_lines(part, secrets, &mut take)?;
    }
    let mut body = Body {
        total_lines: total,
        ..Body::default()
    };
    lines.iter().for_each(|line| line.push(&mut body));
    let cut = lines.iter().position(|line| line.is_cut);
    body.cut_line = cut.map(|index| first + index);
    body.error_lines = errors;
    let (last, end) = (first + lines.len(), end.min(total));
    if first > start {
        body.gaps.push((start, first - 1));
    }
    if last <= end {
        body.gaps.push((last, end));
    }
    body.is_truncated |= !body.gaps.is_empty();
    Ok(body)
}

// ----- Lines -----

/// One line as a terminal would show it.
struct Line<'a> {
    text: Cow<'a, str>,
    /// Whether something was taken out of what the command has written.
    is_cleaned: bool,
    /// Characters after `MAX_LINE_BYTES`.
    dropped_chars: usize,
    /// The first error in it that a terminal would not show any more.
    overwritten: Option<String>,
}

/// A command that has not started may have no log. That counts as empty.
pub fn open(log: &Path) -> io::Result<Option<File>> {
    match File::open(log) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The lines that a log has so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extent {
    /// The first one that is still there.
    pub first: usize,
    /// The last one that has an end.
    pub last: usize,
    /// What stands behind that.
    pub unfinished: Option<String>,
}

impl Extent {
    pub fn of(parts: &mut [Part], secrets: &Secrets) -> io::Result<Self> {
        let first = parts.first().map_or(1, |(_, first)| *first as usize);
        let Some((file, begin)) = parts.last_mut() else {
            return Ok(Self {
                first,
                ..Self::default()
            });
        };
        let begin = *begin as usize - 1;
        file.rewind()?;
        let (mut last, mut unfinished) = last_line(file, begin)?;
        if unfinished.is_some() && !secrets.is_empty() {
            // It may go on with an encoded value of the line before.
            file.rewind()?;
            (last, unfinished) = last_line(&mut secrets.reader(&*file), begin)?;
            unfinished = unfinished.map(|line| secrets.hide(&line).into_owned());
        }
        Ok(Self {
            first,
            last,
            unfinished,
        })
    }

    /// The number of lines once nothing follows any more.
    pub fn total(&self) -> usize {
        self.last + usize::from(self.unfinished.is_some())
    }
}

/// How many lines have an end, counted on from `last`, and what stands behind them.
fn last_line(file: &mut impl Read, mut last: usize) -> io::Result<(usize, Option<String>)> {
    let mut unfinished = None;
    let mut sink = |line: Line| {
        unfinished = Some(line.text.into_owned());
        ControlFlow::Continue(())
    };
    let mut splitter = Splitter::default();
    read_pieces(file, |bytes| {
        let mut after = bytes;
        if let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') {
            last += bytes.iter().filter(|byte| **byte == b'\n').count();
            splitter = Splitter::default();
            after = &bytes[end + 1..];
        }
        splitter.push(after, &mut sink)
    })?;
    splitter.finish(&mut sink);
    Ok((last, unfinished))
}

/// Reads the part of a log that is written, with the numbers of the lines.
fn each_line(
    log: &Path,
    secrets: &Secrets,
    sink: impl FnMut(usize, Line) -> ControlFlow<()>,
) -> io::Result<()> {
    match open_log(log)?.pop() {
        Some(mut part) => read_lines(&mut part, secrets, sink),
        None => Ok(()),
    }
}

/// The number of the first line of that part.
fn first_line(log: &Path) -> io::Result<usize> {
    Ok(open_log(log)?.pop().map_or(1, |(_, first)| first as usize))
}

/// Reads piece by piece from the beginning, so the length does not matter.
fn read_lines(
    (file, first): &mut Part,
    secrets: &Secrets,
    mut sink: impl FnMut(usize, Line) -> ControlFlow<()>,
) -> io::Result<()> {
    let mut number = *first as usize - 1;
    let mut sink = |mut line: Line| {
        number += 1;
        // Colors may stand within a value.
        if line.is_cleaned && !secrets.is_empty() {
            line.text = Cow::Owned(secrets.hide(&line.text).into_owned());
            let lost = line.overwritten.take();
            line.overwritten = lost.map(|text| secrets.hide(&text).into_owned());
        }
        sink(number, line)
    };
    let mut splitter = Splitter::default();
    file.rewind()?;
    match secrets.is_empty() {
        true => read_pieces(file, |piece| splitter.push(piece, &mut sink))?,
        // As a whole, since an encoded value can go over several lines
        false => {
            let mut file = secrets.reader(file);
            read_pieces(&mut file, |piece| splitter.push(piece, &mut sink))?;
        }
    }
    splitter.finish(&mut sink);
    Ok(())
}

/// Hands on what a file has, until its end or until `sink` has enough.
pub fn read_pieces(
    from: &mut impl Read,
    mut sink: impl FnMut(&[u8]) -> ControlFlow<()>,
) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) if sink(&buffer[..length]).is_break() => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[derive(Default)]
struct Splitter {
    line: Vec<u8>,
    dropped_chars: usize,
    /// A carriage return only counts once something other than a line break
    /// follows.
    held_cr: bool,
    is_open: bool,
    overwritten: Option<String>,
}

impl Splitter {
    fn push(
        &mut self,
        mut bytes: &[u8],
        sink: &mut impl FnMut(Line) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        while !bytes.is_empty() {
            let is_break = |byte: &u8| matches!(byte, b'\n' | b'\r');
            let end = bytes.iter().position(is_break).unwrap_or(bytes.len());
            if end > 0 {
                self.is_open = true;
                self.extend(&bytes[..end]);
            }
            match bytes.get(end) {
                Some(b'\n') => self.end_line(sink)?,
                Some(_) => {
                    self.is_open = true;
                    self.held_cr = true;
                }
                None => break,
            }
            bytes = &bytes[end + 1..];
        }
        ControlFlow::Continue(())
    }

    fn extend(&mut self, bytes: &[u8]) {
        if std::mem::take(&mut self.held_cr) {
            // The cursor went back, and this takes the place of what was there.
            if self.overwritten.is_none() {
                let text = clean(String::from_utf8_lossy(&self.line));
                self.overwritten = is_error(&text).then(|| text.into_owned());
            }
            self.line.clear();
            self.dropped_chars = 0;
        }
        let room = MAX_LINE_BYTES - self.line.len();
        let (kept, dropped) = bytes.split_at(room.min(bytes.len()));
        self.line.extend_from_slice(kept);
        let starts_char = |byte: &&u8| (**byte as i8) >= -0x40;
        self.dropped_chars += dropped.iter().filter(starts_char).count();
    }

    /// For a last line that has no end.
    fn finish(&mut self, sink: &mut impl FnMut(Line) -> ControlFlow<()>) {
        if self.is_open {
            let _ = self.end_line(sink);
        }
    }

    fn end_line(&mut self, sink: &mut impl FnMut(Line) -> ControlFlow<()>) -> ControlFlow<()> {
        self.is_open = false;
        self.held_cr = false;
        let text = String::from_utf8_lossy(&self.line);
        let is_cleaned = has_special(&text) || self.overwritten.is_some();
        let result = sink(Line {
            text: clean(text),
            is_cleaned,
            dropped_chars: std::mem::take(&mut self.dropped_chars),
            overwritten: self.overwritten.take(),
        });
        self.line.clear();
        result
    }
}

fn has_special(text: &str) -> bool {
    text.contains(['\u{1b}', '\u{8}', '\0'])
}

/// Removes escape sequences, applies backspaces and replaces NUL.
pub fn clean(text: Cow<str>) -> Cow<str> {
    if !has_special(&text) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = &*text;
    while let Some(index) = rest.find(['\u{1b}', '\u{8}', '\0']) {
        out += &rest[..index];
        let special = &rest[index..];
        rest = &special[1..];
        match special.as_bytes()[0] {
            0x1b => rest = &rest[escape_length(rest)..],
            0x08 => drop(out.pop()),
            _ => out.push('\u{FFFD}'),
        }
    }
    out += rest;
    Cow::Owned(out)
}

/// Bytes of the escape sequence that `text` starts with, after the ESC. One
/// that does not end counts as empty, so that it hides nothing. The same as in
/// `ard`, which keeps it to itself.
fn escape_length(text: &str) -> usize {
    let bytes = text.as_bytes();
    let within = |from: usize, range: std::ops::RangeInclusive<u8>| {
        let rest = bytes[from..].iter();
        from + rest.take_while(|byte| range.contains(byte)).count()
    };
    match bytes.first() {
        Some(b'[') => {
            let end = within(within(1, 0x30..=0x3f), 0x20..=0x2f);
            match bytes.get(end) {
                Some(0x40..=0x7e) => end + 1,
                // Cut off at the end of the line.
                None => end,
                Some(_) => 1,
            }
        }
        // Titles and links, up to BEL or ESC \.
        Some(b']' | b'P' | b'X' | b'^' | b'_') => {
            let bell = text.find('\u{7}').map(|index| index + 1);
            let string_end = text.find("\u{1b}\\").map(|index| index + 2);
            let end = bell.into_iter().chain(string_end).min();
            end.unwrap_or(1)
        }
        Some(0x20..=0x2f) => match bytes.get(within(0, 0x20..=0x2f)) {
            Some(0x30..=0x7e) => within(0, 0x20..=0x2f) + 1,
            _ => 0,
        },
        Some(0x30..=0x7e) => 1,
        _ => 0,
    }
}

/// Whether the log is no text. A NUL alone is not enough: `find -print0` and
/// `git ls-files -z` write many.
fn is_binary(log: &Path) -> io::Result<bool> {
    let mut start = Vec::new();
    if let Some(file) = open(log)? {
        file.take(4096).read_to_end(&mut start)?;
    }
    let is_odd = |byte: &&u8| matches!(byte, 1..=6 | 14..=26 | 28..=31);
    let odd = start.iter().filter(is_odd).count();
    let invalid = start.utf8_chunks().map(|part| part.invalid().len());
    let invalid: usize = invalid.sum();
    Ok(start.contains(&0) && (odd + invalid) * 20 > start.len())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;

    fn fold(log: &Path, kind: Kind, max: usize) -> io::Result<Body> {
        super::fold(log, &Secrets::default(), kind, max, |_| 0)
    }

    struct TestLog(PathBuf);

    impl TestLog {
        fn new(name: &str, text: impl AsRef<[u8]>) -> Self {
            let name = format!("ash-fold-{}-{name}.log", std::process::id());
            let path = std::env::temp_dir().join(name);
            fs::write(&path, text).unwrap();
            Self(path)
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn numbered(lines: std::ops::RangeInclusive<usize>) -> String {
        lines.map(|n| format!("step {n} is done\n")).collect()
    }

    #[test]
    fn what_fits_is_shown_as_a_terminal_would() {
        for (raw, expected) in [
            ("", ""),
            ("a\r\nb", "a\nb\n"),
            ("a\n\n\n", "a\n\n\n"),
            ("1%\r50%\r100%\nend\n", "100%\nend\n"),
            ("1%\r50%\r", "50%\n"),
            ("\u{1b}[31mred\u{1b}[0m\ttab\n", "red\ttab\n"),
            ("\u{1b}]0;title\u{7}x\u{8}y\n", "y\n"),
            ("a\0b\0", "a\u{FFFD}b\u{FFFD}\n"),
        ] {
            let log = TestLog::new("fits", raw);
            let body = fold(&log.0, Kind::Failure, 1000).unwrap();
            assert_eq!(body.text, expected, "{raw:?}");
            assert!(!body.is_truncated);
        }
        let log = TestLog::new("invalid", b"a\xffb\n");
        assert_eq!(fold(&log.0, Kind::Success, 9).unwrap().text, "a\u{FFFD}b\n");
    }

    #[test]
    fn binary_output_is_only_measured() {
        let bytes: Vec<u8> = (0..=255).cycle().take(5000).collect();
        let log = TestLog::new("binary", bytes);
        let body = fold(&log.0, Kind::Success, 9000).unwrap();
        assert_eq!(body.text, "[ash: binary output, 5000 bytes]\n");
        assert!(body.is_binary && body.is_truncated);
    }

    #[test]
    fn a_long_success_shows_its_last_lines() {
        let text = numbered(1..=600) + "error: swallowed\n" + &numbered(602..=1000);
        let log = TestLog::new("success", text);
        let body = fold(&log.0, Kind::Success, 8000).unwrap();
        let expected =
            "[ash: lines 1-980 left out, 1 error line]\n".to_owned() + &numbered(981..=1000);
        assert_eq!(body.text, expected);
        assert_eq!((body.error_lines, body.error_lines_shown), (1, 0));
        assert_eq!((body.total_lines, body.omitted_lines()), (1000, 980));
    }

    #[test]
    fn a_failure_shows_the_error_in_the_middle() {
        let error = "error[E0308]: mismatched types\n  --> src/a.rs:3:5\n   expected u8\n";
        let text = numbered(1..=1500) + error + &numbered(1504..=3000);
        let log = TestLog::new("middle", text);
        let body = fold(&log.0, Kind::Failure, 4000).unwrap();
        assert!(body.text.contains(error), "{}", body.text);
        // The steps before it say nothing about it.
        assert!(
            body.text
                .starts_with("[ash: lines 1-1499 left out]\nstep 1500 is done\n")
        );
        assert!(body.text.ends_with("step 3000 is done\n"));
        assert!(body.text.chars().count() < 1000, "{}", body.text);
        assert_eq!((body.error_lines, body.error_lines_shown), (1, 1));
        assert!(!body.text.contains("[ard"));
    }

    #[test]
    fn a_failure_without_errors_uses_the_whole_budget() {
        let log = TestLog::new("plain", numbered(1..=3000));
        let body = fold(&log.0, Kind::Failure, 4000).unwrap();
        let chars = body.text.chars().count();
        assert!((3800..=4000).contains(&chars), "{chars}");
        let (head, tail) = body.text.split_once("[ash: lines ").unwrap();
        let share = tail.len() as f64 / head.len() as f64;
        assert!((3.5..4.8).contains(&share), "{share}");
        assert_eq!(body.error_lines, 0);
    }

    #[test]
    fn no_budget_is_exceeded_and_no_line_is_lost() {
        let mut text = numbered(1..=300);
        text += &"x".repeat(5000);
        text += "\nerror: 漢字 first\n    at a\n";
        text += &"waiting for a lock\n".repeat(100);
        text += &"y".repeat(400);
        text += " error: late\n";
        text += &numbered(1..=300);
        let log = TestLog::new("budget", &text);
        let total = text.lines().count();
        for kind in [Kind::Success, Kind::Failure] {
            for max in [0, 1, 20, 79, 100, 161, 200, 300, 500, 1000, 3000, 8000] {
                let body = fold(&log.0, kind, max).unwrap();
                let chars = body.text.chars().count();
                assert!(chars <= max, "{kind:?} {max}: {chars}");
                assert_eq!(body.total_lines, total, "{max}");
                assert!(body.is_truncated);
                let mut next = 1;
                for (start, end) in &body.gaps {
                    assert!(*start >= next && end >= start && *end <= total);
                    next = end + 1;
                }
            }
        }
    }

    #[test]
    fn a_part_starts_and_ends_where_it_was_asked_to() {
        let log = TestLog::new("part", numbered(1..=100));
        let part = |lines, keep, max| {
            part(
                &mut open_log(&log.0).unwrap(),
                &Secrets::default(),
                lines,
                keep,
                max,
            )
            .unwrap()
        };
        let body = part((5, 7), Keep::Start, 1000);
        assert_eq!((body.text, body.gaps), (numbered(5..=7), vec![]));
        // Three lines of 15 characters
        let body = part((5, 9), Keep::Start, 45);
        assert_eq!((body.text, body.gaps), (numbered(5..=7), vec![(8, 9)]));
        let body = part((5, 9), Keep::End, 45);
        assert_eq!((body.text, body.gaps), (numbered(7..=9), vec![(5, 6)]));
        let body = part((99, 200), Keep::Start, 1000);
        assert_eq!((body.text, body.gaps), (numbered(99..=100), vec![]));
        assert_eq!(
            Extent::of(&mut open_log(&log.0).unwrap(), &Secrets::default())
                .unwrap()
                .total(),
            100
        );
    }

    #[test]
    fn an_error_while_folding_hides_nothing() {
        let panics = || guarded(|| panic!("at line {}", 7));
        assert_eq!(panics(), Err("at line 7".to_owned()));
        assert!(guarded(|| Err(io::Error::other("x"))).is_err());
        let text = numbered(1..=200);
        let log = TestLog::new("panic", &text);
        let better = |max| {
            let secrets = Secrets::default();
            let whole = whole(&log.0, &secrets, max).unwrap();
            super::better(panics(), whole, &log.0, &secrets, max, |_| 0).unwrap()
        };
        let body = better(8000);
        assert_eq!(body.text, text);
        assert_eq!(body.problem.as_deref(), Some("at line 7"));
        // Too long to be shown whole
        let body = better(1000);
        assert!(
            body.text.starts_with("step 1 is done\n") && body.text.ends_with("step 200 is done\n")
        );
        assert!(body.text.chars().count() <= 1000 && body.problem.is_some());
    }

    #[test]
    fn a_huge_line_takes_little_memory() {
        let log = TestLog::new("huge", "漢".repeat(2 << 20) + "\nend\n");
        let body = fold(&log.0, Kind::Failure, 1000).unwrap();
        assert!(body.text.chars().count() <= 1000);
        assert!(body.text.contains("characters left out]") && body.text.ends_with("end\n"));
    }
}
