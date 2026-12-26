mod cli;
mod commands;
mod hints;
mod skills;

use std::ffi::OsString;
use std::process::ExitCode;
use std::time::Instant;

use ash::config::Overrides;
use ash::model::{Envelope, Error, exit};
use ash::text::use_session_option;
use ash::{cleanup, supervisor};
use clap::Command;
use clap::error::ErrorKind;
use cli::{Cli, Given, Subcommand};
use commands::{Context, Response};

fn main() -> ExitCode {
    let called_at = Instant::now();
    let mut args: Vec<OsString> = std::env::args_os().collect();
    // What `ash` starts of itself.
    let hidden = args.get(1).and_then(|arg| arg.to_str());
    let hidden = match hidden {
        Some(supervisor::COMMAND) => Some(supervisor::main()),
        Some(cleanup::COMMAND) => Some(cleanup::main()),
        _ => None,
    };
    if let Some(result) = hidden {
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }

    args = cli::replace_slot(args);
    let mut definition = Cli::definition();
    let given = cli::given_command(&definition, &args);
    let own = &args[..given.map_or(args.len(), |given| given.start)];
    let is_json = own.iter().any(|arg| arg == "--json");
    if let Some((name, rest)) = cli::command_of(&args)
        && let Some(message) = hints::for_unknown(&name.to_string_lossy(), rest, &definition)
    {
        return Response::refused(None, Error::usage(message), is_json).print();
    }
    let original = args.clone();
    if let Some(given) = given
        && !given.has_dashes
    {
        args.insert(given.start, "--".into());
    }
    let response = match Cli::parse_args(&mut definition, &args) {
        Ok(cli) => execute(cli, given, &original, called_at),
        Err(error) => explain(&error, &definition, &original, is_json),
    };
    response.print()
}

fn execute(cli: Cli, given: Option<Given>, args: &[OsString], called_at: Instant) -> Response {
    let context = Context {
        is_json: cli.json,
        limits: Overrides {
            max_chars: cli.max_chars,
            ..Overrides::default()
        },
        session: cli.session,
        current: std::env::current_dir().unwrap_or_default(),
    };
    if let Some(id) = &context.session {
        use_session_option(id);
    }
    let name = cli.command.name();
    let result = match cli.command {
        Subcommand::Run(args_of_run) => {
            let call = hints::Call::new(args, given);
            commands::run::run(&context, args_of_run, &call, called_at)
        }
        Subcommand::Again(args) => commands::again::again(&context, args, called_at),
        Subcommand::Eval(args) => commands::eval::eval(&context, args, called_at),
        Subcommand::Log(args) => commands::log::log(&context, args),
        Subcommand::Use(args) => commands::session::choose(&context, args),
        Subcommand::Start(args_of_start) => {
            let has_name = given.is_none_or(|given| given.name.is_some());
            let call = hints::Call::new(args, given);
            commands::background::start(&context, args_of_start, has_name, &call)
        }
        Subcommand::Restart(args) => commands::background::restart(&context, args),
        Subcommand::Wait(args) => commands::background::wait(&context, args),
        Subcommand::Stop(args) => commands::background::stop(&context, args),
        Subcommand::Status { job: None } => commands::session::status(&context),
        Subcommand::Status { job: Some(id) } => commands::background::status(&context, &id),
        Subcommand::Bind(args) => commands::session::bind(&context, args),
        Subcommand::Unbind { name } => commands::session::unbind(&context, &name),
        Subcommand::End { delete_logs, .. } => commands::session::end(&context, delete_logs),
        Subcommand::Stats => commands::stats::stats(&context),
        Subcommand::Skills { command } => skill(command.as_deref(), cli.json),
    };
    let response = result.unwrap_or_else(|error| Response::refused(Some(name), error, cli.json));
    response.count(name);
    response
}

/// Answers what `clap` did not take, or a wish for help.
fn explain(
    error: &clap::Error,
    definition: &Command,
    args: &[OsString],
    is_json: bool,
) -> Response {
    let command = cli::command_of(args).map(|(name, _)| name.to_string_lossy());
    match error.kind() {
        ErrorKind::DisplayHelp => Response::said(skills::of(command.as_deref()).text),
        ErrorKind::DisplayVersion => Response::said(error.to_string()),
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => Response {
            error: skills::of(None).text,
            exit: exit::FAILURE,
            ..Response::said(String::new())
        },
        _ => {
            let message = error.to_string();
            let message = message.trim().strip_prefix("error: ").unwrap_or(&message);
            let mut message = message.trim().to_owned();
            if error.kind() == ErrorKind::UnknownArgument && args.iter().any(|arg| arg == "--edit")
            {
                message += "\n\n--edit takes one path: --edit a.rs --edit b.rs";
            }
            let mut names = definition.get_subcommands().map(Command::get_name);
            // The definition has the name for as long as the program runs.
            let name = names.find(|name| Some(*name) == command.as_deref());
            let name = name.map(|name| &*name.to_owned().leak());
            Response::refused(name, Error::usage(message), is_json)
        }
    }
}

fn skill(command: Option<&str>, is_json: bool) -> Result<Response, Error> {
    let skill = skills::find(command)?;
    Ok(match is_json {
        true => Response::json(&Envelope::new("skills", true, &skill), 0),
        false => Response::said(skill.text),
    })
}
