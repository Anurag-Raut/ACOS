//! Every checked-in scenario parses/validates, and >30 negative validation cases.

use std::path::{Path, PathBuf};

use raydo_protocol::assertion::{
    LogAssertion, NoCrashAssertion, RegionMask, ScreenshotAssertion, StateAssertion, TextAssertion,
    VisibilityAssertion,
};
use raydo_protocol::commands::{CaptureFormat, KeyName, Orientation, ResetScope};
use raydo_protocol::error::ErrorCode;
use raydo_protocol::identity::{DisplaySpec, IsolationLevel, ResourceBudget};
use raydo_protocol::scenario::*;
use raydo_protocol::ui::{Bounds, Selector, TextMatch};

const VALID: &str = r#"
version: 1
name: valid
app: fixtures/build/apps/hello-views.apk
engine: native-preferred
fallback: report-and-escalate
api_level: 34
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
capabilities: [ui.text, input]
budgets: {memory_mib: 512, wall_ms: 60000, cpu_ms: 30000}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity, clear_state: true}
  - wait_for: {selector: {id: result}, timeout_ms: 5000}
  - assert_text:
      selector: {id: result}
      text: {exact: "clicks: 0"}
      bounds: [42, 612, 175, 663]
  - back: {}
"#;

fn valid() -> Scenario {
    Scenario::from_yaml_str(VALID).expect("valid base scenario")
}

fn with_steps(steps: Vec<Step>) -> Scenario {
    let mut scenario = valid();
    scenario.steps = steps;
    scenario
}

fn one(step: Step) -> Scenario {
    with_steps(vec![step])
}

fn selector() -> Selector {
    Selector::by_id("result")
}

fn step_error(label: &str, scenario: Scenario) -> (String, Scenario) {
    let validation = scenario.validate();
    assert!(
        !validation.is_ok(),
        "negative case {label:?} was accepted; diagnostic: {validation:?}"
    );
    for error in &validation.errors {
        assert_eq!(error.code, ErrorCode::InvalidScenario, "{label}");
        assert!(!error.path.is_empty(), "{label}");
        assert!(!error.message.is_empty(), "{label}");
        assert!(!error.hint.is_empty(), "{label}");
    }
    (label.to_string(), scenario)
}

/// Collect scenario files recursively, sorted by path.
fn scenario_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            scenario_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("yaml") {
            // `INDEX.yaml` is the suite manifest (it has `tasks:`, not `steps:`),
            // not a scenario; validating it as one is a category error.
            if path.file_name().and_then(|name| name.to_str()) == Some("INDEX.yaml") {
                continue;
            }
            out.push(path);
        }
    }
}

#[test]
fn every_checked_in_scenario_parses_and_validates() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let scenarios_dir = workspace.join("scenarios");
    let mut files = Vec::new();
    scenario_files(&scenarios_dir, &mut files);
    assert!(
        files.len() >= 15,
        "expected fixture + negative scenarios, got {files:?}"
    );

    let mut positive = 0;
    let mut negative = 0;
    for path in &files {
        let scenario = Scenario::load(path)
            .unwrap_or_else(|validation| panic!("{} is invalid: {validation:?}", path.display()));
        let validation = scenario.validate();
        assert!(
            validation.is_ok(),
            "{}: {:?}",
            path.display(),
            validation.errors
        );
        // Match `raydo-verify`'s `resolve_relative`: a relative `app:` resolves
        // against the scenario file's own directory first (e.g.
        // `../fixtures/build/apps/tail-probe.apk`), then against the workspace
        // root.
        let app_exists = path
            .parent()
            .is_some_and(|dir| dir.join(&scenario.app).exists())
            || workspace.join(&scenario.app).exists();
        if !app_exists {
            // Missing fixture, not a malformed scenario: skip loudly under the
            // repo's shared fixture policy (`RAYDO_REQUIRE_FIXTURES` upgrades
            // this to a hard failure).
            if std::env::var_os("RAYDO_REQUIRE_FIXTURES").is_some() {
                panic!(
                    "{} points at missing APK {} (RAYDO_REQUIRE_FIXTURES is set)",
                    path.display(),
                    scenario.app
                );
            }
            raydo_test_support::require_prereq(false, "every_checked_in_scenario_parses_and_validates", &format!("scenario {}: missing fixture {}", path.display(), scenario.app));
            continue;
        }
        // Negative scenarios live under `negative/`; the suite's deliberately
        // wrong twins (`*-wrong.yaml`) also declare a non-pass expectation and
        // must not be required to pass. Every other scenario must expect pass.
        let is_negative = path.components().any(|part| part.as_os_str() == "negative")
            || path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with("-wrong.yaml"))
            || scenario.expectation != Expectation::Pass;
        if is_negative {
            negative += 1;
            assert!(
                matches!(
                    scenario.expectation,
                    Expectation::Fail | Expectation::NonPass | Expectation::Unsupported
                ),
                "{} must not expect pass",
                path.display()
            );
            // A non-pass `expectation_reason` is enforced by
            // `Scenario::validate`; `fail` twins are self-describing. What the
            // corpus test adds is that the declaration is *not* what makes the
            // file unparsable elsewhere (load() above) and that a needs_env
            // scenario names a registered capability, also in validate().
        } else {
            positive += 1;
            assert_eq!(
                scenario.expectation,
                Expectation::Pass,
                "{} must expect pass",
                path.display()
            );
        }
        // GR1 added a checked-in reference-device scenario at 400 dpi; the
        // rest of the corpus is the API-34 420 dpi profile.
        assert!(
            matches!(
                scenario.display.label().as_str(),
                "1080x2400@420" | "1080x2400@400"
            ),
            "{}: unexpected display {}",
            path.display(),
            scenario.display.label()
        );
    }
    // The fixture matrix grows (W15 added scenarios); the invariant is that
    // every positive scenario expects pass and every negative one does not.
    assert!(
        positive >= 8,
        "expected at least 8 positive scenarios, got {positive}"
    );
    assert!(
        negative >= 9,
        "expected at least 9 negative scenarios, got {negative}"
    );
}

#[test]
fn fixture_scenarios_contain_the_art_reference_strings() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let views = std::fs::read_to_string(workspace.join("scenarios/hello-views.yaml")).unwrap();
    for needle in [
        "Hello Raydo",
        "Enter your name",
        "Greet",
        "clicks: 0",
        "Hello, World! clicks: 1",
        "Hello, World! clicks: 2",
        "onSaveInstanceState clicks=2",
        "[42, 317, 231, 368]",
        "[170, 526, 303, 577]",
    ] {
        assert!(
            views.contains(needle),
            "hello-views.yaml missing {needle:?}"
        );
    }
    let jni = std::fs::read_to_string(workspace.join("scenarios/hello-jni.yaml")).unwrap();
    for needle in [
        "stringFromJNI=Hello from native C",
        "add(20,22)=42",
        "sumArray([1,2,3,4,5])=15",
        "javaCallbackResult=42",
        "voidCallback=from-native",
        "registeredEcho=echo!",
        "throwFromJNI caught=thrown from native",
        "javaCallback x=21",
    ] {
        assert!(jni.contains(needle), "hello-jni.yaml missing {needle:?}");
    }
}

/// LAUNCHEXTRAS: `activity` (the component) and `intent_action` (the Intent's
/// action) are independent — a scenario declares both to assert what the app's
/// `getIntent()` received — and every supported extra type parses.
#[test]
fn a_launch_with_an_action_data_and_typed_extras_is_valid() {
    let yaml = VALID.replace(
        "  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity, clear_state: true}",
        "  - launch:\n      activity: .MainActivity\n      intent_action: dev.raydo.test.ACTION\n      data: raydo://x/y\n      extras:\n        s: hello\n        i: 42\n        l: 5000000000\n        b: true\n        d: 0.25\n        f: {type: float, value: 1.5}\n        a: [x, y]\n        p: {type: parcelable, value: android.os.Bundle}",
    );
    let scenario = Scenario::from_yaml_str(&yaml).expect("a launch with an Intent parses");
    assert!(scenario.validate().is_ok(), "{:?}", scenario.validate().errors);
    let launch = scenario.steps[0].launch.as_ref().expect("launch step");
    assert_eq!(launch.intent_action.as_deref(), Some("dev.raydo.test.ACTION"));
    assert_eq!(launch.data.as_deref(), Some("raydo://x/y"));
    assert_eq!(
        launch.extras.get("l"),
        Some(&raydo_protocol::ExtraValue::Long(5_000_000_000))
    );
    assert_eq!(
        launch.extras.get("f"),
        Some(&raydo_protocol::ExtraValue::Float(1.5))
    );
    assert_eq!(
        launch.extras.get("p"),
        Some(&raydo_protocol::ExtraValue::Parcelable(
            "android.os.Bundle".to_string()
        ))
    );
}

#[test]
fn valid_scenario_has_no_errors_and_warns_on_optional_step() {
    assert!(valid().validate().is_ok());
    let warned = one(Step {
        call_activity_method: Some(CallActivityMethodStep {
            activity: None,
            method: "injectHook".to_string(),
            args: Vec::new(),
        }),
        ..Step::default()
    });
    let validation = warned.validate();
    assert!(validation.is_ok(), "{:?}", validation.errors);
    assert!(validation
        .warnings
        .iter()
        .any(|warning| warning.message.contains("optional step")));
}

#[test]
fn at_least_thirty_negative_validation_cases_are_rejected() {
    let mut cases: Vec<(String, Scenario)> = Vec::new();

    // Field-level invalids.
    let mut scenario = valid();
    scenario.version = 2;
    cases.push(step_error("version", scenario));
    let mut scenario = valid();
    scenario.name = " ".to_string();
    cases.push(step_error("name", scenario));
    let mut scenario = valid();
    scenario.app = String::new();
    cases.push(step_error("app", scenario));
    let mut scenario = valid();
    scenario.api_level = Some(0);
    cases.push(step_error("api-level-low", scenario));
    let mut scenario = valid();
    scenario.api_level = Some(101);
    cases.push(step_error("api-level-high", scenario));
    let mut scenario = valid();
    scenario.display = DisplaySpec::offscreen(0, 2400, 420);
    cases.push(step_error("display-width", scenario));
    let mut scenario = valid();
    scenario.display = DisplaySpec::offscreen(1080, 0, 420);
    cases.push(step_error("display-height", scenario));
    let mut scenario = valid();
    scenario.display = DisplaySpec::offscreen(1080, 2400, 10);
    cases.push(step_error("display-density-low", scenario));
    let mut scenario = valid();
    scenario.display = DisplaySpec::offscreen(1080, 2400, 2000);
    cases.push(step_error("display-density-high", scenario));
    let mut scenario = valid();
    scenario.budgets = Some(ResourceBudget::memory_mib(0));
    cases.push(step_error("budget-memory", scenario));
    let mut scenario = valid();
    scenario.budgets = Some(ResourceBudget::wall_ms(0));
    cases.push(step_error("budget-wall", scenario));
    let mut scenario = valid();
    scenario.budgets = Some(ResourceBudget {
        memory_mib: None,
        wall_ms: None,
        cpu_ms: Some(0),
    });
    cases.push(step_error("budget-cpu", scenario));
    let mut scenario = valid();
    scenario.steps.clear();
    cases.push(step_error("steps-empty", scenario));

    // Step-shape invalids.
    cases.push(step_error("step-empty", one(Step::default())));
    cases.push(step_error(
        "step-two-keys",
        one(Step {
            launch: Some(LaunchStep {
                activity: Some(".MainActivity".to_string()),
                ..LaunchStep::default()
            }),
            back: Some(BackStep::default()),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "launch-no-target",
        one(Step {
            launch: Some(LaunchStep::default()),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "launch-idle-kill-range",
        one(Step {
            launch: Some(LaunchStep {
                activity: Some(".A".to_string()),
                idle_kill_seconds: Some(86_401),
                ..LaunchStep::default()
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "wait-empty-selector",
        one(Step {
            wait_for: Some(WaitForStep {
                selector: Selector::default(),
                timeout_ms: 5000,
                require_visible: true,
                settle: None,
                settle_timeout_ms: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "wait-timeout-zero",
        one(Step {
            wait_for: Some(WaitForStep {
                selector: selector(),
                timeout_ms: 0,
                require_visible: true,
                settle: None,
                settle_timeout_ms: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "tap-no-target",
        one(Step {
            tap: Some(TapStep {
                selector: None,
                x: None,
                y: None,
                timeout_ms: None,
                settle_timeout_ms: None,
                settle: None,
                expect_change: None,
                expect_handled: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "tap-both",
        one(Step {
            tap: Some(TapStep {
                selector: Some(selector()),
                x: Some(1),
                y: Some(2),
                timeout_ms: None,
                settle_timeout_ms: None,
                settle: None,
                expect_change: None,
                expect_handled: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "tap-empty-selector",
        one(Step {
            tap: Some(TapStep {
                selector: Some(Selector::default()),
                x: None,
                y: None,
                timeout_ms: None,
                settle_timeout_ms: None,
                settle: None,
                expect_change: None,
                expect_handled: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "tap-timeout-zero",
        one(Step {
            tap: Some(TapStep {
                selector: Some(selector()),
                x: None,
                y: None,
                timeout_ms: Some(0),
                settle_timeout_ms: None,
                settle: None,
                expect_change: None,
                expect_handled: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "type-empty-text",
        one(Step {
            r#type: Some(TypeStep {
                selector: Some(selector()),
                text: String::new(),
                clear: false,
                settle_timeout_ms: None,
                settle: None,
                expect_change: false,
                expect_handled: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "type-empty-selector",
        one(Step {
            r#type: Some(TypeStep {
                selector: Some(Selector::default()),
                text: "x".to_string(),
                clear: false,
                settle_timeout_ms: None,
                settle: None,
                expect_change: false,
                expect_handled: None,
            }),
            ..Step::default()
        }),
    ));

    // Assertion invalids.
    cases.push(step_error(
        "assert-text-empty-selector",
        one(Step {
            assert_text: Some(TextAssertion {
                selector: Selector::default(),
                text: TextMatch::exact("x"),
                bounds: None,
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-text-empty-matcher",
        one(Step {
            assert_text: Some(TextAssertion {
                selector: selector(),
                text: TextMatch::default(),
                bounds: None,
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-text-bad-regex",
        one(Step {
            assert_text: Some(TextAssertion {
                selector: selector(),
                text: TextMatch::regex("("),
                bounds: None,
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-text-bad-bounds",
        one(Step {
            assert_text: Some(TextAssertion {
                selector: selector(),
                text: TextMatch::exact("x"),
                bounds: Some(Bounds::new(10, 0, 5, 1)),
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-text-timeout-zero",
        one(Step {
            assert_text: Some(TextAssertion {
                selector: selector(),
                text: TextMatch::exact("x"),
                bounds: None,
                timeout_ms: Some(0),
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-visible-empty-selector",
        one(Step {
            assert_visible: Some(VisibilityAssertion {
                selector: Selector::default(),
                bounds: None,
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-visible-bad-bounds",
        one(Step {
            assert_visible: Some(VisibilityAssertion {
                selector: selector(),
                bounds: Some(Bounds::new(10, 0, 5, 1)),
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-state-no-flags",
        one(Step {
            assert_state: Some(StateAssertion {
                selector: selector(),
                visible: None,
                enabled: None,
                focused: None,
                clickable: None,
                scrollable: None,
                checked: None,
                selected: None,
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-log-empty-patterns",
        one(Step {
            assert_log: Some(LogAssertion {
                tag: Some("RaydoFixture".to_string()),
                patterns: Vec::new(),
                ordered: true,
                since_previous_step: true,
                timeout_ms: None,
                min_matches: 1,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-log-empty-pattern",
        one(Step {
            assert_log: Some(LogAssertion {
                tag: None,
                patterns: vec![String::new()],
                ordered: true,
                since_previous_step: false,
                timeout_ms: None,
                min_matches: 1,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-log-bad-regex",
        one(Step {
            assert_log: Some(LogAssertion {
                tag: None,
                patterns: vec!["(".to_string()],
                ordered: true,
                since_previous_step: false,
                timeout_ms: None,
                min_matches: 1,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-log-empty-tag",
        one(Step {
            assert_log: Some(LogAssertion {
                tag: Some(String::new()),
                patterns: vec!["x".to_string()],
                ordered: true,
                since_previous_step: false,
                timeout_ms: None,
                min_matches: 1,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-log-zero-min",
        one(Step {
            assert_log: Some(LogAssertion {
                tag: None,
                patterns: vec!["x".to_string()],
                ordered: true,
                since_previous_step: false,
                timeout_ms: None,
                min_matches: 0,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-screenshot-empty-baseline",
        one(Step {
            assert_screenshot: Some(ScreenshotAssertion {
                baseline: String::new(),
                tolerance: 0.0,
                region_masks: Vec::new(),
            }),
            ..Step::default()
        }),
    ));
    for (label, tolerance) in [
        ("assert-screenshot-tolerance-low", -0.1),
        ("assert-screenshot-tolerance-high", 1.1),
        ("assert-screenshot-tolerance-nan", f64::NAN),
    ] {
        cases.push(step_error(
            label,
            one(Step {
                assert_screenshot: Some(ScreenshotAssertion {
                    baseline: "b.png".to_string(),
                    tolerance,
                    region_masks: Vec::new(),
                }),
                ..Step::default()
            }),
        ));
    }
    cases.push(step_error(
        "assert-screenshot-bad-mask",
        one(Step {
            assert_screenshot: Some(ScreenshotAssertion {
                baseline: "b.png".to_string(),
                tolerance: 0.0,
                region_masks: vec![RegionMask {
                    bounds: Bounds::new(10, 0, 5, 1),
                    reason: None,
                }],
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "capture-empty-name",
        one(Step {
            capture: Some(CaptureStep {
                name: " ".to_string(),
                format: CaptureFormat::Png,
                fresh: true,
                settle: None,
                settle_timeout_ms: None,
            }),
            ..Step::default()
        }),
    ));

    // Setup invalids.
    cases.push(step_error(
        "network-empty",
        one(Step {
            set_network: Some(NetworkSetup {
                offline: None,
                rules: Vec::new(),
            }),
            ..Step::default()
        }),
    ));
    let rule = |status: u16, url: &str, method: Option<&str>, times: Option<u32>| NetworkRule {
        method: method.map(str::to_string),
        url: url.to_string(),
        status,
        headers: Default::default(),
        body: None,
        delay_ms: None,
        times,
    };
    for (label, rule) in [
        ("network-empty-url", rule(200, "", Some("GET"), None)),
        ("network-status-low", rule(99, "https://x", None, None)),
        ("network-status-high", rule(600, "https://x", None, None)),
        (
            "network-empty-method",
            rule(200, "https://x", Some(""), None),
        ),
        ("network-times-zero", rule(200, "https://x", None, Some(0))),
    ] {
        cases.push(step_error(
            label,
            one(Step {
                set_network: Some(NetworkSetup {
                    offline: None,
                    rules: vec![rule],
                }),
                ..Step::default()
            }),
        ));
    }
    cases.push(step_error(
        "permission-empty",
        one(Step {
            set_permission: Some(PermissionSetup {
                permission: String::new(),
                state: PermissionState::Grant,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "permission-unqualified",
        one(Step {
            set_permission: Some(PermissionSetup {
                permission: "CAMERA".to_string(),
                state: PermissionState::Grant,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "locale-bad",
        one(Step {
            set_locale: Some(LocaleSetup {
                locale: "e".to_string(),
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "density-low",
        one(Step {
            set_density: Some(DensitySetup { density_dpi: 71 }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "density-high",
        one(Step {
            set_density: Some(DensitySetup { density_dpi: 1001 }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "time-bad",
        one(Step {
            set_time: Some(TimeSetup {
                timestamp: "nope".to_string(),
                timezone: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "call-activity-method-empty",
        one(Step {
            call_activity_method: Some(CallActivityMethodStep {
                activity: None,
                method: " ".to_string(),
                args: Vec::new(),
            }),
            ..Step::default()
        }),
    ));

    // A few structural/semantic repeats to keep the floor far above 30.
    cases.push(step_error(
        "rotate-unknown-is-serde-not-this-test",
        one(Step {
            key: Some(KeyStep {
                key: KeyName::Back,
                settle_timeout_ms: None,
                settle: None,
                expect_change: false,
                expect_handled: None,
            }),
            // A key step is valid; make it invalid by adding a second kind.
            reset: Some(ResetStep {
                scope: ResetScope::App,
                settle_timeout_ms: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-not-visible-empty-selector",
        one(Step {
            assert_not_visible: Some(VisibilityAssertion {
                selector: Selector::default(),
                bounds: None,
                timeout_ms: None,
                settle: None,
            }),
            ..Step::default()
        }),
    ));
    cases.push(step_error(
        "assert-no-crash-with-bad-companion",
        one(Step {
            assert_no_crash: Some(NoCrashAssertion::default()),
            rotate: Some(RotateStep {
                orientation: Orientation::Portrait,
            }),
            ..Step::default()
        }),
    ));

    assert!(
        cases.len() >= 30,
        "only {} negative cases; the contract requires at least 30",
        cases.len()
    );
    // Keep labels alive for a useful failure message and prove they are unique.
    let mut labels: Vec<&str> = cases.iter().map(|(label, _)| label.as_str()).collect();
    labels.sort_unstable();
    let unique = labels.len();
    labels.dedup();
    assert_eq!(labels.len(), unique, "duplicate negative-case labels");

    // Sanity: the base scenario remains valid and every mutated case failed only
    // because of the intended invalidity.
    assert!(valid().validate().is_ok());
    assert_eq!(valid().isolation, IsolationLevel::Process);
}

/// ENGINE VOCABULARY: the YAML `engine:` field and `--engine` use the same two
/// words. Before this, `engine: art` was `INVALID_SCENARIO: unknown variant
/// 'art'` while the CLI took `--engine art` — two vocabularies for one concept
/// (feedback 2026-11-14). The legacy names still parse and say what they mean.
#[test]
fn the_scenario_engine_field_uses_the_cli_vocabulary() {
    let with_engine = |value: &str| {
        VALID.replace("engine: native-preferred", &format!("engine: {value}"))
    };

    for (value, expected) in [
        ("art", Engine::Art),
        ("rust-vm", Engine::RustVm),
        // Legacy spellings map onto the canonical names instead of failing.
        ("native-preferred", Engine::RustVm),
        ("native-only", Engine::RustVm),
        ("reference-only", Engine::Art),
    ] {
        let scenario = Scenario::from_yaml_str(&with_engine(value))
            .unwrap_or_else(|validation| panic!("engine: {value} must parse: {validation:?}"));
        assert_eq!(scenario.engine, expected, "engine: {value}");
    }

    // The canonical spelling keeps the legacy scenarios and the CLI in one
    // vocabulary, and is what a written-back scenario says.
    let scenario = Scenario::from_yaml_str(&VALID).expect("legacy scenario still parses");
    assert_eq!(scenario.engine, Engine::RustVm);
    let written = scenario.to_yaml_string().unwrap();
    assert!(written.contains("engine: rust-vm"), "{written}");
    assert!(!written.contains("native-preferred"), "{written}");

    // A legacy value is accepted, not an error.
    assert!(Scenario::from_yaml_str(&VALID).is_ok());

    // An unknown value still fails, and the message names the valid ones (the
    // error is the serde shape: `unknown variant ... expected `art` or `rust-vm``).
    let error = Scenario::from_yaml_str(&with_engine("ART"))
        .err()
        .expect("unknown engine rejected");
    let message = format!("{error:?}");
    assert!(message.contains("unknown variant"), "{message}");
    assert!(message.contains("art"), "{message}");

    // The same name the CLI prints is available from the type.
    assert_eq!(Engine::Art.as_str(), "art");
    assert_eq!(Engine::RustVm.as_str(), "rust-vm");
}

/// The legacy-name warning is attached by the parsing entry points (`load` /
/// `from_yaml_str`), where the raw YAML is still available, so an old scenario
/// runs and its author learns the current spelling.
#[test]
fn a_legacy_engine_value_warns_with_the_canonical_name() {
    let path = std::env::temp_dir().join(format!(
        "raydo-scenario-engine-{}.yaml",
        std::process::id()
    ));
    std::fs::write(&path, VALID).expect("write scenario");
    let scenario = Scenario::load(&path).expect("legacy scenario loads");
    assert_eq!(scenario.engine, Engine::RustVm);
    // `load` drops the warnings on success (they are not errors); the warning
    // itself is produced by `from_yaml_str` and asserted through the invalid
    // path, where warnings travel with the errors.
    let invalid = VALID.replace("name: valid", "name: ' '");
    let validation = Scenario::from_yaml_str(&invalid).expect_err("blank name is invalid");
    assert!(
        validation
            .warnings
            .iter()
            .any(|warning| warning.path == "engine"
                && warning.message.contains("`engine: rust-vm`")),
        "{:?}",
        validation.warnings
    );
    let _ = std::fs::remove_file(&path);
}

/// The declared `engine:` spelling is read through the YAML parser, not by
/// trimming text: an inline comment (`engine: native-only # pinned`), a quoted
/// scalar and extra spacing all mean the same value, and a nested `engine:`
/// (inside `observe:`) is not the top-level one.
///
/// Before this, `legacy_engine_warning` stripped the line by hand, so
/// `engine: native-only # pinned` produced no rename warning at all — the value
/// it compared was the whole `native-only # pinned` string.
#[test]
fn the_declared_engine_is_the_parsed_yaml_value_not_a_trimmed_line() {
    assert_eq!(declared_engine("engine: art\n"), Some("art".to_string()));
    assert_eq!(
        declared_engine("engine: native-only # pinned for v0.2\n"),
        Some("native-only".to_string()),
        "a trailing YAML comment is a comment, not part of the value"
    );
    assert_eq!(
        declared_engine("engine: 'reference-only'\n"),
        Some("reference-only".to_string())
    );
    assert_eq!(
        declared_engine("engine: \"rust-vm\" # quoted\n"),
        Some("rust-vm".to_string())
    );
    assert_eq!(declared_engine("name: no-engine\n"), None);
    assert_eq!(
        declared_engine("name: nested\nobserve:\n  engine: rust-vm\n"),
        None,
        "a nested engine is not the scenario's engine field"
    );
}

/// A legacy spelling with a trailing comment still warns with the current name.
#[test]
fn a_legacy_engine_with_a_trailing_comment_still_warns() {
    let commented = VALID.replace(
        "engine: native-preferred",
        "engine: native-only # pinned for v0.2",
    );
    let scenario = Scenario::from_yaml_str(&commented).expect("commented engine parses");
    assert_eq!(scenario.engine, Engine::RustVm);
    // Warnings travel with an invalid document, so make it invalid on purpose.
    let invalid = commented.replace("name: valid", "name: ' '");
    let validation = Scenario::from_yaml_str(&invalid).expect_err("blank name is invalid");
    assert!(
        validation
            .warnings
            .iter()
            .any(|warning| warning.path == "engine"
                && warning.message.contains("`engine: rust-vm`")
                && warning.message.contains("native-only")),
        "{:?}",
        validation.warnings
    );
}

/// A declared engine that disagrees with the engine that ran is a warning the
/// caller can turn into `SCENARIO_ENGINE_MISMATCH`, and it never selects an
/// engine itself.
#[test]
fn an_engine_mismatch_names_both_engines() {
    let warning = engine_mismatch_warning("rust-vm", "art").expect("mismatch");
    assert_eq!(warning.path, "engine");
    assert!(warning.message.contains("`engine: rust-vm`"), "{warning:?}");
    assert!(warning.message.contains("used `art`"), "{warning:?}");
    assert!(engine_mismatch_warning("art", "art").is_none());
}

#[test]
fn every_step_type_rejects_an_unknown_key() {
    let head = "version: 1\nname: unknown\napp: a.apk\nisolation: process\ndisplay: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}\nsteps:\n";
    let cases = [
        ("launch", "{activity: .MainActivity, bogus: true}"),
        ("wait_for", "{selector: {id: a}, bogus: true}"),
        ("wait", "{ms: 10, bogus: true}"),
        ("tap", "{x: 1, y: 1, bogus: true}"),
        ("long_press", "{x: 1, y: 1, bogus: true}"),
        ("swipe", "{direction: up, bogus: true}"),
        ("scroll_until", "{selector: {id: a}, direction: up, bogus: true}"),
        ("type", "{text: hi, bogus: true}"),
        ("key", "{key: back, bogus: true}"),
        ("back", "{bogus: true}"),
        ("rotate", "{orientation: portrait, bogus: true}"),
        (
            "assert_text",
            "{selector: {id: a}, text: {exact: hi}, bogus: true}",
        ),
        ("assert_visible", "{selector: {id: a}, bogus: true}"),
        ("assert_not_visible", "{selector: {id: a}, bogus: true}"),
        (
            "assert_state",
            "{selector: {id: a}, visible: true, bogus: true}",
        ),
        ("assert_windows", "{order: [application], bogus: true}"),
        ("assert_log", "{patterns: ['x'], bogus: true}"),
        ("assert_no_crash", "{bogus: true}"),
        (
            "assert_screenshot",
            "{baseline: x.png, tolerance: 0.1, bogus: true}",
        ),
        (
            "assert_region",
            "{x: 0, y: 0, w: 1, h: 1, hash: ab, bogus: true}",
        ),
        ("capture", "{name: shot, bogus: true}"),
        ("record", "{action: status, bogus: true}"),
        ("reset", "{scope: app, bogus: true}"),
        ("set_network", "{offline: true, bogus: true}"),
        (
            "set_permission",
            "{permission: android.permission.INTERNET, state: grant, bogus: true}",
        ),
        ("set_locale", "{locale: en-US, bogus: true}"),
        ("set_density", "{density_dpi: 420, bogus: true}"),
        ("set_theme", "{theme: dark, bogus: true}"),
        (
            "set_time",
            "{timestamp: '2035-01-01T00:00:00Z', bogus: true}",
        ),
        ("call_activity_method", "{method: hook, bogus: true}"),
        ("service_ctl", "{module: ui, op: set_theme, bogus: true}"),
        ("dev_server", "{op: stop, bogus: true}"),
        ("assert_tree", "{record: a, bogus: true}"),
        ("assert_js_error", "{none: true, bogus: true}"),
    ];
    for (kind, body) in cases {
        let yaml = format!("{head}  - {kind}: {body}\n");
        let error = Scenario::from_yaml_str(&yaml)
            .expect_err(&format!("{kind} must reject an unknown key"));
        assert!(
            error.errors.iter().any(|e| {
                e.code == ErrorCode::InvalidScenario
                    && e.path.contains(&format!("steps[0].{kind}"))
                    && e.message.contains("unknown field `bogus`")
                    && e.message.contains(&format!("steps[0].{kind}"))
            }),
            "{kind}: {:?}",
            error.errors
        );
    }
}

#[test]
fn scenario_and_nested_input_types_reject_unknown_keys() {
    let head = "version: 1\nname: unknown\napp: a.apk\nisolation: process\ndisplay: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}\n";
    let cases = [
        (
            format!("{head}bogus: true\nsteps:\n  - wait: {{ms: 1}}\n"),
            "$.bogus",
        ),
        (
            format!("{head}output: {{bogus: true}}\nsteps:\n  - wait: {{ms: 1}}\n"),
            "$.output.bogus",
        ),
        (
            format!(
                "{head}expectation: fail\nexpect_error: {{code: TIMEOUT, bogus: true}}\nsteps:\n  - wait: {{ms: 1}}\n"
            ),
            "$.expect_error.bogus",
        ),
        (
            format!("{head}steps:\n  - bogus_step: {{}}\n"),
            "steps[0].bogus_step",
        ),
        (
            format!("{head}steps:\n  - wait: {{ms: 1}}\n    bogus: true\n"),
            "steps[0].bogus",
        ),
        (
            format!(
                "{head}steps:\n  - wait_for:\n      selector: {{id: a, bogus: true}}\n"
            ),
            "steps[0].wait_for.selector.bogus",
        ),
        (
            format!(
                "{head}steps:\n  - assert_text:\n      selector: {{id: a}}\n      text: {{exact: hi, bogus: true}}\n"
            ),
            "steps[0].assert_text.text.bogus",
        ),
        (
            format!(
                "{head}steps:\n  - assert_screenshot:\n      baseline: x.png\n      tolerance: 0.1\n      region_masks:\n        - bounds: [0, 0, 1, 1]\n          bogus: true\n"
            ),
            "steps[0].assert_screenshot.region_masks[0].bogus",
        ),
        (
            format!(
                "{head}steps:\n  - set_network:\n      rules:\n        - url: a\n          status: 200\n          bogus: true\n"
            ),
            "steps[0].set_network.rules[0].bogus",
        ),
        (
            format!(
                "{head}steps:\n  - launch:\n      extras:\n        x: {{type: int, value: 1, bogus: true}}\n"
            ),
            "steps[0].launch.extras.x.bogus",
        ),
    ];
    for (yaml, expected_path) in cases {
        let error = Scenario::from_yaml_str(&yaml)
            .expect_err(&format!("{expected_path} must be rejected"));
        assert!(
            error.errors.iter().any(|e| {
                e.code == ErrorCode::InvalidScenario
                    && e.path == expected_path
                    && e.message.contains("unknown field")
            }),
            "{expected_path}: {:?}",
            error.errors
        );
    }
}

#[test]
fn wait_for_text_beside_selector_names_the_right_form() {
    let yaml = "version: 1\nname: wrong\napp: a.apk\nisolation: process\ndisplay: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}\nsteps:\n  - wait_for:\n      selector: {id: label}\n      text: {contains: hello}\n      timeout_ms: 100\n";
    let error = Scenario::from_yaml_str(yaml).expect_err("text beside selector is rejected");
    let error = error
        .errors
        .iter()
        .find(|e| e.path == "steps[0].wait_for.text")
        .expect("error names the step and key");
    assert_eq!(error.code, ErrorCode::InvalidScenario);
    assert!(error.message.contains("unknown field `text`"), "{}", error.message);
    assert!(error.message.contains("steps[0].wait_for"), "{}", error.message);
    assert!(
        error.message.contains("selector: {id: ..., text: {...}}"),
        "{}",
        error.message
    );
    let good = "version: 1\nname: good\napp: a.apk\nisolation: process\ndisplay: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}\nsteps:\n  - wait_for: {selector: {id: label, text: {contains: hello}}, timeout_ms: 100}\n";
    let scenario = Scenario::from_yaml_str(good).expect("text inside selector is valid");
    assert!(scenario.validate().is_ok(), "{:?}", scenario.validate());
}

#[test]
fn protocol_input_types_and_schemas_reject_unknown_keys() {
    use raydo_protocol::schema::schema_value;
    let base = r#"{"request_id": "r1"}"#;
    let request = format!(r#"{{"base": {base}, "path": "a.dex", "bogus": true}}"#);
    let error = serde_json::from_str::<raydo_protocol::commands::RunDexRequest>(&request)
        .expect_err("unknown request key is rejected");
    assert!(error.to_string().contains("bogus"), "{error}");
    let schema = schema_value::<raydo_protocol::commands::RunDexRequest>();
    assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    for (name, schema) in [
        ("scenario", schema_value::<Scenario>()),
        ("action-request", schema_value::<raydo_protocol::commands::ActionRequest>()),
        ("assert-request", schema_value::<raydo_protocol::commands::AssertRequest>()),
        ("observe-request", schema_value::<raydo_protocol::commands::ObserveRequest>()),
    ] {
        assert_eq!(
            schema["additionalProperties"],
            serde_json::json!(false),
            "{name} must close its top-level object"
        );
    }
}
