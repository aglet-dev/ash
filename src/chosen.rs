//! What `ard` and `aed` print. They have a limit of their own and say how to read
//! on, so it was already chosen by a tool that knows the file. To cut it once more
//! would lose what was asked for, and the text of a document would count as errors.
//!
//! So an output is shown as it is if nothing else has a part in it. That of
//! `cargo test; ard read a.rs` is mostly a log, and is treated as one.

use std::path::Path;

use crate::cmdline::{Script, Simple, Step};
use crate::text::Text;

/// Whether all that this shows comes from them.
pub fn is_all_theirs(script: &Script) -> bool {
    let of_shell = match &script.steps[..] {
        [step] => step.commands.first().and_then(|only| only.shell.as_ref()),
        _ => None,
    };
    let Some(text) = of_shell else {
        return script.steps.iter().all(is_theirs);
    };
    // `cmd` has another language.
    let text = text.0.to_str().filter(|_| cfg!(unix));
    let Some(Script { steps }) = text.and_then(Script::outline) else {
        return false;
    };
    steps.iter().any(is_theirs) && steps.iter().all(|step| is_theirs(step) || is_cd(step))
}

/// What goes into `aed` are changes, and what it prints is its own. What goes into
/// `ard` can be a log, of which it only shows a part, as `ash` does.
fn is_theirs(step: &Step) -> bool {
    let is = |command: &Simple, tool: &str| {
        let program = command.argv.first();
        program.is_some_and(|program| is_program(program, tool))
    };
    let is_one = |command: &Simple| is(command, "ard") || is(command, "aed");
    let last = step.commands.last();
    last.is_some_and(|last| is(last, "aed")) || step.commands.iter().all(is_one)
}

/// `ard`, `/opt/bin/ard`, and `ard.exe` on Windows.
fn is_program(program: &Text, name: &str) -> bool {
    let file = program.as_path().file_name().unwrap_or_default();
    match file.to_str() {
        Some(file) if cfg!(windows) => {
            let file = file.to_ascii_lowercase();
            file.strip_suffix(".exe").unwrap_or(&file) == name
        }
        file => file == Some(name),
    }
}

/// Only a shell has it, and it prints nothing.
fn is_cd(step: &Step) -> bool {
    let program = step.commands[0].argv.first().map(Text::as_path);
    step.commands.len() == 1 && program == Some(Path::new("cd"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_else_has_a_part_in_it() {
        for line in [
            "ard read a.rs",
            "aed apply a.rs < change",
            "/opt/tools/ard read a.rs",
            "RUST_LOG=off ./ard read a.rs",
            "ard map . && ard read a.rs",
            "aed undo || ard read a.rs; ard map .",
            "cat change | aed apply a.rs",
            "ard read a.rs --json | ard read -",
        ] {
            assert!(is_all_theirs(&Script::parse(line).unwrap()), "{line}");
        }
        for line in [
            "cargo test; ard read a.rs",
            "cargo test && ard read a.rs",
            "aed undo && cargo test",
            "cargo test 2>&1 | ard",
            "ard read a.rs | grep x",
            "cargo run --bin ard",
            "ard-old read a.rs",
            "cat ard",
        ] {
            assert!(!is_all_theirs(&Script::parse(line).unwrap()), "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_text_for_the_shell_counts_if_it_is_clear() {
        for text in [
            "ard read src/*.rs",
            "ard read \"$FILE\" ~/x ${DIR}/a.rs a.{rs,md}",
            "cd api && ard read a.rs",
        ] {
            assert!(is_all_theirs(&Script::from_shell(&text.into())), "{text}");
        }
        for text in [
            "cargo test && ard read *.rs",
            "cargo test 2>&1 | ard",
            "cat *.rs",
            "cd api",
            "for f in *; do ard read $f; done",
            "ard read $(git ls-files)",
            "ard read ${X:-a b}",
            "ard read 'a",
            "",
        ] {
            assert!(!is_all_theirs(&Script::from_shell(&text.into())), "{text}");
        }
    }
}
