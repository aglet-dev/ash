//! A real build with Maven. This needs `mvn`, a JDK and the network, so it only
//! runs when it is asked for.
#![cfg(unix)]

mod common;

use std::fs;

use common::Workspace;

const PARENT: &str = "<project xmlns='http://maven.apache.org/POM/4.0.0'>
  <modelVersion>4.0.0</modelVersion>
  <groupId>com.example</groupId><artifactId>all</artifactId><version>1</version>
  <packaging>pom</packaging>
  <modules><module>x</module><module>y</module></modules>
  <properties>
    <maven.compiler.source>17</maven.compiler.source>
    <maven.compiler.target>17</maven.compiler.target>
    <project.build.sourceEncoding>UTF-8</project.build.sourceEncoding>
  </properties>
  <dependencies><dependency>
    <groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId>
    <version>5.11.4</version><scope>test</scope>
  </dependency></dependencies>
  <build><plugins><plugin>
    <artifactId>maven-surefire-plugin</artifactId><version>3.5.2</version>
  </plugin></plugins></build>
</project>
";
const MODULE: &str = "<project xmlns='http://maven.apache.org/POM/4.0.0'>
  <modelVersion>4.0.0</modelVersion>
  <parent><groupId>com.example</groupId><artifactId>all</artifactId><version>1</version></parent>
  <artifactId>MODULE</artifactId>
</project>
";
const TEST: &str = "package com.example;
import org.junit.jupiter.api.*;
import org.junit.jupiter.params.*;
import org.junit.jupiter.params.provider.*;
import static org.junit.jupiter.api.Assertions.*;
public class HostTest {
  @Test void amount() { assertEquals(3, 4, \"amount of MODULE\"); }
  @ParameterizedTest @ValueSource(ints = {7, 8}) void each(int n) { assertEquals(n, 0, \"each of MODULE\"); }
  @Nested class Inner { @Test void deep() { fail(\"deep in MODULE\"); } }
}
";

#[test]
#[ignore = "needs mvn, a JDK and the network"]
fn reasons_of_a_build_with_maven() {
    let workspace = Workspace::new();
    workspace.put("pom.xml", PARENT);
    for module in ["x", "y"] {
        let folder = format!("{module}/src/test/java/com/example");
        fs::create_dir_all(workspace.path(&folder)).unwrap();
        let pom = MODULE.replace("MODULE", module);
        workspace.put(&format!("{module}/pom.xml"), pom);
        let test = TEST.replace("MODULE", module);
        workspace.put(&format!("{folder}/HostTest.java"), test);
    }
    let run = |more: &str| {
        let line = format!("mvn -B -ntp -fae -Dmaven.repo.local=repository test{more}");
        let args = ["run", "--full", "--detach-after", "off", "--timeout", "10m"];
        let output = workspace.run(&[&args[..], &["--max-chars", "30000", &line]].concat());
        println!("$ {line}\n{}{}", output.out, output.error);
        assert_eq!(output.exit, 1);
        assert!(!output.out.contains("does not say why"));
        output.out
    };
    let mark = "[ash: result file] ";
    // Maven says it by itself.
    let out = run("");
    for module in ["x", "y"] {
        assert!(out.contains(&format!(
            "amount of {module} ==> expected: <3> but was: <4>"
        )));
    }
    assert!(!out.contains(mark));
    // If something has taken that out, the files still have it.
    let out = run(" | sed -E '/AssertionFailedError|HostTest.*:[0-9]+ /d'");
    for module in ["x", "y"] {
        for line in [
            format!("{mark}amount of {module} ==> expected: <3> but was: <4>\n"),
            format!("{mark}each of {module} ==> expected: <7> but was: <0>\n"),
            format!("{mark}each of {module} ==> expected: <8> but was: <0>\n"),
            format!("{mark}deep in {module}\n"),
        ] {
            assert_eq!(out.matches(&line).count(), 1, "{line}");
        }
    }
    // Each of the eight tests counts once.
    let line = "mvn -B -ntp -fae -Dmaven.repo.local=repository test";
    let args = ["run", "--detach-after", "off", "--timeout", "10m", line];
    let first = workspace.run(&args);
    let second = workspace.run(&args);
    println!("$ {line}\n{}\n$ {line}\n{}", first.out, second.out);
    let counts = ": 0 new, 8 unchanged, 0 not seen this time; ";
    assert!(second.out.contains(counts));
}
