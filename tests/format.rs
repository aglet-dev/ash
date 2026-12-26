//! What different versions leave for each other in one folder, as described in
//! `src/record.rs`. The files in `tests/formats` are from real runs of 0.6.2 and
//! of the first version that other programs could use as a library, with
//! placeholders for the folders. Nobody ever adapts them: whatever fails here
//! would also fail on a machine where an older version still looks after a
//! command.
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::{env, fs};

use ash::capture::Mode;
use ash::cmdline::{Link, Redirect, Stream};
use ash::process;
use ash::protocol::{LogLimit, Status};
use ash::record::{FORMAT, Record, is_newer, stop_file};
use ash::session::State;
use ash::targets::Origin;
use serde_json::{Value, json};

fn formats() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/formats")
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// The records of older versions.
fn samples() -> Vec<Value> {
    let folders = ["ash-0.6.2/runs", "library/runs"].map(|name| formats().join(name));
    let files = folders.iter().flat_map(|folder| {
        let files = fs::read_dir(folder).unwrap();
        files.map(|file| read(&file.unwrap().path()))
    });
    let samples: Vec<Value> = files.collect();
    assert_eq!(samples.len(), 15 + 6);
    samples
}

/// With every field and every value that the first format has.
fn whole() -> Value {
    read(&formats().join("whole.json"))
}

/// Everything was understood, an older version finds it all again, and nothing is
/// made up about its runs.
#[test]
fn a_record_is_written_as_it_was_read() {
    for old in samples().into_iter().chain([whole()]) {
        let record: Record = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(&record).unwrap(), old);
    }
    for session in ["ash-0.6.2", "library"] {
        let old = read(&formats().join(session).join("session.json"));
        let state: State = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(&state).unwrap(), old);
    }
}

/// The names of the fields that always have to be there. The first version cannot
/// read a record without them.
#[test]
fn a_new_record_has_what_the_first_version_needs() {
    let sample = samples().into_iter().find(|sample| {
        // One with as little as possible
        sample["job"]["tag"].is_null() && sample["status"] == "queued"
    });
    let sample: Record = serde_json::from_value(sample.unwrap()).unwrap();
    let record = serde_json::to_value(Record::new(&sample.job)).unwrap();
    let names = |value: &Value| -> Vec<String> {
        let names = value.as_object().unwrap().keys().cloned();
        names.filter(|name| name != "boot").collect()
    };
    assert_eq!(
        names(&record),
        [
            "duration_ms",
            "exit_code",
            "job",
            "schema",
            "signal",
            "started_at",
            "status",
            "supervisor"
        ]
    );
    assert_eq!(record["schema"], 1);
    assert_eq!(record["boot"].is_string(), cfg!(target_os = "linux"));
    assert_eq!(names(&record["supervisor"]), ["pid", "start_time"]);
    assert_eq!(
        names(&record["job"]),
        [
            "call",
            "capture",
            "log",
            "log_limit",
            "name",
            "options",
            "place",
            "record",
            "run",
            "script",
            "takes_stdin",
            "timeout_ms"
        ]
    );
    assert_eq!(
        names(&record["job"]["place"]),
        ["dir", "label", "origin", "slot"]
    );
}

/// The first version cannot read a record with a value that is not among these.
/// If the compiler wants another one here, that needs a higher `FORMAT`, in those
/// records only that have it.
#[test]
fn no_value_is_new() {
    let status = |status: Status| match status {
        Status::Exited
        | Status::Timeout
        | Status::Signaled
        | Status::SpawnError
        | Status::Interrupted
        | Status::Stopped
        | Status::Cancelled
        | Status::OutputLimit
        | Status::Lost
        | Status::Running
        | Status::Queued
        | Status::Detached => serde_json::to_value(status).unwrap(),
    };
    for name in [
        "exited",
        "timeout",
        "signaled",
        "spawn_error",
        "interrupted",
        "stopped",
        "cancelled",
        "output_limit",
        "lost",
        "running",
        "queued",
        "detached",
    ] {
        assert_eq!(status(serde_json::from_value(name.into()).unwrap()), name);
    }

    // The others are all in `whole.json`, and these only have to be complete.
    let record: Record = serde_json::from_value(whole()).unwrap();
    let mut found = Vec::new();
    for step in &record.job.script.steps {
        found.push(match step.link {
            Link::Always => "always",
            Link::IfOk => "if_ok",
            Link::IfFailed => "if_failed",
        });
        for redirect in step.commands.iter().flat_map(|command| &command.redirects) {
            let stream = |stream: &Stream| match stream {
                Stream::Out => "out",
                Stream::Err => "err",
            };
            match redirect {
                Redirect::Read(_) => found.push("read"),
                Redirect::Write { streams, .. } => {
                    found.push("write");
                    found.extend(streams.iter().map(stream));
                }
                Redirect::Copy { stream: from, to } => {
                    found.extend(["copy", stream(from), stream(to)]);
                }
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    let expected = [
        "always",
        "copy",
        "err",
        "if_failed",
        "if_ok",
        "out",
        "read",
        "write",
    ];
    assert_eq!(found, expected);
    for (value, name) in [(Mode::Merged, "merged"), (Mode::Split, "split")] {
        assert_eq!(serde_json::to_value(value).unwrap(), name);
        let (Mode::Merged | Mode::Split) = value;
    }
    for (value, name) in [
        (Origin::Dir, "dir"),
        (Origin::Slot, "slot"),
        (Origin::Session, "session"),
    ] {
        assert_eq!(serde_json::to_value(value).unwrap(), name);
        let (Origin::Dir | Origin::Slot | Origin::Session) = value;
    }
    for (value, form) in [
        (LogLimit::End(5), json!({"end": 5})),
        (LogLimit::Rotate(5), json!({"rotate": 5})),
    ] {
        assert_eq!(serde_json::to_value(value).unwrap(), form);
        let (LogLimit::End(_) | LogLimit::Rotate(_)) = value;
    }
}

/// So that a later version can still add fields.
#[test]
fn fields_that_are_not_known_change_nothing() {
    fn add(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                // The variables have names of their own, and a value with a name
                // in front stands alone.
                fields.values_mut().for_each(add);
                let is_free = |name| fields.contains_key(name);
                if ["pid", "run", "link", "argv", "label", "schema", "group"]
                    .into_iter()
                    .any(is_free)
                {
                    fields.insert("from_the_future".to_owned(), json!({"a": [1]}));
                }
            }
            Value::Array(values) => values.iter_mut().for_each(add),
            _ => {}
        }
    }
    let known: Record = serde_json::from_value(whole()).unwrap();
    let mut more = whole();
    add(&mut more);
    assert!(more.to_string().matches("from_the_future").count() > 10);
    assert_eq!(serde_json::from_value::<Record>(more).unwrap(), known);

    // An older version changes the state, and must not lose what it cannot read.
    let mut state = read(&formats().join("library/session.json"));
    state["from_the_future"] = json!({"a": [1]});
    let mut changed: State = serde_json::from_value(state.clone()).unwrap();
    assert_eq!(changed.take_numbers(1), 7);
    state["next_run"] = 8.into();
    assert_eq!(serde_json::to_value(changed).unwrap(), state);
}

#[test]
fn a_higher_format_is_left_to_a_newer_version() {
    let file = env::temp_dir().join(format!("ash-format-{}.json", std::process::id()));
    let mut record = whole();
    for (schema, is_known) in [(FORMAT, true), (FORMAT + 1, false)] {
        record["schema"] = schema.into();
        let json = record.to_string();
        assert_eq!(is_newer(json.as_bytes()), !is_known);
        fs::write(&file, json).unwrap();
        assert_eq!(Record::load(&file).is_some(), is_known);
    }
    assert!(!is_newer(b"{"));
    assert!(!is_newer(b"{}"));
    fs::remove_file(file).unwrap();
}

/// What versions have to agree on apart from the records.
#[test]
fn an_older_supervisor_can_be_found_and_asked_to_end() {
    let file = stop_file(Path::new("runs/12.json"));
    assert_eq!(file, Path::new("runs/12.stop"));
    assert_eq!(process::MARK, "ASH_RUN");
    let folder = (0xfe00, 0xc2008, 0x18f4_bc61_3e35_68c5);
    // As in the sample of the library
    assert_eq!(process::mark_of(folder, 6), "fe00.c2008.18f4bc613e3568c5:6");
    assert_eq!(process::STOP_ALL, libc::SIGTERM);
    assert_eq!(process::STOP_SOME, libc::SIGUSR1);
}
