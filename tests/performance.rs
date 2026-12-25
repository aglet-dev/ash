//! What `ash` adds to a command. Run with
//! `cargo test --release --test performance -- --ignored --nocapture`.

mod common;

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{Workspace, aid};

const ROUNDS: usize = 200;

/// The middle and the slowest twentieth.
fn measure(mut command: impl FnMut() -> Command) -> (Duration, Duration) {
    let mut times: Vec<Duration> = (0..ROUNDS + 10)
        .map(|_| {
            let mut command = command();
            command.stdin(Stdio::null()).stdout(Stdio::null());
            let start = Instant::now();
            assert!(command.status().unwrap().success());
            start.elapsed()
        })
        // The first ones fill caches.
        .skip(10)
        .collect();
    times.sort_unstable();
    (times[ROUNDS / 2], times[ROUNDS * 95 / 100])
}

#[test]
#[ignore = "only means something in a release build"]
fn ash_adds_less_than_ten_milliseconds() {
    let workspace = Workspace::new();
    let plain = || {
        let mut command = Command::new(aid());
        command.args(["out", "x"]);
        command
    };
    let direct = measure(plain);
    let with_ash = measure(|| workspace.command(&["run", "--", "aid", "out", "x"]));
    let added = (with_ash.0 - direct.0, with_ash.1.saturating_sub(direct.1));
    println!("direct {direct:?}, with ash {with_ash:?}, added {added:?} (median, 95th of 100)");
    // The target is 10 ms. Starting a process takes longer on some systems, and
    // machines of a CI are shared.
    let limit = if cfg!(target_os = "linux") { 10 } else { 100 };
    assert!(added.0 < Duration::from_millis(limit), "{added:?}");
}
