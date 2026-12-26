//! In whose name texts are written: `[ash]` and `ash log 12`, or those of a
//! program that has `ash` as a library.

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use crate::text::ash;

/// Every mark such as `[ash: 12 more lines]` has to fit into the room that is
/// kept for it.
const MAX_NAME: usize = 16;

/// Writes the command for a hint.
type Write = dyn Fn(&Hint<'_>) -> String + Send + Sync;

/// Something that the reader can do with a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hint<'a> {
    /// What to do: `log`, `wait` or `stop`.
    pub verb: &'a str,
    /// The number of the run.
    pub run: u64,
    /// What follows directly after the number, such as `:22-240`, ` --raw`,
    /// ` --tail 30`, ` --max-chars 12000` or ` --timeout 60s`. Often empty.
    pub rest: &'a str,
}

/// How another program calls itself and its commands.
#[derive(Clone)]
pub struct Voice {
    name: String,
    write: Arc<Write>,
}

impl Voice {
    pub fn new(
        name: &str,
        write: impl Fn(&Hint<'_>) -> String + Send + Sync + 'static,
    ) -> Option<Self> {
        let is_allowed = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
        let is_name = !name.is_empty() && name.len() <= MAX_NAME && name.chars().all(is_allowed);
        is_name.then(|| Self {
            name: name.to_owned(),
            write: Arc::new(write),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whatever `speak` writes is in this name. It must not leave that to another
    /// thread.
    pub fn speaks<T>(&self, speak: impl FnOnce() -> T) -> T {
        /// Also after a panic
        struct Before(Option<Voice>);
        impl Drop for Before {
            fn drop(&mut self) {
                CURRENT.set(self.0.take());
            }
        }
        let _before = Before(CURRENT.replace(Some(self.clone())));
        speak()
    }
}

thread_local! {
    static CURRENT: RefCell<Option<Voice>> = const { RefCell::new(None) };
}

static OF_PROCESS: OnceLock<String> = OnceLock::new();

/// For a supervisor of another program, which writes no commands.
pub fn use_name(name: &str) {
    let _ = OF_PROCESS.set(name.to_owned());
}

/// Stands in brackets before every line that is not from a command.
pub fn name() -> String {
    let current = CURRENT.with_borrow(|voice| Some(voice.as_ref()?.name.clone()));
    let name = current.or_else(|| OF_PROCESS.get().cloned());
    name.unwrap_or_else(|| "ash".to_owned())
}

/// Whether this is `ash` itself, with all of its commands and options.
pub fn is_own() -> bool {
    CURRENT.with_borrow(Option::is_none) && OF_PROCESS.get().is_none()
}

/// The first of these for `ash` itself, and the other for any other program,
/// which need not have such an option.
pub fn either<'a>(own: &'a str, other: &'a str) -> &'a str {
    if is_own() { own } else { other }
}

/// A command to print, such as `ash log 12:22-240`.
pub fn command(verb: &str, run: u64, rest: &str) -> String {
    let voice = CURRENT.with_borrow(Clone::clone);
    match voice {
        Some(voice) => (voice.write)(&Hint { verb, run, rest }),
        None => ash(&format!("{verb} {run}{rest}")),
    }
}

/// A sentence about `ash`, such as `ash has no variables`, in the name of the
/// program that says it.
pub fn renamed(sentence: &str) -> String {
    match sentence.strip_prefix("ash ") {
        Some(rest) => format!("{} {rest}", name()),
        None => sentence.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::panic::AssertUnwindSafe;

    use super::*;

    #[test]
    fn a_name_counts_until_its_owner_has_spoken() {
        let write = |hint: &Hint| format!("arc {} linux#{}{}", hint.verb, hint.run, hint.rest);
        let voice = Voice::new("arc", write).unwrap();
        let all = || (name(), command("log", 12, ":3-4"), is_own());
        let own = ("ash".to_owned(), "ash log 12:3-4".to_owned(), true);
        assert_eq!(all(), own);
        let other = ("arc".to_owned(), "arc log linux#12:3-4".to_owned(), false);
        assert_eq!(voice.speaks(all), other);
        let panic = AssertUnwindSafe(|| voice.speaks(|| panic!("on purpose")));
        assert!(std::panic::catch_unwind(panic).is_err());
        assert_eq!(all(), own);
        assert_eq!(voice.speaks(|| renamed("ash has none")), "arc has none");
    }

    #[test]
    fn a_name_fits_into_every_mark() {
        for name in ["", "a b", "[x]", "seventeen-letters", "\u{1b}[1m"] {
            assert!(Voice::new(name, |_| String::new()).is_none(), "{name}");
        }
    }
}
