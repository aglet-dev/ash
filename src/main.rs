mod hints;
mod skills;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use ash::cmdline::Script;
use ash::config::{Config, Overrides, parse_duration, parse_limit};
use ash::fold::{self, plural};
use ash::jobs::{self, Which, variable};
use ash::model::{Envelope, Error, ErrorCode, exit};
use ash::output::{self, Budget, Target};
use ash::protocol::Status;
use ash::session::Session;
use ash::supervisor;
use ash::text::Text;
use clap::error::ErrorKind;
use clap::{Arg, CommandFactory, Parser};
use serde::Serialize;

/// Run commands in several directories, for AI agents.
#[derive(Parser)]
#[command(
    name = "ash",
    version,
    arg_required_else_help = true,
    disable_help_subcommand = true,
    override_usage = "ash COMMAND [OPTIONS]"
)]
struct Cli {
    #[command(subcommand)]
    command: Subcommand,

    /// Print the result as one JSON object
    #[arg(long, global = true)]
    json: bool,

    /// Characters shown of one command [env: ASH_MAX_CHARS] [default: 8000]
    #[arg(long, global = true, value_name = "N", value_parser = parse_limit)]
    max_chars: Option<NonZeroUsize>,
}

#[derive(clap::Subcommand)]
enum Subcommand {
    /// Run a command in one or several directories
    #[command(
        override_usage = "ash run [OPTIONS] -- PROGRAM [ARGUMENT]...\nash run [OPTIONS] 'COMMAND LINE'\nash run [OPTIONS] --shell 'TEXT'"
    )]
    Run(RunArgs),
    /// Print the log of a run
    #[command(override_usage = "ash log [OPTIONS] [RUN][:START-END]")]
    Log(LogArgs),
    /// Print the skill of a command, or that of the whole program
    #[command(alias = "help")]
    Skills {
        /// The command [default: the program as a whole]
        command: Option<String>,
    },
}

#[derive(clap::Args)]
struct RunArgs {
    /// The command: a program and its arguments after `--`, or a whole command
    /// line as one argument without `--`
    #[arg(value_name = "COMMAND")]
    command: Vec<OsString>,

    /// Run in this directory, can be repeated [default: the current one]
    #[arg(short = 'C', value_name = "DIR")]
    dirs: Vec<PathBuf>,

    /// Let the shell of the system run this text
    #[arg(long, value_name = "TEXT", conflicts_with = "command")]
    shell: Option<OsString>,

    /// End the command after this time, such as 90s, 10m or 1h, and never with 0
    /// [env: ASH_TIMEOUT] [default: 110s]
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    timeout: Option<Duration>,

    /// Commands that run at the same time [env: ASH_CONCURRENCY] [default: 4]
    #[arg(short = 'j', value_name = "N", value_parser = parse_limit)]
    concurrency: Option<NonZeroUsize>,

    /// Characters shown of all commands together [env: ASH_MAX_TOTAL_CHARS]
    /// [default: 24000]
    #[arg(long, value_name = "N", value_parser = parse_limit)]
    max_total_chars: Option<NonZeroUsize>,

    /// Let the command read the standard input of ash, in one directory only
    #[arg(long)]
    stdin: bool,

    /// Print the whole output as it came, with colours and without a limit
    #[arg(long, conflicts_with = "json")]
    raw: bool,
}

#[derive(clap::Args)]
struct LogArgs {
    /// The number of the run, and the lines to print, as in 12, 12:22-240 or
    /// :22-240 [default: the latest run]
    #[arg(value_name = "RUN", value_parser = Which::parse)]
    which: Option<Which>,

    /// Print only the last lines
    #[arg(long, value_name = "N", value_parser = parse_limit)]
    tail: Option<NonZeroUsize>,

    /// Print the log as it was written, with colours and without a limit
    #[arg(long, conflicts_with = "json")]
    raw: bool,
}

/// Where the command starts that `ash run` is given. Everything from there on is
/// not for `ash`, not even `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Given {
    /// Index of `run`.
    run: usize,
    /// Index of the first word of the command.
    start: usize,
    has_dashes: bool,
}

/// Finds it with the options that `clap` knows. `None` if this is another
/// command, or if an option is unknown, which `clap` then reports.
fn given_command(args: &[OsString]) -> Option<Given> {
    let mut cli = Cli::command();
    cli.build();
    let run = cli.find_subcommand("run")?;
    let known: Vec<&Arg> = run.get_arguments().collect();
    let mut found = None;
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        let text = arg.to_string_lossy();
        if text == "--" {
            return found.map(|run| Given {
                run,
                start: index + 1,
                has_dashes: true,
            });
        }
        let takes_value = |arg: &Arg| arg.get_action().takes_values();
        if let Some(long) = text.strip_prefix("--") {
            let name = long.split('=').next();
            let option = known.iter().find(|arg| arg.get_long() == name)?;
            let has_value = long.contains('=');
            index += 1 + usize::from(takes_value(option) && !has_value);
        } else if let Some(short) = text.strip_prefix('-').and_then(|text| text.chars().next()) {
            let option = known.iter().find(|arg| arg.get_short() == Some(short))?;
            let has_value = text.chars().count() > 2;
            index += 1 + usize::from(takes_value(option) && !has_value);
        } else if found.is_none() {
            if text != "run" {
                return None;
            }
            found = Some(index);
            index += 1;
        } else {
            return found.map(|run| Given {
                run,
                start: index,
                has_dashes: false,
            });
        }
    }
    None
}

/// The first argument that is no option.
fn command_of(args: &[OsString]) -> Option<(&OsStr, &[OsString])> {
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        let text = arg.to_string_lossy();
        if !text.starts_with('-') || text == "-c" {
            return Some((arg, &args[index + 1..]));
        }
        index += 1 + usize::from(text == "--max-chars");
    }
    None
}

/// What is printed, and the exit code.
struct Response {
    out: String,
    error: String,
    exit: i32,
}

impl Response {
    fn said(text: String) -> Self {
        Self {
            out: text,
            error: String::new(),
            exit: 0,
        }
    }

    fn json(envelope: &Envelope<impl Serialize>, exit: i32) -> Self {
        Self {
            out: envelope.to_json() + "\n",
            error: String::new(),
            exit,
        }
    }

    /// `ash` itself has failed.
    fn refused(command: Option<&'static str>, error: Error, is_json: bool) -> Self {
        if is_json {
            return Self::json(&Envelope::failure(command, error), exit::FAILURE);
        }
        let nothing = match command {
            Some("run") if error.code != ErrorCode::Io => "nothing was run: ",
            _ => "",
        };
        Self {
            out: String::new(),
            error: format!("[ash] {nothing}{error}\n"),
            exit: exit::FAILURE,
        }
    }

    fn print(self) -> ExitCode {
        // Whether anyone reads this changes nothing.
        let _ = io::stdout().write_all(self.out.as_bytes());
        let _ = io::stderr().write_all(self.error.as_bytes());
        // Windows has exit codes that do not fit into `ExitCode`.
        std::process::exit(self.exit)
    }
}

fn main() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).is_some_and(|arg| arg == supervisor::COMMAND) {
        return match supervisor::main() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let given = given_command(&args);
    let own = &args[..given.map_or(args.len(), |given| given.start)];
    let is_json = own.iter().any(|arg| arg == "--json");
    let original = args.clone();
    if let Some(given) = given
        && !given.has_dashes
    {
        args.insert(given.start, "--".into());
    }

    let command = command_of(&original).map(|(name, _)| name.to_string_lossy().into_owned());
    if let Some((name, rest)) = command_of(&original)
        && let Some(message) = hints::for_unknown(&name.to_string_lossy(), rest, &Cli::command())
    {
        return Response::refused(None, Error::usage(message), is_json).print();
    }
    let topic = match command.as_deref() {
        Some("run") => Some("run"),
        Some("log") => Some("log"),
        Some("skills" | "help") => Some("skills"),
        _ => None,
    };
    let response = match Cli::try_parse_from(&args) {
        Ok(cli) => {
            let limits = Overrides {
                max_chars: cli.max_chars,
                ..Overrides::default()
            };
            let result = match cli.command {
                Subcommand::Skills { command } => skill(command.as_deref(), is_json),
                Subcommand::Run(run_args) => {
                    let call =
                        hints::Call::new(&original, given.map(|given| (given.run, given.start)));
                    let has_dashes = given.is_some_and(|given| given.has_dashes);
                    run(run_args, limits, has_dashes, &call, is_json)
                }
                Subcommand::Log(log_args) => log(&log_args, &limits, is_json),
            };
            result.unwrap_or_else(|error| Response::refused(topic, error, is_json))
        }
        Err(error) => match error.kind() {
            ErrorKind::DisplayHelp => Response::said(skills::of(command.as_deref()).text),
            ErrorKind::DisplayVersion => Response::said(error.to_string()),
            ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => Response {
                out: String::new(),
                error: skills::of(None).text,
                exit: exit::FAILURE,
            },
            _ => {
                let message = error.to_string();
                let message = message.trim().strip_prefix("error: ").unwrap_or(&message);
                Response::refused(topic, Error::usage(message.trim()), is_json)
            }
        },
    };
    response.print()
}

fn skill(command: Option<&str>, is_json: bool) -> Result<Response, Error> {
    let skill = skills::find(command)?;
    Ok(match is_json {
        true => Response::json(&Envelope::new("skills", true, &skill), 0),
        false => Response::said(skill.text),
    })
}

// ----- ash run -----

fn run(
    args: RunArgs,
    limits: Overrides,
    has_dashes: bool,
    call: &hints::Call,
    is_json: bool,
) -> Result<Response, Error> {
    let current = std::env::current_dir().map_err(|error| {
        Error::new(
            ErrorCode::Directory,
            format!("cannot use the current directory: {error}"),
        )
    })?;
    let config = Config::resolve(
        &Overrides {
            max_total_chars: args.max_total_chars,
            concurrency: args.concurrency,
            timeout: args.timeout,
            ..limits
        },
        variable,
    )?;
    let words: Vec<Text> = args.command.into_iter().map(Text).collect();
    let line = match &words[..] {
        [line] if !has_dashes => Some(line),
        _ => None,
    };
    let script = match (&args.shell, line) {
        (Some(text), _) => Script::from_shell(&Text(text.clone())),
        (None, Some(line)) => {
            let Some(line) = line.0.to_str() else {
                return Err(Error::usage("the command line is not valid Unicode"));
            };
            Script::parse(line).map_err(|problem| {
                let message = call.explain(&problem, line, &args.dirs);
                Error::new(ErrorCode::UnsupportedSyntax, message)
            })?
        }
        (None, None) => Script::from_argv(&words).ok_or_else(|| {
            Error::usage("there is no command to run\nuse: ash run -- PROGRAM [ARGUMENT]...")
        })?,
    };
    let dirs = match args.dirs.is_empty() {
        true => vec![current.clone()],
        false => args.dirs,
    };
    let places = jobs::places(&dirs, &current)?;
    if args.stdin && places.len() > 1 {
        return Err(Error::usage("--stdin works with one directory only"));
    }
    let session = Session::open(variable, &current)?;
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
    if is_json {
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

fn copy_log(target: &Target, mut sink: impl FnMut(&[u8])) -> io::Result<()> {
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

// ----- ash log -----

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
    total_lines: usize,
    output: String,
    truncated: bool,
    omitted_lines: usize,
    error_lines: usize,
    error_lines_shown: usize,
    log: String,
}

fn log(args: &LogArgs, limits: &Overrides, is_json: bool) -> Result<Response, Error> {
    let current = std::env::current_dir().unwrap_or_default();
    let config = Config::resolve(limits, variable)?;
    let session = Session::open(variable, &current)?;
    let which = args.which.unwrap_or_default();
    let tail = args.tail.map(NonZeroUsize::get);
    if which.lines.is_some() && tail.is_some() {
        return Err(Error::usage("give either a range of lines or --tail"));
    }
    if args.raw && which.lines.is_none() && tail.is_none() {
        let log = jobs::log(&session, which, None)?;
        let mut out = io::stdout().lock();
        copy_log(&log.target, |bytes| drop(out.write_all(bytes)))
            .map_err(|error| jobs::cannot_read(&log.target, &error))?;
        return Ok(Response::said(String::new()));
    }
    let log = jobs::log(&session, which, tail)?;
    let target = &log.target;
    let failed = |error: io::Error| jobs::cannot_read(target, &error);
    let Some(part) = log.part else {
        if is_json {
            let body = fold::fold(&target.log, target.kind(), config.max_chars).map_err(failed)?;
            return Ok(log_json(target, &body, None));
        }
        let text = target.render(config.max_chars).map_err(failed)?;
        return Ok(Response::said(text));
    };
    if args.raw {
        let mut out = io::stdout().lock();
        let (start, end) = part.lines;
        let mut line = 1;
        copy_log(target, |bytes| {
            for piece in bytes.split_inclusive(|byte| *byte == b'\n') {
                if (start..=end).contains(&line) {
                    let _ = out.write_all(piece);
                }
                line += usize::from(piece.ends_with(b"\n"));
            }
        })
        .map_err(failed)?;
        return Ok(Response::said(String::new()));
    }
    if is_json {
        let body = fold::part(&target.log, part.lines, part.keep, config.max_chars);
        return Ok(log_json(target, &body.map_err(failed)?, Some(part)));
    }

    let mut head = target.head();
    let more = "[ash] More: ash log 99999999:99999999-99999999\n";
    let used =
        head.chars().count() + "[ash] Lines 99999999-99999999 of 99999999\n".len() + more.len();
    let room = config.max_chars.saturating_sub(used);
    let body = fold::part(&target.log, part.lines, part.keep, room).map_err(failed)?;
    if part.total > 0 {
        let (start, end) = shown_lines(&body, part.lines);
        let lines = match start == end {
            true => format!("Line {start}"),
            false => format!("Lines {start}-{end}"),
        };
        head += &format!("[ash] {lines} of {}\n", part.total);
    }
    let mut text = head + &body.text;
    if let Some((start, end)) = body.gaps.first() {
        text += &format!("[ash] More: ash log {}:{start}-{end}\n", target.run);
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
        job: None,
        slot: None,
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
