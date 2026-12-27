//! What `ard` and `aed` print. They have a limit of their own and say how to read
//! on, so it was already chosen by a tool that knows the file. To cut it once more
//! would lose what was asked for, and the text of a document would count as errors.
//!
//! So an output is shown as it is if nothing else has a part in it. That of
//! `cargo test; ard read a.rs` is mostly a log, and is treated as one.
//!
//! They are not what `ash again` is for either: it goes on with a build or a test
//! after a change, and must not make the change once more.

use std::path::Path;

use crate::cmdline::{Link, Redirect, Script, Simple, Step};
use crate::text::Text;

/// Whether all that this shows comes from them.
pub fn is_all_theirs(script: &Script) -> bool {
    let Some(text) = of_shell(script) else {
        return script.steps.iter().all(is_theirs);
    };
    let Some(Script { steps }) = outline(text) else {
        return false;
    };
    steps.iter().any(is_theirs) && steps.iter().all(|step| is_theirs(step) || is_cd(step))
}

/// What `ash again` runs of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repeated {
    Whole,
    /// Everything but the steps with `aed`, which would make a change twice.
    Rest(Script),
    /// Nothing, as there is only `ard` and `aed` in it.
    Nothing,
    /// It has `aed` in it, and nobody can tell what is left without that.
    Unclear,
}

/// To read something twice does no harm, so `ard` stays beside other commands.
pub fn repeated(script: &Script) -> Repeated {
    if is_all_theirs(script) {
        return Repeated::Nothing;
    }
    let text = of_shell(script);
    let steps = match text.map(|text| (text, outline(text))) {
        None => script.steps.clone(),
        Some((_, Some(outline))) => outline.steps,
        Some((text, None)) => {
            let text = text.shown();
            let mut words = text.split(|c: char| c.is_whitespace() || "/;|&()`'\"".contains(c));
            return match words.any(|word| word == "aed") {
                true => Repeated::Unclear,
                false => Repeated::Whole,
            };
        }
    };
    let changes = |step: &Step| step.commands.iter().any(|command| is(command, "aed"));
    if !steps.iter().any(changes) {
        return Repeated::Whole;
    }
    let has_other = |step: &Step| !changes(step) && !is_theirs(step) && !is_cd(step);
    if !steps.iter().any(has_other) {
        return Repeated::Nothing;
    }
    if steps.iter().any(|step| step.link == Link::IfFailed) {
        return Repeated::Unclear;
    }
    let mut rest: Vec<Step> = Vec::new();
    // How the steps with `aed` right before this one are linked to the rest.
    let mut before = None;
    for mut step in steps {
        if step.link == Link::IfOk {
            step.link = before.unwrap_or(step.link);
        }
        if changes(&step) {
            before = Some(step.link);
            continue;
        }
        before = None;
        rest.push(step);
    }
    let rest = Script { steps: rest };
    Repeated::Rest(match text {
        Some(_) => Script::from_shell(&rest.source().as_str().into()),
        None => rest,
    })
}

/// Whether the first step hands the input of the command to `aed`, which reads all
/// of it.
pub fn takes_input(script: &Script) -> bool {
    let outline = of_shell(script).and_then(outline);
    let steps = outline.as_ref().unwrap_or(script).steps.first();
    let Some(first) = steps.and_then(|step| step.commands.first()) else {
        return false;
    };
    let reads = |word: &Text| {
        ["apply", "retry"]
            .iter()
            .any(|verb| *word == (*verb).into())
    };
    let is_from_file = |redirect: &Redirect| matches!(redirect, Redirect::Read(_));
    is(first, "aed") && first.argv.iter().any(reads) && !first.redirects.iter().any(is_from_file)
}

/// The text of `--shell`.
fn of_shell(script: &Script) -> Option<&Text> {
    match &script.steps[..] {
        [step] => step.commands.first().and_then(|only| only.shell.as_ref()),
        _ => None,
    }
}

fn outline(text: &Text) -> Option<Script> {
    // `cmd` has another language.
    let text = text.0.to_str().filter(|_| cfg!(unix));
    text.and_then(Script::outline)
}

/// What goes into `aed` are changes, and what it prints is its own. What goes into
/// `ard` can be a log, of which it only shows a part, as `ash` does.
fn is_theirs(step: &Step) -> bool {
    let is_one = |command: &Simple| is(command, "ard") || is(command, "aed");
    let last = step.commands.last();
    last.is_some_and(|last| is(last, "aed")) || step.commands.iter().all(is_one)
}

fn is(command: &Simple, tool: &str) -> bool {
    let program = command.argv.first();
    program.is_some_and(|program| is_program(program, tool))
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

    /// `-` for nothing, and `?` if that is not clear.
    fn rest(script: &Script) -> String {
        match repeated(script) {
            Repeated::Whole => script.source(),
            Repeated::Rest(rest) => rest.source(),
            Repeated::Nothing => "-".to_owned(),
            Repeated::Unclear => "?".to_owned(),
        }
    }

    #[test]
    fn a_change_is_not_made_again() {
        for (line, expected) in [
            ("cargo test", "cargo test"),
            ("cargo test 2>&1 | ard", "cargo test 2>&1 | ard"),
            ("ard read a.rs; cargo test", "ard read a.rs; cargo test"),
            ("cargo test || ard read a.rs", "cargo test || ard read a.rs"),
            ("cargo test -p aed", "cargo test -p aed"),
            ("aed apply a.rs < change", "-"),
            ("ard read a.rs && ./bin/aed undo", "-"),
            ("aed apply a.rs < change | cat", "-"),
            ("aed apply a.rs < change && cargo test", "cargo test"),
            ("sed s/a/b/ c | aed apply a.rs; cargo test", "cargo test"),
            (
                "aed undo | cat && A=1 cargo test > log",
                "A=1 cargo test > log",
            ),
            (
                "aed undo && ard map . && cargo test",
                "ard map . && cargo test",
            ),
            (
                "make a && aed undo && aed undo && make b",
                "make a && make b",
            ),
            // `b` ran whatever has become of `a`, since the change went well.
            ("make a; aed undo && make b", "make a; make b"),
            ("make a && aed undo; make b", "make a; make b"),
            ("make a; aed undo", "make a"),
            ("aed undo || cargo test", "?"),
            ("aed undo && cargo test || cargo clean", "?"),
        ] {
            assert_eq!(rest(&Script::parse(line).unwrap()), expected, "{line}");
        }
    }

    #[test]
    fn the_input_can_be_a_change() {
        for (line, expected) in [
            ("aed apply a.rs && make", true),
            ("aed --json retry k3f9m && make", true),
            ("aed apply a.rs < change && make", false),
            ("aed replace a b a.rs && make", false),
            ("make && aed apply a.rs", false),
        ] {
            assert_eq!(
                takes_input(&Script::parse(line).unwrap()),
                expected,
                "{line}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_change_in_a_text_for_the_shell_is_not_made_again() {
        for (text, expected) in [
            ("cargo test $X", "cargo test $X"),
            ("for f in *; do cat $f; done", "for f in *; do cat $f; done"),
            ("cd api && aed undo", "-"),
            (
                "cd api && aed undo && cargo test $X",
                "cd api && cargo test $X",
            ),
            ("for f in *; do aed replace a b $f; done; make", "?"),
            ("aed apply a.rs <<'AED' && make\n@@ delete\nx\nAED", "?"),
        ] {
            let script = Script::from_shell(&text.into());
            assert_eq!(rest(&script), expected, "{text}");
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
