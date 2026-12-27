//! What `ard` and `aed` print. They have a limit of their own and say how to read
//! on, so it was already chosen by a tool that knows the file. To cut it once more
//! would lose what was asked for, and the text of a document would count as errors.
//!
//! So an output is shown as it is if nothing else has a part in it. That of
//! `cargo test; ard read a.rs` is mostly a log, and is treated as one.
//!
//! They are not what `ash again` is for either: it goes on with a build or a test
//! after a change, and must not make the change once more. Nor any other, such as
//! `git push` after the test.

use std::path::Path;

use crate::cmdline::{Link, Redirect, Script, Simple, Step};
use crate::purpose::{self, Purpose};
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

/// What `ash again` without a number runs of a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Repeated {
    /// It has a build or a test in it, or the like.
    Known(Rest),
    /// It may be one, but its words do not tell.
    Unknown(Rest),
    /// It is something else.
    Nothing,
    /// It has steps in it that change something, which are these, and nobody can
    /// tell what is left without them.
    Unclear(Vec<String>),
}

/// What is left without the steps that change something, which would happen twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rest {
    pub script: Script,
    /// What was left out, such as `aed` and `git push`.
    pub without: Vec<String>,
}

/// To read something twice does no harm, so `ard` stays beside other commands.
pub fn repeated(script: &Script) -> Repeated {
    if is_all_theirs(script) {
        return Repeated::Nothing;
    }
    let as_it_is = || Rest {
        script: script.clone(),
        without: Vec::new(),
    };
    let text = of_shell(script);
    let steps = match text.map(|text| (text, outline(text))) {
        None => script.steps.clone(),
        Some((_, Some(outline))) => outline.steps,
        Some((text, None)) => {
            let text = text.shown();
            let mut words = text.split(|c: char| c.is_whitespace() || "/;|&()`'\"".contains(c));
            if words.any(|word| word == "aed") {
                return Repeated::Unclear(vec!["aed".to_owned()]);
            }
            let all = purpose::all_of_text(&text);
            let find = |wanted| all.iter().find(|(purpose, _)| *purpose == wanted);
            return match (find(Purpose::Check), find(Purpose::Act)) {
                (Some(_), Some((_, title))) => Repeated::Unclear(vec![title.clone()]),
                (Some(_), None) => Repeated::Known(as_it_is()),
                (None, None) if find(Purpose::Unknown).is_some() => Repeated::Unknown(as_it_is()),
                (None, _) => Repeated::Nothing,
            };
        }
    };
    let change = |step: &Step| {
        let commands = &mut step.commands.iter();
        commands.find_map(|command| match is(command, "aed") {
            true => Some("aed".to_owned()),
            false => (purpose::of(command) == Purpose::Act).then(|| purpose::title(command)),
        })
    };
    let changes = |step: &Step| change(step).is_some();
    let others = steps
        .iter()
        .filter(|step| !changes(step) && !is_theirs(step) && !is_cd(step));
    let purpose = others.map(purpose::of_step).max();
    let to_answer = match purpose {
        Some(Purpose::Check) => Repeated::Known,
        Some(Purpose::Unknown) => Repeated::Unknown,
        _ => return Repeated::Nothing,
    };
    let mut without: Vec<String> = Vec::new();
    for change in steps.iter().filter_map(change) {
        if !without.contains(&change) {
            without.push(change);
        }
    }
    if without.is_empty() {
        return to_answer(as_it_is());
    }
    if steps.iter().any(|step| step.link == Link::IfFailed) {
        return Repeated::Unclear(without);
    }
    let mut rest: Vec<Step> = Vec::new();
    // How the steps left out right before this one are linked to the rest.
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
    let script = match text {
        Some(_) => Script::from_shell(&rest.source().as_str().into()),
        None => rest,
    };
    to_answer(Rest { script, without })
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
            Repeated::Known(rest) | Repeated::Unknown(rest) => rest.script.source(),
            Repeated::Nothing => "-".to_owned(),
            Repeated::Unclear(_) => "?".to_owned(),
        }
    }

    #[test]
    fn nothing_that_has_to_happen_once_is_left() {
        for (line, expected, without) in [
            ("cargo test && git push", "cargo test", "git push"),
            (
                "git add -A; make b && git commit -m x && git push",
                "make b",
                "git add, git commit, git push",
            ),
            (
                "sed -i s/a/b/ c && aed undo && cargo test",
                "cargo test",
                "sed, aed",
            ),
            (
                "git stash && npm ci && npm test",
                "npm ci && npm test",
                "git stash",
            ),
            (
                "cargo build && ./target/debug/a x",
                "cargo build && ./target/debug/a x",
                "",
            ),
            ("cargo test || echo failed", "cargo test || echo failed", ""),
            ("cargo test && git push || echo failed", "?", ""),
            ("git push", "-", ""),
            ("git status; ls", "-", ""),
            ("cargo test | ssh host cat", "-", ""),
        ] {
            let script = Script::parse(line).unwrap();
            assert_eq!(rest(&script), expected, "{line}");
            if let Repeated::Known(rest) = repeated(&script) {
                assert_eq!(rest.without.join(", "), without, "{line}");
            }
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
            ("for f in *; do cat $f; done", "-"),
            ("for f in *; do ./x $f; done", "for f in *; do ./x $f; done"),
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
