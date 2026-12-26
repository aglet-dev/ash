//! `ash` inside a program with several threads that runs for long. This is that
//! program itself, so it has a `main` of its own.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;
use std::{env, fs};

use ash::embed::{self, Host, Lines};

const THREADS: usize = 8;
const EACH: usize = 6;

fn main() {
    embed::init();
    let args: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    if let [word, state] = &args[..]
        && word == Path::new("replaced")
    {
        return start_although_the_program_is_gone(state);
    }
    let root = env::temp_dir().join(format!("ash-threads-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    many_threads_start_commands(&root.join("many"));
    println!("test many_threads_start_commands ... ok");
    a_program_can_say_the_command_itself(&root.join("many"));
    println!("test a_program_can_say_the_command_itself ... ok");
    if cfg!(target_os = "linux") {
        // As after an update, which puts another file in its place.
        let copy = root.join("copy");
        fs::copy(env::current_exe().unwrap(), &copy).unwrap();
        let mut command = Command::new(&copy);
        command.arg("replaced").arg(root.join("replaced"));
        assert!(command.status().unwrap().success());
        println!("test start_although_the_program_is_gone ... ok");
    }
    fs::remove_dir_all(root).unwrap();
}

fn open(state: &Path) -> Host {
    Host::open(state, "arc", |hint| {
        format!("arc {} {}{}", hint.verb, hint.run, hint.rest)
    })
    .unwrap()
}

fn many_threads_start_commands(state: &Path) {
    let host = open(state);
    let numbers = thread::scope(|scope| {
        let start = |thread: usize| {
            let host = &host;
            move || {
                let start = |index: usize| {
                    let line = format!("echo {thread}-{index}");
                    let mut command = embed::Command::shell(state, &line);
                    command.env.push(("X".to_owned(), "1".into()));
                    let run = host.start(command).unwrap();
                    let run = host.wait(run.number, Some(Duration::from_secs(20)));
                    let run = run.unwrap();
                    assert!(run.is_ok(), "{run:?}");
                    let mut log = Vec::new();
                    host.raw(run.number, None, &mut log).unwrap();
                    assert_eq!(log, format!("{thread}-{index}\n").into_bytes());
                    run.number
                };
                (0..EACH).map(start).collect::<Vec<_>>()
            }
        };
        let threads: Vec<_> = (0..THREADS)
            .map(|thread| scope.spawn(start(thread)))
            .collect();
        let numbers = threads
            .into_iter()
            .flat_map(|thread| thread.join().unwrap());
        numbers.collect::<BTreeSet<u64>>()
    });
    let all = 1..=(THREADS * EACH) as u64;
    assert_eq!(numbers, all.collect());
    // No supervisor that has ended waits for this process to take note of it.
    let has_children = || {
        let ps = |args: &[&str]| Command::new("ps").args(args).output().unwrap();
        let mut output = ps(&["-A", "-o", "ppid=,stat="]);
        if !output.status.success() {
            // That of BusyBox always lists all.
            output = ps(&["-o", "ppid,stat"]);
        }
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        let own = std::process::id().to_string();
        output.lines().any(|line| {
            let mut words = line.split_ascii_whitespace();
            words.next() == Some(&*own) && words.next().is_some_and(|stat| stat.starts_with('Z'))
        })
    };
    let is_tidy = (0..100).any(|_| {
        thread::sleep(Duration::from_millis(20));
        !has_children()
    });
    assert!(is_tidy);
}

fn a_program_can_say_the_command_itself(state: &Path) {
    let host = open(state);
    let command = "[arc] Command: echo ";
    let lines = Lines::Range(1, None);
    assert!(host.text(1, 8000).unwrap().contains(command));
    assert!(host.lines(1, lines, 8000).unwrap().contains(command));
    let host = host.without_commands();
    assert!(!host.text(1, 8000).unwrap().contains(command));
    assert!(!host.lines(1, lines, 8000).unwrap().contains(command));
    assert_eq!(host.count_lines(1).unwrap(), 1);
}

fn start_although_the_program_is_gone(state: &Path) {
    let host = open(state);
    fs::remove_file(env::current_exe().unwrap()).unwrap();
    let run = host.start(embed::Command::shell(state, "echo x")).unwrap();
    let run = host.wait(run.number, Some(Duration::from_secs(20)));
    assert!(run.unwrap().is_ok());
}
