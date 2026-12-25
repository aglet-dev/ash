//! How much `ash` has kept away from its reader: bytes that commands have
//! printed, and bytes that it has shown, by day and command.
//!
//! These numbers are all that is kept, in one small file on this machine. It has
//! no command, no output and no path, and nothing is sent anywhere.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::process;

/// Commands that show the output of others. The rest is not counted.
pub const COUNTED: [&str; 5] = ["run", "again", "wait", "eval", "log"];
/// Once the file has so many bytes, its lines are added up.
const COMPACT_AT: u64 = 32 << 10;
/// Days that are kept one by one. Older ones become a month.
const DAYS: u64 = 60;

/// What has come of some calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sum {
    pub calls: u64,
    /// Bytes that the commands have printed, and those that `ash` has.
    pub printed: u64,
    pub shown: u64,
}

impl Sum {
    pub fn add(&mut self, other: Self) {
        self.calls += other.calls;
        self.printed = self.printed.saturating_add(other.printed);
        self.shown = self.shown.saturating_add(other.shown);
    }
}

/// By day, counted from the start of 1970, and by command.
pub type Sums = BTreeMap<(u64, String), Sum>;

/// `ASH_STATS`, which can be `off`.
pub fn is_on(env: impl Fn(&str) -> Option<OsString>) -> bool {
    env("ASH_STATS").is_none_or(|value| value != "off")
}

/// The file. `None` if there is no place for it.
pub fn file(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let folder = |name: &str| env(name).map(PathBuf::from).filter(|dir| dir.is_absolute());
    let state = folder("XDG_STATE_HOME").or_else(|| {
        let below = match std::env::consts::OS {
            "macos" => "Library/Application Support",
            "windows" => "AppData/Local",
            _ => ".local/state",
        };
        let home = folder("HOME").or_else(|| folder("USERPROFILE"))?;
        Some(home.join(below))
    })?;
    Some(state.join("ash").join("stats"))
}

pub fn today() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.map_or(0, |now| now.as_secs() / 86_400)
}

/// Adds one call. A line is written as a whole, so calls do not have to wait for
/// each other.
pub fn note(file: &Path, command: &str, printed: u64, shown: u64) -> io::Result<()> {
    if let Some(folder) = file.parent().filter(|folder| !folder.exists()) {
        fs::create_dir_all(folder)?;
    }
    let line = format!("{} {command} 1 {printed} {shown}\n", today());
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    // Another call may put a new file in its place at the same moment.
    for _ in 0..10 {
        let mut to = options.open(file)?;
        to.lock_shared()?;
        if !process::is_same_file(&to, file) {
            continue;
        }
        to.write_all(line.as_bytes())?;
        if to.metadata()?.len() > COMPACT_AT {
            to.unlock()?;
            compact(file)?;
        }
        return Ok(());
    }
    Ok(())
}

/// Adds up the lines of each day and command.
fn compact(file: &Path) -> io::Result<()> {
    let mut from = OpenOptions::new().read(true).append(true).open(file)?;
    from.lock()?;
    if !process::is_same_file(&from, file) || from.metadata()?.len() <= COMPACT_AT {
        return Ok(());
    }
    let mut kept = Sums::new();
    let oldest = today().saturating_sub(DAYS);
    for ((day, command), sum) in read_from(&mut from)? {
        let day = match day < oldest {
            true => first_of_month(day),
            false => day,
        };
        kept.entry((day, command)).or_default().add(sum);
    }
    let mut text = String::new();
    for ((day, command), sum) in kept {
        let Sum {
            calls,
            printed,
            shown,
        } = sum;
        let _ = writeln!(text, "{day} {command} {calls} {printed} {shown}");
    }
    let new = file.with_extension(format!("{}.new", std::process::id()));
    process::private_file(&new)?.write_all(text.as_bytes())?;
    fs::rename(&new, file)
}

/// Everything that was counted so far.
pub fn read(file: &Path) -> io::Result<Sums> {
    match File::open(file) {
        Ok(mut file) => read_from(&mut file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Sums::new()),
        Err(error) => Err(error),
    }
}

/// A line that is broken counts nothing.
fn read_from(file: &mut File) -> io::Result<Sums> {
    let mut bytes = Vec::new();
    file.rewind()?;
    file.read_to_end(&mut bytes)?;
    let mut sums = Sums::new();
    for line in String::from_utf8_lossy(&bytes).lines() {
        let words: Vec<&str> = line.split(' ').collect();
        let [day, command, calls, printed, shown] = words[..] else {
            continue;
        };
        let numbers = [day, calls, printed, shown].map(|word| word.parse().ok());
        if let [Some(day), Some(calls), Some(printed), Some(shown)] = numbers {
            let sum = Sum {
                calls,
                printed,
                shown,
            };
            let command = COUNTED.iter().find(|known| **known == command);
            if let Some(command) = command {
                sums.entry((day, (*command).to_owned()))
                    .or_default()
                    .add(sum);
            }
        }
    }
    Ok(sums)
}

/// Year, month and day of a day since the start of 1970.
/// <https://howardhinnant.github.io/date_algorithms.html#civil_from_days>
fn civil(day: u64) -> (u64, u64, u64) {
    let shifted = day + 719_468;
    let era = shifted / 146_097;
    let of_era = shifted % 146_097;
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let of_month = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year + era * 400 + u64::from(month <= 2);
    (year, month, of_month)
}

fn first_of_month(day: u64) -> u64 {
    day - (civil(day).2 - 1)
}

/// `2026-12-24`
pub fn date(day: u64) -> String {
    let (year, month, day) = civil(day);
    format!("{year}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestFile(PathBuf);

    impl TestFile {
        fn new(name: &str) -> Self {
            let folder = format!("ash-stats-{}-{name}", std::process::id());
            Self(std::env::temp_dir().join(folder).join("ash").join("stats"))
        }
    }

    impl Drop for TestFile {
        fn drop(&mut self) {
            let folder = self.0.ancestors().nth(2).unwrap();
            let _ = fs::remove_dir_all(folder);
        }
    }

    fn total(sums: &Sums) -> Sum {
        let mut total = Sum::default();
        sums.values().for_each(|sum| total.add(*sum));
        total
    }

    #[test]
    fn days_have_their_dates() {
        for (day, expected) in [
            (0, "1970-01-01"),
            (59, "1970-03-01"),
            (11_016, "2000-02-29"),
            (20_454, "2026-01-01"),
            (20_811, "2026-12-24"),
        ] {
            assert_eq!(date(day), expected);
        }
        assert_eq!(date(first_of_month(20_811)), "2026-12-01");
    }

    #[test]
    fn calls_at_the_same_time_all_count() {
        let file = TestFile::new("many");
        let calls = 4000;
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for n in 0..calls / 8 {
                        note(&file.0, COUNTED[n % 5], 1000, 10).unwrap();
                    }
                });
            }
        });
        let calls = calls as u64;
        let expected = Sum {
            calls,
            printed: calls * 1000,
            shown: calls * 10,
        };
        assert_eq!(total(&read(&file.0).unwrap()), expected);
        // It was added up in between.
        assert!(file.0.metadata().unwrap().len() < COMPACT_AT + 100);
        let folder = fs::read_dir(file.0.parent().unwrap()).unwrap();
        assert_eq!(folder.count(), 1);
    }

    #[test]
    fn old_days_become_months_and_broken_lines_nothing() {
        let file = TestFile::new("old");
        fs::create_dir_all(file.0.parent().unwrap()).unwrap();
        let start = first_of_month(today() - 400);
        let mut text = "x\n1 run 1 1\n1 run 1 1 x\n1 other 1 1 1\n".to_owned();
        for n in 0..3000 {
            let _ = writeln!(text, "{} run 1 100 {}", start + n % 20, n % 2);
        }
        fs::write(&file.0, text + "20 ru").unwrap();
        // This call ends the broken line, and is lost with it.
        note(&file.0, "log", 0, 5).unwrap();
        note(&file.0, "log", 0, 5).unwrap();
        let sums = read(&file.0).unwrap();
        let old = Sum {
            calls: 3000,
            printed: 300_000,
            shown: 1500,
        };
        assert_eq!(sums[&(start, "run".to_owned())], old);
        assert_eq!(sums[&(today(), "log".to_owned())].calls, 1);
        assert_eq!(sums.len(), 2);
    }

    #[test]
    fn the_place_comes_from_the_environment() {
        let env = |pairs: &'static [(&str, &str)]| {
            move |name: &str| {
                let found = pairs.iter().find(|(known, _)| *known == name);
                found.map(|(_, value)| OsString::from(value))
            }
        };
        let state = env(&[("XDG_STATE_HOME", "/s"), ("HOME", "/h")]);
        if cfg!(unix) {
            assert_eq!(file(state), Some(PathBuf::from("/s/ash/stats")));
            assert!(file(env(&[("HOME", "/h")])).unwrap().starts_with("/h"));
        }
        assert_eq!(file(env(&[("HOME", "relative")])), None);
        assert!(is_on(env(&[])) && !is_on(env(&[("ASH_STATS", "off")])));
    }
}
