//! `ash eval`

use std::ffi::OsString;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use ash::config::variable;
use ash::config::{self, Config, Overrides};
use ash::eval::{self, Command, End, Script};
use ash::fold::{cut, plural};
use ash::model::{Envelope, Error};
use ash::session::Session;
use ash::targets;
use ash::text::ash;
use serde::Serialize;
use serde_json::value::RawValue;

use super::{Context, Response};
use crate::cli::EvalArgs;

/// Commands named in one line.
const MAX_NAMED: usize = 5;

/// The `data` object of `ash eval --json`.
#[derive(Serialize)]
struct EvalData {
    exit_code: i32,
    /// What the script has returned. `null` if it is too long, or if there is
    /// nothing.
    result: Option<Box<RawValue>>,
    console: String,
    /// The file with everything that was too long.
    log: Option<String>,
    /// Commands that were ended with the script.
    stopped: Vec<Command>,
    /// Commands that go on in the background.
    left: Vec<Command>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

pub fn eval(context: &Context, args: EvalArgs, called_at: Instant) -> Result<Response, Error> {
    let config = Config::resolve(
        &Overrides {
            concurrency: args.concurrency,
            timeout: args.timeout,
            // The time of a script has the same limit as that of any command
            // that cannot go on in the background.
            detach_after: Some(Duration::ZERO),
            ..context.limits.clone()
        },
        variable,
    )?;
    let memory = config::script_memory(variable)?;
    let (code, name) = source(args.code, args.file.as_deref(), context)?;
    let session = context.session()?;
    let place = targets::resolve(&args.target.aims(), &session.state()?, &context.current)?;
    let script = Script {
        code,
        name,
        place: place.into_iter().next().expect("there is one"),
        current: context.current.clone(),
        called_at,
        job_timeout: config::job_timeout(variable)?,
        edits: args.edit,
        memory,
    };
    let outcome = eval::run(&script, session.clone(), &config)?;
    let printed = Some(outcome.printed);
    let answer = if context.is_json {
        as_json(outcome, &session, config.max_chars)
    } else {
        let max = (!args.raw).then_some(config.max_chars);
        as_text(outcome, &session, max)
    };
    Ok(Response { printed, ..answer })
}

/// The script, and how to call it in the place of an error.
fn source(
    code: Option<OsString>,
    file: Option<&Path>,
    context: &Context,
) -> Result<(String, String), Error> {
    let example = "ash eval - <<'EOF' ... EOF";
    if let Some(file) = file {
        let name = file.display().to_string();
        let text = std::fs::read_to_string(context.current.join(file));
        let text =
            text.map_err(|error| Error::io(format!("cannot read the script {name}: {error}")))?;
        return Ok((text, name));
    }
    let Some(code) = code else {
        let message = format!("there is no script\nuse: {example}\nor: ash eval -f FILE");
        return Err(Error::usage(message));
    };
    let name = "script".to_owned();
    if code == "-" {
        let mut text = String::new();
        let read = io::stdin().read_to_string(&mut text);
        read.map_err(|error| Error::io(format!("cannot read the script: {error}")))?;
        return Ok((text, name));
    }
    let code = code.into_string();
    let code = code.map_err(|_| Error::usage("the script is not valid Unicode"))?;
    if !code.contains(char::is_whitespace) && context.current.join(&code).is_file() {
        let file = ash::text::command_line(&["eval".to_owned(), "-f".to_owned(), code]);
        return Err(Error::usage(format!(
            "this is a file; to run it: {}",
            ash(&file)
        )));
    }
    Ok((code, name))
}

// ----- What is printed -----

/// Lines of `ash` itself.
fn notes(outcome: &eval::Outcome) -> Vec<String> {
    let mut notes = Vec::new();
    match &outcome.end {
        End::Failed(error) => notes.push(error.message.clone()),
        End::Signal(signal) => notes.push(format!("the script was ended by signal {signal}")),
        End::Returned(_) => {}
    }
    if !outcome.stopped.is_empty() {
        let count = plural(outcome.stopped.len(), "command");
        let names = names(&outcome.stopped, |command| {
            let number = command
                .run
                .map_or("not started".to_owned(), |run| format!("#{run}"));
            format!("{} ({number})", cut(&command.command, 60))
        });
        let is_job = |command: &Command| command.job.is_some();
        // Most often, somebody has forgotten to wait.
        let hint = match outcome.end {
            End::Returned(_) if outcome.stopped.iter().all(is_job) => {
                "; with `keep: true`, a job goes on"
            }
            End::Returned(_) => "; `await` the promise of a command to get its result",
            _ => "",
        };
        notes.push(format!("ended with the script: {count}: {names}{hint}"));
    }
    if !outcome.left.is_empty() {
        let names = names(&outcome.left, |command| {
            let run = command.run.map(|run| run.to_string());
            command.job.clone().or(run).unwrap_or_default()
        });
        let end = ash("stop NAME");
        notes.push(format!(
            "still running in the background: {names}; to end one: {end}"
        ));
    }
    notes.extend(outcome.notes.iter().cloned());
    if outcome.is_console_cut {
        notes.push("the console has more than 16 MB, and the rest is gone".to_owned());
    }
    notes
}

fn names(commands: &[Command], name: impl Fn(&Command) -> String) -> String {
    let names: Vec<_> = commands.iter().take(MAX_NAMED).map(name).collect();
    match commands.len().saturating_sub(MAX_NAMED) {
        0 => names.join(", "),
        more => format!("{} and {more} more", names.join(", ")),
    }
}

/// Keeps something that is too long to print. Returns where, or why not.
fn keep(session: &Session, kind: &str, text: &str) -> String {
    match session.keep(kind, text) {
        Ok(path) => path.display().to_string(),
        Err(error) => format!("nowhere, because of an error: {error}"),
    }
}

fn as_text(outcome: eval::Outcome, session: &Session, max: Option<usize>) -> Response {
    let mut notes = notes(&outcome);
    let exit = outcome.end.exit_code();
    let (text, kind) = match outcome.end {
        End::Returned(Some(value)) => {
            if !outcome.console.is_empty() {
                let lines = plural(outcome.console.lines().count(), "line");
                let path = keep(session, "console.log", &outcome.console);
                notes.push(format!("the console has {lines}: {path}"));
            }
            (value + "\n", "result.json")
        }
        _ => (outcome.console, "console.log"),
    };
    if text.is_empty() && exit == 0 {
        notes.push("the script has returned nothing; `return` a value to see it".to_owned());
    }
    let show = |notes: &[String]| -> String {
        notes.iter().map(|note| format!("[ash] {note}\n")).collect()
    };
    let error = show(&notes);
    let chars = |text: &str| text.chars().count();
    let Some(max) = max.filter(|max| chars(&text) + chars(&error) > *max) else {
        return Response {
            error,
            exit,
            ..Response::said(text)
        };
    };
    let path = keep(session, kind, &text);
    let what = match kind {
        "result.json" => "the result is cut here, so it is no valid JSON; all of it",
        _ => "the console is cut here; all of it",
    };
    notes.push(format!("{what}: {path}"));
    let error: String = cut_to(&show(&notes), max);
    let room = max.saturating_sub(chars(&error) + 1);
    Response {
        error,
        exit,
        ..Response::said(cut_to(&text, room) + "\n")
    }
}

fn cut_to(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn as_json(outcome: eval::Outcome, session: &Session, max: usize) -> Response {
    let exit = outcome.end.exit_code();
    let mut left = max;
    let mut log = None;
    let mut truncated = outcome.is_console_cut;
    let (result, error) = match outcome.end {
        End::Returned(value) => (value, None),
        End::Failed(error) => (None, Some(error)),
        End::Signal(_) => (None, None),
    };
    let result = result.and_then(|value| {
        let chars = value.chars().count();
        if chars > left {
            truncated = true;
            log = Some(keep(session, "result.json", &value));
            return None;
        }
        left -= chars;
        RawValue::from_string(value).ok()
    });
    let mut console = outcome.console;
    if console.chars().count() > left {
        truncated = true;
        log.get_or_insert_with(|| keep(session, "console.log", &console));
        console = cut_to(&console, left);
    }
    let data = EvalData {
        exit_code: exit,
        result,
        console,
        log,
        stopped: outcome.stopped,
        left: outcome.left,
        notes: outcome.notes,
    };
    let envelope = Envelope {
        truncated,
        error,
        ..Envelope::new("eval", exit == 0, data)
    };
    Response::json(&envelope, exit)
}
