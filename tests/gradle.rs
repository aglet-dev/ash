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

const HOST: &str = "package com.example;
public class Host {
  public static int rate(int by) { return 10 / by; }
}
";
const HOST_TEST_4: &str = "package com.example;
import org.junit.Test;
import static org.junit.Assert.*;
public class HostTest {
  @Test public void amount() { assertEquals(\"amount of MODULE\", 3, 4); }
  @Test public void rate() { Host.rate(0); }
  @Test public void holds() { assertTrue(false); }
}
";
/// With everything that gives a test another name.
const HOST_TEST_5: &str = "package com.example;
import org.junit.jupiter.api.*;
import org.junit.jupiter.params.*;
import org.junit.jupiter.params.provider.*;
import static org.junit.jupiter.api.Assertions.*;
@DisplayName(\"The host > as a whole\")
public class HostTest {
  @Test void amount() { assertEquals(3, 4, \"amount of MODULE\"); }
  @Test void rate() { Host.rate(0); }
  @Test void holds() { fail(); }
  @Test @DisplayName(\"a name for people\") void named() { fail(\"named in MODULE\"); }
  @ParameterizedTest @ValueSource(ints = {7, 8}) void each(int n) { assertEquals(n, 0, \"each of MODULE\"); }
  @Nested class Inner { @Test void deep() { fail(\"deep in MODULE\"); } }
}
";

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

    /// Two modules, each with its own tests of the same names.
    fn with_modules() -> Self {
        let workspace = Workspace::new();
        fs::create_dir_all(workspace.path("gradle-home")).unwrap();
        workspace.put(
            "settings.gradle",
            "rootProject.name = 'all'\ninclude 'x', 'y'\n",
        );
        workspace.put("build.gradle", "");
        for module in ["x", "y"] {
            for kind in ["main", "test"] {
                let folder = format!("{module}/src/{kind}/java/com/example");
                fs::create_dir_all(workspace.path(&folder)).unwrap();
            }
            workspace.put(&format!("{module}/build.gradle"), BUILD);
            let main = format!("{module}/src/main/java/com/example/Host.java");
            workspace.put(&main, HOST);
            let test = format!("{module}/src/test/java/com/example/HostTest.java");
            let text = match std::env::var_os("ASH_TEST_JUNIT4") {
                Some(_) => HOST_TEST_4,
                None => HOST_TEST_5,
            };
            workspace.put(&test, text.replace("MODULE", module));
        }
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
        // What was expected only stands in the result file.
        let reasons = [
            format!(
                "[ash: result file] expected: <{}> but was: <{}>\n",
                n + 2,
                n + 1
            ),
            format!(
                "[ash: result file] expected:<{}> but was:<{}>\n",
                n + 2,
                n + 1
            ),
        ];
        let has_reason = reasons.iter().any(|reason| output.out.contains(reason));
        assert_eq!(has_reason, n % 2 == 0, "{n}");
    }
    assert!(!output.out.contains("does not say why"));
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
    let counts = ": 1 new, 14 unchanged, 1 not seen this time; ";
    assert!(output.out.contains(counts));
    let (new, rest) = output.out.split_once("unchanged since #1").unwrap();
    let (_, gone) = rest.split_once("not seen this time").unwrap();
    assert!(new.contains(&format!("{failing}5")) && !new.contains(&format!("{failing}4")));
    assert!(new.contains("[ash: result file] expected"));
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
    assert_eq!(
        output.out.matches("[ash: result file] expected").count(),
        15
    );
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

#[test]
#[ignore = "needs gradle, a JDK and the network"]
fn reasons_of_several_modules() {
    let project = Project::with_modules();
    let is_junit5 = std::env::var_os("ASH_TEST_JUNIT4").is_none();
    let run = |args: &[&str]| {
        let start = ["run", "--detach-after", "off", "--timeout", "5m"];
        let output = project.ash(&[&start, args].concat());
        assert_eq!(output.exit, 1);
        assert!(!output.out.contains("does not say why"));
        output.out
    };
    let mark = "[ash: result file] ";
    let expected = |module: &str| {
        let mut lines = vec![
            format!("{mark}amount of {module}"),
            format!("{mark}/ by zero\n  | at com.example.Host.rate(Host.java:3)\n"),
        ];
        if is_junit5 {
            lines.extend([
                format!("{mark}named in {module}\n"),
                format!("{mark}each of {module} ==> expected: <7> but was: <0>\n"),
                format!("{mark}each of {module} ==> expected: <8> but was: <0>\n"),
                format!("{mark}deep in {module}\n"),
            ]);
        }
        lines
    };
    // Both at once, where each test of one module has a twin in the other
    let out = run(&["--", "gradle", "test", "--continue"]);
    let (x, y) = out.split_once("> Task :y:test").unwrap();
    for (part, module) in [(x, "x"), (y, "y")] {
        for line in expected(module) {
            assert_eq!(part.matches(&line).count(), 1, "{line}");
        }
        assert_eq!(part.matches(mark).count(), expected(module).len());
    }

    // From another directory, and by a script
    let dir = project.0.path("x");
    let dir = dir.to_str().unwrap();
    let out = run(&[
        "-C",
        "a",
        "--",
        "gradle",
        "-q",
        "-p",
        dir,
        "test",
        "--rerun-tasks",
    ]);
    // Now Gradle does not even name the tests.
    let count = expected("x").len() + 1;
    let title = format!("[ash: {count} failed tests that only the result files name]\n");
    assert!(out.contains(&title));
    assert!(out.contains("com.example.HostTest > holds"));
    assert!(out.contains("amount of x") && out.contains("Host.java:3"));
    let script = project.0.put(
        "build.sh",
        format!("cd {dir} && exec gradle cleanTest test\n"),
    );
    let out = run(&["-C", "a", "--", "sh", &script]);
    assert!(expected("x").iter().all(|line| out.contains(line)));

    // Gradle can print it all by itself.
    let long = "test { testLogging { exceptionFormat 'full' } }\n";
    project.0.put("x/build.gradle", BUILD.to_owned() + long);
    let out = run(&["--", "gradle", ":x:test"]);
    assert!(out.contains("amount of x") && !out.contains(mark));

    // There are no result files.
    let none = "test { reports { junitXml.required = false } }\n";
    project.0.put("y/build.gradle", BUILD.to_owned() + none);
    let output = project.ash(&["run", "gradle :y:cleanTest :y:test"]);
    assert!(!output.out.contains(mark));
    assert!(output.out.contains("[ash] the log does not say why "));
    project.ash(&["end"]);
}
