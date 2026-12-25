//! What to write instead of a command that `ash` does not take. Nothing of it is
//! ever run.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ard::resume::command_line;
use ard::similar;
use ash::cmdline::{Kind, Problem};
use ash::jobs::variable;
use ash::model::exit;
use ash::output::Target;
use ash::program;
use ash::text::Text;
use clap::Command;

fn shown(args: &[OsString]) -> String {
    command_line(args).unwrap_or_default()
}

fn ash(args: &[&str], rest: &[OsString]) -> String {
    let args = ["ash"].iter().chain(args).map(OsString::from);
    let args: Vec<OsString> = args.chain(rest.iter().cloned()).collect();
    shown(&args)
}

// ----- Commands that do not exist -----

/// Explains the first word if it is no command of `ash`.
pub fn for_unknown(name: &str, rest: &[OsString], cli: &Command) -> Option<String> {
    let known = || {
        cli.get_subcommands()
            .flat_map(Command::get_name_and_visible_aliases)
    };
    if known().any(|known| known == name) || name == "help" {
        return None;
    }
    if name == "-c" {
        let text = rest.first().cloned().unwrap_or_else(|| "TEXT".into());
        let command = ash(&["run", "--shell"], &[text]);
        return Some(format!("{NOT_ALMQUIST}\nuse: {command}"));
    }
    let program = || {
        let words = [&[OsString::from(name)], rest].concat();
        // A whole command line as one argument
        match rest.is_empty() && name.contains([' ', '\n']) {
            true => ash(&["run"], &words),
            false => ash(&["run", "--"], &words),
        }
    };
    if name.ends_with(".sh") && !name.contains(' ') {
        let command = ash(&["run", "--", "sh", name], rest);
        return Some(format!("{NOT_ALMQUIST}\nuse: {command}"));
    }
    // Under `ash daemon`, the same commands had another name once.
    let (name, rest) = match (name, rest) {
        ("daemon" | "sessions", [inner, rest @ ..]) => (inner.to_str()?, rest),
        ("daemon" | "sessions", []) => ("ps", rest),
        _ => (name, rest),
    };
    let dir = rest
        .first()
        .filter(|dir| !dir.to_string_lossy().starts_with('-'));
    let dir = dir.cloned().unwrap_or_else(|| "DIR".into());
    let unknown = || format!("no command is called '{name}'");
    let use_dir = || ash(&["use"], std::slice::from_ref(&dir));
    let (reason, command) = match name {
        "cd" | "enter" | "entry" => (unknown(), use_dir()),
        "new" => {
            let reason = "sessions start by themselves, so there is no command for it";
            (reason.to_owned(), use_dir())
        }
        "exit" | "quit" | "close" | "clean" => (unknown(), "ash end".to_owned()),
        "list" | "ls" | "ps" | "jobs" => (unknown(), "ash status".to_owned()),
        "logs" | "tail" => (unknown(), ash(&["log"], rest)),
        "stop" | "kill" => {
            let reason = "'ash stop' comes with a later version; so far, nothing runs on after \
                          'ash run', and --timeout ends a command";
            return Some(reason.to_owned());
        }
        "exec" => (unknown(), ash(&["run"], rest)),
        "start" | "bg" => {
            let reason = later("'ash start'");
            if cfg!(windows) {
                return Some(format!("{reason}; so far, {NOTHING_STAYS}"));
            }
            (reason, "ash run --shell 'PROGRAM > FILE 2>&1 &'".to_owned())
        }
        "wait" => (
            later("'ash wait'"),
            "ash run --timeout 10m -- PROGRAM".to_owned(),
        ),
        "again" | "rerun" => (later("'ash again'"), "ash run -- PROGRAM".to_owned()),
        "eval" => (
            later("'ash eval'"),
            "ash run -C DIR -C DIR -- PROGRAM".to_owned(),
        ),
        // After `daemon`
        name if known().any(|known| known == name) => {
            let reason = "the commands for jobs stand by themselves";
            (reason.to_owned(), ash(&[name], rest))
        }
        _ => {
            let reason = unknown();
            let mut message = match similar::closest(name, known()) {
                Some(close) => format!("{reason}; did you mean 'ash {close}'?"),
                None => reason,
            };
            message += &format!("\nto run a program: {}", program());
            return Some(message);
        }
    };
    let mut message = format!("{reason}\nuse: {command}");
    // `ash ls` can also mean the program.
    let path = variable("PATH");
    let is_program = program::find(name.as_ref(), path.as_deref(), None, Path::new("/")).is_ok();
    if is_program && !matches!(name, "cd" | "wait" | "bg" | "jobs") {
        message += &format!("\nto run the program {name}: {}", program());
    }
    Some(message)
}

/// On Windows, a process in the background holds the output of `ash` even if it
/// has another one, and so it is ended.
const NOTHING_STAYS: &str = "nothing can go on after 'ash run' on Windows";

const NOT_ALMQUIST: &str = "this ash runs commands for agents (aglet.dev), it is not the \
                            Almquist shell";

fn later(what: &str) -> String {
    let verb = if what.starts_with('\'') {
        "comes"
    } else {
        "come"
    };
    format!("{what} {verb} with a later version of ash")
}

// ----- Command lines that ash cannot run -----

/// A call of `ash run`, to write it in another way.
pub struct Call {
    /// The options before the command, without `--`.
    options: Vec<OsString>,
}

impl Call {
    /// `at` has the index of `run` and that of the command.
    pub fn new(args: &[OsString], at: Option<(usize, usize)>) -> Self {
        let (run, start) = at.unwrap_or((args.len(), args.len()));
        let before = args.get(1..run).unwrap_or_default();
        let after = args.get(run + 1..start).unwrap_or_default();
        let options = before.iter().chain(after).filter(|arg| *arg != "--");
        Self {
            options: options.cloned().collect(),
        }
    }

    fn with(&self, rest: &[&str]) -> String {
        let rest: Vec<OsString> = rest.iter().map(OsString::from).collect();
        ash(&["run"], &[&self.options[..], &rest].concat())
    }

    /// The options without the directories, also those that have a name.
    fn without_dirs(&self) -> Vec<OsString> {
        let mut options = Vec::new();
        let mut given = self.options.iter();
        while let Some(option) = given.next() {
            let text = option.to_string_lossy();
            if text == "-C" || text == "-s" {
                given.next();
            } else if text != "--all" && !text.starts_with("-C") && !text.starts_with("-s") {
                options.push(option.clone());
            }
        }
        options
    }

    /// `dirs` are those that the command was meant for. None stands for the
    /// current one.
    pub fn explain(&self, problem: &Problem, line: &str, dirs: &[PathBuf]) -> String {
        if is_file(line, dirs) {
            let command = self.with(&["--", line]);
            return format!("{problem}\nif it is the path of a program: {command}");
        }
        match &problem.kind {
            Kind::Malformed => problem.to_string(),
            Kind::Unsupported if problem.found == "&" && cfg!(windows) => {
                format!("{problem}\n{NOTHING_STAYS}; to run one after the other, write ';'")
            }
            Kind::Unsupported if problem.found == "&" => format!(
                "{problem}\nto leave it running, send its output to a file: {}",
                self.with(&["--shell", &in_background(line)])
            ),
            Kind::Unsupported => {
                format!(
                    "{problem}\na shell can run it: {}",
                    self.with(&["--shell", line])
                )
            }
            Kind::ChangeDirectory { dir, rest } => {
                let mut args = self.without_dirs();
                let current = [PathBuf::new()];
                let dirs = if dirs.is_empty() { &current[..] } else { dirs };
                let dirs = dirs.iter().map(|base| base.join(dir).into_os_string());
                let args_of_dirs: Vec<OsString> = dirs.collect();
                for dir in &args_of_dirs {
                    args.extend(["-C".into(), dir.clone()]);
                }
                if rest.is_empty() {
                    args.extend(["--".into(), "PROGRAM".into()]);
                } else {
                    args.push(rest.into());
                }
                let mut message = format!("{problem}\nuse: {}", ash(&["run"], &args));
                if let [dir] = &args_of_dirs[..] {
                    let command = ash(&["use"], std::slice::from_ref(dir));
                    message += &format!("\nor, for all commands that follow: {command}");
                }
                message
            }
        }
    }

    /// Adds what to write instead to programs that were not found.
    pub fn add_notes(&self, targets: &mut [Target], words: &[Text], has_dashes: bool) {
        let Some(name) = words.first().map(Text::shown) else {
            return;
        };
        let is_line = words.len() == 1 && !has_dashes;
        let note = if is_line {
            let dirs: Vec<PathBuf> = targets.iter().map(|target| (&target.dir).into()).collect();
            if name.contains(' ') && is_file(&name, &dirs) {
                let command = self.with(&["--", &name]);
                format!("if it is the path of a program: {command}")
            } else if cfg!(windows) && name.contains('|') {
                "a long output is cut without 'tail' or 'head', and 'ash log' prints the rest"
                    .to_owned()
            } else {
                return;
            }
        } else if words.len() == 1 && name.contains([' ', '&', '|', ';', '>', '<']) {
            let command = self.with(&[&name]);
            format!("after '--', this is the name of a program; for a command line: {command}")
        } else if name.contains(' ') {
            "the first argument is the name of the program; put a whole command line into one \
             argument, without '--'"
                .to_owned()
        } else if let Some(slot) = name.strip_prefix('@') {
            let rest = words[1..].iter().map(|word| word.0.clone());
            let rest: Vec<OsString> = rest.skip_while(|word| word == "--").collect();
            let command = ash(&[&format!("@{slot}"), "--"], &rest);
            format!("a name takes the place of 'run': {command}")
        } else if name == "cd" {
            let dir = words.get(1).map_or("DIR".into(), Text::shown);
            let command = ash(&["run", "-C", &dir, "--", "PROGRAM"], &[]);
            format!("no 'cd' is needed: {command}")
        } else {
            return;
        };
        for target in targets {
            if target.outcome.exit_code == Some(exit::NOT_FOUND) && !target.outcome.notes.is_empty()
            {
                target.outcome.notes.push(note.clone());
            }
        }
    }
}

/// Whether the text is a path that somebody has forgotten to mark.
fn is_file(text: &str, dirs: &[PathBuf]) -> bool {
    let current = [PathBuf::new()];
    let dirs = if dirs.is_empty() { &current[..] } else { dirs };
    program::has_folder(text.as_ref()) && dirs.iter().any(|dir| dir.join(text).is_file())
}

/// Without a file for its output, the program would be ended with the shell.
fn in_background(line: &str) -> String {
    let line = line.trim_end();
    match line.strip_suffix('&') {
        Some(program) if !program.contains('>') => {
            format!("{} > output.log 2>&1 &", program.trim_end())
        }
        _ => line.to_owned(),
    }
}
