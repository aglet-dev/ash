//! What a program such as `arc` does with `ash` on another machine: its own
//! folder, its own name and commands in the texts, and no scripts.
//!
//! ```sh
//! cargo build --no-default-features --example remote
//! remote --state DIR start DIR LIMIT 'LINE'   # LIMIT in seconds, or - for a service
//!     # with any of: --env-file FILE, --tag TEXT, --port N, --http URL, --pattern REGEX
//! remote --state DIR ready 1 30               # as one of the last three tells
//! remote --state DIR wait 1 10                # for 10 seconds
//! remote --state DIR log 1
//! remote --state DIR log 1:22-240
//! remote --state DIR log 1 --tail 30
//! remote --state DIR log 1 --raw
//! remote --state DIR json 1                   # or 1:22-240, or 1 --tail 30
//! remote --state DIR stop 1
//! remote --state DIR list
//! ```
//!
//! Each call is a process of its own, as over SSH: whatever becomes of the one
//! that has started a command, the next one finds it.

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use ash::embed::{self, Command, Error, Host, Lines, Ready, Run};

const MAX_CHARS: usize = 8000;

fn main() -> ExitCode {
    // First of all: this may be the process that looks after a command.
    embed::init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let ["--state", state, rest @ ..] = &args[..] else {
        eprintln!("[arc] usage: remote --state DIR COMMAND ...");
        return ExitCode::from(2);
    };
    match call(Path::new(state), rest) {
        Ok(text) => {
            // The other side may be gone, which changes nothing here.
            let _ = std::io::stdout().write_all(text.as_bytes());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("[arc] {error}");
            ExitCode::FAILURE
        }
    }
}

fn call(state: &Path, args: &[&str]) -> Result<String, Error> {
    let host = Host::open(state, "arc", |hint| {
        format!("arc {} linux#{}{}", hint.verb, hint.run, hint.rest)
    })?;
    Ok(match args {
        ["start", dir, limit, line, options @ ..] => {
            let mut command = Command::line(Path::new(dir), line);
            command.time_limit = match *limit {
                "-" => None,
                seconds => Some(Duration::from_secs(number(seconds)?)),
            };
            command.env = vec![("ARC_NODE".to_owned(), "linux".into())];
            let mut ready = Ready::default();
            for option in options.chunks(2) {
                let [
                    "--env-file" | "--tag" | "--port" | "--http" | "--pattern",
                    value,
                ] = option
                else {
                    return Err(Error::usage("unknown option"));
                };
                match option[0] {
                    "--env-file" => command.env_files.push(value.into()),
                    "--tag" => command.tag = Some((*value).to_owned()),
                    "--port" => ready.port = Some(number(value)? as u16),
                    "--http" => ready.http = Some((*value).to_owned()),
                    _ => ready.pattern = Some((*value).to_owned()),
                }
            }
            command.ready = Some(ready).filter(|ready| *ready != Ready::default());
            row(&host.start(command)?)
        }
        ["ready", run, seconds] => {
            let limit = Duration::from_secs(number(seconds)?);
            json(&host.wait_until_ready(number(run)?, Some(limit))?)
        }
        ["wait", run, seconds] => {
            let limit = Duration::from_secs(number(seconds)?);
            let run = host.wait(number(run)?, Some(limit))?;
            host.text(run.number, MAX_CHARS)?
        }
        ["log", which, options @ ..] => {
            let (run, lines) = which_lines(which, options)?;
            match (lines, options.contains(&"--raw")) {
                (lines, true) => {
                    host.raw(run, lines, &mut std::io::stdout().lock())?;
                    String::new()
                }
                (Some(lines), false) => host.lines(run, lines, MAX_CHARS)?,
                (None, false) => host.text(run, MAX_CHARS)?,
            }
        }
        ["json", which, options @ ..] => {
            let (run, lines) = which_lines(which, options)?;
            json(&host.printed(run, lines, MAX_CHARS)?)
        }
        ["stop", run] => row(&host.stop(number(run)?, Duration::from_secs(5))?),
        ["list"] => host.runs()?.iter().map(row).collect(),
        _ => return Err(Error::usage("unknown command")),
    })
}

fn json(data: &impl serde::Serialize) -> String {
    serde_json::to_string(data).expect("it has a form in JSON") + "\n"
}

/// `1 running 0ms cargo test`
fn row(run: &Run) -> String {
    let status = serde_json::to_value(run.status).expect("it is a word");
    let status = status.as_str().unwrap_or_default();
    let exit = run
        .exit_code
        .map_or(String::new(), |code| format!("={code}"));
    format!(
        "{} {status}{exit} {}ms {}\n",
        run.number, run.duration_ms, run.command
    )
}

/// `1:22-240`, `1:22-` or `1`, the last with `--tail 30`
fn which_lines(which: &str, options: &[&str]) -> Result<(u64, Option<Lines>), Error> {
    let Some((run, range)) = which.split_once(':') else {
        let tail = options.iter().position(|option| *option == "--tail");
        let tail = tail.and_then(|index| options.get(index + 1));
        let lines = tail.map(|count| Ok(Lines::Last(number(count)? as usize)));
        return Ok((number(which)?, lines.transpose()?));
    };
    let (start, end) = range.split_once('-').unwrap_or((range, range));
    let end = match end {
        "" => None,
        end => Some(number(end)? as usize),
    };
    let lines = Lines::Range(number(start)? as usize, end);
    Ok((number(run)?, Some(lines)))
}

fn number(text: &str) -> Result<u64, Error> {
    let number = text.parse();
    number.map_err(|_| Error::usage(format!("'{text}' is no number")))
}
