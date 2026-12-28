//! What `ash` takes on its command line, and where the command of somebody else
//! starts in it.

use std::ffi::{OsStr, OsString};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ash::cmdline::assignment;
use ash::config::{Overrides, parse_duration, parse_limit, parse_switch};
use ash::env_file;
use ash::http::Url;
use ash::jobs::Which;
use ash::model::Error;
use ash::rerun;
use ash::session::{Id, is_name};
use ash::targets::{Aim, Env, split_name};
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
    /// the Git or jj workspace]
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
    /// Run a command again, in the same directory and with the same options
    #[command(override_usage = "ash again [OPTIONS] [RUN]\nash @NAME again [OPTIONS]")]
    Again(AgainArgs),
    /// Run a script that runs commands and returns what matters
    #[command(
        override_usage = "ash eval [OPTIONS] 'CODE'\nash eval [OPTIONS] -f FILE\nash eval [OPTIONS] -"
    )]
    Eval(EvalArgs),
    /// Print the log of a run
    #[command(override_usage = "ash log [OPTIONS] [RUN][:START-END]")]
    Log(LogArgs),
    /// Start a command that goes on in the background, such as a server
    #[command(
        override_usage = "ash start [OPTIONS] NAME -- PROGRAM [ARGUMENT]...\nash start [OPTIONS] NAME 'COMMAND LINE'\nash start [OPTIONS] NAME --shell 'TEXT'"
    )]
    Start(StartArgs),
    /// Stop a command in the background and start it again as it was
    #[command(override_usage = "ash restart [OPTIONS] JOB")]
    Restart(RestartArgs),
    /// Wait until commands in the background have ended
    #[command(override_usage = "ash wait [OPTIONS] JOB...")]
    Wait(WaitArgs),
    /// Stop commands in the background
    #[command(override_usage = "ash stop [OPTIONS] JOB...\nash stop [OPTIONS] --all")]
    Stop(StopArgs),
    /// Choose the directory for the commands that follow
    #[command(override_usage = "ash use [OPTIONS] DIR\nash use [OPTIONS] @NAME\nash use -")]
    Use(UseArgs),
    /// Show the directory, the names and the last runs of the session
    #[command(override_usage = "ash status [OPTIONS] [JOB]")]
    Status {
        /// Show only this job or run, by its name or number
        #[arg(value_parser = Id::parse)]
        job: Option<Id>,
    },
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
    /// End everything that the session has started, and forget its directory and
    /// names
    End {
        /// Delete the logs too. Without this, `ash log` can print them for 7 days
        #[arg(long)]
        delete_logs: bool,

        /// What `ash` does anyway since 0.6.2
        #[arg(long, hide = true, conflicts_with = "delete_logs")]
        keep_logs: bool,
    },
    /// Show how much of what commands have printed was shown
    #[command(override_usage = "ash stats [OPTIONS]")]
    Stats,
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
            Self::Again(_) => "again",
            Self::Eval(_) => "eval",
            Self::Log(_) => "log",
            Self::Use(_) => "use",
            Self::Start(_) => "start",
            Self::Restart(_) => "restart",
            Self::Wait(_) => "wait",
            Self::Stop(_) => "stop",
            Self::Status { .. } => "status",
            Self::Bind(_) => "bind",
            Self::Unbind { .. } => "unbind",
            Self::End { .. } => "end",
            Self::Stats => "stats",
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

/// The directory of a command that has only one.
#[derive(clap::Args)]
pub struct TargetArg {
    /// Run in this directory [default: the one that `ash use` has chosen, or
    /// else the current one]
    #[arg(short = 'C', value_name = "DIR")]
    dir: Option<PathBuf>,

    /// Run in the directory with this name
    #[arg(short = 's', value_name = "NAME", value_parser = parse_slot, conflicts_with = "dir")]
    slot: Option<String>,
}

impl TargetArg {
    /// None or one.
    pub fn aims(self) -> Vec<Aim> {
        let slot = self.slot.map(Aim::Slot);
        self.dir.map(Aim::Dir).or(slot).into_iter().collect()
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

    #[command(flatten)]
    pub env: EnvFileArg,

    #[command(flatten)]
    pub how: HowArgs,
}

#[derive(clap::Args)]
pub struct AgainArgs {
    /// The number of a run or the name of a job [default: all runs of the latest
    /// call]. `ash again @NAME` is the same as `ash @NAME again`
    #[arg(value_name = "RUN", value_parser = parse_repeated)]
    pub which: Option<rerun::Which>,

    #[command(flatten)]
    pub how: HowArgs,
}

/// How to run a command, and what to show of it.
#[derive(clap::Args, Default, PartialEq)]
pub struct HowArgs {
    /// Leave commands that still run after this time to go on in the background,
    /// or never with `off` [env: ASH_DETACH_AFTER] [default: 15s]
    #[arg(long, value_name = "DURATION", value_parser = parse_switch)]
    pub detach_after: Option<Duration>,

    /// End the command after this time, such as 90s, 10m or 1h, and never with 0
    /// [env: ASH_JOB_TIMEOUT] [default: 30m]. With `--detach-after off` [env:
    /// ASH_TIMEOUT] [default: 110s]
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<Duration>,

    /// Commands that run at the same time [env: ASH_CONCURRENCY] [default: 4]
    #[arg(short = 'j', value_name = "N", value_parser = parse_limit)]
    pub concurrency: Option<NonZeroUsize>,

    /// With several directories: once a command has failed, end those that run and
    /// do not start the others
    #[arg(long)]
    pub fail_fast: bool,

    /// Characters shown of all commands together [env: ASH_MAX_TOTAL_CHARS]
    /// [default: 24000]
    #[arg(long, value_name = "N", value_parser = parse_limit)]
    pub max_total_chars: Option<NonZeroUsize>,

    /// Let the command read the standard input of ash, in one directory only and
    /// without the background
    #[arg(long)]
    pub stdin: bool,

    /// Print the whole output as it came, with colours and without a limit
    #[arg(long, conflicts_with = "json")]
    pub raw: bool,

    /// Show the output even if it is mostly that of the last time [env:
    /// ASH_DIFF=off]
    #[arg(long)]
    pub full: bool,
}

impl HowArgs {
    /// The limits that were given, with those that all commands share.
    pub fn limits(&self, shared: &Overrides) -> Result<Overrides, Error> {
        // What reads the input of `ash` cannot go on without it.
        let detach_after = match (self.stdin, self.detach_after) {
            (true, Some(time)) if !time.is_zero() => {
                let message = "a command with --stdin cannot go on in the background";
                return Err(Error::usage(message));
            }
            (true, _) => Some(Duration::ZERO),
            (false, given) => given,
        };
        Ok(Overrides {
            max_total_chars: self.max_total_chars,
            concurrency: self.concurrency,
            detach_after,
            timeout: self.timeout,
            fail_fast: self.fail_fast,
            ..shared.clone()
        })
    }
}

#[derive(clap::Args)]
pub struct EvalArgs {
    /// The script in JavaScript, or `-` to read it from the standard input
    #[arg(value_name = "CODE", allow_hyphen_values = true)]
    pub code: Option<OsString>,

    /// Read the script from this file
    #[arg(short = 'f', value_name = "FILE", conflicts_with = "code")]
    pub file: Option<PathBuf>,

    #[command(flatten)]
    pub target: TargetArg,

    /// Let `ash.aed` change this file, or the files in this directory. Can be
    /// repeated
    #[arg(long, value_name = "PATH")]
    pub edit: Vec<PathBuf>,

    /// End the script after this time, with all of its commands, and never with
    /// 0 [env: ASH_TIMEOUT] [default: 110s]
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<Duration>,

    /// Commands that run at the same time [env: ASH_CONCURRENCY] [default: 4]
    #[arg(short = 'j', value_name = "N", value_parser = parse_limit)]
    pub concurrency: Option<NonZeroUsize>,

    /// Print the result without a limit
    #[arg(long, conflicts_with = "json")]
    pub raw: bool,
}

#[derive(clap::Args)]
pub struct StartArgs {
    /// Stands for the job from now on, as in `ash stop NAME`
    #[arg(value_parser = parse_job)]
    pub name: Option<String>,

    /// The command, in the same forms as for `ash run`
    #[arg(value_name = "COMMAND")]
    pub command: Vec<OsString>,

    #[command(flatten)]
    pub target: TargetArg,

    /// Let the shell of the system run this text
    #[arg(long, value_name = "TEXT", conflicts_with = "command")]
    pub shell: Option<OsString>,

    #[command(flatten)]
    pub env: EnvFileArg,

    /// Return when this port on this machine accepts connections
    #[arg(long, value_name = "PORT", value_parser = clap::value_parser!(u16).range(1..))]
    pub wait_port: Option<u16>,

    /// Return when this address on this machine answers with 2xx or 3xx, such as
    /// http://127.0.0.1:3000/health
    #[arg(long, value_name = "URL", value_parser = clap::value_parser!(Url))]
    pub wait_http: Option<Url>,

    /// Return when a line of the output matches this regular expression
    #[arg(long, value_name = "REGEX")]
    pub wait_pattern: Option<String>,

    /// Return after this time even if it is not ready, which then goes on
    /// [default: 30s]
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub wait_timeout: Option<Duration>,
}

#[derive(clap::Args)]
pub struct RestartArgs {
    /// The name or the number of the job, as in `ash restart api-srv`
    #[arg(value_name = "JOB", value_parser = Id::parse)]
    pub job: Option<Id>,
}

#[derive(clap::Args)]
pub struct WaitArgs {
    /// Names or numbers, as in `ash wait api-build-7f3a 13`
    #[arg(value_name = "JOB", value_parser = Id::parse)]
    pub jobs: Vec<Id>,

    /// Return after this time even if they still run, and never with 0 [default:
    /// 110s]
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub timeout: Option<Duration>,

    /// Characters shown of all commands together [env: ASH_MAX_TOTAL_CHARS]
    /// [default: 24000]
    #[arg(long, value_name = "N", value_parser = parse_limit)]
    pub max_total_chars: Option<NonZeroUsize>,

    /// Print the whole output as it came, with colours and without a limit
    #[arg(long, conflicts_with = "json")]
    pub raw: bool,
}

#[derive(clap::Args)]
pub struct StopArgs {
    /// Names or numbers, as in `ash stop api-srv 13`
    #[arg(value_name = "JOB", value_parser = Id::parse)]
    pub jobs: Vec<Id>,

    /// Stop everything that runs in the background
    #[arg(long, conflicts_with = "jobs")]
    pub all: bool,

    /// Time to clean up before it is killed [default: 5s]
    #[arg(long, value_name = "DURATION", value_parser = parse_duration)]
    pub grace: Option<Duration>,
}

#[derive(clap::Args)]
pub struct LogArgs {
    /// The number of the run or the name of the job, and the lines to print, as in
    /// 12, api-srv, 12:22-240 or :22-240 [default: the latest run]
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
pub struct EnvFileArg {
    /// Read variables for the command from this file at each start, can be
    /// repeated
    #[arg(long = "env-file", value_name = "PATH")]
    files: Vec<PathBuf>,
}

impl EnvFileArg {
    pub fn paths(self, current: &Path) -> Vec<Text> {
        env_file::paths(self.files, current)
    }
}

#[derive(clap::Args)]
pub struct EnvArgs {
    /// Set this variable for commands in the directory, can be repeated
    #[arg(long = "env", value_name = "KEY=VALUE")]
    env: Vec<OsString>,

    #[command(flatten)]
    files: EnvFileArg,
}

impl EnvArgs {
    pub fn parse(self, current: &Path) -> Result<Env, Error> {
        let parse = |given: OsString| {
            let given = Text(given);
            assignment(&given).ok_or_else(|| {
                let given = given.shown();
                Error::usage(format!(
                    "'{given}' for --env does not have the form KEY=VALUE"
                ))
            })
        };
        let vars = self.env.into_iter().map(parse).collect::<Result<_, _>>()?;
        let env = Env {
            files: self.files.paths(current),
            vars,
        };
        env_file::variables(&env)?;
        Ok(env)
    }
}

/// `12`, `api-srv` or `@api`
fn parse_repeated(text: &str) -> Result<rerun::Which, String> {
    match text.strip_prefix('@') {
        Some(name) if is_name(name) && name != "all" => Ok(rerun::Which::In(name.to_owned())),
        Some(_) => Err("it takes one name and nothing else, as in: ash @api again".to_owned()),
        None => Id::parse(text).map(rerun::Which::Run),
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
        _ if name.contains('/') && split_name(Path::new(&args[at])).is_some() => {
            vec!["run".into(), "-C".into(), args[at].clone()]
        }
        name => vec!["run".into(), "-s".into(), name.into()],
    };
    let mut args = args;
    args.splice(at..=at, words);
    args
}

/// `ash @api again --full` becomes `ash again @api --full`, while `ash @api -- again`
/// runs a program. `args` is as it was given, and `replaced` as `replace_slot` has
/// made it.
pub fn replace_again(
    args: &[OsString],
    replaced: &[OsString],
    given: Given,
) -> Option<Vec<OsString>> {
    let at = command_index(args)?;
    // What stands before the command is the same length in both, seen from its end.
    let rest = &replaced[given.start..];
    if given.has_dashes || args[at].to_str()?.strip_prefix('@').is_none() || rest[0] != "again" {
        return None;
    }
    let options = &args[at + 1..args.len() - rest.len()];
    let words = [OsString::from("again"), args[at].clone()];
    let all = args[..at].iter().chain(&words).chain(options);
    Some(all.chain(&rest[1..]).cloned().collect())
}

fn parse_job(name: &str) -> Result<String, String> {
    match is_name(name) {
        true => Ok(name.to_owned()),
        false => Err(
            "a job needs a name first, of lowercase letters, digits, '-' and '_', as in: ash \
             start api-srv -- npm run dev"
                .to_owned(),
        ),
    }
}

/// Where the command starts that `ash` is to run. Everything from there on is
/// not for `ash`, not even `--help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Given {
    /// Index of `run` or `start`.
    pub verb: usize,
    /// Index of the name of the job, after `start`.
    pub name: Option<usize>,
    /// Index of the first word of the command.
    pub start: usize,
    pub has_dashes: bool,
}

/// Finds it with the options that `clap` knows. `None` if this is another
/// command, or if an option is unknown, which `clap` then reports.
pub fn given_command(cli: &Command, args: &[OsString]) -> Option<Given> {
    let verb = command_index(args)?;
    let is_start = match args[verb].to_str()? {
        "run" => false,
        "start" => true,
        _ => return None,
    };
    let command = cli.find_subcommand(&args[verb])?;
    let known: Vec<&Arg> = command.get_arguments().collect();
    let mut name = None;
    let mut index = verb + 1;
    let given = |name, start, has_dashes| {
        Some(Given {
            verb,
            name,
            start,
            has_dashes,
        })
    };
    while let Some(arg) = args.get(index) {
        let text = arg.to_string_lossy();
        if text == "--" {
            return given(name, index + 1, true);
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
        } else if is_start && name.is_none() {
            name = Some(index);
            index += 1;
        } else {
            return given(name, index, false);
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
