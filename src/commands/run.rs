//! `ash run`

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use ash::cmdline::{Problem, Script};
use ash::config::{Config, Overrides};
use ash::jobs::{self, variable};
use ash::model::{Envelope, Error, ErrorCode};
use ash::output::{self, Budget, Target};
use ash::protocol::Status;
use ash::session::Session;
use ash::targets::{self, Aim};
use ash::text::Text;

use super::{Context, Response};
use crate::cli::RunArgs;
use crate::hints;

pub fn run(
    context: &Context,
    args: RunArgs,
    has_dashes: bool,
    call: &hints::Call,
) -> Result<Response, Error> {
    let config = Config::resolve(
        &Overrides {
            max_total_chars: args.max_total_chars,
            concurrency: args.concurrency,
            timeout: args.timeout,
            ..context.limits.clone()
        },
        variable,
    )?;
    let words: Vec<Text> = args.command.into_iter().map(Text).collect();
    let aims = args.targets.aims;
    let session = context.session()?;
    let explain = |problem: &Problem, line: &str| {
        let dirs = given_dirs(&aims, &session, context);
        call.explain(problem, line, &dirs)
    };
    let script = script(&words, args.shell, has_dashes, explain)?;
    let places = targets::resolve(&aims, &session.state()?, &context.current)?;
    if args.stdin && places.len() > 1 {
        return Err(Error::usage("--stdin works with one directory only"));
    }
    let request = jobs::Run {
        places,
        script,
        takes_stdin: args.stdin,
    };
    let mut result = jobs::run(request, &session, &config)?;
    call.add_notes(&mut result.targets, &words, has_dashes);

    let exit = output::exit_code(&result.targets, result.signal);
    let budget = Budget {
        target: config.max_chars,
        total: config.max_total_chars,
    };
    let failed = |error: io::Error| Error::io(format!("cannot read a log: {error}"));
    if args.raw {
        return print_raw(&result.targets, exit).map_err(failed);
    }
    if context.is_json {
        let (data, truncated, next) =
            output::json(&result.targets, budget, result.signal).map_err(failed)?;
        let envelope = Envelope {
            truncated,
            next,
            ..Envelope::new("run", exit == 0, data)
        };
        return Ok(Response::json(&envelope, exit));
    }
    let text = output::text(&result.targets, budget).map_err(failed)?;
    Ok(Response {
        exit,
        ..Response::said(text)
    })
}

/// What a run has to execute, from one of the three ways to write it.
fn script(
    words: &[Text],
    shell: Option<OsString>,
    has_dashes: bool,
    explain: impl Fn(&Problem, &str) -> String,
) -> Result<Script, Error> {
    if let Some(text) = shell {
        return Ok(Script::from_shell(&Text(text)));
    }
    if let [line] = words
        && !has_dashes
    {
        let line = line.0.to_str();
        let line = line.ok_or_else(|| Error::usage("the command line is not valid Unicode"))?;
        return Script::parse(line)
            .map_err(|problem| Error::new(ErrorCode::UnsupportedSyntax, explain(&problem, line)));
    }
    Script::from_argv(words).ok_or_else(|| {
        Error::usage("there is no command to run\nuse: ash run -- PROGRAM [ARGUMENT]...")
    })
}

/// The directories of a call in a form to write them again: as they were given,
/// or whole if they come from the session.
fn given_dirs(aims: &[Aim], session: &Session, context: &Context) -> Vec<PathBuf> {
    let given = aims.iter().map(|aim| match aim {
        Aim::Dir(dir) => Some(dir.clone()),
        _ => None,
    });
    let given: Option<Vec<PathBuf>> = given.collect();
    let Ok(state) = session.state() else {
        return given.unwrap_or_default();
    };
    match given {
        Some(given) if !given.is_empty() || state.current.is_none() => given,
        _ => {
            let places = targets::resolve(aims, &state, &context.current);
            let places = places.into_iter().flatten();
            places.map(|place| place.dir.into()).collect()
        }
    }
}

/// The logs as they are. A single one has nothing else around it, so that it can
/// go to a file.
fn print_raw(targets: &[Target], exit: i32) -> io::Result<Response> {
    let is_single = targets.len() == 1;
    let mut error = String::new();
    let mut out = io::stdout().lock();
    for target in targets {
        let notes = target.notes();
        let notes = notes.iter().map(|note| format!("[ash] {note}\n"));
        let notes: String = notes.collect();
        let mut print = |text: &[u8]| {
            let _ = out.write_all(text);
        };
        if !is_single {
            print(target.head().as_bytes());
        }
        let mut last = b'\n';
        copy_log(target, |bytes| {
            last = *bytes.last().unwrap_or(&last);
            print(bytes);
        })?;
        if is_single {
            if target.outcome.status != Status::Exited {
                error += &target.head();
            }
            error += &notes;
        } else {
            let end = if last == b'\n' { "" } else { "\n" };
            print(format!("{end}{notes}\n").as_bytes());
        }
    }
    if !is_single {
        let summary = output::summary(targets, usize::MAX);
        let _ = out.write_all(summary.as_bytes());
    }
    Ok(Response {
        out: String::new(),
        error,
        exit,
    })
}

pub fn copy_log(target: &Target, mut sink: impl FnMut(&[u8])) -> io::Result<()> {
    let mut file = match File::open(&target.log) {
        // The command has not started.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        file => file?,
    };
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => sink(&buffer[..length]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}
