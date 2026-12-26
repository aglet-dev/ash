//! Why tests have failed, from the result files of Gradle and Maven. The logs
//! and the files are like those that these tools write; `tests/gradle.rs` runs
//! the real ones.
#![cfg(unix)]

mod common;

use std::fs;
use std::time::{Duration, SystemTime};

use common::{Output, Workspace};
use serde_json::Value;

/// A failed test: its name, the line and what the exception says.
type Test<'a> = (&'a str, usize, &'a str);

fn escaped(text: &str) -> String {
    let text = text.replace('&', "&amp;").replace('<', "&lt;");
    text.replace('"', "&quot;").replace('\n', "&#10;")
}

/// What Gradle writes for the class `com.x.HostTest`.
fn result_file(tests: &[Test]) -> String {
    let mut xml =
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<testsuite name=\"com.x.HostTest\">\n  \
                   <testcase name=\"fine\" classname=\"com.x.HostTest\"/>\n"
            .to_owned();
    for (name, line, message) in tests {
        let kind = "java.lang.AssertionError";
        let text = match message.is_empty() {
            true => kind.to_owned(),
            false => format!("{kind}: {}", escaped(message)),
        };
        xml += &format!(
            "  <testcase name=\"{name}\" classname=\"com.x.HostTest\">\n    <failure message=\"{text}\" \
             type=\"{kind}\">{text}\n\tat org.junit.Assert.fail(Assert.java:89)\n\tat \
             com.x.HostTest.{name}(HostTest.java:{line})\n</failure>\n  </testcase>\n"
        );
    }
    xml + "  <system-out><![CDATA[<testcase name=\"fake\">]]></system-out>\n</testsuite>\n"
}

/// What Gradle prints for a task that runs them.
fn printed(task: &str, tests: &[Test]) -> String {
    let mut log = format!("> Task {task} FAILED\n\n");
    for (name, line, _) in tests {
        log += &format!(
            "HostTest > {name} FAILED\n    java.lang.AssertionError at HostTest.java:{line}\n\n"
        );
    }
    log + &format!("{0} tests completed, {0} failed\n\n", tests.len())
}

fn summary(task: &str, build: &str) -> String {
    format!(
        "* What went wrong:\nExecution failed for task '{task}'.\n> There were failing tests. See \
         the report at: file://{build}/reports/tests/test/index.html\n\n"
    )
}

struct Project(Workspace);

impl Project {
    fn new() -> Self {
        Self(Workspace::new())
    }

    fn build(&self, module: &str) -> String {
        let path = self.0.path(module).join("build");
        path.to_str().unwrap().to_owned()
    }

    /// A script that does what a build of Gradle with these tests does.
    fn script(&self, module: &str, tests: &[Test]) -> String {
        self.script_with(module, tests, &result_file(tests))
    }

    fn script_with(&self, module: &str, tests: &[Test], xml: &str) -> String {
        let task = format!(":{module}:test");
        let log = printed(&task, tests) + &summary(&task, &self.build(module));
        self.0.put(&format!("{module}.xml"), xml);
        self.0.put(&format!("{module}.log"), log);
        format!(
            "mkdir -p {module}/build/test-results/test; cp {module}.xml \
             {module}/build/test-results/test/TEST-com.x.HostTest.xml; cat {module}.log"
        )
    }

    fn shell(&self, text: &str) -> Output {
        let text = format!("{text}; exit 1");
        self.0.run(&["run", "--full", "--shell", &text])
    }
}

const TWO: [Test; 2] = [
    ("amount", 5, "amount differs expected:<3> but was:<4>"),
    ("list", 9, "Expecting:\n  <[1]>\nto contain \"x\" & y"),
];

#[test]
fn a_reason_stands_below_its_test() {
    let project = Project::new();
    // Another module has a test with the same name.
    let other: [Test; 1] = [("amount", 5, "the other one")];
    let script = project.script("a", &TWO) + "; " + &project.script("b", &other);
    let output = project.shell(&script);
    assert_eq!(output.exit, 1);
    for expected in [
        "HostTest > amount FAILED\n    java.lang.AssertionError at HostTest.java:5\n  [ash: result \
         file] amount differs expected:<3> but was:<4>\n\nHostTest > list FAILED\n    \
         java.lang.AssertionError at HostTest.java:9\n  [ash: result file] Expecting:\n  |   <[1]>\n  \
         | to contain \"x\" & y\n\n",
        "HostTest.java:5\n  [ash: result file] the other one\n\n1 tests completed",
    ] {
        assert!(output.out.contains(expected), "{}", output.out);
    }
    assert!(!output.out.contains("does not say why"), "{}", output.out);

    // The log has nothing but what was printed.
    let log = project.0.text("a.log") + &project.0.text("b.log");
    assert_eq!(project.0.log(1), log.as_bytes());
    assert_eq!(project.0.run(&["log", "1", "--raw"]).out, log);
    let lines = project.0.run(&["log", "1:3-5"]);
    assert_eq!(
        lines.body(),
        "HostTest > amount FAILED\n    java.lang.AssertionError at HostTest.java:5\n\n"
    );

    // It is kept, whatever happens to the files.
    for module in ["a", "b"] {
        fs::remove_dir_all(project.build(module)).unwrap();
    }
    let again = project.0.run(&["log", "1"]);
    assert!(again.out.contains("[ash: result file] the other one\n"));
    let json = project.0.run(&["log", "1", "--json"]).json();
    let text = json["data"]["output"].as_str().unwrap();
    assert!(
        text.contains("  [ash: result file] amount differs"),
        "{text}"
    );
}

#[test]
fn a_script_gets_the_reasons() {
    let project = Project::new();
    let script = project.script("a", &TWO);
    let code = format!(
        "const r = await ash.run({{ shell: {} }}); return [r.reasons, r.stdout];",
        serde_json::to_string(&(script + "; exit 1")).unwrap()
    );
    let output = project.0.run(&["eval", &code]);
    let value: Value = serde_json::from_str(&output.out).unwrap();
    assert_eq!(value[0][0]["test"], "HostTest > amount");
    assert_eq!(value[0][0]["logLine"], 3);
    assert_eq!(value[0][1]["text"], TWO[1].2);
    assert_eq!(value[0].as_array().unwrap().len(), 2);
    assert_eq!(value[1], project.0.text("a.log"));
}

/// Only what this run has written counts.
#[test]
fn what_is_missing_is_said() {
    let project = Project::new();
    let note = |output: &Output, count: &str, why: &str| {
        let dir = project.0.path("a/build/test-results/test");
        let expected = format!(
            "\n[ash] the log does not say why {count} failed, and {why}: {}\n",
            dir.display()
        );
        assert_eq!(output.exit, 1);
        assert!(output.out.contains(&expected), "{}", output.out);
    };
    let script = project.script("a", &TWO);
    let output = project.shell("cat a.log");
    note(&output, "2 tests have", "there are no result files");
    assert!(!output.out.contains("[ash: result file]"));

    project.shell(&script);
    let file = project
        .0
        .path("a/build/test-results/test/TEST-com.x.HostTest.xml");
    let file = fs::File::options().write(true).open(file).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();
    let output = project
        .0
        .run(&["run", "--full", "--shell", "cat a.log; exit 1"]);
    note(
        &output,
        "2 tests have",
        "the result files are older than this run",
    );
    assert!(!output.out.contains("[ash: result file]"));

    // What stands before the damage is used.
    let xml = result_file(&TWO);
    let cut = &xml[..xml.find("name=\"list\"").unwrap()];
    let output = project.shell(&project.script_with("a", &TWO, cut));
    note(
        &output,
        "1 test has",
        "a result file is too long or damaged",
    );
    assert!(output.out.contains("[ash: result file] amount differs"));
    let xml = xml.replace("<testsuite", "<!DOCTYPE x [<!ENTITY a \"b\">]><testsuite");
    let output = project.shell(&project.script_with("a", &TWO, &xml));
    note(
        &output,
        "2 tests have",
        "a result file is too long or damaged",
    );
    // A file about something else
    let output = project.shell(&project.script_with("a", &TWO, &result_file(&[])));
    note(&output, "2 tests have", "no result file of this run does");
    let json = project.0.run(&["log", "--json"]).json();
    assert!(json["ok"] == true);
}

/// `assertTrue` says nothing that could be added, and a longer output has it
/// already.
#[test]
fn nothing_is_said_twice() {
    let project = Project::new();
    let output = project.shell(&project.script("a", &[("holds", 7, "")]));
    assert!(!output.out.contains("[ash: result file]"), "{}", output.out);
    assert!(!output.out.contains("does not say why"), "{}", output.out);

    // Gradle with `exceptionFormat 'full'`
    let script = project.script("a", &TWO);
    let mut log = project.0.text("a.log");
    for (_, line, message) in TWO {
        let short = format!("AssertionError at HostTest.java:{line}\n");
        let message = message.replace('\n', "\n    ");
        let long = format!(
            "AssertionError: {message}\n        at com.x.HostTest.a(HostTest.java:{line})\n"
        );
        log = log.replace(&short, &long);
    }
    project.0.put("a.log", &log);
    let output = project.shell(&script);
    assert!(output.out.contains("AssertionError: amount differs"));
    assert!(!output.out.contains("[ash: result file]"), "{}", output.out);

    // The same for a class that has a name for people, as with JUnit 5
    log = log.replace("HostTest > ", "The host > as a whole > ");
    log = log.replace("at com.x.", "at app//com.x.");
    project.0.put("a.log", &log);
    let output = project.shell(&script);
    assert!(output.out.contains("as a whole > list FAILED\n"));
    assert!(!output.out.contains("[ash: "), "{}", output.out);

    // Maven
    let dir = project.0.path("m/target/surefire-reports");
    fs::create_dir_all(&dir).unwrap();
    let xml = result_file(&TWO).replace("message=\"java.lang.AssertionError: ", "message=\"");
    project.0.put("m.xml", xml);
    let maven = |messages: [&str; 2]| {
        format!(
            "[INFO] --- surefire:3.2.5:test (default-test) @ m ---\n[ERROR] com.x.HostTest.amount -- \
             Time elapsed: 0.01 s <<< FAILURE!\njava.lang.AssertionError{}\n\n[ERROR] \
             com.x.HostTest.list -- Time elapsed: 0.01 s <<< FAILURE!\njava.lang.AssertionError{}\n\n\
             [ERROR] Failed to execute goal org.apache.maven.plugins:maven-surefire-plugin:3.2.5:test \
             (default-test) on project m: There are test failures.\n[ERROR] \n[ERROR] See {} for the \
             individual test results.\n",
            messages[0],
            messages[1],
            dir.display()
        )
    };
    let script = "cp m.xml m/target/surefire-reports/TEST-com.x.HostTest.xml; cat m.log";
    let messages = TWO.map(|(_, _, message)| format!(": {message}"));
    project.0.put("m.log", maven([&messages[0], &messages[1]]));
    let output = project.shell(script);
    assert!(output.out.contains("error: amount differs") || output.out.contains("Error: amount"));
    assert!(!output.out.contains("[ash: "), "{}", output.out);
    project.0.put("m.log", maven([&messages[0], ""]));
    let output = project.shell(script);
    let count = output.out.matches("[ash: result file]").count();
    assert_eq!(count, 1, "{}", output.out);
    assert!(output.out.contains("[ash: result file] Expecting:\n"));
}

/// Two modules of Maven often have classes of the same name.
#[test]
fn modules_of_maven_are_told_apart() {
    let project = Project::new();
    let (mut script, mut log, mut end) = (String::new(), String::new(), String::new());
    for (module, message) in [("x", "one"), ("y", "two")] {
        let dir = project.0.path(module).join("target/surefire-reports");
        fs::create_dir_all(&dir).unwrap();
        let tests: [Test; 2] = [("amount", 5, message), ("list", 9, message)];
        project.0.put(&format!("{module}.xml"), result_file(&tests));
        script += &format!("cp {module}.xml {module}/target/surefire-reports/TEST-a.xml; ");
        log += &format!("[INFO] --- surefire:3.5.2:test (default-test) @ {module} ---\n");
        for (name, ..) in tests {
            log +=
                &format!("[ERROR] com.x.HostTest.{name} -- Time elapsed: 0.01 s <<< FAILURE!\n\n");
        }
        end += &format!(
            "[ERROR] Failed to execute goal org.apache.maven.plugins:maven-surefire-plugin:3.5.2:test \
             (default-test) on project {module}: There are test failures.\n[ERROR] \n[ERROR] See {} \
             for the individual test results.\n",
            dir.display()
        );
    }
    project.0.put("m.log", log + &end);
    let output = project.shell(&(script + "cat m.log"));
    let (x, y) = output.out.split_once("@ y ---").unwrap();
    for (part, own, other) in [(x, "one", "two"), (y, "two", "one")] {
        let count = |text: &str| part.matches(&format!("] {text}\n")).count();
        assert_eq!((count(own), count(other)), (2, 0), "{}", output.out);
    }
    assert!(!output.out.contains("only the result files name"));
}

/// Nobody can say which of them this one is.
#[test]
fn a_guess_is_not_shown() {
    let project = Project::new();
    let same: [Test; 2] = [("same", 5, "one"), ("same", 5, "two")];
    // As many as there are failures: in the same order
    let output = project.shell(&project.script("a", &same));
    let (one, two) = output.out.split_once("[ash: result file] one\n").unwrap();
    assert!(!one.contains("two") && two.contains("[ash: result file] two\n"));

    let script = project.script_with("a", &same[..1], &result_file(&same));
    let output = project.shell(&script);
    assert!(!output.out.contains("[ash: result file]"), "{}", output.out);
    assert!(output.out.contains("does not say why 1 test has failed"));

    // The kind and the place have to be the same too.
    let moved: [Test; 1] = [("same", 6, "moved")];
    let output = project.shell(&project.script_with("a", &same[..1], &result_file(&moved)));
    assert!(!output.out.contains("[ash: result file]"), "{}", output.out);

    // Of two runs in one command, only the files of the last one are left.
    let first = project.script("a", &[("same", 5, "before")]);
    let output = project.shell(&format!("{first}; {first}"));
    let (first, last) = output.out.split_once("1 tests completed").unwrap();
    assert!(!first.contains("result file]"), "{}", output.out);
    assert!(
        last.contains("[ash: result file] before\n"),
        "{}",
        output.out
    );
}

/// `gradle -q` prints no names, and `| tail` takes some away.
#[test]
fn tests_that_the_log_does_not_name() {
    let project = Project::new();
    let tests = [TWO[0], TWO[1], ("holds", 7, "")];
    let script = project.script("a", &tests);
    let summary = summary(":a:test", &project.build("a"));
    project.0.put("a.log", &summary);
    let output = project.shell(&script);
    let expected = "[ash: 3 failed tests that only the result files name]\n\
                    com.x.HostTest > amount FAILED\n  \
                    [ash: result file] java.lang.AssertionError: amount differs expected:<3> but \
                    was:<4>\n  | at com.x.HostTest.amount(HostTest.java:5)\n\
                    com.x.HostTest > list FAILED\n  \
                    [ash: result file] java.lang.AssertionError: Expecting:\n  |   <[1]>\n  \
                    | to contain \"x\" & y\n  | at com.x.HostTest.list(HostTest.java:9)\n\
                    com.x.HostTest > holds FAILED\n  [ash: result file] java.lang.AssertionError\n  \
                    | at com.x.HostTest.holds(HostTest.java:7)\n";
    let expected = expected.to_owned() + &summary;
    assert!(output.out.contains(&expected), "{}", output.out);
    let code = format!(
        "return (await ash.run({{ shell: {} }})).reasons[0].logLine",
        serde_json::to_string(&(script.clone() + "; exit 1")).unwrap()
    );
    assert_eq!(project.0.run(&["eval", &code]).out, "null\n");

    // The one that is named is not listed once more.
    let named = "HostTest > list FAILED\n    java.lang.AssertionError at HostTest.java:9\n\n";
    project.0.put("a.log", named.to_owned() + &summary);
    let output = project.shell(&script);
    let (first, rest) = output.out.split_once("HostTest.java:9\n").unwrap();
    assert!(first.contains("[ash: 2 failed tests that only the result files name]\n"));
    assert!(
        first.contains("HostTest > holds FAILED\n"),
        "{}",
        output.out
    );
    assert!(
        rest.starts_with("  [ash: result file] Expecting:\n"),
        "{}",
        output.out
    );

    // As many as there is room for
    let names: Vec<String> = (0..900).map(|n| format!("case{n}")).collect();
    let tests: Vec<Test> = names.iter().map(|name| (&**name, 5, "expected")).collect();
    let script = project.script("a", &tests);
    project.0.put("a.log", &summary);
    let output = project.shell(&script);
    assert!(output.out.chars().count() <= 8000);
    let shown = output.out.matches("[ash: result file]").count();
    assert!(shown > 20, "{}", output.out);
    let left_out = format!("Cut or left out: {} reasons", 900 - shown);
    assert!(output.out.contains(&left_out), "{}", output.out);
    let json = project.0.run(&["log", "--json"]).json();
    let output = project.0.run(&["log"]);
    assert_eq!(json["ok"], true, "{}", output.out);

    // Another value is a change here as well.
    let run = |value: &str| {
        let script = project.script("a", &[("other", 9, value), ("amount", 5, "same")]);
        project.0.put("a.log", &summary);
        let script = format!("seq 1 400 | sed 's/^/working on /'; {script}; exit 1");
        project.0.run(&["run", "--shell", &script])
    };
    run("was:<4>");
    let output = run("was:<5>");
    let (new, same) = output.out.split_once("unchanged since").expect(&output.out);
    assert!(
        new.contains("was:<5>\n") && !new.contains("same\n"),
        "{}",
        output.out
    );
    assert!(same.contains("com.x.HostTest > amount FAILED\n"));
    // Without any file, not even that is known.
    fs::remove_dir_all(project.build("a")).unwrap();
    let output = project.shell("cat a.log");
    let note =
        "[ash] the log does not say which tests have failed, and there are no result files: ";
    assert!(output.out.contains(note), "{}", output.out);
}

/// The build can be anywhere, also without a line for each task.
#[test]
fn a_build_in_another_directory() {
    let project = Project::new();
    let dir = project.0.path("with space/é");
    fs::create_dir_all(dir.join("build/test-results/test")).unwrap();
    let script = project.script("a", &TWO);
    let log = project.0.text("a.log").replace("> Task :a:test FAILED", "");
    let url = dir
        .to_str()
        .unwrap()
        .replace(' ', "%20")
        .replace('é', "%C3%A9");
    let log = log.replace(&project.build("a"), &format!("{url}/build"));
    project.0.put("a.log", log);
    let to = "'with space/é/build/test-results/test/TEST-com.x.HostTest.xml'";
    project.0.put(
        "wrapper.sh",
        format!("cd c/.. && cp a.xml {to} && cat a.log && exit 1\n"),
    );
    let output = project.0.run(&["run", "--", "sh", "wrapper.sh"]);
    assert!(!script.is_empty() && output.exit == 1);
    assert!(
        output.out.contains("[ash: result file] amount differs"),
        "{}",
        output.out
    );
}

#[test]
fn a_secret_in_a_result_file_is_hidden() {
    let project = Project::new();
    project.0.put(".env", "KEY=hunter2-hunter2\n");
    let script = project.script("a", &[("login", 5, "key was hunter2-hunter2")]);
    let script = script + "; exit 1";
    let args = ["run", "--env-file", ".env", "--shell", &script];
    let output = project.0.run(&args);
    assert!(
        output.out.contains("[ash: result file] key was ***\n"),
        "{}",
        output.out
    );
    assert!(output.out.contains("*** stands for a value"));
    for args in [&["log"][..], &["log", "--json"], &["again", "--full"]] {
        let output = project.0.run(args);
        assert!(
            output.out.contains("key was ***"),
            "{args:?} {}",
            output.out
        );
        assert!(!output.out.contains("hunter2"), "{args:?}");
    }
}

#[test]
fn many_reasons_keep_to_the_limit() {
    let project = Project::new();
    for (count, least) in [(40, 40), (100, 40), (900, 3)] {
        let names: Vec<String> = (0..count).map(|n| format!("case{n}")).collect();
        let texts: Vec<String> = (0..count)
            .map(|n| format!("amount {n} differs expected:<{n}> but was:<{}>", n + 1))
            .collect();
        let tests: Vec<Test> = (0..count)
            .map(|n| (&*names[n], n + 5, &*texts[n]))
            .collect();
        let script = project.script("a", &tests) + "; exit 1";
        let output = project.0.run(&["run", "--full", "--shell", &script]);
        assert!(output.out.chars().count() <= 8000);
        let whole = |output: &Output| {
            let has = |text: &&String| output.out.contains(&format!("result file] {text}\n"));
            texts.iter().filter(has).count()
        };
        let shown = whole(&output);
        assert!(shown >= least, "{count}: {shown}\n{}", output.out);
        if shown == count {
            assert!(!output.out.contains("Cut or left out"));
            continue;
        }
        let left_out = format!("Cut or left out: {} reasons", count - shown);
        let last = output.out.lines().last().unwrap();
        let (_, rest) = last.split_once(&left_out).unwrap();
        let (_, more) = rest.split_once("see ash ").unwrap();
        let more: Vec<&str> = more.split(". ").next().unwrap().split(' ').collect();
        let output = project.0.run(&more);
        assert_eq!(whole(&output), count, "{more:?}");
        let json = project.0.run(&["log", "--json"]).json();
        let text = json["data"]["output"].as_str().unwrap();
        assert!(text.chars().count() <= 8000);
    }
    // One that is very long leaves room for the others.
    let long = "x".repeat(3000) + "\nsecond";
    let tests: [Test; 3] = [("a", 5, &long), ("b", 6, &long), ("c", 7, "short")];
    let output = project.shell(&project.script("a", &tests));
    assert!(output.out.chars().count() <= 8000);
    assert!(output.out.contains("[ash: result file] short\n"));
    assert_eq!(output.out.matches("[ash: result file] xxxx").count(), 2);
}

/// By then, another build may have overwritten the files.
#[test]
fn a_result_that_is_fetched_later() {
    let project = Project::new();
    let script = project.script("a", &TWO) + "; sleep 0.5; exit 1";
    let args = ["run", "--detach-after", "100ms", "--shell", &script];
    assert_eq!(project.0.run(&args).exit, 75);
    std::thread::sleep(Duration::from_millis(1000));
    project.shell(&project.script("a", &[("amount", 5, "later")]));
    let output = project.0.run(&["wait", "1"]);
    assert_eq!(output.exit, 1);
    assert!(
        output.out.contains("[ash: result file] amount differs"),
        "{}",
        output.out
    );
    assert!(!output.out.contains("later"));
}

/// If only the value is another one, the log is the same.
#[test]
fn another_value_is_a_change() {
    let project = Project::new();
    let run = |second: &str| {
        let tests: [Test; 2] = [("amount", 5, "expected:<3>"), ("other", 9, second)];
        // Long enough for a report to be shorter
        let noise = "seq 1 400 | sed 's/^/working on /'";
        let script = format!("{noise}; {}; exit 1", project.script("a", &tests));
        project.0.run(&["run", "--shell", &script])
    };
    run("was:<4>");
    let output = run("was:<5>");
    let (new, same) = output
        .out
        .split_once("unchanged since #1")
        .expect(&output.out);
    assert!(new.contains("HostTest > other FAILED\n"), "{}", output.out);
    assert!(
        new.contains("  [ash: result file] was:<5>\n"),
        "{}",
        output.out
    );
    assert!(!new.contains("expected:<3>") && same.contains("HostTest > amount FAILED"));
    let output = run("was:<5>");
    assert!(output.out.contains(": 0 new, "), "{}", output.out);
}
