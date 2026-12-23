//! The report of an `am instrument` run: a pass needs a complete run, and each
//! incomplete or failing twin is never a pass.

use acos_apk::manifest::Instrumentation as Declared;
use acos_services::instrumentation::{
    Plan, Report, RunOutcome, TestStatus, TextBundle, WatcherEvent,
};

fn plan() -> Plan {
    Plan {
        package: "dev.acos.app.test".into(),
        class: "androidx.test.runner.AndroidJUnitRunner".into(),
        target_package: "dev.acos.app".into(),
    }
}

fn bundle(entries: &[(&str, &str)]) -> TextBundle {
    entries
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn status(code: i32, test: &str, numtests: &str) -> WatcherEvent {
    let mut results = bundle(&[
        ("class", "dev.acos.ATest"),
        ("test", test),
        ("numtests", numtests),
    ]);
    if code < 0 {
        results.insert("stack".into(), format!("stack of {test}"));
    }
    WatcherEvent::Status { code, results }
}

fn finished(code: i32) -> WatcherEvent {
    WatcherEvent::Finished {
        code,
        results: bundle(&[("stream", "\nOK (1 test)\n")]),
    }
}

fn report(outcome: RunOutcome, events: &[WatcherEvent]) -> Report {
    Report::new(&plan(), outcome, events)
}

#[test]
fn a_complete_run_passes_and_keeps_the_am_text() {
    let events = [status(1, "a", "1"), status(0, "a", "1"), finished(-1)];
    let report = report(RunOutcome::Finished, &events);
    assert!(report.passed, "{:?}", report.reason);
    assert_eq!(report.count(TestStatus::Passed), 1);
    assert_eq!(
        report.raw,
        "INSTRUMENTATION_STATUS: class=dev.acos.ATest\n\
         INSTRUMENTATION_STATUS: numtests=1\n\
         INSTRUMENTATION_STATUS: test=a\n\
         INSTRUMENTATION_STATUS_CODE: 1\n\
         INSTRUMENTATION_STATUS: class=dev.acos.ATest\n\
         INSTRUMENTATION_STATUS: numtests=1\n\
         INSTRUMENTATION_STATUS: test=a\n\
         INSTRUMENTATION_STATUS_CODE: 0\n\
         INSTRUMENTATION_RESULT: stream=\nOK (1 test)\n\n\
         INSTRUMENTATION_CODE: -1\n"
    );
    assert!(report.pretty.ends_with("\nOK (1 test)\n\n"));
}

#[test]
fn ignored_and_assumption_tests_do_not_fail_a_run_with_a_pass() {
    let events = [
        status(1, "a", "3"),
        status(0, "a", "3"),
        status(1, "b", "3"),
        status(-3, "b", "3"),
        status(1, "c", "3"),
        status(-4, "c", "3"),
        finished(-1),
    ];
    let report = report(RunOutcome::Finished, &events);
    assert!(report.passed, "{:?}", report.reason);
    let statuses: Vec<_> = report.tests.iter().map(|t| t.status).collect();
    assert_eq!(
        statuses,
        [
            TestStatus::Passed,
            TestStatus::Ignored,
            TestStatus::AssumptionFailed
        ]
    );
}

#[test]
fn every_failing_or_incomplete_run_is_not_a_pass() {
    let pass = [status(1, "a", "1"), status(0, "a", "1")];
    let with = |more: &[WatcherEvent]| [&pass[..], more].concat();
    let cases: Vec<(&str, RunOutcome, Vec<WatcherEvent>, &str)> = vec![
        (
            "failure",
            RunOutcome::Finished,
            with(&[status(1, "b", "2"), status(-2, "b", "2"), finished(-1)]),
            "1 of 2 tests failed",
        ),
        (
            "error",
            RunOutcome::Finished,
            with(&[status(1, "b", "2"), status(-1, "b", "2"), finished(-1)]),
            "1 of 2 tests failed",
        ),
        ("zero tests", RunOutcome::Finished, vec![finished(-1)], "zero tests"),
        (
            "missing result",
            RunOutcome::Finished,
            with(&[status(1, "b", "2"), finished(-1)]),
            "reported no result",
        ),
        (
            "fewer than announced",
            RunOutcome::Finished,
            vec![status(1, "a", "5"), status(0, "a", "5"), finished(-1)],
            "expected 5 tests, received 1",
        ),
        (
            "no count",
            RunOutcome::Finished,
            vec![
                WatcherEvent::Status {
                    code: 0,
                    results: bundle(&[("class", "A"), ("test", "a")]),
                },
                finished(-1),
            ],
            "did not announce",
        ),
        (
            "all ignored",
            RunOutcome::Finished,
            vec![status(1, "a", "1"), status(-3, "a", "1"), finished(-1)],
            "no test passed",
        ),
        ("bad code", RunOutcome::Finished, with(&[finished(0)]), "code 0"),
        (
            "crash",
            RunOutcome::Crashed,
            with(&[WatcherEvent::Finished {
                code: 0,
                results: bundle(&[("shortMsg", "Process crashed.")]),
            }]),
            "Process crashed.",
        ),
        ("timeout", RunOutcome::TimedOut, pass.to_vec(), "time limit"),
    ];
    for (name, outcome, events, reason) in cases {
        let report = report(outcome, &events);
        assert!(!report.passed, "{name} must not pass");
        let got = report.reason.unwrap_or_default();
        assert!(got.contains(reason), "{name}: {got:?}");
    }
}

#[test]
fn a_failing_test_keeps_its_stack() {
    let events = [status(1, "a", "1"), status(-2, "a", "1"), finished(-1)];
    let report = report(RunOutcome::Finished, &events);
    assert_eq!(report.tests.len(), 1);
    assert_eq!(report.tests[0].stack.as_deref(), Some("stack of a"));
}

#[test]
fn a_request_is_resolved_or_refused_with_the_platform_text() {
    let mut app = acos_apk::Manifest::default();
    app.package = "dev.acos.app".into();
    let mut test = acos_apk::Manifest::default();
    test.package = "dev.acos.app.test".into();
    let refused = |test: &acos_apk::Manifest, requested: Option<&str>, signer: bool| {
        let error = Plan::resolve(&app, test, requested, signer).expect_err("refused");
        Report::not_started("", "", &error).raw
    };
    assert_eq!(
        refused(&test, None, true),
        "onError: commandError=true message=No instrumentation found for: dev.acos.app.test\n"
    );
    test.instrumentations.push(Declared {
        name: plan().class,
        target_package: "dev.acos.app".into(),
        target_processes: None,
        handle_profiling: false,
        functional_test: false,
    });
    for requested in [
        None,
        Some("dev.acos.app.test"),
        Some("androidx.test.runner.AndroidJUnitRunner"),
        Some("dev.acos.app.test/androidx.test.runner.AndroidJUnitRunner"),
    ] {
        assert_eq!(Plan::resolve(&app, &test, requested, true), Ok(plan()));
    }
    let missing = refused(&test, Some("dev.acos.app.test/.Other"), true);
    assert!(missing.contains(
        "Error=Unable to find instrumentation info for: \
         ComponentInfo{dev.acos.app.test/dev.acos.app.test.Other}"
    ));
    assert!(missing.contains("INSTRUMENTATION_STATUS_CODE: -1"));
    assert!(refused(&test, None, false).contains("does not have a signature matching the target"));
    test.instrumentations[0].target_package = "dev.other".into();
    assert!(refused(&test, None, true)
        .contains("Unable to find instrumentation target package: dev.other"));
}
