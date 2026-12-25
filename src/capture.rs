//! Writes what a command prints to its log while it runs.
//!
//! The command never gets the log itself: `echo x > /dev/stderr` would open it
//! again and empty it.

use std::fs::File;
use std::io::{self, PipeReader, PipeWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::process;
use crate::protocol::LogLimit;
use crate::session::replace;

/// More than a pipe holds, so that one read empties it.
const CHUNK: usize = 128 * 1024;
/// A line that is longer goes to the merged log in pieces.
const MAX_LINE: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// One pipe for both streams, whose order is exact.
    Merged,
    /// A pipe and a file for each stream, and a log of both, line by line.
    /// Between the two streams, the order in that log is an approximation.
    Split,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// Nobody can write any more, and everything is in the log.
    Ended,
    /// The log is full. What follows is read and thrown away.
    Full,
}

/// Where the commands of a job write.
pub struct Writers {
    pub out: PipeWriter,
    pub err: PipeWriter,
}

struct Log {
    file: File,
    path: PathBuf,
    limit: LogLimit,
    room: u64,
    /// Only counted for a log that can begin anew: the number of the first line
    /// of the file, and of the one that is written.
    first_line: u64,
    line: u64,
    /// Whether that line has begun.
    is_in_line: bool,
    is_closed: bool,
    /// Why a part of the output is missing.
    problem: Option<io::Error>,
}

/// The logs of a job while they are written.
pub struct Capture {
    logs: Vec<Arc<Mutex<Log>>>,
}

/// The file of one stream in the `Split` mode, next to the merged log.
pub fn stream_log(log: &Path, stream: &str) -> PathBuf {
    log.with_extension(format!("{stream}.log"))
}

/// Where the older part of a log is that has begun anew.
pub fn older_log(log: &Path) -> PathBuf {
    log.with_extension("old.log")
}

/// The numbers of the first lines of the files of a log that has begun anew.
/// Each belongs to a file and not to its name, which another one can have by the
/// time somebody opens it.
type FirstLines = Vec<(process::FolderId, u64)>;

fn first_lines(log: &Path) -> PathBuf {
    log.with_extension("lines")
}

/// A part of a log, and the number of its first line.
pub type Part = (File, u64);

/// Opens a log: its older part if there is one, and then the one that is
/// written. Nothing if there is no log yet.
pub fn open_log(log: &Path) -> io::Result<Vec<Part>> {
    let open = |path: &Path| match File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    // It can begin anew at any moment, but not often.
    for _ in 0..100 {
        let file = open(log)?;
        let Ok(numbers) = std::fs::read(first_lines(log)) else {
            return Ok(file.into_iter().map(|file| (file, 1)).collect());
        };
        let numbers: FirstLines = serde_json::from_slice(&numbers)?;
        let number = |file: &File| {
            let id = process::file_id(file)?;
            let known = numbers.iter().find(|(other, _)| *other == id)?;
            Some(known.1)
        };
        if let Some(file) = file
            && let Some(first) = number(&file)
        {
            let older = open(&older_log(log))?;
            let older = older.and_then(|older| number(&older).map(|first| (older, first)));
            let older = older.filter(|(_, before)| *before < first);
            return Ok(older.into_iter().chain([(file, first)]).collect());
        }
        thread::sleep(Duration::from_millis(1));
    }
    Err(io::Error::other("the log is changing all the time"))
}

impl Capture {
    /// Reads in threads of its own until every writer is closed. `limit` is for
    /// each file.
    pub fn start<E: Send + 'static>(
        mode: Mode,
        log: &Path,
        limit: LogLimit,
        events: &Sender<E>,
        event: fn(Event) -> E,
    ) -> io::Result<(Writers, Self)> {
        let create = |path: &Path| -> io::Result<Arc<Mutex<Log>>> {
            Ok(Arc::new(Mutex::new(Log {
                file: process::private_file(path)?,
                path: path.to_owned(),
                limit,
                room: limit.bytes(),
                first_line: 1,
                line: 1,
                is_in_line: false,
                is_closed: false,
                problem: None,
            })))
        };
        let merged = create(log)?;
        match mode {
            Mode::Merged => {
                let (reader, out) = process::pipe()?;
                let err = out.try_clone()?;
                let sink = Arc::clone(&merged);
                let events = events.clone();
                thread::Builder::new().spawn(move || {
                    copy(reader, |bytes| write(&sink, bytes), &events, event);
                    let _ = events.send(event(Event::Ended));
                })?;
                let logs = vec![merged];
                Ok((Writers { out, err }, Self { logs }))
            }
            Mode::Split => {
                let (out_reader, out) = process::pipe()?;
                let (err_reader, err) = process::pipe()?;
                let mut logs = vec![Arc::clone(&merged)];
                let open = Arc::new(());
                for (reader, name) in [(out_reader, "out"), (err_reader, "err")] {
                    let own = create(&stream_log(log, name))?;
                    logs.push(Arc::clone(&own));
                    let (merged, events, open) =
                        (Arc::clone(&merged), events.clone(), Arc::clone(&open));
                    thread::Builder::new().spawn(move || {
                        let mut lines = Lines::default();
                        let sink = |bytes: &[u8]| {
                            let is_full = write(&own, bytes);
                            lines.push(bytes, |lines| write(&merged, lines)) || is_full
                        };
                        copy(reader, sink, &events, event);
                        // The other stream goes on in a new line.
                        let has_other = Arc::strong_count(&open) > 1;
                        lines.finish(has_other, |line| write(&merged, line));
                        // The last of the two threads reports the end.
                        if Arc::into_inner(open).is_some() {
                            let _ = events.send(event(Event::Ended));
                        }
                    })?;
                }
                Ok((Writers { out, err }, Self { logs }))
            }
        }
    }

    /// From now on, the logs do not change, even if a process that has escaped
    /// still writes. Returns what is wrong with them.
    pub fn close(self) -> Option<String> {
        let close = |log: &Arc<Mutex<Log>>| {
            let mut log = lock(log);
            log.is_closed = true;
            log.problem.take()
        };
        let problems: Vec<_> = self.logs.iter().filter_map(close).collect();
        let problem = problems.first()?;
        Some(format!(
            "a part of the output is lost, because the log could not be written: {problem}"
        ))
    }
}

fn lock(log: &Mutex<Log>) -> MutexGuard<'_, Log> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the log has just become full.
fn write(log: &Mutex<Log>, bytes: &[u8]) -> bool {
    let mut log = lock(log);
    if log.is_closed {
        return false;
    }
    if matches!(log.limit, LogLimit::Rotate(_)) {
        let mut rest = bytes;
        if rest.len() as u64 > log.room {
            // The line that is written stays in one file, unless it has no end.
            let end = match log.is_in_line {
                true => rest
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map(|end| end + 1),
                false => Some(0),
            };
            let overrun = MAX_LINE as u64 * 16;
            let is_endless = end.is_none() && log.room == 0 && log.written_over(overrun);
            if let Some(end) = end.or(is_endless.then_some(0)) {
                log.append(&rest[..end]);
                rest = &rest[end..];
                // If there cannot be a new file, the old one goes on.
                let _ = log.begin_anew();
            }
        }
        log.append(rest);
        return false;
    }
    if log.room == 0 {
        return false;
    }
    let length = bytes
        .len()
        .min(usize::try_from(log.room).unwrap_or(usize::MAX));
    if let Err(error) = log.file.write_all(&bytes[..length]) {
        // Such as a full disk. The command can go on without its log.
        log.problem.get_or_insert(error);
        return false;
    }
    log.room -= length as u64;
    log.room == 0
}

impl Log {
    /// Writes to a log that can begin anew.
    fn append(&mut self, bytes: &[u8]) {
        let Some(last) = bytes.last() else {
            return;
        };
        if let Err(error) = self.file.write_all(bytes) {
            self.problem.get_or_insert(error);
            return;
        }
        self.room = self.room.saturating_sub(bytes.len() as u64);
        self.line += bytes.iter().filter(|byte| **byte == b'\n').count() as u64;
        self.is_in_line = *last != b'\n';
    }

    fn written_over(&self, bytes: u64) -> bool {
        let size = self.file.metadata().map_or(0, |file| file.len());
        size > self.limit.bytes() + bytes
    }

    fn begin_anew(&mut self) -> io::Result<()> {
        self.room = self.limit.bytes();
        let path = self.path.with_extension("new.log");
        let file = process::private_file(&path)?;
        let id = |file: &File| process::file_id(file).ok_or(io::ErrorKind::Unsupported);
        // Before the files change their names, so that whoever opens one of them
        // finds its number.
        let numbers: FirstLines = vec![(id(&self.file)?, self.first_line), (id(&file)?, self.line)];
        replace(&first_lines(&self.path), &serde_json::to_vec(&numbers)?)?;
        std::fs::rename(&self.path, older_log(&self.path))?;
        std::fs::rename(&path, &self.path)?;
        self.file = file;
        self.first_line = self.line;
        Ok(())
    }
}

fn copy<E>(
    mut from: PipeReader,
    mut sink: impl FnMut(&[u8]) -> bool,
    events: &Sender<E>,
    event: fn(Event) -> E,
) {
    let mut buffer = vec![0; CHUNK];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return,
            Ok(length) => {
                if sink(&buffer[..length]) {
                    let _ = events.send(event(Event::Full));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Holds back the start of a line until its end arrives, so that the lines of
/// two streams do not mix.
#[derive(Default)]
struct Lines {
    held: Vec<u8>,
}

impl Lines {
    fn push(&mut self, bytes: &[u8], mut sink: impl FnMut(&[u8]) -> bool) -> bool {
        let end = bytes.iter().rposition(|byte| *byte == b'\n');
        let end = end.map_or(0, |index| index + 1);
        let mut is_full = false;
        if end > 0 {
            self.held.extend_from_slice(&bytes[..end]);
            is_full = sink(&self.held);
            self.held.clear();
        }
        self.held.extend_from_slice(&bytes[end..]);
        if self.held.len() > MAX_LINE {
            is_full |= sink(&self.held);
            self.held.clear();
        }
        is_full
    }

    fn finish(mut self, ends_line: bool, mut sink: impl FnMut(&[u8]) -> bool) {
        if !self.held.is_empty() {
            if ends_line {
                self.held.push(b'\n');
            }
            sink(&self.held);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("ash-capture-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    #[test]
    fn a_log_that_cannot_be_written_does_not_stop_the_command() {
        let folder = folder("problem");
        let path = folder.join("1.log");
        std::fs::write(&path, "").unwrap();
        // As if the disk were full
        let log = Log {
            file: File::open(&path).unwrap(),
            path,
            limit: LogLimit::End(100),
            room: 100,
            first_line: 1,
            line: 1,
            is_in_line: false,
            is_closed: false,
            problem: None,
        };
        let log = Arc::new(Mutex::new(log));
        assert!(!write(&log, b"a"));
        assert!(!write(&log, b"b"));
        let problem = Capture { logs: vec![log] }.close().unwrap();
        assert!(
            problem.starts_with("a part of the output is lost"),
            "{problem}"
        );
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn one_pipe_keeps_the_order() {
        let folder = folder("merged");
        let log = folder.join("1.log");
        let (sender, events) = mpsc::channel();
        let (writers, capture) =
            Capture::start(Mode::Merged, &log, LogLimit::End(1000), &sender, |event| {
                event
            })
            .unwrap();
        let Writers { mut out, mut err } = writers;
        for n in 0..5 {
            writeln!(out, "out {n}").unwrap();
            write!(err, "err {n}").unwrap();
        }
        drop((out, err));
        assert_eq!(events.recv(), Ok(Event::Ended));
        capture.close();
        let expected: String = (0..5).map(|n| format!("out {n}\nerr {n}")).collect();
        assert_eq!(std::fs::read_to_string(&log).unwrap(), expected);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn two_pipes_keep_the_streams_apart_and_the_lines_whole() {
        let folder = folder("split");
        let log = folder.join("1.log");
        let (sender, events) = mpsc::channel();
        let (writers, capture) = Capture::start(
            Mode::Split,
            &log,
            LogLimit::End(1 << 20),
            &sender,
            |event| event,
        )
        .unwrap();
        let write = |mut to: PipeWriter, name: &'static str| {
            thread::spawn(move || {
                for n in 0..500 {
                    // In two pieces, as many programs do.
                    write!(to, "{name} ").unwrap();
                    writeln!(to, "{n}").unwrap();
                }
                write!(to, "{name} end").unwrap();
            })
        };
        let threads = [write(writers.out, "out"), write(writers.err, "err")];
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(events.recv(), Ok(Event::Ended));
        capture.close();
        let expected = |name: &str| -> String {
            let lines = (0..500).map(|n| format!("{name} {n}\n"));
            lines.chain([format!("{name} end")]).collect()
        };
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(&stream_log(&log, "out")), expected("out"));
        assert_eq!(read(&stream_log(&log, "err")), expected("err"));
        let merged = read(&log);
        for name in ["out", "err"] {
            let lines = merged.lines().filter(|line| line.starts_with(name));
            let lines: Vec<&str> = lines.collect();
            // Without the values, which are long.
            assert!(lines == expected(name).lines().collect::<Vec<_>>());
        }
        assert_eq!(merged.lines().count(), 1002);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_full_log_is_reported_once_and_the_rest_is_read() {
        let folder = folder("full");
        let log = folder.join("1.log");
        let (sender, events) = mpsc::channel();
        let (writers, capture) =
            Capture::start(Mode::Merged, &log, LogLimit::End(10), &sender, |event| {
                event
            })
            .unwrap();
        let Writers { mut out, err } = writers;
        // Much more than a pipe holds.
        out.write_all(&[b'x'; 1 << 20]).unwrap();
        drop((out, err));
        let events: Vec<Event> = events.iter().take(2).collect();
        assert_eq!(events, [Event::Full, Event::Ended]);
        capture.close();
        assert_eq!(std::fs::read(&log).unwrap(), [b'x'; 10]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_log_that_begins_anew_keeps_the_last_one() {
        let folder = folder("rotated");
        let log = folder.join("1.log");
        let (sender, events) = mpsc::channel();
        let limit = LogLimit::Rotate(10);
        let (writers, capture) =
            Capture::start(Mode::Merged, &log, limit, &sender, |event| event).unwrap();
        let Writers { mut out, err } = writers;
        for n in 0..5 {
            writeln!(out, "line {n}").unwrap();
            // Until it was read, so that each line is a piece of its own.
            let is_there = || {
                std::fs::read_to_string(&log)
                    .unwrap_or_default()
                    .contains(&n.to_string())
            };
            while !is_there() {
                thread::yield_now();
            }
        }
        drop((out, err));
        assert_eq!(events.recv(), Ok(Event::Ended));
        capture.close();
        let read = |path: &Path| std::fs::read_to_string(path).unwrap();
        assert_eq!(
            (&*read(&older_log(&log)), &*read(&log)),
            ("line 3\n", "line 4\n")
        );
        let parts = open_log(&log).unwrap();
        let firsts: Vec<u64> = parts.iter().map(|(_, first)| *first).collect();
        assert_eq!(firsts, [4, 5]);
        std::fs::remove_dir_all(folder).unwrap();
    }

    /// Criterion 42: whatever the pieces are, each line has its number.
    #[test]
    fn numbers_of_lines_stay_when_a_log_begins_anew() {
        let folder = folder("numbers");
        let path = folder.join("1.log");
        let limit = LogLimit::Rotate(50);
        let mut log = Log {
            file: process::private_file(&path).unwrap(),
            path: path.clone(),
            limit,
            room: limit.bytes(),
            first_line: 1,
            line: 1,
            is_in_line: false,
            is_closed: false,
            problem: None,
        };
        log.room = 50;
        let log = Mutex::new(log);
        let text: String = (1..=500).map(|n| format!("line {n}\n")).collect();
        let (mut rest, mut size) = (text.as_bytes(), 1);
        while !rest.is_empty() {
            size = size * 7 % 41 + 1;
            let (piece, after) = rest.split_at(size.min(rest.len()));
            assert!(!write(&log, piece));
            rest = after;
            let mut seen = 0;
            for (mut file, first) in open_log(&path).unwrap() {
                let mut text = String::new();
                file.read_to_string(&mut text).unwrap();
                for (n, line) in (first..).zip(text.split_inclusive('\n')) {
                    let whole = format!("line {n}\n");
                    assert!(whole.starts_with(line), "{n}: {line}");
                    assert!(seen == 0 || n == seen + 1);
                    seen = n;
                }
            }
        }
        std::fs::remove_dir_all(folder).unwrap();
    }
}
