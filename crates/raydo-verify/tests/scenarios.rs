//! End-to-end scenario tests.
//!
//! These run the real checked-in scenarios against the ART reference replay
//! backend. The point is the honesty contract:
//!
//! * the 5 negative scenarios must produce `status: fail` (never a pass);
//! * the positive scenarios must run as far as the backend supports and report
//!   a truthful `unsupported` partial (the reference replay cannot react to
//!   input);
//! * a step kind that is not implemented must be `unsupported` with the exact
//!   missing capability.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use raydo_protocol::commands::VerifyRequest;
use raydo_protocol::scenario::{Expectation, Scenario};
use raydo_protocol::ui::{Bounds, UiNode};
use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, Fidelity, FrameMeta, LogLevel, Status, UiTree,
};
use raydo_verify::backend::{
    Backend, BackendError, Capabilities, InputAction, InputDelivery, LaunchOutcome, LaunchRequest,
    LogRecord, ManifestInfo, SessionObservation,
};
use raydo_verify::clock::FixedClock;
use raydo_verify::executor::{run_scenario, RunOptions};
use raydo_verify::reference::ReferenceBackend;
use raydo_verify::verify::verify_with_clock;
use raydo_verify::RunOutcome;

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scenario_path(name: &str) -> PathBuf {
    workspace().join("scenarios").join(name)
}

fn reference_dir(app: &str) -> PathBuf {
    workspace()
        .join("fixtures/reference")
        .join(app)
        .join("art-api34-x86_64")
}

fn scratch(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "raydo-verify-scenarios-{}-{n}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn run_with_reference(scenario_name: &str, app: &str, artifacts_name: &str) -> RunOutcome {
    let scenario = Scenario::load(&scenario_path(scenario_name))
        .unwrap_or_else(|validation| panic!("{scenario_name}: {validation:?}"));
    let apk = workspace().join(&scenario.app);
    let reference = reference_dir(app);
    assert!(
        reference.join("ui_initial.json").exists(),
        "reference evidence missing at {}",
        reference.display()
    );
    let artifacts = scratch(artifacts_name);
    let mut backend = ReferenceBackend::new(&reference);
    let options = RunOptions {
        apk,
        splits: Vec::new(),
        split_report: None,
        scenario_path: scenario_path(scenario_name),
        artifacts_dir: artifacts,
        required_fidelity: None,
        request_id: format!("req_test_{scenario_name}"),
        flags: vec!["--reference".to_string()],
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome =
        run_scenario(&scenario, &options, &mut backend, &clock).expect("run_scenario succeeds");
    // Clean up the scratch artifacts; the verdict is returned in-memory.
    let _ = std::fs::remove_dir_all(&options.artifacts_dir);
    outcome
}

#[test]
fn negative_scenarios_fail_and_never_pass() {
    let cases = [
        ("negative/wrong-text.yaml", "hello-views"),
        ("negative/wrong-bounds.yaml", "hello-views"),
        ("negative/missing-element.yaml", "hello-views"),
        ("negative/wrong-lifecycle-order.yaml", "hello-views"),
        ("negative/missing-jni-line.yaml", "hello-jni"),
    ];
    for (scenario_name, app) in cases {
        let outcome = run_with_reference(scenario_name, app, "negative");
        assert_eq!(
            outcome.verdict.verdict,
            Status::Fail,
            "{scenario_name} should fail, got {:?} (failure {:?})",
            outcome.verdict.verdict,
            outcome.verdict.failure
        );
        assert!(
            !outcome.verdict.verdict.is_pass(),
            "{scenario_name} must never pass"
        );
        assert!(
            outcome.verdict.failure.is_some(),
            "{scenario_name} must carry a failure"
        );
        let scenario = Scenario::load(&scenario_path(scenario_name)).unwrap();
        assert_eq!(scenario.expectation, Expectation::Fail);
    }
}

/// SCENHYG: `scenarios/hello-views.yaml` now declares `non_pass` (it pins the
/// Back-settle TIMEOUT it really produces on ART), so a *positive* partial has to
/// come from an inline scenario with `expectation: pass`: the reference backend
/// cannot react to input, so the tap is the unsupported step and every step
/// before it is a real pass.
fn run_positive_yaml_with_reference(yaml: &str, app: &str, artifacts_name: &str) -> RunOutcome {
    let scenario = Scenario::from_yaml_str(yaml).expect("valid inline scenario");
    let apk = workspace().join(&scenario.app);
    let reference = reference_dir(app);
    assert!(
        reference.join("ui_initial.json").exists(),
        "reference evidence missing at {}",
        reference.display()
    );
    let artifacts = scratch(artifacts_name);
    let mut backend = ReferenceBackend::new(&reference);
    let options = RunOptions {
        apk,
        splits: Vec::new(),
        split_report: None,
        scenario_path: scenario_path("hello-views.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: None,
        request_id: "req_test_positive_views".to_string(),
        flags: vec!["--reference".to_string()],
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome =
        run_scenario(&scenario, &options, &mut backend, &clock).expect("run_scenario succeeds");
    let _ = std::fs::remove_dir_all(&options.artifacts_dir);
    outcome
}

#[test]
fn positive_hello_views_is_a_truthful_partial() {
    let yaml = r#"
version: 1
name: positive-hello-views-partial
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - wait_for: {selector: {id: result}, timeout_ms: 5000}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 0"}}
  - tap: {selector: {id: btn}}
"#;
    let outcome = run_positive_yaml_with_reference(yaml, "hello-views", "positive-views");
    assert_eq!(outcome.verdict.verdict, Status::Unsupported);
    assert!(!outcome.verdict.verdict.is_pass());
    // Everything executed before the first input step passed.
    let (executed, unsupported) = (outcome.verdict.steps.len(), 1);
    // SCENHYG: the inline scenario above is the minimal prefix (launch,
    // wait_for, assert_text → the tap); the rule is that *every* executed step
    // before the unsupported input passed.
    assert!(executed >= 3, "expected a prefix of steps, got {executed}");
    assert_eq!(outcome.verdict.steps[executed - 1].step, "tap");
    assert_eq!(
        outcome.verdict.steps[executed - 1].status,
        Status::Unsupported
    );
    assert_eq!(unsupported, 1);
    for step in &outcome.verdict.steps[..executed - 1] {
        assert_eq!(step.status, Status::Pass, "step {} should pass", step.step);
    }
    let failure = outcome.verdict.failure.as_ref().unwrap();
    let details = failure.error.details.as_ref().unwrap();
    assert_eq!(details["capability"], "input");
}

#[test]
fn positive_hello_jni_is_a_truthful_partial() {
    let outcome = run_with_reference("hello-jni.yaml", "hello-jni", "positive-jni");
    assert_eq!(outcome.verdict.verdict, Status::Unsupported);
    let last = outcome.verdict.steps.last().unwrap();
    assert_eq!(last.step, "capture");
    assert_eq!(last.status, Status::Unsupported);
    assert_eq!(
        outcome
            .verdict
            .failure
            .as_ref()
            .unwrap()
            .error
            .details
            .as_ref()
            .unwrap()["capability"],
        "screenshot"
    );
}

#[test]
fn unimplemented_step_kind_is_unsupported_with_the_missing_capability() {
    let outcome = run_with_reference("negative/wrong-text.yaml", "hello-views", "unknown-step");
    // Sanity: this scenario fails, not unsupported.
    assert_eq!(outcome.verdict.verdict, Status::Fail);

    // Now a scenario whose first step needs the environment capability.
    let yaml = r#"
version: 1
name: environment-only
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: non_pass
expectation_reason: "test fixture: the slice backend below produces the non-pass under test"
steps:
  - set_locale: {locale: en-US}
"#;
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    let artifacts = scratch("environment-only");
    let mut backend = ReferenceBackend::new(reference_dir("hello-views"));
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/hello-views.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: None,
        request_id: "req_unknown_step".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome = run_scenario(&scenario, &options, &mut backend, &clock).unwrap();
    assert_eq!(outcome.verdict.verdict, Status::Unsupported);
    let step = &outcome.verdict.steps[0];
    assert_eq!(step.step, "set_locale");
    assert_eq!(step.status, Status::Unsupported);
    assert_eq!(
        step.error.as_ref().unwrap().details.as_ref().unwrap()["capability"],
        "environment"
    );
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// A minimal backend that only implements `launch`. It proves the trait is the
/// plug-in seam for M2/M3 capabilities without a scenario-schema change.
struct LaunchOnlyBackend {
    manifest: Option<ManifestInfo>,
}

impl Backend for LaunchOnlyBackend {
    fn id(&self) -> &'static str {
        "launch-only-mock"
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }

    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: true,
            ..Capabilities::default()
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let info = raydo_verify::manifest::load_manifest(apk)?;
        self.manifest = Some(info.clone());
        Ok(info)
    }

    fn launch(&mut self, _request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        Ok(LaunchOutcome {
            session_id: "s_mock".to_string(),
            package: self
                .manifest
                .as_ref()
                .map(|m| m.package.clone())
                .unwrap_or_default(),
            frame: None,
            screenshot_png: None,
            crashed: None,
            detail: serde_json::json!({}),
        })
    }
}

#[test]
fn required_fidelity_mismatch_is_unsupported_not_a_pass() {
    let yaml = r#"
version: 1
name: launch-only
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
"#;
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    let artifacts = scratch("fidelity-mismatch");
    let mut backend = LaunchOnlyBackend { manifest: None };
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/hello-views.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: Some(Fidelity::ArtReference),
        request_id: "req_fidelity".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome = run_scenario(&scenario, &options, &mut backend, &clock).unwrap();
    assert_eq!(outcome.verdict.verdict, Status::Unsupported);
    let error = outcome.verdict.failure.as_ref().unwrap().error.clone();
    assert_eq!(error.code, raydo_protocol::ErrorCode::UnsupportedBackend);
    let details = error.details.as_ref().unwrap();
    assert_eq!(details["required_fidelity"], "art-reference");
    assert_eq!(details["achieved_fidelity"], "native-runtime");
    let _ = std::fs::remove_dir_all(&artifacts);
}

#[test]
fn verify_envelope_satisfies_protocol_invariants() {
    let scenario = Scenario::load(&scenario_path("negative/wrong-text.yaml")).unwrap();
    let request = VerifyRequest {
        base: raydo_protocol::RequestBase::new("req_envelope"),
        apk: Some(workspace().join(&scenario.app).display().to_string()),
        splits: None,
        scenario: scenario_path("negative/wrong-text.yaml")
            .display()
            .to_string(),
        artifacts: scratch("envelope").display().to_string(),
        overwrite: false,
        reference: Some(reference_dir("hello-views").display().to_string()),
        required_fidelity: None,
        engine: raydo_protocol::VerifyEngine::RustVm,
        flags: vec!["--reference".to_string()],
        animations: None,
        native: false,
    };
    let mut backend = ReferenceBackend::new(reference_dir("hello-views"));
    let clock = FixedClock::new(1_794_318_674_000);
    let envelope = verify_with_clock(&request, &mut backend, &clock);
    assert_eq!(envelope.status(), Status::Fail);
    assert!(!envelope.ok());
    // Round-trip through the validating deserializer.
    let json = serde_json::to_value(&envelope).unwrap();
    let back: Envelope = serde_json::from_value(json).expect("envelope validates");
    assert_eq!(back.status(), Status::Fail);
    let _ = std::fs::remove_dir_all(&request.artifacts);
}

// ---------------------------------------------------------------------------
// The advisor frame-binding rule, exercised end-to-end against a mock
// vertical-slice backend (launch -> UI tree -> tap -> changed state in both).
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum SliceMode {
    /// Tap changes the tree and the screenshot.
    Good,
    /// Tap changes only the tree; the screenshot is stale.
    TreeOnly,
    /// Tap changes only the screenshot; the tree is stale.
    ScreenshotOnly,
    /// `capture(fresh)` returns the frame that was already completed.
    StaleCapture,
    /// `observe` returns a tree whose frame is not the observation frame.
    UnboundTree,
    /// `observe` advances the frame without a wait_for/capture.
    DriftingObserve,
    /// The frame is not meaningful.
    Placeholder,
    /// NET4: the tree text only becomes `clicks: 1` on the *second* observation —
    /// the shape of an app whose status line is filled in by a background task
    /// (measured: `net-check`'s `HTTP 200`).
    LateText,
}

struct SliceBackend {
    mode: SliceMode,
    manifest: Option<ManifestInfo>,
    frame_seq: u64,
    tree_version: i32,
    shot_version: u8,
    screenshot_initial: Vec<u8>,
    screenshot_after: Vec<u8>,
    /// SE1: the strict settle's measured pixel fact. `None` = the backend
    /// reports no settle record at all (what a non-pixel backend does today).
    settle_pixels: Option<bool>,
    /// `observe()` calls so far (`SliceMode::LateText`).
    observations: u32,
}

impl SliceBackend {
    fn new(mode: SliceMode, initial: Vec<u8>, after: Vec<u8>) -> Self {
        SliceBackend {
            mode,
            manifest: None,
            frame_seq: 0,
            tree_version: 0,
            shot_version: 0,
            screenshot_initial: initial,
            screenshot_after: after,
            settle_pixels: None,
            observations: 0,
        }
    }

    /// SE1: report `settle.pixels_changed` on every input reply.
    fn with_settle_pixels(mut self, pixels_changed: bool) -> Self {
        self.settle_pixels = Some(pixels_changed);
        self
    }

    fn meaningful(&self) -> bool {
        self.mode != SliceMode::Placeholder
    }

    fn screenshot(&self) -> &[u8] {
        if self.shot_version == 0 {
            &self.screenshot_initial
        } else {
            &self.screenshot_after
        }
    }

    fn current(&self) -> SessionObservation {
        let tree_version = if self.mode == SliceMode::LateText && self.observations > 1 {
            1
        } else {
            self.tree_version
        };
        slice_observation(
            self.frame_seq,
            tree_version,
            self.screenshot(),
            self.meaningful(),
        )
    }
}

fn slice_observation(
    frame_seq: u64,
    tree_version: i32,
    screenshot: &[u8],
    meaningful: bool,
) -> SessionObservation {
    let frame = FrameMeta::new(
        frame_seq,
        "2026-11-10T13:51:14.000Z",
        format!("req:{frame_seq}"),
        1080,
        2400,
        420,
        format!("tree-clicks-{tree_version}"),
        meaningful,
    );
    let node = UiNode::new(
        "n1",
        "android.widget.TextView",
        Bounds::new(42, 612, 175, 663),
    )
    .with_resource_id("dev.acos.fixtures.helloviews:id/result")
    .with_text(format!("clicks: {tree_version}"));
    let tree = UiTree::new(frame.clone(), "dev.acos.fixtures.helloviews", vec![node]);
    SessionObservation {
        session_id: "s_slice".to_string(),
        package: "dev.acos.fixtures.helloviews".to_string(),
        frame,
        tree,
        screenshot_png: Some(screenshot.to_vec()),
        crashed: None,
        input: None,
        settle: None,
    }
}

impl Backend for SliceBackend {
    fn id(&self) -> &'static str {
        "vertical-slice-mock"
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }

    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: true,
            ui_tree: true,
            screenshot: true,
            input: true,
            ..Capabilities::default()
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let info = raydo_verify::manifest::load_manifest(apk)?;
        self.manifest = Some(info.clone());
        Ok(info)
    }

    fn launch(&mut self, _request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        self.frame_seq = 1;
        self.tree_version = 0;
        self.shot_version = 0;
        let observation = self.current();
        Ok(LaunchOutcome {
            session_id: "s_slice".to_string(),
            package: "dev.acos.fixtures.helloviews".to_string(),
            frame: Some(observation.frame.clone()),
            screenshot_png: observation.screenshot_png.clone(),
            crashed: None,
            detail: serde_json::json!({"backend": "vertical-slice-mock"}),
        })
    }

    fn observe(&mut self) -> Result<SessionObservation, BackendError> {
        self.observations += 1;
        if self.mode == SliceMode::DriftingObserve {
            self.frame_seq += 1;
        }
        let mut observation = self.current();
        if self.mode == SliceMode::UnboundTree {
            observation.tree.frame = FrameMeta::new(
                self.frame_seq + 1,
                "2026-11-10T13:51:14.000Z",
                "req:unbound",
                1080,
                2400,
                420,
                observation.frame.content_hash.clone(),
                true,
            );
        }
        Ok(observation)
    }

    fn input(&mut self, action: &InputAction) -> Result<SessionObservation, BackendError> {
        if matches!(action, InputAction::Tap { .. }) {
            self.frame_seq += 1;
            match self.mode {
                SliceMode::TreeOnly => self.tree_version = 1,
                SliceMode::ScreenshotOnly => self.shot_version = 1,
                _ => {
                    self.tree_version = 1;
                    self.shot_version = 1;
                }
            }
        }
        let mut observation = self.current();
        if let Some(pixels_changed) = self.settle_pixels {
            observation.input = Some(InputDelivery {
                delivered: true,
                visual_change: pixels_changed,
                handled: None,
                published: 0,
                acks: Vec::new(),
                no_focused_editor: false,
                window_removed: false,
                target: None,
                settle: Some(serde_json::json!({
                    "mode": "strict",
                    "settled": true,
                    "bound": "strict-event",
                    "strict_rule": "event",
                    "pixels_changed": pixels_changed,
                })),
            });
        }
        Ok(observation)
    }

    fn capture(&mut self) -> Result<SessionObservation, BackendError> {
        if self.mode != SliceMode::StaleCapture {
            self.frame_seq += 1;
        }
        Ok(self.current())
    }
}

fn run_slice(yaml: &str, mode: SliceMode, initial: Vec<u8>, after: Vec<u8>) -> RunOutcome {
    run_slice_with_settle(yaml, mode, initial, after, None)
}

fn run_slice_with_settle(
    yaml: &str,
    mode: SliceMode,
    initial: Vec<u8>,
    after: Vec<u8>,
    settle_pixels: Option<bool>,
) -> RunOutcome {
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    let artifacts = scratch("advisor-rule");
    let mut backend = SliceBackend::new(mode, initial, after);
    backend.settle_pixels = settle_pixels;
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/hello-views.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: None,
        request_id: "req_advisor_rule".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome = run_scenario(&scenario, &options, &mut backend, &clock).expect("run");
    let _ = std::fs::remove_dir_all(&artifacts);
    outcome
}

/// Like [`run_slice`], but keeps the artifacts directory so a test can read the
/// files a verdict declares.
fn run_slice_keep(
    yaml: &str,
    mode: SliceMode,
    initial: Vec<u8>,
    after: Vec<u8>,
) -> (RunOutcome, PathBuf) {
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    let artifacts = scratch("slice-keep");
    let mut backend = SliceBackend::new(mode, initial, after);
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/hello-views.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: None,
        request_id: "req_slice_keep".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome = run_scenario(&scenario, &options, &mut backend, &clock).expect("run");
    (outcome, artifacts)
}

#[test]
fn capture_name_is_persisted_in_the_step_file_name_and_verdict_map() {
    let yaml = r#"
version: 1
name: capture-named
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - capture: {name: "meanings collapsed", format: png, fresh: true}
"#;
    let (outcome, artifacts) = run_slice_keep(
        yaml,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(outcome.verdict.verdict, Status::Pass);
    let step = outcome
        .verdict
        .steps
        .iter()
        .find(|step| step.step == "capture")
        .expect("a capture step");
    // 1. The step carries its own name.
    assert_eq!(step.name.as_deref(), Some("meanings collapsed"));
    let seq = step.frame_seq.expect("the capture bound a frame");
    // 2. The PNG exists under the sanitised name, with the frame sequence.
    let named = format!("frames/{seq}-meanings-collapsed.png");
    assert!(
        artifacts.join(&named).is_file(),
        "named capture frame missing: {}",
        artifacts.join(&named).display()
    );
    // The canonical frame the validator requires is still there, same bytes.
    let canonical = artifacts.join(format!("frames/{seq}.png"));
    assert!(canonical.is_file());
    assert_eq!(
        std::fs::read(&canonical).unwrap(),
        std::fs::read(artifacts.join(&named)).unwrap()
    );
    // 3. The verdict maps the scenario's own name to the file, and declares it
    //    as evidence.
    assert_eq!(
        outcome.verdict.captures.get("meanings collapsed"),
        Some(&named)
    );
    assert!(
        step.evidence
            .iter()
            .any(|evidence| evidence.kind == "capture" && evidence.path == named),
        "the named frame is declared evidence"
    );
    // The same three facts survive on disk (the step JSON and verdict.json).
    let step_json: serde_json::Value = serde_json::from_slice(
        &std::fs::read(artifacts.join("steps/01-capture.json")).expect("step JSON on disk"),
    )
    .unwrap();
    assert_eq!(step_json["name"], "meanings collapsed");
    let verdict_json: serde_json::Value = serde_json::from_slice(
        &std::fs::read(artifacts.join("verdict.json")).expect("verdict.json on disk"),
    )
    .unwrap();
    assert_eq!(verdict_json["captures"]["meanings collapsed"], named);
    assert_eq!(
        verdict_json["status"], "pass",
        "status mirrors the envelope"
    );
    assert_eq!(verdict_json["verdict"], "pass");
    // 0 dangling references: the run's own validator accepts the directory.
    let validation = raydo_protocol::artifacts::validate_artifacts_dir(&artifacts);
    assert!(validation.ok, "{:?}", validation.issues);
    let _ = std::fs::remove_dir_all(&artifacts);
}

const TAP_SCENARIO: &str = r#"
version: 1
name: tap-both
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 0"}}
  - tap: {selector: {id: btn}}
"#;

/// NET4: `assert_text`'s `timeout_ms` is a real, event-driven wait.
///
/// The schema documents it ("the runtime waits for a matching frame/tree, never
/// for a fixed sleep") and `scenarios/net-check.yaml` relies on it for a status
/// line a background fetch fills in — but the executor evaluated a single
/// observation and returned, so that step failed whenever the first sample was
/// still `pending` (measured: 1 run in 18, `net-check` on the relay arm).
///
/// Before this change both halves of this test failed: the first scenario failed
/// on its first sample (the text was not there yet), and the second one — with no
/// timeout — failed too, because there was no second sample at all.
#[test]
fn an_assertion_timeout_waits_for_the_tree_and_a_bare_assertion_does_not() {
    let waiting = r#"
version: 1
name: late-text-with-timeout
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - assert_text:
      selector: {id: result}
      text: {exact: "clicks: 1"}
      timeout_ms: 5000
"#;
    let outcome = run_slice(
        waiting,
        SliceMode::LateText,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "a scenario that asks for 5 s must sample again instead of failing on the first tree: {:?}",
        outcome.verdict.failure
    );
    let assert_step = outcome
        .verdict
        .steps
        .iter()
        .find(|step| step.step == "assert_text")
        .expect("assert step");
    assert_eq!(assert_step.status, Status::Pass);

    // No `timeout_ms`: unchanged behaviour, one sample, an honest failure.
    let one_shot = waiting.replace("      timeout_ms: 5000\n", "");
    let outcome = run_slice(
        &one_shot,
        SliceMode::LateText,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Fail,
        "no timeout = no wait"
    );
    let failure = outcome.verdict.failure.as_ref().expect("a failure");
    assert_eq!(
        failure.error.code,
        raydo_protocol::ErrorCode::AssertionFailed
    );
}

fn tap_step(outcome: &RunOutcome) -> &raydo_protocol::verdict::StepResult {
    outcome
        .verdict
        .steps
        .iter()
        .find(|step| step.step == "tap")
        .expect("tap step")
}

#[test]
fn tap_changes_state_in_both_tree_and_screenshot() {
    let outcome = run_slice(
        TAP_SCENARIO,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
    assert!(
        outcome.artifact_validation.ok,
        "a claimed pass must pass artifact validation: {:?}",
        outcome.artifact_validation.issues
    );
    let tap = tap_step(&outcome);
    assert_eq!(tap.status, Status::Pass);
    assert!(
        tap.assertions
            .iter()
            .any(|a| a.kind == "state_change" && a.passed),
        "tap must record a passing state_change assertion"
    );
}

#[test]
fn tap_that_changes_only_the_tree_fails() {
    let outcome = run_slice(
        TAP_SCENARIO,
        SliceMode::TreeOnly,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    let tap = tap_step(&outcome);
    assert_eq!(tap.status, Status::Fail);
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(
        failure.error.code,
        raydo_protocol::ErrorCode::AssertionFailed
    );
    assert!(failure.error.message.contains("both") || failure.error.message.contains("screenshot"));
}

#[test]
fn tap_that_changes_only_the_screenshot_fails() {
    let outcome = run_slice(
        TAP_SCENARIO,
        SliceMode::ScreenshotOnly,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    assert_eq!(tap_step(&outcome).status, Status::Fail);
}

#[test]
fn fresh_capture_requires_a_new_completed_frame() {
    let yaml = r#"
version: 1
name: capture-fresh
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: non_pass
expectation_reason: "test fixture: the slice backend below produces the non-pass under test"
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - capture: {name: shot, format: png, fresh: true}
"#;
    let outcome = run_slice(
        yaml,
        SliceMode::StaleCapture,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert!(!outcome.verdict.verdict.is_pass());
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(failure.error.code, raydo_protocol::ErrorCode::NoFreshFrame);
}

#[test]
fn unbound_tree_and_frame_is_a_backend_error_never_a_pass() {
    let yaml = r#"
version: 1
name: unbound
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: non_pass
expectation_reason: "test fixture: the slice backend below produces the non-pass under test"
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 0"}}
"#;
    let outcome = run_slice(
        yaml,
        SliceMode::UnboundTree,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert!(!outcome.verdict.verdict.is_pass());
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(failure.error.code, raydo_protocol::ErrorCode::Internal);
}

#[test]
fn pure_assertion_drifting_frame_is_not_bound_to_the_completed_frame() {
    let yaml = r#"
version: 1
name: drifting
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: non_pass
expectation_reason: "test fixture: the slice backend below produces the non-pass under test"
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - wait_for: {selector: {id: result}, timeout_ms: 1000}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 0"}}
"#;
    let outcome = run_slice(
        yaml,
        SliceMode::DriftingObserve,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert!(!outcome.verdict.verdict.is_pass());
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(
        failure.error.code,
        raydo_protocol::ErrorCode::AssertionFailed
    );
    assert!(failure.error.message.contains("frame"));
}

#[test]
fn placeholder_frame_never_satisfies_an_assertion() {
    let yaml = r#"
version: 1
name: placeholder
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: non_pass
expectation_reason: "test fixture: the slice backend below produces the non-pass under test"
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 0"}}
"#;
    let outcome = run_slice(
        yaml,
        SliceMode::Placeholder,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert!(!outcome.verdict.verdict.is_pass());
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(failure.error.code, raydo_protocol::ErrorCode::NoFreshFrame);
}

fn screenshot_scenario(baseline: &Path) -> String {
    format!(
        r#"
version: 1
name: screenshot-bound
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
expectation: pass
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
  - assert_screenshot:
      baseline: "{}"
      tolerance: 0.0
"#,
        baseline.display()
    )
}

fn read_reference_png(name: &str) -> Vec<u8> {
    std::fs::read(reference_dir("hello-views").join(name)).expect("reference png")
}

#[test]
fn screenshot_assertion_uses_the_same_completed_frame() {
    let baseline = reference_dir("hello-views").join("screenshot_initial.png");
    let bytes = read_reference_png("screenshot_initial.png");
    let outcome = run_slice(
        &screenshot_scenario(&baseline),
        SliceMode::Good,
        bytes.clone(),
        bytes,
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
    assert!(
        outcome.artifact_validation.ok,
        "a claimed pass must pass artifact validation: {:?}",
        outcome.artifact_validation.issues
    );
    assert_eq!(
        outcome.verdict.steps.last().unwrap().step,
        "assert_screenshot"
    );
    assert_eq!(outcome.verdict.steps.last().unwrap().status, Status::Pass);
}

#[test]
fn screenshot_assertion_fails_beyond_tolerance() {
    let baseline = reference_dir("hello-views").join("screenshot_initial.png");
    let actual = read_reference_png("screenshot_after_click1.png");
    let outcome = run_slice(
        &screenshot_scenario(&baseline),
        SliceMode::Good,
        actual.clone(),
        actual,
    );
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    assert_eq!(
        outcome.verdict.steps.last().unwrap().step,
        "assert_screenshot"
    );
    assert_eq!(outcome.verdict.steps.last().unwrap().status, Status::Fail);
}

// ---------------------------------------------------------------------------
// wait_for must poll a fresh tree until the condition holds or the deadline
// passes. These two tests are the teeth: a never-true condition fails with a
// structured TIMEOUT (and really consumes its timeout), while a condition that
// becomes true on a later traversal returns early instead of waiting forever.
// ---------------------------------------------------------------------------

struct WaitBackend {
    manifest: Option<ManifestInfo>,
    polls: u64,
    match_after: u64,
    /// Polls `1..=unsettled_through` fail with P12's strict-settle TIMEOUT.
    unsettled_through: u64,
}

impl WaitBackend {
    fn new(match_after: u64) -> Self {
        WaitBackend {
            manifest: None,
            polls: 0,
            match_after,
            unsettled_through: 0,
        }
    }

    fn observation(&self) -> SessionObservation {
        let matched = self.match_after > 0 && self.polls >= self.match_after;
        let id = if matched { "result" } else { "placeholder" };
        let text = if matched { "clicks: 0" } else { "waiting" };
        let frame = FrameMeta::new(
            1 + self.polls,
            "2026-11-11T00:00:00.000Z",
            format!("wait:{}", self.polls),
            1080,
            2400,
            420,
            format!("wait-hash-{}-{matched}", self.polls),
            true,
        );
        let node = UiNode::new(
            "n1",
            "android.widget.TextView",
            Bounds::new(42, 612, 175, 663),
        )
        .with_resource_id(format!("dev.acos.fixtures.helloviews:id/{id}"))
        .with_text(text);
        let tree = UiTree::new(frame.clone(), "dev.acos.fixtures.helloviews", vec![node]);
        SessionObservation {
            session_id: "s_wait".to_string(),
            package: "dev.acos.fixtures.helloviews".to_string(),
            frame,
            tree,
            screenshot_png: Some(b"waiting".to_vec()),
            crashed: None,
            input: None,
            settle: None,
        }
    }
}

impl Backend for WaitBackend {
    fn id(&self) -> &'static str {
        "wait-mock"
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }

    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: true,
            ui_tree: true,
            ..Capabilities::default()
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let info = raydo_verify::manifest::load_manifest(apk)?;
        self.manifest = Some(info.clone());
        Ok(info)
    }

    fn launch(&mut self, _request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        let observation = self.observation();
        Ok(LaunchOutcome {
            session_id: "s_wait".to_string(),
            package: "dev.acos.fixtures.helloviews".to_string(),
            frame: Some(observation.frame.clone()),
            screenshot_png: observation.screenshot_png.clone(),
            crashed: None,
            detail: serde_json::json!({"backend": "wait-mock"}),
        })
    }

    fn observe(&mut self) -> Result<SessionObservation, BackendError> {
        Ok(self.observation())
    }

    fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
        self.polls += 1;
        if self.polls <= self.unsettled_through {
            // The shape of `settle_timeout_error` (raydo-cli engine): TIMEOUT
            // with the guest's settle record in the details.
            return Err(BackendError::Protocol {
                code: raydo_protocol::ErrorCode::Timeout,
                detail: "wait_for: strict settle timed out (newer-store)".to_string(),
                hint: None,
                details: Some(serde_json::json!({
                    "settle": {"settled": false, "bound": "timeout", "reason": "newer-store"},
                    "context": "wait_for",
                })),
            });
        }
        Ok(self.observation())
    }
}

fn run_wait_for(match_after: u64, timeout_ms: u64) -> (RunOutcome, u64) {
    run_wait_for_unsettled(0, match_after, timeout_ms)
}

fn run_wait_for_unsettled(
    unsettled_through: u64,
    match_after: u64,
    timeout_ms: u64,
) -> (RunOutcome, u64) {
    let yaml = format!(
        r#"
version: 1
name: wait-for-teeth
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
expectation: pass
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
  - wait_for: {{selector: {{id: result}}, timeout_ms: {timeout_ms}}}
"#
    );
    let scenario = Scenario::from_yaml_str(&yaml).expect("valid scenario");
    let artifacts = scratch("wait-for-teeth");
    let mut backend = WaitBackend::new(match_after);
    backend.unsettled_through = unsettled_through;
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/hello-views.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: None,
        request_id: "req_wait_for_teeth".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome = run_scenario(&scenario, &options, &mut backend, &clock).expect("run");
    let polls = backend.polls;
    let _ = std::fs::remove_dir_all(&artifacts);
    (outcome, polls)
}

#[test]
fn wait_for_condition_that_never_appears_is_a_structured_timeout() {
    let started = std::time::Instant::now();
    let (outcome, polls) = run_wait_for(0, 120);
    let elapsed = started.elapsed();
    assert_eq!(outcome.verdict.verdict, Status::Timeout);
    let failure = outcome.verdict.failure.as_ref().expect("timeout failure");
    assert_eq!(failure.error.code, raydo_protocol::ErrorCode::Timeout);
    let details = failure.error.details.as_ref().expect("timeout details");
    assert_eq!(details["timeout_ms"], 120);
    assert!(
        details["elapsed_ms"].as_u64().unwrap_or(0) >= 120,
        "the wait must consume its timeout: {details}"
    );
    assert!(
        polls >= 2,
        "the live tree must be polled repeatedly, got {polls}"
    );
    assert!(
        elapsed >= std::time::Duration::from_millis(120),
        "wait_for returned in {:?}, before its timeout",
        elapsed
    );
    assert!(
        !outcome.verdict.verdict.is_pass(),
        "a timeout must never be reported as a pass"
    );
}

#[test]
fn wait_for_returns_as_soon_as_the_condition_appears() {
    let started = std::time::Instant::now();
    let (outcome, polls) = run_wait_for(2, 4000);
    let elapsed = started.elapsed();
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "condition appeared on poll {polls}: {:?}",
        outcome.verdict.failure
    );
    assert_eq!(polls, 2, "must stop at the first satisfying traversal");
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "wait_for did not return early: {:?}",
        elapsed
    );
}

/// P12 integration bug (found on RefApp, whose RN splash keeps the screen
/// changing): one poll's strict-settle timeout must not end a `wait_for` that
/// still has time left. The unsettled polls are "not yet"; the condition is
/// met only on a later, settled traversal.
#[test]
fn wait_for_keeps_polling_through_unsettled_polls() {
    let (outcome, polls) = run_wait_for_unsettled(2, 3, 4000);
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "two unsettled polls, match on poll 3: {:?}",
        outcome.verdict.failure
    );
    // REL3A §2: the match appears on poll 3, but a content-stable verdict needs
    // a second content-settled observation at least one window later, so the
    // wait confirms it on a later poll instead of passing on the first sample.
    assert!(
        polls >= 4,
        "the content verdict must be confirmed on a later settled poll, got {polls}"
    );
}

/// ...and a screen that never settles is still a TIMEOUT at the wait_for
/// deadline, carrying the settle evidence. Never a pass.
#[test]
fn wait_for_on_a_never_settling_screen_is_a_settle_timeout() {
    let started = std::time::Instant::now();
    let (outcome, polls) = run_wait_for_unsettled(u64::MAX, 1, 150);
    assert_eq!(outcome.verdict.verdict, Status::Timeout);
    assert!(!outcome.verdict.verdict.is_pass());
    assert!(
        polls >= 2,
        "must keep polling until the deadline, got {polls}"
    );
    assert!(started.elapsed() >= std::time::Duration::from_millis(150));
    let failure = outcome.verdict.failure.as_ref().expect("timeout failure");
    assert_eq!(failure.error.code, raydo_protocol::ErrorCode::Timeout);
    let details = failure.error.details.as_ref().expect("settle evidence");
    assert!(details.get("settle").is_some(), "{details}");
}

// ---------------------------------------------------------------------------
// W22: `assert_log.timeout_ms` is a real wait, and a refused log channel is a
// structured failure (never "no line matched", never a pass).
// ---------------------------------------------------------------------------

struct LogBackend {
    manifest: Option<ManifestInfo>,
    /// The `logs_since` call number at which the line appears.
    emit_at: u64,
    polls: u64,
    /// When set, every `logs_since` is refused with this code (the shape of
    /// `TrustGuard`'s untrusted-run refusal).
    refuse: Option<raydo_protocol::ErrorCode>,
}

impl LogBackend {
    fn new(emit_at: u64) -> Self {
        LogBackend {
            manifest: None,
            emit_at,
            polls: 0,
            refuse: None,
        }
    }
}

impl Backend for LogBackend {
    fn id(&self) -> &'static str {
        "log-poll-mock"
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }

    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: true,
            logs: true,
            ..Capabilities::default()
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let info = raydo_verify::manifest::load_manifest(apk)?;
        self.manifest = Some(info.clone());
        Ok(info)
    }

    fn launch(&mut self, _request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        Ok(LaunchOutcome {
            session_id: "s_log".to_string(),
            package: self
                .manifest
                .as_ref()
                .map(|m| m.package.clone())
                .unwrap_or_default(),
            frame: None,
            screenshot_png: None,
            crashed: None,
            detail: serde_json::json!({}),
        })
    }

    fn logs_since(&mut self, since: u64) -> Result<Vec<LogRecord>, BackendError> {
        self.polls += 1;
        if let Some(code) = self.refuse {
            return Err(BackendError::Failed {
                code,
                detail: "UNTRUSTED_LOG_ASSERTION: logs are guest-asserted".to_string(),
            });
        }
        if self.polls < self.emit_at || since >= 1 {
            return Ok(Vec::new());
        }
        Ok(vec![LogRecord {
            seq: 1,
            timestamp_ms: 1_794_318_674_000,
            level: LogLevel::Info,
            tag: "RaydoFixture".to_string(),
            message: "onResume".to_string(),
        }])
    }
}

fn log_scenario(timeout_ms: u64) -> (Scenario, PathBuf) {
    let yaml = format!(
        r#"
version: 1
name: log-poll
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
expectation: pass
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
  - assert_log:
      tag: RaydoFixture
      patterns: ['^onResume$']
      timeout_ms: {timeout_ms}
"#
    );
    let scenario = Scenario::from_yaml_str(&yaml).expect("valid scenario");
    (scenario, scratch("log-poll"))
}

fn run_log_scenario(
    scenario: &Scenario,
    artifacts: &Path,
    backend: &mut dyn Backend,
) -> RunOutcome {
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/v2-art-counter.yaml"),
        artifacts_dir: artifacts.to_path_buf(),
        required_fidelity: None,
        request_id: "req_log_poll".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    run_scenario(scenario, &options, backend, &clock).expect("run_scenario succeeds")
}

#[test]
fn assert_log_polls_until_the_line_appears_or_the_deadline_passes() {
    // The line appears on the third fetch: the first is the normal per-step
    // flush, the second the first wait poll. A single-shot implementation would
    // fail this.
    let (scenario, artifacts) = log_scenario(2000);
    let mut backend = LogBackend::new(3);
    let outcome = run_log_scenario(&scenario, &artifacts, &mut backend);
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
    assert_eq!(outcome.verdict.steps[1].step, "assert_log");
    assert_eq!(outcome.verdict.steps[1].status, Status::Pass);
    assert!(
        backend.polls >= 3,
        "assert_log must poll the log stream, got {} fetches",
        backend.polls
    );
    let _ = std::fs::remove_dir_all(&artifacts);

    // Negative: a line that never appears is an assertion failure at the
    // deadline, never a pass and never a hang.
    let (scenario, artifacts) = log_scenario(50);
    let mut backend = LogBackend::new(u64::MAX);
    let outcome = run_log_scenario(&scenario, &artifacts, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    assert!(!outcome.verdict.verdict.is_pass());
    assert_eq!(
        outcome.verdict.failure.as_ref().map(|failure| failure.code),
        Some(raydo_protocol::ErrorCode::AssertionFailed)
    );
    assert!(backend.polls >= 2, "the wait must poll at least twice");
    let _ = std::fs::remove_dir_all(&artifacts);
}

#[test]
fn assert_log_wait_judges_the_same_scope_as_the_assertion() {
    // An `assert_log` with `since_previous_step: false` and a `timeout_ms`
    // judges the whole stream outside the wait, so the wait must judge the same
    // slice. Before this fix the wait used the per-step window, so a line that
    // was already present (here: emitted during launch) never satisfied the
    // wait: the step polled for its whole deadline and only then passed on the
    // full-stream evaluation. On the ART engine that showed up as a 4.07 s step
    // for a line the host already held (LOOPERWAKE), which reads exactly like
    // "the effect arrived late".
    let (scenario, artifacts) = log_scenario(2000);
    let mut backend = LogBackend::new(1);
    let started = std::time::Instant::now();
    let outcome = run_log_scenario(&scenario, &artifacts, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    assert_eq!(outcome.verdict.steps[1].step, "assert_log");
    assert!(
        backend.polls <= 5,
        "the wait must see an already-present line on its first poll, got {} fetches",
        backend.polls
    );
    assert!(
        started.elapsed() < std::time::Duration::from_millis(1500),
        "the step burned its whole deadline on a line that was already present: {:?}",
        started.elapsed()
    );
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// A backend whose log stream is a script: call *n* of `logs_since` returns
/// `script[n]`. Used to place lines at exact step boundaries.
struct ScriptedLogs {
    manifest: Option<ManifestInfo>,
    script: Vec<Vec<(&'static str, &'static str)>>,
    calls: usize,
    next_seq: u64,
}

impl ScriptedLogs {
    fn new(script: Vec<Vec<(&'static str, &'static str)>>) -> Self {
        ScriptedLogs {
            manifest: None,
            script,
            calls: 0,
            next_seq: 1,
        }
    }
}

impl Backend for ScriptedLogs {
    fn id(&self) -> &'static str {
        "scripted-logs"
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }

    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: true,
            logs: true,
            ..Capabilities::default()
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let info = raydo_verify::manifest::load_manifest(apk)?;
        self.manifest = Some(info.clone());
        Ok(info)
    }

    fn launch(&mut self, _request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        Ok(LaunchOutcome {
            session_id: "s_scripted".to_string(),
            package: self
                .manifest
                .as_ref()
                .map(|m| m.package.clone())
                .unwrap_or_default(),
            frame: None,
            screenshot_png: None,
            crashed: None,
            detail: serde_json::json!({}),
        })
    }

    fn logs_since(&mut self, _since: u64) -> Result<Vec<LogRecord>, BackendError> {
        let batch = self.script.get(self.calls).cloned().unwrap_or_default();
        self.calls += 1;
        Ok(batch
            .into_iter()
            .map(|(tag, message)| {
                let seq = self.next_seq;
                self.next_seq += 1;
                LogRecord {
                    seq,
                    timestamp_ms: 1_794_318_674_000,
                    level: LogLevel::Info,
                    tag: tag.to_string(),
                    message: message.to_string(),
                }
            })
            .collect())
    }
}

/// MERGEFIX: the ordered-`assert_log` cursor rule, pinned end to end.
///
/// One rule, `executor::log_scope_start`: by default (`since_previous_step:
/// false`) an assertion judges the whole stream — one snapshot, so an ordered
/// assertion advances one monotonic cursor over it — and with
/// `since_previous_step: true` the slice starts where the stream stood when the
/// **previous step** began. So
///   * a line the previous step produced is visible to this step (the effect of
///     an action is judged by the assertion that follows it),
///   * with `since_previous_step: true`, a line from *before* that boundary is
///     not visible: a later step cannot re-match history it did not opt into,
///   * the default (`false`) reads one snapshot for the whole scenario, so an
///     ordered assertion never depends on where a step boundary fell,
///   * the wait judges exactly the same slice as the assertion that follows it.
///
/// The brief's failure mode (a11y-probe step 14) was the boundary being decided
/// in two places / reset per step, which let a later ordered assertion match a
/// line that the previous assertion had already consumed.
#[test]
fn the_ordered_log_cursor_starts_at_the_previous_steps_boundary() {
    let yaml = r#"
version: 1
name: ordered-log-scope
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - assert_log:
      tag: RaydoFixture
      ordered: true
      since_previous_step: true
      timeout_ms: 2000
      patterns: ['^first$', '^second$']
  - assert_log:
      tag: RaydoFixture
      ordered: true
      since_previous_step: true
      patterns: ['^second$']
  - assert_log:
      tag: RaydoFixture
      since_previous_step: false
      patterns: ['^boot$', '^first$', '^second$']
"#;
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    // Call 1 is the launch step's flush, call 2 the first assert's flush, call 3
    // its first wait poll: the lines land inside step 1's window.
    let mut backend = ScriptedLogs::new(vec![
        vec![("RaydoFixture", "boot")],
        vec![],
        vec![("RaydoFixture", "first"), ("RaydoFixture", "second")],
    ]);
    let (outcome, artifacts) = run_ordered(&scenario, &mut backend);
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
    assert_eq!(outcome.verdict.steps[2].step, "assert_log");
    assert_eq!(outcome.verdict.steps[2].status, Status::Pass);
    assert_eq!(outcome.verdict.steps[3].status, Status::Pass);
    let _ = std::fs::remove_dir_all(&artifacts);

    // Negative: `boot` was produced before the previous step began, so an
    // ordered assertion that starts with it must fail — the cursor never
    // rewinds into history on its own.
    let yaml = r#"
version: 1
name: ordered-log-no-rewind
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - assert_log:
      tag: RaydoFixture
      ordered: true
      timeout_ms: 2000
      patterns: ['^first$']
  - assert_log:
      tag: RaydoFixture
      ordered: true
      since_previous_step: true
      patterns: ['^boot$', '^second$']
"#;
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    let mut backend = ScriptedLogs::new(vec![
        vec![("RaydoFixture", "boot")],
        vec![],
        vec![("RaydoFixture", "first"), ("RaydoFixture", "second")],
    ]);
    let (outcome, artifacts) = run_ordered(&scenario, &mut backend);
    assert_eq!(outcome.verdict.steps[2].step, "assert_log");
    assert_eq!(
        outcome.verdict.steps[2].status,
        Status::Fail,
        "a line from before the previous step's boundary must not satisfy a later ordered assertion"
    );
    let _ = std::fs::remove_dir_all(&artifacts);
}

fn run_ordered(scenario: &Scenario, backend: &mut dyn Backend) -> (RunOutcome, PathBuf) {
    let artifacts = scratch("ordered-log");
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/v2-art-counter.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: None,
        request_id: "req_ordered_log".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let outcome = run_scenario(scenario, &options, backend, &clock).expect("run_scenario succeeds");
    (outcome, artifacts)
}

#[test]
fn a_refused_log_channel_fails_closed_with_the_backend_code() {
    // This is the untrusted-run shape: the backend refuses guest-asserted logs.
    // The step must carry INSUFFICIENT_HOST_EVIDENCE, not a generic "no line".
    let (scenario, artifacts) = log_scenario(1);
    let mut backend = LogBackend::new(1);
    backend.refuse = Some(raydo_protocol::ErrorCode::InsufficientHostEvidence);
    let outcome = run_log_scenario(&scenario, &artifacts, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    let failure = outcome
        .verdict
        .failure
        .as_ref()
        .expect("a structured failure");
    assert_eq!(
        failure.code,
        raydo_protocol::ErrorCode::InsufficientHostEvidence
    );
    assert!(failure.error.message.contains("UNTRUSTED_LOG_ASSERTION"));
    let _ = std::fs::remove_dir_all(&artifacts);
}

const FAST_TAP_ASSERT: &str = r#"
version: 1
name: fast-tap-assert
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - tap: {selector: {id: btn}, settle: fast}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 1"}}
"#;

#[test]
fn assertion_on_a_fast_input_frame_fails_closed() {
    // GR3/G3a: `settle: fast` is navigation only. An assertion bound to that
    // frame must fail, even when the frame would satisfy it.
    let outcome = run_slice(
        FAST_TAP_ASSERT,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Fail,
        "{:?}",
        outcome.verdict.failure
    );
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(
        failure.error.code,
        raydo_protocol::ErrorCode::AssertionFailed
    );
    assert!(
        failure.error.message.contains("settle: fast"),
        "{}",
        failure.error.message
    );
}

#[test]
fn a_strict_wait_for_after_a_fast_input_rebinds_the_frame() {
    let yaml = FAST_TAP_ASSERT.replace(
        "  - assert_text:",
        "  - wait_for: {selector: {id: result}, timeout_ms: 1000}\n  - assert_text:",
    );
    let outcome = run_slice(
        &yaml,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
}

// ---------------------------------------------------------------------------
// SE1: the opt-in per-step `expect_change` rule (ADR-0026 decision 2, GR4 G4c).
//
// P12 keeps the strict rule: an action that drew but changed no pixel settles
// and passes, and its reply reports `pixels_changed:false`. `expect_change: true`
// is the per-step opt-in that turns that measured fact into a failure.
// ---------------------------------------------------------------------------

const EXPECT_CHANGE_TAP: &str = r#"
version: 1
name: expect-change-tap
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
expectation: pass
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 0"}}
  - tap: {selector: {id: btn}, expect_change: true}
  - assert_text: {selector: {id: result}, text: {exact: "clicks: 1"}}
"#;

/// A changed settled frame satisfies `expect_change`, and the step still carries
/// the P12 pixel fact as evidence.
#[test]
fn expect_change_passes_when_the_settled_frame_changed() {
    let outcome = run_slice_with_settle(
        EXPECT_CHANGE_TAP,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
        Some(true),
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
    let tap = tap_step(&outcome);
    assert_eq!(tap.status, Status::Pass);
    let settle = tap.settle.as_ref().expect("settle evidence");
    assert_eq!(settle["pixels_changed"], serde_json::json!(true));
}

/// The G4c case: the action was delivered, the frame settled, and nothing
/// changed. `expect_change` fails the step with the measured fact and both frame
/// refs, and the verdict names the step.
#[test]
fn expect_change_fails_when_the_settled_frame_is_pixel_identical() {
    let outcome = run_slice_with_settle(
        EXPECT_CHANGE_TAP,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
        Some(false),
    );
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    let tap = tap_step(&outcome);
    assert_eq!(tap.status, Status::Fail);
    assert!(
        tap.assertions
            .iter()
            .any(|a| a.kind == "expect_change" && !a.passed),
        "the failed step must name the rule: {:?}",
        tap.assertions
    );
    let failure = outcome.verdict.failure.as_ref().expect("failure");
    assert_eq!(failure.step_index, Some(2));
    assert_eq!(
        failure.error.code,
        raydo_protocol::ErrorCode::AssertionFailed
    );
    let details = failure.error.details.as_ref().expect("details");
    assert_eq!(details["reason"], serde_json::json!("expect_change"));
    assert_eq!(details["pixels_changed"], serde_json::json!(false));
    assert_eq!(details["step_kind"], serde_json::json!("tap"));
    // Before/after frame refs: launch frame 1, the action's frame 2.
    assert_eq!(details["before"]["frame_seq"], serde_json::json!(1));
    assert_eq!(details["after"]["frame_seq"], serde_json::json!(2));
    assert_eq!(details["after"]["frame"], serde_json::json!("frames/2.png"));
    // The failing step is still evidence: its frame is a claimed artifact.
    assert_eq!(tap.frame_seq, Some(2));
}

/// Without the flag, the P12 rule is untouched: a delivered action with no
/// pixel change settles and passes, and the step states `pixels_changed:false`.
#[test]
fn a_no_change_tap_without_the_flag_keeps_the_p12_rule() {
    let yaml = EXPECT_CHANGE_TAP.replace(", expect_change: true", "");
    let outcome = run_slice_with_settle(
        &yaml,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
        Some(false),
    );
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
    let tap = tap_step(&outcome);
    assert_eq!(tap.status, Status::Pass);
    assert_eq!(
        tap.settle.as_ref().expect("settle evidence")["pixels_changed"],
        serde_json::json!(false)
    );
}

/// A backend that cannot measure the pixels must not be able to satisfy
/// `expect_change`: the step is `unsupported` (never a pass, never a fake fail).
#[test]
fn expect_change_without_a_settle_record_is_unsupported() {
    let outcome = run_slice_with_settle(
        EXPECT_CHANGE_TAP,
        SliceMode::Good,
        b"initial".to_vec(),
        b"after".to_vec(),
        None,
    );
    assert!(!outcome.verdict.verdict.is_pass());
    assert_eq!(outcome.verdict.verdict, Status::Unsupported);
    let failure = outcome.verdict.failure.as_ref().expect("failure");
    assert_eq!(
        failure.error.code,
        raydo_protocol::ErrorCode::UnsupportedAssertion
    );
    let details = failure.error.details.as_ref().expect("details");
    assert_eq!(details["reason"], serde_json::json!("expect_change"));
    assert_eq!(details["pixels_changed"], serde_json::Value::Null);
}

// ---------------------------------------------------------------------------
// PROVENANCE: a verdict names the scenario and the APK it judged.
// ---------------------------------------------------------------------------

/// The feedback entry this covers: a mistyped scenario path ran an older
/// scenario against a stale APK and returned `pass`; nothing in the verdict or
/// the reply named either input (only `repro.json` did).
#[test]
fn the_verdict_names_both_inputs_absolutely_with_their_digests() {
    let dir = scratch("provenance");
    std::fs::create_dir_all(&dir).unwrap();
    // A real APK: the verifier parses the archive for the manifest identity.
    let declared = workspace().join("fixtures/build/apps/hello-views.apk");
    let scenario_file = dir.join("s.yaml");
    std::fs::write(
        &scenario_file,
        format!(
            r#"version: 1
name: provenance
app: {}
engine: art
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
"#,
            declared.display()
        ),
    )
    .unwrap();

    // The scenario's own `app:` resolves from the scenario file, so the run has
    // one APK and no override warning.
    let request = VerifyRequest {
        base: raydo_protocol::RequestBase::new("req_provenance"),
        apk: None,
        splits: None,
        scenario: scenario_file.display().to_string(),
        artifacts: dir.join("artifacts").display().to_string(),
        overwrite: false,
        reference: Some(reference_dir("hello-views").display().to_string()),
        required_fidelity: None,
        engine: raydo_protocol::VerifyEngine::Art,
        flags: Vec::new(),
        animations: None,
        native: false,
    };
    let mut backend = ReferenceBackend::new(reference_dir("hello-views"));
    let clock = FixedClock::new(1_794_318_674_000);
    let envelope = verify_with_clock(&request, &mut backend, &clock);
    let result = envelope
        .result()
        .unwrap_or_else(|| panic!("a result: {:?}", envelope.error()));
    let provenance = &result["verdict"]["provenance"];
    let expected_scenario = std::fs::canonicalize(&scenario_file).unwrap_or(scenario_file.clone());
    let expected_apk = std::fs::canonicalize(&declared).unwrap_or(declared.clone());
    assert_eq!(
        provenance["scenario"]["path"],
        serde_json::json!(expected_scenario.display().to_string()),
        "{provenance}"
    );
    assert_eq!(
        provenance["apk"]["path"],
        serde_json::json!(expected_apk.display().to_string()),
        "{provenance}"
    );
    for file in ["scenario", "apk"] {
        let sha = provenance[file]["sha256"].as_str().unwrap_or_default();
        assert_eq!(sha.len(), 64, "{file}: {provenance}");
        assert_eq!(
            provenance[file]["sha256_12"],
            serde_json::json!(raydo_protocol::provenance::short_sha(sha)),
            "{file}"
        );
        assert_eq!(provenance[file]["sha256_12"].as_str().unwrap().len(), 12);
    }
    assert_eq!(provenance["engine"], "art");
    assert_eq!(provenance["scenario_engine"], "art");
    assert_eq!(provenance["fidelity"], "art-reference");
    assert_eq!(provenance["warnings"], serde_json::json!([]));
    // The reproducer stores absolute paths too: a replay must name the same
    // bytes, not a path relative to whatever cwd it runs in.
    let reproducer = &result["verdict"]["reproducer"];
    assert_eq!(
        reproducer["scenario_path"],
        serde_json::json!(expected_scenario.display().to_string()),
        "{reproducer}"
    );
    assert!(std::path::Path::new(reproducer["apk_path"].as_str().unwrap()).is_absolute());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `--apk` overriding a different scenario `app:` is allowed and **warned** —
/// never silent, and never a failure: the run really is about the `--apk` file.
#[test]
fn an_apk_that_overrides_the_scenario_app_is_a_structured_warning() {
    let dir = scratch("provenance-override");
    std::fs::create_dir_all(&dir).unwrap();
    let declared = workspace().join("fixtures/build/apps/counter.apk");
    let used = workspace().join("fixtures/build/apps/hello-views.apk");
    let scenario_file = dir.join("s.yaml");
    std::fs::write(
        &scenario_file,
        format!(
            r#"version: 1
name: provenance-override
app: {}
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
"#,
            declared.display()
        ),
    )
    .unwrap();

    let request = VerifyRequest {
        base: raydo_protocol::RequestBase::new("req_provenance_override"),
        apk: Some(used.display().to_string()),
        splits: None,
        scenario: scenario_file.display().to_string(),
        artifacts: dir.join("artifacts").display().to_string(),
        overwrite: false,
        reference: Some(reference_dir("hello-views").display().to_string()),
        required_fidelity: None,
        engine: raydo_protocol::VerifyEngine::RustVm,
        flags: Vec::new(),
        animations: None,
        native: false,
    };
    let mut backend = ReferenceBackend::new(reference_dir("hello-views"));
    let clock = FixedClock::new(1_794_318_674_000);
    let envelope = verify_with_clock(&request, &mut backend, &clock);
    let result = envelope
        .result()
        .unwrap_or_else(|| panic!("a result: {:?}", envelope.error()));
    let provenance = &result["verdict"]["provenance"];
    let expected_declared = std::fs::canonicalize(&declared).unwrap_or(declared.clone());
    let expected_used = std::fs::canonicalize(&used).unwrap_or(used.clone());
    assert_eq!(
        provenance["apk"]["path"],
        serde_json::json!(expected_used.display().to_string()),
        "{provenance}"
    );
    let warnings = provenance["warnings"].as_array().expect("warnings");
    assert_eq!(warnings.len(), 1, "{provenance}");
    assert_eq!(
        warnings[0]["code"],
        raydo_protocol::provenance::WARN_SCENARIO_APP_OVERRIDDEN
    );
    assert_eq!(
        warnings[0]["scenario_app"],
        serde_json::json!(expected_declared.display().to_string())
    );
    assert_eq!(
        warnings[0]["apk"],
        serde_json::json!(expected_used.display().to_string())
    );
    // A warning, not a fail: the verdict is what the steps decided.
    assert!(
        envelope.status() != Status::Pass || envelope.ok(),
        "warnings never turn a pass into a failure"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scenario whose `engine:` names one engine while the request runs another is
/// **warned**, never silently accepted and never a status change.
///
/// The scenario field records the engine the scenario was written for; the
/// request's `engine` (`--engine` / MCP `engine`) selects the engine that runs.
/// A reader of the verdict must be able to see the disagreement.
#[test]
fn a_scenario_engine_that_differs_from_the_run_is_a_structured_warning() {
    let dir = scratch("provenance-engine-mismatch");
    std::fs::create_dir_all(&dir).unwrap();
    let declared = workspace().join("fixtures/build/apps/hello-views.apk");
    let scenario_file = dir.join("s.yaml");
    std::fs::write(
        &scenario_file,
        format!(
            r#"version: 1
name: engine-mismatch
# the scenario was written for the frozen VM:
engine: rust-vm
app: {}
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
"#,
            declared.display()
        ),
    )
    .unwrap();

    let request = VerifyRequest {
        base: raydo_protocol::RequestBase::new("req_engine_mismatch"),
        apk: None,
        splits: None,
        scenario: scenario_file.display().to_string(),
        artifacts: dir.join("artifacts").display().to_string(),
        overwrite: false,
        reference: Some(reference_dir("hello-views").display().to_string()),
        required_fidelity: None,
        // The engine that runs; the scenario does not select it.
        engine: raydo_protocol::VerifyEngine::Art,
        flags: Vec::new(),
        animations: None,
        native: false,
    };
    let mut backend = ReferenceBackend::new(reference_dir("hello-views"));
    let clock = FixedClock::new(1_794_318_674_000);
    let envelope = verify_with_clock(&request, &mut backend, &clock);
    let result = envelope
        .result()
        .unwrap_or_else(|| panic!("a result: {:?}", envelope.error()));
    let provenance = &result["verdict"]["provenance"];
    let warnings = provenance["warnings"].as_array().expect("warnings");
    let mismatch = warnings
        .iter()
        .find(|warning| warning["code"] == raydo_protocol::provenance::WARN_SCENARIO_ENGINE_MISMATCH)
        .unwrap_or_else(|| panic!("SCENARIO_ENGINE_MISMATCH missing: {provenance}"));
    assert_eq!(mismatch["scenario_engine"], "rust-vm", "{mismatch}");
    assert_eq!(mismatch["engine"], "art", "{mismatch}");
    assert!(
        mismatch["message"]
            .as_str()
            .unwrap_or("")
            .contains("this run used `art`"),
        "{mismatch}"
    );
    // The engine that ran is the one the request asked for.
    assert_eq!(provenance["engine"], "art");
    assert_eq!(provenance["scenario_engine"], "rust-vm");
    // …and the summary line a text-only reader sees names the warning.
    let line = raydo_protocol::provenance::summary_line(provenance);
    assert!(
        line.contains(raydo_protocol::provenance::WARN_SCENARIO_ENGINE_MISMATCH),
        "{line}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A scenario that does **not** declare `engine:` gets no mismatch warning, even
/// when the request runs an engine other than the scenario default: nothing was
/// declared, so nothing disagrees.
#[test]
fn an_omitted_engine_is_not_a_mismatch() {
    let dir = scratch("provenance-engine-omitted");
    std::fs::create_dir_all(&dir).unwrap();
    let declared = workspace().join("fixtures/build/apps/hello-views.apk");
    let scenario_file = dir.join("s.yaml");
    std::fs::write(
        &scenario_file,
        format!(
            r#"version: 1
name: engine-omitted
app: {}
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
"#,
            declared.display()
        ),
    )
    .unwrap();
    let request = VerifyRequest {
        base: raydo_protocol::RequestBase::new("req_engine_omitted"),
        apk: None,
        splits: None,
        scenario: scenario_file.display().to_string(),
        artifacts: dir.join("artifacts").display().to_string(),
        overwrite: false,
        reference: Some(reference_dir("hello-views").display().to_string()),
        required_fidelity: None,
        engine: raydo_protocol::VerifyEngine::Art,
        flags: Vec::new(),
        animations: None,
        native: false,
    };
    let mut backend = ReferenceBackend::new(reference_dir("hello-views"));
    let clock = FixedClock::new(1_794_318_674_000);
    let envelope = verify_with_clock(&request, &mut backend, &clock);
    let result = envelope.result().expect("a result");
    let warnings = result["verdict"]["provenance"]["warnings"]
        .as_array()
        .expect("warnings");
    assert!(
        warnings.iter().all(|warning| {
            warning["code"] != raydo_protocol::provenance::WARN_SCENARIO_ENGINE_MISMATCH
        }),
        "{warnings:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A backend that rewrites one input file during the run, then answers exactly
/// like the reference backend.
///
/// It is how the `INPUT_CHANGED_DURING_RUN` wiring is tested for real: the file
/// the run hashed must be the file it read, and if something else rewrote it
/// mid-run the verdict has to say so.
struct RewritingApk {
    inner: ReferenceBackend,
    apk: PathBuf,
    rewrite: Option<Vec<u8>>,
}

impl Backend for RewritingApk {
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn protocol_backend(&self) -> ProtocolBackend {
        self.inner.protocol_backend()
    }
    fn fidelity(&self) -> Fidelity {
        self.inner.fidelity()
    }
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let manifest = self.inner.manifest(apk)?;
        if let Some(bytes) = self.rewrite.take() {
            // Same size, different bytes, newer mtime: the run is now judging a
            // file that no longer matches its own provenance digest.
            std::thread::sleep(std::time::Duration::from_millis(10));
            std::fs::write(&self.apk, bytes).expect("rewrite apk");
        }
        Ok(manifest)
    }
    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        self.inner.launch(request)
    }
    fn observe(&mut self) -> Result<SessionObservation, BackendError> {
        self.inner.observe()
    }
    fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
        self.inner.refresh()
    }
    fn logs_since(&mut self, since: u64) -> Result<Vec<LogRecord>, BackendError> {
        self.inner.logs_since(since)
    }
    fn input(&mut self, action: &InputAction) -> Result<SessionObservation, BackendError> {
        self.inner.input(action)
    }
}

#[test]
fn an_input_rewritten_during_the_run_is_a_warning_in_the_verdict() {
    let dir = scratch("input-changed");
    std::fs::create_dir_all(&dir).unwrap();
    let source = workspace().join("fixtures/build/apps/hello-views.apk");
    let apk = dir.join("app.apk");
    std::fs::copy(&source, &apk).unwrap();
    let bytes = std::fs::read(&apk).unwrap();
    let scenario_file = dir.join("s.yaml");
    std::fs::write(
        &scenario_file,
        format!(
            r#"version: 1
name: input-changed
app: app.apk
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
"#,
        ),
    )
    .unwrap();

    let request = VerifyRequest {
        base: raydo_protocol::RequestBase::new("req_input_changed"),
        apk: None,
        splits: None,
        scenario: scenario_file.display().to_string(),
        artifacts: dir.join("artifacts").display().to_string(),
        overwrite: false,
        reference: Some(reference_dir("hello-views").display().to_string()),
        required_fidelity: None,
        engine: raydo_protocol::VerifyEngine::Art,
        flags: Vec::new(),
        animations: None,
        native: false,
    };
    let backend = RewritingApk {
        inner: ReferenceBackend::new(reference_dir("hello-views")),
        apk: std::fs::canonicalize(&apk).unwrap_or(apk.clone()),
        rewrite: Some(bytes),
    };
    let mut backend = backend;
    let clock = FixedClock::new(1_794_318_674_000);
    let envelope = verify_with_clock(&request, &mut backend, &clock);
    let result = envelope.result().expect("a result");
    let provenance = &result["verdict"]["provenance"];
    let warnings = provenance["warnings"].as_array().expect("warnings");
    let changed = warnings
        .iter()
        .find(|warning| warning["code"] == raydo_protocol::provenance::WARN_INPUT_CHANGED)
        .unwrap_or_else(|| panic!("INPUT_CHANGED_DURING_RUN missing: {provenance}"));
    assert_eq!(changed["input"], "apk", "{changed}");
    assert_eq!(
        changed["sha256_12"], provenance["apk"]["sha256_12"],
        "the warning names the bytes the run hashed: {changed}"
    );
    // The status stays exactly as measured: a changed input is a fact about the
    // evidence, not a rewritten verdict. The envelope's status still matches the
    // verdict's own status.
    assert_eq!(
        envelope.status().as_str(),
        result["verdict"]["verdict"].as_str().unwrap_or("?"),
        "a warning never rewrites the measured status: {provenance}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A relative `app:` resolves against the scenario path **as written**, while
/// provenance keeps the canonical path.
///
/// The regression: a scenario file symlinked into a workspace
/// (`out/s.yaml -> ../design/actual.yaml`) with `app: app.apk` sitting next to
/// the *link* used to break, because the app was resolved from the canonicalized
/// scenario directory instead of the caller's path. Resolution uses the path the
/// caller named (as it always did); only the value written into provenance is
/// canonical.
#[cfg(unix)]
#[test]
fn a_relative_app_resolves_against_the_scenario_path_as_written() {
    let dir = scratch("relative-app");
    let real = dir.join("real");
    let work = dir.join("work");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(&work).unwrap();
    let apk = work.join("app.apk");
    std::fs::copy(
        workspace().join("fixtures/build/apps/hello-views.apk"),
        &apk,
    )
    .unwrap();
    let actual = real.join("actual.yaml");
    std::fs::write(
        &actual,
        r#"version: 1
name: relative-app
app: app.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
steps:
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
"#,
    )
    .unwrap();
    // The scenario the caller names is a symlink in a *different* directory from
    // the file it points at; `app.apk` exists only next to the link.
    let linked = work.join("s.yaml");
    std::os::unix::fs::symlink(&actual, &linked).unwrap();

    let request = VerifyRequest {
        base: raydo_protocol::RequestBase::new("req_relative_app"),
        apk: None,
        splits: None,
        scenario: linked.display().to_string(),
        artifacts: dir.join("artifacts").display().to_string(),
        overwrite: false,
        reference: Some(reference_dir("hello-views").display().to_string()),
        required_fidelity: None,
        engine: raydo_protocol::VerifyEngine::Art,
        flags: Vec::new(),
        animations: None,
        native: false,
    };
    let mut backend = ReferenceBackend::new(reference_dir("hello-views"));
    let clock = FixedClock::new(1_794_318_674_000);
    let envelope = verify_with_clock(&request, &mut backend, &clock);
    let result = envelope.result().unwrap_or_else(|| {
        panic!(
            "a relative app next to the named scenario must resolve: {:?}",
            envelope.error()
        )
    });
    let provenance = &result["verdict"]["provenance"];
    // Provenance is canonical: the real scenario file and the APK it resolved.
    assert_eq!(
        provenance["scenario"]["path"],
        serde_json::json!(std::fs::canonicalize(&actual)
            .unwrap()
            .display()
            .to_string()),
        "{provenance}"
    );
    assert_eq!(
        provenance["apk"]["path"],
        serde_json::json!(std::fs::canonicalize(&apk).unwrap().display().to_string()),
        "{provenance}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// MERGEINTEG §5: one step, one entry.
//
// A step that needed several real attempts records them in `attempts`; the
// step's own `status` is the **final** outcome. `verdict.json` and the reply's
// `result.verdict` are built from the same struct, so a passing run can never
// show a retried non-pass step in one view and a pass in the other.
// ---------------------------------------------------------------------------

struct ScrollBackend {
    manifest: Option<ManifestInfo>,
    attempts: u64,
    /// The attempt number whose settled traversal first shows the target.
    /// `None` means it never appears (the search must miss and say so).
    match_on: Option<u64>,
}

impl ScrollBackend {
    fn new(match_on: Option<u64>) -> Self {
        ScrollBackend {
            manifest: None,
            attempts: 0,
            match_on,
        }
    }

    fn observation(&self) -> SessionObservation {
        let matched = self.match_on.is_some_and(|on| self.attempts >= on);
        let frame = FrameMeta::new(
            1 + self.attempts,
            "2026-11-11T00:00:00.000Z",
            format!("scroll:{}", self.attempts),
            1080,
            2400,
            420,
            format!("scroll-hash-{}-{matched}", self.attempts),
            true,
        );
        // REL3H2: a list that is *scrolling* (not at its end) shows a different
        // row after every gesture, so a search that never matches uses all of
        // its attempts and reports `ELEMENT_NOT_FOUND`. A backend whose tree
        // never changes is a list at its end (two consumed gestures move
        // nothing -> `END_OF_LIST`), which is a different fact - and a different
        // test (see `raydo-verify`'s `backend::tests`).
        let node = UiNode::new(
            "n1",
            "android.widget.TextView",
            Bounds::new(42, 612, 175, 663),
        )
        .with_text(if matched {
            "Row 9".to_string()
        } else {
            format!("Row {}", 1 + self.attempts)
        });
        let tree = UiTree::new(frame.clone(), "dev.acos.fixtures.helloviews", vec![node]);
        SessionObservation {
            session_id: "s_scroll".to_string(),
            package: "dev.acos.fixtures.helloviews".to_string(),
            frame,
            tree,
            screenshot_png: Some(b"scroll".to_vec()),
            crashed: None,
            input: None,
            settle: None,
        }
    }
}

impl Backend for ScrollBackend {
    fn id(&self) -> &'static str {
        "scroll-mock"
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }

    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: true,
            ui_tree: true,
            input: true,
            ..Capabilities::default()
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let info = raydo_verify::manifest::load_manifest(apk)?;
        self.manifest = Some(info.clone());
        Ok(info)
    }

    fn launch(&mut self, _request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        let observation = self.observation();
        Ok(LaunchOutcome {
            session_id: "s_scroll".to_string(),
            package: "dev.acos.fixtures.helloviews".to_string(),
            frame: Some(observation.frame.clone()),
            screenshot_png: observation.screenshot_png.clone(),
            crashed: None,
            detail: serde_json::json!({"backend": "scroll-mock"}),
        })
    }

    fn observe(&mut self) -> Result<SessionObservation, BackendError> {
        Ok(self.observation())
    }

    fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
        Ok(self.observation())
    }

    /// One real gesture per attempt, exactly the default `scroll_until` contract.
    fn input(&mut self, _action: &InputAction) -> Result<SessionObservation, BackendError> {
        self.attempts += 1;
        Ok(self.observation())
    }
}

fn attempt_counter() -> &'static AtomicU64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    &COUNTER
}

fn run_scroll(match_on: Option<u64>, max_attempts: usize) -> (RunOutcome, Vec<u8>) {
    let yaml = format!(
        r#"
version: 1
name: scroll-attempts
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
expectation: pass
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
  - scroll_until:
      selector: {{text: {{exact: "Row 9"}}}}
      from: {{x: 540, y: 1800}}
      to: {{x: 540, y: 600}}
      max_attempts: {max_attempts}
"#
    );
    let scenario = Scenario::from_yaml_str(&yaml).expect("valid scenario");
    let n = attempt_counter().fetch_add(1, Ordering::Relaxed);
    let artifacts = workspace()
        .join(".cache/mergeinteg-verify-tests")
        .join(format!("scroll-{}-{n}-{max_attempts}", std::process::id()));
    let _ = std::fs::remove_dir_all(&artifacts);
    let options = RunOptions {
        apk: workspace().join("fixtures/build/apps/hello-views.apk"),
        splits: Vec::new(),
        split_report: None,
        scenario_path: workspace().join("scenarios/hello-views.yaml"),
        artifacts_dir: artifacts.clone(),
        required_fidelity: None,
        request_id: "req_scroll_attempts".to_string(),
        flags: Vec::new(),
        raydo_version: "0.1.0".to_string(),
        services: Vec::new(),
        engine: "rust-vm".to_string(),
        warnings: Vec::new(),
    };
    let clock = FixedClock::new(1_794_318_674_000);
    let mut backend = ScrollBackend::new(match_on);
    let outcome = run_scenario(&scenario, &options, &mut backend, &clock).expect("run");
    // The disk copy is the second view of the same run: read the bytes back.
    let disk = std::fs::read(artifacts.join("verdict.json")).expect("verdict.json");
    let _ = std::fs::remove_dir_all(&artifacts);
    (outcome, disk)
}

#[test]
fn a_retried_step_is_one_entry_with_its_attempts() {
    let (outcome, disk) = run_scroll(Some(2), 3);
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "found on attempt 2: {:?}",
        outcome.verdict.failure
    );
    let step = &outcome.verdict.steps[1];
    assert_eq!(step.step, "scroll_until");
    // One entry, and its status is the final outcome - not the failed attempt.
    assert_eq!(step.status, Status::Pass);
    assert!(step.error.is_none(), "a passing step carries no error");
    // The history is explicit, not hidden: attempt 1 missed, attempt 2 passed.
    assert_eq!(step.attempts.len(), 2, "{:?}", step.attempts);
    assert_eq!(step.attempts[0].attempt, 1);
    assert_eq!(step.attempts[0].status, Status::Fail);
    assert!(
        step.attempts[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("not visible")),
        "{:?}",
        step.attempts[0]
    );
    assert_eq!(step.attempts[1].attempt, 2);
    assert_eq!(step.attempts[1].status, Status::Pass);
    assert_eq!(step.attempts[1].frame_seq, step.frame_seq);

    // Both views of the run are the same document.
    let disk: serde_json::Value = serde_json::from_slice(&disk).expect("disk verdict parses");
    let inline = serde_json::to_value(&outcome.verdict).expect("verdict serializes");
    assert_eq!(disk["steps"], inline["steps"], "verdict.json vs inline steps");
    assert_eq!(disk["verdict"], inline["verdict"]);
    // And the disk copy carries the same attempt history.
    assert_eq!(disk["steps"][1]["attempts"].as_array().map(Vec::len), Some(2));
    assert_eq!(disk["steps"][1]["status"], "pass");
}

#[test]
fn a_step_that_never_passes_fails_with_every_attempt() {
    let (outcome, disk) = run_scroll(None, 3);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    let step = &outcome.verdict.steps[1];
    assert_eq!(step.step, "scroll_until");
    assert_eq!(step.status, Status::Fail);
    assert_eq!(
        step.error.as_ref().map(|error| error.code),
        Some(raydo_protocol::ErrorCode::ElementNotFound)
    );
    // All three attempts are kept, none is a pass.
    assert_eq!(step.attempts.len(), 3, "{:?}", step.attempts);
    assert!(step.attempts.iter().all(|attempt| attempt.status == Status::Fail));
    assert_eq!(
        step.attempts.last().and_then(|attempt| attempt.reason.as_deref()),
        Some(
            "selector not visible after this attempt's settled traversal (search exhausted)"
        )
    );

    let disk: serde_json::Value = serde_json::from_slice(&disk).expect("disk verdict parses");
    let inline = serde_json::to_value(&outcome.verdict).expect("verdict serializes");
    assert_eq!(disk["steps"], inline["steps"], "verdict.json vs inline steps");
    assert_eq!(disk["steps"][1]["attempts"].as_array().map(Vec::len), Some(3));
}

#[test]
fn a_first_attempt_pass_records_no_attempts_array() {
    let (outcome, disk) = run_scroll(Some(1), 3);
    assert_eq!(outcome.verdict.verdict, Status::Pass);
    let step = &outcome.verdict.steps[1];
    assert_eq!(step.status, Status::Pass);
    assert!(
        step.attempts.is_empty(),
        "no retry, no attempts array: {:?}",
        step.attempts
    );
    let disk: serde_json::Value = serde_json::from_slice(&disk).expect("disk verdict parses");
    assert!(
        disk["steps"][1].get("attempts").is_none(),
        "a single attempt is the step's own outcome, not a history"
    );
}

// ---------------------------------------------------------------------------
// REFAPPE2E: `service_ctl … timeout_ms` waits for an asynchronous module state
// ---------------------------------------------------------------------------

/// A module whose `status` reply holds the awaited record only from the
/// `ready_at`-th read on (the app's worker thread requests it a moment after
/// the tap that started it).
struct CtlBackend {
    manifest: Option<ManifestInfo>,
    ready_at: u64,
    reads: u64,
}

impl Backend for CtlBackend {
    fn id(&self) -> &'static str {
        "ctl-poll-mock"
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }

    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: true,
            services: true,
            ..Capabilities::default()
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        let info = raydo_verify::manifest::load_manifest(apk)?;
        self.manifest = Some(info.clone());
        Ok(info)
    }

    fn launch(&mut self, _request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        Ok(LaunchOutcome {
            session_id: "s_ctl".to_string(),
            package: String::new(),
            frame: None,
            screenshot_png: None,
            crashed: None,
            detail: serde_json::json!({}),
        })
    }

    fn service_ctl(
        &mut self,
        _request: &raydo_verify::backend::ServiceCtlRequest,
    ) -> Result<serde_json::Value, BackendError> {
        self.reads += 1;
        let records = if self.reads >= self.ready_at {
            serde_json::json!([{"display_id": 0, "status": 0}])
        } else {
            serde_json::json!([])
        };
        Ok(serde_json::json!({"screenshots": records}))
    }
}

fn run_ctl_scenario(step: &str, ready_at: u64) -> (RunOutcome, u64) {
    let yaml = format!(
        r#"
version: 1
name: ctl-poll
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}
services:
  - id: accessibility
    profile: real
steps:
  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}
  - service_ctl: {{{step}}}
"#
    );
    let scenario = Scenario::from_yaml_str(&yaml).expect("valid scenario");
    let artifacts = scratch("ctl-poll");
    let mut backend = CtlBackend {
        manifest: None,
        ready_at,
        reads: 0,
    };
    let outcome = run_log_scenario(&scenario, &artifacts, &mut backend);
    let reads = backend.reads;
    let _ = std::fs::remove_dir_all(&artifacts);
    (outcome, reads)
}

const CTL_EXPECT: &str =
    "module: accessibility, op: status, expect: {screenshots: [{display_id: 0, status: 0}]}";

#[test]
fn service_ctl_without_timeout_samples_once_and_fails_on_a_not_yet_state() {
    let (outcome, reads) = run_ctl_scenario(CTL_EXPECT, 3);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    assert_eq!(reads, 1, "no `timeout_ms`: exactly one sample");
}

#[test]
fn service_ctl_timeout_waits_for_the_state_the_app_reaches_later() {
    let (outcome, reads) = run_ctl_scenario(&format!("{CTL_EXPECT}, timeout_ms: 5000"), 3);
    assert_eq!(
        outcome.verdict.verdict,
        Status::Pass,
        "{:?}",
        outcome.verdict.failure
    );
    assert_eq!(reads, 3, "re-read until the record is there, then stop");
}

#[test]
fn service_ctl_timeout_never_turns_a_miss_into_a_pass() {
    let started = std::time::Instant::now();
    let (outcome, reads) = run_ctl_scenario(&format!("{CTL_EXPECT}, timeout_ms: 300"), 10_000);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    assert!(reads >= 2, "it polled: {reads}");
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(300),
        "it consumed its deadline"
    );
    let message = outcome
        .verdict
        .failure
        .as_ref()
        .map(|f| f.error.message.clone())
        .unwrap_or_default();
    assert!(message.contains("after waiting 300 ms"), "{message}");
}

// ---------------------------------------------------------------------------
// METRO3: `dev_server` steps and `assert_tree`
// ---------------------------------------------------------------------------

/// A backend that cannot open a host port for the guest is `unsupported` at the
/// `dev_server start` step (the default `expose_host_port`), never a pass, and no
/// later step runs: the Metro the guest could not reach is not started either.
#[test]
fn dev_server_start_without_a_relay_is_unsupported_not_a_pass() {
    let yaml = r#"
version: 1
name: dev-server-unsupported
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
needs_env: [metro]
expectation_reason: host needs node and Metro
expectation: pass
steps:
  - dev_server: {op: start, project: fixtures/apps/rn-hello-dev, port: 18081}
  - launch: {activity: dev.acos.fixtures.helloviews/.MainActivity}
"#;
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    let artifacts = scratch("dev-server-unsupported");
    let mut backend = CtlBackend {
        manifest: None,
        ready_at: 0,
        reads: 0,
    };
    let outcome = run_log_scenario(&scenario, &artifacts, &mut backend);
    let _ = std::fs::remove_dir_all(&artifacts);
    assert_eq!(outcome.verdict.verdict, Status::Unsupported);
    assert_eq!(outcome.verdict.steps.len(), 1, "stopped at the dev_server step");
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", 18081)).is_err(),
        "no Metro was started"
    );
}

/// `start` against a project that does not exist fails with a structured error
/// (no relay needed: `expose_to_guest: false`) and leaves nothing running.
#[test]
fn dev_server_start_of_a_missing_project_fails_closed() {
    let yaml = r#"
version: 1
name: dev-server-missing-project
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
needs_env: [metro]
expectation_reason: host needs node and Metro
expectation: pass
steps:
  - dev_server: {op: start, project: fixtures/apps/does-not-exist, port: 18082, expose_to_guest: false}
"#;
    let scenario = Scenario::from_yaml_str(yaml).expect("valid scenario");
    let artifacts = scratch("dev-server-missing");
    let mut backend = CtlBackend {
        manifest: None,
        ready_at: 0,
        reads: 0,
    };
    let outcome = run_log_scenario(&scenario, &artifacts, &mut backend);
    let _ = std::fs::remove_dir_all(&artifacts);
    assert_ne!(outcome.verdict.verdict, Status::Pass);
    assert!(std::net::TcpStream::connect(("127.0.0.1", 18082)).is_err());
}

/// A deferred session boots on its first read, so a run that fails before
/// `launch` is never refreshed just to describe a React Native error.
#[test]
fn a_dev_server_failure_before_launch_never_reads_the_screen() {
    let scenario = js_error_scenario("")
        .steps
        .into_iter()
        .next()
        .expect("launch step");
    let yaml = r#"
version: 1
name: dev-server-before-launch
app: fixtures/build/apps/hello-views.apk
isolation: process
display: {mode: offscreen, width: 1080, height: 2400, density_dpi: 420}
needs_env: [metro]
expectation_reason: host needs node and Metro
expectation: pass
steps:
  - dev_server: {op: start, project: fixtures/apps/does-not-exist, port: 18083, expose_to_guest: false}
"#;
    let mut failing = Scenario::from_yaml_str(yaml).expect("valid scenario");
    failing.steps.push(scenario);
    let artifacts = scratch("dev-server-before-launch");
    let mut backend = RnLogs::new(Vec::new());
    backend.screen = Some((Vec::new(), 0));
    let outcome = run_log_scenario(&failing, &artifacts, &mut backend);
    let _ = std::fs::remove_dir_all(&artifacts);
    assert_ne!(outcome.verdict.verdict, Status::Pass);
    assert_eq!(outcome.verdict.steps.len(), 1);
    assert_eq!(backend.refreshes, 0);
}

// ---------------------------------------------------------------------------
// METRO4: `assert_js_error` end to end — a JS error is data, an unreachable
// bundle is a distinct BUNDLE_UNREACHABLE (blocked, never a JS fail), and
// `none: true` after a reload judges only the lines since the previous step.
// ---------------------------------------------------------------------------

/// `script[n]` is what the n-th `logs_since` returns, as `(level, tag, message)`.
struct RnLogs {
    inner: ScriptedLogs,
    levels: Vec<Vec<LogLevel>>,
    /// `Some((dialog, n))`: the backend has a UI tree, and it shows `dialog` on
    /// the first `n` reads, then an empty screen.
    screen: Option<(Vec<UiNode>, usize)>,
    /// Reads that show an empty screen before `screen` starts.
    blank_reads: usize,
    refreshes: usize,
    /// `(n, delay, cuts_off)`: the n-th `logs_since` takes `delay`; with
    /// `cuts_off` it answers a timeout once the read timeout has passed.
    slow_fetch: Option<(usize, std::time::Duration, bool)>,
    /// The n-th `logs_since` fails on its own, with no read timeout to blame.
    failed_fetch: Option<usize>,
    read_timeout: Option<std::time::Duration>,
    /// The read timeout in force at each `logs_since`.
    log_timeouts: Vec<Option<std::time::Duration>>,
}

impl RnLogs {
    fn new(script: Vec<Vec<(LogLevel, &'static str, &'static str)>>) -> Self {
        let levels = script
            .iter()
            .map(|batch| batch.iter().map(|(level, _, _)| *level).collect())
            .collect();
        let lines = script
            .into_iter()
            .map(|batch| batch.into_iter().map(|(_, tag, message)| (tag, message)).collect())
            .collect();
        RnLogs {
            inner: ScriptedLogs::new(lines),
            levels,
            screen: None,
            blank_reads: 0,
            refreshes: 0,
            slow_fetch: None,
            failed_fetch: None,
            read_timeout: None,
            log_timeouts: Vec::new(),
        }
    }
}

impl Backend for RnLogs {
    fn id(&self) -> &'static str {
        "rn-logs"
    }
    fn protocol_backend(&self) -> ProtocolBackend {
        ProtocolBackend::RaydoNative
    }
    fn fidelity(&self) -> Fidelity {
        Fidelity::NativeRuntime
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            ui_tree: self.screen.is_some(),
            ..self.inner.capabilities()
        }
    }
    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        self.inner.manifest(apk)
    }
    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        self.inner.launch(request)
    }
    fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
        self.refreshes += 1;
        let mut observation = slice_observation(1, 0, b"", true);
        if self.refreshes <= self.blank_reads {
            observation.tree.nodes = vec![];
        } else if let Some((dialog, reads)) = &mut self.screen {
            observation.tree.nodes = if *reads > 0 { dialog.clone() } else { vec![] };
            *reads = reads.saturating_sub(1);
        }
        Ok(observation)
    }
    fn set_read_timeout(&mut self, timeout: Option<std::time::Duration>) {
        self.read_timeout = timeout;
    }
    fn logs_since(&mut self, since: u64) -> Result<Vec<LogRecord>, BackendError> {
        let call = self.inner.calls;
        self.log_timeouts.push(self.read_timeout);
        if self.failed_fetch == Some(call) {
            self.inner.calls += 1;
            return Err(BackendError::Timeout { detail: "logd is gone".into() });
        }
        if let Some((_, delay, cuts_off)) = self.slow_fetch.filter(|(slow, ..)| *slow == call) {
            match self.read_timeout.filter(|limit| cuts_off && *limit < delay) {
                Some(limit) => {
                    std::thread::sleep(limit);
                    self.inner.calls += 1;
                    return Err(BackendError::Timeout { detail: "read cut off".into() });
                }
                None => std::thread::sleep(delay),
            }
        }
        let mut records = self.inner.logs_since(since)?;
        if let Some(levels) = self.levels.get(call) {
            for (record, level) in records.iter_mut().zip(levels) {
                record.level = *level;
            }
        }
        Ok(records)
    }
}

const RN_TYPE_ERROR: &str = "Exception in native call from JS\ncom.facebook.react.common.JavascriptException: TypeError: undefined is not a function, js engine: hermes, stack:\nonPress@1:483920\n\tat com.facebook.react.modules.core.ExceptionsManagerModule.reportException(ExceptionsManagerModule.kt:52)";
const RN_UNREACHABLE: &str = "Unable to download JS bundle\ncom.facebook.react.common.DebugServerException: Could not connect to development server.\nURL: http://localhost:8081/index.bundle?platform=android&dev=true\nCaused by: java.net.ConnectException: failed to connect to localhost/127.0.0.1 (port 8081): ECONNREFUSED (Connection refused)";

fn js_error_scenario(steps: &str) -> Scenario {
    let yaml = format!(
        "version: 1\nname: js-error\napp: fixtures/build/apps/hello-views.apk\nisolation: process\ndisplay: {{mode: offscreen, width: 1080, height: 2400, density_dpi: 420}}\nexpectation: pass\nsteps:\n  - launch: {{activity: dev.acos.fixtures.helloviews/.MainActivity}}\n{steps}"
    );
    Scenario::from_yaml_str(&yaml).expect("valid scenario")
}

#[test]
fn metro4_assert_js_error_reads_the_error_and_reports_it_in_the_verdict() {
    let scenario = js_error_scenario(
        "  - assert_js_error: {name: TypeError, message: not a function, timeout_ms: 2000}\n",
    );
    // call 1: launch flush, call 2: the assert's flush, call 3: its first wait poll
    let mut backend = RnLogs::new(vec![vec![], vec![], vec![(LogLevel::Error, "ReactNative", RN_TYPE_ERROR)]]);
    let (outcome, artifacts) = run_ordered(&scenario, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    let step = &outcome.verdict.steps[1];
    assert_eq!(step.step, "assert_js_error");
    assert_eq!(step.assertions[0].kind, "js_error");
    let rn = outcome.verdict.rn.as_ref().expect("verdict carries the rn block");
    let error = rn.js_error.as_ref().expect("js_error");
    assert_eq!(error.name, "TypeError");
    assert_eq!(error.frames[0].function.as_deref(), Some("onPress"));
    assert!(!error.symbolicated, "no Metro in this run: never a fake symbolication");
    assert!(
        error.symbolication_reason.as_deref().unwrap_or("").contains("no metro configured"),
        "{:?}",
        error.symbolication_reason
    );
    let json = std::fs::read_to_string(artifacts.join("verdict.json")).unwrap();
    assert!(json.contains("\"js_error\""), "verdict.json carries js_error");
    let _ = std::fs::remove_dir_all(&artifacts);

    // Negative: the wrong name is an assertion failure that names what was seen.
    let scenario = js_error_scenario("  - assert_js_error: {name: SyntaxError, timeout_ms: 2000}\n");
    let mut backend = RnLogs::new(vec![vec![], vec![(LogLevel::Error, "ReactNative", RN_TYPE_ERROR)]]);
    let (outcome, artifacts) = run_ordered(&scenario, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(failure.code, raydo_protocol::ErrorCode::AssertionFailed);
    assert!(failure.error.message.contains("name is `TypeError`"), "{}", failure.error.message);
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// `timeout_ms` starts before the step-entry log flush: a flush that outlives
/// it cannot pass the step.
#[test]
fn metro4_the_step_entry_flush_is_bounded_by_the_assert_deadline() {
    const SLOW: std::time::Duration = std::time::Duration::from_secs(3);
    const LATE: std::time::Duration = std::time::Duration::from_millis(300);
    // call 0: the launch flush, call 1: the assert's own flush
    let backend = |slow| {
        let mut backend = RnLogs::new(vec![vec![], vec![(LogLevel::Error, "ReactNative", RN_TYPE_ERROR)]]);
        backend.slow_fetch = slow;
        backend
    };
    let timed = js_error_scenario("  - assert_js_error: {name: TypeError, timeout_ms: 100}\n");
    for cuts_off in [true, false] {
        let mut slow = backend(Some((1, if cuts_off { SLOW } else { LATE }, cuts_off)));
        let started = std::time::Instant::now();
        let (outcome, artifacts) = run_ordered(&timed, &mut slow);
        assert_eq!(outcome.verdict.verdict, Status::Timeout, "{cuts_off}: {:?}", outcome.verdict.failure);
        if cuts_off {
            assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
        }
        assert_eq!(slow.log_timeouts[0], None, "other steps keep the session timeout");
        let entry = slow.log_timeouts[1].expect("the assert's flush is bounded");
        assert!(entry <= std::time::Duration::from_millis(100), "{entry:?}");
        assert_eq!(slow.read_timeout, None, "restored");
        let _ = std::fs::remove_dir_all(&artifacts);
    }

    // without `timeout_ms` the flush is unbounded and judged as ever
    let untimed = js_error_scenario("  - assert_js_error: {name: TypeError}\n");
    let mut slow = backend(Some((1, LATE, true)));
    let (outcome, artifacts) = run_ordered(&untimed, &mut slow);
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    assert!(slow.log_timeouts.iter().all(Option::is_none), "{:?}", slow.log_timeouts);
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// A step whose own entry flush is cut off times out; it does not report the
/// log fetch an earlier step lost.
#[test]
fn metro4_a_cut_off_entry_flush_forgets_an_earlier_log_failure() {
    let timed = js_error_scenario("  - assert_js_error: {name: TypeError, timeout_ms: 100}\n");
    let mut backend = RnLogs::new(Vec::new());
    // call 0: the launch flush fails; call 1: the assert's own, cut off
    backend.failed_fetch = Some(0);
    backend.slow_fetch = Some((1, std::time::Duration::from_secs(3), true));
    let (outcome, artifacts) = run_ordered(&timed, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Timeout, "{:?}", outcome.verdict.failure);
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(failure.step_index, Some(1));
    assert!(!failure.error.message.contains("logd is gone"), "{}", failure.error.message);
    let _ = std::fs::remove_dir_all(&artifacts);
}

#[test]
fn metro4_an_unreachable_bundle_is_blocked_not_a_js_failure() {
    let scenario = js_error_scenario("  - assert_js_error: {name: TypeError, timeout_ms: 2000}\n");
    let mut backend = RnLogs::new(vec![vec![], vec![(LogLevel::Error, "ReactNative", RN_UNREACHABLE)]]);
    let (outcome, artifacts) = run_ordered(&scenario, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Blocked);
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(failure.code, raydo_protocol::ErrorCode::BundleUnreachable);
    let rn = outcome.verdict.rn.as_ref().unwrap();
    assert!(rn.js_error.is_none());
    let unreachable = rn.bundle_unreachable.as_ref().unwrap();
    assert_eq!(unreachable.url.as_deref(), Some("http://localhost:8081/index.bundle?platform=android&dev=true"));
    assert!(unreachable.error.contains("ECONNREFUSED"));
    let _ = std::fs::remove_dir_all(&artifacts);

    // and `bundle_unreachable: true` is the pass condition when that is the point
    let scenario = js_error_scenario("  - assert_js_error: {bundle_unreachable: true, timeout_ms: 2000}\n");
    let mut backend = RnLogs::new(vec![vec![], vec![(LogLevel::Error, "ReactNative", RN_UNREACHABLE)]]);
    let (outcome, artifacts) = run_ordered(&scenario, &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    let _ = std::fs::remove_dir_all(&artifacts);
}

#[test]
fn metro4_none_true_after_a_reload_judges_only_the_new_lines() {
    let steps = "  - assert_js_error: {name: TypeError}\n  - wait: {ms: 1}\n  - assert_js_error: {none: true, since_previous_step: true}\n";
    let mut backend = RnLogs::new(vec![vec![], vec![(LogLevel::Error, "ReactNative", RN_TYPE_ERROR)]]);
    let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    assert_eq!(outcome.verdict.steps[3].step, "assert_js_error");
    let _ = std::fs::remove_dir_all(&artifacts);

    // Without the scope, the old error is still in the run: `none` fails.
    let steps = "  - assert_js_error: {name: TypeError}\n  - wait: {ms: 1}\n  - assert_js_error: {none: true}\n";
    let mut backend = RnLogs::new(vec![vec![], vec![(LogLevel::Error, "ReactNative", RN_TYPE_ERROR)]]);
    let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    assert!(outcome.verdict.failure.as_ref().unwrap().error.message.contains("still reported"));
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// `since_last_js_assert`: what the fix logged is judged, in whichever step it
/// was collected; the error the previous assertion judged is not.
#[test]
fn metro4_since_last_js_assert_covers_every_step_of_the_recovery() {
    let steps = "  - assert_js_error: {name: TypeError}\n  - wait: {ms: 1}\n  - wait: {ms: 1}\n  - wait: {ms: 1}\n  - assert_js_error: {none: true, since_last_js_assert: true}\n";
    let error = || vec![(LogLevel::Error, "ReactNative", RN_TYPE_ERROR)];
    // call n is step n's flush; the intentional error arrives for step 1
    let mut backend = RnLogs::new(vec![vec![], error()]);
    let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    let _ = std::fs::remove_dir_all(&artifacts);

    // a second error logged during the first recovery step fails it, although
    // two more steps run before the assertion
    let mut backend = RnLogs::new(vec![vec![], error(), vec![], error()]);
    let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    let failure = outcome.verdict.failure.as_ref().unwrap();
    assert_eq!(failure.step_index, Some(5));
    assert!(failure.error.message.contains("still reported"), "{}", failure.error.message);
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// RN 0.81.4 dev: the uncaught error's log line, and its LogBox dialog.
const RN_BRACKETED: &str = "[ReferenceError: Property 'acosMissingFunction' doesn't exist]";

fn logbox_dialog() -> Vec<UiNode> {
    let node = |class: &str, children: Vec<UiNode>| {
        let mut node = UiNode::new("n", class, Bounds::new(0, 0, 100, 100));
        node.window_type = "TYPE_APPLICATION".to_string();
        node.children = children;
        node
    };
    let texts = [
        "Log 1 of 1",
        "Uncaught Error",
        "Property 'acosMissingFunction' doesn't exist",
        "Call Stack",
        "onPress",
        "App.js:32:24",
        "See 16 more frames",
        "Dismiss",
        "Minimize",
    ]
    .iter()
    .map(|text| node("com.facebook.react.views.text.ReactTextView", vec![]).with_text(*text))
    .collect();
    let root = node("com.facebook.react.ReactRootView", texts);
    vec![node("android.widget.FrameLayout", vec![root]).with_resource_id("android:id/content")]
}

#[test]
fn metro4_the_logbox_frame_reaches_the_assertion_and_outlives_the_dialog() {
    let steps = "  - assert_js_error: {name: ReferenceError, message: acosMissingFunction, file: App.js, line: 32, symbolicated: true, timeout_ms: 2000}\n  - wait: {ms: 1}\n  - assert_js_error: {none: true, since_last_js_assert: true, timeout_ms: 2000}\n";
    let mut backend = RnLogs::new(vec![vec![], vec![(LogLevel::Error, "ReactNativeJS", RN_BRACKETED)]]);
    // the first step's one read, then two stale reads for `none: true`: each
    // wait judges the read it stops on, so stopping on a stale one fails
    backend.screen = Some((logbox_dialog(), 3));
    let started = std::time::Instant::now();
    let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
    // real time (the evidence clock is fixed): neither wait burned its timeout
    assert!(started.elapsed() < std::time::Duration::from_millis(1900), "{:?}", started.elapsed());
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    assert_eq!(backend.screen.as_ref().unwrap().1, 0, "`none: true` waited for the screen to clear");
    let error = outcome.verdict.rn.as_ref().unwrap().js_error.as_ref().unwrap();
    assert_eq!(error.kind, "fatal");
    assert!(error.symbolicated);
    assert_eq!(error.frames[0].file.as_deref(), Some("App.js"));
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// No `assert_js_error` ran (the run may have failed on whatever the dialog
/// covers): the verdict still reads the frame off the screen.
#[test]
fn metro4_the_verdict_reads_the_dialog_for_an_error_logged_without_a_stack() {
    let mut backend = RnLogs::new(vec![vec![(LogLevel::Error, "ReactNativeJS", RN_BRACKETED)]]);
    backend.screen = Some((logbox_dialog(), usize::MAX));
    let (outcome, artifacts) = run_ordered(&js_error_scenario("  - wait: {ms: 1}\n"), &mut backend);
    let error = outcome.verdict.rn.as_ref().unwrap().js_error.as_ref().unwrap();
    assert_eq!((error.name.as_str(), error.frames[0].line), ("ReferenceError", Some(32)));
    let _ = std::fs::remove_dir_all(&artifacts);
}

/// The error a step read off the screen after a bundle failure is the run's
/// newest: the `rn` block shows it, not the one logged before the failure, even
/// once the dialog is gone. A JS error logged afterwards still wins.
#[test]
fn metro4_the_rn_block_keeps_the_screen_error_that_superseded_a_bundle_failure() {
    let steps = "  - assert_js_error: {name: TypeError}\n  - wait: {ms: 1}\n  - assert_js_error: {message: acosMissingFunction}\n  - wait: {ms: 1}\n";
    // call 1: the first assertion's flush, call 3: the wait step's
    let script = || {
        vec![
            vec![],
            vec![(LogLevel::Error, "ReactNative", RN_TYPE_ERROR)],
            vec![],
            vec![(LogLevel::Error, "ReactNative", RN_UNREACHABLE)],
        ]
    };
    for later_error in [false, true] {
        let mut lines = script();
        if later_error {
            // call 6: the flush of the step after the one that read the dialog
            lines.resize(6, vec![]);
            lines.push(vec![(LogLevel::Error, "ReactNativeJS", "[RangeError: afterwards]")]);
        }
        let mut backend = RnLogs::new(lines);
        // one read for the first assertion (nothing on screen), one for the second
        backend.screen = Some((logbox_dialog(), 1));
        backend.blank_reads = 1;
        let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
        assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
        let rn = outcome.verdict.rn.as_ref().unwrap();
        assert!(rn.bundle_unreachable.is_some());
        let message = &rn.js_error.as_ref().unwrap().message;
        let expected = if later_error { "afterwards" } else { "acosMissingFunction" };
        assert!(message.contains(expected), "{later_error}: {message}");
        let _ = std::fs::remove_dir_all(&artifacts);
    }
}

#[test]
fn metro4_a_dialog_still_on_screen_fails_none() {
    // no new log line in scope: the dialog alone is a JS error
    let steps = "  - assert_js_error: {none: true, since_previous_step: true, timeout_ms: 50}\n";
    let mut backend = RnLogs::new(vec![]);
    backend.screen = Some((logbox_dialog(), usize::MAX));
    let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Fail);
    assert!(outcome.verdict.failure.as_ref().unwrap().error.message.contains("still reported"));
    let _ = std::fs::remove_dir_all(&artifacts);
}

#[test]
fn metro4_a_logged_error_like_string_below_error_level_never_counts() {
    let steps = "  - assert_js_error: {none: true, timeout_ms: 50}\n";
    let mut backend = RnLogs::new(vec![vec![
        (LogLevel::Info, "ReactNativeJS", RN_BRACKETED),
        (LogLevel::Warn, "ReactNativeJS", RN_BRACKETED),
    ]]);
    let (outcome, artifacts) = run_ordered(&js_error_scenario(steps), &mut backend);
    assert_eq!(outcome.verdict.verdict, Status::Pass, "{:?}", outcome.verdict.failure);
    assert!(outcome.verdict.rn.is_none());
    let _ = std::fs::remove_dir_all(&artifacts);
}

#[test]
fn metro4_a_non_rn_run_has_no_rn_block() {
    let scenario = js_error_scenario("  - wait: {ms: 1}\n");
    let mut backend = RnLogs::new(vec![vec![(LogLevel::Error, "RaydoFixture", "TypeError: app text, stack:\nf@1:1")]]);
    let (outcome, artifacts) = run_ordered(&scenario, &mut backend);
    assert!(outcome.verdict.rn.is_none());
    let _ = std::fs::remove_dir_all(&artifacts);
}
