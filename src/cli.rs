//! What `ash` takes on its command line, and where the command of somebody else
//! starts in it.

use std::ffi::{OsStr, OsString};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::time::Duration;

use ash::cmdline::assignment;
use ash::config::{parse_duration, parse_limit};
use ash::jobs::Which;
use ash::model::Error;
use ash::session::is_name;
use ash::targets::{Aim, Env};
use ash::text::Text;
use clap::{Arg, ArgMatches, Command, CommandFactory, Parser};

/// Run commands in several directories, for AI agents.
#[derive(Parser)]
#[command(
    name = "ash",
    version,
    arg_required_else_help = true,
    disable_help_subcommand = true,
    override_usage = "ash COMMAND [OPTIONS]"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Subcommand,

    /// Print the result as one JSON object
    #[arg(long, global = true)]
    pub json: bool,

    /// Characters shown of one command [env: ASH_MAX_CHARS] [default: 8000]
    #[arg(long, global = true, value_name = "N", value_parser = parse_limit)]
    pub max_chars: Option<NonZeroUsize>,

    /// Use this session [env: ASH_SESSION] [default: that of Claude Code or of
    /// the Git worktree]
    #[arg(long, global = true, value_name = "ID")]
    pub session: Option<String>,
}

#[derive(clap::Subcommand)]
pub enum Subcommand {
    /// Run a command in one or several directories
    #[command(
        override_usage = "ash run [OPTIONS] -- PROGRAM [ARGUMENT]...\nash run [OPTIONS] 'COMMAND LINE'\nash run [OPTIONS] --shell 'TEXT'"
    )]
    Run(RunArgs),
    /// Print the log of a run
    #[command(override_usage = "ash log [OPTIONS] [RUN][:START-END]")]
    Log(LogArgs),
    /// Choose the directory for the commands that follow
    #[command(override_usage = "ash use [OPTIONS] DIR\nash use [OPTIONS] @NAME\nash use -")]
    Use(UseArgs),
    /// Show the directory, the names and the last runs of the session
    Status,
    /// Give a directory a name
    #[command(override_usage = "ash bind [OPTIONS] NAME DIR")]
    Bind(BindArgs),
    /// Take a name away
    #[command(override_usage = "ash unbind NAME")]
    Unbind {
        /// The name
        #[arg(value_parser = parse_slot)]
        name: String,
    },
    /// End everything that the session has started, and forget it
    End {
        /// Keep the logs of runs that have failed, and print where they are
        #[arg(long)]
        keep_logs: bool,
    },
    /// Print the skill of a command, or that of the whole program
    #[command(alias = "help")]
    Skills {
        /// The command [default: the program as a whole]
        command: Option<String>,
    },
}

impl Subcommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Run(_) => "run",
            Self::Log(_) => "log",
            Self::Use(_) => "use",
            Self::Status => "status",
            Self::Bind(_) => "bind",
            Self::Unbind { .. } => "unbind",
            Self::End { .. } => "end",
            Self::Skills { .. } => "skills",
        }
    }
}

/// The directories to run in.
#[derive(clap::Args)]
pub struct TargetArgs {
    /// Run in this directory, can be repeated [default: the one that `ash use`
    /// has chosen, or else the current one]
    #[arg(short = 'C', value_name = "DIR")]
    dirs: Vec<PathBuf>,

    /// Run in the directory with this name, can be repeated. `ash @NAME` is the
    /// same as `ash run -s NAME`
    #[arg(short = 's', value_name = "NAME", value_parser = parse_slot)]
    slots: Vec<String>,

    /// Run in every directory that has a name. `ash @all` is the same as `ash
    /// run --all`
    #[arg(long)]
    all: bool,

    /// Those three in the order in which they were given.
    #[arg(skip)]
    pub aims: Vec<Aim>,
}

impl TargetArgs {
    /// `clap` only knows the order of each option by itself.
    fn sort(&mut self, matches: &ArgMatches) {
        let indices = |id: &str| matches.indices_of(id).into_iter().flatten();
        let dirs = std::mem::take(&mut self.dirs).into_iter().map(Aim::Dir);
        let slots = std::mem::take(&mut self.slots).into_iter().map(Aim::Slot);
        let mut aims: Vec<(usize, Aim)> = indices("dirs").zip(dirs).collect();
        aims.extend(indices("slots").zip(slots));
        if self.all {
            aims.extend(indices("all").next().map(|index| (index, Aim::All)));
        }
        aims.sort_by_key(|(index, _)| *index);
        self.aims = aims.into_iter().map(|(_, aim)| aim).collect();
    }
}

#[derive(clap::Args)]
pub struct RunArgs {
    /// The command: a program and its arguments after `--`, or a whole command
    /// line as one argument without `--`
    #[arg(value_name = "COMMAND")]
    pub command: Vec<OsString>,

    #[command(flatten)]
    pub targets: TargetArgs,

    /// Let the shell of the system run this text
    #[arg(long, value_name = "TEXT", conflicts_with = "command")]
    pub shell: Option<OsString>,

    /// End the command after this time, such as 90s, 10m or 1h, and never with 0
    /// [env: ASH_TIMEOUT] [default: 110s]
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<Duration>,

    /// Commands that run at the same time [env: ASH_CONCURRENCY] [default: 4]
    #[arg(short = 'j', value_name = "N", value_parser = parse_limit)]
    pub concurrency: Option<NonZeroUsize>,

    /// Characters shown of all commands together [env: ASH_MAX_TOTAL_CHARS]
    /// [default: 24000]
    #[arg(long, value_name = "N", value_parser = parse_limit)]
    pub max_total_chars: Option<NonZeroUsize>,

    /// Let the command read the standard input of ash, in one directory only
    #[arg(long)]
    pub stdin: bool,

    /// Print the whole output as it came, with colours and without a limit
    #[arg(long, conflicts_with = "json")]
    pub raw: bool,
}

#[derive(clap::Args)]
pub struct LogArgs {
    /// The number of the run, and the lines to print, as in 12, 12:22-240 or
    /// :22-240 [default: the latest run]
    #[arg(value_name = "RUN", value_parser = Which::parse)]
    pub which: Option<Which>,

    /// Print only the last lines
    #[arg(long, value_name = "N", value_parser = parse_limit)]
    pub tail: Option<NonZeroUsize>,

    /// Print the log as it was written, with colours and without a limit
    #[arg(long, conflicts_with = "json")]
    pub raw: bool,
}

#[derive(clap::Args)]
pub struct UseArgs {
    /// The directory, `@` and its name, or `-` for the one before
    #[arg(value_name = "DIR")]
    pub dir: Option<OsString>,

    #[command(flatten)]
    pub env: EnvArgs,
}

#[derive(clap::Args)]
pub struct BindArgs {
    /// Letters, digits, `-` and `_`, such as api
    #[arg(value_parser = parse_slot)]
    pub name: String,

    /// The directory
    pub dir: PathBuf,

    #[command(flatten)]
    pub env: EnvArgs,

    /// Replace what the name stands for so far
    #[arg(long)]
    pub force: bool,
}

#[derive(clap::Args)]
pub struct EnvArgs {
    /// Set this variable for commands in the directory, can be repeated
    #[arg(long = "env", value_name = "KEY=VALUE")]
    env: Vec<OsString>,
}

impl EnvArgs {
    pub fn parse(self) -> Result<Env, Error> {
        let parse = |given: OsString| {
            let given = Text(given);
            assignment(&given).ok_or_else(|| {
                let given = given.shown();
                Error::usage(format!(
                    "'{given}' for --env does not have the form KEY=VALUE"
                ))
            })
        };
        self.env.into_iter().map(parse).collect()
    }
}

fn parse_slot(name: &str) -> Result<String, String> {
    if name == "all" {
        return Err("'all' stands for every directory that has a name".to_owned());
    }
    match is_name(name) {
        true => Ok(name.to_owned()),
        false => Err(
            "a name has lowercase letters, digits, '-' and '_', and at least one letter".to_owned(),
        ),
    }
}

impl Cli {
    /// Everything that `clap` knows. To build it takes a while, so once has to be
    /// enough.
    pub fn definition() -> Command {
        let mut command = Self::command();
        command.build();
        command
    }

    pub fn parse_args(definition: &mut Command, args: &[OsString]) -> Result<Self, clap::Error> {
        use clap::FromArgMatches;

        let matches = definition.try_get_matches_from_mut(args)?;
        let mut cli = Self::from_arg_matches(&matches)?;
        if let Some((_, matches)) = matches.subcommand()
            && let Subcommand::Run(args) = &mut cli.command
        {
            args.targets.sort(matches);
        }
        Ok(cli)
    }
}

/// `ash @api ...` becomes `ash run -s api ...`.
pub fn replace_slot(args: Vec<OsString>) -> Vec<OsString> {
    let Some(at) = command_index(&args) else {
        return args;
    };
    let name = args[at].to_str().and_then(|name| name.strip_prefix('@'));
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return args;
    };
    let words = match name {
        "all" => vec!["run".into(), "--all".into()],
        name => vec!["run".into(), "-s".into(), name.into()],
    };
    let mut args = args;
    args.splice(at..=at, words);
    args
}

/// Where the command starts that `ash` is to run. Everything from there on is
/// not for `ash`, not even `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Given {
    /// Index of `run`.
    pub run: usize,
    /// Index of the first word of the command.
    pub start: usize,
    pub has_dashes: bool,
}

/// Finds it with the options that `clap` knows. `None` if this is another
/// command, or if an option is unknown, which `clap` then reports.
pub fn given_command(cli: &Command, args: &[OsString]) -> Option<Given> {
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
pub fn command_of(args: &[OsString]) -> Option<(&OsStr, &[OsString])> {
    let index = command_index(args)?;
    Some((&args[index], &args[index + 1..]))
}

fn command_index(args: &[OsString]) -> Option<usize> {
    let mut index = 1;
    while let Some(arg) = args.get(index) {
        let text = arg.to_string_lossy();
        if !text.starts_with('-') || text == "-c" {
            return Some(index);
        }
        let takes_value = matches!(&*text, "--max-chars" | "--session");
        index += 1 + usize::from(takes_value);
    }
    None
}
