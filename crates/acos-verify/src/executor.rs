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

use acos_protocol::assertion::{
    AssertionDiff, AssertionResult, RegionAssertion, ScreenshotAssertion,
};
use acos_protocol::commands::Point;
use acos_protocol::events::{Event, EventBody};
use acos_protocol::scenario::{
    Expectation, ExpectedError, RecordAction, RecordStep, Scenario, ServiceCtlStep, Step, StepRef,
    StepSettle, SwipeDirection,
};
use acos_protocol::ui::Bounds;
use acos_protocol::verdict::{
    AppIdentity, ArtifactRef, FailureClassification, Reproducer, ResourceReport, ScenarioIdentity,
    StepAttempt, StepResult, Verdict,
};
use acos_protocol::{ErrorCode, Fidelity, ProtocolError, Status};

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
    /// `acos` version string.
    pub acos_version: String,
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
    pub artifact_validation: acos_protocol::ArtifactValidation,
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
    current: &mut Option<acos_protocol::rn::JsError>,
    saved: acos_protocol::rn::JsError,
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
    produced_frame: Option<acos_protocol::FrameMeta>,
    session: Option<String>,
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
        acos_protocol::provenance::Inputs::capture(&options.apk, Some(&options.scenario_path));
    let caps = backend.capabilities();
    let manifest = backend.manifest(&options.apk)?;
    artifacts::prepare(&options.artifacts_dir)?;

    let started_at = clock.now_rfc3339();
    let started_ms = clock.now_unix_ms();

    let mut steps: Vec<StepResult> = Vec::new();
    let mut all_logs: Vec<LogRecord> = Vec::new();
    let mut last_log_seq = 0u64;
    let mut step_log_cursors: Vec<usize> = Vec::new();
    let mut produced_frames: Vec<acos_protocol::FrameMeta> = Vec::new();
    let mut capabilities_used: BTreeSet<String> = BTreeSet::new();
    capabilities_used.insert(Capability::StaticManifest.as_str().to_string());

    let mut session_id: Option<String> = None;
    let mut crashed: Option<CrashRecord> = None;
    let mut status = Status::Pass;
    let mut failure: Option<FailureClassification> = None;
    let mut notes: Vec<String> = Vec::new();
    // HWFALLBACK: windows that asked for hardware acceleration and were painted
    // in software, as `(window label, window id)`, in first-seen order.
    let mut renderer_fallbacks: BTreeSet<(String, String)> = BTreeSet::new();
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
                "acos_launch {{services: [{{id: {:?}, profile: \"real\"}}]}} or the CLI                  `--service {}{{profile}}` flag",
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
        let step_artifact = acos_protocol::step_file_name(index, step.kind());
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
                .push(ArtifactRef::new("tree", acos_protocol::tree_file_name(seq)));
            if let Some(png) = &observation.screenshot_png {
                artifacts::write_frame(&options.artifacts_dir, seq, png)?;
                step_result.evidence.push(ArtifactRef::new(
                    "frame",
                    acos_protocol::frame_file_name(seq),
                ));
                // A `capture` step's own name is evidence: the step JSON gets
                // `name`, the PNG gets a named copy, and the verdict gets the
                // name -> path map.
                if let Some(name) = &capture_name {
                    let named = acos_protocol::artifacts::capture_frame_file_name(seq, name);
                    artifacts::write_capture_frame(
                        &options.artifacts_dir,
                        &acos_protocol::frame_file_name(seq),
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
                acos_protocol::artifacts::logcat_file_name(),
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
        options.acos_version.clone(),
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
    verdict.notes = notes;
    verdict.rn = (!rn_state.is_empty()).then_some(rn_state);

    // PROVENANCE: which inputs produced this verdict. The block is built here,
    // not in the CLI, so every front door (CLI, `acos serve`, MCP) and every
    // direct `acos_verify::verify` caller writes the same fields into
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
    }
    for warning in &options.warnings {
        acos_protocol::provenance::push_warning(&mut provenance, warning.clone());
    }
    // REL3H2: the same `INPUT_UNHANDLED` records the step JSONs carry, so a
    // reader of `verdict.json` alone sees that an input was not handled. They
    // are facts about the run, never a status: the step's own result decides.
    for warning in &step_warnings {
        acos_protocol::provenance::push_warning(&mut provenance, warning.clone());
    }
    // LOW review finding: an input rewritten while the run was in flight is
    // never silent. The status stays exactly as measured (the warning is a
    // fact, not a failure), but the envelope, `verdict.json` and the summary
    // line all say the file on disk is no longer the bytes that were judged.
    for warning in inputs.changed_warnings() {
        acos_protocol::provenance::push_warning(&mut provenance, warning);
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
    let artifact_validation = acos_protocol::validate_artifacts_dir(&options.artifacts_dir);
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
                    // A reset leaves the app in its initial state, i.e. a new
                    // completed frame. Bind that frame as this step's
                    // observation, so a following pure assertion describes the
                    // post-reset state instead of the pre-reset frame (and a
                    // frame-advancing ledger entry). If the backend cannot
                    // observe after the reset (an untrusted run refuses the
                    // guest-asserted tree), the reset itself still passed; only
                    // the ledger stays where it was, so a later tree assertion
                    // fails closed as usual.
                    let mut exec = StepExec::pass();
                    if let Ok(observation) = backend.observe() {
                        if let Some(failure) = observation_binding_error(backend.id(), &observation)
                        {
                            return failure;
                        }
                        if meaningful_error(&observation).is_none() {
                            exec.observation = Some(observation);
                        }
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
        StepRef::ServiceCtl(ctl) => service_ctl_step(backend, ctl),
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
    use acos_protocol::assertion::AssertionDiff;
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
    dev: &acos_protocol::scenario::DevServerStep,
) -> StepExec {
    use acos_protocol::scenario::DevServerOp;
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
            let started = host.start(
                std::path::Path::new(dev.project.as_deref().unwrap_or("")),
                dev.node_modules.as_deref().map(std::path::Path::new),
                port,
                timeout(180_000),
            );
            if let Some(reply) = exposed {
                extra.insert("host_port_opt_in".into(), reply);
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
                .push(acos_protocol::assertion::AssertionResult {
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
                .push(acos_protocol::assertion::AssertionResult {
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
    assertion: &acos_protocol::scenario::JsErrorAssertion,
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
    screen_logged: Option<(u64, acos_protocol::rn::JsError)>,
    /// The last error only the screen showed (no log line in that step's scope,
    /// or none since a bundle failure), with the number of log records fetched
    /// before that screen was sampled. Kept apart: it replaces what is known
    /// about a logged one only when it is newer ([`Self::take_newer_screen`]).
    screen_only: Option<(usize, acos_protocol::rn::JsError)>,
}

impl RnSymbolication {
    fn keep_screen(&mut self, seq: Option<u64>, seen: usize, error: acos_protocol::rn::JsError) {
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
    ) -> Option<acos_protocol::rn::JsError> {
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
    fn take_screen(&mut self, logged_seq: Option<u64>) -> Option<acos_protocol::rn::JsError> {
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
        error: &mut acos_protocol::rn::JsError,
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
    assertion: &'a acos_protocol::scenario::JsErrorAssertion,
    scope_start: usize,
    symbolicator: crate::symbolicate::Symbolicator,
    current_revision: Option<String>,
    entry: JsEntry,
}

/// One read of the evidence an `assert_js_error` step judges.
struct JsObservation {
    state: acos_protocol::rn::RnDevState,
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
    fn settled(&self, assertion: &acos_protocol::scenario::JsErrorAssertion) -> bool {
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
    assertion: &acos_protocol::scenario::JsErrorAssertion,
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
        .push(acos_protocol::assertion::AssertionResult {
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
            "No JS ran: start Metro (`dev_server: {op: start}`), open its port to the session (`acos_net {action: hostport, port: PORT}`, the `adb reverse` equivalent) and point the app at localhost:PORT (`debug_http_host: true`)."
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
                    .map(|path| acos_protocol::assertion::AssertionDiff {
                        expected: subset_expected.clone().unwrap_or(serde_json::Value::Null),
                        actual: serde_json::Value::Null,
                        path: Some(path.clone()),
                        detail: Some(
                            "the reply does not contain the expected JSON subset".to_string(),
                        ),
                    });
            exec.assertions
                .push(acos_protocol::assertion::AssertionResult {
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
                        acos_protocol::ErrorCode::AssertionFailed,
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
                .push(acos_protocol::assertion::AssertionResult {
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
                        .map(|path| acos_protocol::assertion::AssertionDiff {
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
                            .push(acos_protocol::assertion::AssertionResult {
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
                let focused = acos_protocol::ui::focused_input_node(&observation.tree);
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
    selector: &acos_protocol::Selector,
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
        acos_protocol::ui::handling_hint(target.as_ref(), Some(false), delivery.visual_change);
    Some(serde_json::json!({
        "code": acos_protocol::provenance::WARN_INPUT_UNHANDLED,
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
) -> Option<acos_protocol::StepInputResult> {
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
        None => acos_protocol::StepInputResult {
            handled: None,
            handled_evidence: acos_protocol::HandledEvidence::none(),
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
            let evidence = acos_protocol::HandledEvidence::new(
                acos_protocol::ui::handled_source(
                    delivery.published,
                    delivery.acks.len(),
                    any_handled,
                    delivery.window_removed,
                ),
                delivery.published,
                delivery.acks.len(),
                unhandled,
            );
            acos_protocol::StepInputResult {
                handled: acos_protocol::ui::handled_answer(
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
                handled_hint: acos_protocol::ui::handling_hint(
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
            serde_json::Value::String(acos_protocol::frame_file_name(seq))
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
fn tree_node_count(tree: &acos_protocol::UiTree) -> usize {
    fn count(node: &acos_protocol::UiNode) -> usize {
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
/// [`acos_protocol::ui::Selector::matches_node`] compares exactly. The selector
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
    launch: &acos_protocol::LaunchStep,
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
    frames: &[acos_protocol::FrameMeta],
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
mod region_tests {
    use super::*;
    use crate::backend::InputDelivery;
    use acos_protocol::assertion::RegionAssertion;
    use acos_protocol::ui::{UiNode, UiTree};
    use acos_protocol::{Backend as ProtocolBackend, FrameMeta};

    fn png(width: u32, height: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            let flat: Vec<u8> = pixels
                .iter()
                .flat_map(|pixel| pixel.iter().copied())
                .collect();
            writer.write_image_data(&flat).unwrap();
        }
        bytes
    }

    fn observation(pixels: &[[u8; 4]], width: u32, height: u32) -> SessionObservation {
        let frame = FrameMeta::new(
            7,
            "2026-11-11T21:00:00.000Z",
            "req:test",
            width,
            height,
            420,
            "hash",
            true,
        );
        let tree = UiTree::new(frame.clone(), "test.pkg", Vec::new());
        SessionObservation {
            session_id: "s_test".to_string(),
            package: "test.pkg".to_string(),
            frame,
            tree,
            screenshot_png: Some(png(width, height, pixels)),
            crashed: None,
            input: None,
            settle: None,
        }
    }

    fn region(criteria: RegionAssertion) -> RegionAssertion {
        criteria
    }

    #[test]
    fn region_hash_matches_exact_rgba() {
        let observed = observation(&[[10, 20, 30, 255], [40, 50, 60, 255]], 2, 1);
        let expected = hex_sha256(&[10, 20, 30, 255, 40, 50, 60, 255]);
        let assertion = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            equals_png: None,
            hash: Some(expected),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&assertion, &observed, Path::new("unused.yaml"));
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        assert_eq!(evaluated.result.kind, "region");
    }

    #[test]
    fn region_hash_mismatch_fails() {
        let observed = observation(&[[255, 0, 0, 255]], 1, 1);
        let assertion = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
            equals_png: None,
            hash: Some(hex_sha256(&[0, 255, 0, 255])),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&assertion, &observed, Path::new("unused.yaml"));
        assert!(!evaluated.result.passed);
        assert_eq!(evaluated.error.unwrap().code(), ErrorCode::AssertionFailed);
    }

    #[test]
    fn region_equals_png_is_exact_and_reads_a_region_of_the_frame() {
        let pixels = [
            [0, 0, 0, 255],
            [255, 255, 255, 255],
            [9, 9, 9, 255],
            [1, 2, 3, 255],
        ];
        let observed = observation(&pixels, 2, 2);
        let dir = std::env::temp_dir().join(format!("acos-region-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let baseline = dir.join("frame.png");
        std::fs::write(&baseline, png(2, 2, &pixels)).unwrap();
        let assertion = region(RegionAssertion {
            x: 1,
            y: 0,
            w: 1,
            h: 2,
            equals_png: Some(baseline.display().to_string()),
            hash: None,
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&assertion, &observed, Path::new("unused.yaml"));
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        let wrong_baseline = dir.join("other.png");
        std::fs::write(
            &wrong_baseline,
            png(1, 2, &[[7, 7, 7, 255], [8, 8, 8, 255]]),
        )
        .unwrap();
        let wrong = region(RegionAssertion {
            x: 1,
            y: 0,
            w: 1,
            h: 2,
            equals_png: Some(wrong_baseline.display().to_string()),
            hash: None,
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&wrong, &observed, Path::new("unused.yaml"));
        assert!(
            !evaluated.result.passed,
            "a different reference must not match"
        );
    }

    struct TypeInputBackend {
        observation: SessionObservation,
    }

    impl Backend for TypeInputBackend {
        fn id(&self) -> &'static str {
            "type-test"
        }
        fn protocol_backend(&self) -> ProtocolBackend {
            ProtocolBackend::AcosNative
        }
        fn fidelity(&self) -> Fidelity {
            Fidelity::NativeRuntime
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                input: true,
                ui_tree: true,
                ..Capabilities::default()
            }
        }
        fn manifest(&mut self, _apk: &Path) -> Result<crate::backend::ManifestInfo, BackendError> {
            Err(BackendError::unsupported("manifest", "not needed"))
        }
        fn input(&mut self, _action: &InputAction) -> Result<SessionObservation, BackendError> {
            Ok(self.observation.clone())
        }
    }

    #[test]
    fn type_input_fails_input_not_handled_when_every_ack_is_unhandled() {
        let mut observation = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut button = UiNode::new(
            "button",
            "android.widget.Button",
            acos_protocol::ui::Bounds::new(0, 0, 100, 40),
        );
        button.visible = true;
        button.focused = true;
        observation.tree.nodes = vec![button];
        observation.input = Some(InputDelivery {
            delivered: true,
            visual_change: false,
            handled: Some(false),
            published: 2,
            acks: vec![
                crate::backend::InputAck {
                    seq: 1,
                    handled: false,
                    latency_us: Some(10),
                },
                crate::backend::InputAck {
                    seq: 2,
                    handled: false,
                    latency_us: Some(10),
                },
            ],
            no_focused_editor: true,
            window_removed: false,
            target: None,
            settle: None,
        });
        let mut backend = TypeInputBackend { observation };
        let action = InputAction::Type {
            selector: None,
            text: "abc".to_string(),
            clear: false,
        };
        let caps = backend.capabilities();
        let exec = input_step(&mut backend, &action, caps, None, None, None);
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.expect("structured error");
        assert_eq!(error.code, ErrorCode::InputNotHandled);
        let details = error.details.expect("details");
        assert_eq!(details["reason"], serde_json::json!("no_focused_field"));
        assert_eq!(details["no_focused_editor"], serde_json::json!(true));
        assert_eq!(details["focused_node"]["id"], serde_json::json!("button"));
        assert!(
            exec.observation.is_some(),
            "the action frame stays as evidence"
        );
    }

    #[test]
    fn region_colour_statistics_and_ocr_unsupported() {
        let observed = observation(&[[255, 0, 0, 255], [255, 0, 0, 255]], 2, 1);
        let one_colour = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            equals_png: None,
            hash: None,
            min_distinct_colors: Some(2),
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&one_colour, &observed, Path::new("unused.yaml"));
        assert!(!evaluated.result.passed, "solid red has one colour");
        let ocr = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            equals_png: None,
            hash: None,
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: Some("HOSTILE PASS".to_string()),
        });
        let evaluated = eval_region(&ocr, &observed, Path::new("unused.yaml"));
        assert!(!evaluated.result.passed);
        assert_eq!(
            evaluated.error.unwrap().code(),
            ErrorCode::UnsupportedAssertion
        );
    }

    /// W58: a frame of the ART application area: the PNG is 8x16 but the
    /// display is 8x20 and the frame starts at display y=4 (a status bar).
    fn app_area_observation(
        pixels: &[[u8; 4]],
        width: u32,
        frame_height: u32,
    ) -> SessionObservation {
        let frame = FrameMeta::new(
            7,
            "2026-11-11T21:00:00.000Z",
            "req:test",
            width,
            frame_height,
            420,
            "hash",
            true,
        )
        .with_display_geometry([0, 4], [width, 20]);
        let tree = UiTree::new(frame.clone(), "test.pkg", Vec::new());
        SessionObservation {
            session_id: "s_test".to_string(),
            package: "test.pkg".to_string(),
            frame,
            tree,
            screenshot_png: Some(png(width, frame_height, pixels)),
            crashed: None,
            input: None,
            settle: None,
        }
    }

    /// A frame whose display crop is a solid block at frame (2,3)..(4,5), i.e.
    /// display (2,7)..(4,9). Everything else is black.
    fn block_frame() -> SessionObservation {
        let mut pixels = vec![[0u8, 0, 0, 255]; 8 * 16];
        for row in 3..5 {
            for col in 2..4 {
                pixels[row * 8 + col] = [255, 0, 0, 255];
            }
        }
        app_area_observation(&pixels, 8, 16)
    }

    /// The contract: `assert_region` takes **display** pixels and the executor
    /// converts them with `display_origin`. The tree bound of a 2x2 node at
    /// display (2,7) must crop the same pixels as frame (2,3).
    #[test]
    fn assert_region_takes_display_coordinates_and_finds_the_tree_crop() {
        let tree_bound = acos_protocol::ui::Bounds::new(2, 7, 4, 9);
        let expected = hex_sha256(&[
            255, 0, 0, 255, // 2,3
            255, 0, 0, 255, // 3,3
            255, 0, 0, 255, // 2,4
            255, 0, 0, 255, // 3,4
        ]);
        let assertion = RegionAssertion {
            x: tree_bound.left(),
            y: tree_bound.top(),
            w: 2,
            h: 2,
            equals_png: None,
            hash: Some(expected),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        };
        let evaluated = eval_region(&assertion, &block_frame(), Path::new("unused.yaml"));
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        let message = evaluated.result.message.clone().unwrap_or_default();
        assert!(message.contains("display region [2,7,2,2]"), "{message}");
        assert!(message.contains("frame [2,3]"), "{message}");

        // Negative test: the OLD interpretation (y is already a PNG pixel) reads
        // display rows 3..5, i.e. other pixels, so the same hash must fail. This
        // is the bug the contract closes — and it fails loudly, never silently.
        let old_interpretation = RegionAssertion {
            x: 2,
            y: 3,
            w: 2,
            h: 2,
            equals_png: None,
            hash: Some(hex_sha256(&[
                255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
            ])),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        };
        let evaluated = eval_region(
            &old_interpretation,
            &block_frame(),
            Path::new("unused.yaml"),
        );
        assert!(
            !evaluated.result.passed,
            "frame-space y must not be accepted as display-space y"
        );
        assert_eq!(evaluated.error.unwrap().code(), ErrorCode::AssertionFailed);
    }

    /// The display area the frame does not contain has no pixels: asking for it
    /// fails with the geometry spelled out, instead of cropping 4 px away.
    #[test]
    fn a_status_bar_region_fails_and_names_the_geometry() {
        let assertion = RegionAssertion {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
            equals_png: None,
            hash: Some(hex_sha256(&[0, 0, 0, 255])),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        };
        let evaluated = eval_region(&assertion, &block_frame(), Path::new("unused.yaml"));
        assert!(!evaluated.result.passed);
        let detail = evaluated
            .result
            .diff
            .and_then(|d| d.detail)
            .unwrap_or_default();
        assert!(detail.contains("display region [0,0][4,4]"), "{detail}");
        assert!(detail.contains("display origin [0,4]"), "{detail}");
        assert_eq!(evaluated.error.unwrap().code(), ErrorCode::AssertionFailed);
    }

    /// REL3E: a tap step's JSON says `expect_change: "auto"` explicitly (the
    /// step's own state-change rule runs whether or not the scenario asked), it
    /// carries the app window's `handled` answer and the target block, and a tap
    /// the app never handled passes with that fact instead of a claim.
    #[test]
    fn rel3e_tap_step_reports_handled_target_and_expect_change_auto() {
        const HEAD: &str = "version: 1\nname: rel3e\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        assert!(matches!(step.as_step(), Some(StepRef::Tap(_))));

        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: false,
            handled: Some(false),
            published: 2,
            acks: vec![
                crate::backend::InputAck {
                    seq: 1,
                    handled: false,
                    latency_us: Some(900),
                },
                crate::backend::InputAck {
                    seq: 2,
                    handled: false,
                    latency_us: Some(950),
                },
            ],
            no_focused_editor: false,
            window_removed: false,
            target: Some(serde_json::json!({
                "selector": {"id": "title"},
                "hit": {"node": {"class": "android.widget.TextView"}, "suggest": {"class": "android.widget.Switch"}},
            })),
            settle: None,
        });
        let input = step_input(step, current.input.as_ref(), None)
            .expect("a tap step always has input evidence");
        assert_eq!(input.handled, Some(false));
        assert_eq!(input.expect_change, serde_json::json!("auto"));
        assert_eq!(
            input.handled_evidence.source,
            acos_protocol::HandledSource::Guest
        );
        assert_eq!(input.handled_evidence.published, 2);
        assert_eq!(input.handled_evidence.acked, 2);
        assert_eq!(
            input.handled_evidence.unhandled,
            vec![1, 2],
            "the unhandled event seqs are named"
        );
        assert_eq!(input.target["selector"]["id"], serde_json::json!("title"));
        // The serialised shape is the one verdict.json has always carried.
        let input_json = serde_json::to_value(&input).expect("the input block serialises");
        assert_eq!(
            input_json["handled_evidence"]["source"],
            serde_json::json!("guest")
        );

        // The finding must not turn "nothing consumed it" into a failure, and it
        // must not claim a state change either.
        let evaluated = eval_tap_change(Some(&previous), &current, Capabilities::default(), None);
        assert!(evaluated.result.passed, "{:?}", evaluated.result);
        assert_eq!(evaluated.result.kind, "input_delivery");
        let message = evaluated.result.message.unwrap_or_default();
        assert!(message.contains("did not consume"), "{message}");
        let actual = evaluated.result.actual.expect("the measured facts");
        assert_eq!(actual["delivered"], serde_json::json!(true));
        assert_eq!(actual["handled"], serde_json::json!(false));
        assert_eq!(actual["visual_change"], serde_json::json!(false));
        assert_eq!(actual["acks"], serde_json::json!(2));

        // A step that explicitly asked for a change says `true`, not "auto".
        let flagged = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      \
             expect_change: true\n"
        ))
        .expect("a flagged tap scenario");
        let input = step_input(
            flagged.steps.first().expect("the tap step"),
            current.input.as_ref(),
            None,
        )
        .expect("input evidence");
        assert_eq!(input.expect_change, serde_json::json!(true));

        // No delivery at all is "unknown", never "not handled".
        current.input = None;
        let input = step_input(step, current.input.as_ref(), None).expect("input evidence");
        assert_eq!(input.handled, None);
        assert_eq!(
            input.handled_evidence.source,
            acos_protocol::HandledSource::None
        );
    }

    /// A frame-bound read that finds no frame after an input removed the app's
    /// last window fails the step as before (same code, same status); only the
    /// class, retryability and hint say that retrying cannot help.
    #[test]
    fn a_step_with_no_frame_after_the_task_finished_fails_non_retryably() {
        let finished = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "acos-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: Some(serde_json::json!({
                "task_finished": true,
                "handled_source": "host_window_removed",
            })),
        };
        let exec = StepExec::backend_error(&finished, "acos-art-session", "key");
        let error = exec.error.expect("the step still fails");
        assert_eq!(error.code, ErrorCode::NoFreshFrame);
        assert_eq!(exec.status, Status::Error);
        assert_eq!(error.class, acos_protocol::error::ErrorClass::Assertion);
        assert!(!error.retryable);
        assert!(error.hint.contains("host_window_removed"));
        let details = error.details.expect("details");
        assert_eq!(details["task_finished"], true);
        assert_eq!(details["context"], "key");

        let plain = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "acos-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: Some(serde_json::json!({"art_code": "NO_FRESH_FRAME"})),
        };
        let exec = StepExec::backend_error(&plain, "acos-art-session", "key");
        let error = exec.error.expect("the step fails");
        assert_eq!(exec.status, Status::Error);
        assert_eq!(error.class, acos_protocol::error::ErrorClass::InfraTimeout);
        assert!(error.retryable);
    }

    /// REL3I3: a press that removes the window it was delivered to cannot be
    /// acked (the dialog's `InputEventReceiver` is disposed first), so the host's
    /// removal is the evidence: `handled: true` from `host_window_removed`, and
    /// never from a different window's removal.
    #[test]
    fn a_removed_delivered_window_is_host_handled_and_not_a_guest_ack() {
        const HEAD: &str = "version: 1\nname: rel3i3\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!("{HEAD}steps:\n  - back: {{}}\n"))
            .expect("a one-back scenario");
        let step = scenario.steps.first().expect("the back step");
        assert!(matches!(step.as_step(), Some(StepRef::Back(_))));

        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: None,
            published: 2,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: true,
            target: None,
            settle: None,
        });
        let input = step_input(step, current.input.as_ref(), None).expect("input evidence");
        assert_eq!(
            input.handled,
            Some(true),
            "the delivered window's removal is the consumer's proof"
        );
        assert_eq!(
            input.handled_evidence.source,
            acos_protocol::HandledSource::HostWindowRemoved
        );
        assert_eq!(input.handled_evidence.published, 2);
        assert_eq!(input.handled_evidence.acked, 0);
        let json = serde_json::to_value(&input).expect("serialises");
        assert_eq!(
            json["handled_evidence"]["source"],
            serde_json::json!("host_window_removed")
        );

        // A removal of a *different* window leaves the answer unknown, exactly
        // as it was before this change.
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: None,
            published: 2,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: None,
        });
        let input = step_input(step, current.input.as_ref(), None).expect("input evidence");
        assert_eq!(input.handled, None, "no evidence, no claim");
        assert_eq!(
            input.handled_evidence.source,
            acos_protocol::HandledSource::None
        );
    }

    // ---- REL3H2: an unhandled input is never a silent plain pass -----------

    fn unhandled_delivery(handled: Option<bool>) -> InputDelivery {
        InputDelivery {
            delivered: true,
            visual_change: false,
            handled,
            published: 2,
            acks: vec![
                crate::backend::InputAck {
                    seq: 1,
                    handled: handled.unwrap_or(false),
                    latency_us: Some(900),
                },
                crate::backend::InputAck {
                    seq: 2,
                    handled: handled.unwrap_or(false),
                    latency_us: Some(950),
                },
            ],
            no_focused_editor: false,
            window_removed: false,
            target: Some(serde_json::json!({
                "selector": {"id": "title"},
                "hit": {"node": {"class": "android.widget.TextView"},
                        "suggest": {"class": "android.widget.Switch"}},
            })),
            settle: Some(serde_json::json!({
                "mode": "strict",
                "settled": true,
                "reason": "unhandled_input",
                "bound": "unhandled-input",
                "pixels_changed": false,
            })),
        }
    }

    fn tap_exec(delivery: Option<InputDelivery>) -> StepExec {
        let mut exec = StepExec::pass();
        exec.delivery = delivery;
        exec
    }

    /// The default (no `expect_handled`): the step is still a pass, and it says
    /// so with a structured `INPUT_UNHANDLED` warning that names the step, the
    /// acks and the clickable neighbour - in the step JSON and, via the run
    /// loop, in `provenance.warnings[]`.
    #[test]
    fn rel3h2_an_unhandled_pass_carries_input_unhandled() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        let exec = tap_exec(Some(unhandled_delivery(Some(false))));

        let warning = input_unhandled_warning(step, 0, &exec).expect("an unhandled pass warns");
        assert_eq!(
            warning["code"],
            serde_json::json!(acos_protocol::provenance::WARN_INPUT_UNHANDLED)
        );
        assert_eq!(warning["step"], serde_json::json!(0));
        assert_eq!(warning["step_kind"], serde_json::json!("tap"));
        assert_eq!(warning["handled"], serde_json::json!(false));
        assert_eq!(warning["published"], serde_json::json!(2));
        assert_eq!(warning["acked"], serde_json::json!(2));
        assert_eq!(warning["unhandled"], serde_json::json!([1, 2]));
        let message = warning["message"].as_str().unwrap_or_default();
        assert!(message.contains("nothing consumed it"), "{message}");
        // REL3E's neighbour hint is reused, not re-invented.
        assert!(
            warning["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("Switch"),
            "the hint names the clickable sibling: {warning:#?}"
        );
        // The step's own status is untouched: a warning is a fact, not a verdict.
        assert_eq!(exec.status, Status::Pass);
    }

    /// MERGE3I3 precedence: a gesture the guest acked `handled: false` whose
    /// delivered window the host recorded as removed is *handled* - `handled:
    /// true`, `source: host_window_removed`, and **no** `INPUT_UNHANDLED`
    /// warning, no `INPUT_NOT_HANDLED` failure. The window the press acted on is
    /// gone, so the unhandled ack (which can only describe a window that no
    /// longer exists) cannot outrank that fact. Without the removal the very same
    /// acks keep REL3H2's honest warning.
    #[test]
    fn merge3i3_a_removed_dialog_outranks_an_unhandled_ack() {
        const HEAD: &str = "version: 1\nname: merge3i3\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!("{HEAD}steps:\n  - back: {{}}\n"))
            .expect("a one-back scenario");
        let step = scenario.steps.first().expect("the back step");
        // The engine's own mapping (`acos-cli`'s `delivery()`): two events
        // published, both acked `handled: false`, and the host recorded that the
        // window they went to was removed during the step.
        let handled = acos_protocol::ui::handled_answer(Some(false), 2, false, true);
        assert_eq!(
            handled,
            Some(true),
            "the removal answers the question the disposed receiver could not"
        );
        let mut delivery = unhandled_delivery(Some(false));
        delivery.handled = handled;
        delivery.window_removed = true;
        let exec = tap_exec(Some(delivery.clone()));

        let input = step_input(step, Some(&delivery), None).expect("input evidence");
        assert_eq!(input.handled, Some(true));
        assert_eq!(
            input.handled_evidence.source,
            acos_protocol::HandledSource::HostWindowRemoved
        );
        assert_eq!(
            input.handled_evidence.unhandled,
            vec![1, 2],
            "the guest acks are still reported, they just do not decide"
        );
        let json = serde_json::to_value(&input).expect("serialises");
        assert_eq!(
            json["handled_evidence"]["source"],
            serde_json::json!("host_window_removed")
        );
        assert!(
            input_unhandled_warning(step, 0, &exec).is_none(),
            "a removed dialog is handled: never INPUT_UNHANDLED"
        );
        let strict = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - back:\n      expect_handled: true\n"
        ))
        .expect("a one-back scenario");
        assert!(
            expect_handled_failure(strict.steps.first().expect("the back step"), &exec).is_none(),
            "and `expect_handled: true` holds"
        );

        // The other half of the merge is untouched: the same acks with no
        // removal are the guest's own unhandled answer.
        let plain = unhandled_delivery(Some(false));
        let plain_exec = tap_exec(Some(plain.clone()));
        assert_eq!(
            step_input(step, Some(&plain), None)
                .expect("input evidence")
                .handled_evidence
                .source,
            acos_protocol::HandledSource::Guest
        );
        let warning =
            input_unhandled_warning(step, 0, &plain_exec).expect("an unhandled pass still warns");
        assert_eq!(warning["unhandled"], serde_json::json!([1, 2]));
    }

    /// A handled input, an unknown ack and a step with no delivery never warn -
    /// the warning is the app's own answer, never a guess.
    #[test]
    fn rel3h2_only_a_proven_unhandled_pass_warns() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: inc}}\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        assert!(
            input_unhandled_warning(step, 0, &tap_exec(Some(unhandled_delivery(Some(true)))))
                .is_none()
        );
        assert!(
            input_unhandled_warning(step, 0, &tap_exec(Some(unhandled_delivery(None)))).is_none()
        );
        assert!(input_unhandled_warning(step, 0, &tap_exec(None)).is_none());

        // A step that failed for its own reason keeps that error; the warning
        // would only obscure it.
        let mut failed = tap_exec(Some(unhandled_delivery(Some(false))));
        failed.status = Status::Timeout;
        assert!(input_unhandled_warning(step, 0, &failed).is_none());
    }

    /// `expect_handled: false` is the scenario's "this no-op press is intended":
    /// it silences the warning and changes nothing else.
    #[test]
    fn rel3h2_expect_handled_false_silences_the_warning() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      expect_handled: false\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        let exec = tap_exec(Some(unhandled_delivery(Some(false))));
        assert!(
            input_unhandled_warning(step, 0, &exec).is_none(),
            "expect_handled: false says the no-op is intended"
        );
        assert!(
            expect_handled_failure(step, &exec).is_none(),
            "and it is not a claim"
        );
    }

    /// `expect_handled: true` makes the app's handling a hard requirement: the
    /// same unhandled delivery is now a step failure with `INPUT_NOT_HANDLED`
    /// (error class `assertion`), naming the injected target and the settle
    /// record. A handled delivery passes the claim.
    #[test]
    fn rel3h2_expect_handled_true_fails_with_input_not_handled() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      expect_handled: true\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");

        let failed = expect_handled_failure(step, &tap_exec(Some(unhandled_delivery(Some(false)))))
            .expect("an unhandled gesture fails the claim");
        assert_eq!(failed.status, Status::Fail);
        let error = failed.error.expect("a structured error");
        assert_eq!(error.code, ErrorCode::InputNotHandled);
        assert_eq!(
            error.code.class(),
            acos_protocol::error::ErrorClass::Assertion
        );
        let details = error.details.expect("details");
        assert_eq!(details["reason"], serde_json::json!("expect_handled"));
        assert_eq!(details["handled"], serde_json::json!(false));
        assert_eq!(details["published"], serde_json::json!(2));
        assert_eq!(details["acked"], serde_json::json!(2));
        assert_eq!(
            details["target"]["selector"]["id"],
            serde_json::json!("title")
        );
        assert_eq!(
            details["settle"]["reason"],
            serde_json::json!("unhandled_input"),
            "the settle record travels with the failure"
        );
        // The failing step's frame is still evidence.
        assert!(failed.delivery.is_some());

        // Handled: the claim holds and nothing is reported.
        assert!(
            expect_handled_failure(step, &tap_exec(Some(unhandled_delivery(Some(true))))).is_none()
        );

        // Unknown (no complete ack): the claim cannot be verified - unsupported,
        // never a silent pass.
        let unverified = expect_handled_failure(step, &tap_exec(Some(unhandled_delivery(None))))
            .expect("an unverifiable claim never passes");
        assert_eq!(
            unverified.error.as_ref().map(|error| error.code),
            Some(ErrorCode::UnsupportedAssertion)
        );
    }

    /// SYSUI3A: a tap that removed the window it landed on is a completed
    /// interaction, and its evidence is the removal — even when the remaining
    /// frame's content hash is what the tap step compares. The backend only
    /// publishes `handled: "window-removed"` for a delivered, guest-handled
    /// gesture whose target window it recorded before and no longer records
    /// after (`acos-cli`'s `removed_window_handled`), so this is the single place
    /// the tap contract reads it.
    #[test]
    fn a_handled_window_removal_passes_the_tap_contract() {
        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: Some(true),
            published: 1,
            no_focused_editor: false,
            window_removed: true,
            target: None,
            acks: vec![crate::backend::InputAck {
                seq: 1,
                handled: true,
                latency_us: Some(4000),
            }],
            settle: Some(serde_json::json!({
                "mode": "strict",
                "settled": false,
                "bound": "window-removed",
                "handled": "window-removed",
                "handled_window": "w-shade",
                "handled_window_label": "shade",
                "acked": 1,
            })),
        });
        let evaluated = eval_tap_change(Some(&previous), &current, Capabilities::default(), None);
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        assert_eq!(evaluated.result.kind, "window_removed");
        let message = evaluated.result.message.unwrap_or_default();
        assert!(message.contains("\"shade\""), "{message}");

        // A raw settle timeout is never a pass, handled flag or not: the
        // backend is the only component that may claim the removal. With a tree
        // channel and an unchanged tree, the tap's own change rule has nothing
        // to accept.
        let mut caps = Capabilities::default();
        caps.ui_tree = true;
        let node = acos_protocol::ui::UiNode::new(
            "n",
            "android.widget.FrameLayout",
            acos_protocol::ui::Bounds::new(0, 0, 4, 4),
        );
        let mut with_tree = current.clone();
        with_tree.tree.nodes = vec![node.clone()];
        let mut before_tree = with_tree.clone();
        before_tree.input = None;
        let mut timed_out = with_tree.clone();
        if let Some(input) = timed_out.input.as_mut() {
            input.settle = Some(serde_json::json!({
                "mode": "strict",
                "settled": false,
                "bound": "timeout",
                "reason": "detached",
            }));
        }
        let evaluated = eval_tap_change(Some(&before_tree), &timed_out, caps, None);
        assert!(
            !evaluated.result.passed,
            "a bare settle timeout must stay a failure"
        );
    }

    fn delivered_but_visually_unchanged_input_is_not_a_state_change() {
        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: false,
            handled: None,
            published: 0,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: None,
        });
        let evaluated = eval_tap_change(Some(&previous), &current, Capabilities::default(), None);
        assert!(evaluated.result.passed);
        assert_eq!(evaluated.result.kind, "input_delivery");
        let message = evaluated.result.message.unwrap_or_default();
        assert!(message.contains("host-observed input delivery"));
        assert!(message.contains("no visual change"));
    }

    /// A11YPACE: `expect_change: false` is the "my effect is transient" claim.
    ///
    /// The very case the implicit tree rule fails on (the same tree before and
    /// after, an async effect) passes when the scenario says no change is
    /// claimed, and the assertion *still* proves the input was delivered. It is
    /// never a silent pass: the diff records `change_claimed: false` and the
    /// step's `input.expect_change` reads `false` (not `"auto"`).
    #[test]
    fn a11ypace_expect_change_false_passes_on_an_unchanged_tree_with_delivery_evidence() {
        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: Some(true),
            published: 2,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: None,
        });

        // The default ("auto") rule fails: the tree is unchanged. The
        // capabilities must carry the two evidence channels, or the rule has
        // nothing to compare and passes by construction.
        let caps = Capabilities {
            ui_tree: true,
            screenshot: true,
            ..Capabilities::default()
        };
        let implicit = eval_tap_change(Some(&previous), &current, caps, None);
        assert!(
            !implicit.result.passed,
            "an unchanged tap fails the auto rule"
        );
        assert_eq!(implicit.result.kind, "state_change");

        // The explicit `false` is a delivery claim, not a change claim.
        let explicit = eval_tap_change(Some(&previous), &current, caps, Some(false));
        assert!(explicit.result.passed);
        assert_eq!(explicit.result.kind, "input_delivery");
        assert_eq!(
            explicit
                .result
                .actual
                .as_ref()
                .and_then(|a| a.get("change_claimed")),
            Some(&serde_json::json!(false))
        );
        assert_eq!(
            explicit
                .result
                .actual
                .as_ref()
                .and_then(|a| a.get("expect_change")),
            Some(&serde_json::json!(false))
        );
        let message = explicit.result.message.unwrap_or_default();
        assert!(message.contains("no change claimed"));
        assert!(message.contains("expect_change: false"));

        // A step that claims no change still claims the input *was* delivered.
        let mut undelivered = current.clone();
        if let Some(delivery) = &mut undelivered.input {
            delivery.delivered = false;
        }
        let failed = eval_tap_change(Some(&previous), &undelivered, caps, Some(false));
        assert!(!failed.result.passed);
        assert_eq!(failed.result.kind, "input_delivery");
    }

    /// A11YPACE: the step JSON spells the claim out — `false` for the explicit
    /// no-change tap, `"auto"` when the scenario did not say anything (the
    /// implicit tree rule), and `true` for a pixel claim.
    #[test]
    fn a11ypace_tap_step_reports_the_explicit_no_change_claim() {
        const HEAD: &str = "version: 1\nname: a11ypace\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        for (yaml, want) in [
            ("expect_change: false", serde_json::json!(false)),
            ("", serde_json::json!("auto")),
            ("expect_change: true", serde_json::json!(true)),
        ] {
            let scenario = Scenario::from_yaml_str(&format!(
                "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      {yaml}\n"
            ))
            .expect("a one-tap scenario");
            let step = scenario.steps.first().expect("the tap step");
            let delivery = unhandled_delivery(Some(true));
            let input = step_input(step, Some(&delivery), None).expect("input evidence");
            assert_eq!(input.expect_change, want, "spelling for {yaml:?}");
        }
    }
}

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
mod launch_gate_tests {
    use super::*;
    use crate::backend::ManifestInfo;
    use acos_protocol::scenario::LaunchStep;

    fn refapp_manifest() -> ManifestInfo {
        // The real RefApp shape: the manifest package is `com.refapp` and the
        // activities live under `com.refapp.app`, which is why the old
        // "package part must equal the manifest package" rule rejected
        // `com.refapp.app/.MainActivity`.
        ManifestInfo {
            path: "refapp.apk".to_string(),
            sha256: "0".repeat(64),
            package: "com.refapp".to_string(),
            version_code: 10,
            version_name: "0.1.0".to_string(),
            min_sdk: 29,
            target_sdk: 36,
            label: Some("RefApp".to_string()),
            launcher_activity: Some("com.refapp.app.LauncherIconLight".to_string()),
            activities: vec![
                "com.refapp.app.MainActivity".to_string(),
                "com.refapp.app.LauncherActivity".to_string(),
                "com.refapp.app.LauncherIconLight".to_string(),
            ],
            native_abis: vec!["x86_64".to_string()],
            debuggable: false,
        }
    }

    fn launch(activity: &str) -> LaunchStep {
        LaunchStep {
            activity: Some(activity.to_string()),
            intent_action: None,
            data: None,
            extras: Default::default(),
            clear_state: true,
            settle_timeout_ms: None,
            settle: None,
            idle_kill_seconds: None,
            app_files: Vec::new(),
        }
    }

    #[test]
    fn documented_component_shorthand_passes_the_gate() {
        let manifest = refapp_manifest();
        for activity in [
            "com.refapp.app/.MainActivity",
            "com.refapp.app/MainActivity",
            "com.refapp.app/com.refapp.app.MainActivity",
            "com.refapp.app.MainActivity",
        ] {
            assert!(
                static_launch_assertion(&manifest, &launch(activity)).is_none(),
                "{activity} must pass the launch gate"
            );
        }
    }

    #[test]
    fn undeclared_activity_is_an_invalid_scenario_not_an_assertion() {
        let manifest = refapp_manifest();
        let failure = static_launch_assertion(&manifest, &launch("com.refapp.app/.Nope"))
            .expect("an undeclared target must fail the gate");
        assert_eq!(failure.status, Status::Error, "not an app verdict");
        let error = failure.error.expect("error");
        assert_eq!(error.code, ErrorCode::InvalidScenario);
        assert_ne!(error.code, ErrorCode::AssertionFailed);
        assert_eq!(error.status(), Status::Error);
        let details = error.details.expect("details");
        assert_eq!(details["resolved"], "com.refapp.app.Nope");
        assert_eq!(details["requested"], "com.refapp.app/.Nope");
        assert_eq!(details["error_class"], "invalid_scenario");
        assert!(details["declared_activities"]
            .as_array()
            .expect("declared_activities")
            .iter()
            .any(|v| v == "com.refapp.app.MainActivity"));
        assert!(
            error.message.contains("resolves to `com.refapp.app.Nope`"),
            "the message must show the expansion: {}",
            error.message
        );
    }

    #[test]
    fn a_scenario_without_an_activity_and_no_launcher_is_an_invalid_scenario() {
        let mut manifest = refapp_manifest();
        manifest.launcher_activity = None;
        let step = LaunchStep {
            activity: None,
            intent_action: None,
            data: None,
            extras: Default::default(),
            clear_state: false,
            settle_timeout_ms: None,
            settle: None,
            idle_kill_seconds: None,
            app_files: Vec::new(),
        };
        let failure = static_launch_assertion(&manifest, &step).expect("must fail");
        assert_eq!(failure.status, Status::Error);
        let error = failure.error.expect("error");
        assert_eq!(error.code, ErrorCode::InvalidScenario);
    }
}

#[cfg(test)]
mod service_module_tests {
    use super::*;

    fn step_with_requirement(module: &str) -> Step {
        let mut step = Step::back();
        step.requires_services = vec![module.to_string()];
        step
    }

    /// ADR-0029 item 5: a step that needs an `off` module is unsupported; it is
    /// never executed against behaviour the session does not have.
    #[test]
    fn a_step_that_needs_an_off_module_is_unsupported_never_pass() {
        let step = step_with_requirement("feedback.vibrator");
        assert_eq!(
            missing_service(&step, &[("core".into(), "real".into())]).as_deref(),
            Some("feedback.vibrator")
        );
        assert_eq!(
            missing_service(&step, &[("feedback.vibrator".into(), "off".into())]).as_deref(),
            Some("feedback.vibrator")
        );
        assert_eq!(
            missing_service(
                &step,
                &[
                    ("core".into(), "real".into()),
                    ("feedback.vibrator".into(), "stub".into()),
                ]
            ),
            None
        );
    }

    #[test]
    fn a_step_without_a_requirement_is_never_gated() {
        assert_eq!(missing_service(&Step::back(), &[]), None);
    }
}

#[cfg(test)]
mod content_settle_tests {
    use super::*;
    use acos_protocol::scenario::Scenario;

    fn scenario(yaml: &str) -> Scenario {
        Scenario::from_yaml_str(yaml).expect("scenario parses")
    }

    fn content_record() -> serde_json::Value {
        content_record_for(5)
    }

    /// SE2b: a content record always names the frame it settled.
    fn content_record_for(frame_seq: u64) -> serde_json::Value {
        serde_json::json!({
            "mode": "content",
            "settled": true,
            "window_ms": 300,
            "traversals": 3,
            "signature": "0f0f0f0f0f0f0f0f",
            "frame_seq": frame_seq,
            "pixel_evidence": false,
        })
    }

    fn content_observation(frame_seq: u64, settle: serde_json::Value) -> SessionObservation {
        use acos_protocol::ui::UiTree;
        let mut tree = UiTree::new(
            acos_protocol::FrameMeta::new(
                frame_seq,
                "2026-01-01T00:00:00Z",
                "test",
                100,
                100,
                420,
                "h",
                true,
            ),
            "dev.acos.fixtures.counter",
            Vec::new(),
        );
        tree.frame.frame_seq = frame_seq;
        SessionObservation {
            session_id: "s_test".to_string(),
            package: "dev.acos.fixtures.counter".to_string(),
            frame: tree.frame.clone(),
            tree,
            screenshot_png: None,
            crashed: None,
            input: None,
            settle: Some(settle),
        }
    }

    fn strict_record() -> serde_json::Value {
        serde_json::json!({"mode": "strict", "settled": true})
    }

    const HEADER: &str = "version: 1\nname: se2\napp: dev.acos.fixtures.counter\nisolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, density_dpi: 420}\nsteps:\n  - launch: {activity: .MainActivity}\n";

    /// SE2: a pixel/frame assertion bound to a content-settled frame must fail
    /// closed with the structured reason, never compare pixels.
    #[test]
    fn pixel_assertion_backed_by_content_settle_fails_closed() {
        let parsed = scenario(&format!(
            "{HEADER}  - assert_region: {{x: 0, y: 0, w: 10, h: 10, min_distinct_colors: 1}}\n"
        ));
        let step = &parsed.steps[1];
        let failure = content_settle_pixel_failure(step, Some(&content_record()))
            .expect("a content-bound pixel assertion is a failed binding");
        assert_eq!(failure.status, Status::Fail);
        let error = failure.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "content_settle_pixel");
        assert_eq!(details["pixel_evidence"], false);
        assert_eq!(failure.assertions[0].kind, "frame_binding");
        assert!(!failure.assertions[0].passed);

        // A screenshot comparison is the same pixel claim.
        let parsed = scenario(&format!(
            "{HEADER}  - assert_screenshot: {{baseline: baseline.png, tolerance: 0.0}}\n"
        ));
        let failure = content_settle_pixel_failure(&parsed.steps[1], Some(&content_record()))
            .expect("a content-bound screenshot comparison is a failed binding");
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::AssertionFailed
        );
    }

    /// SE2b: a bounds claim on a content-settled frame fails closed, exactly
    /// like a pixel claim. Before the fix the signature omitted every geometry
    /// field an assertion could read, so `assert_text {bounds: ...}` passed on a
    /// frame whose views were still being translated.
    #[test]
    fn geometry_claims_are_refused_on_content_settle() {
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}, bounds: [0, 0, 10, 10]}}\n"
        ));
        let step = &parsed.steps[1];
        let failure = content_settle_geometry_failure(step, Some(&content_record()))
            .expect("a content-bound bounds claim is a failed binding");
        assert_eq!(failure.status, Status::Fail);
        let error = failure.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "content_settle_geometry");
        assert_eq!(details["geometry_evidence"], false);
        assert_eq!(failure.assertions[0].kind, "frame_binding");
        // Without a bounds claim the same assertion is fine, and a strict frame
        // may back the bounds claim.
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}}}\n"
        ));
        assert!(
            content_settle_geometry_failure(&parsed.steps[1], Some(&content_record())).is_none()
        );
        let parsed = scenario(&format!(
            "{HEADER}  - assert_visible: {{selector: {{id: title}}, bounds: [0, 0, 10, 10]}}\n"
        ));
        assert!(
            content_settle_geometry_failure(&parsed.steps[1], Some(&strict_record())).is_none(),
            "a strict settle may back a bounds claim"
        );
        assert!(
            content_settle_geometry_failure(&parsed.steps[1], Some(&content_record())).is_some()
        );
    }

    /// SE2c: `selector.bounds` is a geometry claim on every assertion kind.
    ///
    /// `Selector::matches_node` compares `selector.bounds` exactly, so a
    /// selector carrying a rectangle reads the same un-hashed geometry an
    /// assertion's own `bounds` does. The false-pass this closes: on a
    /// still-drifting node the reported rect is `0,101,...` instead of
    /// `0,100,...`, so
    /// `assert_not_visible {selector: {text: "Error", bounds: [...]}}` sees "no
    /// match" and passes while the banner is on screen.
    #[test]
    fn selector_bounds_is_a_geometry_claim_on_every_assertion_kind() {
        // One case per assertion kind that takes a selector.
        for yaml in [
            "  - assert_text: {selector: {text: {contains: Welcome}, bounds: [0, 100, 200, 140]}, \
             text: {contains: Welcome}}\n",
            "  - assert_visible: {selector: {text: {contains: Welcome}, bounds: [0, 100, 200, 140]}}\n",
            "  - assert_not_visible: {selector: {text: {contains: Error}, bounds: [0, 100, 200, 140]}}\n",
            "  - assert_state: {selector: {id: title, bounds: [0, 100, 200, 140]}, visible: true}\n",
        ] {
            let parsed = scenario(&format!("{HEADER}{yaml}"));
            let step = &parsed.steps[1];
            let failure = content_settle_geometry_failure(step, Some(&content_record()))
                .unwrap_or_else(|| {
                    panic!("selector.bounds must be refused on {}: {yaml}", step.kind())
                });
            assert_eq!(failure.status, Status::Fail);
            let error = failure.error.as_ref().expect("structured error");
            assert_eq!(error.code, ErrorCode::AssertionFailed);
            let details = error.details.as_ref().expect("details");
            assert_eq!(details["reason"], "content_settle_geometry");
            assert_eq!(details["geometry_evidence"], false);
            assert_eq!(details["bounds_claim"]["assertion"], false);
            assert_eq!(details["bounds_claim"]["selector"], true);
            // A strict-settled frame may back the same claim.
            assert!(
                content_settle_geometry_failure(step, Some(&strict_record())).is_none(),
                "a strict settle may back a selector bounds claim on {}",
                step.kind()
            );
            // No settle record at all changes nothing.
            assert!(content_settle_geometry_failure(step, None).is_none());
        }
        // The *absence* of a rectangle in either position is still allowed: the
        // guard must not refuse ordinary content-settled assertions.
        for yaml in [
            "  - assert_text: {selector: {text: {contains: Welcome}}, text: {contains: Welcome}}\n",
            "  - assert_visible: {selector: {text: {contains: Welcome}}}\n",
            "  - assert_not_visible: {selector: {text: {contains: Error}}}\n",
            "  - assert_state: {selector: {id: title}, visible: true}\n",
        ] {
            let parsed = scenario(&format!("{HEADER}{yaml}"));
            assert!(
                content_settle_geometry_failure(&parsed.steps[1], Some(&content_record()))
                    .is_none(),
                "an assertion without a rectangle must stay evaluable: {yaml}"
            );
        }
        // The assertion's own `bounds` still reports itself as the claim.
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title, bounds: [0, 0, 10, 10]}}, text: {{contains: Welcome}}, bounds: [0, 0, 10, 10]}}\n"
        ));
        let failure = content_settle_geometry_failure(&parsed.steps[1], Some(&content_record()))
            .expect("both rectangle positions are refused");
        let details = failure
            .error
            .as_ref()
            .and_then(|error| error.details.as_ref())
            .expect("details");
        assert_eq!(details["bounds_claim"]["assertion"], true);
        assert_eq!(details["bounds_claim"]["selector"], true);
    }

    /// SE2: a UI/text assertion may be backed by content settle.
    #[test]
    fn text_assertions_are_allowed_on_content_settle() {
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}}}\n"
        ));
        assert!(
            content_settle_pixel_failure(&parsed.steps[1], Some(&content_record())).is_none(),
            "a text assertion must be evaluable on a content-stable tree"
        );
        // A strict-settled bound frame is unaffected as well.
        assert!(content_settle_pixel_failure(&parsed.steps[1], Some(&strict_record())).is_none());
        // No settle record: unchanged behaviour (nothing new is refused).
        assert!(content_settle_pixel_failure(&parsed.steps[1], None).is_none());
    }

    /// SE2: `fast` still never backs a pass. The fast guard is unchanged and
    /// independent of the content guard.
    #[test]
    fn fast_still_never_backs_a_pass() {
        let failure = fast_bound_failure("assert_text");
        assert_eq!(failure.status, Status::Fail);
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::AssertionFailed
        );
        // And a pixel assertion on a fast-bound frame is still refused by the
        // existing fast guard (`fast` never backs a pass).
        let parsed = scenario(&format!(
            "{HEADER}  - assert_region: {{x: 0, y: 0, w: 10, h: 10, min_distinct_colors: 1}}\n"
        ));
        let fast = fast_bound_failure(parsed.steps[1].kind());
        assert_eq!(
            fast.error.as_ref().unwrap().code,
            ErrorCode::AssertionFailed
        );
    }

    /// SE2: a step that asks for content settle and gets no content record
    /// fails closed (no backend can silently downgrade the rule).
    #[test]
    fn a_content_step_without_a_content_record_fails_closed() {
        let parsed = scenario(&format!(
            "{HEADER}  - tap: {{x: 1, y: 2, settle: content}}\n"
        ));
        let step = &parsed.steps[1];
        let mut exec = StepExec::pass();
        exec.settle = Some(serde_json::json!({"mode": "strict", "settled": true}));
        let failure = content_settle_unhonored(step, &exec).expect("downgrade is refused");
        assert_eq!(failure.status, Status::Unsupported);
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::UnsupportedAssertion
        );
        // SE2b: a mode string is not enough - the record must be a *settled*
        // one that names the very frame the step observed.
        exec.settle = Some(content_record());
        assert!(
            content_settle_unhonored(step, &exec).is_some(),
            "a record with no observation frame identity never honours the step"
        );
        exec.settle = None;
        exec.observation = Some(content_observation(5, content_record_for(5)));
        assert!(content_settle_unhonored(step, &exec).is_none());
    }

    /// SE2b finding 4: the content record must be settled AND bound to the
    /// observation's own frame. A mode string from a stale record (or an
    /// unsettled one) is a downgrade, not a pass.
    #[test]
    fn content_settle_requires_the_settled_frame_identity() {
        let parsed = scenario(&format!(
            "{HEADER}  - tap: {{x: 1, y: 2, settle: content}}\n"
        ));
        let step = &parsed.steps[1];
        let mut exec = StepExec::pass();
        // Record for another traversal: refused.
        exec.observation = Some(content_observation(6, content_record_for(5)));
        let failure = content_settle_unhonored(step, &exec).expect("another frame is not evidence");
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::UnsupportedAssertion
        );
        let details = failure.error.as_ref().unwrap().details.clone().unwrap();
        assert_eq!(details["reason"], "content_settle_unhonored");
        assert_eq!(details["observation_frame_seq"], 6);
        // An unsettled content record: refused.
        let mut unsettled = content_record_for(6);
        unsettled["settled"] = serde_json::json!(false);
        exec.observation = Some(content_observation(6, unsettled));
        assert!(content_settle_unhonored(step, &exec).is_some());
        // No record at all: refused.
        exec.observation = Some(content_observation(6, strict_record()));
        assert!(content_settle_unhonored(step, &exec).is_some());
        // The settled record for exactly this frame: honoured.
        exec.observation = Some(content_observation(6, content_record_for(6)));
        assert!(content_settle_unhonored(step, &exec).is_none());
    }

    /// SE2b finding 8: step evidence publishes the *action's* settle record, not
    /// the session's sticky bound record from an earlier traversal/action.
    #[test]
    fn step_evidence_prefers_the_per_action_settle() {
        use crate::backend::InputDelivery;
        let mut observation = content_observation(6, strict_record());
        observation.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: None,
            published: 0,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: Some(content_record_for(6)),
        });
        let settle = step_settle(Some(&observation), None, 1).expect("a record");
        assert_eq!(settle["mode"], "content");
        // Only the sticky record: it is used, but it is the sticky one.
        observation.input = None;
        let settle = step_settle(Some(&observation), None, 1).expect("a record");
        assert_eq!(settle["mode"], "strict");
        // No observation at all: the step's own record still travels.
        let settle = step_settle(None, Some(&content_record_for(6)), 1).expect("a record");
        assert_eq!(settle["mode"], "content");
    }

    /// SE2b finding 9: a pinned negative expectation is enforced. A negative
    /// that fails with another code/reason is a harness error, never green.
    #[test]
    fn a_negative_failure_must_match_its_pinned_error() {
        let expected = ExpectedError {
            code: "ASSERTION_FAILED".to_string(),
            reason: Some("content_settle_pixel".to_string()),
        };
        let failure = |code: ErrorCode, reason: Option<&str>| {
            let error = ProtocolError::new(code, "boom".to_string())
                .with_details(serde_json::json!({"reason": reason.unwrap_or("other")}));
            FailureClassification {
                code,
                step_index: Some(2),
                summary: "boom".to_string(),
                error,
            }
        };
        // Matching code + reason: the control is accepted (status untouched).
        let mut status = Status::Fail;
        let mut actual = Some(failure(
            ErrorCode::AssertionFailed,
            Some("content_settle_pixel"),
        ));
        let mut notes = Vec::new();
        apply_expectation(
            Expectation::Fail,
            Some(&expected),
            &mut status,
            &mut actual,
            &mut notes,
        );
        assert_eq!(status, Status::Fail);
        assert!(
            notes
                .iter()
                .any(|note| note.contains("exactly as declared")),
            "{notes:?}"
        );
        // Right code, wrong reason: harness error.
        let mut status = Status::Fail;
        let mut actual = Some(failure(ErrorCode::AssertionFailed, Some("something_else")));
        let mut notes = Vec::new();
        apply_expectation(
            Expectation::Fail,
            Some(&expected),
            &mut status,
            &mut actual,
            &mut notes,
        );
        assert_eq!(status, Status::Error);
        let actual = actual.expect("failure");
        assert_eq!(actual.code, ErrorCode::Internal);
        assert_eq!(
            actual.error.details.as_ref().unwrap()["reason"],
            "negative_expectation_mismatch"
        );
        // A TIMEOUT control pins the timeout code and its reason.
        let expected = ExpectedError {
            code: "TIMEOUT".to_string(),
            reason: Some("content-not-stable".to_string()),
        };
        let mut status = Status::Timeout;
        let mut actual = Some(failure(ErrorCode::Timeout, Some("content-not-stable")));
        let mut notes = Vec::new();
        apply_expectation(
            Expectation::NonPass,
            Some(&expected),
            &mut status,
            &mut actual,
            &mut notes,
        );
        assert_eq!(status, Status::Timeout);
        // A scenario that declares both `pass` and a pinned error is invalid.
        let parsed = Scenario::from_yaml_str_unvalidated(&format!(
            "{HEADER}expect_error: {{code: ASSERTION_FAILED}}\n"
        ))
        .expect("parses");
        let report = parsed.validate();
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.path.contains("expect_error")),
            "expect_error on a pass scenario must be INVALID_SCENARIO: {report:?}"
        );
    }

    /// SE2: `expect_change` (a pixel claim) cannot combine with content settle.
    #[test]
    fn expect_change_with_content_settle_is_invalid() {
        let yaml =
            format!("{HEADER}  - tap: {{x: 1, y: 2, settle: content, expect_change: true}}\n");
        let parsed = Scenario::from_yaml_str_unvalidated(&yaml).expect("parses");
        let report = parsed.validate();
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.path.contains("expect_change")),
            "content settle + expect_change must be INVALID_SCENARIO: {report:?}"
        );
    }

    #[test]
    fn content_settle_parses_on_inputs_and_launch() {
        let yaml = "version: 1\nname: se2\napp: dev.acos.fixtures.counter\nisolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, density_dpi: 420}\nsteps:\n  - launch: {activity: .MainActivity, settle: content}\n  - tap: {x: 1, y: 2, settle: content}\n  - type: {text: hi, settle: content}\n  - key: {key: enter, settle: content}\n";
        let parsed = scenario(yaml);
        assert_eq!(parsed.validate().errors, Vec::new());
        assert!(matches!(
            parsed.steps[0].launch.as_ref().unwrap().settle,
            Some(StepSettle::Content)
        ));
        assert!(matches!(
            parsed.steps[1].tap.as_ref().unwrap().settle,
            Some(StepSettle::Content)
        ));
    }
}

/// REL3A: content stability as a first-class settle mode for **every** wait,
/// assertion and action, and the "a settle that timed out is never a pass" rule.
///
/// These tests drive `run_scenario` through a scripted backend that can be in the
/// one state the v0.3.0 feedback kept hitting: a screen whose pixels never settle
/// (an endless animation) while its tree content is stable. Before REL3A a
/// `wait_for`/`assert_text` on that screen could only time out (F-07) and an
/// `assert_text` with `timeout_ms` returned ~1 ms later (F-13).
#[cfg(test)]
mod rel3a_settle_tests {
    use super::*;
    use acos_protocol::scenario::Scenario;
    use acos_protocol::ui::{Bounds, UiNode, UiTree};
    use acos_protocol::{Backend as ProtocolBackend, FrameMeta};

    /// A screen that animates forever in pixels, with a stable tree.
    struct AnimatingBackend {
        /// `true` = the pixels never stop (strict settle can never succeed).
        animating: bool,
        /// Requested observation settle modes, in call order.
        modes: Vec<&'static str>,
        /// The mode requested for the *next* observation.
        next_mode: ObservationSettle,
        /// Refreshes served before the awaited text appears (F-13's race).
        text_missing_polls: usize,
        /// How many refreshes have run.
        polls: usize,
        /// How many content-settled refreshes have run.
        content_polls: usize,
        /// REL3A §2: when set, only the *first* content-settled observation
        /// satisfies the text condition; every later one is content-stable but
        /// no longer holds it. A single-sample content pass returns here.
        flip_after_first_content: bool,
        /// HWFALLBACK: report a window that asked for hardware acceleration and
        /// was painted in software.
        renderer_fallback: bool,
        frame_seq: u64,
        cached: Option<SessionObservation>,
    }

    impl AnimatingBackend {
        fn new(animating: bool) -> Self {
            let mut backend = Self {
                animating,
                modes: Vec::new(),
                next_mode: ObservationSettle::Strict,
                text_missing_polls: 0,
                polls: 0,
                content_polls: 0,
                flip_after_first_content: false,
                renderer_fallback: false,
                frame_seq: 1,
                cached: None,
            };
            backend.cached = Some(backend.observation(false, None));
            backend
        }

        fn tree(&self, text_ready: bool) -> UiTree {
            let mut id = UiNode::new("n1", "android.widget.TextView", Bounds::new(0, 0, 100, 40))
                .with_text("Welcome to RefApp");
            id.resource_id = "dev.acos.fixtures:id/title".to_string();
            let mut children = vec![id];
            if text_ready {
                let mut results =
                    UiNode::new("n2", "android.widget.TextView", Bounds::new(0, 40, 100, 80))
                        .with_text("19 results");
                results.resource_id = "dev.acos.fixtures:id/results".to_string();
                children.push(results);
            }
            let mut tree = UiTree::new(
                FrameMeta::new(
                    self.frame_seq,
                    "2026-01-01T00:00:00Z",
                    "test",
                    100,
                    100,
                    420,
                    "h",
                    true,
                ),
                "dev.acos.fixtures.counter",
                children,
            );
            tree.frame.frame_seq = self.frame_seq;
            if self.renderer_fallback {
                let mut overlay = acos_protocol::ui::WindowInfo::new(0);
                overlay.label = "Overlay#1".to_string();
                overlay.id = "ab12".to_string();
                overlay.renderer_fallback = true;
                let mut main = acos_protocol::ui::WindowInfo::new(1);
                main.label = "main".to_string();
                tree.windows = vec![overlay, main];
            }
            tree
        }

        fn observation(
            &self,
            text_ready: bool,
            settle: Option<serde_json::Value>,
        ) -> SessionObservation {
            let tree = self.tree(text_ready);
            SessionObservation {
                session_id: "s_rel3a".to_string(),
                package: "dev.acos.fixtures.counter".to_string(),
                frame: tree.frame.clone(),
                tree,
                screenshot_png: None,
                crashed: None,
                input: None,
                settle,
            }
        }

        fn strict_timeout() -> BackendError {
            BackendError::Protocol {
                code: ErrorCode::Timeout,
                detail: "strict settle timed out (animating)".to_string(),
                hint: Some("use settle: content".to_string()),
                details: Some(serde_json::json!({
                    "settle": {
                        "mode": "strict",
                        "settled": false,
                        "bound": "timeout",
                        "reason": "animating",
                    }
                })),
            }
        }
    }

    impl Backend for AnimatingBackend {
        fn id(&self) -> &'static str {
            "rel3a-scripted"
        }

        fn protocol_backend(&self) -> ProtocolBackend {
            ProtocolBackend::AcosNative
        }

        fn fidelity(&self) -> Fidelity {
            Fidelity::NativeRuntime
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities {
                static_manifest: true,
                launch: true,
                ui_tree: true,
                logs: false,
                screenshot: true,
                input: true,
                reset: false,
                environment: false,
                crash_reports: false,
                services: true,
            }
        }

        fn manifest(&mut self, apk: &Path) -> Result<crate::backend::ManifestInfo, BackendError> {
            Ok(crate::backend::ManifestInfo {
                path: apk.display().to_string(),
                sha256: "0".repeat(64),
                package: "dev.acos.fixtures.counter".to_string(),
                version_code: 1,
                version_name: "1.0".to_string(),
                min_sdk: 26,
                target_sdk: 34,
                label: None,
                launcher_activity: Some("dev.acos.fixtures.counter.MainActivity".to_string()),
                activities: vec!["dev.acos.fixtures.counter.MainActivity".to_string()],
                native_abis: Vec::new(),
                debuggable: true,
            })
        }

        fn launch(
            &mut self,
            _request: &LaunchRequest,
        ) -> Result<crate::backend::LaunchOutcome, BackendError> {
            self.frame_seq += 1;
            let observation = self.observation(false, None);
            Ok(crate::backend::LaunchOutcome {
                session_id: "s_rel3a".to_string(),
                package: "dev.acos.fixtures.counter".to_string(),
                frame: Some(observation.frame.clone()),
                screenshot_png: None,
                crashed: None,
                detail: serde_json::json!({}),
            })
        }

        fn observe(&mut self) -> Result<SessionObservation, BackendError> {
            self.cached.clone().ok_or_else(|| BackendError::Timeout {
                detail: "no observation yet".to_string(),
            })
        }

        fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
            self.polls += 1;
            let mode = self.next_mode;
            self.modes.push(mode.as_str());
            self.frame_seq += 1;
            if mode == ObservationSettle::Content {
                self.content_polls += 1;
            }
            let text_ready = if self.flip_after_first_content && mode == ObservationSettle::Content
            {
                self.content_polls == 1
            } else {
                self.polls > self.text_missing_polls
            };
            let observation = match mode {
                ObservationSettle::Strict => {
                    if self.animating {
                        return Err(Self::strict_timeout());
                    }
                    self.observation(
                        text_ready,
                        Some(serde_json::json!({
                            "mode": "strict",
                            "settled": true,
                            "bound": "strict-event",
                            "tree_age_ms": 7,
                        })),
                    )
                }
                ObservationSettle::Content => self.observation(
                    text_ready,
                    Some(serde_json::json!({
                        "mode": "content",
                        "settled": true,
                        "bound": "content-stable",
                        "window_ms": 300,
                        "traversals": 3,
                        "elapsed_ms": 320,
                        "frame_seq": self.frame_seq,
                        "pixel_evidence": false,
                    })),
                ),
            };
            self.cached = Some(observation.clone());
            Ok(observation)
        }

        fn capture(&mut self) -> Result<SessionObservation, BackendError> {
            self.refresh()
        }

        fn set_observation_settle(&mut self, mode: ObservationSettle) {
            self.next_mode = mode;
        }
    }

    fn scenario(yaml: &str) -> Scenario {
        Scenario::from_yaml_str(yaml).expect("scenario parses")
    }

    fn run(scenario_yaml: &str, backend: AnimatingBackend) -> RunOutcome {
        run_recording(scenario_yaml, backend).0
    }

    /// Like [`run`], but also returns the observation settle modes the backend
    /// was asked for, in order (REL3A: the mode must not leak between steps).
    fn run_recording(
        scenario_yaml: &str,
        mut backend: AnimatingBackend,
    ) -> (RunOutcome, Vec<&'static str>) {
        let temp = std::env::temp_dir().join(format!(
            "acos-rel3a-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).expect("scratch dir");
        // `run_scenario` hashes the scenario file for the reproducer, so the path
        // must name real bytes (the backend never reads it).
        let scenario_path = temp.join("rel3a.yaml");
        std::fs::write(&scenario_path, scenario_yaml).expect("scenario file");
        let options = RunOptions {
            apk: PathBuf::from("fixtures/build/apps/counter.apk"),
            scenario_path,
            artifacts_dir: temp.clone(),
            required_fidelity: None,
            request_id: "req_rel3a".to_string(),
            flags: Vec::new(),
            acos_version: "0.3.0".to_string(),
            // REL3B: the engine the run was started with and the structured
            // warnings it collected. These unit tests run a scripted backend
            // that emulates the ART content rule, and the scenario declares no
            // `engine:`, so the provenance fields never change a verdict here.
            services: Vec::new(),
            engine: "art".to_string(),
            warnings: Vec::new(),
        };
        let parsed = scenario(scenario_yaml);
        let outcome = run_scenario(
            &parsed,
            &options,
            &mut backend,
            &crate::clock::FixedClock::new(1_794_318_674_000),
        )
        .expect("run_scenario succeeds");
        let modes = backend.modes.clone();
        let _ = std::fs::remove_dir_all(&temp);
        (outcome, modes)
    }

    const HEADER: &str = "version: 1\nname: rel3a\napp: dev.acos.fixtures.counter\nisolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, density_dpi: 420}\n";

    /// HWFALLBACK: a window that asked for `FLAG_HARDWARE_ACCELERATED` and got
    /// software rendering is named in the verdict (note + provenance warning),
    /// once per window however many observations see it; a run whose windows
    /// all rendered as asked has neither.
    #[test]
    fn hardware_renderer_fallback_is_a_visible_verdict_note() {
        let yaml = format!(
            "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n"
        );
        let mut backend = AnimatingBackend::new(true);
        backend.renderer_fallback = true;
        backend.cached = Some(backend.observation(false, None));
        let verdict = run(&yaml, backend).verdict;
        let notes: Vec<&String> = verdict
            .notes
            .iter()
            .filter(|n| n.starts_with("hardware_renderer_fallback:"))
            .collect();
        assert_eq!(notes.len(), 1, "one note per window: {:?}", verdict.notes);
        assert!(
            notes[0].contains("package=dev.acos.fixtures.counter"),
            "{}",
            notes[0]
        );
        assert!(notes[0].contains("window=Overlay#1"), "{}", notes[0]);
        let warnings = verdict.provenance.as_ref().expect("provenance")["warnings"]
            .as_array()
            .expect("warnings")
            .clone();
        assert!(
            warnings
                .iter()
                .any(|w| w["code"] == "hardware_renderer_fallback" && w["window"] == "Overlay#1"),
            "{warnings:?}"
        );

        let clean = run(&yaml, AnimatingBackend::new(true)).verdict;
        assert!(
            !clean
                .notes
                .iter()
                .any(|n| n.contains("hardware_renderer_fallback")),
            "{:?}",
            clean.notes
        );
    }

    /// REL3A §1/§2: a `wait_for` on a forever-animating screen passes on the
    /// content-stable rule by default and says so in its step JSON.
    ///
    /// Before REL3A, `wait_for` had no settle option and every poll used the
    /// strict rule, so this step could only time out (the v0.3.0 P1 report: 31 s
    /// TIMEOUT on the RN onboarding screen, `animations: off` did not help).
    #[test]
    fn wait_for_falls_back_to_content_and_reports_it() {
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n"
            ),
            AnimatingBackend::new(true),
        );
        let step = &outcome.verdict.steps[0];
        assert_eq!(
            step.status,
            Status::Pass,
            "content stability backs a text wait"
        );
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["mode"], "content");
        assert_eq!(settle["settled"], true);
        assert_eq!(settle["fallback_from"], "strict");
        assert!(
            settle["waited_ms"].as_u64().is_some(),
            "waited_ms is present"
        );
        assert!(settle["reason"].as_str().is_some(), "reason is present");
    }

    /// REL3A §2: one content-settled observation is not a verdict. A wait whose
    /// condition holds on the first stable sample and then stops holding must
    /// not pass (it did before REL3A: the first sample was returned at once).
    #[test]
    fn a_single_content_observation_does_not_pass_a_wait() {
        let mut backend = AnimatingBackend::new(true);
        backend.flip_after_first_content = true;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: results}}, timeout_ms: 1500}}\n"
            ),
            backend,
        );
        let step = &outcome.verdict.steps[0];
        assert!(
            !step.status.is_pass(),
            "a condition that held on one content sample and then stopped must not pass"
        );
    }

    /// REL3A §1: the observation settle rule is scoped to the observation loop.
    /// A content fallback in a wait must be restored to strict before the next
    /// step's capture; otherwise the capture inherits `settle: content` and
    /// reports pixel evidence from a frame that never stopped animating.
    #[test]
    fn a_content_observation_does_not_leak_into_the_next_capture() {
        let (outcome, modes) = run_recording(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n  - capture: {{name: leak, fresh: true}}\n"
            ),
            AnimatingBackend::new(true),
        );
        assert_eq!(outcome.verdict.steps[0].status, Status::Pass);
        let capture = &outcome.verdict.steps[1];
        assert!(
            !capture.status.is_pass(),
            "a capture after a content wait must use the strict rule, not inherit content"
        );
        assert_eq!(
            modes.last().copied(),
            Some("strict"),
            "the capture must observe under strict, got modes {modes:?}"
        );
    }

    /// REL3A §1/§3: `wait_for {settle: strict}` never silently falls back, and a
    /// strict settle that never succeeds is a TIMEOUT, never a pass.
    #[test]
    fn wait_for_strict_on_an_animating_screen_is_a_timeout() {
        let outcome = run(
            &format!("{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 300, settle: strict}}\n"),
            AnimatingBackend::new(true),
        );
        let step = &outcome.verdict.steps[0];
        assert_eq!(step.status, Status::Timeout);
        assert!(!step.status.is_pass());
        let error = step.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::Timeout);
        assert_eq!(error.code.class().as_str(), "infra_timeout");
    }

    /// REL3A §4: `assert_text` honours `timeout_ms`. Before the fix the assertion
    /// read the bound frame once (1 ms after the action) and failed even though
    /// the text arrived moments later (F-13). With `timeout_ms` absent it still
    /// evaluates exactly one observation, so the old cheap path is unchanged.
    #[test]
    fn assert_text_honours_timeout_ms() {
        let mut backend = AnimatingBackend::new(false);
        backend.text_missing_polls = 2;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 2000, settle: strict}}\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}, timeout_ms: 4000}}\n"
            ),
            backend,
        );
        assert_eq!(outcome.verdict.steps[0].status, Status::Pass);
        let step = &outcome.verdict.steps[1];
        assert_eq!(
            step.status,
            Status::Pass,
            "the assertion waited for the async text instead of racing it"
        );
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["settled"], true);
        assert!(settle["waited_ms"].as_u64().is_some());

        // Without `timeout_ms` the assertion is the single-observation check it
        // always was: the same screen fails.
        let mut backend = AnimatingBackend::new(false);
        backend.text_missing_polls = 2;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 2000, settle: strict}}\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}}}\n"
            ),
            backend,
        );
        assert_eq!(outcome.verdict.steps[1].status, Status::Fail);
    }

    /// REL3A §1/§4: assertions use the content-stable fallback too, so a text
    /// assertion on an animating screen does not need `settle: content` spelled
    /// out.
    #[test]
    fn assert_text_waits_under_content_settle_on_an_animating_screen() {
        let mut backend = AnimatingBackend::new(true);
        backend.text_missing_polls = 1;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}, timeout_ms: 4000}}\n"
            ),
            backend,
        );
        let step = &outcome.verdict.steps[0];
        assert_eq!(step.status, Status::Pass);
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["mode"], "content");
        assert_eq!(settle["settled"], true);
        assert_eq!(settle["fallback_from"], "strict");
    }

    /// REL3A §3: an assertion that never obtains a settled observation fails as
    /// an infra timeout (error class `infra_timeout`), never as a pass and never
    /// as an app assertion failure.
    #[test]
    fn an_assertion_without_a_settled_observation_is_an_infra_timeout() {
        // Content is requested explicitly, and the backend reports a content
        // record for a different frame (so nothing it says can be trusted).
        struct NeverSettles(AnimatingBackend);
        impl Backend for NeverSettles {
            fn id(&self) -> &'static str {
                "rel3a-never"
            }
            fn protocol_backend(&self) -> ProtocolBackend {
                ProtocolBackend::AcosNative
            }
            fn fidelity(&self) -> Fidelity {
                Fidelity::NativeRuntime
            }
            fn capabilities(&self) -> Capabilities {
                self.0.capabilities()
            }
            fn manifest(
                &mut self,
                apk: &Path,
            ) -> Result<crate::backend::ManifestInfo, BackendError> {
                self.0.manifest(apk)
            }
            fn launch(
                &mut self,
                request: &LaunchRequest,
            ) -> Result<crate::backend::LaunchOutcome, BackendError> {
                self.0.launch(request)
            }
            fn observe(&mut self) -> Result<SessionObservation, BackendError> {
                self.0.observe()
            }
            fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
                Err(AnimatingBackend::strict_timeout())
            }
            fn set_observation_settle(&mut self, mode: ObservationSettle) {
                self.0.set_observation_settle(mode);
            }
        }
        let temp = std::env::temp_dir().join(format!("acos-rel3a-never-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).expect("scratch dir");
        // `run_scenario` hashes the scenario file for the reproducer, so the path
        // must name real bytes (the backend never reads it).
        let yaml = format!(
            "{HEADER}steps:\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}, timeout_ms: 300}}\n"
        );
        let scenario_path = temp.join("rel3a.yaml");
        std::fs::write(&scenario_path, &yaml).expect("scenario file");
        let options = RunOptions {
            apk: PathBuf::from("fixtures/build/apps/counter.apk"),
            scenario_path,
            artifacts_dir: temp.clone(),
            required_fidelity: None,
            request_id: "req_rel3a_never".to_string(),
            flags: Vec::new(),
            acos_version: "0.3.0".to_string(),
            // REL3B: the engine the run was started with and the structured
            // warnings it collected. These unit tests run a scripted backend
            // that emulates the ART content rule, and the scenario declares no
            // `engine:`, so the provenance fields never change a verdict here.
            services: Vec::new(),
            engine: "art".to_string(),
            warnings: Vec::new(),
        };
        let parsed = scenario(&yaml);
        let mut backend = NeverSettles(AnimatingBackend::new(true));
        let outcome = run_scenario(
            &parsed,
            &options,
            &mut backend,
            &crate::clock::FixedClock::new(1_794_318_674_000),
        )
        .expect("run_scenario succeeds");
        let _ = std::fs::remove_dir_all(&temp);
        let step = &outcome.verdict.steps[0];
        assert_eq!(step.status, Status::Timeout);
        let error = step.error.as_ref().expect("structured error");
        assert_eq!(error.code.class().as_str(), "infra_timeout");
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["settled"], false);
    }

    /// REL3A §1: content stability still never backs a pixel claim. The pixel
    /// assertion that follows a content-settled wait fails closed.
    #[test]
    fn a_pixel_assertion_after_a_content_settled_wait_fails_closed() {
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n  - assert_region: {{x: 0, y: 0, w: 10, h: 10, min_distinct_colors: 1}}\n"
            ),
            AnimatingBackend::new(true),
        );
        assert_eq!(outcome.verdict.steps[0].status, Status::Pass);
        let step = &outcome.verdict.steps[1];
        assert!(!step.status.is_pass(), "a pixel claim needs pixel evidence");
        let error = step.error.as_ref().expect("structured error");
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "content_settle_pixel");
    }

    /// REL3A §2: an observation may only be labelled `mode: content` on a
    /// backend settle record. With no record the executor names the rule it
    /// asked for and marks it unconfirmed - never a content verdict it did not
    /// measure.
    #[test]
    fn an_unconfirmed_content_observation_is_labelled_strict() {
        let backend = AnimatingBackend::new(false);
        let observation = backend.observation(true, None);
        let record = settle_record_of(&observation, ObservationSettle::Content, 12, Some("strict"))
            .expect("a record");
        assert_eq!(record["mode"], "strict");
        assert_eq!(record["fallback_unconfirmed"], true);
        assert_eq!(record["requested_mode"], "content");
        assert_eq!(record["settled"], true);
        assert_eq!(
            record["reason"],
            crate::settle::SETTLE_REASON_FALLBACK_UNCONFIRMED
        );
    }

    /// REL3A §1: `settle: fast` is rejected on waits and assertions at
    /// validation time, with the options that do work named.
    #[test]
    fn fast_is_rejected_on_observation_steps() {
        for yaml in [
            "  - wait_for: {selector: {id: title}, timeout_ms: 1000, settle: fast}\n",
            "  - assert_text: {selector: {id: title}, text: {contains: Welcome}, settle: fast}\n",
            "  - assert_visible: {selector: {id: title}, settle: fast}\n",
            "  - assert_state: {selector: {id: title}, visible: true, settle: fast}\n",
        ] {
            let error = Scenario::from_yaml_str(&format!("{HEADER}steps:\n{yaml}"))
                .expect_err("settle: fast must be INVALID_SCENARIO");
            assert!(
                error
                    .errors
                    .iter()
                    .any(|error| error.path.ends_with(".settle")),
                "settle: fast must be rejected at the step's `settle` path for {yaml}: {error:?}"
            );
        }
        // And the modes that do work parse cleanly.
        let parsed = scenario(&format!(
            "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 1000, settle: content}}\n  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}, settle: content, timeout_ms: 2000}}\n"
        ));
        assert_eq!(parsed.validate().errors, Vec::new());
    }
}

#[cfg(test)]
mod metro3_tests {
    use super::*;

    #[test]
    fn tree_size_records_then_fails_when_the_tree_grew() {
        assert!(
            eval_tree_size(8, None).result.passed,
            "record a non-empty tree"
        );
        assert!(
            !eval_tree_size(0, None).result.passed,
            "an empty tree is no baseline"
        );
        let base = ("before".to_string(), Some(8usize));
        assert!(eval_tree_size(8, Some(&base)).result.passed);
        assert!(
            eval_tree_size(5, Some(&base)).result.passed,
            "fewer nodes is fine"
        );
        let doubled = eval_tree_size(16, Some(&base));
        assert!(
            !doubled.result.passed,
            "a doubled tree (stale root) must fail"
        );
        assert!(doubled
            .result
            .diff
            .and_then(|d| d.detail)
            .unwrap()
            .contains("stale or doubled root"));
        let unknown = ("nope".to_string(), None);
        assert!(!eval_tree_size(1, Some(&unknown)).result.passed);
    }
}

#[cfg(test)]
mod rn_symbolication_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// A Metro that maps generated line 1 to `Other.js` and line 2 to `App.js`.
    fn mock_metro() -> (u16, Arc<Mutex<usize>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(0));
        let count = Arc::clone(&requests);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..split]);
                        let len = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= split + 4 + len {
                            break;
                        }
                    }
                }
                *count.lock().unwrap() += 1;
                let text = String::from_utf8_lossy(&raw);
                let (head, req_body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
                let mut parts = head.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let response = if method == "POST" && path == "/symbolicate" {
                    let file = if req_body.contains("\"lineNumber\":1,") {
                        "Other.js"
                    } else {
                        "App.js"
                    };
                    let body = serde_json::json!({
                        "stack": [{"file": file, "lineNumber": 7, "column": 0}]
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, requests)
    }

    fn thrown(seq: u64, line: u32) -> LogRecord {
        LogRecord {
            seq,
            timestamp_ms: seq,
            level: acos_protocol::LogLevel::Error,
            tag: "ReactNative".into(),
            message: format!("TypeError: x, stack:\nonPress@{line}:5"),
        }
    }

    fn wait_for<'a>(
        port: u16,
        current: Option<&str>,
        assertion: &'a acos_protocol::scenario::JsErrorAssertion,
    ) -> JsWait<'a> {
        JsWait {
            assertion,
            scope_start: 0,
            symbolicator: crate::symbolicate::Symbolicator::new(Some(port), None),
            current_revision: current.map(str::to_string),
            entry: JsEntry::starting_now(assertion.timeout_ms),
        }
    }

    /// One poll over `logs` without a screen: did it settle the assertion?
    fn polled(
        port: u16,
        assertion: &acos_protocol::scenario::JsErrorAssertion,
        logs: &[LogRecord],
        symbols: &mut RnSymbolication,
    ) -> bool {
        let wait = wait_for(port, None, assertion);
        JsObservation::new(&wait, logs, None, 0, SYMBOLICATE_RETRY, symbols).settled(assertion)
    }

    fn assertion(value: serde_json::Value) -> acos_protocol::scenario::JsErrorAssertion {
        serde_json::from_value(value).unwrap()
    }

    /// A backend whose screen reads and log lines are scripted: `reads[n]` is
    /// the n-th traversal, as (tree nodes or a failure, the lines the app logs
    /// while it is read).
    #[derive(Default)]
    struct Screens {
        reads: std::collections::VecDeque<(
            Result<Vec<acos_protocol::ui::UiNode>, ()>,
            Vec<LogRecord>,
        )>,
        pending: Vec<LogRecord>,
        refreshes: usize,
        /// How long the n-th traversal takes (none: instant).
        delays: std::collections::VecDeque<Duration>,
        /// How long the n-th log fetch takes (none: instant).
        log_delays: std::collections::VecDeque<Duration>,
        /// Reads are cut off at the read timeout; otherwise they ignore it and
        /// answer late.
        cuts_reads_off: bool,
        read_timeout: Option<Duration>,
        /// The read timeout in force at each traversal and log fetch.
        screen_timeouts: Vec<Option<Duration>>,
        log_timeouts: Vec<Option<Duration>>,
        /// When each traversal started.
        read_at: Vec<std::time::Instant>,
        /// Every settle budget the executor set.
        budgets: Vec<Option<u64>>,
        log_fetch_fails: bool,
        /// Every tree claims another frame than its observation.
        unbound: bool,
        /// How many of the first traversals return a non-meaningful frame.
        blank_frames: usize,
    }

    impl Screens {
        fn wait(&self, delay: Duration) -> Result<(), BackendError> {
            match self
                .read_timeout
                .filter(|limit| self.cuts_reads_off && *limit < delay)
            {
                Some(limit) => {
                    std::thread::sleep(limit);
                    Err(BackendError::Timeout {
                        detail: "read cut off".into(),
                    })
                }
                None => {
                    std::thread::sleep(delay);
                    Ok(())
                }
            }
        }
    }

    impl Backend for Screens {
        fn id(&self) -> &'static str {
            "screens"
        }
        fn protocol_backend(&self) -> acos_protocol::Backend {
            acos_protocol::Backend::AcosNative
        }
        fn fidelity(&self) -> acos_protocol::Fidelity {
            acos_protocol::Fidelity::NativeRuntime
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                logs: true,
                ui_tree: true,
                ..Capabilities::default()
            }
        }
        fn manifest(&mut self, apk: &Path) -> Result<crate::backend::ManifestInfo, BackendError> {
            crate::manifest::load_manifest(apk)
        }
        fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
            self.refreshes += 1;
            self.read_at.push(std::time::Instant::now());
            self.screen_timeouts.push(self.read_timeout);
            let delay = self.delays.pop_front().unwrap_or_default();
            let (nodes, logged) = self
                .reads
                .pop_front()
                .unwrap_or((Ok(Vec::new()), Vec::new()));
            self.pending.extend(logged);
            self.wait(delay)?;
            let nodes = nodes.map_err(|()| BackendError::Timeout {
                detail: "no settle".into(),
            })?;
            let frame = acos_protocol::frame::FrameMeta::new(
                8,
                "2026-11-28T00:00:00.000Z",
                "t",
                10,
                10,
                420,
                "h",
                self.refreshes > self.blank_frames,
            );
            let mut tree =
                acos_protocol::ui::UiTree::new(frame.clone(), "dev.acos.fixtures.rnhello", nodes);
            if self.unbound {
                tree.frame.frame_seq = 9;
            }
            Ok(SessionObservation {
                session_id: "s_screens".into(),
                package: "dev.acos.fixtures.rnhello".into(),
                frame,
                tree,
                screenshot_png: None,
                crashed: None,
                input: None,
                settle: None,
            })
        }
        fn set_settle_timeout(&mut self, timeout_ms: Option<u64>) {
            self.budgets.push(timeout_ms);
        }
        fn set_read_timeout(&mut self, timeout: Option<Duration>) {
            self.read_timeout = timeout;
        }
        fn logs_since(&mut self, _since: u64) -> Result<Vec<LogRecord>, BackendError> {
            self.log_timeouts.push(self.read_timeout);
            let delay = self.log_delays.pop_front().unwrap_or_default();
            self.wait(delay)?;
            if self.log_fetch_fails {
                return Err(BackendError::Timeout {
                    detail: "logd is gone".into(),
                });
            }
            Ok(std::mem::take(&mut self.pending))
        }
    }

    fn redbox() -> Vec<acos_protocol::ui::UiNode> {
        let mut title = acos_protocol::ui::UiNode::new(
            "t",
            "android.widget.TextView",
            acos_protocol::ui::Bounds::new(0, 0, 10, 10),
        )
        .with_text("TypeError: still up");
        title.resource_id = "app:id/catalyst_redbox_title".into();
        vec![title]
    }

    fn observed(
        backend: &mut Screens,
        wait: JsWait<'_>,
    ) -> (Option<JsEvidence>, Option<BackendError>) {
        let mut failure = None;
        let observation = observe_js_error(
            backend,
            true,
            wait,
            &mut Vec::new(),
            &mut 0,
            &mut failure,
            &mut RnSymbolication::default(),
        );
        (observation, failure)
    }

    fn judged(
        assertion: &acos_protocol::scenario::JsErrorAssertion,
        backend: &mut Screens,
    ) -> StepExec {
        let (observation, failure) = observed(backend, wait_for(1, None, assertion));
        assert!(failure.is_none(), "{failure:?}");
        js_error_step("screens", assertion, observation)
    }

    /// `none: true`: the read that ends the wait is the one judged.
    #[test]
    fn none_waits_for_a_clear_screen_and_judges_that_read() {
        let timed = assertion(serde_json::json!({"none": true, "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.extend([
            (Ok(redbox()), vec![]),
            (Ok(redbox()), vec![]),
            (Ok(vec![]), vec![]),
        ]);
        // a dialog that would appear on any later read must not be consulted
        backend.reads.push_back((Ok(redbox()), vec![]));
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 3);
        assert!(step.observation.unwrap().tree.nodes.is_empty());

        // a clear screen and an empty log pass on the first read
        let mut backend = Screens::default();
        assert_eq!(judged(&timed, &mut backend).status, Status::Pass);
        assert_eq!(backend.refreshes, 1);

        // still up at the deadline: a fail, from the last read
        let short = assertion(serde_json::json!({"none": true, "timeout_ms": 40}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend((0..100).map(|_| (Ok(redbox()), vec![])));
        let step = judged(&short, &mut backend);
        assert_eq!(step.status, Status::Fail);
        assert_eq!(backend.refreshes, 100 - backend.reads.len());
    }

    #[test]
    fn none_never_passes_on_a_screen_it_could_not_read() {
        for timeout in [None, Some(30)] {
            let none = assertion(serde_json::json!({"none": true, "timeout_ms": timeout}));
            let mut backend = Screens::default();
            backend.reads.extend((0..100).map(|_| (Err(()), vec![])));
            let step = judged(&none, &mut backend);
            assert_eq!(
                step.status,
                Status::Timeout,
                "{timeout:?}: {:?}",
                step.error
            );
        }
        // the log alone still proves an error that is asked for
        let named = assertion(serde_json::json!({"name": "TypeError"}));
        let mut backend = Screens::default();
        backend.reads.push_back((Err(()), vec![thrown(1, 2)]));
        assert_eq!(judged(&named, &mut backend).status, Status::Pass);
    }

    /// A blank frame is not a clear screen, however clean the log is.
    #[test]
    fn none_never_passes_on_a_non_meaningful_frame() {
        for timeout in [None, Some(40)] {
            let none = assertion(serde_json::json!({"none": true, "timeout_ms": timeout}));
            let mut backend = Screens {
                blank_frames: usize::MAX,
                ..Screens::default()
            };
            let step = judged(&none, &mut backend);
            assert_ne!(step.status, Status::Pass, "{timeout:?}");
            let error = step.error.expect("structured");
            assert_eq!(
                error.code,
                ErrorCode::NoFreshFrame,
                "{timeout:?}: {error:?}"
            );
            assert!(step.observation.is_none() && step.assertions.is_empty());
            assert_eq!(
                backend.refreshes > 1,
                timeout.is_some(),
                "a timed step reads again"
            );
        }

        // a timed wait goes on until a meaningful frame shows the clear screen
        let timed = assertion(serde_json::json!({"none": true, "timeout_ms": 2000}));
        let mut backend = Screens {
            blank_frames: 2,
            ..Screens::default()
        };
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 3);
        assert!(step.observation.unwrap().frame.meaningful);

        // a blank frame read in time stands when the next read ends late
        let short = assertion(serde_json::json!({"none": true, "timeout_ms": 150}));
        let mut backend = Screens {
            blank_frames: 1,
            ..Screens::default()
        };
        backend
            .delays
            .extend([Duration::ZERO, Duration::from_millis(400)]);
        let step = judged(&short, &mut backend);
        assert_eq!(
            step.error.expect("structured").code,
            ErrorCode::NoFreshFrame
        );
        assert_eq!(backend.refreshes, 2);
    }

    /// The log's own evidence is judged as ever beside a blank frame, whose tree
    /// proves nothing.
    #[test]
    fn a_non_meaningful_frame_leaves_the_log_evidence_alone() {
        let blank = || Screens {
            blank_frames: usize::MAX,
            ..Screens::default()
        };
        let named = assertion(serde_json::json!({"name": "TypeError"}));
        let mut backend = blank();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        assert_eq!(judged(&named, &mut backend).status, Status::Pass);

        let none = assertion(serde_json::json!({"none": true}));
        let mut backend = blank();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        let step = judged(&none, &mut backend);
        assert_eq!(step.status, Status::Fail, "{:?}", step.error);
        assert!(step.error.unwrap().message.contains("still reported"));

        // an error only the blank frame's tree names satisfies nothing
        let shown = assertion(serde_json::json!({"message": "still up"}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(redbox()), vec![]));
        assert_eq!(judged(&shown, &mut backend).status, Status::Pass);
        let mut backend = blank();
        backend.reads.push_back((Ok(redbox()), vec![]));
        assert_eq!(judged(&shown, &mut backend).status, Status::Fail);
    }

    /// A line written while the last screen was read is part of the verdict.
    #[test]
    fn logs_written_during_the_screen_read_are_judged() {
        for timeout in [None, Some(40)] {
            let none = assertion(serde_json::json!({"none": true, "timeout_ms": timeout}));
            let mut backend = Screens::default();
            backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
            let step = judged(&none, &mut backend);
            assert_eq!(step.status, Status::Fail, "{timeout:?}");
            assert!(step.error.unwrap().message.contains("still reported"));
        }
        // and a log that cannot be fetched afterwards is not "no error"
        let none = assertion(serde_json::json!({"none": true}));
        let mut backend = Screens {
            log_fetch_fails: true,
            ..Screens::default()
        };
        let (observation, failure) = observed(&mut backend, wait_for(1, None, &none));
        assert!(observation.is_none());
        assert!(
            matches!(failure, Some(BackendError::Timeout { .. })),
            "{failure:?}"
        );
    }

    #[test]
    fn an_unbound_observation_is_never_evidence() {
        for yaml in [
            serde_json::json!({"none": true}),
            serde_json::json!({"name": "TypeError"}),
        ] {
            let asserted = assertion(yaml);
            let mut backend = Screens {
                unbound: true,
                ..Screens::default()
            };
            backend.reads.push_back((Ok(redbox()), vec![]));
            let step = judged(&asserted, &mut backend);
            assert_eq!(step.error.expect("refused").code, ErrorCode::Internal);
            assert!(step.observation.is_none() && step.assertions.is_empty());
        }
    }

    /// A bundle failure logged while an older JS error was being read off the
    /// screen stays the latest event until a later screen read says otherwise.
    #[test]
    fn a_stale_screen_never_hides_a_newer_bundle_failure() {
        let failed = || LogRecord {
            seq: 1,
            timestamp_ms: 1,
            level: acos_protocol::LogLevel::Error,
            tag: "ReactNative".into(),
            message: "Unable to load script. Make sure Metro is running".into(),
        };
        // one read: the order is unknown, so neither side passes or blocks
        for asserted in [
            serde_json::json!({"name": "TypeError"}),
            serde_json::json!({"bundle_unreachable": true}),
            serde_json::json!({"none": true}),
        ] {
            let mut backend = Screens::default();
            backend.reads.push_back((Ok(redbox()), vec![failed()]));
            assert_order_unknown(
                judged(&assertion(asserted.clone()), &mut backend),
                &asserted,
            );
        }

        // a timed wait reads the screen again: the failure is still the latest
        let timed = assertion(serde_json::json!({"bundle_unreachable": true, "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(redbox()), vec![failed()]));
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2, "not settled on the unordered read");

        // or the later screen still shows JavaScript: it ran after the failure
        let timed = assertion(serde_json::json!({"name": "TypeError", "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend([(Ok(redbox()), vec![failed()]), (Ok(redbox()), vec![])]);
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2);
    }

    fn assert_order_unknown(step: StepExec, case: &serde_json::Value) {
        assert_eq!(step.status, Status::Fail, "{case}: {:?}", step.error);
        let error = step.error.expect("structured");
        assert_eq!(error.code, ErrorCode::AssertionFailed, "{case}");
        assert!(
            error.message.contains("order unknown"),
            "{case}: {}",
            error.message
        );
        assert!(!step.assertions[0].passed, "{case}");
    }

    fn loader_redbox() -> Vec<acos_protocol::ui::UiNode> {
        let mut nodes = redbox();
        nodes[0].text = "Unable to load script. Make sure Metro is running".into();
        nodes
    }

    /// The app may have recovered and then thrown between the screen read and the
    /// log fetch: a loader redbox does not outrank that line, nor the reverse.
    #[test]
    fn a_loader_redbox_and_a_newer_logged_error_prove_neither() {
        for asserted in [
            serde_json::json!({"bundle_unreachable": true}),
            serde_json::json!({"name": "TypeError"}),
            serde_json::json!({"none": true}),
        ] {
            let mut backend = Screens::default();
            backend
                .reads
                .push_back((Ok(loader_redbox()), vec![thrown(1, 2)]));
            assert_order_unknown(
                judged(&assertion(asserted.clone()), &mut backend),
                &asserted,
            );
            assert_eq!(backend.refreshes, 1);
        }

        // still unordered at the deadline (a new line during every read)
        for mut asserted in [
            serde_json::json!({"bundle_unreachable": true}),
            serde_json::json!({"name": "TypeError"}),
        ] {
            asserted["timeout_ms"] = 60.into();
            let mut backend = Screens::default();
            backend
                .reads
                .extend((1..100).map(|seq| (Ok(loader_redbox()), vec![thrown(seq, 2)])));
            assert_order_unknown(
                judged(&assertion(asserted.clone()), &mut backend),
                &asserted,
            );
            assert!(backend.refreshes > 1, "a timed step reads again");
        }

        // a second read orders them: the redbox is still up after that line
        let timed = assertion(serde_json::json!({"bundle_unreachable": true, "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.extend([
            (Ok(loader_redbox()), vec![thrown(1, 2)]),
            (Ok(loader_redbox()), vec![]),
        ]);
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2);
        // or the redbox is gone: the JavaScript line is the current state
        let timed = assertion(serde_json::json!({"name": "TypeError", "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.extend([
            (Ok(loader_redbox()), vec![thrown(1, 2)]),
            (Ok(vec![]), vec![]),
        ]);
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2);
    }

    /// A cached map read has no budget: a mapping that arrives after
    /// `timeout_ms` cannot pass the step.
    #[test]
    fn a_mapping_that_ends_after_the_deadline_never_passes() {
        const INDEX: &str = r#"{"r1":{"/index.map":"app.map"}}"#;
        const MAP: &str = r#"{"version":3,"sources":["App.js"],"names":[],"mappings":";AAMA"}"#;
        let dir = std::env::temp_dir().join(format!("acos-late-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.map"), MAP).unwrap();
        let index = dir.join("index.json");
        let judge = |timeout_ms: u64| {
            let mapped = assertion(
                serde_json::json!({"file": "App.js", "line": 7, "timeout_ms": timeout_ms}),
            );
            let mut symbolicator = crate::symbolicate::Symbolicator::new(None, Some(dir.clone()));
            symbolicator.bundle_path = "/index.bundle".into();
            let wait = JsWait {
                assertion: &mapped,
                scope_start: 0,
                symbolicator,
                current_revision: Some("r1".into()),
                entry: JsEntry::starting_now(mapped.timeout_ms),
            };
            let mut symbols = RnSymbolication::default();
            symbols.note_revision(0, Some("r1"));
            let evidence = observe_js_error(
                &mut Screens::default(),
                false,
                wait,
                &mut vec![thrown(1, 2)],
                &mut 1,
                &mut None,
                &mut symbols,
            );
            js_error_step("screens", &mapped, evidence)
        };
        // in time, the cached map satisfies the assertion
        std::fs::write(&index, INDEX).unwrap();
        let step = judge(60_000);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);

        // the same read, answering late: a FIFO holds it until a writer comes
        std::fs::remove_file(&index).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&index)
            .status()
            .unwrap()
            .success());
        let writer = {
            let index = index.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                std::fs::write(index, INDEX).unwrap();
            })
        };
        let step = judge(100);
        writer.join().unwrap();
        assert_eq!(step.status, Status::Timeout, "{:?}", step.error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A screen read that ends after `timeout_ms` cannot turn into a pass: an
    /// earlier read stands, and a first read that is late times the step out.
    #[test]
    fn late_evidence_never_passes_the_step() {
        let none = assertion(serde_json::json!({"none": true, "timeout_ms": 150}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend([(Ok(redbox()), vec![]), (Ok(vec![]), vec![])]);
        backend
            .delays
            .extend([Duration::ZERO, Duration::from_millis(400)]);
        let step = judged(&none, &mut backend);
        assert_eq!(backend.refreshes, 2);
        assert_eq!(step.status, Status::Fail, "{:?}", step.error);
        assert!(step.error.unwrap().message.contains("still reported"));

        // the only read is late, and clear: not proof within the deadline
        let none = assertion(serde_json::json!({"none": true, "timeout_ms": 20}));
        let mut backend = Screens::default();
        backend.delays.push_back(Duration::from_millis(80));
        let step = judged(&none, &mut backend);
        assert_eq!(step.status, Status::Timeout, "{:?}", step.error);
        assert_eq!(backend.refreshes, 1);

        // the same for an error that a late read is the first to show
        let named = assertion(serde_json::json!({"name": "TypeError", "timeout_ms": 20}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        backend.delays.push_back(Duration::from_millis(80));
        assert_eq!(judged(&named, &mut backend).status, Status::Timeout);

        // without a deadline a slow single read is judged as ever
        let none = assertion(serde_json::json!({"none": true}));
        let mut backend = Screens::default();
        backend.delays.push_back(Duration::from_millis(40));
        assert_eq!(judged(&none, &mut backend).status, Status::Pass);
        assert!(backend.budgets.is_empty());
    }

    #[test]
    fn no_read_starts_after_the_deadline_and_reads_get_what_is_left() {
        let short = assertion(serde_json::json!({"none": true, "timeout_ms": 60}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend((0..100).map(|_| (Ok(redbox()), vec![])));
        let started = std::time::Instant::now();
        assert_eq!(judged(&short, &mut backend).status, Status::Fail);
        for at in &backend.read_at {
            // the deadline is set just after `started`
            assert!(
                at.duration_since(started) < Duration::from_millis(70),
                "{:?}",
                backend.read_at
            );
        }
        let (last, during) = backend.budgets.split_last().expect("budgets");
        assert_eq!(*last, None, "restored after the step");
        assert_eq!(during.len(), backend.refreshes);
        assert!(
            during
                .iter()
                .all(|budget| budget.is_some_and(|ms| (1..=60).contains(&ms))),
            "{during:?}"
        );

        // far from the deadline a read keeps the engine's own budget
        let long = assertion(serde_json::json!({"none": true, "timeout_ms": 60000}));
        let mut backend = Screens::default();
        assert_eq!(judged(&long, &mut backend).status, Status::Pass);
        assert_eq!(backend.budgets, vec![None, None]);
    }

    /// A slow screen read or log fetch never passes the step, is not followed
    /// by another read, and a backend that can cut it off holds the step no
    /// longer than `timeout_ms`.
    #[test]
    fn slow_reads_are_bounded_by_the_step_deadline() {
        const SLOW: Duration = Duration::from_secs(5);
        let run = |assert: serde_json::Value, backend: &mut Screens| {
            let assert = assertion(assert);
            let started = std::time::Instant::now();
            let (observation, failure) = observed(backend, wait_for(1, None, &assert));
            let elapsed = started.elapsed();
            assert!(failure.is_none(), "{failure:?}");
            assert_eq!(backend.read_timeout, None, "restored after the step");
            (js_error_step("screens", &assert, observation), elapsed)
        };
        let none = serde_json::json!({"none": true, "timeout_ms": 100});
        let named = serde_json::json!({"name": "TypeError", "timeout_ms": 100});
        for asserted in [&none, &named] {
            for slow_screen in [true, false] {
                for cuts_reads_off in [true, false] {
                    let delay = if cuts_reads_off {
                        SLOW
                    } else {
                        Duration::from_millis(250)
                    };
                    let mut backend = Screens {
                        cuts_reads_off,
                        ..Screens::default()
                    };
                    // late evidence that would satisfy the assertion
                    if asserted == &named {
                        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
                    }
                    if slow_screen {
                        backend.delays.push_back(delay);
                    } else {
                        backend.log_delays.push_back(delay);
                    }
                    let (step, elapsed) = run(asserted.clone(), &mut backend);
                    let case = format!("{asserted} screen={slow_screen} cut={cuts_reads_off}");
                    assert_eq!(step.status, Status::Timeout, "{case}: {:?}", step.error);
                    assert_eq!(backend.refreshes, 1, "{case}");
                    // no log fetch starts once the screen read used the budget
                    assert_eq!(
                        backend.log_timeouts.len(),
                        usize::from(!slow_screen),
                        "{case}"
                    );
                    for limit in backend.screen_timeouts.iter().chain(&backend.log_timeouts) {
                        assert!(
                            limit.is_some_and(|limit| limit <= Duration::from_millis(100)),
                            "{case}: {limit:?}"
                        );
                    }
                    if cuts_reads_off {
                        assert!(elapsed < Duration::from_secs(1), "{case}: {elapsed:?}");
                    }
                }
            }
        }

        // after a read completed in time, a cut-off one leaves that verdict
        for slow_screen in [true, false] {
            let mut backend = Screens {
                cuts_reads_off: true,
                ..Screens::default()
            };
            backend
                .reads
                .extend([(Ok(redbox()), vec![]), (Ok(vec![]), vec![])]);
            let delays = [Duration::ZERO, SLOW];
            if slow_screen {
                backend.delays.extend(delays);
            } else {
                backend.log_delays.extend(delays);
            }
            let (step, elapsed) = run(none.clone(), &mut backend);
            assert_eq!(step.status, Status::Fail, "{slow_screen}: {:?}", step.error);
            assert!(step.error.unwrap().message.contains("still reported"));
            assert_eq!(backend.refreshes, 2);
            assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        }

        // an error `none: true` did see stays a failure with the log unread
        let mut backend = Screens {
            cuts_reads_off: true,
            ..Screens::default()
        };
        backend.reads.push_back((Ok(redbox()), vec![]));
        backend.log_delays.push_back(SLOW);
        let (step, _) = run(none, &mut backend);
        assert_eq!(step.status, Status::Fail, "{:?}", step.error);

        // no deadline: no read timeout is imposed
        let mut backend = Screens::default();
        let (step, _) = run(serde_json::json!({"none": true}), &mut backend);
        assert_eq!(step.status, Status::Pass);
        assert_eq!(
            (backend.screen_timeouts, backend.log_timeouts),
            (vec![None], vec![None])
        );
    }

    #[test]
    fn saved_screen_evidence_fills_the_final_read_without_replacing_it() {
        let logged = crate::rn_errors::parse_logs(&[thrown(1, 2)])
            .js_error
            .unwrap();
        let mut stackless = logged.clone();
        stackless.frames.clear();
        stackless.kind = "fatal".into();
        stackless.component_stack = Some("in App".into());

        // frames the final parse recovered stay; the dialog's kind survives
        let mut current = Some(logged.clone());
        merge_saved_screen(&mut current, stackless.clone());
        let merged = current.unwrap();
        assert_eq!(merged.frames, logged.frames);
        assert_eq!(merged.kind, "fatal");
        assert_eq!(merged.component_stack.as_deref(), Some("in App"));

        // frames only the screen had are kept
        let mut current = Some(stackless.clone());
        current.as_mut().unwrap().kind = "soft".into();
        merge_saved_screen(&mut current, logged.clone());
        assert_eq!(current.unwrap().frames, logged.frames);

        // nothing from the log: the screen's error is the error
        let mut current = None;
        merge_saved_screen(&mut current, stackless.clone());
        assert_eq!(current, Some(stackless));
    }

    /// A second step that only the screen informs cannot erase what an earlier
    /// one learned about the logged error.
    #[test]
    fn screen_only_evidence_never_replaces_the_logged_errors() {
        let error = |line| {
            crate::rn_errors::parse_logs(&[thrown(1, line)])
                .js_error
                .unwrap()
        };
        let mut symbols = RnSymbolication::default();
        symbols.keep_screen(Some(10), 0, error(1));
        symbols.keep_screen(None, 0, error(2));
        assert_eq!(symbols.take_screen(Some(10)), Some(error(1)));
        symbols.keep_screen(Some(10), 0, error(1));
        assert_eq!(symbols.take_screen(Some(11)), None, "another occurrence");
        assert_eq!(symbols.take_screen(None), Some(error(2)));
    }

    /// One deadline: a Metro that never answers cannot hold the step past
    /// `timeout_ms`, and nothing asks it again after expiry.
    #[test]
    fn a_stalled_metro_is_bounded_by_the_step_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(Mutex::new(0));
        let count = Arc::clone(&connections);
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                *count.lock().unwrap() += 1;
                held.push(stream); // never answers
            }
        });
        let timed = assertion(serde_json::json!({"file": "App.js", "timeout_ms": 250}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        let started = std::time::Instant::now();
        let (observation, _) = observed(&mut backend, wait_for(port, None, &timed));
        let step = js_error_step("screens", &timed, observation);
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(step.status, Status::Fail);
        assert!(step.error.unwrap().message.contains("not symbolicated"));
        // one `/symbolicate` and, the budget then being spent, no map download
        assert_eq!(*connections.lock().unwrap(), 1);
    }

    /// After `stop` another process may hold the port: it is never asked again,
    /// and the stopped revision's remembered answer still serves.
    #[test]
    fn a_stopped_dev_server_port_is_not_queried() {
        let (port, requests) = mock_metro();
        let scratch = std::env::temp_dir().join(format!("acos-stopped-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let mut host = crate::dev_server::DevServerHost::default();
        host.fake_running(port, &scratch.join("copy"));
        let mut symbols = RnSymbolication::default();
        symbols.note_revision(0, host.bundle_revision());
        let revision = host.bundle_revision().map(str::to_string);
        let ask =
            |symbols: &mut RnSymbolication, host: &crate::dev_server::DevServerHost, seq: u64| {
                let mut error = crate::rn_errors::parse_logs(&[thrown(seq, 2)])
                    .js_error
                    .unwrap();
                symbols.symbolicate(
                    run_symbolicator(host, &scratch),
                    Some((0, seq)),
                    host.bundle_revision(),
                    &mut error,
                    Duration::ZERO,
                );
                error
            };
        assert!(ask(&mut symbols, &host, 1).symbolicated);
        let asked = *requests.lock().unwrap();
        host.stop().unwrap();
        assert_eq!(host.bundle_revision().map(str::to_string), revision);
        assert_eq!(run_symbolicator(&host, &scratch).port, None);
        assert!(
            ask(&mut symbols, &host, 1).symbolicated,
            "the memo of that revision"
        );
        let unseen = ask(&mut symbols, &host, 7);
        assert!(!unseen.symbolicated);
        assert!(unseen
            .symbolication_reason
            .unwrap()
            .contains("the dev server was stopped"));
        assert_eq!(*requests.lock().unwrap(), asked);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_wait_continues_past_an_error_that_maps_to_another_file() {
        let assertion: acos_protocol::scenario::JsErrorAssertion =
            serde_json::from_value(serde_json::json!({"name": "TypeError", "file": "App.js"}))
                .unwrap();
        let (port, requests) = mock_metro();
        let mut symbols = RnSymbolication::default();
        let mut logs = vec![thrown(1, 1)];
        for _ in 0..3 {
            assert!(!polled(port, &assertion, &logs, &mut symbols));
        }
        assert_eq!(*requests.lock().unwrap(), 1, "one request per occurrence");
        logs.push(thrown(2, 2));
        assert!(polled(port, &assertion, &logs, &mut symbols));
        assert_eq!(*requests.lock().unwrap(), 2);

        // `symbolicated: false` does not end on a raw view of a mappable error
        let raw: acos_protocol::scenario::JsErrorAssertion =
            serde_json::from_value(serde_json::json!({"symbolicated": false})).unwrap();
        assert!(!polled(port, &raw, &logs, &mut symbols));
    }

    #[test]
    fn an_error_is_mapped_against_the_revision_it_was_logged_under() {
        let mut symbols = RnSymbolication::default();
        assert_eq!(symbols.revision_of(Some(0)), None);
        symbols.note_revision(0, Some("a"));
        assert_eq!(
            symbols.revision_of(None),
            Some("a"),
            "one revision: the screen's too"
        );
        symbols.note_revision(0, Some("a"));
        symbols.note_revision(3, Some("b"));
        assert_eq!(symbols.revision_of(Some(2)), Some("a"));
        assert_eq!(symbols.revision_of(Some(3)), Some("b"));
        assert_eq!(symbols.revision_of(None), None, "two revisions: unknown");

        // an error older than the served bundle is never sent to Metro
        let (port, requests) = mock_metro();
        let mut error = crate::rn_errors::parse_logs(&[thrown(1, 2)])
            .js_error
            .unwrap();
        let symbolicator = crate::symbolicate::Symbolicator::new(Some(port), None);
        symbols.symbolicate(
            symbolicator.clone(),
            Some((1, 1)),
            Some("b"),
            &mut error,
            Duration::ZERO,
        );
        assert!(!error.symbolicated);
        assert!(error
            .symbolication_reason
            .as_deref()
            .unwrap()
            .contains("the bundle changed"));
        assert_eq!(*requests.lock().unwrap(), 0);
        // mapped while its revision was served, it keeps that answer afterwards
        symbols.symbolicate(
            symbolicator.clone(),
            Some((4, 9)),
            Some("b"),
            &mut error,
            Duration::ZERO,
        );
        assert!(error.symbolicated);
        let mut again = crate::rn_errors::parse_logs(&[thrown(9, 2)])
            .js_error
            .unwrap();
        symbols.symbolicate(
            symbolicator,
            Some((4, 9)),
            Some("c"),
            &mut again,
            Duration::ZERO,
        );
        assert_eq!(again.frames, error.frames);
        assert_eq!(*requests.lock().unwrap(), 1);
    }
}

#[cfg(test)]
mod record_step_tests {
    use super::*;
    use crate::backend::ManifestInfo;
    use acos_protocol::scenario::RecordAction;

    struct ReplyBackend(serde_json::Value);

    impl Backend for ReplyBackend {
        fn id(&self) -> &'static str {
            "record-test"
        }
        fn protocol_backend(&self) -> acos_protocol::Backend {
            acos_protocol::Backend::AcosNative
        }
        fn fidelity(&self) -> Fidelity {
            Fidelity::NativeRuntime
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
        fn manifest(&mut self, _apk: &Path) -> Result<ManifestInfo, BackendError> {
            Err(BackendError::unsupported("manifest", "not used"))
        }
        fn screen_record(
            &mut self,
            _request: serde_json::Value,
        ) -> Result<serde_json::Value, BackendError> {
            Ok(self.0.clone())
        }
    }

    fn stop_step(expect: Option<serde_json::Value>) -> RecordStep {
        RecordStep {
            action: RecordAction::Stop,
            max_fps: None,
            scale: None,
            format: None,
            max_duration_ms: None,
            max_frames: None,
            max_bytes: None,
            expect,
        }
    }

    fn reply(frames: u64, duration_ms: u64) -> serde_json::Value {
        serde_json::json!({
            "recording_id": "rec-test",
            "active": false,
            "stopped": true,
            "frames": frames,
            "duration_ms": duration_ms,
            "fps": 1.0,
            "variable_frame_rate": true,
            "stop_reason": "stopped"
        })
    }

    #[test]
    fn zero_frame_record_stop_never_passes_silently() {
        let mut backend = ReplyBackend(reply(0, 51));
        let exec = record_step(&mut backend, &stop_step(None));
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "zero_frames");
        assert_eq!(details["frames"], 0);
        assert!(!exec.assertions[0].passed);
        assert!(exec.assertions[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("frames=0"));
    }

    #[test]
    fn record_stop_min_frames_and_duration_are_lower_bounds() {
        let expect = serde_json::json!({
            "active": false,
            "variable_frame_rate": true,
            "min_frames": 4,
            "min_duration_ms": 1000
        });
        let mut backend = ReplyBackend(reply(3, 1200));
        let exec = record_step(&mut backend, &stop_step(Some(expect.clone())));
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        assert_eq!(error.details.as_ref().unwrap()["reason"], "min_frames");
        assert_eq!(error.details.as_ref().unwrap()["frames"], 3);
        assert_eq!(error.details.as_ref().unwrap()["min_frames"], 4);

        let mut backend = ReplyBackend(reply(4, 999));
        let exec = record_step(&mut backend, &stop_step(Some(expect.clone())));
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.as_ref().expect("structured error");
        assert_eq!(error.details.as_ref().unwrap()["reason"], "min_duration_ms");

        let mut backend = ReplyBackend(reply(4, 1000));
        let exec = record_step(&mut backend, &stop_step(Some(expect)));
        assert_eq!(exec.status, Status::Pass, "{:?}", exec.error);
        assert!(exec.assertions[0].passed);
        assert!(exec.assertions[0]
            .message
            .as_deref()
            .unwrap_or("")
            .contains("frames=4 duration_ms=1000"));
    }
}
