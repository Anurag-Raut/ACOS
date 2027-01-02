//! Live integration tests for `raydo test` with the instrumented-tests fixture.
//!
//! Build the fixture first: `tools/build/build-instrumented-tests.sh`. The
//! passing run proves the JUnit and Espresso cases, and each negative twin must
//! show its own raw `am instrument` result.

use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;
use serde_json::Value;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from("../.."))
}

fn artifact_dir(name: &str) -> PathBuf {
    let dir = workspace().join(".cache/instrumentation-tests").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("artifact dir");
    dir
}

fn run_test(name: &str, app: &Path, test: &Path, extra: &[&str]) -> Output {
    let artifacts = artifact_dir(name);
    let mut command = Command::cargo_bin("raydo").expect("raydo binary");
    command
        .env("RAYDO_NO_DAEMON", "1")
        .args([
            "test",
            "--json",
            "--app",
            app.to_str().unwrap(),
            "--test",
            test.to_str().unwrap(),
            "--timeout",
            "180",
            "--artifacts",
            artifacts.to_str().unwrap(),
        ])
        .args(extra);
    command.output().expect("run raydo test")
}

fn envelope(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON: {error}\n{}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn fixtures(name: &str) -> Option<(PathBuf, PathBuf)> {
    let root = workspace();
    let app = root.join("fixtures/build/apps/testlab.apk");
    let test = root.join("fixtures/build/apps/testlab-android-test.apk");
    raydo_test_support::require_some(
        (app.is_file() && test.is_file()).then_some((app, test)),
        name,
        "testlab APKs are missing (tools/build/build-instrumented-tests.sh)",
    )
}

#[test]
fn the_fixture_passing_run_reports_each_junit_and_espresso_case() {
    let Some((app, test)) = fixtures("the_fixture_passing_run_reports_each_junit_and_espresso_case")
    else {
        return;
    };
    let out = run_test(
        "passing",
        &app,
        &test,
        &["-e", "class", "dev.acos.fixtures.testlab.GreeterTest"],
    );
    let json = envelope(&out);
    assert_eq!(json["ok"], true, "{json}");
    assert_eq!(json["result"]["outcome"], "finished");
    assert_eq!(json["result"]["counts"]["passed"], 3);
    assert_eq!(json["result"]["counts"]["ignored"], 1);
    assert_eq!(json["result"]["counts"]["assumption_failed"], 1);
    let raw = json["result"]["raw"].as_str().expect("raw text");
    assert!(raw.contains("INSTRUMENTATION_STATUS_CODE: 0"), "{raw}");
    assert!(raw.contains("INSTRUMENTATION_STATUS_CODE: -3"), "{raw}");
    assert!(raw.contains("INSTRUMENTATION_STATUS_CODE: -4"), "{raw}");
    assert!(raw.contains("INSTRUMENTATION_CODE: -1"), "{raw}");
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn the_fixture_failing_and_crashing_twins_are_never_a_pass() {
    let Some((app, test)) = fixtures("the_fixture_failing_and_crashing_twins_are_never_a_pass")
    else {
        return;
    };
    let failing = run_test(
        "failing",
        &app,
        &test,
        &[
            "-e",
            "class",
            "dev.acos.fixtures.testlab.NegativeTest#wrongLogicFails",
        ],
    );
    let json = envelope(&failing);
    assert_eq!(json["ok"], false, "{json}");
    assert_eq!(json["error"]["code"], "ASSERTION_FAILED", "{json}");
    assert_eq!(json["result"]["outcome"], "finished");
    assert_eq!(json["result"]["tests"][0]["status"], "failed");
    assert!(
        json["result"]["tests"][0]["stack"]
            .as_str()
            .is_some_and(|stack| stack.contains("org.junit.ComparisonFailure")),
        "{json}"
    );
    let raw = json["result"]["raw"].as_str().expect("raw text");
    assert!(raw.contains("INSTRUMENTATION_STATUS_CODE: -2"), "{raw}");
    assert!(raw.contains("INSTRUMENTATION_RESULT: stream="), "{raw}");
    assert!(!failing.status.success(), "a failed test exits nonzero");

    let crashing = run_test(
        "crashing",
        &app,
        &test,
        &[
            "-e",
            "class",
            "dev.acos.fixtures.testlab.NegativeTest#crashOnTheMainThread",
        ],
    );
    let json = envelope(&crashing);
    assert_eq!(json["ok"], false, "{json}");
    assert_eq!(json["error"]["code"], "APP_CRASHED", "{json}");
    assert_eq!(json["result"]["outcome"], "crashed");
    let raw = json["result"]["raw"].as_str().expect("raw text");
    assert!(
        raw.contains("INSTRUMENTATION_RESULT: shortMsg=Process crashed."),
        "{raw}"
    );
    assert!(raw.contains("INSTRUMENTATION_CODE: 0"), "{raw}");
    assert!(!crashing.status.success(), "a crashed test exits nonzero");
}

#[test]
fn a_run_that_only_lists_the_tests_is_not_a_pass() {
    let Some((app, test)) = fixtures("a_run_that_only_lists_the_tests_is_not_a_pass") else {
        return;
    };
    let class = ["-e", "class", "dev.acos.fixtures.testlab.NegativeTest"];
    let out = run_test("listed", &app, &test, &[&class[..], &["-e", "log", "true"]].concat());
    let json = envelope(&out);
    assert_eq!(json["ok"], false, "{json}");
    assert_eq!(json["result"]["outcome"], "finished", "{json}");
    assert_eq!(json["result"]["counts"]["passed"], 0, "{json}");
    assert_eq!(json["result"]["tests"][0]["status"], "listed", "{json}");
    assert!(
        json["error"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("listed, not run")),
        "{json}"
    );
    assert!(!out.status.success(), "a list exits nonzero");
}
