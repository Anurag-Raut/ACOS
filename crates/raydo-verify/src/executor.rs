//! The scenario executor: run steps against a [`Backend`] and build a verdict.
//!
//! The executor is where "never pass what was not executed" is enforced:
//!
//! * a step whose capability is absent is `unsupported`, never silently skipped;
//! * execution stops at the first non-pass step, so later assertions are not
//!   evaluated against stale state;
//! * a negative scenario that somehow passes is converted into an `INTERNAL`
//!   harness failure instead of being reported as a successful test.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use raydo_protocol::assertion::{
    AssertionDiff, AssertionResult, RegionAssertion, ScreenshotAssertion,
};
use raydo_protocol::commands::Point;
use raydo_protocol::events::{Event, EventBody};
use raydo_protocol::scenario::{
    Expectation, ExpectedError, RecordAction, RecordStep, Scenario, ServiceCtlStep, Step, StepRef,
    StepSettle, SwipeDirection,
};
use raydo_protocol::ui::{Bounds, LOST_EFFECT_MESSAGE};
use raydo_protocol::verdict::{
    AppIdentity, ArtifactRef, FailureClassification, Reproducer, ResourceReport, ScenarioIdentity,
    StepAttempt, StepResult, Verdict,
};
use raydo_protocol::{ErrorCode, Fidelity, ProtocolError, Status};

use crate::artifacts;
use crate::assertions::{
    self, eval_log, eval_no_crash, eval_not_visible, eval_state, eval_text, eval_visible,
    eval_windows, Evaluated,
};
use crate::backend::{
    Backend, BackendError, Capabilities, Capability, CrashRecord, EnvironmentChange, InputAction,
    LaunchRequest, LogRecord, ServiceCtlRequest, SessionObservation,
};
use crate::clock::Clock;
use crate::error::VerifyError;
use crate::manifest::sha256_file;
use crate::screenshot;
use crate::settle::ObservationSettle;
use sha2::{Digest, Sha256};

/// Pacing between `wait_for` live-tree polls. Each poll is a fresh traversal,
/// so this only bounds how often the engine asks; the first sample is immediate.
const WAIT_FOR_POLL_INTERVAL_MS: u64 = 25;
/// Upper bound for the `wait_for` poll backoff (one observation per second
/// once the early fast polls have missed).
const WAIT_FOR_MAX_POLL_INTERVAL_MS: u64 = 1000;

/// Everything the executor needs about one run.
#[derive(Debug, Clone)]
pub struct RunOptions {
    /// APK to run (overrides the scenario `app`).
    pub apk: PathBuf,
    /// Optional split APKs installed alongside `apk`.
    pub splits: Vec<PathBuf>,
    /// Optional structured split-selection report for provenance.
    pub split_report: Option<serde_json::Value>,
    /// Scenario file path (for identity/reproducer).
    pub scenario_path: PathBuf,
    /// Artifacts output directory.
    pub artifacts_dir: PathBuf,
    /// Minimum fidelity the caller requires.
    pub required_fidelity: Option<Fidelity>,
    /// Request id.
    pub request_id: String,
    /// Deterministic `NAME=VALUE` flags for the reproducer.
    pub flags: Vec<String>,
    /// `raydo` version string.
    pub raydo_version: String,
    /// ADR-0029 item 4: the `services:` the session attached, `(id, profile)`.
    /// A step that `requires_services` a module not attached here is
    /// `unsupported`, never run against behaviour the session does not have.
    pub services: Vec<(String, String)>,
    /// The execution engine this run was started with (`art` / `rust-vm`),
    /// from the request. Recorded in the verdict's provenance block so the
    /// verdict names the engine even when it is produced without the CLI.
    pub engine: String,
    /// Structured, non-fatal facts for `provenance.warnings[]` (for example
    /// `SCENARIO_APP_OVERRIDDEN` when `--apk` and the scenario's `app:` name
    /// different files). Warnings never change the verdict.
    pub warnings: Vec<serde_json::Value>,
}

/// The result of a run.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    /// The verdict document.
    pub verdict: Verdict,
    /// Validation of the artifacts directory against the verdict.
    pub artifact_validation: raydo_protocol::ArtifactValidation,
    /// Capabilities actually exercised.
    pub capabilities_used: Vec<String>,
    /// What artifact retention did (ARTGC); `None` for runs that never reached
    /// the artifacts stage.
    pub retention: Option<crate::retention::RetentionReport>,
}

/// The first module a step requires that this session has not attached.
fn missing_service(step: &Step, services: &[(String, String)]) -> Option<String> {
    step.requires_services.iter().find_map(|id| {
        let attached = services
            .iter()
            .any(|(attached, profile)| attached == id && profile != "off");
        (!attached).then(|| id.clone())
    })
}

/// Add what an `assert_js_error` step read from the screen to the run's last
/// read of the same error. The last read is newer, so what it has stands; the
/// screen fills what it lacks and keeps its fatal kind (the dialog may be gone
/// by now).
fn merge_saved_screen(
    current: &mut Option<raydo_protocol::rn::JsError>,
    saved: raydo_protocol::rn::JsError,
) {
    let Some(error) = current else {
        *current = Some(saved);
        return;
    };
    if error.frames.is_empty() {
        error.frames = saved.frames;
        error.symbolicated = saved.symbolicated;
        error.symbolication_reason = saved.symbolication_reason;
    }
    if error.component_stack.is_none() {
        error.component_stack = saved.component_stack;
    }
    if saved.kind != "soft" {
        error.kind = saved.kind;
    }
}

/// Internal per-step execution state.
struct StepExec {
    status: Status,
    error: Option<ProtocolError>,
    assertions: Vec<AssertionResult>,
    observation: Option<SessionObservation>,
    produced_frame: Option<raydo_protocol::FrameMeta>,
    session: Option<String>,
    launch_abi: Option<String>,
    launch_translated: Option<bool>,
    /// SE2: the settle record the step bound its frame with, when the backend
    /// reported one (a `launch` carries it in its detail).
    settle: Option<serde_json::Value>,
    /// REL3E: the action's own delivery record (`handled`, acks, target), kept
    /// even when the step failed. A tap the app never consumed usually produces
    /// no new frame and times out its settle; the agent still needs to be told
    /// *that nothing consumed it*, so the delivery travels with the failure.
    delivery: Option<crate::backend::InputDelivery>,
    /// REL3S: the `scroll_until` search report (`selector`, `found`, `attempts`,
    /// the settled `frame_seq`). `None` for every other step; `found: false`
    /// with the miss's attempts when the search exhausted its budget.
    until: Option<serde_json::Value>,
    /// The step called [`Backend::launch`], whatever it answered.
    launch_called: bool,
    /// REL3H2: structured step-level warnings (copied into the step JSON and the
    /// verdict's `provenance.warnings[]`). Empty for a step with nothing to say.
    warnings: Vec<serde_json::Value>,
}

impl StepExec {
    fn pass() -> Self {
        StepExec {
            status: Status::Pass,
            error: None,
            assertions: Vec::new(),
            observation: None,
            produced_frame: None,
            session: None,
            launch_abi: None,
            launch_translated: None,
            settle: None,
            delivery: None,
            until: None,
            launch_called: false,
            warnings: Vec::new(),
        }
    }

    fn unsupported(capability: Capability, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        let error = ProtocolError::new(
            ErrorCode::UnsupportedBackend,
            format!("{detail} (missing capability `{capability}`)"),
        )
        .with_hint("This engine cannot execute this step yet; report it as unsupported rather than faking a pass.")
        .with_details(serde_json::json!({
            "capability": capability.as_str(),
            "detail": detail,
        }));
        StepExec {
            status: Status::Unsupported,
            error: Some(error),
            assertions: Vec::new(),
            observation: None,
            produced_frame: None,
            session: None,
            launch_abi: None,
            launch_translated: None,
            settle: None,
            delivery: None,
            until: None,
            warnings: Vec::new(),
            launch_called: false,
        }
    }

    fn backend_error(error: &BackendError, backend: &str, context: &str) -> Self {
        let mut protocol = error.to_protocol_error();
        if let Some(details) = protocol.details.as_mut() {
            if let Some(object) = details.as_object_mut() {
                object.insert("backend".to_string(), serde_json::json!(backend));
                object.insert("context".to_string(), serde_json::json!(context));
            }
        }
        StepExec {
            status: error.status(),
            error: Some(protocol),
            assertions: Vec::new(),
            observation: None,
            produced_frame: None,
            session: None,
            launch_abi: None,
            launch_translated: None,
            settle: None,
            delivery: None,
            until: None,
            warnings: Vec::new(),
            launch_called: false,
        }
    }

    fn failed(evaluated: Evaluated) -> Self {
        let error = evaluated.error.as_ref().map(|error| {
            let mut protocol = error.to_protocol_error();
            if let Some(diff) = evaluated.result.diff.as_ref() {
                if let Some(details) = protocol.details.as_mut() {
                    if let Some(object) = details.as_object_mut() {
                        object.insert(
                            "diff".to_string(),
                            serde_json::to_value(diff).unwrap_or(serde_json::Value::Null),
                        );
                    }
                }
            }
            protocol
        });
        let status = error
            .as_ref()
            .map(|error| error.code.default_status())
            .unwrap_or(Status::Fail);
        StepExec {
            status,
            error,
            assertions: vec![evaluated.result],
            observation: None,
            produced_frame: None,
            session: None,
            launch_abi: None,
            launch_translated: None,
            settle: None,
            delivery: None,
            until: None,
            warnings: Vec::new(),
            launch_called: false,
        }
    }

    /// A step failed because the backend refused the evidence channel (for
    /// example an untrusted run refusing guest-asserted logs). The backend's
    /// own code (`INSUFFICIENT_HOST_EVIDENCE`, ...) is preserved.
    fn failed_backend(error: &BackendError) -> Self {
        StepExec {
            status: Status::Fail,
            error: Some(error.to_protocol_error()),
            assertions: Vec::new(),
            observation: None,
            produced_frame: None,
            session: None,
            launch_abi: None,
            launch_translated: None,
            settle: None,
            delivery: None,
            until: None,
            warnings: Vec::new(),
            launch_called: false,
        }
    }

    fn passed_assertion(evaluated: Evaluated) -> Self {
        StepExec {
            status: Status::Pass,
            error: None,
            assertions: vec![evaluated.result],
            observation: None,
            produced_frame: None,
            session: None,
            launch_abi: None,
            launch_translated: None,
            settle: None,
            delivery: None,
            until: None,
            warnings: Vec::new(),
            launch_called: false,
        }
    }
}

/// The one rule for a `since_previous_step` log scope.
///
/// `assert_log` judges a slice of the session's log stream; this function is
/// the **only** place that decides where the slice starts, so the wait
/// (`assert_log.timeout_ms`) and the assertion itself can never disagree.
///
/// `since_previous_step: false` (the default: one log snapshot for the whole
/// scenario) starts at the beginning of the stream, `true` at the position the
/// log buffer had when the **previous step** began. Both are decided here and
/// nowhere else. Nothing here is allowed to reset the scope to the current step's
/// own start: a cursor that restarted per step would let two steps both match
/// one line, which is how a log assertion turns into a false pass (LOOPERWAKE
/// measured the mirror-image bug on the wait side: the wait judged the per-step
/// window while the assertion judged the whole stream, so a line the host
/// already held burned the whole `timeout_ms` before passing).
///
/// Inside the slice, an ordered assertion advances **one monotonic cursor**
/// (`assertions::ordered_log_match`): every pattern must match at or after the
/// previous pattern's match position, in the same snapshot. A line that is
/// printed before the previous pattern's match cannot satisfy a later pattern,
/// and an unordered assertion is unaffected.
#[must_use]
fn log_scope_start(since_previous_step: bool, index: usize, step_log_cursors: &[usize]) -> usize {
    if since_previous_step && index > 0 {
        step_log_cursors[index - 1]
    } else {
        0
    }
}

/// Run one scenario and write its artifacts.
pub fn run_scenario(
    scenario: &Scenario,
    options: &RunOptions,
    backend: &mut dyn Backend,
    clock: &dyn Clock,
) -> Result<RunOutcome, VerifyError> {
    // PROVENANCE: both inputs are identified **before** anything runs, so the
    // digest in the verdict is the digest of the bytes the run read. Hashing
    // them afterwards would describe whatever is on disk at the end, which is
    // how a verdict can name a file the run never saw. The capture also keeps
    // size/mtime for the post-run `INPUT_CHANGED_DURING_RUN` check below.
    let inputs =
        raydo_protocol::provenance::Inputs::capture(&options.apk, Some(&options.scenario_path));
    let caps = backend.capabilities();
    let manifest = backend.manifest_with_splits(&options.apk, &options.splits)?;
    artifacts::prepare(&options.artifacts_dir)?;

    let started_at = clock.now_rfc3339();
    let started_ms = clock.now_unix_ms();

    let mut steps: Vec<StepResult> = Vec::new();
    let mut all_logs: Vec<LogRecord> = Vec::new();
    let mut last_log_seq = 0u64;
    let mut step_log_cursors: Vec<usize> = Vec::new();
    let mut produced_frames: Vec<raydo_protocol::FrameMeta> = Vec::new();
    let mut capabilities_used: BTreeSet<String> = BTreeSet::new();
    capabilities_used.insert(Capability::StaticManifest.as_str().to_string());

    let mut session_id: Option<String> = None;
    let mut launch_abi: Option<String> = None;
    let mut launch_translated: Option<bool> = None;
    let mut crashed: Option<CrashRecord> = None;
    let mut status = Status::Pass;
    let mut failure: Option<FailureClassification> = None;
    let mut notes: Vec<String> = Vec::new();
    // HWFALLBACK: windows that asked for hardware acceleration and were painted
    // in software, as `(window label, window id)`, in first-seen order.
    let mut renderer_fallbacks: BTreeSet<(String, String)> = BTreeSet::new();
    let mut lost_effects: BTreeSet<(String, String)> = BTreeSet::new();
    // REL3H2: step-level warnings promoted to the verdict's
    // `provenance.warnings[]` (an unhandled input must not be a silent pass).
    let mut step_warnings: Vec<serde_json::Value> = Vec::new();
    // `capture` step names -> the PNG that step wrote. Written into the verdict
    // so the scenario's own label answers "the screenshot for X".
    let mut captures: BTreeMap<String, String> = BTreeMap::new();

    // The advisor frame-binding ledger: the completed frame every pure UI or
    // screenshot assertion must describe, plus the highest frame seen (for
    // `capture fresh`).
    let mut previous_observation: Option<SessionObservation> = None;
    let mut bound_frame_seq: Option<u64> = None;
    let mut last_frame_seq: Option<u64> = None;
    // GR3/G3a: whether the bound frame came from a `settle: fast` input. Fast is
    // navigation only, so an assertion may not describe that frame; a strict
    // `wait_for`/`capture`/input must bind a new one first.
    let mut bound_is_fast = false;
    // SE2: how the bound frame was settled, when the backend reported it. A
    // `content` bound frame may back UI/text assertions but never a pixel one.
    let mut bound_settle: Option<serde_json::Value> = None;

    // A log fetch that failed (for example the untrusted-run refusal from
    // `TrustGuard`) is remembered so an `assert_log` step reports that exact
    // structured error instead of a misleading "no matching line".
    let mut log_failure: Option<BackendError> = None;

    // METRO3: the host dev server this run owns (stopped below, and by `Drop` if
    // the run unwinds) and the `assert_tree` node counts recorded so far.
    let mut dev_host = crate::dev_server::DevServerHost::default();
    dev_host.set_log_dir(options.artifacts_dir.join("dev-server"));
    let mut tree_marks: BTreeMap<String, usize> = BTreeMap::new();
    // METRO6: results and bundle revisions shared by every symbolication of the run.
    let mut rn_symbols = RnSymbolication::default();
    let uses_dev_loop = scenario
        .steps
        .iter()
        .any(|step| step.dev_server.is_some() || step.assert_js_error.is_some());

    // Whether any step has booted (or tried to boot) the guest.
    let mut guest_started = false;

    for (index, step) in scenario.steps.iter().enumerate() {
        // A timed `assert_js_error` step's clock covers the flush below too.
        let mut js_entry = match step.as_step() {
            // A step whose service module is off is never executed: no deadline.
            Some(StepRef::AssertJsError(assertion))
                if missing_service(step, &options.services).is_none() =>
            {
                JsEntry::starting_now(assertion.timeout_ms)
            }
            _ => JsEntry::default(),
        };
        // Flush any logs the previous step produced.
        if caps.logs {
            match js_entry.flush(backend, last_log_seq) {
                Some(Ok(new)) => {
                    for record in new {
                        last_log_seq = last_log_seq.max(record.seq);
                        all_logs.push(record);
                    }
                    log_failure = None;
                }
                Some(Err(error)) => log_failure = Some(error),
                // cut off by the step's own deadline, not a lost log stream:
                // an earlier step's failed fetch is not this step's
                None => log_failure = None,
            }
        }
        step_log_cursors.push(all_logs.len());

        // The step's clock starts **before** an `assert_log` wait: the wait is
        // part of the step, so a wrong twin whose line never appears must show
        // its full `timeout_ms` on the step, not in `unattributed_ms` (W34 §3).
        let step_started = clock.now_unix_ms();

        // `assert_log.timeout_ms` is the wait-for-log semantic: the line the
        // triggering action produced may still be in flight when the step
        // starts (buffered liblog write, logd reader thread). Poll the log
        // stream until the assertion holds or the deadline passes; the
        // assertion below still decides pass/fail, so a missing line is a
        // normal assertion failure, never a fake pass.
        if caps.logs {
            if let Some(StepRef::AssertLog(assertion)) = step.as_step() {
                if let Some(timeout_ms) = assertion.timeout_ms {
                    // The wait judges exactly the slice the assertion below
                    // judges: one rule, `log_scope_start`, for both. (Measured
                    // before LOOPERWAKE: the wait used the per-step window while
                    // the assertion used the whole stream for
                    // `since_previous_step: false`, so an already-present line
                    // burned the entire `timeout_ms` — 4.07 s of a 4 s deadline
                    // — and then passed.)
                    let start =
                        log_scope_start(assertion.since_previous_step, index, &step_log_cursors);
                    // Real elapsed time, not the injected evidence clock: a
                    // `FixedClock` never advances, and a wait must not depend
                    // on the clock a test uses to stamp evidence.
                    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                    let mut backoff_ms = 10u64;
                    loop {
                        if eval_log(assertion, &all_logs[start..]).result.passed {
                            break;
                        }
                        if Instant::now() >= deadline {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
                        backoff_ms = (backoff_ms * 2).min(100);
                        match backend.logs_since(last_log_seq) {
                            Ok(new) => {
                                for record in new {
                                    last_log_seq = last_log_seq.max(record.seq);
                                    all_logs.push(record);
                                }
                                log_failure = None;
                            }
                            Err(error) => log_failure = Some(error),
                        }
                    }
                }
            }
        }

        // METRO4: an `assert_js_error` step reads its evidence here, waiting up
        // to `timeout_ms` until the whole assertion holds on it (the latest
        // error, symbolicated). The step below judges exactly that observation;
        // a miss is a normal failure.
        let mut js_evidence = None;
        // A step whose service module is off is never executed: no wait.
        if caps.logs && missing_service(step, &options.services).is_none() {
            if let Some(StepRef::AssertJsError(assertion)) = step.as_step() {
                let previous = scenario.steps[..index]
                    .iter()
                    .rposition(|step| step.assert_js_error.is_some());
                let wait = JsWait {
                    assertion,
                    scope_start: js_scope_start(assertion, index, &step_log_cursors, previous),
                    symbolicator: run_symbolicator(&dev_host, &options.artifacts_dir),
                    current_revision: dev_host.bundle_revision().map(str::to_string),
                    entry: js_entry,
                };
                js_evidence = observe_js_error(
                    backend,
                    caps.ui_tree,
                    wait,
                    &mut all_logs,
                    &mut last_log_seq,
                    &mut log_failure,
                    &mut rn_symbols,
                );
            }
        }

        // The step's log scope, computed once: `assert_log` (this step's own
        // assertion, below) reads it as `since_logs`, and the wait above judged
        // exactly the same slice.
        let since_logs: &[LogRecord] = &all_logs[log_scope_start(true, index, &step_log_cursors)..];

        let cause_id = format!("{}:{}:{}", options.request_id, step.kind(), index);
        // ADR-0029 item 4/5: a step that needs a module this session does not
        // have is `unsupported`, never executed and never a pass.
        let exec = if let Some(missing) = missing_service(step, &options.services) {
            let attach = format!(
                "raydo_launch {{services: [{{id: {:?}, profile: \"real\"}}]}} or the CLI                  `--service {}{{profile}}` flag",
                missing, missing
            );
            let error = ProtocolError::new(
                ErrorCode::UnsupportedBackend,
                format!(
                    "step {} needs service module {:?}, which this session does not have attached (module is off)",
                    step.kind(),
                    missing
                ),
            )
            .with_hint(format!(
                "Attach the module at launch ({attach}); a step whose module is off is unsupported, never a pass."
            ))
            .with_details(serde_json::json!({
                "capability": "service.module",
                "module": missing,
                "required_by": step.kind(),
            }));
            StepExec {
                status: Status::Unsupported,
                error: Some(error),
                delivery: None,
                assertions: Vec::new(),
                observation: None,
                produced_frame: None,
                session: None,
            launch_abi: None,
            launch_translated: None,
                settle: None,
                until: None,
                launch_called: false,
                warnings: Vec::new(),
            }
        } else if bound_is_fast && binds_to_bound_frame(step) {
            fast_bound_failure(step.kind())
        } else if let Some(failure) = content_settle_pixel_failure(step, bound_settle.as_ref()) {
            // SE2: content stability says nothing about pixels (they may still
            // be animating). A pixel/frame assertion bound to a content-settled
            // frame is a failed binding, never a comparison.
            failure
        } else if let Some(failure) = content_settle_geometry_failure(step, bound_settle.as_ref()) {
            // SE2b: nor does it say anything about geometry - a view translated
            // by an animation changes its reported rect every frame (measured on
            // the reference screen). A bounds claim on a content-settled frame is
            // a failed binding too.
            failure
        } else {
            execute_step(
                backend,
                caps,
                &manifest,
                step,
                &options.apk,
                &options.splits,
                scenario,
                &options.scenario_path,
                &cause_id,
                since_logs,
                &all_logs,
                log_failure.as_ref(),
                crashed.as_ref(),
                previous_observation.as_ref(),
                bound_frame_seq,
                last_frame_seq,
                &mut capabilities_used,
                &mut dev_host,
                &mut tree_marks,
                js_evidence,
            )
        };
        guest_started |= exec.launch_called
            || exec.session.is_some()
            || exec.observation.is_some()
            || exec.produced_frame.is_some();
        // Lines collected from here on come from the bundle served now.
        rn_symbols.note_revision(all_logs.len(), dev_host.bundle_revision());
        // ---- SE2: a requested content settle must be honoured ----------------
        // If a step asked for `settle: content` and the backend returned a
        // frame with no content record (or another rule's record), the step did
        // not get the rule it asked for. Fail closed instead of letting a
        // strict/fast observation stand in for a content-stable one.
        let exec = match content_settle_unhonored(step, &exec) {
            Some(failure) => failure,
            None => exec,
        };
        // ---- SE1: the opt-in `expect_change` rule ---------------------------
        // P12 keeps "a step whose action changed no pixels still settles and
        // passes"; `expect_change: true` is the per-step opt-in that turns the
        // measured fact into a failure. It runs after the strict settle, on the
        // same settle record the reply reports (`pixels_changed`).
        let exec = match expect_change_failure(step, &exec, previous_observation.as_ref()) {
            Some(failure) => failure,
            None => exec,
        };
        // ---- REL3H2: `expect_handled` is a claim, and an unhandled step says so
        // ---- A gesture nothing consumed must not be a silent plain pass: the
        // claim side (`expect_handled: true`) fails closed, the default side
        // carries `INPUT_UNHANDLED` in the step JSON and the verdict's
        // `provenance.warnings[]`, and `expect_handled: false` is the scenario's
        // "this no-op is intended".
        let mut exec = match expect_handled_failure(step, &exec) {
            Some(failure) => failure,
            None => exec,
        };
        if let Some(warning) = input_unhandled_warning(step, index, &exec) {
            exec.warnings.push(warning.clone());
            step_warnings.push(warning);
        }
        let duration_ms = clock.now_unix_ms().saturating_sub(step_started);

        // ---- W58: complete the frame evidence at the verifier's boundary ----
        // The frame is the display's application area; say where it sits on the
        // display even when the backend did not. Everything downstream (the
        // tree artifact, step results, the coordinate note) then carries the
        // same geometry an agent needs to map a tree bound onto a PNG pixel.
        let mut exec = exec;
        if let Some(observation) = &mut exec.observation {
            let signed = crate::display::signed_frame(&observation.frame);
            observation.frame = signed.clone();
            observation.tree.frame = signed;
        }

        if session_id.is_none() {
            session_id = exec
                .session
                .clone()
                .or_else(|| exec.observation.as_ref().map(|o| o.session_id.clone()));
        }
        if exec.launch_abi.is_some() {
            launch_abi = exec.launch_abi.clone();
        }
        if exec.launch_translated.is_some() {
            launch_translated = exec.launch_translated;
        }
        if let Some(observation) = &exec.observation {
            if let Some(record) = &observation.crashed {
                crashed = Some(record.clone());
            }
        }

        let mut step_result = StepResult::new(index, step.kind(), exec.status, duration_ms);
        step_result.assertions = exec.assertions.clone();
        step_result.error = exec.error.clone();
        // REL3H2: the step's own structured warnings (also in the verdict's
        // provenance block, so either file tells the same story).
        step_result.warnings = exec.warnings.clone();
        // P12: a tap/type/key reply's settle block (including pixels_changed)
        // is step evidence. It is never the pass/fail rule by itself.
        // SE2b: prefer the per-action record. `observation.settle` is the
        // session's sticky bound record and can describe an earlier traversal or
        // an earlier action's rule; the input's own record is the one this step
        // actually applied.
        step_result.settle =
            step_settle(exec.observation.as_ref(), exec.settle.as_ref(), duration_ms);
        // REL3E: an input step says what the app did with it (`handled`) and what
        // the injected point resolved to, plus whether a change was required -
        // `"auto"` for a tap, whose own state-change rule runs on every step even
        // when the scenario never asked for it. REL3S2: a swipe/scroll step adds
        // how far the gesture got (`until`).
        step_result.input = step_input(step, exec.delivery.as_ref(), exec.until.as_ref());
        // REL3S/one-entry rule: a search that needed more than one real gesture
        // records its attempts here, not as extra step entries, so a passing run
        // can never show a non-pass step and `verdict.json` and the inline
        // `result.verdict` stay the same document.
        step_result.attempts = step_attempts(exec.until.as_ref(), exec.error.as_ref());

        // Write evidence and declare it.
        let step_artifact = raydo_protocol::step_file_name(index, step.kind());
        let capture_name = match step.as_step() {
            Some(StepRef::Capture(capture)) => Some(capture.name.clone()),
            _ => None,
        };
        if let Some(observation) = &exec.observation {
            for window in observation
                .tree
                .windows
                .iter()
                .filter(|window| window.renderer_fallback)
            {
                renderer_fallbacks.insert((window.label.clone(), window.id.clone()));
            }
            for window in observation
                .tree
                .windows
                .iter()
                .filter(|window| window.render_nodes == "lost")
            {
                lost_effects.insert((window.label.clone(), window.id.clone()));
            }
            let seq = observation.frame.frame_seq;
            step_result.frame_seq = Some(seq);
            // REL3C: a failed step whose bound tree is a one-node skeleton (the
            // feedback case: `tree/<seq>.json` = [DecorView], truncated) cannot
            // be debugged. Refresh once for *evidence only*; the assertion still
            // judges the frame it actually bound, so settle semantics do not
            // change. The richer artifact also survives `write_tree`'s
            // no-smaller-overwrite rule.
            let mut evidence_tree = observation.tree.clone();
            if step_result.status != Status::Pass && tree_node_count(&evidence_tree) <= 1 {
                if let Ok(refreshed) = backend.refresh() {
                    if tree_node_count(&refreshed.tree) > tree_node_count(&evidence_tree) {
                        evidence_tree = refreshed.tree;
                    }
                }
            }
            artifacts::write_tree(&options.artifacts_dir, seq, &evidence_tree)?;
            step_result
                .evidence
                .push(ArtifactRef::new("tree", raydo_protocol::tree_file_name(seq)));
            if let Some(png) = &observation.screenshot_png {
                artifacts::write_frame(&options.artifacts_dir, seq, png)?;
                step_result.evidence.push(ArtifactRef::new(
                    "frame",
                    raydo_protocol::frame_file_name(seq),
                ));
                // A `capture` step's own name is evidence: the step JSON gets
                // `name`, the PNG gets a named copy, and the verdict gets the
                // name -> path map.
                if let Some(name) = &capture_name {
                    let named = raydo_protocol::artifacts::capture_frame_file_name(seq, name);
                    artifacts::write_capture_frame(
                        &options.artifacts_dir,
                        &raydo_protocol::frame_file_name(seq),
                        &named,
                    )?;
                    step_result.name = Some(name.clone());
                    step_result
                        .evidence
                        .push(ArtifactRef::new("capture", named.clone()));
                    captures.insert(name.clone(), named);
                }
            } else if let Some(name) = &capture_name {
                // No pixels: the capture cannot pass, and a name without a file
                // would be a dangling declaration. Record the gap honestly.
                notes.push(format!(
                    "capture step {index} ({name}) produced no frame bytes; no captures entry was written"
                ));
            }
            produced_frames.push(observation.frame.clone());
        } else if let Some(frame) = &exec.produced_frame {
            produced_frames.push(frame.clone());
        }
        if matches!(
            step.as_step(),
            Some(StepRef::AssertLog(_) | StepRef::AssertNoCrash(_) | StepRef::AssertJsError(_))
        ) && caps.logs
        {
            step_result.evidence.push(ArtifactRef::new(
                "log",
                raydo_protocol::artifacts::logcat_file_name(),
            ));
        }
        step_result
            .evidence
            .push(ArtifactRef::new("step", step_artifact.clone()));
        artifacts::write_step(&options.artifacts_dir, &step_result)?;

        // Advance the frame-binding ledger. Only a step that completed can
        // establish the completed frame later assertions must describe.
        if exec.status == Status::Pass {
            if let Some(observation) = &exec.observation {
                last_frame_seq = Some(observation.frame.frame_seq);
                if frame_advancing_step(step)
                    || rebinds_bound_frame(step, bound_frame_seq, observation.frame.frame_seq)
                {
                    bound_frame_seq = Some(observation.frame.frame_seq);
                    bound_is_fast = fast_input_step(step);
                    bound_settle = observation.settle.clone().or_else(|| {
                        observation
                            .input
                            .as_ref()
                            .and_then(|input| input.settle.clone())
                    });
                }
                previous_observation = Some(observation.clone());
            } else if let Some(frame) = &exec.produced_frame {
                last_frame_seq = Some(frame.frame_seq);
                if matches!(step.as_step(), Some(StepRef::Launch(_))) {
                    bound_frame_seq = Some(frame.frame_seq);
                    bound_is_fast = false;
                    bound_settle = exec.settle.clone();
                }
            }
        }

        if exec.status != Status::Pass {
            status = exec.status;
            let code = exec
                .error
                .as_ref()
                .map(|error| error.code)
                .unwrap_or(ErrorCode::Internal);
            failure = Some(FailureClassification {
                code,
                step_index: Some(index),
                summary: format!("step {index} ({}) {}", step.kind(), exec.status),
                error: exec.error.clone().unwrap_or_else(|| {
                    ProtocolError::new(ErrorCode::Internal, format!("step {} failed", step.kind()))
                        .with_hint(
                            "A failing step carried no structured error. Fix the executor; this \
                             is a runner bug, never app behaviour.",
                        )
                }),
            });
        }

        steps.push(step_result);
        if status != Status::Pass {
            notes.push(format!(
                "stopped at step {index} ({}): {}; later steps were not executed",
                step.kind(),
                status
            ));
            break;
        }
    }

    // METRO4/METRO6: the dev-loop state the run ended with, read from the
    // whole log (and symbolicated while Metro is still up). A dev-loop scenario
    // first collects the last step's lines; any run reports an RN error it saw.
    if uses_dev_loop && caps.logs {
        if let Ok(new) = backend.logs_since(last_log_seq) {
            for record in new {
                last_log_seq = last_log_seq.max(record.seq);
                all_logs.push(record);
            }
        }
    }
    let mut parsed = crate::rn_errors::parse_logs_located(&all_logs);
    // What an `assert_js_error` step read from the screen (the dialog may be
    // gone by now): an error newer than a logged bundle failure replaces the one
    // logged before it, as it did in that step; otherwise it completes the same
    // logged error. The screen is read once more when a bundle failure is the
    // latest logged event (it may show a newer JS error), and, with nothing
    // saved, for an error the log gave no frames for or a dev-loop run that
    // logged none.
    let saved = match rn_symbols.take_newer_screen(&all_logs, parsed.js_error_at) {
        Some(newer) => {
            parsed.state.js_error = Some(newer);
            parsed.js_error_at = None;
            true
        }
        None => {
            let logged_seq = parsed.js_error_at.map(|at| all_logs[at].seq);
            let saved = rn_symbols.take_screen(logged_seq);
            let found = saved.is_some();
            if let Some(saved) = saved {
                merge_saved_screen(&mut parsed.state.js_error, saved);
            }
            found
        }
    };
    let wanted = parsed.unreachable_last
        || (!saved
            && match &parsed.state.js_error {
                Some(error) => error.frames.is_empty(),
                None => uses_dev_loop,
            });
    // A deferred backend boots on its first read: never boot a guest only to
    // enrich a failure that came before it.
    if wanted && caps.ui_tree && guest_started {
        if let Ok(observation) = backend.refresh() {
            if observation.binding_violation().is_none() {
                crate::rn_errors::merge_screen(&mut parsed, &observation.tree, &all_logs);
            }
        }
    }
    let mut rn_state = parsed.state;
    if let Some(error) = rn_state.js_error.as_mut() {
        rn_symbols.symbolicate(
            run_symbolicator(&dev_host, &options.artifacts_dir),
            parsed.js_error_at.map(|at| (at, all_logs[at].seq)),
            dev_host.bundle_revision(),
            error,
            Duration::ZERO,
        );
    }

    // METRO3: the dev server never outlives the scenario, pass or fail.
    if dev_host.is_running() {
        notes.push("dev server still running at scenario end; stopped by the runner".to_string());
    }
    dev_host.shutdown();

    // ---- expectation handling --------------------------------------------
    apply_expectation(
        scenario.expectation,
        scenario.expect_error.as_ref(),
        &mut status,
        &mut failure,
        &mut notes,
    );

    // ---- fidelity handling (only relevant to a claim of pass) -------------
    let achieved = backend.fidelity();
    if status == Status::Pass {
        if let Some(required) = options.required_fidelity {
            if !achieved.satisfies(required) {
                status = Status::Unsupported;
                let error = ProtocolError::new(
                    ErrorCode::UnsupportedBackend,
                    format!(
                        "achieved fidelity `{}` does not satisfy required `{}`",
                        achieved.as_str(),
                        required.as_str()
                    ),
                )
                .with_hint("Run on a backend that reaches the required fidelity, or lower `required_fidelity` explicitly.")
                .with_details(serde_json::json!({
                    "required_fidelity": required.as_str(),
                    "achieved_fidelity": achieved.as_str(),
                    "backend": backend.id(),
                }));
                notes.push(format!(
                    "required fidelity `{}` not satisfied by `{}`",
                    required.as_str(),
                    achieved.as_str()
                ));
                failure = Some(FailureClassification {
                    code: ErrorCode::UnsupportedBackend,
                    step_index: None,
                    summary: format!("required fidelity `{}` not reached", required.as_str()),
                    error,
                });
            }
        }
    }

    // ---- hardware renderer fallback (HWFALLBACK) ---------------------------
    // The guest has no window GPU renderer: a window asking for
    // FLAG_HARDWARE_ACCELERATED silently gets software rendering. Keep that
    // fallback, but never silently: one structured note + provenance warning
    // per window, naming the package and the window.
    for (label, id) in &renderer_fallbacks {
        let message = format!(
            "hardware_renderer_fallback: package={} window={label} id={id}: the window asked for \
             FLAG_HARDWARE_ACCELERATED; the guest has no window GPU renderer, so it was painted \
             in software (Canvas.isHardwareAccelerated() is false)",
            manifest.package
        );
        notes.push(message.clone());
        step_warnings.push(serde_json::json!({
            "code": "hardware_renderer_fallback",
            "message": message,
            "package": manifest.package,
            "window": label,
            "window_id": id,
        }));
    }
    for (label, id) in &lost_effects {
        let message = format!(
            "render_effect_lost: package={} window={label} id={id}: {LOST_EFFECT_MESSAGE}",
            manifest.package
        );
        notes.push(message.clone());
        step_warnings.push(serde_json::json!({
            "code": "render_effect_lost",
            "message": message,
            "package": manifest.package,
            "window": label,
            "window_id": id,
        }));
    }

    // ---- coordinate contract note (W58) -----------------------------------
    // Say, in the verdict itself, which space every coordinate in this run is
    // in and where the PNG starts. Without this an agent that reads a tree bound
    // and crops the PNG is off by the status-bar inset (128 px) silently.
    if let Some(frame) = produced_frames
        .iter()
        .find(|frame| frame.display_origin.is_some())
    {
        let origin = frame.display_origin_px();
        let display = frame
            .display_size
            .map(|[w, h]| format!("{w}x{h}"))
            .unwrap_or_else(|| "unknown".to_string());
        notes.push(format!(
            "coordinates: UI-tree bounds, tap x/y, assert_region and assert_screenshot.region_masks are display \
             pixels (display {display}, origin [0,0]); frames/<seq>.png is the display area starting at \
             display_origin [{},{}], so png_y = display_y - {} (frame {} is display {}). Do not compare a tree \
             bound with a PNG pixel without that offset.",
            origin[0],
            origin[1],
            origin[1],
            frame.frame_seq,
            frame.display_rect()
        ));
    }

    // ---- assemble verdict -------------------------------------------------
    let finished_at = clock.now_rfc3339();
    let finished_ms = clock.now_unix_ms();
    let apk_sha256 = manifest.sha256.clone();
    // The pre-run capture, not a second read: the reproducer must replay the
    // scenario the run used.
    let scenario_sha256 = match inputs.scenario.as_ref().and_then(|s| s.sha256.clone()) {
        Some(sha) => sha,
        None => sha256_file(&options.scenario_path)?,
    };
    let isolation = scenario.isolation;
    let display = scenario.display;

    let reproducer = Reproducer::new(
        options.raydo_version.clone(),
        options.apk.display().to_string(),
        apk_sha256.clone(),
        options.scenario_path.display().to_string(),
        scenario_sha256.clone(),
        isolation,
        display,
        achieved,
        backend.protocol_backend(),
    )
    .with_flags(options.flags.clone());

    let mut verdict = Verdict::new(
        status,
        achieved,
        backend.protocol_backend(),
        isolation,
        options.request_id.clone(),
        started_at,
        finished_at,
        AppIdentity {
            path: options.apk.display().to_string(),
            package: Some(manifest.package.clone()),
            sha256: apk_sha256,
        },
        ScenarioIdentity {
            path: options.scenario_path.display().to_string(),
            name: scenario.name.clone(),
            sha256: scenario_sha256,
        },
        reproducer,
    );
    verdict.required_fidelity = options.required_fidelity;
    verdict.session_id = session_id.clone();
    verdict.steps = steps.clone();
    verdict.captures = captures;
    verdict.failure = failure;
    if launch_translated == Some(true) {
        let abi_label = launch_abi.as_deref().unwrap_or("arm64-v8a");
        notes.push(format!(
            "abi: ran {abi_label} via arm64 native-bridge translation (translated: true)"
        ));
    }
    verdict.notes = notes;
    verdict.rn = (!rn_state.is_empty()).then_some(rn_state);
    verdict.abi = launch_abi;
    verdict.translated = launch_translated;

    // PROVENANCE: which inputs produced this verdict. The block is built here,
    // not in the CLI, so every front door (CLI, `raydo serve`, MCP) and every
    // direct `raydo_verify::verify` caller writes the same fields into
    // `verdict.json`: absolute scenario/APK paths with their digests, the
    // engine, the achieved fidelity and structured warnings. A relative path
    // or a missing digest is exactly how an older scenario ran against a stale
    // APK and returned `pass` without saying so (feedback 2026-11-14).
    let mut provenance = inputs.block(&options.engine, achieved);
    if let Some(object) = provenance.as_object_mut() {
        object.insert(
            "scenario_engine".to_string(),
            serde_json::json!(scenario.engine.as_str()),
        );
        if let Some(split_report) = &options.split_report {
            object.insert("splits".to_string(), split_report.clone());
        } else if !options.splits.is_empty() {
            object.insert(
                "splits".to_string(),
                serde_json::json!({
                    "paths": options
                        .splits
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>(),
                }),
            );
        }
    }
    for warning in &options.warnings {
        raydo_protocol::provenance::push_warning(&mut provenance, warning.clone());
    }
    // REL3H2: the same `INPUT_UNHANDLED` records the step JSONs carry, so a
    // reader of `verdict.json` alone sees that an input was not handled. They
    // are facts about the run, never a status: the step's own result decides.
    for warning in &step_warnings {
        raydo_protocol::provenance::push_warning(&mut provenance, warning.clone());
    }
    // LOW review finding: an input rewritten while the run was in flight is
    // never silent. The status stays exactly as measured (the warning is a
    // fact, not a failure), but the envelope, `verdict.json` and the summary
    // line all say the file on disk is no longer the bytes that were judged.
    for warning in inputs.changed_warnings() {
        raydo_protocol::provenance::push_warning(&mut provenance, warning);
    }
    verdict.provenance = Some(provenance);

    // ---- events / logs / resources ---------------------------------------
    let events = build_events(&produced_frames, &all_logs, session_id.as_deref());
    let mut resources = ResourceReport {
        wall_ms: finished_ms.saturating_sub(started_ms),
        cpu_ms: None,
        peak_rss_bytes: peak_rss_bytes(),
        memory_mib: None,
        frames_captured: produced_frames.len() as u64,
        events: events.len() as u64,
        sessions: u32::from(session_id.is_some()),
        steps: steps.len() as u32,
    };
    if let Some(peak) = resources.peak_rss_bytes {
        resources.memory_mib = Some(peak / (1024 * 1024));
    }
    verdict.resources = resources.clone();

    artifacts::write_logcat(&options.artifacts_dir, &all_logs)?;
    artifacts::write_events(&options.artifacts_dir, &events)?;
    artifacts::write_resources(&options.artifacts_dir, &resources)?;
    artifacts::write_reproducer(&options.artifacts_dir, &verdict.reproducer)?;

    // ---- ARTGC: bounded artifacts ---------------------------------------
    // The verdict and every step are on disk, so retention can see exactly what
    // the run declares. Only a pass is ever pruned (the decision is a pure
    // function of the status, `crate::retention::decision`), and nothing a
    // retained report names is deleted. The note is part of the verdict so an
    // agent reading only `verdict.json` knows what an absent frame means.
    let (keep_mode, keep_warning) = crate::retention::KeepArtifacts::from_env();
    // `none-on-pass` removes frames, so the verdict must stop declaring them
    // before it is written. A report never names a file retention removes.
    if crate::retention::decision(status, keep_mode) == crate::retention::Decision::PruneAllFrames {
        let stripped = crate::retention::strip_frame_evidence(&mut verdict);
        if stripped > 0 {
            verdict.notes.push(format!(
                "artifacts: `{keep_mode}` dropped {stripped} frame declaration(s) and every frame;                  trees, logs and assertion results are the evidence for this pass"
            ));
        }
    }
    artifacts::write_verdict(&options.artifacts_dir, &verdict)?;
    let retention = crate::retention::apply_with_warning(
        &options.artifacts_dir,
        keep_mode,
        status,
        &verdict,
        keep_warning.clone(),
    )?;
    if let Some(warning) = keep_warning {
        verdict
            .notes
            .push(format!("artifacts: {warning}; using `{keep_mode}`"));
    }
    verdict.notes.push(format!(
        "artifacts: {} ({}): {} file(s) / {:.1} MiB kept, {} file(s) / {:.1} MiB pruned; see {}",
        retention.mode,
        retention.decision,
        retention.kept_files,
        retention.kept_bytes as f64 / (1024.0 * 1024.0),
        retention.pruned_files,
        retention.pruned_bytes as f64 / (1024.0 * 1024.0),
        crate::retention::RETENTION_JSON
    ));
    artifacts::write_verdict(&options.artifacts_dir, &verdict)?;

    // Validate *after* retention: a pruned directory that no longer backs its
    // own verdict would be an invalid pass, and this is where that shows up.
    let artifact_validation = raydo_protocol::validate_artifacts_dir(&options.artifacts_dir);
    // Report only capabilities the backend actually has. A step that was
    // reported `unsupported` must not inflate `capabilities_used`.
    let available = caps.names();
    let capabilities_used: Vec<String> = capabilities_used
        .into_iter()
        .filter(|name| available.contains(&name.as_str()))
        .collect();

    Ok(RunOutcome {
        verdict,
        artifact_validation,
        capabilities_used,
        retention: Some(retention),
    })
}

/// Apply the scenario's `expectation` to the observed status.
///
/// The hard rule is: a scenario that declares `fail`/`non_pass` must never be
/// reported as `pass`. If it is, the runner itself is broken and this returns a
/// harness failure instead.
fn apply_expectation(
    expectation: Expectation,
    expect_error: Option<&ExpectedError>,
    status: &mut Status,
    failure: &mut Option<FailureClassification>,
    notes: &mut Vec<String>,
) {
    match expectation {
        Expectation::Pass => {
            if *status != Status::Pass {
                notes.push(format!(
                    "scenario expected `pass`, engine produced `{}` — result is a truthful partial",
                    status
                ));
            }
        }
        Expectation::NonPass => {
            if *status == Status::Pass {
                let error = ProtocolError::new(
                    ErrorCode::Internal,
                    "a non_pass scenario produced status=pass; the runner is broken".to_string(),
                )
                .with_hint("This is a harness failure, not a successful test. Inspect the scenario and the backend.");
                notes.push("non_pass expectation was violated by a pass".to_string());
                *status = Status::Error;
                *failure = Some(FailureClassification {
                    code: ErrorCode::Internal,
                    step_index: None,
                    summary: "non_pass scenario produced a pass".to_string(),
                    error,
                });
            }
        }
        Expectation::Fail => {
            if *status == Status::Pass {
                let error = ProtocolError::new(
                    ErrorCode::Internal,
                    "a fail-expected negative scenario produced status=pass; false pass prevented"
                        .to_string(),
                )
                .with_hint("This is a harness failure, never a successful test. The assertions or the backend are wrong.");
                notes.push("fail expectation was violated by a pass".to_string());
                *status = Status::Error;
                *failure = Some(FailureClassification {
                    code: ErrorCode::Internal,
                    step_index: None,
                    summary: "fail-expected scenario produced a pass".to_string(),
                    error,
                });
            } else if *status != Status::Fail {
                notes.push(format!(
                    "scenario expected `fail` but engine produced `{}` (assertions were not reached or not executable)",
                    status
                ));
            }
        }
        Expectation::Unsupported => {
            if *status == Status::Pass {
                let error = ProtocolError::new(
                    ErrorCode::Internal,
                    "an unsupported-expected scenario produced status=pass; the engine claimed a capability the scenario says it lacks".to_string(),
                )
                .with_hint("This is a harness or capability-reporting failure, never a successful test. Check the module/profile the scenario names and the assertion that passed.");
                notes.push("unsupported expectation was violated by a pass".to_string());
                *status = Status::Error;
                *failure = Some(FailureClassification {
                    code: ErrorCode::Internal,
                    step_index: None,
                    summary: "unsupported-expected scenario produced a pass".to_string(),
                    error,
                });
            } else if *status != Status::Unsupported {
                notes.push(format!(
                    "scenario expected `unsupported` but engine produced `{}`; see expectation_reason for the gap it declares",
                    status
                ));
            }
        }
    }
    // SE2b: a negative that declares the failure it expects must produce
    // exactly that failure. "It went red somehow" is not proof: a control that
    // fails for another reason (an unapplied settle rule, a stale frame, a
    // harness timeout) would look green while proving nothing.
    let Some(expected) = expect_error else {
        return;
    };
    if *status == Status::Pass {
        // The `fail`/`non_pass` branches above already converted a pass into a
        // harness error; nothing to pin.
        return;
    }
    let actual_code = failure.as_ref().map(|failure| failure.code.as_str());
    let actual_reason = failure.as_ref().and_then(|failure| {
        failure
            .error
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(serde_json::Value::as_str)
    });
    let code_matches = actual_code == Some(expected.code.as_str());
    let reason_matches = expected
        .reason
        .as_deref()
        .map(|reason| actual_reason == Some(reason))
        .unwrap_or(true);
    if code_matches && reason_matches {
        notes.push(format!(
            "negative control failed exactly as declared ({} / {:?})",
            expected.code, expected.reason
        ));
        return;
    }
    let detail = format!(
        "the scenario declares `expect_error: {{code: {}, reason: {:?}}}` but the run failed with \
         code {:?} / reason {:?}; a negative that fails for another reason proves nothing",
        expected.code, expected.reason, actual_code, actual_reason
    );
    let error = ProtocolError::new(ErrorCode::Internal, detail.clone())
        .with_hint("Fix the scenario or the rule it is meant to exercise. Do not widen expect_error to accept this failure.")
        .with_details(serde_json::json!({
            "reason": "negative_expectation_mismatch",
            "expected": {"code": expected.code, "reason": expected.reason},
            "actual": {"code": actual_code, "reason": actual_reason},
        }));
    notes.push("negative_expectation_mismatch".to_string());
    *status = Status::Error;
    *failure = Some(FailureClassification {
        code: ErrorCode::Internal,
        step_index: failure.as_ref().and_then(|failure| failure.step_index),
        summary: detail,
        error,
    });
}

/// REL3A: one observation's settle rule, scoped and never sticky.
///
/// `Backend::set_observation_settle` is session state: if the executor left it
/// at `content`, every later observation (`capture`, a pixel assertion, the next
/// action's frame) would inherit a rule it never asked for. A content-settled
/// frame is not pixel evidence, so that leak is a false pass. The guard sets the
/// rule for one call and restores `strict` on **every** exit path, including an
/// early `return` or a panic in the observation.
struct ObservationScope<'a> {
    backend: &'a mut dyn Backend,
}

impl<'a> ObservationScope<'a> {
    fn new(backend: &'a mut dyn Backend, mode: ObservationSettle) -> Self {
        backend.set_observation_settle(mode);
        Self { backend }
    }

    fn backend(&mut self) -> &mut dyn Backend {
        self.backend
    }
}

impl Drop for ObservationScope<'_> {
    fn drop(&mut self) {
        self.backend
            .set_observation_settle(ObservationSettle::Strict);
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_step(
    backend: &mut dyn Backend,
    caps: Capabilities,
    manifest: &crate::backend::ManifestInfo,
    step: &Step,
    apk: &std::path::Path,
    splits: &[PathBuf],
    scenario: &Scenario,
    scenario_path: &Path,
    cause_id: &str,
    since_logs: &[LogRecord],
    all_logs: &[LogRecord],
    log_failure: Option<&BackendError>,
    crashed: Option<&CrashRecord>,
    previous: Option<&SessionObservation>,
    bound_frame_seq: Option<u64>,
    last_frame_seq: Option<u64>,
    capabilities_used: &mut BTreeSet<String>,
    dev_host: &mut crate::dev_server::DevServerHost,
    tree_marks: &mut BTreeMap<String, usize>,
    js_evidence: Option<JsEvidence>,
) -> StepExec {
    let Some(step_ref) = step.as_step() else {
        return StepExec::unsupported(Capability::StaticManifest, "step has no recognised kind");
    };
    // REL3A: the observation settle rule is scoped to the observation loops
    // below. A step that does not observe (launch, capture, reset, a pixel
    // assertion) starts from the strict rule, so a previous `wait_for` content
    // fallback can never leak into its pixels.
    backend.set_observation_settle(ObservationSettle::Strict);
    match step_ref {
        StepRef::Launch(launch) => {
            capabilities_used.insert(Capability::Launch.as_str().to_string());
            if !caps.launch {
                return StepExec::unsupported(
                    Capability::Launch,
                    "the backend cannot boot an application process",
                );
            }
            if let Some(failure) = static_launch_assertion(manifest, launch) {
                return failure;
            }
            // Hand the backend the expanded component (`pkg/.Cls` -> `pkg.Cls`),
            // not the shorthand: engines that resolve the class themselves must
            // not each re-implement Android's name expansion.
            let activity = match &launch.activity {
                Some(activity) => crate::backend::resolve_component(&manifest.package, activity)
                    .or_else(|| Some(activity.clone())),
                None => manifest.launcher_activity.clone(),
            };
            backend.set_settle_timeout(launch.settle_timeout_ms);
            let request = LaunchRequest {
                apk: apk.to_path_buf(),
                splits: splits.to_vec(),
                activity,
                intent_action: launch.intent_action.clone(),
                data: launch.data.clone(),
                extras: launch.extras.clone(),
                clear_state: launch.clear_state,
                isolation: scenario.isolation,
                display: scenario.display,
                cause_id: cause_id.to_string(),
                settle: launch.settle.unwrap_or_default(),
            };
            match backend.launch(&request) {
                Ok(outcome) => {
                    let mut exec = StepExec::pass();
                    exec.produced_frame = outcome.frame.clone();
                    exec.session = Some(outcome.session_id.clone());
                    exec.launch_abi = outcome
                        .detail
                        .get("abi")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string);
                    exec.launch_translated = outcome
                        .detail
                        .get("translated")
                        .and_then(serde_json::Value::as_bool);
                    // SE2: the launch's settle record travels with the frame
                    // binding so a pixel assertion on a content-launched frame
                    // fails closed.
                    exec.settle = outcome.detail.get("settle").cloned().filter(|settle| {
                        settle.get("mode").and_then(serde_json::Value::as_str) == Some("content")
                    });
                    if let Some(record) = outcome.crashed {
                        let error = BackendError::Crash {
                            exception: record.exception.clone(),
                            message: record.message.clone(),
                            stack: record.stack.clone(),
                            fatal: record.fatal,
                        };
                        exec.status = error.status();
                        exec.error = Some(error.to_protocol_error());
                    }
                    exec.observation = None;
                    exec.launch_called = true;
                    exec
                }
                Err(error) => {
                    let mut exec = StepExec::backend_error(&error, backend.id(), "launch");
                    exec.launch_called = true;
                    exec
                }
            }
        }
        StepRef::WaitFor(wait) => {
            capabilities_used.insert(Capability::UiTree.as_str().to_string());
            if !caps.ui_tree {
                return StepExec::unsupported(
                    Capability::UiTree,
                    "the backend cannot observe a UI tree",
                );
            }
            // W17 measured the old behaviour: one `observe()` and a return in
            // ~1 ms even though the scenario asked for a 15 s wait. Poll a
            // *fresh* traversal until the condition holds or the deadline
            // passes. The first attempt is immediate; later attempts are
            // paced, and the failure is a structured TIMEOUT.
            let timeout = Duration::from_millis(wait.timeout_ms);
            let started = Instant::now();
            // Each poll is a fresh traversal and, on ART, a stored frame. Back
            // off so a long timeout cannot exhaust the guest's buffer pool: a
            // 15 s wait makes ~19 observations, not 600.
            let mut interval = Duration::from_millis(WAIT_FOR_POLL_INTERVAL_MS);
            let mut polls = 0u64;
            // REL3A: the settle rule this wait asks each poll for. `None` is the
            // documented default for a wait (auto): strict first, then the
            // content-stable rule once strict has proven it cannot settle.
            let requested = ObservationSettle::from_step(wait.settle);
            let mut fell_back_from: Option<&'static str> = None;
            let mut settle_wait_ms = 0u64;
            // Assigned on every successful poll before it can be read; the
            // initialiser only exists so the timeout branch can move it.
            #[allow(unused_assignments)]
            let mut last: Option<SessionObservation> = None;
            // A poll whose strict settle timed out (the screen was still
            // changing, e.g. an RN splash) is "not yet", not the step's
            // verdict: keep polling until the wait_for deadline. Nothing an
            // unsettled poll saw can satisfy the condition, so this is never
            // more permissive; if the deadline expires while the screen is
            // still unsettled, that settle TIMEOUT (with its evidence) is the
            // step's result.
            let mut unsettled: Option<BackendError> = None;
            // REL3A §2: a content verdict is a *stability* claim, so one sample
            // is never enough. The condition must hold on two consecutive
            // content-settled observations at least one content window apart
            // (explicit `settle: content` and the automatic fallback alike)
            // before the step may pass. A poll that is not satisfied (or never
            // settled) clears the pending confirmation.
            let content_window = Duration::from_millis(crate::settle::content_window_ms(None));
            let mut content_confirmation: Option<Instant> = None;
            let mut poll_log_seq = all_logs.last().map(|record| record.seq).unwrap_or(0);
            loop {
                polls += 1;
                if caps.logs {
                    match backend.logs_since(poll_log_seq) {
                        Ok(records) => {
                            for record in records {
                                poll_log_seq = poll_log_seq.max(record.seq);
                            }
                        }
                        Err(error)
                            if matches!(
                                error.code(),
                                ErrorCode::AppCrashed
                                    | ErrorCode::GuestExited
                                    | ErrorCode::SeccompUnavailable
                                    | ErrorCode::HostPanic
                                    | ErrorCode::HostMemoryLimit
                                    | ErrorCode::HostDiskFull
                                    | ErrorCode::ZygoteDead
                            ) =>
                        {
                            return StepExec::backend_error(&error, backend.id(), "wait_for");
                        }
                        Err(_) => {}
                    }
                }
                let mode = match requested {
                    Some(mode) => mode,
                    None if fell_back_from.is_some() => ObservationSettle::Content,
                    None => ObservationSettle::Strict,
                };
                // P12b: the step's own settle budget, applied (and reset) for
                // this observation. A previous step's budget must never leak.
                backend.set_settle_timeout(wait.settle_timeout_ms);
                // REL3A: the rule is scoped to this one observation; the guard
                // restores strict on every exit path.
                let mut scope = ObservationScope::new(backend, mode);
                let backend = scope.backend();
                let attempt_started = Instant::now();
                match backend.refresh() {
                    Err(error) if is_settle_timeout(&error) => {
                        settle_wait_ms += attempt_started.elapsed().as_millis() as u64;
                        content_confirmation = None;
                        if requested.is_none() && mode == ObservationSettle::Strict {
                            // REL3A: strict settle cannot settle this screen (an
                            // endless animation). The tree content may still be
                            // stable, which is exactly what the content rule
                            // measures; try it at once instead of burning the
                            // rest of the deadline on a rule that cannot win.
                            fell_back_from = Some(ObservationSettle::Strict.as_str());
                            continue;
                        }
                        unsettled = Some(error);
                    }
                    Ok(observation) => {
                        unsettled = None;
                        if let Some(record) = &observation.crashed {
                            let error = BackendError::Crash {
                                exception: record.exception.clone(),
                                message: record.message.clone(),
                                stack: record.stack.clone(),
                                fatal: record.fatal,
                            };
                            return StepExec::backend_error(&error, backend.id(), "wait_for");
                        }
                        if let Some(failure) = observation_binding_error(backend.id(), &observation)
                        {
                            return failure;
                        }
                        // Only an *explicit* `settle: content` is checked against the
                        // record: an auto fallback reports whatever the backend
                        // proved (a backend that reports no records still returns a
                        // settled observation or an error, which is its contract),
                        // while a step that named the rule must see it applied.
                        if let Some(failure) = settled_observation_error(
                            "wait_for",
                            &observation,
                            mode,
                            requested.is_some(),
                        ) {
                            return failure;
                        }
                        if let Some(failure) = meaningful_error(&observation) {
                            return failure;
                        }
                        let matched = observation.tree.find_one(&wait.selector).cloned();
                        let satisfied = matched.as_ref().is_some_and(|node| {
                            !wait.require_visible || (node.visible && !node.occluded)
                        });
                        let settle_record = settle_record_of(
                            &observation,
                            mode,
                            settle_wait_ms + attempt_started.elapsed().as_millis() as u64,
                            fell_back_from,
                        );
                        let observed_at = Instant::now();
                        last = Some(observation);
                        if satisfied {
                            let confirmed = mode != ObservationSettle::Content
                                || content_confirmation.is_some_and(|first| {
                                    observed_at.duration_since(first) >= content_window
                                });
                            if confirmed {
                                let mut exec = StepExec::pass();
                                exec.observation = last;
                                exec.settle = settle_record;
                                return exec;
                            }
                            // The first content-settled observation that holds:
                            // remember when it was seen and wait for the second.
                            content_confirmation.get_or_insert(observed_at);
                        } else {
                            content_confirmation = None;
                        }
                    }
                    Err(error) => {
                        return StepExec::backend_error(&error, backend.id(), "wait_for");
                    }
                }
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    if let Some(error) = unsettled.take() {
                        return StepExec::backend_error(&error, backend.id(), "wait_for");
                    }
                    // A selector that matches only a node the user cannot see is
                    // the GR2 W4 false-pass class: say so by name (bounds and
                    // visible rect), instead of a bare timeout over "no match".
                    let offscreen = last
                        .as_ref()
                        .and_then(|observation| observation.tree.find_invisible(&wait.selector))
                        .map(|node| {
                            serde_json::json!({
                                "node_id": node.id,
                                "text": node.text,
                                "content_desc": node.content_desc,
                                "class": node.class,
                                "bounds": node.bounds.to_string(),
                                "visible_bounds": node.visible_bounds.map(|b| b.to_string()),
                                "window": node.window,
                            })
                        });
                    let mut exec = StepExec::failed(assertions::element_missing(
                        "wait_for",
                        &wait.selector,
                        last.as_ref(),
                    ));
                    exec.status = Status::Timeout;
                    exec.settle = Some(crate::settle::observation_settle_record(
                        requested.unwrap_or(ObservationSettle::Content),
                        false,
                        settle_wait_ms,
                        crate::settle::SETTLE_REASON_UNSETTLED,
                    ));
                    exec.error = Some(
                        ProtocolError::new(
                            ErrorCode::Timeout,
                            format!(
                                "wait_for timed out after {} ms: selector {} did not satisfy the condition (require_visible={}){}{}",
                                wait.timeout_ms, wait.selector, wait.require_visible,
                                offscreen.as_ref().map_or_else(String::new, |node| format!(
                                    "; it DID match a node that is not visible to the user (bounds {}, visible_bounds {}) — scroll it into view first",
                                    node.get("bounds").and_then(serde_json::Value::as_str).unwrap_or("?"),
                                    node.get("visible_bounds").and_then(serde_json::Value::as_str).unwrap_or("<none>"),
                                )),
                                if content_confirmation.is_some() {
                                    "; it DID match on a content-settled observation, but the content verdict needs a second settled observation at least one window later before it may pass"
                                } else {
                                    ""
                                },
                            ),
                        )
                        .with_hint(
                            "The live tree kept being re-traversed until the deadline. Increase \
                             `timeout_ms` if the app is genuinely slow, or fix the selector/state; \
                             a timeout is a structured failure, never a pass. The step's `settle` \
                             record names the rule(s) it asked for and why each observation failed.",
                        )
                        .with_details(serde_json::json!({
                            "timeout_ms": wait.timeout_ms,
                            "elapsed_ms": elapsed.as_millis() as u64,
                            "polls": polls,
                            "require_visible": wait.require_visible,
                            "selector": wait.selector,
                            "offscreen_match": offscreen,
                            "content_confirmation_pending": content_confirmation.is_some(),
                            "settle": exec.settle,
                            "last_frame_seq": last.as_ref().map(|observation| observation.frame.frame_seq),
                        })),
                    );
                    exec.observation = last;
                    return exec;
                }
                let remaining = timeout.saturating_sub(elapsed);
                if remaining.is_zero() {
                    continue;
                }
                std::thread::sleep(interval.min(remaining));
                interval = (interval * 2).min(Duration::from_millis(WAIT_FOR_MAX_POLL_INTERVAL_MS));
            }
        }
        StepRef::Tap(tap) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(Capability::Input, "the backend cannot deliver tap");
            }
            backend.set_settle_timeout(tap.settle_timeout_ms);
            backend.set_input_settle(matches!(tap.settle, Some(StepSettle::Fast)));
            backend.set_input_content_settle(matches!(tap.settle, Some(StepSettle::Content)));
            let action = InputAction::Tap {
                selector: tap.selector.clone(),
                x: tap.x,
                y: tap.y,
            };
            input_step(
                backend,
                &action,
                caps,
                previous,
                last_frame_seq,
                tap.expect_change,
            )
        }
        StepRef::LongPress(press) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(
                    Capability::Input,
                    "the backend cannot deliver a long press",
                );
            }
            backend.set_settle_timeout(press.settle_timeout_ms);
            backend.set_input_settle(matches!(press.settle, Some(StepSettle::Fast)));
            backend.set_input_content_settle(matches!(press.settle, Some(StepSettle::Content)));
            let action = InputAction::LongPress {
                selector: press.selector.clone(),
                x: press.x,
                y: press.y,
                duration_ms: press.duration_ms.clamp(1, 30_000),
            };
            input_step(backend, &action, caps, previous, last_frame_seq, None)
        }
        StepRef::Swipe(swipe) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(
                    Capability::Input,
                    "the backend cannot deliver a swipe/scroll gesture",
                );
            }
            backend.set_settle_timeout(swipe.settle_timeout_ms);
            backend.set_input_settle(matches!(swipe.settle, Some(StepSettle::Fast)));
            backend.set_input_content_settle(matches!(swipe.settle, Some(StepSettle::Content)));
            let (from, to) = match swipe_endpoints(
                backend,
                swipe.from,
                swipe.to,
                swipe.direction,
                swipe.distance,
            ) {
                Ok(points) => points,
                Err(error) => return StepExec::backend_error(&error, backend.id(), "swipe"),
            };
            let action = InputAction::Swipe {
                from: (from.0.round() as i32, from.1.round() as i32),
                to: (to.0.round() as i32, to.1.round() as i32),
                duration_ms: swipe_duration(swipe.duration_ms, swipe.fling),
                hold_ms: swipe.hold_ms.unwrap_or(0).min(30_000),
                fling: swipe.fling,
            };
            input_step(backend, &action, caps, previous, last_frame_seq, None)
        }
        StepRef::ScrollUntil(scroll) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(
                    Capability::Input,
                    "the backend cannot deliver a scroll_until search",
                );
            }
            // A found node is only ever reported from a settled traversal, so
            // the search always runs under the strict rule.
            backend.set_settle_timeout(scroll.settle_timeout_ms);
            backend.set_input_settle(false);
            backend.set_input_content_settle(false);
            let (from, to) = match swipe_endpoints(
                backend,
                scroll.from,
                scroll.to,
                scroll.direction,
                scroll.distance,
            ) {
                Ok(points) => points,
                Err(error) => return StepExec::backend_error(&error, backend.id(), "scroll_until"),
            };
            let max_attempts = scroll
                .max_attempts
                .unwrap_or(if scroll.fling { 10 } else { 6 })
                .clamp(1, 50);
            scroll_until_step(
                backend,
                &scroll.selector,
                from,
                to,
                swipe_duration(scroll.duration_ms, scroll.fling),
                scroll.fling,
                max_attempts,
                last_frame_seq,
            )
        }
        StepRef::Type(ty) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(Capability::Input, "the backend cannot deliver type");
            }
            backend.set_settle_timeout(ty.settle_timeout_ms);
            backend.set_input_settle(matches!(ty.settle, Some(StepSettle::Fast)));
            backend.set_input_content_settle(matches!(ty.settle, Some(StepSettle::Content)));
            let action = InputAction::Type {
                selector: ty.selector.clone(),
                text: ty.text.clone(),
                clear: ty.clear,
            };
            input_step(backend, &action, caps, previous, last_frame_seq, None)
        }
        StepRef::Key(key) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(Capability::Input, "the backend cannot deliver key");
            }
            backend.set_settle_timeout(key.settle_timeout_ms);
            backend.set_input_settle(matches!(key.settle, Some(StepSettle::Fast)));
            backend.set_input_content_settle(matches!(key.settle, Some(StepSettle::Content)));
            input_step(
                backend,
                &InputAction::Key(key.key),
                caps,
                previous,
                last_frame_seq,
                None,
            )
        }
        StepRef::Back(_) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(Capability::Input, "the backend cannot deliver back");
            }
            // A scenario `back` has no settle field: it is always strict, and a
            // previous `settle: fast` input must not leak into it.
            backend.set_input_settle(false);
            input_step(
                backend,
                &InputAction::Back,
                caps,
                previous,
                last_frame_seq,
                None,
            )
        }
        StepRef::Rotate(rotate) => {
            capabilities_used.insert(Capability::Input.as_str().to_string());
            if !caps.input {
                return StepExec::unsupported(Capability::Input, "the backend cannot rotate");
            }
            backend.set_input_settle(false);
            input_step(
                backend,
                &InputAction::Rotate(rotate.orientation),
                caps,
                previous,
                last_frame_seq,
                None,
            )
        }
        StepRef::AssertText(assertion) => {
            capabilities_used.insert(Capability::UiTree.as_str().to_string());
            if !caps.ui_tree {
                return StepExec::unsupported(
                    Capability::UiTree,
                    "the backend cannot observe a UI tree",
                );
            }
            // REL3A: `assert_text` honours `timeout_ms` and `settle` like every
            // other observation step (before this it read the bound frame once
            // and returned ~1 ms after an action whose effect was still loading).
            // An assertion has no separate settle budget: it resets the previous
            // step's `settle_timeout_ms` so a tap's budget can never leak in, and
            // its own `timeout_ms` bounds the whole wait.
            backend.set_settle_timeout(None);
            observation_assertion(
                backend,
                |observation| eval_text(assertion, observation),
                "assert_text",
                bound_frame_seq,
                assertion.timeout_ms,
                assertion.settle,
            )
        }
        StepRef::AssertVisible(assertion) => {
            capabilities_used.insert(Capability::UiTree.as_str().to_string());
            if !caps.ui_tree {
                return StepExec::unsupported(
                    Capability::UiTree,
                    "the backend cannot observe a UI tree",
                );
            }
            backend.set_settle_timeout(None);
            observation_assertion(
                backend,
                |observation| eval_visible(assertion, observation),
                "assert_visible",
                bound_frame_seq,
                assertion.timeout_ms,
                assertion.settle,
            )
        }
        StepRef::AssertNotVisible(assertion) => {
            capabilities_used.insert(Capability::UiTree.as_str().to_string());
            if !caps.ui_tree {
                return StepExec::unsupported(
                    Capability::UiTree,
                    "the backend cannot observe a UI tree",
                );
            }
            backend.set_settle_timeout(None);
            observation_assertion(
                backend,
                |observation| eval_not_visible(assertion, observation),
                "assert_not_visible",
                bound_frame_seq,
                assertion.timeout_ms,
                assertion.settle,
            )
        }
        StepRef::AssertState(assertion) => {
            capabilities_used.insert(Capability::UiTree.as_str().to_string());
            if !caps.ui_tree {
                return StepExec::unsupported(
                    Capability::UiTree,
                    "the backend cannot observe a UI tree",
                );
            }
            backend.set_settle_timeout(None);
            observation_assertion(
                backend,
                |observation| eval_state(assertion, observation),
                "assert_state",
                bound_frame_seq,
                assertion.timeout_ms,
                assertion.settle,
            )
        }
        StepRef::AssertLog(assertion) => {
            capabilities_used.insert(Capability::Logs.as_str().to_string());
            if !caps.logs {
                return StepExec::unsupported(Capability::Logs, "the backend cannot expose logs");
            }
            // A refused log stream (untrusted run: guest-asserted logs cannot
            // justify a pass) is the failure, not "no line matched".
            if let Some(error) = log_failure {
                return StepExec::failed_backend(error);
            }
            let scoped: &[LogRecord] = if assertion.since_previous_step {
                since_logs
            } else {
                all_logs
            };
            let evaluated = eval_log(assertion, scoped);
            if evaluated.result.passed {
                StepExec::passed_assertion(evaluated)
            } else {
                StepExec::failed(evaluated)
            }
        }
        StepRef::AssertNoCrash(_) => {
            capabilities_used.insert(Capability::CrashReports.as_str().to_string());
            if !caps.crash_reports {
                return StepExec::unsupported(
                    Capability::CrashReports,
                    "the backend cannot report crash/ANR state",
                );
            }
            let evaluated = eval_no_crash(crashed);
            if evaluated.result.passed {
                StepExec::passed_assertion(evaluated)
            } else {
                StepExec::failed(evaluated)
            }
        }
        StepRef::AssertRegion(assertion) => {
            capabilities_used.insert(Capability::Screenshot.as_str().to_string());
            if !caps.screenshot {
                return StepExec::unsupported(
                    Capability::Screenshot,
                    "the backend cannot capture a frame for a region assertion",
                );
            }
            // A region assertion always needs new pixels: the executor's
            // certainty rule. It is host-observed and therefore allowed on an
            // untrusted APK run.
            match backend.capture() {
                Ok(observation) => {
                    if let Some(failure) = observation_binding_error(backend.id(), &observation) {
                        return failure;
                    }
                    if let Some(failure) = meaningful_error(&observation) {
                        return failure;
                    }
                    let evaluated = eval_region(assertion, &observation, scenario_path);
                    let mut exec = if evaluated.result.passed {
                        StepExec::passed_assertion(evaluated)
                    } else {
                        StepExec::failed(evaluated)
                    };
                    exec.observation = Some(observation);
                    exec
                }
                Err(error) => StepExec::backend_error(&error, backend.id(), "assert_region"),
            }
        }
        StepRef::AssertScreenshot(assertion) => {
            capabilities_used.insert(Capability::Screenshot.as_str().to_string());
            if !caps.screenshot {
                return StepExec::unsupported(
                    Capability::Screenshot,
                    "the backend cannot capture a frame for screenshot comparison",
                );
            }
            match backend.capture() {
                Ok(observation) => {
                    if let Some(failure) = observation_binding_error(backend.id(), &observation) {
                        return failure;
                    }
                    if let Some(failure) = meaningful_error(&observation) {
                        return failure;
                    }
                    let evaluated = eval_screenshot(assertion, &observation, scenario_path);
                    let mut exec = if evaluated.result.passed {
                        StepExec::passed_assertion(evaluated)
                    } else {
                        StepExec::failed(evaluated)
                    };
                    exec.observation = Some(observation);
                    exec
                }
                Err(error) => StepExec::backend_error(&error, backend.id(), "assert_screenshot"),
            }
        }
        StepRef::AssertWindows(assertion) => {
            capabilities_used.insert(Capability::UiTree.as_str().to_string());
            if !caps.ui_tree {
                return StepExec::unsupported(
                    Capability::UiTree,
                    "the backend cannot observe a UI tree, so it cannot report the window stack",
                );
            }
            observation_assertion(
                backend,
                |observation| eval_windows(assertion, observation),
                "assert_windows",
                bound_frame_seq,
                // `assert_windows` has no `timeout_ms`: it describes the frame
                // the previous step left behind. (NET4 gave the text/state
                // assertions a real wait; this one keeps the single sample.)
                None,
                None,
            )
        }
        StepRef::Capture(capture) => {
            capabilities_used.insert(Capability::Screenshot.as_str().to_string());
            if !caps.screenshot {
                return StepExec::unsupported(
                    Capability::Screenshot,
                    "the backend cannot capture frames",
                );
            }
            backend.set_settle_timeout(capture.settle_timeout_ms);
            let mode = match capture.settle {
                Some(StepSettle::Content) => ObservationSettle::Content,
                _ => ObservationSettle::Strict,
            };
            let captured = {
                let mut scope = ObservationScope::new(backend, mode);
                scope.backend().capture()
            };
            match captured {
                Ok(observation) => {
                    if let Some(failure) = observation_binding_error(backend.id(), &observation) {
                        return failure;
                    }
                    if capture.fresh {
                        if let Some(previous_seq) = last_frame_seq {
                            if observation.frame.frame_seq <= previous_seq {
                                return no_fresh_frame_failure(
                                    previous_seq,
                                    &observation,
                                    "capture",
                                );
                            }
                        }
                    } else if let Some(bound) = bound_frame_seq {
                        if observation.frame.frame_seq != bound {
                            return frame_binding_failure(bound, &observation);
                        }
                    }
                    let mut exec = StepExec::pass();
                    exec.observation = Some(observation);
                    exec
                }
                Err(error) => StepExec::backend_error(&error, backend.id(), "capture"),
            }
        }
        StepRef::Reset(reset_step) => {
            capabilities_used.insert(Capability::Reset.as_str().to_string());
            if !caps.reset {
                return StepExec::unsupported(Capability::Reset, "the backend cannot reset state");
            }
            backend.set_settle_timeout(reset_step.settle_timeout_ms);
            match backend.reset(reset_step.scope) {
                Ok(()) => {
                    let mut exec = StepExec::pass();
                    match observe_new_state(backend) {
                        Ok(observation) => exec.observation = observation,
                        Err(failure) => return failure,
                    }
                    exec
                }
                Err(error) => StepExec::backend_error(&error, backend.id(), "reset"),
            }
        }
        StepRef::SetNetwork(setup) => {
            environment_step(backend, caps, EnvironmentChange::Network(setup.clone()))
        }
        StepRef::SetPermission(setup) => {
            environment_step(backend, caps, EnvironmentChange::Permission(setup.clone()))
        }
        StepRef::Wait(wait) => {
            // A timeline step: it asserts nothing, it lets time pass (the
            // launcher's idle kill, a timeout) so the next assertions describe
            // the state the scenario is about. `observation.settle` records how
            // long the wait really was, so the verdict carries the proof.
            let started = std::time::Instant::now();
            std::thread::sleep(std::time::Duration::from_millis(wait.ms));
            let mut exec = StepExec::pass();
            exec.settle = Some(serde_json::json!({
                "waited_ms": started.elapsed().as_millis() as u64,
                "requested_ms": wait.ms,
            }));
            exec
        }
        StepRef::SetLocale(setup) => {
            environment_step(backend, caps, EnvironmentChange::Locale(setup.clone()))
        }
        StepRef::SetDensity(setup) => {
            environment_step(backend, caps, EnvironmentChange::Density(*setup))
        }
        StepRef::SetTheme(setup) => {
            environment_step(backend, caps, EnvironmentChange::Theme(*setup))
        }
        StepRef::SetTime(setup) => {
            environment_step(backend, caps, EnvironmentChange::Time(setup.clone()))
        }
        StepRef::CallActivityMethod(_) => StepExec::unsupported(
            Capability::Environment,
            "call_activity_method requires an injected debug hook that this build does not provide",
        ),
        StepRef::ServiceCtl(ctl) => {
            let mut exec = service_ctl_step(backend, ctl);
            if exec.status == Status::Pass && reloads_app(ctl) {
                match observe_new_state(backend) {
                    Ok(observation) => exec.observation = observation,
                    Err(failure) => return failure,
                }
            }
            exec
        }
        StepRef::Record(record) => record_step(backend, record),
        StepRef::DevServer(dev) => dev_server_step(backend, dev_host, dev),
        StepRef::AssertJsError(assertion) => {
            capabilities_used.insert(Capability::Logs.as_str().to_string());
            if !caps.logs {
                return StepExec::unsupported(
                    Capability::Logs,
                    "assert_js_error reads the guest log, which this backend cannot expose",
                );
            }
            if let Some(error) = log_failure {
                return StepExec::failed_backend(error);
            }
            js_error_step(backend.id(), assertion, js_evidence)
        }
        StepRef::AssertTree(assertion) => {
            capabilities_used.insert(Capability::UiTree.as_str().to_string());
            if !caps.ui_tree {
                return StepExec::unsupported(
                    Capability::UiTree,
                    "the backend cannot observe a UI tree",
                );
            }
            backend.set_settle_timeout(None);
            let seen = std::cell::Cell::new(0usize);
            let baseline = assertion
                .not_grown_since
                .as_ref()
                .map(|label| (label.clone(), tree_marks.get(label).copied()));
            let exec = observation_assertion(
                backend,
                |observation| {
                    let nodes = tree_node_count(&observation.tree);
                    seen.set(nodes);
                    eval_tree_size(nodes, baseline.as_ref())
                },
                "assert_tree",
                bound_frame_seq,
                assertion.timeout_ms,
                assertion.settle,
            );
            if exec.status == Status::Pass {
                if let Some(label) = &assertion.record {
                    tree_marks.insert(label.clone(), seen.get());
                }
            }
            exec
        }
    }
}

/// METRO3: `assert_tree` — a node count against the one recorded under a label.
fn eval_tree_size(nodes: usize, baseline: Option<&(String, Option<usize>)>) -> Evaluated {
    use raydo_protocol::assertion::AssertionDiff;
    match baseline {
        // `record`: the tree must exist (an empty tree is no baseline).
        None if nodes > 0 => Evaluated::pass(
            "tree_size",
            Vec::new(),
            Some(format!("recorded {nodes} nodes")),
            serde_json::json!({"record": true}),
            serde_json::json!({"nodes": nodes}),
        ),
        None => Evaluated::fail(
            "tree_size",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::json!({"nodes": ">0"}),
                actual: serde_json::json!({"nodes": 0}),
                path: None,
                detail: Some("the UI tree is empty; there is nothing to record".to_string()),
            },
            BackendError::Failed {
                code: ErrorCode::AssertionFailed,
                detail: "the UI tree is empty".to_string(),
            },
        ),
        Some((label, Some(before))) if nodes <= *before => Evaluated::pass(
            "tree_size",
            Vec::new(),
            Some(format!("{nodes} nodes <= {before} recorded as `{label}`")),
            serde_json::json!({"nodes_at_most": before, "since": label}),
            serde_json::json!({"nodes": nodes}),
        ),
        Some((label, recorded)) => Evaluated::fail(
            "tree_size",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::json!({"nodes_at_most": recorded, "since": label}),
                actual: serde_json::json!({"nodes": nodes}),
                path: None,
                detail: Some(match recorded {
                    Some(before) => format!(
                        "the tree grew from {before} to {nodes} nodes since `{label}` (a stale or doubled root view)"
                    ),
                    None => format!("no node count was recorded under `{label}`"),
                }),
            },
            BackendError::Failed {
                code: ErrorCode::AssertionFailed,
                detail: format!("the tree is larger than at `{label}`"),
            },
        ),
    }
}

/// METRO3: one `dev_server` step. Metro is host-side and run-owned, so the
/// executor drives it directly; only the host-port opt-in goes through the backend.
fn dev_server_step(
    backend: &mut dyn Backend,
    host: &mut crate::dev_server::DevServerHost,
    dev: &raydo_protocol::scenario::DevServerStep,
) -> StepExec {
    use raydo_protocol::scenario::DevServerOp;
    let timeout = |default_ms: u64| Duration::from_millis(dev.timeout_ms.unwrap_or(default_ms));
    let mut extra = serde_json::Map::new();
    let outcome = match dev.op {
        DevServerOp::Start => {
            // The relay opt-in comes first and its refusal is the step's failure:
            // a Metro the guest cannot reach would otherwise surface as a
            // redbox 90 s later, far from the cause.
            let expose = dev.expose_to_guest.unwrap_or(true);
            let port = dev.port.unwrap_or(8081);
            let exposed = if expose {
                match backend.expose_host_port(port) {
                    Ok(reply) => Some(reply),
                    Err(error) => {
                        return StepExec::backend_error(&error, backend.id(), "dev_server start")
                    }
                }
            } else {
                None
            };
            let mut extra_exposed = Vec::new();
            for extra_port in &dev.expose_ports {
                match backend.expose_host_port(*extra_port) {
                    Ok(reply) => extra_exposed.push(reply),
                    Err(error) => {
                        return StepExec::backend_error(&error, backend.id(), "dev_server start")
                    }
                }
            }
            let started = host.start(
                std::path::Path::new(dev.project.as_deref().unwrap_or("")),
                dev.node_modules.as_deref().map(std::path::Path::new),
                port,
                timeout(180_000),
            );
            if let Some(reply) = exposed {
                extra.insert("host_port_opt_in".into(), reply);
            }
            if !extra_exposed.is_empty() {
                extra.insert(
                    "host_port_opt_ins".into(),
                    serde_json::Value::Array(extra_exposed),
                );
            }
            started
        }
        DevServerOp::Edit => host.edit(
            dev.file.as_deref().unwrap_or(""),
            dev.find.as_deref(),
            dev.replace.as_deref(),
            dev.contents.as_deref(),
        ),
        DevServerOp::WaitServes => host.wait_serves(
            dev.contains.as_deref(),
            dev.absent.as_deref(),
            timeout(120_000),
        ),
        DevServerOp::FastRefresh => host.fast_refresh(timeout(120_000)),
        DevServerOp::Reload => host.reload(),
        DevServerOp::Stop => host.stop(),
        DevServerOp::DevMenu => host.dev_menu(),
    };
    match outcome {
        Ok(mut reply) => {
            if let serde_json::Value::Object(map) = &mut reply {
                map.extend(extra);
            }
            let mut exec = StepExec::pass();
            exec.assertions
                .push(raydo_protocol::assertion::AssertionResult {
                    kind: "dev_server".to_string(),
                    passed: true,
                    expected: Some(serde_json::json!({"op": dev.op})),
                    actual: Some(reply.clone()),
                    diff: None,
                    matched_node_ids: Vec::new(),
                    message: Some(summarize_reply(&reply)),
                });
            exec
        }
        Err(error) => {
            let detail = format!("dev_server {:?}: {}", dev.op, error.message);
            if error.unsupported {
                let mut exec = StepExec::unsupported(Capability::Environment, detail);
                if let Some(protocol) = exec.error.as_mut() {
                    protocol.details = Some(serde_json::json!({
                        "capability": "host.metro",
                        "detail": error.message,
                    }));
                }
                return exec;
            }
            let code = if error.message.contains("did not reach")
                || error.message.contains("did not answer")
            {
                ErrorCode::Timeout
            } else {
                ErrorCode::InvalidArgument
            };
            let mut exec = StepExec::pass();
            exec.status = Status::Fail;
            exec.error = Some(
                ProtocolError::new(code, detail)
                    .with_hint("The dev server is host-side; read `dev-server/metro.log` in the artifacts and the step's details.")
                    .with_details(error.details.clone()),
            );
            exec.assertions
                .push(raydo_protocol::assertion::AssertionResult {
                    kind: "dev_server".to_string(),
                    passed: false,
                    expected: Some(serde_json::json!({"op": dev.op})),
                    actual: Some(error.details),
                    diff: None,
                    matched_node_ids: Vec::new(),
                    message: Some(error.message),
                });
            exec
        }
    }
}

/// How often a wait retries a symbolication that failed.
const SYMBOLICATE_RETRY: Duration = Duration::from_millis(500);

/// The log slice an `assert_js_error` step judges starts here. With
/// `since_last_js_assert`, that is the start of the step after the previous
/// `assert_js_error` (so what that one judged stays out, and everything a
/// following fix and refresh logged stays in).
fn js_scope_start(
    assertion: &raydo_protocol::scenario::JsErrorAssertion,
    index: usize,
    step_log_cursors: &[usize],
    previous_js_assert: Option<usize>,
) -> usize {
    if assertion.since_last_js_assert {
        previous_js_assert
            .and_then(|previous| step_log_cursors.get(previous + 1).copied())
            .unwrap_or(0)
    } else {
        log_scope_start(assertion.since_previous_step, index, step_log_cursors)
    }
}

/// METRO6: what one run knows about symbolicating its React Native errors.
#[derive(Default)]
struct RnSymbolication {
    memo: crate::symbolicate::SymbolicationMemo,
    /// `(first log index, bundle revision)`, in order: lines from that index on
    /// were collected while the dev server served that revision.
    revisions: Vec<(usize, String)>,
    /// The logged error an `assert_js_error` step last completed from the
    /// screen, with the log `seq` it started at.
    screen_logged: Option<(u64, raydo_protocol::rn::JsError)>,
    /// The last error only the screen showed (no log line in that step's scope,
    /// or none since a bundle failure), with the number of log records fetched
    /// before that screen was sampled. Kept apart: it replaces what is known
    /// about a logged one only when it is newer ([`Self::take_newer_screen`]).
    screen_only: Option<(usize, raydo_protocol::rn::JsError)>,
}

impl RnSymbolication {
    fn keep_screen(&mut self, seq: Option<u64>, seen: usize, error: raydo_protocol::rn::JsError) {
        match seq {
            Some(seq) => self.screen_logged = Some((seq, error)),
            None => self.screen_only = Some((seen, error)),
        }
    }

    /// The screen-only error when it is the run's newest JS error, by the rule
    /// the assertion applies ([`crate::rn_errors::merge_screen`]): its screen was
    /// sampled while a bundle failure was the latest event logged, and no JS
    /// error was logged since (`logged_at`: where the run's last one starts).
    fn take_newer_screen(
        &mut self,
        logs: &[LogRecord],
        logged_at: Option<usize>,
    ) -> Option<raydo_protocol::rn::JsError> {
        let (seen, _) = self.screen_only.as_ref()?;
        let seen = (*seen).min(logs.len());
        let newer = logged_at.is_none_or(|at| at < seen)
            && crate::rn_errors::parse_logs_located(&logs[..seen]).unreachable_last;
        if !newer {
            return None;
        }
        self.screen_only.take().map(|(_, error)| error)
    }

    /// What the screen said about the run's last logged error (`logged_seq`), or,
    /// when nothing was logged, the error only the screen showed.
    fn take_screen(&mut self, logged_seq: Option<u64>) -> Option<raydo_protocol::rn::JsError> {
        match logged_seq {
            Some(logged) => self
                .screen_logged
                .take()
                .filter(|(seq, _)| *seq == logged)
                .map(|(_, error)| error),
            None => self.screen_only.take().map(|(_, error)| error),
        }
    }

    fn note_revision(&mut self, from: usize, revision: Option<&str>) {
        if let Some(revision) = revision {
            if self
                .revisions
                .last()
                .is_none_or(|(_, last)| last != revision)
            {
                self.revisions.push((from, revision.to_string()));
            }
        }
    }

    /// The revision of an error. One read from the log (`at`) has the revision
    /// its line was collected under; one read from the screen has a known
    /// revision only when the run never served a second one.
    fn revision_of(&self, at: Option<usize>) -> Option<&str> {
        let mark = match at {
            Some(at) => self.revisions.iter().rev().find(|(from, _)| *from <= at),
            None if self.revisions.len() == 1 => self.revisions.first(),
            None => None,
        };
        mark.map(|(_, revision)| revision.as_str())
    }

    /// Symbolicate `error` against the bundle that produced it. `origin` is its
    /// log record `(index, seq)`; `current` the revision served now.
    fn symbolicate(
        &mut self,
        mut symbolicator: crate::symbolicate::Symbolicator,
        origin: Option<(usize, u64)>,
        current: Option<&str>,
        error: &mut raydo_protocol::rn::JsError,
        retry_after: Duration,
    ) {
        let revision = self
            .revision_of(origin.map(|(at, _)| at))
            .map(str::to_string);
        symbolicator.metro_serves_revision = revision.is_none() || revision.as_deref() == current;
        symbolicator.revision = revision;
        self.memo.symbolicate(
            &symbolicator,
            origin.map(|(_, seq)| seq),
            error,
            retry_after,
        );
    }
}

/// The start of an `assert_js_error` step: its one deadline (`timeout_ms`, fixed
/// before the step-entry log flush) and how that flush ended against it.
#[derive(Debug, Clone, Copy, Default)]
struct JsEntry {
    deadline: Option<Instant>,
    /// The flush ended after the deadline: its lines cannot pass the step.
    late: bool,
    /// The deadline cut the flush off: what it did not read proves nothing.
    cut_off: bool,
}

impl JsEntry {
    fn starting_now(timeout_ms: Option<u64>) -> Self {
        Self {
            deadline: timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms)),
            ..Self::default()
        }
    }

    /// The step-entry log flush, which with a deadline waits only for what is
    /// left of it. `None`: the deadline cut it off.
    fn flush(
        &mut self,
        backend: &mut dyn Backend,
        since: u64,
    ) -> Option<Result<Vec<LogRecord>, BackendError>> {
        let Some(deadline) = self.deadline else {
            return Some(backend.logs_since(since));
        };
        let left = deadline.saturating_duration_since(Instant::now());
        backend.set_read_timeout(Some(left.max(Duration::from_millis(1))));
        let read = backend.logs_since(since);
        backend.set_read_timeout(None);
        let ended = Instant::now();
        self.late = ended > deadline;
        self.cut_off =
            ended >= deadline && matches!(&read, Err(error) if error.code() == ErrorCode::Timeout);
        self.late |= self.cut_off;
        (!self.cut_off).then_some(read)
    }
}

/// What one `assert_js_error` step waits for.
struct JsWait<'a> {
    assertion: &'a raydo_protocol::scenario::JsErrorAssertion,
    scope_start: usize,
    symbolicator: crate::symbolicate::Symbolicator,
    current_revision: Option<String>,
    entry: JsEntry,
}

/// One read of the evidence an `assert_js_error` step judges.
struct JsObservation {
    state: raydo_protocol::rn::RnDevState,
    unreachable_last: bool,
    /// The traversal the screen evidence came from.
    screen: Option<SessionObservation>,
    /// Set when the screen added to the error (or is the error): the log `seq`
    /// it started at (`None`: only the screen showed it).
    from_screen: Option<Option<u64>>,
    /// How many of the run's log records had been fetched when the screen was
    /// sampled: the screen is newer than all of them.
    seen_before_screen: usize,
    /// `none: true` also claims a clear screen: why it could not be read.
    unread_screen: Option<BackendError>,
    /// The same claim over a frame that is not meaningful: the step's failure.
    blank_screen: Option<Box<StepExec>>,
    /// The read ended after the step's deadline: it cannot pass the step.
    late: bool,
    /// The deadline cut a read off, or left no time to start it: what was not
    /// read proves nothing.
    incomplete: bool,
    /// The screen may predate a log event it disagrees with: the wait goes on.
    order_unknown: bool,
}

impl JsObservation {
    /// Judge the log in scope plus `screen` (`None`: the backend has no tree),
    /// symbolicating the latest error. `seen_before_screen` records of
    /// `all_logs` had been fetched when the screen was sampled.
    fn new(
        wait: &JsWait<'_>,
        all_logs: &[LogRecord],
        screen: Option<Result<SessionObservation, BackendError>>,
        seen_before_screen: usize,
        retry_after: Duration,
        symbols: &mut RnSymbolication,
    ) -> Self {
        let start = wait.scope_start;
        let mut parsed = crate::rn_errors::parse_logs_located(&all_logs[start..]);
        parsed.screen_sampled_after(seen_before_screen.saturating_sub(start));
        // The redbox / LogBox itself, from a **fresh** traversal (after a fix +
        // reload the previous step's frame may still show it): the log names
        // the error, the dialog proves it is up and carries what the log did
        // not say.
        let (screen, unread) = match screen {
            Some(Ok(observation)) => (Some(observation), None),
            Some(Err(error)) => (None, Some(error)),
            None => (None, None),
        };
        // A blank/placeholder frame is no evidence: its tree adds nothing, and
        // it is not a clear screen.
        let blank = screen.as_ref().and_then(meaningful_error);
        let added = blank.is_none()
            && screen.as_ref().is_some_and(|observation| {
                crate::rn_errors::merge_screen(&mut parsed, &observation.tree, all_logs)
            });
        // after the screen: it may show another error than the logged one
        let origin = parsed
            .js_error_at
            .map(|at| (start + at, all_logs[start + at].seq));
        let order_unknown = parsed.order_unknown;
        let mut state = parsed.state;
        if let Some(error) = state.js_error.as_mut() {
            symbols.symbolicate(
                wait.symbolicator.clone(),
                origin,
                wait.current_revision.as_deref(),
                error,
                retry_after,
            );
        }
        Self {
            from_screen: added.then(|| origin.map(|(_, seq)| seq)),
            seen_before_screen,
            state,
            unreachable_last: parsed.unreachable_last,
            screen,
            unread_screen: unread.filter(|_| wait.assertion.none == Some(true)),
            blank_screen: blank
                .filter(|_| wait.assertion.none == Some(true))
                .map(Box::new),
            late: false,
            incomplete: false,
            order_unknown,
        }
    }

    /// Whether the wait can stop here.
    fn settled(&self, assertion: &raydo_protocol::scenario::JsErrorAssertion) -> bool {
        self.unread_screen.is_none()
            && self.blank_screen.is_none()
            && !self.order_unknown
            && crate::rn_errors::wait_settled(assertion, &self.state, self.unreachable_last)
    }
}

/// What an `assert_js_error` wait ended with.
enum JsEvidence {
    /// The read to judge.
    Read(Box<JsObservation>),
    /// The backend's observation cannot be evidence: the step's failure.
    Refused(Box<StepExec>),
}

/// The ART guest's own settle budget for a traversal. A read with less than this
/// left of its step's deadline is given only what is left.
const DEFAULT_TREE_SETTLE: Duration = Duration::from_millis(1500);

/// Read an `assert_js_error` step's evidence until it settles the assertion or
/// the step's one deadline (`timeout_ms`; without it, one read) has passed, and
/// return the last read completed in time: no later one can change the verdict.
/// No read starts after the deadline. When even the first one ends after it,
/// that read is returned marked `late`, and can only fail the step. `None`: the
/// log could not be fetched (`log_failure` says why).
///
/// The deadline is `wait.entry`'s: it started before the step-entry log flush.
///
/// Every traversal, log fetch and symbolication gets what is left of the
/// deadline; at expiry the answer already worked out is reused.
fn observe_js_error(
    backend: &mut dyn Backend,
    ui_tree: bool,
    wait: JsWait<'_>,
    all_logs: &mut Vec<LogRecord>,
    last_log_seq: &mut u64,
    log_failure: &mut Option<BackendError>,
    symbols: &mut RnSymbolication,
) -> Option<JsEvidence> {
    let bounded = wait.assertion.timeout_ms.is_some();
    let evidence = poll_js_error(
        backend,
        ui_tree,
        wait,
        all_logs,
        last_log_seq,
        log_failure,
        symbols,
    );
    if bounded {
        // this step's budget never leaks into a later observation
        backend.set_settle_timeout(None);
        backend.set_read_timeout(None);
    }
    evidence
}

fn poll_js_error(
    backend: &mut dyn Backend,
    ui_tree: bool,
    mut wait: JsWait<'_>,
    all_logs: &mut Vec<LogRecord>,
    last_log_seq: &mut u64,
    log_failure: &mut Option<BackendError>,
    symbols: &mut RnSymbolication,
) -> Option<JsEvidence> {
    let entry = wait.entry;
    let deadline = entry.deadline;
    let expired = || deadline.is_some_and(|deadline| Instant::now() >= deadline);
    let left = || deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
    let finish = |observation: JsObservation, symbols: &mut RnSymbolication| {
        if let (Some(seq), Some(error)) = (observation.from_screen, &observation.state.js_error) {
            symbols.keep_screen(seq, observation.seen_before_screen, error.clone());
        }
        Some(JsEvidence::Read(Box::new(observation)))
    };
    let mut backoff = Duration::from_millis(10);
    let mut previous: Option<JsObservation> = None;
    loop {
        // The screen first, then the log: a line the app wrote while the screen
        // was being read belongs to the same evidence. (A first read without a
        // screen judges what the step's start already collected.) Neither read
        // starts after the deadline, and each may wait only for what is left.
        let mut incomplete = entry.cut_off || (ui_tree && expired());
        let seen_before_screen = all_logs.len();
        let screen = (ui_tree && !expired()).then(|| {
            backend.set_observation_settle(ObservationSettle::Strict);
            if let Some(left) = left() {
                backend.set_settle_timeout(
                    (left < DEFAULT_TREE_SETTLE).then(|| (left.as_millis() as u64).max(1)),
                );
                backend.set_read_timeout(Some(left.max(Duration::from_millis(1))));
            }
            backend.refresh()
        });
        let read = ui_tree || previous.is_some();
        if read {
            if expired() {
                incomplete = true;
            } else {
                if let Some(left) = left() {
                    backend.set_read_timeout(Some(left.max(Duration::from_millis(1))));
                }
                match backend.logs_since(*last_log_seq) {
                    Ok(new) => {
                        for record in new {
                            *last_log_seq = (*last_log_seq).max(record.seq);
                            all_logs.push(record);
                        }
                        *log_failure = None;
                    }
                    // cut off by this step's deadline, not a lost log stream
                    Err(error) if error.code() == ErrorCode::Timeout && expired() => {
                        incomplete = true;
                    }
                    Err(error) => {
                        *log_failure = Some(error);
                        return None;
                    }
                }
            }
        }
        // A tree from another frame than its observation names proves nothing.
        if let Some(Ok(observation)) = &screen {
            if let Some(failure) = observation_binding_error(backend.id(), observation) {
                return Some(JsEvidence::Refused(Box::new(failure)));
            }
        }
        // Evidence completed after the deadline is not judged over an earlier
        // read, and never passes the step on its own.
        let past = || deadline.is_some_and(|deadline| Instant::now() > deadline);
        let late = incomplete || entry.late || (read && past());
        if late {
            if let Some(previous) = previous.take() {
                return finish(previous, symbols);
            }
        }
        let budget = left();
        wait.symbolicator.budget = budget;
        let retry_after = match budget {
            None => Duration::ZERO,
            Some(budget) if budget.is_zero() => Duration::MAX,
            Some(_) => SYMBOLICATE_RETRY,
        };
        let mut observation = JsObservation::new(
            &wait,
            all_logs,
            screen,
            seen_before_screen,
            retry_after,
            symbols,
        );
        observation.late = late;
        observation.incomplete = incomplete;
        // Symbolication can end after the deadline (a cached map is read without
        // a budget): what it mapped is late evidence too.
        if !late && past() {
            observation.late = true;
            if let Some(previous) = previous.take() {
                return finish(previous, symbols);
            }
        }
        let remaining = left().unwrap_or_default();
        if observation.settled(wait.assertion) || remaining.is_zero() {
            return finish(observation, symbols);
        }
        std::thread::sleep(backoff.min(remaining));
        backoff = (backoff * 2).min(Duration::from_millis(100));
        if expired() {
            return finish(observation, symbols);
        }
        previous = Some(observation);
    }
}

/// METRO6: the symbolicator for this point of the run: Metro only while the
/// run's own dev server is running (once it stopped, another process may hold
/// the port), maps cached under `<artifacts>/source-maps`.
fn run_symbolicator(
    dev_host: &crate::dev_server::DevServerHost,
    artifacts_dir: &Path,
) -> crate::symbolicate::Symbolicator {
    let mut symbolicator = crate::symbolicate::Symbolicator::new(
        dev_host.port(),
        Some(artifacts_dir.join("source-maps")),
    );
    symbolicator.strip_prefix = dev_host.project_root().map(Path::to_path_buf);
    symbolicator.bundle_path = crate::dev_server::BUNDLE_PATH.to_string();
    if dev_host.port().is_none() && dev_host.bundle_revision().is_some() {
        symbolicator.no_port_reason = Some("the dev server was stopped".to_string());
    }
    symbolicator
}

/// Why a step fails when its last read cannot order the screen against the log.
const ORDER_UNKNOWN: &str = "order unknown: the screen and a log line fetched after it was read disagree on whether the bundle failure or the JS error came last, so neither is judged as the current state";

/// METRO4: judge one `assert_js_error` step on the observation that ended its
/// wait. Its traversal is the step's evidence, so the frame ledger advances to
/// it like any other waited assertion.
fn js_error_step(
    backend_id: &str,
    assertion: &raydo_protocol::scenario::JsErrorAssertion,
    evidence: Option<JsEvidence>,
) -> StepExec {
    use crate::rn_errors::JsCheck;
    let observation = match evidence {
        Some(JsEvidence::Read(observation)) => *observation,
        Some(JsEvidence::Refused(failure)) => return *failure,
        None => {
            return StepExec::failed_backend(&BackendError::Failed {
                code: ErrorCode::Internal,
                detail: "assert_js_error has no observation to judge".to_string(),
            })
        }
    };
    // With the order of the screen and a log event unknown, `unreachable_last`
    // is a guess: neither reading of it is a verdict.
    let check = if observation.order_unknown {
        JsCheck::Fail(ORDER_UNKNOWN.to_string())
    } else {
        crate::rn_errors::check(assertion, &observation.state, observation.unreachable_last)
    };
    // An unread screen never proves it is clear.
    if let (JsCheck::Pass(_), Some(error)) = (&check, &observation.unread_screen) {
        return StepExec::backend_error(error, backend_id, "assert_js_error screen read");
    }
    // Late evidence never passes. With a read missing, only an error that
    // `none: true` already saw is a verdict.
    let seen = assertion.none == Some(true) && matches!(check, JsCheck::Fail(_));
    if (matches!(check, JsCheck::Pass(_)) && observation.late) || (observation.incomplete && !seen)
    {
        let error = BackendError::Timeout {
            detail: "the evidence was not complete within `timeout_ms`".to_string(),
        };
        return StepExec::backend_error(&error, backend_id, "assert_js_error");
    }
    if let (JsCheck::Pass(_), Some(failure)) = (&check, observation.blank_screen) {
        return *failure;
    }
    let state = observation.state;
    let expected = serde_json::to_value(assertion).unwrap_or(serde_json::Value::Null);
    let actual = serde_json::to_value(&state).unwrap_or(serde_json::Value::Null);
    let (passed, code, message) = match check {
        JsCheck::Pass(message) => (true, None, message),
        JsCheck::Fail(message) => (false, Some(ErrorCode::AssertionFailed), message),
        JsCheck::Unreachable(message) => (false, Some(ErrorCode::BundleUnreachable), message),
    };
    let mut exec = StepExec::pass();
    exec.observation = observation.screen;
    exec.assertions
        .push(raydo_protocol::assertion::AssertionResult {
            kind: "js_error".to_string(),
            passed,
            expected: Some(expected),
            actual: Some(actual.clone()),
            diff: None,
            matched_node_ids: Vec::new(),
            message: Some(message.clone()),
        });
    if let Some(code) = code {
        exec.status = code.default_status();
        let hint = if observation.order_unknown {
            "The app may have changed between the screen read and the log fetch: give the step `timeout_ms` (or a longer one) so it reads the screen again after the latest log line."
        } else if code == ErrorCode::BundleUnreachable {
            "No JS ran: start Metro (`dev_server: {op: start}`), open its port to the session (`raydo_net {action: hostport, port: PORT}`, the `adb reverse` equivalent) and point the app at localhost:PORT (`debug_http_host: true`)."
        } else {
            "Read details.js_error (name, message, frames, component_stack); frames are source positions when `symbolicated` is true."
        };
        exec.error = Some(
            ProtocolError::new(code, format!("assert_js_error: {message}"))
                .with_hint(hint)
                .with_details(actual),
        );
    }
    exec
}

fn record_step(backend: &mut dyn Backend, record: &RecordStep) -> StepExec {
    let request = record.to_request_json();
    match backend.screen_record(request) {
        Ok(reply) => {
            let mut expect_map = record
                .expect
                .as_ref()
                .and_then(serde_json::Value::as_object)
                .cloned();
            let mut min_frames = None;
            let mut min_duration_ms = None;
            let mut invalid_min = None;
            if let Some(map) = expect_map.as_mut() {
                if let Some(value) = map.remove("min_frames") {
                    match value.as_u64() {
                        Some(frames) => min_frames = Some(frames),
                        None => invalid_min = Some(("min_frames", value)),
                    }
                }
                if let Some(value) = map.remove("min_duration_ms") {
                    match value.as_u64() {
                        Some(ms) => min_duration_ms = Some(ms),
                        None => invalid_min = Some(("min_duration_ms", value)),
                    }
                }
            }
            if let Some((key, value)) = invalid_min {
                let error = BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    detail: format!(
                        "record expect `{key}` must be a non-negative integer (got {value})"
                    ),
                };
                return StepExec::backend_error(&error, backend.id(), "record");
            }
            let subset_expected = expect_map
                .filter(|map| !map.is_empty())
                .map(serde_json::Value::Object);
            let subset_mismatch = subset_expected
                .as_ref()
                .and_then(|expected| json_subset(expected, &reply));
            let frames = reply
                .get("frames")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let duration_ms = reply
                .get("duration_ms")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let stop_reason = reply
                .get("stop_reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut failure: Option<(String, serde_json::Value)> = None;
            if let Some(path) = &subset_mismatch {
                failure = Some((
                    format!(
                        "record {}: the reply does not match `expect` at {path}",
                        record.action.as_str()
                    ),
                    serde_json::json!({
                        "reason": "expect_mismatch",
                        "path": path,
                        "expected": subset_expected.clone(),
                        "frames": frames,
                        "duration_ms": duration_ms,
                    }),
                ));
            } else if record.action == RecordAction::Stop && frames == 0 {
                failure = Some((
                    "record stop captured 0 frames: the recording received no screen frame; refusing a silent zero-frame pass".to_string(),
                    serde_json::json!({
                        "reason": "zero_frames",
                        "frames": 0,
                        "duration_ms": duration_ms,
                        "stop_reason": stop_reason,
                        "recording_id": reply.get("recording_id").cloned().unwrap_or(serde_json::Value::Null),
                        "paths": reply.get("paths").cloned().unwrap_or(serde_json::Value::Null),
                    }),
                ));
            } else if let Some(min) = min_frames.filter(|min| frames < *min) {
                failure = Some((
                    format!("record stop: frames {frames} < min_frames {min}"),
                    serde_json::json!({
                        "reason": "min_frames",
                        "frames": frames,
                        "min_frames": min,
                        "duration_ms": duration_ms,
                        "stop_reason": stop_reason,
                        "recording_id": reply.get("recording_id").cloned().unwrap_or(serde_json::Value::Null),
                    }),
                ));
            } else if let Some(min) = min_duration_ms.filter(|min| duration_ms < *min) {
                failure = Some((
                    format!("record stop: duration_ms {duration_ms} < min_duration_ms {min}"),
                    serde_json::json!({
                        "reason": "min_duration_ms",
                        "duration_ms": duration_ms,
                        "min_duration_ms": min,
                        "frames": frames,
                        "stop_reason": stop_reason,
                        "recording_id": reply.get("recording_id").cloned().unwrap_or(serde_json::Value::Null),
                    }),
                ));
            }
            let mut exec = StepExec::pass();
            if let Some((message, details)) = failure {
                exec.status = Status::Fail;
                exec.error = Some(
                    ProtocolError::new(ErrorCode::AssertionFailed, message)
                        .with_hint(
                            "The reply is the recording evidence; assert `frames`/`duration_ms` with `min_frames`/`min_duration_ms` and a JSON subset in `expect`.",
                        )
                        .with_details(details),
                );
            }
            let passed = exec.status == Status::Pass;
            let expected = record
                .expect
                .clone()
                .or_else(|| Some(serde_json::json!({"action": record.action.as_str()})));
            let diff =
                subset_mismatch
                    .as_ref()
                    .map(|path| raydo_protocol::assertion::AssertionDiff {
                        expected: subset_expected.clone().unwrap_or(serde_json::Value::Null),
                        actual: serde_json::Value::Null,
                        path: Some(path.clone()),
                        detail: Some(
                            "the reply does not contain the expected JSON subset".to_string(),
                        ),
                    });
            exec.assertions
                .push(raydo_protocol::assertion::AssertionResult {
                    kind: "record".to_string(),
                    passed,
                    expected,
                    actual: Some(reply),
                    diff,
                    matched_node_ids: Vec::new(),
                    message: Some(format!(
                        "record {}: frames={frames} duration_ms={duration_ms} stop_reason={stop_reason}",
                        record.action.as_str()
                    )),
                });
            exec
        }
        Err(error) => StepExec::backend_error(&error, backend.id(), "record"),
    }
}

/// Observe the app after a step that replaced its state (`reset`, a reload), so
/// that a following pure assertion describes the new state and not the frame
/// before the step. If the backend cannot observe (an untrusted run refuses the
/// guest-asserted tree), the step itself still passed. The frame ledger then
/// stays where it was, and a later tree assertion fails closed as usual.
fn observe_new_state(
    backend: &mut dyn Backend,
) -> Result<Option<SessionObservation>, StepExec> {
    let Ok(observation) = backend.observe() else {
        return Ok(None);
    };
    match observation_binding_error(backend.id(), &observation) {
        Some(failure) => Err(failure),
        None => Ok(meaningful_error(&observation).is_none().then_some(observation)),
    }
}

/// `service_ctl: {module: app, op: reload}`: the app shows a new build.
fn reloads_app(ctl: &ServiceCtlStep) -> bool {
    ctl.module == "app" && ctl.op == "reload"
}

/// ADR-0029 item 4: one `service_ctl` step (attach/detach/control).
///
/// A backend without the capability answers `unsupported` (never a pass); a
/// module that refuses the operation (off module, unknown op, `real` profile it
/// does not implement) is a **failed** step with the module's own structured
/// message, because the scenario asked for something the session cannot do.
fn service_ctl_step(backend: &mut dyn Backend, ctl: &ServiceCtlStep) -> StepExec {
    let request = ServiceCtlRequest {
        module: ctl.module.clone(),
        op: ctl.op.clone(),
        profile: ctl.profile.clone(),
        config: ctl.config.clone(),
        args: ctl.args.clone(),
    };
    // `timeout_ms`: the read-only op is re-issued until the reply holds `expect`
    // (a state the app reaches asynchronously). The *last* reply is the step's
    // evidence either way, and a timeout is the same `AssertionFailed` as a
    // single sample that does not match: the wait never turns a miss into a pass.
    let deadline = ctl
        .timeout_ms
        .map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut outcome = backend.service_ctl(&request);
    if let (Some(deadline), Some(expected)) = (deadline, ctl.expect.as_ref()) {
        let mut pause_ms = 50u64;
        while let Ok(reply) = &outcome {
            if json_subset(expected, reply).is_none() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(pause_ms));
            pause_ms = (pause_ms * 2).min(250);
            outcome = backend.service_ctl(&request);
        }
    }
    match outcome {
        Ok(reply) => {
            let mut exec = StepExec::pass();
            let summary = summarize_reply(&reply);
            // `expect` is the step's assertion over the module's own reply
            // (subset match, see [`json_subset`]): a control op is only a check
            // when the scenario says what the reply must contain.
            let mismatch = ctl
                .expect
                .as_ref()
                .and_then(|expected| json_subset(expected, &reply));
            if let Some(path) = &mismatch {
                exec.status = Status::Fail;
                exec.error = Some(
                    ProtocolError::new(
                        raydo_protocol::ErrorCode::AssertionFailed,
                        format!(
                            "service_ctl {} {}: the reply does not match `expect` at {path}{}",
                            request.module,
                            request.kind(),
                            ctl.timeout_ms
                                .map(|ms| format!(" after waiting {ms} ms"))
                                .unwrap_or_default()
                        ),
                    )
                    .with_hint(
                        "The reply is the module's evidence; compare it with `expect` (a JSON subset).",
                    ),
                );
            }
            // The reply is the step's evidence: a reviewer reads what the module
            // actually applied (`scheduled=12`, `delivered_to=1`, the attached
            // set after a detach), not only that the step did not fail.
            exec.assertions
                .push(raydo_protocol::assertion::AssertionResult {
                    kind: "service_ctl".to_string(),
                    passed: mismatch.is_none(),
                    expected: Some(match &ctl.expect {
                        Some(expect) => serde_json::json!({
                            "module": request.module,
                            "op": request.kind(),
                            "expect": expect,
                        }),
                        None => serde_json::json!({
                            "module": request.module,
                            "op": request.kind(),
                        }),
                    }),
                    actual: Some(reply),
                    diff: mismatch
                        .as_ref()
                        .map(|path| raydo_protocol::assertion::AssertionDiff {
                            expected: ctl.expect.clone().unwrap_or(serde_json::Value::Null),
                            actual: serde_json::Value::Null,
                            path: Some(path.clone()),
                            detail: Some(
                                "the reply does not contain the expected JSON subset".to_string(),
                            ),
                        }),
                    matched_node_ids: Vec::new(),
                    message: Some(summary),
                });
            exec
        }
        Err(error) => {
            if let Some(expected) = ctl.expect.as_ref().filter(|expected| {
                expected.get("ok").and_then(serde_json::Value::as_bool) == Some(false)
            }) {
                let protocol = error.to_protocol_error();
                if let Some(reply) = protocol.details.as_ref().and_then(|d| d.get("reply")) {
                    if json_subset(expected, reply).is_none() {
                        let mut exec = StepExec::pass();
                        let summary = summarize_reply(reply);
                        exec.assertions
                            .push(raydo_protocol::assertion::AssertionResult {
                                kind: "service_ctl".to_string(),
                                passed: true,
                                expected: Some(serde_json::json!({
                                    "module": request.module,
                                    "op": request.kind(),
                                    "expect": expected,
                                })),
                                actual: Some(reply.clone()),
                                diff: None,
                                matched_node_ids: Vec::new(),
                                message: Some(summary),
                            });
                        return exec;
                    }
                }
            }
            StepExec::backend_error(&error, backend.id(), request.kind())
        }
    }
}

/// Match `expected` as a **subset** of `actual`; `Some(path)` names the first
/// place they differ.
///
/// * objects: every expected key must exist and match (extra actual keys are
///   allowed, so a scenario names only the fields it cares about);
/// * arrays: same length, element-wise subset (a shorter expectation is a
///   failure, so `actions: []` really means "no actions");
/// * everything else: equality.
fn json_subset(expected: &serde_json::Value, actual: &serde_json::Value) -> Option<String> {
    match (expected, actual) {
        (serde_json::Value::Object(expected), serde_json::Value::Object(actual)) => {
            for (key, value) in expected {
                let Some(actual) = actual.get(key) else {
                    return Some(format!("/{key} (missing)"));
                };
                if let Some(path) = json_subset(value, actual) {
                    return Some(format!("/{key}{path}"));
                }
            }
            None
        }
        (serde_json::Value::Array(expected), serde_json::Value::Array(actual)) => {
            if expected.len() != actual.len() {
                return Some(format!(
                    " (array length: expected {}, got {})",
                    expected.len(),
                    actual.len()
                ));
            }
            for (index, (expected, actual)) in expected.iter().zip(actual).enumerate() {
                if let Some(path) = json_subset(expected, actual) {
                    return Some(format!("/{index}{path}"));
                }
            }
            None
        }
        (serde_json::Value::Object(_), _) | (serde_json::Value::Array(_), _) => {
            Some(format!(" (expected {expected}, got {actual})"))
        }
        _ if expected == actual => None,
        _ => Some(format!(" (expected {expected}, got {actual})")),
    }
}

/// A one-line summary of a `service_ctl` reply (evidence, never a pass claim).
fn summarize_reply(reply: &serde_json::Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for key in [
        "attached",
        "scheduled",
        "delivered_to",
        "applied",
        "delivered",
        "connections",
    ] {
        if let Some(value) = reply.get(key) {
            if !value.is_null() {
                parts.push(format!("{key}={value}"));
            }
        }
    }
    if let Some(note) = reply["value"]["effects_note"].as_str() {
        parts.push(note.to_string());
    }
    if parts.is_empty() {
        "ok".to_string()
    } else {
        parts.join(" ")
    }
}

fn input_step(
    backend: &mut dyn Backend,
    action: &InputAction,
    caps: Capabilities,
    previous: Option<&SessionObservation>,
    last_frame_seq: Option<u64>,
    // A11YPACE: a tap's explicit `expect_change` claim (`Some(false)` = "the
    // effect is transient, no change claimed"). `None` for every other action.
    change_claim: Option<bool>,
) -> StepExec {
    match backend.input(action) {
        Ok(observation) => {
            if let Some(failure) = observation_binding_error(backend.id(), &observation) {
                return failure;
            }
            if matches!(action, InputAction::Type { .. }) {
                let focused = raydo_protocol::ui::focused_input_node(&observation.tree);
                if let Some(delivery) = observation.input.as_ref() {
                    if crate::backend::unhandled_without_focus(delivery, focused) {
                        let error = crate::backend::unhandled_without_focus_error(
                            action.kind(),
                            delivery,
                            focused,
                        );
                        let mut failed =
                            StepExec::backend_error(&error, backend.id(), action.kind());
                        failed.delivery = observation.input.clone();
                        failed.settle = observation.settle.clone();
                        failed.observation = Some(observation);
                        return failed;
                    }
                }
            }
            // The action must complete a new frame; assertions about its effect
            // bind to it instead of an older traversal.
            if let Some(previous_seq) = last_frame_seq {
                if observation.frame.frame_seq <= previous_seq {
                    return no_fresh_frame_failure(previous_seq, &observation, action.kind());
                }
            }
            let mut exec = if matches!(action, InputAction::Tap { .. }) {
                let evaluated = eval_tap_change(previous, &observation, caps, change_claim);
                if evaluated.result.passed {
                    StepExec::passed_assertion(evaluated)
                } else {
                    StepExec::failed(evaluated)
                }
            } else {
                StepExec::pass()
            };
            exec.delivery = observation.input.clone();
            exec.observation = Some(observation);
            exec
        }
        Err(error) => {
            // REL3E: a failed/timed-out settle still has the delivery evidence.
            // A tap nothing consumed produces no new frame and *will* time out;
            // the step must still say `handled: false` and name what it hit, or
            // the agent is back to guessing from `state_changed`.
            let mut exec = StepExec::backend_error(&error, backend.id(), action.kind());
            exec.delivery = backend.last_input_delivery();
            exec
        }
    }
}

/// Resolve a scenario swipe's two points: explicit `from`/`to`, or
/// `direction` (+ optional `distance`) over the backend's live display.
///
/// Coordinates are display pixels, the same space as a tap and tree bounds. A
/// backend that cannot report its display size cannot resolve a direction, and
/// says so instead of guessing a screen.
fn swipe_endpoints(
    backend: &dyn Backend,
    from: Option<Point>,
    to: Option<Point>,
    direction: Option<SwipeDirection>,
    distance: Option<u32>,
) -> Result<((f32, f32), (f32, f32)), BackendError> {
    match (from, to) {
        (Some(from), Some(to)) => Ok(((from.x as f32, from.y as f32), (to.x as f32, to.y as f32))),
        (None, None) => {
            let direction = direction.ok_or_else(|| BackendError::Error {
                code: ErrorCode::InvalidArgument,
                detail: "a swipe needs `from`/`to` points or a `direction`".to_string(),
            })?;
            let (width, height) = backend.display_size().ok_or_else(|| BackendError::Error {
                code: ErrorCode::UnsupportedAssertion,
                detail: format!(
                    "this backend does not report its display size, so a direction-only swipe \
                     ({direction:?}) cannot be resolved into screen points; name `from` and `to` \
                     explicitly"
                ),
            })?;
            Ok(direction.endpoints(distance, width, height))
        }
        _ => Err(BackendError::Error {
            code: ErrorCode::InvalidArgument,
            detail: "a swipe needs both `from` and `to` points".to_string(),
        }),
    }
}

/// The gesture duration a swipe step asks for (`fling` shortens the default).
fn swipe_duration(duration_ms: Option<u64>, fling: bool) -> u64 {
    duration_ms
        .unwrap_or(if fling { 120 } else { 400 })
        .clamp(1, 30_000)
}

/// A `scroll_until` step: a bounded search whose found node comes from a
/// settled observation (REL3S).
///
/// The backend owns the per-attempt gesture + fresh traversal (the ART engine
/// reuses the same `SessionBackend::scroll_until` the CLI/MCP path uses). This
/// only enforces the executor's own rules: the returned observation must bind a
/// frame, it must be newer than the previous step's frame, and the search report
/// travels in the step's `input.until` evidence.
fn scroll_until_step(
    backend: &mut dyn Backend,
    selector: &raydo_protocol::Selector,
    from: (f32, f32),
    to: (f32, f32),
    duration_ms: u64,
    fling: bool,
    max_attempts: usize,
    last_frame_seq: Option<u64>,
) -> StepExec {
    let describe = serde_json::to_value(selector).unwrap_or(serde_json::Value::Null);
    match backend.scroll_until(selector, from, to, duration_ms, fling, max_attempts) {
        Ok((report, observation)) => {
            if let Some(failure) = observation_binding_error(backend.id(), &observation) {
                return failure;
            }
            if let Some(previous_seq) = last_frame_seq {
                if observation.frame.frame_seq <= previous_seq {
                    return no_fresh_frame_failure(previous_seq, &observation, "scroll_until");
                }
            }
            let mut exec = StepExec::pass();
            exec.delivery = observation
                .input
                .clone()
                .or_else(|| backend.last_input_delivery());
            exec.until = Some(serde_json::json!({
                "selector": describe,
                "found": true,
                "attempts": report.attempts,
                "frame_seq": report.frame_seq,
            }));
            exec.observation = Some(observation);
            exec
        }
        Err(error) => {
            let mut exec = StepExec::backend_error(&error, backend.id(), "scroll_until");
            exec.delivery = backend.last_input_delivery();
            // Keep the search report even on a miss: the error details already
            // carry the attempts and the last tree's texts, and this block is
            // the step-shaped view of the same facts. REL3H: a search that
            // reached the end of the list says so (`end_of_list: true`) instead
            // of looking like a node that was never rendered.
            if let BackendError::Protocol {
                code: ErrorCode::ElementNotFound | ErrorCode::EndOfList,
                details: Some(details),
                ..
            } = &error
            {
                exec.until = Some(serde_json::json!({
                    "selector": details.get("selector").cloned().unwrap_or(describe),
                    "found": false,
                    "end_of_list": details.get("end_of_list").cloned().unwrap_or(serde_json::Value::Bool(false)),
                    "attempts": details.get("attempts").cloned().unwrap_or(serde_json::Value::Null),
                    "max_attempts": details.get("max_attempts").cloned().unwrap_or(serde_json::Value::Null),
                    "frame_seq": details.get("last_frame_seq").cloned().unwrap_or(serde_json::Value::Null),
                    "last_tree_texts": details.get("last_tree_texts").cloned().unwrap_or(serde_json::Value::Null),
                }));
            }
            exec
        }
    }
}

/// The attempts a step took, when it performed more than one.
///
/// Today the only multi-attempt step is `scroll_until`: the backend contract is
/// one real gesture **plus** a fresh settled traversal per attempt, and its
/// report's `attempts` is the attempt that found the selector (1-based) - or the
/// number of attempts when the search missed. So attempts `1..n-1` did not find
/// it and attempt `n` is the step's own outcome: the same facts whether the step
/// passed or missed, and never a second step entry.
fn step_attempts(
    until: Option<&serde_json::Value>,
    error: Option<&ProtocolError>,
) -> Vec<StepAttempt> {
    let Some(until) = until else {
        return Vec::new();
    };
    let Some(taken) = until.get("attempts").and_then(serde_json::Value::as_u64) else {
        return Vec::new();
    };
    // One attempt is the step's own outcome; there is no retry to report.
    if taken <= 1 {
        return Vec::new();
    }
    let taken = usize::try_from(taken).unwrap_or(usize::MAX);
    let found = until
        .get("found")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let frame_seq = until.get("frame_seq").and_then(serde_json::Value::as_u64);
    let mut out = Vec::with_capacity(taken);
    for attempt in 1..=taken {
        let last = attempt == taken;
        let matched = last && found;
        let status = if matched { Status::Pass } else { Status::Fail };
        let reason = if matched {
            "selector visible in this attempt's settled traversal".to_string()
        } else if last {
            // REL3H/REL3H2: the final attempt's reason is the search's own
            // answer, never a generic "exhausted" when the backend said *why*
            // it stopped - an end of the list and a gesture the app did not
            // consume are different facts with different next actions, and both
            // live in this one history rather than in a second structure.
            match error.map(|error| error.code) {
                Some(ErrorCode::EndOfList) => {
                    "end_of_list: two consumed gestures in a row moved nothing, so this \
                     direction has no more content"
                        .to_string()
                }
                Some(ErrorCode::ElementNotFound)
                    if error
                        .and_then(|error| error.details.as_ref())
                        .and_then(|details| details.get("gesture_consumed"))
                        .and_then(serde_json::Value::as_bool)
                        == Some(false) =>
                {
                    let why = error
                        .and_then(|error| error.details.as_ref())
                        .and_then(|details| details.get("reason"))
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("not_handled");
                    format!(
                        "gesture not consumed (swipe missed the scroller?): the app window \
                         answered finishInputEvent(handled) = false ({why}), so this attempt \
                         searched nothing new"
                    )
                }
                _ => {
                    "selector not visible after this attempt's settled traversal (search exhausted)"
                        .to_string()
                }
            }
        } else {
            "selector not visible in this attempt's settled traversal".to_string()
        };
        let mut record = StepAttempt::new(attempt, status, reason);
        if last {
            if let Some(frame_seq) = frame_seq {
                record = record.with_frame(frame_seq);
            }
        }
        out.push(record);
    }
    out
}

fn environment_step(
    backend: &mut dyn Backend,
    caps: Capabilities,
    change: EnvironmentChange,
) -> StepExec {
    if !caps.environment {
        return StepExec::unsupported(
            Capability::Environment,
            format!("the backend cannot apply `{}`", change.kind()),
        );
    }
    match backend.configure(&change) {
        Ok(()) => StepExec::pass(),
        Err(error) => StepExec::backend_error(&error, backend.id(), change.kind()),
    }
}

/// Evaluate one assertion against the live tree.
///
/// **`timeout_ms` is a real, event-driven wait (NET4).** The scenario schema
/// documents it as "the runtime waits for a matching frame/tree, never for a
/// fixed sleep", but this function used to take a single `observe()` and return —
/// the same defect W17 fixed for `wait_for` (one observation, ~1 ms, even with a
/// 15 s budget). Measured consequence: `scenarios/net-check.yaml` asserts
/// `exact "HTTP 200"` with `timeout_ms: 60000` on a status line the app fills in
/// from a background fetch; roughly 1 run in 18 sampled the tree while it still
/// read `pending` and failed a scenario that passes on the next sample.
///
/// The wait keeps the assertion's own rule: every poll evaluates the *same*
/// predicate, and only a genuine pass ends the wait early. A poll that fails is
/// only "not yet" while the deadline is open; when it closes, the last
/// evaluation (with its diff and observation) is the step's verdict — never a
/// timeout that claims to have checked something it did not.
fn observation_assertion(
    backend: &mut dyn Backend,
    evaluate: impl Fn(&SessionObservation) -> Evaluated,
    context: &str,
    bound_frame_seq: Option<u64>,
    timeout_ms: Option<u64>,
    settle: Option<StepSettle>,
) -> StepExec {
    // REL3A: `settle: content` (and the auto fallback) is a rule about a
    // *fresh* observation; an assertion that only reads the frame a previous
    // step bound cannot apply it retroactively. Remember which rule the
    // assertion asked for so the record it publishes is the rule actually used.
    let requested = ObservationSettle::from_step(settle);
    let mut waited_ms = 0u64;
    let mut fell_back_from: Option<&'static str> = None;

    // 1) The bound frame first: an assertion that already holds costs no
    //    traversal, exactly as before REL3A. Its mode is the mode that bound it.
    let first = match backend.observe() {
        Ok(observation) => {
            if let Some(failure) = observation_binding_error(backend.id(), &observation) {
                return failure;
            }
            if let Some(bound) = bound_frame_seq {
                if observation.frame.frame_seq != bound {
                    return frame_binding_failure(bound, &observation);
                }
            }
            if let Some(failure) = meaningful_error(&observation) {
                return failure;
            }
            let evaluated = evaluate(&observation);
            // REL3A §2: a content verdict needs a second content-settled
            // observation at least one window later. When a `timeout_ms` gives
            // us the room to take it, do not short-circuit on the bound frame's
            // content record: go through the poll loop (which confirms it).
            // Without `timeout_ms` the old cheap single-observation path is
            // unchanged (see AGENT_GUIDE: `settle` takes effect with
            // `timeout_ms` on assertions).
            let bound_is_content = observation
                .settle
                .as_ref()
                .and_then(|settle| settle.get("mode"))
                .and_then(serde_json::Value::as_str)
                == Some("content");
            let needs_content_confirmation = timeout_ms.is_some()
                && (requested == Some(ObservationSettle::Content)
                    || (requested.is_none() && bound_is_content));
            if evaluated.result.passed && !needs_content_confirmation {
                let mut exec = StepExec::passed_assertion(evaluated);
                exec.settle = settle_record_of(
                    &observation,
                    requested.unwrap_or(ObservationSettle::Strict),
                    0,
                    None,
                );
                exec.observation = Some(observation);
                return exec;
            }
            Some((observation, evaluated))
        }
        Err(error) => return StepExec::backend_error(&error, backend.id(), context),
    };

    // 2) REL3A: `timeout_ms` is a real wait. Poll *fresh* settled observations
    //    until the condition holds or the deadline passes. A poll is a new
    //    traversal, so the assertion no longer describes the previous step's
    //    frame - it describes the frame it actually judged, and the executor's
    //    ledger rebinds to it (`rebinds_bound_frame`).
    let Some(timeout_ms) = timeout_ms else {
        let (observation, evaluated) = first.expect("a failed evaluation is present");
        let mut exec = StepExec::failed(evaluated);
        exec.settle = settle_record_of(
            &observation,
            requested.unwrap_or(ObservationSettle::Strict),
            0,
            None,
        );
        exec.observation = Some(observation);
        return exec;
    };
    let started = Instant::now();
    let deadline = Duration::from_millis(timeout_ms);
    let mut interval = Duration::from_millis(WAIT_FOR_POLL_INTERVAL_MS);
    let mut attempts = 0u64;
    let mut last_evaluated: Option<(SessionObservation, Evaluated)> = first;
    let mut unsettled: Option<BackendError> = None;
    // The same two-consecutive-content-observations rule as `wait_for`.
    let content_window = Duration::from_millis(crate::settle::content_window_ms(None));
    let mut content_confirmation: Option<Instant> = None;
    loop {
        attempts += 1;
        let mode = match requested {
            Some(mode) => mode,
            None if fell_back_from.is_some() => ObservationSettle::Content,
            None => ObservationSettle::Strict,
        };
        // REL3A: scoped to this observation; strict is restored on every exit.
        let mut scope = ObservationScope::new(backend, mode);
        let backend = scope.backend();
        let attempt_started = Instant::now();
        match backend.refresh() {
            Err(error) if is_settle_timeout(&error) => {
                waited_ms += attempt_started.elapsed().as_millis() as u64;
                content_confirmation = None;
                if requested.is_none() && mode == ObservationSettle::Strict {
                    // The same auto rule as `wait_for`: the event settle cannot
                    // settle this screen, so try the content-stable rule instead
                    // of spending the whole budget on a rule that cannot win.
                    fell_back_from = Some(ObservationSettle::Strict.as_str());
                    continue;
                }
                unsettled = Some(error);
            }
            Ok(observation) => {
                unsettled = None;
                if let Some(failure) = observation_binding_error(backend.id(), &observation) {
                    return failure;
                }
                if let Some(failure) =
                    settled_observation_error(context, &observation, mode, requested.is_some())
                {
                    return failure;
                }
                if let Some(failure) = meaningful_error(&observation) {
                    return failure;
                }
                let evaluated = evaluate(&observation);
                let settled = settle_record_of(
                    &observation,
                    mode,
                    waited_ms + attempt_started.elapsed().as_millis() as u64,
                    fell_back_from,
                );
                let observed_at = Instant::now();
                let passed = evaluated.result.passed;
                last_evaluated = Some((observation.clone(), evaluated));
                if passed {
                    let confirmed = mode != ObservationSettle::Content
                        || content_confirmation.is_some_and(|first| {
                            observed_at.duration_since(first) >= content_window
                        });
                    if confirmed {
                        let mut exec =
                            StepExec::passed_assertion(last_evaluated.take().expect("just set").1);
                        exec.settle = settled;
                        exec.observation = Some(observation);
                        return exec;
                    }
                    content_confirmation.get_or_insert(observed_at);
                } else {
                    content_confirmation = None;
                }
            }
            Err(error) => return StepExec::backend_error(&error, backend.id(), context),
        }
        let elapsed = started.elapsed();
        if elapsed >= deadline {
            // REL3A §3: a step that could not obtain a *settled* observation
            // fails as an infra timeout, never as an app assertion failure and
            // never as a pass. A settled observation that simply did not match
            // is an ordinary assertion failure, and says when it gave up.
            if let Some(error) = unsettled.take() {
                let mut failure = StepExec::backend_error(&error, backend.id(), context);
                failure.settle = Some(crate::settle::observation_settle_record(
                    requested.unwrap_or(ObservationSettle::Content),
                    false,
                    waited_ms,
                    crate::settle::SETTLE_REASON_UNSETTLED,
                ));
                return failure;
            }
            let Some((observation, evaluated)) = last_evaluated.take() else {
                return StepExec::failed_backend(&BackendError::Protocol {
                    code: ErrorCode::Timeout,
                    detail: format!("{context}: no settled observation within {timeout_ms} ms"),
                    hint: Some(
                        "An assertion needs a settled observation of the rule it reports. \
                         Nothing it judged was settled, so this is an infra timeout and never a \
                         pass."
                            .to_string(),
                    ),
                    details: Some(serde_json::json!({
                        "reason": "settle-timeout",
                        "timeout_ms": timeout_ms,
                        "attempts": attempts,
                    })),
                });
            };
            let mut exec = StepExec::failed(evaluated);
            exec.settle = settle_record_of(
                &observation,
                requested.unwrap_or(ObservationSettle::Strict),
                waited_ms,
                fell_back_from,
            );
            exec.observation = Some(observation);
            if let Some(error) = exec.error.as_mut() {
                let mut details = error
                    .details
                    .take()
                    .unwrap_or_else(|| serde_json::json!({}));
                if let Some(object) = details.as_object_mut() {
                    object.insert("timeout_ms".into(), serde_json::json!(timeout_ms));
                    object.insert(
                        "waited_ms".into(),
                        serde_json::json!(elapsed.as_millis() as u64),
                    );
                    object.insert("attempts".into(), serde_json::json!(attempts));
                }
                error.details = Some(details);
            }
            return exec;
        }
        let remaining = deadline.saturating_sub(elapsed);
        if remaining.is_zero() {
            continue;
        }
        std::thread::sleep(interval.min(remaining));
        interval = (interval * 2).min(Duration::from_millis(WAIT_FOR_MAX_POLL_INTERVAL_MS));
    }
}

/// REL3A §2: the settle record an observation publishes.
///
/// The backend's own record wins (it names what it measured: `bound`,
/// `window_ms`, `traversals`, `signature`, ...); it is normalised to always
/// carry `mode`, `settled`, `waited_ms` and `reason`. A backend that reported no
/// record gets an executor record that says so, never a made-up measurement.
fn settle_record_of(
    observation: &SessionObservation,
    mode: ObservationSettle,
    waited_ms: u64,
    fell_back_from: Option<&'static str>,
) -> Option<serde_json::Value> {
    let record = observation.settle.as_ref().map(|record| {
        let mut normalised = crate::settle::settle_record(record, waited_ms);
        if let Some(object) = normalised.as_object_mut() {
            if let Some(from) = fell_back_from {
                object.insert("fallback_from".into(), serde_json::json!(from));
                object.insert(
                    "fallback_reason".into(),
                    serde_json::json!(crate::settle::SETTLE_REASON_STRICT_FELL_BACK),
                );
            }
        }
        normalised
    });
    match record {
        Some(record) => Some(record),
        // No backend record: the backend did not confirm anything. REL3A §2: an
        // observation may never be labelled `mode: content` on the executor's
        // own say-so, so an unconfirmed auto fallback is reported as `strict`
        // with `fallback_unconfirmed: true` (and the mode that was asked for).
        None => Some({
            let unconfirmed = mode == ObservationSettle::Content;
            let reported_mode = if unconfirmed {
                ObservationSettle::Strict
            } else {
                mode
            };
            let reason = if unconfirmed {
                crate::settle::SETTLE_REASON_FALLBACK_UNCONFIRMED
            } else {
                crate::settle::SETTLE_REASON_SETTLED
            };
            let mut record =
                crate::settle::observation_settle_record(reported_mode, true, waited_ms, reason);
            if let Some(object) = record.as_object_mut() {
                if unconfirmed {
                    object.insert("fallback_unconfirmed".into(), serde_json::json!(true));
                    object.insert("requested_mode".into(), serde_json::json!(mode.as_str()));
                }
                if let Some(from) = fell_back_from {
                    object.insert("fallback_from".into(), serde_json::json!(from));
                }
            }
            record
        }),
    }
}

/// REL3A §1: a step that explicitly asked for `settle: content` must receive a
/// content-settled observation of the frame it binds; otherwise the rule was not
/// applied and the step fails closed instead of letting a strict or fast
/// observation stand in for it.
fn settled_observation_error(
    context: &str,
    observation: &SessionObservation,
    mode: ObservationSettle,
    explicit: bool,
) -> Option<StepExec> {
    if mode != ObservationSettle::Content || !explicit {
        return None;
    }
    let settled = observation.settle.as_ref().is_some_and(|settle| {
        settle.get("mode").and_then(serde_json::Value::as_str) == Some("content")
            && settle.get("settled").and_then(serde_json::Value::as_bool) == Some(true)
            && settle.get("frame_seq").and_then(serde_json::Value::as_u64)
                == Some(observation.frame.frame_seq)
    });
    if settled {
        return None;
    }
    Some(StepExec::failed_backend(&BackendError::Protocol {
        code: ErrorCode::UnsupportedAssertion,
        detail: format!(
            "{context}: `settle: content` was requested but this observation carries no settled \
             content record for its own frame, so the content-stable rule was not applied",
        ),
        hint: Some(
            "An unapplied settle rule never passes. Run the step on the ART engine (which \
             implements `settle: content`), or drop the option and say what rule actually backs \
             the observation."
                .to_string(),
        ),
        details: Some(serde_json::json!({
            "reason": "content_settle_unhonored",
            "observation_frame_seq": observation.frame.frame_seq,
            "settle": observation.settle,
        })),
    }))
}

/// Steps that establish (or deliberately wait for) a new completed frame. A pure
/// assertion step must describe the frame one of these left behind.
fn frame_advancing_step(step: &Step) -> bool {
    if let Some(StepRef::ServiceCtl(ctl)) = step.as_step() {
        return reloads_app(ctl);
    }
    matches!(
        step.as_step(),
        Some(
            StepRef::Launch(_)
                | StepRef::WaitFor(_)
                | StepRef::Tap(_)
                | StepRef::LongPress(_)
                | StepRef::Swipe(_)
                | StepRef::ScrollUntil(_)
                | StepRef::Type(_)
                | StepRef::Key(_)
                | StepRef::Back(_)
                | StepRef::Rotate(_)
                | StepRef::Reset(_)
                | StepRef::Capture(_)
                | StepRef::AssertScreenshot(_)
                | StepRef::AssertRegion(_)
        )
    )
}

/// The advisor's structural binding rule: a screenshot and the UI tree it is
/// asserted against must be one `SessionObservation`, so a tree or screenshot
/// from a different frame sequence can never back a pass.
fn observation_binding_error(backend: &str, observation: &SessionObservation) -> Option<StepExec> {
    let detail = observation.binding_violation()?;
    let error = ProtocolError::new(
        ErrorCode::Internal,
        format!("backend returned an unbound observation: {detail}"),
    )
    .with_hint(
        "A screenshot and its UI tree must describe the same completed frame/traversal. \
         Fix the backend; do not weaken the assertion.",
    )
    .with_details(serde_json::json!({
        "backend": backend,
        "frame_seq": observation.frame.frame_seq,
        "tree_frame_seq": observation.tree.frame.frame_seq,
    }));
    Some(StepExec {
        status: error.code.default_status(),
        error: Some(error),
        assertions: Vec::new(),
        observation: None,
        produced_frame: None,
        session: None,
        launch_abi: None,
        launch_translated: None,
        settle: None,
        delivery: None,
        until: None,
        warnings: Vec::new(),
        launch_called: false,
    })
}

/// A blank/placeholder frame must never satisfy a UI or screenshot assertion.
/// A strict-settle deadline that elapsed inside one observation (P12b's
/// `settle_timeout_error`: code `TIMEOUT` with the guest's `settle` record in
/// the details). Any other timeout or error is not this.
fn is_settle_timeout(error: &BackendError) -> bool {
    matches!(
        error,
        BackendError::Protocol { code: ErrorCode::Timeout, details: Some(details), .. }
            if details.get("settle").is_some()
    )
}

fn meaningful_error(observation: &SessionObservation) -> Option<StepExec> {
    if observation.frame.meaningful {
        return None;
    }
    let error = ProtocolError::new(
        ErrorCode::NoFreshFrame,
        format!(
            "frame {} is not meaningful (blank/placeholder)",
            observation.frame.frame_seq
        ),
    )
    .with_hint(
        "A non-meaningful frame must never satisfy a UI or screenshot assertion; wait for or \
         capture a real rendered frame first.",
    )
    .with_details(serde_json::json!({
        "frame_seq": observation.frame.frame_seq,
        "cause_id": observation.frame.cause_id,
    }));
    Some(StepExec {
        status: error.code.default_status(),
        error: Some(error),
        assertions: Vec::new(),
        observation: None,
        produced_frame: None,
        session: None,
        launch_abi: None,
        launch_translated: None,
        settle: None,
        delivery: None,
        until: None,
        warnings: Vec::new(),
        launch_called: false,
    })
}

/// An input step that asked for the `settle: fast` navigation rule.
fn fast_input_step(step: &Step) -> bool {
    match step.as_step() {
        Some(StepRef::Tap(tap)) => matches!(tap.settle, Some(StepSettle::Fast)),
        Some(StepRef::LongPress(press)) => matches!(press.settle, Some(StepSettle::Fast)),
        Some(StepRef::Swipe(swipe)) => matches!(swipe.settle, Some(StepSettle::Fast)),
        Some(StepRef::Type(ty)) => matches!(ty.settle, Some(StepSettle::Fast)),
        Some(StepRef::Key(key)) => matches!(key.settle, Some(StepSettle::Fast)),
        _ => false,
    }
}

/// SE1: did this step opt into the per-step pixel-change requirement?
///
/// Only the input actions that carry a strict settle record may ask for it:
/// `tap`, `type`, `key` and `back`. Every other step kind has no after-action
/// frame of its own, so it cannot express the rule.
fn expect_change_requested(step: &Step) -> bool {
    match step.as_step() {
        // A11YPACE: only an explicit `expect_change: true` is a claim. A tap's
        // unset value is the "auto" tree rule (which `eval_tap_change` runs),
        // and `false` means the effect is transient: delivered, no change
        // claimed.
        Some(StepRef::Tap(tap)) => tap.expect_change == Some(true),
        Some(StepRef::LongPress(press)) => press.expect_change,
        Some(StepRef::Swipe(swipe)) => swipe.expect_change,
        Some(StepRef::Type(ty)) => ty.expect_change,
        Some(StepRef::Key(key)) => key.expect_change,
        Some(StepRef::Back(back)) => back.expect_change,
        _ => false,
    }
}

/// REL3H2: the scenario's own `expect_handled` claim for an input step.
///
/// `Some(true)` means "the app must consume this gesture", `Some(false)` means
/// "this press is expected to be a no-op" (it silences the warning), and `None`
/// (the default) means the step passes as measured and carries
/// `INPUT_UNHANDLED`. Steps that inject no input have no claim.
fn expect_handled_requested(step: &Step) -> Option<bool> {
    match step.as_step() {
        Some(StepRef::Tap(tap)) => tap.expect_handled,
        Some(StepRef::LongPress(press)) => press.expect_handled,
        Some(StepRef::Swipe(swipe)) => swipe.expect_handled,
        Some(StepRef::Type(ty)) => ty.expect_handled,
        Some(StepRef::Key(key)) => key.expect_handled,
        Some(StepRef::Back(back)) => back.expect_handled,
        _ => None,
    }
}

/// REL3H2: the app window's own `finishInputEvent(handled)` answer for a step.
///
/// `Some(false)` is the app's proof that nothing consumed the gesture;
/// `Some(true)` the proof that something did; `None` means the guest did not ack
/// every event (unknown, never a guess - REL3E's rule).
fn step_handled(exec: &StepExec) -> Option<bool> {
    exec.delivery.as_ref().and_then(|delivery| delivery.handled)
}

/// REL3H2: `expect_handled: true` on a gesture nothing consumed is a failed
/// claim, never a pass.
///
/// REL3H turned a delivered-but-unhandled input into a *settled* observation
/// (instead of a `TIMEOUT`), which is honest about the settle and silent about
/// the flow: a scenario whose tap missed the control passed. `expect_handled:
/// true` is the opt-in that says "this press must reach something", and an
/// unhandled ack then fails with `INPUT_NOT_HANDLED` (error class `assertion`),
/// naming what the point hit. `handled: null` (no complete ack) cannot verify
/// the claim either, so it is `UNSUPPORTED_ASSERTION` - fail closed, never a
/// silent pass.
fn expect_handled_failure(step: &Step, exec: &StepExec) -> Option<StepExec> {
    if expect_handled_requested(step) != Some(true) || exec.status != Status::Pass {
        return None;
    }
    let handled = step_handled(exec);
    if handled == Some(true) {
        return None;
    }
    let delivery = exec.delivery.as_ref();
    let target = delivery.and_then(|delivery| delivery.target.clone());
    let settle = delivery.and_then(|delivery| delivery.settle.clone());
    let (published, acked) = delivery
        .map(|delivery| (delivery.published, delivery.acks.len()))
        .unwrap_or((0, 0));
    let error = if handled == Some(false) {
        BackendError::Protocol {
            code: ErrorCode::InputNotHandled,
            detail: format!(
                "{}: `expect_handled: true` and the app window acknowledged the gesture \
                 `finishInputEvent(handled) = false` ({acked}/{published} event(s) acked, every \
                 one unhandled) - the input was delivered and nothing consumed it",
                step.kind()
            ),
            hint: Some(ErrorCode::InputNotHandled.hint().to_string()),
            details: Some(serde_json::json!({
                "reason": "expect_handled",
                "handled": false,
                "step_kind": step.kind(),
                "published": published,
                "acked": acked,
                "target": target,
                "settle": settle,
            })),
        }
    } else {
        BackendError::Protocol {
            code: ErrorCode::UnsupportedAssertion,
            detail: format!(
                "{}: `expect_handled: true` cannot be verified - the guest did not ack every \
                 published event, so the app's handling of this gesture is unknown",
                step.kind()
            ),
            hint: Some(
                "An unverifiable handling claim never passes. Run the step on the ART engine \
                 (which reports the window's own `finishInputEvent(handled)` acks), or drop \
                 `expect_handled`."
                    .to_string(),
            ),
            details: Some(serde_json::json!({
                "reason": "expect_handled_unverified",
                "handled": serde_json::Value::Null,
                "step_kind": step.kind(),
                "published": published,
                "acked": acked,
                "target": target,
                "settle": settle,
            })),
        }
    };
    let mut failure = StepExec::failed(Evaluated {
        result: AssertionResult {
            kind: "expect_handled".to_string(),
            passed: false,
            expected: Some(serde_json::json!({"handled": true})),
            actual: Some(serde_json::json!({"handled": handled})),
            diff: Some(AssertionDiff {
                expected: serde_json::json!({"handled": true}),
                actual: serde_json::json!({"handled": handled}),
                path: Some("input.handled".to_string()),
                detail: Some(
                    "the app window's own finishInputEvent(handled) answer for this gesture"
                        .to_string(),
                ),
            }),
            matched_node_ids: Vec::new(),
            message: None,
        },
        error: Some(error),
    });
    // The failing step's tree/frame and delivery are still evidence.
    failure.observation = exec.observation.clone();
    failure.delivery = exec.delivery.clone();
    failure.settle = exec.settle.clone();
    Some(failure)
}

/// REL3H2: an unhandled input is never a silent plain pass.
///
/// A gesture the app window acknowledged `finishInputEvent(handled) = false` did
/// nothing, and REL3H lets that step pass (a delivered no-op on an honest,
/// stable screen is a settled observation, not a timeout). Passing silently is
/// the false-green half: an agent that reads only `status` cannot tell "the tap
/// worked" from "nothing was there to tap". The step stays exactly as measured
/// and carries a structured `INPUT_UNHANDLED` warning - in the step JSON and in
/// the verdict's `provenance.warnings[]` - unless the scenario says the no-op
/// was intended (`expect_handled: false`).
fn input_unhandled_warning(
    step: &Step,
    index: usize,
    exec: &StepExec,
) -> Option<serde_json::Value> {
    if exec.status != Status::Pass || expect_handled_requested(step).is_some() {
        return None;
    }
    if step_handled(exec) != Some(false) {
        return None;
    }
    let delivery = exec.delivery.as_ref()?;
    let unhandled: Vec<u64> = delivery
        .acks
        .iter()
        .filter(|ack| !ack.handled)
        .map(|ack| ack.seq)
        .collect();
    let target = delivery.target.clone();
    let hint =
        raydo_protocol::ui::handling_hint(target.as_ref(), Some(false), delivery.visual_change);
    Some(serde_json::json!({
        "code": raydo_protocol::provenance::WARN_INPUT_UNHANDLED,
        "step": index,
        "step_kind": step.kind(),
        "message": format!(
            "step {index} ({}): the gesture was delivered and the app window acknowledged every \
             event `finishInputEvent(handled) = false` - nothing consumed it. The step is `pass` \
             because it made no change claim; it is not evidence that the input reached a control.",
            step.kind()
        ),
        "hint": hint.unwrap_or_else(|| {
            "Set `expect_handled: true` on this step to make the app's handling a hard \
             requirement (it then fails with INPUT_NOT_HANDLED), or `expect_handled: false` when \
             the no-op press is intended and this warning should not be reported."
                .to_string()
        }),
        "handled": false,
        "published": delivery.published,
        "acked": delivery.acks.len(),
        "unhandled": unhandled,
        "target": target,
    }))
}

/// REL3E: the `input` block of a step JSON.
///
/// `handled` is the app window's own `finishInputEvent(handled)` answer (`null`
/// when the guest did not ack every event), `target` is the resolved node plus
/// the hit-test at the injected point, and `expect_change` is `"auto"` for a tap
/// (whose `state_change` assertion is the step's own, not the scenario's) or the
/// scenario's explicit flag for `type`/`key`/`back`.
fn step_input(
    step: &Step,
    delivery: Option<&crate::backend::InputDelivery>,
    until: Option<&serde_json::Value>,
) -> Option<raydo_protocol::StepInputResult> {
    let expect_change = match step.as_step() {
        // A tap's state-change rule runs on every step, so an unflagged tap says
        // `"auto"` - never a silent `false` that hides the rule.
        Some(StepRef::Tap(tap)) => match tap.expect_change {
            Some(claim) => serde_json::json!(claim),
            None => serde_json::json!("auto"),
        },
        Some(StepRef::LongPress(press)) => serde_json::json!(press.expect_change),
        Some(StepRef::Swipe(swipe)) => serde_json::json!(swipe.expect_change),
        Some(StepRef::ScrollUntil(_)) => serde_json::json!(false),
        Some(StepRef::Type(ty)) => serde_json::json!(ty.expect_change),
        Some(StepRef::Key(key)) => serde_json::json!(key.expect_change),
        Some(StepRef::Back(back)) => serde_json::json!(back.expect_change),
        _ => return None,
    };
    let mut input = match delivery {
        None => raydo_protocol::StepInputResult {
            handled: None,
            handled_evidence: raydo_protocol::HandledEvidence::none(),
            target: serde_json::Value::Null,
            expect_change,
            until: None,
            handled_hint: None,
        },
        Some(delivery) => {
            let unhandled: Vec<u64> = delivery
                .acks
                .iter()
                .filter(|ack| !ack.handled)
                .map(|ack| ack.seq)
                .collect();
            // REL3I3/MERGE3I3: one ladder for both facts, so a step's `handled`
            // and the `handled_evidence.source` it rests on can never disagree.
            let any_handled = delivery.acks.iter().any(|ack| ack.handled);
            let target = delivery.target.clone();
            let evidence = raydo_protocol::HandledEvidence::new(
                raydo_protocol::ui::handled_source(
                    delivery.published,
                    delivery.acks.len(),
                    any_handled,
                    delivery.window_removed,
                ),
                delivery.published,
                delivery.acks.len(),
                unhandled,
            );
            raydo_protocol::StepInputResult {
                handled: raydo_protocol::ui::handled_answer(
                    delivery.handled,
                    delivery.published,
                    any_handled,
                    delivery.window_removed,
                ),
                handled_evidence: evidence,
                target: target.clone().unwrap_or(serde_json::Value::Null),
                expect_change,
                until: None,
                // The same one-line explanation an MCP reply carries, from the
                // same facts.
                handled_hint: raydo_protocol::ui::handling_hint(
                    target.as_ref(),
                    delivery.handled,
                    delivery.visual_change,
                ),
            }
        }
    };
    input.until = until.cloned();
    Some(input)
}

/// The artifact reference for one observation's frame, when it was captured.
///
/// The executor writes `frames/<seq>.png` for every observation that carried
/// PNG bytes, so the ref is only named when those bytes exist.
fn frame_ref(observation: Option<&SessionObservation>) -> serde_json::Value {
    let Some(observation) = observation else {
        return serde_json::Value::Null;
    };
    let seq = observation.frame.frame_seq;
    serde_json::json!({
        "frame_seq": seq,
        "frame": if observation.screenshot_png.is_some() {
            serde_json::Value::String(raydo_protocol::frame_file_name(seq))
        } else {
            serde_json::Value::Null
        },
    })
}

/// SE1: enforce an opt-in `expect_change: true` on an input step.
///
/// ADR-0026 decision 2 keeps the P12 rule: a step whose action drew but changed
/// no pixels still settles and passes, and its reply reports
/// `pixels_changed:false`. `expect_change: true` turns that measured fact into
/// a failure (`ASSERTION_FAILED`, `details.reason = "expect_change"`) with the
/// pre-action and post-action frame refs.
///
/// Three honesty rules:
/// * a step that already failed keeps its own error - it is the better evidence;
/// * "could not measure" never passes: a backend that returns no settle record
///   (or a fast label, which validation rejects) is `UNSUPPORTED_ASSERTION` -
///   the engine cannot supply the evidence, so the step is not a pass;
/// * the check runs on the settle record the reply reported, not on a second
///   pixel comparison invented here.
fn expect_change_failure(
    step: &Step,
    exec: &StepExec,
    previous: Option<&SessionObservation>,
) -> Option<StepExec> {
    if !expect_change_requested(step) || exec.status != Status::Pass {
        return None;
    }
    let observation = exec.observation.as_ref();
    let settle = observation
        .and_then(|observation| observation.input.as_ref())
        .and_then(|delivery| delivery.settle.as_ref());
    let pixels_changed = settle
        .and_then(|settle| settle.get("pixels_changed"))
        .and_then(serde_json::Value::as_bool);
    let fast = settle
        .and_then(|settle| settle.get("mode"))
        .and_then(serde_json::Value::as_str)
        == Some("fast");
    let before = frame_ref(previous);
    let after = frame_ref(observation);
    if pixels_changed == Some(true) {
        return None;
    }

    let (error, kind, diff_detail) = if !fast && pixels_changed == Some(false) {
        (
            BackendError::Protocol {
                code: ErrorCode::AssertionFailed,
                detail: format!(
                    "{}: the settled frame is pixel-identical to the pre-action frame \
                     (`settle.pixels_changed:false`); the step proved no visual change",
                    step.kind()
                ),
                hint: Some(
                    "The action was delivered and settled, but nothing on screen changed, so \
                     anything asserted afterwards would describe state this step never produced \
                     (GR4 G4c). Target the control that really writes the state, or drop \
                     `expect_change` if this action legitimately changes no pixels."
                        .to_string(),
                ),
                details: Some(serde_json::json!({
                    "reason": "expect_change",
                    "pixels_changed": false,
                    "step_kind": step.kind(),
                    "before": before,
                    "after": after,
                })),
            },
            "expect_change",
            "the settled frame did not change from the pre-action frame",
        )
    } else {
        (
            BackendError::Protocol {
                code: ErrorCode::UnsupportedAssertion,
                detail: format!(
                    "{}: `expect_change` cannot be verified on this backend/settle rule \
                     (no measured `settle.pixels_changed`)",
                    step.kind()
                ),
                hint: Some(
                    "A pixel-change claim needs a strict settle record that measures the pixels. \
                     Run the step on a backend that reports `pixels_changed` (the ART engine, \
                     strict settle), or drop `expect_change`; an unmeasured change never passes."
                        .to_string(),
                ),
                details: Some(serde_json::json!({
                    "reason": "expect_change",
                    "pixels_changed": serde_json::Value::Null,
                    "step_kind": step.kind(),
                    "settle": settle.cloned(),
                    "before": before,
                    "after": after,
                })),
            },
            "expect_change_unverified",
            "no measured `settle.pixels_changed` on the action's reply",
        )
    };
    let mut failure = StepExec::failed(Evaluated {
        result: AssertionResult {
            kind: kind.to_string(),
            passed: false,
            expected: Some(serde_json::json!({"pixels_changed": true})),
            actual: Some(serde_json::json!({"pixels_changed": pixels_changed})),
            diff: Some(AssertionDiff {
                expected: serde_json::json!({"pixels_changed": true}),
                actual: serde_json::json!({"pixels_changed": pixels_changed}),
                path: Some("settle.pixels_changed".to_string()),
                detail: Some(diff_detail.to_string()),
            }),
            matched_node_ids: Vec::new(),
            message: None,
        },
        error: Some(error),
    });
    // Keep the observation: the failing step's tree/frame are still evidence.
    failure.observation = observation.cloned();
    // REL3H2: and keep the delivery + settle record. REL3E's rule is that a
    // failing input step still says what the app did with the gesture
    // (`handled`, the acks, the resolved target); dropping them here made a
    // failed `expect_change` step report `handled: null` / `published: 0` - the
    // facts existed and the step hid them, which is the same false-evidence
    // class as a silent pass.
    failure.delivery = exec.delivery.clone();
    failure.settle = exec.settle.clone();
    Some(failure)
}

/// Total nodes in a tree (roots + descendants).
fn tree_node_count(tree: &raydo_protocol::UiTree) -> usize {
    fn count(node: &raydo_protocol::UiNode) -> usize {
        1 + node.children.iter().map(count).sum::<usize>()
    }
    tree.nodes.iter().map(count).sum()
}

/// REL3A: a tree/text assertion that **waited** (`timeout_ms`) judged a frame it
/// took itself, not the previous step's. That frame becomes the bound frame, so
/// a later strict capture/pixel assertion describes the freshest observation
/// instead of failing on a stale binding.
///
/// An assertion that did not wait keeps the existing rule: it describes the
/// frame the previous frame-advancing step left behind (its `frame_seq` must
/// equal `bound`).
fn rebinds_bound_frame(step: &Step, bound: Option<u64>, observed: u64) -> bool {
    if bound == Some(observed) {
        return false;
    }
    match step.as_step() {
        Some(StepRef::AssertText(assertion)) => assertion.timeout_ms.is_some(),
        Some(StepRef::AssertVisible(assertion) | StepRef::AssertNotVisible(assertion)) => {
            assertion.timeout_ms.is_some()
        }
        Some(StepRef::AssertState(assertion)) => assertion.timeout_ms.is_some(),
        Some(StepRef::AssertTree(assertion)) => assertion.timeout_ms.is_some(),
        // METRO4: it always takes a fresh traversal of its own.
        Some(StepRef::AssertJsError(_)) => true,
        _ => false,
    }
}

/// Steps that evaluate the bound frame itself (UI-tree assertions, a non-fresh
/// capture). After a `settle: fast` input these must fail closed.
/// `assert_screenshot`/`assert_region` take their own fresh strict capture, so
/// they are not blocked (advisor review of 6301c06).
fn binds_to_bound_frame(step: &Step) -> bool {
    match step.as_step() {
        Some(
            StepRef::AssertText(_)
            | StepRef::AssertVisible(_)
            | StepRef::AssertNotVisible(_)
            | StepRef::AssertState(_)
            | StepRef::AssertTree(_),
        ) => true,
        Some(StepRef::Capture(capture)) => !capture.fresh,
        _ => false,
    }
}

/// An assertion whose bound frame came from a `settle: fast` input. Fast is the
/// navigation rule (never assertion evidence), so this is a failed binding, not
/// an evaluation of a possibly unsettled frame.
fn fast_bound_failure(kind: &str) -> StepExec {
    let detail = "the bound frame came from a `settle: fast` input, which is navigation only; \
                  add a strict wait_for or a capture (fresh: true) before asserting";
    StepExec::failed(Evaluated {
        result: AssertionResult {
            kind: "frame_binding".to_string(),
            passed: false,
            expected: Some(serde_json::json!({"settle": "strict"})),
            actual: Some(serde_json::json!({"settle": "fast"})),
            diff: Some(AssertionDiff {
                expected: serde_json::json!({"settle": "strict"}),
                actual: serde_json::json!({"settle": "fast"}),
                path: Some("frame.settle".to_string()),
                detail: Some(detail.to_string()),
            }),
            matched_node_ids: Vec::new(),
            message: None,
        },
        error: Some(BackendError::Failed {
            code: ErrorCode::AssertionFailed,
            detail: format!("{kind}: {detail}"),
        }),
    })
}

/// SE2b: the settle record a step's evidence publishes.
///
/// Order matters: the action's own record first (it names the rule this step
/// applied and the frame it bound), then the session's sticky bound record, then
/// a record the backend attached to the step itself.
fn step_settle(
    observation: Option<&SessionObservation>,
    exec_settle: Option<&serde_json::Value>,
    step_ms: u64,
) -> Option<serde_json::Value> {
    // REL3A §2: the record a step's evidence publishes is always normalised to
    // `{mode, settled, waited_ms, reason}` so a caller can branch on the outcome
    // without knowing which engine produced it. `step_ms` is the fallback
    // `waited_ms` when the backend did not separate the settle from the action.
    // Order: the record the step itself produced (a wait/assert that applied a
    // rule of its own, a launch's content record), then the action's own record,
    // then the session's sticky bound record. REL3A: the first position matters
    // for `wait_for`/assertions, whose record names the rule that actually backed
    // *this* observation (including an auto fallback from strict).
    exec_settle
        .cloned()
        .or_else(|| {
            observation.and_then(|observation| {
                observation
                    .input
                    .as_ref()
                    .and_then(|input| input.settle.clone())
                    .or_else(|| observation.settle.clone())
            })
        })
        .map(|record| crate::settle::settle_record(&record, step_ms))
}

/// SE2: did a step request `settle: content` without receiving a content
/// record?
///
/// A backend that cannot implement the content rule must not answer as if it
/// had: the scenario asked for content-stable evidence, and a strict/fast (or
/// absent) record is not that. This is the one place the mode is enforced from
/// the scenario side, so no future backend can silently downgrade it.
fn content_settle_unhonored(step: &Step, exec: &StepExec) -> Option<StepExec> {
    let requested = match step.as_step() {
        Some(StepRef::Tap(tap)) => matches!(tap.settle, Some(StepSettle::Content)),
        Some(StepRef::LongPress(press)) => matches!(press.settle, Some(StepSettle::Content)),
        Some(StepRef::Swipe(swipe)) => matches!(swipe.settle, Some(StepSettle::Content)),
        Some(StepRef::Type(ty)) => matches!(ty.settle, Some(StepSettle::Content)),
        Some(StepRef::Key(key)) => matches!(key.settle, Some(StepSettle::Content)),
        Some(StepRef::Capture(capture)) => matches!(capture.settle, Some(StepSettle::Content)),
        Some(StepRef::Launch(launch)) => matches!(launch.settle, Some(StepSettle::Content)),
        _ => false,
    };
    if !requested || exec.status != Status::Pass {
        return None;
    }
    let settle = exec
        .observation
        .as_ref()
        .and_then(|observation| {
            // SE2b: the per-action record first. `observation.settle` is the
            // session-sticky bound record, which may describe an earlier
            // traversal; the input's own record describes *this* action.
            observation
                .input
                .as_ref()
                .and_then(|input| input.settle.clone())
                .or_else(|| observation.settle.clone())
        })
        .or_else(|| exec.settle.clone());
    // SE2b: a mode string alone is not proof. The record must say the content
    // window settled AND name the very frame the observation carries; a record
    // from another traversal (or one that timed out) never honours the step.
    // The frame identity is the observation's own frame; a `launch` step hands
    // back `produced_frame` instead of a full observation, so that frame is the
    // one the record must name.
    let observation_frame_seq = exec
        .observation
        .as_ref()
        .map(|observation| observation.frame.frame_seq)
        .or_else(|| exec.produced_frame.as_ref().map(|frame| frame.frame_seq));
    let honoured = settle.as_ref().is_some_and(|settle| {
        settle.get("mode").and_then(serde_json::Value::as_str) == Some("content")
            && settle.get("settled").and_then(serde_json::Value::as_bool) == Some(true)
            && settle.get("frame_seq").and_then(serde_json::Value::as_u64) == observation_frame_seq
    });
    if honoured {
        return None;
    }
    let mut failure = StepExec::failed(Evaluated {
        result: AssertionResult {
            kind: "settle".to_string(),
            passed: false,
            expected: Some(serde_json::json!({"settle": "content"})),
            actual: Some(settle.clone().unwrap_or(serde_json::Value::Null)),
            diff: Some(AssertionDiff {
                expected: serde_json::json!({"settle": "content"}),
                actual: settle.clone().unwrap_or(serde_json::Value::Null),
                path: Some("step.settle".to_string()),
                detail: Some(
                    "the step asked for `settle: content` but the backend returned no settled \
                     content record for the frame it bound, so the content-stable rule was not \
                     applied to this observation"
                        .to_string(),
                ),
            }),
            matched_node_ids: Vec::new(),
            message: None,
        },
        error: Some(BackendError::Protocol {
            code: ErrorCode::UnsupportedAssertion,
            detail: format!(
                "{}: `settle: content` was requested but this backend supplied no content \
                 settle record",
                step.kind()
            ),
            hint: Some(
                "An unapplied settle rule never passes. Run the step on the ART engine \
                 (which implements `settle: content`), or drop the option and say what rule \
                 actually backs the observation."
                    .to_string(),
            ),
            details: Some(serde_json::json!({
                "reason": "content_settle_unhonored",
                "step_kind": step.kind(),
                "observation_frame_seq": observation_frame_seq,
                "settle": settle,
            })),
        }),
    });
    failure.observation = exec.observation.clone();
    Some(failure)
}

/// SE2: a pixel/frame assertion whose bound frame was only content-settled.
///
/// `settle: content` proves that the UI tree content (text, nodes, bounds,
/// state) stopped changing for the window. It says nothing about the pixels,
/// which may still be animating, so a screenshot comparison, a region pixel
/// check or any other frame-pixel claim backed only by content stability is a
/// failed binding. The structured failure names the reason
/// (`content_settle_pixel`) and the content record that bound the frame, so the
/// caller cannot mistake it for a pixel mismatch.
fn content_settle_pixel_failure(
    step: &Step,
    bound_settle: Option<&serde_json::Value>,
) -> Option<StepExec> {
    let settle = bound_settle?;
    if settle.get("mode").and_then(serde_json::Value::as_str) != Some("content") {
        return None;
    }
    if !pixel_assertion_step(step) {
        return None;
    }
    let detail = format!(
        "{}: the bound frame was settled by `settle: content` (UI tree content stable), which \
         is not pixel evidence - the pixels may still be animating",
        step.kind()
    );
    let mut exec = StepExec::failed(Evaluated {
        result: AssertionResult {
            kind: "frame_binding".to_string(),
            passed: false,
            expected: Some(serde_json::json!({"settle": "strict", "pixel_evidence": true})),
            actual: Some(serde_json::json!({"settle": "content", "pixel_evidence": false})),
            diff: Some(AssertionDiff {
                expected: serde_json::json!({"settle": "strict", "pixel_evidence": true}),
                actual: serde_json::json!({"settle": "content", "pixel_evidence": false}),
                path: Some("frame.settle".to_string()),
                detail: Some(
                    "content settle proves the tree's text/nodes/bounds/state stopped changing; \
                     it never proves the pixels stopped changing"
                        .to_string(),
                ),
            }),
            matched_node_ids: Vec::new(),
            message: None,
        },
        error: Some(BackendError::Protocol {
            code: ErrorCode::AssertionFailed,
            detail,
            hint: Some(
                "A pixel/frame assertion needs a pixel-settled frame: use `settle: strict` \
                 (the default) and let the screen stop animating, or assert on the UI tree \
                 (assert_text/assert_visible/assert_state) which content settle may back."
                    .to_string(),
            ),
            details: Some(serde_json::json!({
                "reason": "content_settle_pixel",
                "step_kind": step.kind(),
                "settle": settle,
                "pixel_evidence": false,
            })),
        }),
    });
    exec.observation = None;
    Some(exec)
}

/// SE2b/SE2c: a **geometry** claim bound only to a content-settled frame.
///
/// The content signature cannot hash `bounds`/`visible_bounds`: on the very
/// screen ADR-0026 decision 3 names, a Reanimated timeline translates four views
/// and their reported rects differ by 1 px from one fresh traversal to the next
/// while every content field is identical
/// (`.cache/se2b/probe-trees.json`). Geometry therefore animates with the
/// pixels, so an assertion that reads it needs a strict (geometry-settled)
/// frame.
///
/// **Both** places a step can name a rectangle are geometry claims, and both are
/// refused (SE2c): an assertion's own `bounds` (`assert_text`/`assert_visible`/
/// `assert_not_visible`) **and** `selector.bounds`, which
/// [`raydo_protocol::ui::Selector::matches_node`] compares exactly. The selector
/// position is the dangerous one: on a still-drifting node the reported rect is
/// `0,101,…` instead of `0,100,…`, so the selector does not match, and
/// `assert_not_visible {selector: {text: "Error", bounds: [0,100,200,140]}}`
/// would report "node absent" — a pass — while the banner is on screen. The
/// same drift makes a *matching* selector-backed pass a single-frame
/// coincidence. `assert_state` has no `bounds` of its own but takes a selector,
/// so it is enumerated too.
///
/// Steps that *resolve* a target (`wait_for`, `tap`, `type`) are deliberately
/// NOT refused here: they compare their selector against a fresh traversal they
/// take themselves, not against the bound frame this guard is about (a content
/// input's own resolution is proven fresh by SE2c's fresh-resolution rule in the
/// engine).
fn content_settle_geometry_failure(
    step: &Step,
    bound_settle: Option<&serde_json::Value>,
) -> Option<StepExec> {
    let settle = bound_settle?;
    if settle.get("mode").and_then(serde_json::Value::as_str) != Some("content") {
        return None;
    }
    // Every assertion that takes a selector is enumerated; a new one must be
    // added here or its bounds claim would ride an un-hashed frame.
    let (claims_assertion_bounds, claims_selector_bounds) = match step.as_step() {
        Some(StepRef::AssertText(assertion)) => (
            assertion.bounds.is_some(),
            assertion.selector.bounds.is_some(),
        ),
        Some(StepRef::AssertVisible(assertion) | StepRef::AssertNotVisible(assertion)) => (
            assertion.bounds.is_some(),
            assertion.selector.bounds.is_some(),
        ),
        Some(StepRef::AssertState(assertion)) => (false, assertion.selector.bounds.is_some()),
        _ => (false, false),
    };
    if !(claims_assertion_bounds || claims_selector_bounds) {
        return None;
    }
    let detail = format!(
        "{}: the bound frame was settled by `settle: content` (UI tree content stable), which \
         is not geometry evidence - an animating view's reported bounds change every frame",
        step.kind()
    );
    let mut exec = StepExec::failed(Evaluated {
        result: AssertionResult {
            kind: "frame_binding".to_string(),
            passed: false,
            expected: Some(serde_json::json!({"settle": "strict", "geometry_evidence": true})),
            actual: Some(serde_json::json!({"settle": "content", "geometry_hashed": false})),
            diff: Some(AssertionDiff {
                expected: serde_json::json!({"settle": "strict", "geometry_evidence": true}),
                actual: serde_json::json!({"settle": "content", "geometry_hashed": false}),
                path: Some("frame.settle".to_string()),
                detail: Some(
                    "content settle proves the tree's text/nodes/state stopped changing; a \
                     translated view's bounds keep changing with the pixels"
                        .to_string(),
                ),
            }),
            matched_node_ids: Vec::new(),
            message: None,
        },
        error: Some(BackendError::Protocol {
            code: ErrorCode::AssertionFailed,
            detail,
            hint: Some(
                "A bounds claim needs a geometry-settled frame: use `settle: strict` (the \
                 default) and wait for the animation to stop. Assert text/state instead, which \
                 content settle may back. A `bounds` inside the selector is a geometry claim \
                 too - drop it (the text/id/class match is enough) or settle strictly."
                    .to_string(),
            ),
            details: Some(serde_json::json!({
                "reason": "content_settle_geometry",
                "step_kind": step.kind(),
                "settle": settle,
                "signature_geometry_fields": crate::settle::SIGNATURE_GEOMETRY_FIELDS,
                "geometry_evidence": false,
                // Which of the two rectangle positions made the claim.
                "bounds_claim": {
                    "assertion": claims_assertion_bounds,
                    "selector": claims_selector_bounds,
                },
            })),
        }),
    });
    exec.observation = None;
    Some(exec)
}

/// Steps that assert about the frame's pixels (never satisfied by a
/// content-settled frame alone).
fn pixel_assertion_step(step: &Step) -> bool {
    matches!(
        step.as_step(),
        Some(StepRef::AssertScreenshot(_) | StepRef::AssertRegion(_))
    )
}

/// A UI-tree observation that must be bound to `bound` (the frame a preceding
/// `launch`/`wait_for`/`input`/`capture` completed). A newer frame without one
/// of those steps means the screenshot and the tree describe different
/// traversals.
fn frame_binding_failure(bound: u64, observation: &SessionObservation) -> StepExec {
    let evaluated = Evaluated {
        result: AssertionResult {
            kind: "frame_binding".to_string(),
            passed: false,
            expected: Some(serde_json::json!({"frame_seq": bound})),
            actual: Some(serde_json::json!({"frame_seq": observation.frame.frame_seq})),
            diff: Some(AssertionDiff {
                expected: serde_json::json!({"frame_seq": bound}),
                actual: serde_json::json!({"frame_seq": observation.frame.frame_seq}),
                path: Some("frame.frame_seq".to_string()),
                detail: Some(
                    "the observation advanced the frame without a wait_for/capture; the UI tree \
                     is not bound to the completed frame the screenshot came from"
                        .to_string(),
                ),
            }),
            matched_node_ids: Vec::new(),
            message: None,
        },
        error: Some(BackendError::Failed {
            code: ErrorCode::AssertionFailed,
            detail: format!(
                "observation is frame {} but the bound completed frame is {bound}",
                observation.frame.frame_seq
            ),
        }),
    };
    let mut exec = StepExec::failed(evaluated);
    exec.observation = Some(observation.clone());
    exec
}

/// The advisor's tap rule: a tap may only be claimed to have changed state when
/// the same completed frame shows the change in **both** the UI tree and the
/// screenshot (when the backend provides both).
fn eval_tap_change(
    previous: Option<&SessionObservation>,
    current: &SessionObservation,
    caps: Capabilities,
    change_claim: Option<bool>,
) -> Evaluated {
    // A11YPACE: an explicit `expect_change: false` says this tap's effect is
    // transient (a hide/re-show, a worker thread), so the tree at the settle
    // boundary is not the tap's state and a comparison would be a sampling
    // race. The step still has to prove the input *was delivered* - that is
    // the claim it makes instead, and the reply records `change_claimed: false`
    // so nobody can read it as a silent pass of a missing effect.
    if change_claim == Some(false) {
        let Some(delivery) = &current.input else {
            return Evaluated::fail(
                "input_delivery",
                Vec::new(),
                AssertionDiff {
                    expected: serde_json::json!({"delivered": true, "change_claimed": false}),
                    actual: serde_json::json!({"delivered": null}),
                    path: None,
                    detail: Some(
                        "`expect_change: false` still claims the input was delivered, and this \
                         backend reports no delivery record"
                            .to_string(),
                    ),
                },
                BackendError::Failed {
                    code: ErrorCode::UnsupportedAssertion,
                    detail: "`expect_change: false` needs a host-observed input delivery; this \
                             backend/settle rule reports none"
                        .to_string(),
                },
            );
        };
        let acks = delivery.acks.len();
        if !delivery.delivered {
            return Evaluated::fail(
                "input_delivery",
                Vec::new(),
                AssertionDiff {
                    expected: serde_json::json!({"delivered": true}),
                    actual: serde_json::json!({"delivered": false}),
                    path: None,
                    detail: Some("the host did not observe input delivery".to_string()),
                },
                BackendError::Failed {
                    code: ErrorCode::NoFreshFrame,
                    detail: "the host did not observe input delivery".to_string(),
                },
            );
        }
        let handled = delivery.handled;
        return Evaluated::pass(
            "input_delivery",
            Vec::new(),
            Some(format!(
                "input delivered ({acks} guest ack(s), handled: {handled:?}); no change claimed \
                 (`expect_change: false`: the effect is transient, so the post-settle tree is not \
                 this tap's state)"
            )),
            serde_json::json!({"delivered": true, "change_claimed": false}),
            serde_json::json!({
                "delivered": delivery.delivered,
                "handled": handled,
                "acks": acks,
                "visual_change": delivery.visual_change,
                "change_claimed": false,
                "expect_change": false,
            }),
        );
    }
    // SYSUI3A: a tap whose **target window was removed** is a completed
    // interaction, and the removal is its evidence. The backend proves it
    // against its own window record (the tapped window existed before the
    // gesture and is gone from the observation the gesture completed) and only
    // for a delivered, guest-handled gesture; a window that vanishes with no
    // input delivered keeps its timeout (`removed_window_handled` in the ART
    // backend). This is the single place the tap contract says so, so no step
    // can claim success from a settle the backend did not handle.
    if let Some(delivery) = &current.input {
        if delivery
            .settle
            .as_ref()
            .and_then(|settle| settle.get("handled").and_then(serde_json::Value::as_str))
            == Some("window-removed")
        {
            let window = delivery
                .settle
                .as_ref()
                .and_then(|settle| settle.get("handled_window_label"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            return Evaluated::pass(
                "window_removed",
                Vec::new(),
                Some(format!(
                    "the tapped window {window:?} was removed by a delivered, guest-handled \
                     gesture; the window removal is the interaction's evidence"
                )),
                serde_json::json!({"handled": "window-removed", "window": window}),
                serde_json::json!({
                    "handled": "window-removed",
                    "window": window,
                    "delivered": delivery.delivered,
                    "acks": delivery.acks.len(),
                }),
            );
        }
    }
    // A delivered input that produced no visible change is not stale: the host
    // observed the injection, the guest accepted it, and the action's frame is
    // fresh. It is also not a state change, so nothing visual is claimed.
    if let Some(delivery) = &current.input {
        // REL3E: the app window's own answer comes first. `handled: false` is the
        // framework saying *nothing consumed the press* (a label with no handler,
        // a disabled control), which is a different situation from "the app
        // handled it and nothing changed" - and the agent must be able to tell
        // them apart from this step's own evidence.
        if delivery.handled == Some(false) {
            let acks = delivery.acks.len();
            return Evaluated::pass(
                "input_delivery",
                Vec::new(),
                Some(format!(
                    "the app's window did not consume this tap (`finishInputEvent(handled) = \
                     false`, {acks} guest ack(s)); nothing was handled, so no state change is \
                     expected or claimed - the target/hit-test in the input evidence names what \
                     the point hit and, when the tree shows one, the clickable node to tap"
                )),
                serde_json::json!({"delivered": true, "handled": false}),
                serde_json::json!({
                    "delivered": delivery.delivered,
                    "handled": false,
                    "acks": acks,
                    "visual_change": delivery.visual_change,
                }),
            );
        }
        if delivery.delivered && !delivery.visual_change {
            let acks = delivery.acks.len();
            let handled = delivery.handled;
            return Evaluated::pass(
                "input_delivery",
                Vec::new(),
                Some(format!(
                    "host-observed input delivery ({acks} guest ack(s), handled: {handled:?}); \
                     no visual change; no state change claimed"
                )),
                serde_json::json!({"delivered": true}),
                serde_json::json!({
                    "delivered": delivery.delivered,
                    "handled": handled,
                    "acks": acks,
                    "visual_change": delivery.visual_change,
                }),
            );
        }
        if !delivery.delivered {
            return Evaluated::fail(
                "input_delivery",
                Vec::new(),
                AssertionDiff {
                    expected: serde_json::json!({"delivered": true}),
                    actual: serde_json::json!({"delivered": false}),
                    path: None,
                    detail: Some("the host did not observe input delivery".to_string()),
                },
                BackendError::Failed {
                    code: ErrorCode::NoFreshFrame,
                    detail: "the host did not observe input delivery".to_string(),
                },
            );
        }
    }
    let Some(previous) = previous else {
        return Evaluated::pass(
            "state_change",
            Vec::new(),
            Some("no previous observation to compare; change not claimed".to_string()),
            serde_json::json!({"compared": false}),
            serde_json::json!({"previous_observation": false}),
        );
    };
    let change = current.changed_from(previous);
    let tree_required =
        caps.ui_tree && (!current.tree.nodes.is_empty() || !previous.tree.nodes.is_empty());
    let screenshot_required =
        caps.screenshot && current.screenshot_png.is_some() && previous.screenshot_png.is_some();
    let tree_ok = !tree_required || change.tree_changed;
    let screenshot_ok = !screenshot_required || change.screenshot_changed;
    if tree_ok && screenshot_ok {
        let message = match (tree_required, screenshot_required) {
            (true, true) => "UI tree and screenshot both changed".to_string(),
            (true, false) => "UI tree changed (no screenshot evidence available)".to_string(),
            (false, true) => "screenshot changed (no UI tree evidence available)".to_string(),
            (false, false) => "no evidence channel available to compare".to_string(),
        };
        return Evaluated::pass(
            "state_change",
            Vec::new(),
            Some(message),
            serde_json::json!({"tree_changed": true, "screenshot_changed": true}),
            serde_json::json!({
                "tree_changed": change.tree_changed,
                "screenshot_changed": change.screenshot_changed,
            }),
        );
    }
    let detail = if !tree_ok {
        "the UI tree did not change".to_string()
    } else {
        "the screenshot did not change".to_string()
    };
    Evaluated::fail(
        "state_change",
        Vec::new(),
        AssertionDiff {
            expected: serde_json::json!({"tree_changed": true, "screenshot_changed": true}),
            actual: serde_json::json!({
                "tree_changed": change.tree_changed,
                "screenshot_changed": change.screenshot_changed,
            }),
            path: None,
            detail: Some(format!(
                "{detail}; a tap assertion needs the changed state in both"
            )),
        },
        BackendError::Failed {
            code: ErrorCode::AssertionFailed,
            detail: format!("tap did not change state in both ({detail})"),
        },
    )
}

/// An action (`tap`/`type`/`key`/`back`/`rotate`) or a fresh `capture` did not
/// advance the completed frame, so a following assertion would not be bound to
/// the action it claims to verify.
fn no_fresh_frame_failure(
    previous_seq: u64,
    observation: &SessionObservation,
    context: &str,
) -> StepExec {
    let error = ProtocolError::new(
        ErrorCode::NoFreshFrame,
        format!(
            "{context} returned frame {} but the previous completed frame was {previous_seq}; \
             an action must produce a new completed frame",
            observation.frame.frame_seq
        ),
    )
    .with_hint(
        "A post-action assertion binds to the frame the action produced; a stale frame would let \
         a screenshot and tree from different traversals pass.",
    )
    .with_details(serde_json::json!({
        "previous_frame_seq": previous_seq,
        "frame_seq": observation.frame.frame_seq,
        "context": context,
    }));
    StepExec {
        status: error.code.default_status(),
        error: Some(error),
        assertions: Vec::new(),
        observation: Some(observation.clone()),
        produced_frame: None,
        session: None,
        launch_abi: None,
        launch_translated: None,
        settle: None,
        delivery: None,
        until: None,
        warnings: Vec::new(),
        launch_called: false,
    }
}

/// Compare the captured frame with the scenario's baseline PNG.
fn eval_screenshot(
    assertion: &ScreenshotAssertion,
    observation: &SessionObservation,
    scenario_path: &Path,
) -> Evaluated {
    let Some(actual) = observation.screenshot_png.as_deref() else {
        return Evaluated::fail(
            "screenshot",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::json!({"baseline": assertion.baseline}),
                actual: serde_json::Value::Null,
                path: None,
                detail: Some("capture returned no screenshot bytes".to_string()),
            },
            BackendError::Failed {
                code: ErrorCode::NoFreshFrame,
                detail: "capture returned no screenshot bytes".to_string(),
            },
        );
    };
    let baseline_path =
        crate::verify::resolve_relative(&scenario_path.display().to_string(), &assertion.baseline);
    let baseline = match std::fs::read(&baseline_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            let detail = format!(
                "cannot read screenshot baseline {}: {e}",
                baseline_path.display()
            );
            return Evaluated::fail(
                "screenshot",
                Vec::new(),
                AssertionDiff {
                    expected: serde_json::json!({"baseline": baseline_path.display().to_string()}),
                    actual: serde_json::Value::Null,
                    path: None,
                    detail: Some(detail.clone()),
                },
                BackendError::Error {
                    code: ErrorCode::ArtifactsInvalid,
                    detail,
                },
            );
        }
    };
    // ---- coordinate boundary: display -> frame (W58) ----------------------
    // Scenario masks are display pixels; the image comparison is frame pixels.
    let signed_frame = crate::display::signed_frame(&observation.frame);
    let masks = screenshot::masks_in_frame_space(&signed_frame, &assertion.region_masks);
    match screenshot::compare_png(&baseline, actual, assertion.tolerance, &masks) {
        Ok(diff) => {
            let detail = format!(
                "{:.4}% of {} compared pixels changed (tolerance {:.4}%)",
                diff.changed_fraction * 100.0,
                diff.compared_pixels,
                diff.tolerance * 100.0
            );
            let actual_value = serde_json::json!({
                "frame_seq": observation.frame.frame_seq,
                "changed_fraction": diff.changed_fraction,
                "changed_pixels": diff.changed_pixels,
                "compared_pixels": diff.compared_pixels,
                "width": diff.width,
                "height": diff.height,
                "masked_regions": diff.masked_regions,
            });
            if diff.passed {
                return Evaluated::pass(
                    "screenshot",
                    Vec::new(),
                    Some(detail),
                    serde_json::json!({
                        "baseline": assertion.baseline,
                        "tolerance": assertion.tolerance,
                    }),
                    actual_value,
                );
            }
            Evaluated::fail(
                "screenshot",
                Vec::new(),
                AssertionDiff {
                    expected: serde_json::json!({
                        "baseline": assertion.baseline,
                        "tolerance": assertion.tolerance,
                    }),
                    actual: actual_value,
                    path: None,
                    detail: Some(detail),
                },
                BackendError::Failed {
                    code: ErrorCode::AssertionFailed,
                    detail: "screenshot differs from baseline beyond tolerance".to_string(),
                },
            )
        }
        Err(detail) => Evaluated::fail(
            "screenshot",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::json!({"baseline": assertion.baseline}),
                actual: serde_json::Value::Null,
                path: None,
                detail: Some(detail.clone()),
            },
            BackendError::Error {
                code: ErrorCode::RenderDecode,
                detail,
            },
        ),
    }
}

/// Evaluate a host-side pixel/region assertion against one fresh frame.
///
/// The region is given in **display pixels** (the same space as UI-tree bounds
/// and tap points) and converted to PNG pixels with the frame's
/// `display_origin` — never with a hand-written offset. A region the frame does
/// not cover (the status bar band above the ART app-area capture) fails with the
/// geometry in the detail instead of cropping 128 px away from the request.
///
/// The crop is taken from the **host-observed** PNG. A match is exact where the
/// scenario asks for exactness; colour statistics are reported alongside so a
/// failure says what was actually drawn. OCR is not implemented: asking for it
/// returns `UNSUPPORTED_ASSERTION`, never a pass.
fn eval_region(
    assertion: &RegionAssertion,
    observation: &SessionObservation,
    scenario_path: &Path,
) -> Evaluated {
    if assertion.text_ocr.is_some() {
        return Evaluated::fail(
            "region",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::json!({"text_ocr": assertion.text_ocr}),
                actual: serde_json::Value::Null,
                path: None,
                detail: Some("no OCR implementation is available in this build".to_string()),
            },
            BackendError::Failed {
                code: ErrorCode::UnsupportedAssertion,
                detail: "assert_region.text_ocr needs an OCR engine; this build has none"
                    .to_string(),
            },
        );
    }
    let Some(actual_png) = observation.screenshot_png.as_deref() else {
        return Evaluated::fail(
            "region",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::json!({"region": [assertion.x, assertion.y, assertion.w, assertion.h]}),
                actual: serde_json::Value::Null,
                path: None,
                detail: Some("capture returned no screenshot bytes".to_string()),
            },
            BackendError::Failed {
                code: ErrorCode::NoFreshFrame,
                detail: "capture returned no screenshot bytes".to_string(),
            },
        );
    };
    let (frame_w, frame_h, rgba) = match screenshot::decode_rgba8(actual_png) {
        Ok(decoded) => decoded,
        Err(detail) => {
            return Evaluated::fail(
                "region",
                Vec::new(),
                AssertionDiff {
                    expected: serde_json::json!({"region": [assertion.x, assertion.y, assertion.w, assertion.h]}),
                    actual: serde_json::Value::Null,
                    path: None,
                    detail: Some(detail.clone()),
                },
                BackendError::Error {
                    code: ErrorCode::RenderDecode,
                    detail,
                },
            );
        }
    };
    let w = assertion.w as u64;
    let h = assertion.h as u64;
    // ---- coordinate boundary: display -> frame (W58) ----------------------
    let frame_meta = crate::display::signed_frame(&observation.frame);
    let display_region = Bounds::new(
        assertion.x,
        assertion.y,
        assertion.x.saturating_add(assertion.w as i32),
        assertion.y.saturating_add(assertion.h as i32),
    );
    let frame_region = match frame_meta.frame_rect_for_display(display_region) {
        Ok(region) => region,
        Err(detail) => {
            return Evaluated::fail(
                "region",
                Vec::new(),
                AssertionDiff {
                    expected: serde_json::json!({
                        "display_region": [assertion.x, assertion.y, assertion.w, assertion.h],
                        "display_origin": frame_meta.display_origin,
                        "display_size": frame_meta.display_size,
                    }),
                    actual: serde_json::json!({
                        "frame": [frame_meta.width, frame_meta.height],
                    }),
                    path: None,
                    detail: Some(detail.clone()),
                },
                BackendError::Failed {
                    code: ErrorCode::AssertionFailed,
                    detail,
                },
            );
        }
    };
    let x = frame_region.left().max(0) as u64;
    let y = frame_region.top().max(0) as u64;
    if x + w > u64::from(frame_w) || y + h > u64::from(frame_h) {
        let detail = format!(
            "display region [{},{},{},{}] maps to frame [{},{},{},{}], outside the {}x{} frame",
            assertion.x,
            assertion.y,
            assertion.w,
            assertion.h,
            frame_region.left(),
            frame_region.top(),
            frame_region.right(),
            frame_region.bottom(),
            frame_w,
            frame_h
        );
        return Evaluated::fail(
            "region",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::json!({"display_region": [assertion.x, assertion.y, assertion.w, assertion.h]}),
                actual: serde_json::json!({"width": frame_w, "height": frame_h}),
                path: None,
                detail: Some(detail.clone()),
            },
            BackendError::Failed {
                code: ErrorCode::AssertionFailed,
                detail,
            },
        );
    }
    let crop_rgba = |source: &[u8], source_w: u32, _source_h: u32| -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for row in 0..h {
            let offset = (((y + row) * u64::from(source_w) + x) * 4) as usize;
            out.extend_from_slice(&source[offset..offset + (w * 4) as usize]);
        }
        out
    };
    let region = crop_rgba(&rgba, frame_w, frame_h);
    let mut distinct = HashSet::new();
    for pixel in region.chunks_exact(4) {
        distinct.insert([pixel[0], pixel[1], pixel[2], pixel[3]]);
    }
    let actual_hash = hex_sha256(&region);
    let mut failures: Vec<String> = Vec::new();
    let mut checks: Vec<String> = Vec::new();
    if let Some(expected_hash) = &assertion.hash {
        checks.push(format!("hash={expected_hash}"));
        if !actual_hash.eq_ignore_ascii_case(expected_hash) {
            failures.push(format!("hash {actual_hash} != {expected_hash}"));
        }
    }
    if let Some(baseline) = &assertion.equals_png {
        let baseline_path =
            crate::verify::resolve_relative(&scenario_path.display().to_string(), baseline);
        match std::fs::read(&baseline_path) {
            Ok(bytes) => match screenshot::decode_rgba8(&bytes) {
                Ok((bw, bh, brgba)) => {
                    let baseline_region = if (bw, bh) == (frame_w, frame_h) {
                        crop_rgba(&brgba, bw, bh)
                    } else if (bw, bh) == (assertion.w, assertion.h) {
                        brgba.clone()
                    } else {
                        failures.push(format!(
                            "reference {} is {bw}x{bh}; expected the frame ({frame_w}x{frame_h}) or the region ({}x{})",
                            baseline_path.display(), assertion.w, assertion.h
                        ));
                        Vec::new()
                    };
                    if !baseline_region.is_empty() {
                        checks.push(format!("equals_png={}", baseline_path.display()));
                        if baseline_region != region {
                            let differing = baseline_region
                                .iter()
                                .zip(region.iter())
                                .filter(|(a, b)| a != b)
                                .count();
                            failures.push(format!(
                                "region differs from {} ({differing} differing bytes)",
                                baseline_path.display()
                            ));
                        }
                    }
                }
                Err(detail) => failures.push(format!(
                    "cannot decode reference {}: {detail}",
                    baseline_path.display()
                )),
            },
            Err(error) => failures.push(format!(
                "cannot read reference {}: {error}",
                baseline_path.display()
            )),
        }
    }
    let distinct_count = distinct.len() as u32;
    if let Some(min) = assertion.min_distinct_colors {
        checks.push(format!("min_distinct_colors={min}"));
        if distinct_count < min {
            failures.push(format!(
                "only {distinct_count} distinct colours, need >= {min}"
            ));
        }
    }
    if let Some(max) = assertion.max_distinct_colors {
        checks.push(format!("max_distinct_colors={max}"));
        if distinct_count > max {
            failures.push(format!("{distinct_count} distinct colours, need <= {max}"));
        }
    }
    if checks.is_empty() {
        return Evaluated::fail(
            "region",
            Vec::new(),
            AssertionDiff {
                expected: serde_json::Value::Null,
                actual: serde_json::json!({"distinct_colors": distinct_count, "hash": actual_hash}),
                path: None,
                detail: Some("region assertion has no criterion".to_string()),
            },
            BackendError::Failed {
                code: ErrorCode::UnsupportedAssertion,
                detail: "region assertion has no criterion".to_string(),
            },
        );
    }
    let actual_value = serde_json::json!({
        "frame_seq": observation.frame.frame_seq,
        "display_region": [assertion.x, assertion.y, assertion.w, assertion.h],
        "display_origin": frame_meta.display_origin,
        "frame_region": [frame_region.left(), frame_region.top(), frame_region.left() + assertion.w as i32, frame_region.top() + assertion.h as i32],
        "hash": actual_hash,
        "distinct_colors": distinct_count,
    });
    if failures.is_empty() {
        return Evaluated::pass(
            "region",
            Vec::new(),
            Some(format!(
                "display region [{},{},{},{}] (frame [{},{}]) matched ({})",
                assertion.x,
                assertion.y,
                assertion.w,
                assertion.h,
                frame_region.left(),
                frame_region.top(),
                checks.join(", ")
            )),
            serde_json::json!({
                "criteria": checks,
                "display_region": [assertion.x, assertion.y, assertion.w, assertion.h],
                "display_origin": frame_meta.display_origin,
            }),
            actual_value,
        );
    }
    let detail = failures.join("; ");
    Evaluated::fail(
        "region",
        Vec::new(),
        AssertionDiff {
            expected: serde_json::json!({"criteria": checks}),
            actual: actual_value,
            path: None,
            detail: Some(detail.clone()),
        },
        BackendError::Failed {
            code: ErrorCode::AssertionFailed,
            detail,
        },
    )
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Static assertion that the scenario's launch target exists in the manifest.
///
/// A launch target the APK does not declare is a **scenario/setup error**, not
/// an app assertion: the app never ran, so the run cannot be evidence about the
/// app. The code is `INVALID_SCENARIO` (status `error`), never
/// `ASSERTION_FAILED`.
fn static_launch_assertion(
    manifest: &crate::backend::ManifestInfo,
    launch: &raydo_protocol::LaunchStep,
) -> Option<StepExec> {
    if let Some(activity) = &launch.activity {
        let resolved = crate::backend::resolve_component(&manifest.package, activity);
        if !manifest.declares_activity(activity) {
            let expanded = resolved.clone().unwrap_or_else(|| activity.clone());
            let error = ProtocolError::new(
                ErrorCode::InvalidScenario,
                format!(
                    "launch activity `{activity}` resolves to `{expanded}`, which {} does not declare",
                    manifest.path
                ),
            )
            .with_hint(
                "Fix the scenario's `launch.activity` (`pkg/.Activity`, `pkg/Activity`, `.Activity` \
                 and a bare `Activity` are all accepted) or rebuild the APK. This is a scenario \
                 error: the app was never launched, so it is not an app verdict.",
            )
            .with_details(serde_json::json!({
                "declared_activities": manifest.activities,
                "requested": activity,
                "resolved": expanded,
                "launcher_activity": manifest.launcher_activity,
                "error_class": "invalid_scenario",
            }));
            return Some(StepExec {
                status: Status::Error,
                error: Some(error),
                assertions: Vec::new(),
                observation: None,
                produced_frame: None,
                session: None,
            launch_abi: None,
            launch_translated: None,
                settle: None,
                delivery: None,
                until: None,
                warnings: Vec::new(),
                launch_called: false,
            });
        }
    } else if launch.intent_action.is_none() && manifest.launcher_activity.is_none() {
        let error = ProtocolError::new(
            ErrorCode::InvalidScenario,
            "scenario launches without an activity and the APK has no launcher activity"
                .to_string(),
        )
        .with_hint(
            "Name the activity in the scenario's `launch.activity`, or launch the APK by its \
             launcher (declare MAIN/LAUNCHER on an <activity> or <activity-alias>).",
        );
        return Some(StepExec {
            status: Status::Error,
            error: Some(error),
            assertions: Vec::new(),
            observation: None,
            produced_frame: None,
            session: None,
            launch_abi: None,
            launch_translated: None,
            settle: None,
            delivery: None,
            until: None,
            warnings: Vec::new(),
            launch_called: false,
        });
    }
    None
}

/// Build the `events.jsonl` stream from produced frames and fetched logs.
fn build_events(
    frames: &[raydo_protocol::FrameMeta],
    logs: &[LogRecord],
    session: Option<&str>,
) -> Vec<Event> {
    let mut events = Vec::new();
    let mut seq = 0u64;
    for frame in frames {
        seq += 1;
        events.push(
            Event::new(
                seq,
                logs.last().map(|l| l.timestamp_ms).unwrap_or(seq * 1000),
                EventBody::Frame {
                    frame_seq: frame.frame_seq,
                    cause_id: frame.cause_id.clone(),
                    meaningful: frame.meaningful,
                    content_hash: frame.content_hash.clone(),
                },
            )
            .with_session_id(session.unwrap_or("s_unknown")),
        );
    }
    for record in logs {
        seq += 1;
        events.push(
            Event::new(
                seq,
                record.timestamp_ms,
                EventBody::Log {
                    tag: record.tag.clone(),
                    level: record.level,
                    message: record.message.clone(),
                },
            )
            .with_session_id(session.unwrap_or("s_unknown")),
        );
    }
    events
}

#[cfg(test)]
#[path = "region_tests.rs"]
mod region_tests;

/// Peak resident set size in bytes (`/proc/self/status` `VmHWM`).
fn peak_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

/// F5: the launch gate must accept every Android component-name spelling and
/// must report a bad target as a scenario error, never as an app assertion.
#[cfg(test)]
#[path = "launch_gate_tests.rs"]
mod launch_gate_tests;

#[cfg(test)]
#[path = "service_module_tests.rs"]
mod service_module_tests;

#[cfg(test)]
#[path = "content_settle_tests.rs"]
mod content_settle_tests;

/// REL3A: content stability as a first-class settle mode for **every** wait,
/// assertion and action, and the "a settle that timed out is never a pass" rule.
///
/// These tests drive `run_scenario` through a scripted backend that can be in the
/// one state the v0.3.0 feedback kept hitting: a screen whose pixels never settle
/// (an endless animation) while its tree content is stable. Before REL3A a
/// `wait_for`/`assert_text` on that screen could only time out (F-07) and an
/// `assert_text` with `timeout_ms` returned ~1 ms later (F-13).
#[cfg(test)]
#[path = "rel3a_settle_tests.rs"]
mod rel3a_settle_tests;

#[cfg(test)]
#[path = "metro3_tests.rs"]
mod metro3_tests;

#[cfg(test)]
#[path = "rn_symbolication_tests.rs"]
mod rn_symbolication_tests;

#[cfg(test)]
#[path = "record_step_tests.rs"]
mod record_step_tests;

#[cfg(test)]
mod effects_note_tests {
    use super::*;

    #[test]
    fn a_level_with_an_unprocessed_effect_says_so_in_the_assertion_message() {
        let note = "DynamicsProcessing was enabled, processed: false";
        let reply = serde_json::json!({"ok": true, "value": {"rms_db": -20.0, "effects_note": note}});
        assert_eq!(summarize_reply(&reply), note);
        let reply = serde_json::json!({"ok": true, "value": {"effects_note": null}});
        assert_eq!(summarize_reply(&reply), "ok");
    }
}
