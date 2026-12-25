//! A real build with Gradle, whose daemon stands in a session of its own. This
//! needs `gradle`, a JDK and the network, so it only runs when it is asked for.
//! With `ASH_TEST_JUNIT4`, it takes the JUnit that comes with Gradle.
#![cfg(unix)]

mod common;

use std::fs;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ash::process::{Identity, is_running};
use common::{Output, Workspace, all_gone, finish};

const BUILD: &str = "
plugins { id 'java' }
def junit4 = System.getenv('ASH_TEST_JUNIT4')
repositories { mavenCentral() }
dependencies {
    if (junit4) {
        testImplementation fileTree(new File(gradle.gradleHomeDir, 'lib')) {
            include '**/junit-4*.jar', '**/hamcrest*.jar'
        }
    } else {
        testImplementation 'org.junit.jupiter:junit-jupiter:5.11.4'
        testRuntimeOnly 'org.junit.platform:junit-platform-launcher'
    }
}
test { junit4 ? useJUnit() : useJUnitPlatform() }
";
const CALC: &str = "public class Calc { static int add(int a, int b) { return a + b; } }\n";

/// 30 tests, of which these fail.
fn tests(fails: impl Fn(usize) -> bool) -> String {
    let (package, order) = match std::env::var_os("ASH_TEST_JUNIT4") {
        Some(_) => ("org.junit", "org.junit.Assert.assertEquals"),
        None => (
            "org.junit.jupiter.api",
            "org.junit.jupiter.api.Assertions.assertEquals",
        ),
    };
    let mut text =
        format!("import {package}.Test;\nimport static {order};\npublic class CalcTest {{\n");
    for n in 0..30 {
        let expected = n + 1 + usize::from(fails(n));
        text += &format!(
            "  @Test public void adds{n}() {{ assertEquals({expected}, Calc.add({n}, 1)); }}\n"
        );
    }
    text + "}\n"
}

struct Project(Workspace);

impl Project {
    fn new() -> Self {
        let workspace = Workspace::new();
        for folder in ["src/main/java", "src/test/java", "gradle-home"] {
            fs::create_dir_all(workspace.path(folder)).unwrap();
        }
        workspace.put("settings.gradle", "rootProject.name = 'calc'\n");
        workspace.put("build.gradle", BUILD);
        workspace.put("src/main/java/Calc.java", CALC);
        workspace.put("src/test/java/CalcTest.java", tests(|n| n % 2 == 0));
        Self(workspace)
    }

    fn set(&self, command: &mut Command) {
        // Its daemons are nobody else's.
        command.env("GRADLE_USER_HOME", self.0.path("gradle-home"));
    }

    fn ash(&self, args: &[&str]) -> Output {
        let mut command = self.0.command(args);
        self.set(&mut command);
        let start = Instant::now();
        let output = finish(command, "");
        println!(
            "$ ash {} ({:.1?})\n{}{}",
            args.join(" "),
            start.elapsed(),
            output.out,
            output.error
        );
        output
    }

    fn gradle(&self, args: &[&str]) -> String {
        let mut command = Command::new("gradle");
        command
            .args(args)
            .current_dir(&self.0.root)
            .stdin(Stdio::null());
        self.set(&mut command);
        let output = command.output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The daemons that wait for the next build.
    fn daemons(&self) -> Vec<Identity> {
        let status = self.gradle(&["--status"]);
        println!("$ gradle --status\n{status}");
        let lines = status
            .lines()
            .map(|line| line.split_whitespace().collect::<Vec<_>>());
        let idle = lines.filter(|words| words.get(1) == Some(&"IDLE"));
        idle.map(|words| Identity::of(words[0].parse().unwrap()))
            .collect()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        self.gradle(&["--stop"]);
    }
}

/// Criterion 55
#[test]
#[ignore = "needs gradle, a JDK and the network"]
fn builds_of_gradle_and_their_daemon() {
    let project = Project::new();
    let failing = "CalcTest > adds";

    // 15 of 30 tests fail.
    let output = project.ash(&[
        "run",
        "--detach-after",
        "off",
        "--timeout",
        "5m",
        "gradle test",
    ]);
    assert_eq!(output.exit, 1);
    for n in 0..30 {
        let name = [
            format!("{failing}{n}() FAILED"),
            format!("{failing}{n} FAILED"),
        ];
        let is_named = name.iter().any(|name| output.out.contains(name));
        assert_eq!(is_named, n % 2 == 0, "{n}");
    }
    assert!(output.out.contains("in a session of its own: java (pgid "));
    let daemons = project.daemons();
    assert_eq!(daemons.len(), 1);
    let status = project.ash(&["status"]);
    let listed = format!("(java, pgid {})", daemons[0].pid);
    assert!(status.out.contains(&listed));

    // One is mended and another one breaks.
    project.0.put(
        "src/test/java/CalcTest.java",
        tests(|n| n % 2 == 0 && n != 4 || n == 5),
    );
    let output = project.ash(&["again"]);
    assert_eq!(output.exit, 1);
    let (new, rest) = output.out.split_once("unchanged since #1").unwrap();
    let (_, gone) = rest.split_once("not seen this time").unwrap();
    assert!(new.contains(&format!("{failing}5")) && !new.contains(&format!("{failing}4")));
    assert!(gone.contains(&format!("{failing}4")));
    // The daemon is not that of this run.
    assert!(!output.out.contains("in a session of its own"));

    // It does not compile.
    project
        .0
        .put("src/main/java/Calc.java", CALC.replace("a + b", "\"x\""));
    let output = project.ash(&["run", "gradle test"]);
    assert_eq!(output.exit, 1);
    let error = "Calc.java:1: error: incompatible types: String cannot be converted to int";
    assert!(output.out.contains(error));
    project.0.put("src/main/java/Calc.java", CALC);

    // It goes to the background, and its result is the same.
    let line = "gradle test --rerun-tasks";
    let output = project.ash(&["run", "--detach-after", "200ms", line]);
    assert_eq!(output.exit, 75);
    let output = project.ash(&["wait", "4", "--timeout", "3m"]);
    assert_eq!(output.exit, 1);
    assert!(output.out.contains("30 tests completed, 15 failed"));
    project
        .0
        .put("src/test/java/CalcTest.java", tests(|_| false));
    let output = project.ash(&["run", "gradle test"]);
    assert_eq!(output.exit, 0);
    assert!(output.out.contains("BUILD SUCCESSFUL"));

    // The daemon ends with the session.
    assert_eq!(project.daemons(), daemons);
    let output = project.ash(&["end"]);
    assert!(output.out.contains("(stopped #1 "));
    assert!(all_gone(&daemons, Duration::ZERO));

    // One that was there before stays.
    project.gradle(&["help"]);
    let daemons = project.daemons();
    assert_eq!(daemons.len(), 1);
    let output = project.ash(&["run", "gradle test"]);
    assert_eq!(output.exit, 0);
    assert!(!output.out.contains("in a session of its own"));
    assert!(!project.ash(&["status"]).out.contains("left:"));
    project.ash(&["end"]);
    assert!(daemons.iter().copied().all(is_running));
}
