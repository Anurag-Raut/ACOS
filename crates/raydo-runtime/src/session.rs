//! **In-process agent session: one worker thread owns the [`Runtime`] behind a
//! channel command loop.**
//!
//! This is the stateful half of the agent API (`raydo launch`/`observe`/`tap`/…).
//! It exists because [`Runtime`] owns an `Rc<RefCell<ServiceHost>>` and a `Vm`
//! that are not `Send`: no `&mut Runtime` may cross a thread. Mirrors
//! [`crate::session_pool`]'s worker design — the caller holds a `Sender<Cmd>`,
//! every command carries its own reply channel, and the worker creates the
//! `Runtime` **on its own thread**.
//!
//! # Honesty
//!
//! Nothing here fabricates an application state. Until the framework actually
//! reaches a lifecycle callback or publishes a completed frame, the matching
//! stage is reported as `blocked`/`not_reached`, `observe` returns a
//! `not_ready` `unsupported` error (never a blank image or an empty tree), and
//! input that has no window returns the dispatcher's structured
//! `NoWindowAtPoint`/`NoFocusedWindow` error.
//!
//! # Scope
//!
//! One session per process is the supported configuration for now: the Binder
//! transport and the surface backend are process-global seams (installed by
//! [`Runtime::with_host`] / [`install_frame_handoff`]). A second concurrent
//! `launch` in the same process would replace them, so the MCP server exposes a
//! single named session. This is the same constraint `docs/AGENT_API.md` §6
//! records as `shared-task` isolation.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use raydo_apk::Apk;
use raydo_vm::limits::HostGuard;
use raydo_vm::natives::os_log::{self, LogRecord};
use raydo_vm::vm::{CoreLib, VmOptions};

use crate::frame_handoff::{install_frame_handoff, FrameStore};
use crate::input_java;
use crate::wms_java::with_wms;
use crate::lifecycle::LifecycleReport;
use crate::view_tree::{ViewNode, ViewTree};
use crate::Runtime;

/// The launch stage ladder, in execution order.
///
/// `apk_parsed` is static; every later stage is only `ok` when the real
/// framework actually got there.
pub const STAGES: &[&str] = &[
    "apk_parsed",
    "process_booted",
    "bind_application",
    "application_on_create",
    "client_transaction",
    "activity_on_create",
    "on_resume",
    "first_frame",
];

/// Per-stage outcome on the launch ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StageStatus {
    /// The stage completed.
    Ok,
    /// This is the first stage that could not complete.
    Blocked,
    /// An earlier stage blocked, so this one never ran.
    NotReached,
}

/// The structured blocker attached to a blocked stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageBlocker {
    /// Raydo error code string (maps through `ErrorCode::from_str_opt`).
    pub code: String,
    /// Human-readable detail (may include the exception stack top / native tail).
    pub message: String,
    /// Machine-readable details (`reason`, `stage`, `classes`, ...).
    pub details: Vec<(String, String)>,
}

/// One rung of the launch ladder.
#[derive(Debug, Clone)]
pub struct StageEntry {
    /// Stable stage name.
    pub name: &'static str,
    /// Outcome.
    pub status: StageStatus,
    /// The blocker, on the first blocked stage.
    pub blocker: Option<StageBlocker>,
}

/// The `launch` result: the ladder plus resource accounting.
#[derive(Debug, Clone)]
pub struct LaunchReport {
    /// Every stage, in order.
    pub stages: Vec<StageEntry>,
    /// The first blocked stage's blocker, if any.
    pub root_blocker: Option<StageBlocker>,
    /// The last stage that completed.
    pub reached_stage: &'static str,
    /// Package name, when the APK manifest parsed.
    pub package: Option<String>,
    /// Launcher activity, when known.
    pub activity: Option<String>,
    /// Classes loaded when the run stopped.
    pub classes_loaded: usize,
    /// Guest log messages observed during the run (`onCreate`, `onResume`, ...).
    pub events: Vec<String>,
    /// Wall clock for the launch.
    pub wall_ms: u64,
    /// Peak host RSS after the run (process-wide, `/proc/self/status`).
    pub peak_rss_bytes: u64,
}

/// Frame metadata returned by `observe`.
#[derive(Debug, Clone)]
pub struct FrameInfo {
    /// Compositor frame sequence.
    pub frame_id: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Stable content hash (hex).
    pub content_hash: String,
    /// Action/request id that caused the frame.
    pub cause_id: i64,
    /// Premultiplied RGBA8888 pixels.
    pub pixels: Vec<u8>,
}

/// The `observe` result.
#[derive(Debug, Clone)]
pub struct ObserveReport {
    /// The latest completed frame, if one exists.
    pub frame: Option<FrameInfo>,
    /// Number of frames published so far.
    pub published_frames: u64,
    /// Where the run had reached when observe was called.
    pub stage_reached: &'static str,
    /// Output path + byte count when a PNG was written.
    pub screenshot: Option<(PathBuf, u64)>,
}

/// The `action` result for tap/key/swipe.
#[derive(Debug, Clone)]
pub struct InputReport {
    /// Action kind (`tap`, `key`, `swipe`).
    pub kind: String,
    /// Whether the dispatcher accepted and routed the event.
    pub accepted: bool,
    /// Acknowledgement sequence numbers.
    pub ack_seqs: Vec<u32>,
    /// For `text`, which path edited the field (`input-connection` or
    /// `key-events`); `None` for every other action.
    pub path: Option<String>,
    /// Whether the live framework state visibly changed after the action ran
    /// (the view tree's text/visibility summary differs from before). `false`
    /// is honest: the event was accepted but nothing was observed to change.
    pub state_changed: bool,
    /// REL3E: the app window's own `finishInputEvent(handled)` answer for every
    /// event of the gesture. `Some(false)` proves the window consumed nothing,
    /// `Some(true)` proves it consumed all of it, `None` means the guest did not
    /// ack every dispatched event, so the answer is unknown and is reported as
    /// such instead of guessed.
    pub handled: Option<bool>,
}

/// One guest log line.
#[derive(Debug, Clone)]
pub struct LogLine {
    /// Priority (`2`..=`7`).
    pub priority: i32,
    /// Log tag.
    pub tag: String,
    /// Message.
    pub message: String,
    /// `logcat -v threadtime` rendering.
    pub line: String,
}

/// Parse a logcat priority filter: a level letter (`V`,`D`,`I`,`W`,`E`,`F`) or
/// a numeric priority (`2`..=`7`). Unknown tokens return `None`.
pub fn parse_log_priority(value: &str) -> Option<i32> {
    match value.trim().to_ascii_uppercase().as_str() {
        "V" | "VERBOSE" => Some(2),
        "D" | "DEBUG" => Some(3),
        "I" | "INFO" => Some(4),
        "W" | "WARN" | "WARNING" => Some(5),
        "E" | "ERROR" => Some(6),
        "F" | "ASSERT" | "WTF" => Some(7),
        other => other.parse::<i32>().ok().filter(|p| (2..=7).contains(p)),
    }
}

/// One log record after tag/priority filtering, with runs of identical
/// `(priority, tag, message)` records collapsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogViewRecord {
    /// Priority (`2`..=`7`).
    pub priority: i32,
    /// Log tag.
    pub tag: String,
    /// Message.
    pub message: String,
    /// `logcat -v threadtime` rendering.
    pub line: String,
    /// How many consecutive identical records this one stands for (`1` = no
    /// repetition). A framework stack trace logged six times collapses to one
    /// record with `repeat_count = 6`.
    pub repeat_count: usize,
}

/// Filter `lines` by tag substring (case-insensitive) and minimum priority, and
/// collapse consecutive identical records.
///
/// Filters are applied first, so a repetition count only covers records that
/// survived the filter. The returned order matches the buffer order.
pub fn summarize_logs(
    lines: &[LogLine],
    tag: Option<&str>,
    min_priority: Option<i32>,
) -> Vec<LogViewRecord> {
    let tag = tag.map(str::to_ascii_lowercase);
    let mut out: Vec<LogViewRecord> = Vec::new();
    for line in lines {
        if let Some(min) = min_priority {
            if line.priority < min {
                continue;
            }
        }
        if let Some(tag) = &tag {
            if !line.tag.to_ascii_lowercase().contains(tag.as_str()) {
                continue;
            }
        }
        if let Some(last) = out.last_mut() {
            if last.priority == line.priority
                && last.tag == line.tag
                && last.message == line.message
            {
                last.repeat_count += 1;
                continue;
            }
        }
        out.push(LogViewRecord {
            priority: line.priority,
            tag: line.tag.clone(),
            message: line.message.clone(),
            line: line.line.clone(),
            repeat_count: 1,
        });
    }
    out
}

/// Session status snapshot.
#[derive(Debug, Clone)]
pub struct SessionState {
    /// Whether `launch` has run.
    pub launched: bool,
    /// Package, once launched.
    pub package: Option<String>,
    /// The APK path, once launched.
    pub apk: Option<String>,
    /// The last stage reached.
    pub stage_reached: &'static str,
    /// Frames published.
    pub published_frames: u64,
}

/// A structured session failure carrying an Raydo error-code string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionError {
    /// Raydo error code (for example `UNSUPPORTED_BACKEND`, `ELEMENT_NOT_FOUND`).
    pub code: &'static str,
    /// Human-readable detail.
    pub message: String,
    /// Machine-readable details.
    pub details: Vec<(String, String)>,
}

/// Situation-specific hint for a session error, overriding the code's generic
/// [`raydo_protocol::ErrorCode::hint`].
///
/// The generic hints are written for a backend-selection problem (`Choose a
/// backend...`); an agent that hits a `not_ready` tree/frame or taps before the
/// app has a window needs a different next action. Kept here (rather than in
/// each front-end) so the CLI and MCP server answer identically.
#[must_use]
pub fn session_error_hint(code: &str, details: &[(String, String)]) -> Option<&'static str> {
    let get = |key: &str| {
        details
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    };
    match code {
        "UNSUPPORTED_BACKEND" => match get("capability") {
            Some("ui.tree") => Some(
                "The app has not added a window yet, so there is no View hierarchy to walk. \
                 Run `raydo launch` and read its ladder: a tree only exists after \
                 `activity_on_create` completes. Do not treat this as a pass.",
            ),
            Some("ui.frame") => Some(
                "No frame has been published yet. Run `raydo launch` and read its ladder: a frame \
                 only exists after the render/handoff path completes. Do not treat this as a pass.",
            ),
            Some("input.text") => Some(
                "Typed text edits the focused editor, so a field must have input focus first. \
                 Observe the tree, tap the text field (or otherwise focus it), then type. \
                 For characters the key-event fallback cannot map, the focused field must expose \
                 an InputConnection (a TextView/EditText does).",
            ),
            _ => None,
        },
        "ELEMENT_NOT_FOUND" => match get("kind") {
            Some("NoUiTree") => Some(
                "The session has no UI tree yet, so a text label cannot be resolved. Launch the \
                 app first (`raydo_launch` / `raydo launch`) and confirm the launch ladder, then \
                 `raydo_observe_tree` before tapping by text.",
            ),
            Some("NoWindowAtPoint") => Some(
                "No window covers that point because the app has not published a frame. Launch and \
                 observe first; then tap inside the observed node bounds.",
            ),
            Some("NoFocusedWindow") => Some(
                "No window holds input focus yet. Launch and observe first; the app must add and \
                 focus a window before key input is delivered.",
            ),
            Some("NoFocusedEditor") => Some(
                "No view currently holds editor focus. Tap the text field first (the IME edits \
                 the focused view), then retry `raydo session text`.",
            ),
            _ => None,
        },
        _ => None,
    }
}

impl SessionError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        SessionError {
            code,
            message: message.into(),
            details: Vec::new(),
        }
    }

    fn with_details(mut self, details: Vec<(&str, String)>) -> Self {
        self.details = details
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        self
    }
}

/// Session options.
#[derive(Debug, Clone, Copy)]
pub struct SessionOptions {
    /// Host RSS ceiling sampled by the VM watchdog (`0` = disabled).
    pub rss_max_bytes: usize,
    /// Guest heap ceiling (`0` = the VM default).
    pub heap_max_bytes: usize,
    /// Wall-clock ceiling for `launch` (`0` = no VM-level watchdog).
    pub wall_secs: u64,
    /// Record native invocations (needed for the native tail on a blocker).
    pub trace_natives: bool,
    /// Run the APK's native code under confinement (`--native` / `RAYDO_NATIVE=1`).
    ///
    /// The confinement must already be active in this process (the launch gate
    /// enters it before the session worker starts); the JNI runtime's loader
    /// fails closed with `CONFINEMENT_UNAVAILABLE` otherwise.
    pub native: bool,
}

impl Default for SessionOptions {
    fn default() -> Self {
        SessionOptions {
            rss_max_bytes: 0,
            heap_max_bytes: 0,
            wall_secs: 120,
            trace_natives: true,
            native: false,
        }
    }
}

enum Cmd {
    Launch {
        apk: PathBuf,
        reply: Sender<Result<LaunchReport, SessionError>>,
    },
    Observe {
        screenshot: Option<PathBuf>,
        reply: Sender<Result<ObserveReport, SessionError>>,
    },
    Capture {
        screenshot: Option<PathBuf>,
        reply: Sender<Result<ObserveReport, SessionError>>,
    },
    ObserveTree {
        max_nodes: usize,
        reply: Sender<Result<ViewTree, SessionError>>,
    },
    Tap {
        x: f32,
        y: f32,
        reply: Sender<Result<InputReport, SessionError>>,
    },
    TapText {
        label: String,
        reply: Sender<Result<InputReport, SessionError>>,
    },
    TapId {
        id: String,
        reply: Sender<Result<InputReport, SessionError>>,
    },
    Key {
        code: i32,
        reply: Sender<Result<InputReport, SessionError>>,
    },
    Text {
        text: String,
        reply: Sender<Result<InputReport, SessionError>>,
    },
    Swipe {
        from: (f32, f32),
        to: (f32, f32),
        duration_nanos: i64,
        steps: usize,
        reply: Sender<Result<InputReport, SessionError>>,
    },
    Relaunch {
        orientation: i32,
        reply: Sender<Result<InputReport, SessionError>>,
    },
    Logs {
        reply: Sender<Result<Vec<LogLine>, SessionError>>,
    },
    Status {
        reply: Sender<Result<SessionState, SessionError>>,
    },
    Reset {
        reply: Sender<Result<SessionState, SessionError>>,
    },
    Close {
        reply: Sender<()>,
    },
}

struct WorkerState {
    limits: SessionOptions,
    runtime: Option<Runtime>,
    store: Arc<FrameStore>,
    launched: bool,
    package: Option<String>,
    activity: Option<String>,
    apk: Option<PathBuf>,
    stage_reached: &'static str,
    launch_events: Vec<String>,
}

impl WorkerState {
    fn new(limits: SessionOptions) -> WorkerState {
        let store = match install_frame_handoff() {
            Ok(store) => store,
            Err(e) => {
                eprintln!("raydo-session: frame handoff install failed: {e}");
                Arc::new(FrameStore::new())
            }
        };
        WorkerState {
            limits,
            runtime: None,
            store,
            launched: false,
            package: None,
            activity: None,
            apk: None,
            stage_reached: "none",
            launch_events: Vec::new(),
        }
    }

    fn status(&self) -> SessionState {
        SessionState {
            launched: self.launched,
            package: self.package.clone(),
            apk: self.apk.as_ref().map(|p| p.display().to_string()),
            stage_reached: self.stage_reached,
            published_frames: self.store.published_count(),
        }
    }

    fn reset(&mut self) {
        // Drop the VM/service state; the next launch reconstructs it. The
        // process-global VFS and log sink are shared, so `data_cleared` is
        // reported as false rather than pretending per-session isolation.
        self.runtime = None;
        self.launched = false;
        self.package = None;
        self.activity = None;
        self.apk = None;
        self.stage_reached = "none";
        self.launch_events.clear();
    }
}

/// A live agent session. Dropping it shuts the worker down.
pub struct AgentSession {
    tx: Sender<Cmd>,
    join: Option<JoinHandle<()>>,
    request_id: String,
}

impl std::fmt::Debug for AgentSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentSession")
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

impl AgentSession {
    /// Start the worker thread. The VM is created lazily on the first `launch`.
    pub fn start(limits: SessionOptions) -> AgentSession {
        let (tx, rx) = channel::<Cmd>();
        let join = thread::Builder::new()
            .name("raydo-agent-session".to_string())
            .spawn(move || worker_loop(rx, limits))
            .expect("spawn raydo agent session worker");
        AgentSession {
            tx,
            join: Some(join),
            request_id: "s_default".to_string(),
        }
    }

    /// The stable session id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.request_id
    }

    fn round_trip<T>(
        &self,
        make: impl FnOnce(Sender<Result<T, SessionError>>) -> Cmd,
    ) -> Result<T, SessionError> {
        let (reply_tx, reply_rx) = channel();
        self.tx
            .send(make(reply_tx))
            .map_err(|_| SessionError::new("SESSION_NOT_FOUND", "session worker is gone"))?;
        reply_rx
            .recv()
            .map_err(|_| SessionError::new("SESSION_NOT_FOUND", "session worker is gone"))?
    }

    /// Boot the app and return the launch stage ladder.
    pub fn launch(&self, apk: impl Into<PathBuf>) -> Result<LaunchReport, SessionError> {
        self.round_trip(|reply| Cmd::Launch {
            apk: apk.into(),
            reply,
        })
    }

    /// Read the latest completed frame. Returns `UNSUPPORTED_BACKEND` with a
    /// `not_ready` reason when no frame has been published; never a blank frame.
    pub fn observe(&self, screenshot: Option<PathBuf>) -> Result<ObserveReport, SessionError> {
        self.round_trip(|reply| Cmd::Observe { screenshot, reply })
    }

    /// Force a fresh completed frame and read it: drives the real
    /// `ThreadedRenderer.draw` (`render_frame_now`) and then observes, so the
    /// returned `frame_id` is strictly newer than the previous one. This is the
    /// `capture --fresh` contract; a static app would otherwise never publish a
    /// second frame and a stale frame could masquerade as evidence.
    pub fn capture(&self, screenshot: Option<PathBuf>) -> Result<ObserveReport, SessionError> {
        self.round_trip(|reply| Cmd::Capture { screenshot, reply })
    }

    /// Walk the live framework `View` hierarchy of the session's VM.
    ///
    /// Returns `UNSUPPORTED_BACKEND` with `details.reason = "not_ready"` when
    /// the app has not added a window, so an empty tree is never a pass.
    pub fn observe_tree(&self, max_nodes: usize) -> Result<ViewTree, SessionError> {
        self.round_trip(|reply| Cmd::ObserveTree { max_nodes, reply })
    }

    /// Tap at display coordinates.
    pub fn tap(&self, x: f32, y: f32) -> Result<InputReport, SessionError> {
        self.round_trip(|reply| Cmd::Tap { x, y, reply })
    }

    /// Tap a node found by text. Requires a UI tree, which this build does not
    /// extract yet, so it returns a structured error until tree extraction lands.
    pub fn tap_text(&self, label: impl Into<String>) -> Result<InputReport, SessionError> {
        self.round_trip(|reply| Cmd::TapText {
            label: label.into(),
            reply,
        })
    }

    /// Tap a node found by Android resource id (the same `resource_id` the
    /// `observe --tree` nodes expose). A bare local name (`button`) also matches
    /// `pkg:id/button`, mirroring [`raydo_protocol::Selector::by_id`].
    pub fn tap_id(&self, id: impl Into<String>) -> Result<InputReport, SessionError> {
        self.round_trip(|reply| Cmd::TapId {
            id: id.into(),
            reply,
        })
    }

    /// Press a key code (for example `4` = BACK, `66` = ENTER).
    pub fn key(&self, code: i32) -> Result<InputReport, SessionError> {
        self.round_trip(|reply| Cmd::Key { code, reply })
    }

    /// Type `text` into the focused editor.
    ///
    /// Uses the real framework `InputConnection.commitText` path when the
    /// focused view is editable, and the dispatcher's key-event fallback
    /// otherwise.
    pub fn text(&self, text: impl Into<String>) -> Result<InputReport, SessionError> {
        self.round_trip(|reply| Cmd::Text {
            text: text.into(),
            reply,
        })
    }

    /// Swipe between two points.
    pub fn swipe(
        &self,
        from: (f32, f32),
        to: (f32, f32),
        duration: Duration,
        steps: usize,
    ) -> Result<InputReport, SessionError> {
        self.round_trip(|reply| Cmd::Swipe {
            from,
            to,
            duration_nanos: duration.as_nanos().min(i64::MAX as u128) as i64,
            steps,
            reply,
        })
    }

    /// The current guest log buffer (does not drain it).
    /// Rotate the display and let the real framework recreate the activity
    /// (`ActivityThread.handleRelaunchActivity`), preserving saved state.
    pub fn relaunch(&self, orientation: i32) -> Result<InputReport, SessionError> {
        self.round_trip(|reply| Cmd::Relaunch { orientation, reply })
    }

    pub fn logs(&self) -> Result<Vec<LogLine>, SessionError> {
        self.round_trip(|reply| Cmd::Logs { reply })
    }

    /// Session status.
    pub fn status(&self) -> Result<SessionState, SessionError> {
        self.round_trip(|reply| Cmd::Status { reply })
    }

    /// Recreate the session's task state (the next `launch` boots a fresh VM).
    pub fn reset(&self) -> Result<SessionState, SessionError> {
        self.round_trip(|reply| Cmd::Reset { reply })
    }

    /// Shut the worker down and join it.
    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            let (reply_tx, reply_rx) = channel();
            let _ = self.tx.send(Cmd::Close { reply: reply_tx });
            let _ = reply_rx.recv_timeout(Duration::from_secs(30));
            let _ = join.join();
        }
    }
}

impl Drop for AgentSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(rx: Receiver<Cmd>, limits: SessionOptions) {
    let mut state = WorkerState::new(limits);
    while let Ok(cmd) = rx.recv() {
        match cmd {
            Cmd::Launch { apk, reply } => {
                let _ = reply.send(do_launch(&mut state, &apk));
            }
            Cmd::Observe { screenshot, reply } => {
                let _ = reply.send(do_observe(&state, screenshot.as_deref()));
            }
            Cmd::Capture { screenshot, reply } => {
                let _ = reply.send(do_capture(&mut state, screenshot.as_deref()));
            }
            Cmd::ObserveTree { max_nodes, reply } => {
                let _ = reply.send(do_observe_tree(&mut state, max_nodes));
            }
            Cmd::Tap { x, y, reply } => {
                let _ = reply.send(do_tap(&mut state, x, y));
            }
            Cmd::TapText { label, reply } => {
                let _ = reply.send(do_tap_text(&mut state, &label));
            }
            Cmd::TapId { id, reply } => {
                let _ = reply.send(do_tap_id(&mut state, &id));
            }
            Cmd::Key { code, reply } => {
                let _ = reply.send(finish_input(
                    "key",
                    input_java::inject_key(code).map_err(input_error),
                ));
            }
            Cmd::Text { text, reply } => {
                let _ = reply.send(do_text(&mut state, &text));
            }
            Cmd::Swipe {
                from,
                to,
                duration_nanos,
                steps,
                reply,
            } => {
                let before = do_observe_tree(&mut state, crate::view_tree::DEFAULT_MAX_NODES)
                    .map(|t| tree_state_summary(&t))
                    .ok();
                let report = finish_input(
                    "swipe",
                    input_java::inject_swipe(from, to, duration_nanos, steps).map_err(input_error),
                );
                let _ = reply.send(match (report, before) {
                    (Ok(report), Some(before)) => Ok(input_after_pump(&mut state, report, before)),
                    (report, _) => report,
                });
            }
            Cmd::Relaunch { orientation, reply } => {
                let _ = reply.send(do_relaunch(&mut state, orientation));
            }
            Cmd::Logs { reply } => {
                let mut lines = current_logs();
                // `boot_and_run_lifecycle` drains the fixture-tagged records
                // into `report.events`; put them back into the log view so
                // `raydo logs` shows the lifecycle the run actually produced.
                for msg in &state.launch_events {
                    lines.push(LogLine {
                        priority: 4,
                        tag: "RaydoFixture".to_string(),
                        message: msg.clone(),
                        line: format!("I RaydoFixture: {msg}"),
                    });
                }
                let _ = reply.send(Ok(lines));
            }
            Cmd::Status { reply } => {
                let _ = reply.send(Ok(state.status()));
            }
            Cmd::Reset { reply } => {
                state.reset();
                let _ = reply.send(Ok(state.status()));
            }
            Cmd::Close { reply } => {
                let _ = reply.send(());
                break;
            }
        }
    }
}

fn input_error(e: raydo_services::input::InputError) -> SessionError {
    use raydo_services::input::InputError;
    match &e {
        InputError::NoWindowAtPoint { x, y } => SessionError::new(
            "ELEMENT_NOT_FOUND",
            format!(
                "no touchable window contains ({x},{y}); the app has not published a frame yet"
            ),
        )
        .with_details(vec![
            ("kind", "NoWindowAtPoint".to_string()),
            ("x", x.to_string()),
            ("y", y.to_string()),
        ]),
        InputError::NoFocusedWindow => {
            SessionError::new("ELEMENT_NOT_FOUND", "no window currently holds input focus")
                .with_details(vec![("kind", "NoFocusedWindow".to_string())])
        }
        InputError::NoChannel(window) => SessionError::new(
            "ELEMENT_NOT_FOUND",
            format!("window {window} has no input channel"),
        )
        .with_details(vec![("kind", "NoChannel".to_string())]),
        other => SessionError::new("INTERNAL", other.to_string())
            .with_details(vec![("kind", "InputDispatch".to_string())]),
    }
}

fn finish_input(
    kind: &str,
    result: Result<Vec<u32>, SessionError>,
) -> Result<InputReport, SessionError> {
    match result {
        Ok(ack_seqs) => Ok(InputReport {
            kind: kind.to_string(),
            accepted: true,
            handled: handling(&ack_seqs).0,
            ack_seqs,
            path: None,
            state_changed: false,
        }),
        Err(e) => Err(e),
    }
}

/// Type `text` into the focused editor through the real `InputConnection` path.
fn do_text(state: &mut WorkerState, text: &str) -> Result<InputReport, SessionError> {
    let stage = state.stage_reached;
    let Some(runtime) = state.runtime.as_mut() else {
        return Err(SessionError::new(
            "UNSUPPORTED_BACKEND",
            format!("cannot type text: the runtime is not booted (stage reached: {stage})"),
        )
        .with_details(vec![
            ("reason", "not_ready".to_string()),
            ("capability", "input.text".to_string()),
            ("stage_reached", stage.to_string()),
        ]));
    };
    let before = crate::view_tree::walk(runtime.vm_mut(), crate::view_tree::DEFAULT_MAX_NODES)
        .map(|tree| tree_state_summary(&tree))
        .unwrap_or_default();
    match crate::text_java::inject_text(runtime.vm_mut(), text) {
        Ok(report) => {
            // The text commit is the visible change; `state_changed` is the
            // before/after tree diff, not a guess. A follow-up `capture` forces
            // the fresh frame (the looper pump is used by taps, not by text).
            let after =
                crate::view_tree::walk(runtime.vm_mut(), crate::view_tree::DEFAULT_MAX_NODES)
                    .map(|tree| tree_state_summary(&tree))
                    .unwrap_or_default();
            Ok(InputReport {
                kind: "text".to_string(),
                accepted: true,
                handled: handling(&report.ack_seqs).0,
                ack_seqs: report.ack_seqs,
                path: Some(report.path.as_str().to_string()),
                state_changed: after != before,
            })
        }
        Err(e) => Err(text_error(&e, stage)),
    }
}

fn text_error(e: &crate::text_java::TextError, stage: &str) -> SessionError {
    let mut details = vec![
        ("kind", e.kind().to_string()),
        ("stage_reached", stage.to_string()),
    ];
    match e {
        crate::text_java::TextError::NoFocusedEditor => {
            details.push(("capability", "input.text".to_string()));
        }
        crate::text_java::TextError::NoFocusedWindow => {}
        crate::text_java::TextError::UnsupportedCharacter(ch) => {
            details.push(("character", ch.to_string()));
            details.push(("capability", "input.text".to_string()));
        }
        crate::text_java::TextError::NotReady(_) => {
            details.push(("reason", "not_ready".to_string()));
            details.push(("capability", "input.text".to_string()));
        }
        crate::text_java::TextError::Framework(_) => {}
    }
    SessionError::new(e.code(), e.message()).with_details(details)
}

/// Render the current tree once and observe the new completed frame.
fn do_capture(
    state: &mut WorkerState,
    screenshot: Option<&Path>,
) -> Result<ObserveReport, SessionError> {
    let stage = state.stage_reached;
    let Some(runtime) = state.runtime.as_mut() else {
        return Err(SessionError::new(
            "UNSUPPORTED_BACKEND",
            format!("cannot capture: the runtime is not booted (stage reached: {stage})"),
        )
        .with_details(vec![
            ("reason", "not_ready".to_string()),
            ("capability", "ui.screenshot".to_string()),
            ("stage_reached", stage.to_string()),
        ]));
    };
    runtime.render_frame_now().map_err(|error| {
        SessionError::new("RENDER_IO", format!("capture render failed: {error}"))
    })?;
    do_observe(state, screenshot)
}

fn do_observe(
    state: &WorkerState,
    screenshot: Option<&Path>,
) -> Result<ObserveReport, SessionError> {
    let published = state.store.published_count();
    let Some(frame) = state.store.latest() else {
        return Err(SessionError::new(
            "UNSUPPORTED_BACKEND",
            format!(
                "no completed frame has been published yet (stage reached: {}); \
                 refusing to return a blank image or an empty tree",
                state.stage_reached
            ),
        )
        .with_details(vec![
            ("reason", "not_ready".to_string()),
            ("capability", "ui.frame".to_string()),
            ("stage_reached", state.stage_reached.to_string()),
            ("published_frames", published.to_string()),
        ]));
    };

    let info = FrameInfo {
        frame_id: frame.frame_id,
        width: frame.width,
        height: frame.height,
        content_hash: format!("{:032x}", frame.content_hash),
        cause_id: frame.cause_id,
        pixels: frame.pixels.clone(),
    };

    let mut written = None;
    if let Some(path) = screenshot {
        let bytes = encode_png(&info.pixels, info.width, info.height).map_err(|e| {
            SessionError::new("RENDER_IO", format!("screenshot encode failed: {e}"))
        })?;
        std::fs::write(path, &bytes).map_err(|e| {
            SessionError::new(
                "RENDER_IO",
                format!("screenshot write {path:?} failed: {e}"),
            )
        })?;
        written = Some((path.to_path_buf(), bytes.len() as u64));
    }

    Ok(ObserveReport {
        frame: Some(info),
        published_frames: published,
        stage_reached: state.stage_reached,
        screenshot: written,
    })
}

/// Minimal PNG writer for premultiplied RGBA8888 pixels.
///
/// Implemented here (instead of dragging `raydo-render`'s `tiny_skia::Pixmap`
/// across the public API) so `observe --screenshot` is honest: the bytes are the
/// pixels of the frame that was actually published.
/// Walk the live `View` hierarchy of the session VM, or report why not.
fn do_observe_tree(state: &mut WorkerState, max_nodes: usize) -> Result<ViewTree, SessionError> {
    let stage = state.stage_reached;
    let Some(runtime) = state.runtime.as_mut() else {
        return Err(SessionError::new(
            "UNSUPPORTED_BACKEND",
            format!(
                "no View hierarchy to walk: the runtime is not booted (stage reached: {stage})"
            ),
        )
        .with_details(vec![
            ("reason", "not_ready".to_string()),
            ("capability", "ui.tree".to_string()),
            ("stage_reached", stage.to_string()),
        ]));
    };
    // The tree also carries the platform overlays the system service is
    // showing (a toast), so `observe --tree` and `tap --text` see what the
    // user sees.
    let host = runtime.host();
    let overlays = crate::view_tree::visible_toasts(&host.borrow());
    match crate::view_tree::walk(runtime.vm_mut(), max_nodes)
        .map(|tree| crate::view_tree::append_toasts(tree, &overlays))
    {
        Ok(tree) => Ok(tree),
        Err(e) => Err(
            SessionError::new(e.code(), e.message().to_string()).with_details(vec![
                ("reason", e.reason().to_string()),
                ("capability", "ui.tree".to_string()),
                ("stage_reached", stage.to_string()),
            ]),
        ),
    }
}

/// Resolve a text label in the live view tree and tap its centre.
///
/// The label is matched against `ViewNode.text`, the same value the JSON tree
/// exposes, so an `raydo observe --tree` label and an `raydo tap --text` label
/// refer to the same node. Bounds are screen pixels, so the centre is the tap
/// point.
fn do_tap_text(state: &mut WorkerState, label: &str) -> Result<InputReport, SessionError> {
    let tree = do_observe_tree(state, crate::view_tree::DEFAULT_MAX_NODES)?;
    let node = find_node_by_text(&tree, label).ok_or_else(|| {
        SessionError::new(
            "ELEMENT_NOT_FOUND",
            format!("no node with text {label:?} in the view tree"),
        )
        .with_details(vec![
            ("kind", "NoSuchNode".to_string()),
            ("label", label.to_string()),
        ])
    })?;
    let [left, top, right, bottom] = node.bounds;
    if right <= left || bottom <= top {
        return Err(SessionError::new(
            "ELEMENT_NOT_FOUND",
            format!("node {label:?} has empty bounds {left},{top},{right},{bottom}"),
        )
        .with_details(vec![
            ("kind", "EmptyBounds".to_string()),
            ("label", label.to_string()),
        ]));
    }
    let x = (left + right) as f32 / 2.0;
    let y = (top + bottom) as f32 / 2.0;
    let before = tree_state_summary(&tree);
    let report = do_split_tap(state, x, y)?;
    Ok(input_after_pump(state, report, before))
}

/// Resolve a resource id in the live view tree and tap its centre.
///
/// Matches the full `pkg:id/name` id or a bare `name`, exactly like
/// [`raydo_protocol::Selector::by_id`], so an `observe --tree` `resource_id`
/// and a `tap --id` selector refer to the same node.
fn do_tap_id(state: &mut WorkerState, id: &str) -> Result<InputReport, SessionError> {
    let tree = do_observe_tree(state, crate::view_tree::DEFAULT_MAX_NODES)?;
    let node = find_node_by_id(&tree, id).ok_or_else(|| {
        SessionError::new(
            "ELEMENT_NOT_FOUND",
            format!("no node with resource id {id:?} in the view tree"),
        )
        .with_details(vec![
            ("kind", "NoSuchNode".to_string()),
            ("resource_id", id.to_string()),
        ])
    })?;
    let [left, top, right, bottom] = node.bounds;
    if right <= left || bottom <= top {
        return Err(SessionError::new(
            "ELEMENT_NOT_FOUND",
            format!("node {id:?} has empty bounds {left},{top},{right},{bottom}"),
        )
        .with_details(vec![
            ("kind", "EmptyBounds".to_string()),
            ("resource_id", id.to_string()),
        ]));
    }
    let x = (left + right) as f32 / 2.0;
    let y = (top + bottom) as f32 / 2.0;
    let before = tree_state_summary(&tree);
    let report = do_split_tap(state, x, y)?;
    Ok(input_after_pump(state, report, before))
}

/// Inject a coordinate tap, pump the framework, and report whether the live
/// tree visibly changed (the honest `state_changed` value).
fn do_tap(state: &mut WorkerState, x: f32, y: f32) -> Result<InputReport, SessionError> {
    let before = do_observe_tree(state, crate::view_tree::DEFAULT_MAX_NODES)
        .map(|t| tree_state_summary(&t))
        .ok();
    let report = do_split_tap(state, x, y)?;
    Ok(match before {
        Some(before) => input_after_pump(state, report, before),
        None => report,
    })
}

/// Inject a tap as one DOWN+UP batch, then let the caller pump.
///
/// W187-A split the tap (DOWN, pump, UP) while
/// `VelocityTracker.nativeAddMovement` threw during `AbsListView`'s DOWN
/// handling, which aborted the whole event and made a row click look like a
/// dispatch problem. With that native implemented the batch advances the real
/// touch state machine correctly, and the intermediate pump is *harmful*: it
/// re-runs `performTraversals` on a popup window that was just shown, setting
/// `AbsListView.mDataChanged` between DOWN and UP so `onTouchUp` skips
/// `PerformClick` (the spinner dropdown row never selected). One batch matches
/// how a fast physical tap is drained by `InputEventReceiver`.
fn do_split_tap(_state: &mut WorkerState, x: f32, y: f32) -> Result<InputReport, SessionError> {
    let seqs = input_java::inject_tap(x, y).map_err(input_error)?;
    finish_input("tap", Ok(seqs))
}

/// Rotate and recreate the launched activity through the real framework path.
fn do_relaunch(state: &mut WorkerState, orientation: i32) -> Result<InputReport, SessionError> {
    let stage = state.stage_reached;
    let before = do_observe_tree(state, crate::view_tree::DEFAULT_MAX_NODES)
        .map(|t| tree_state_summary(&t))
        .ok();
    let Some(runtime) = state.runtime.as_mut() else {
        return Err(SessionError::new(
            "UNSUPPORTED_BACKEND",
            format!("cannot relaunch: the runtime is not booted (stage reached: {stage})"),
        )
        .with_details(vec![
            ("reason", "not_ready".to_string()),
            ("capability", "input.rotate".to_string()),
            ("stage_reached", stage.to_string()),
        ]));
    };
    runtime.relaunch_activity(orientation).map_err(|e| {
        SessionError::new("UNSUPPORTED_BACKEND", format!("relaunch failed: {e}")).with_details(
            vec![
                ("capability", "input.rotate".to_string()),
                ("stage_reached", stage.to_string()),
            ],
        )
    })?;
    let mut report = InputReport {
        kind: "rotate".to_string(),
        accepted: true,
        handled: None,
        ack_seqs: Vec::new(),
        path: None,
        state_changed: false,
    };
    if let Ok(after) = do_observe_tree(state, crate::view_tree::DEFAULT_MAX_NODES) {
        report.state_changed = match before {
            Some(before) => tree_state_summary(&after) != before,
            None => true,
        };
    }
    Ok(report)
}

/// Run the interaction pump and set `state_changed` from a pre/post tree diff.
fn input_after_pump(
    state: &mut WorkerState,
    mut report: InputReport,
    before: String,
) -> InputReport {
    if let Some(rt) = state.runtime.as_mut() {
        if let Err(e) = rt.pump() {
            eprintln!("raydo-session: interaction pump failed: {e}");
        }
    }
    let mut after = do_observe_tree(state, crate::view_tree::DEFAULT_MAX_NODES).ok();
    let mut changed = after
        .as_ref()
        .map(|t| tree_state_summary(t) != before)
        .unwrap_or(false);
    // An *animated* effect (`smoothScrollToPosition`, a dialog window
    // transition) is not visible after the due-work pump. Fall back to the
    // pre-W191-A bounded virtual-time pump — but only when the due-work pump
    // produced no change, so a plain click (whose text change lands
    // immediately) never pays for it and the tap-after-type storm stays
    // bounded by the frame budget armed inside `pump`.
    if !changed {
        if let Some(rt) = state.runtime.as_mut() {
            if rt.vm_mut().run_scheduler_max(true, 2000).is_ok() {
                let _ = rt.render_frame_now();
            }
        }
        after = do_observe_tree(state, crate::view_tree::DEFAULT_MAX_NODES).ok();
        changed = after
            .as_ref()
            .map(|t| tree_state_summary(t) != before)
            .unwrap_or(false);
    }
    report.state_changed = changed;
    // The acks (and the app's own `handled` bit) land while the pump drains the
    // receiver, so the answer is read after the pump, never before it.
    report.handled = handling(&report.ack_seqs).0;
    report
}

/// The app window's `finishInputEvent(handled)` answers for `seqs`, folded the
/// way the dispatcher reads them: one unhandled event proves the window
/// consumed nothing; every event handled proves it consumed the gesture; a
/// short ack list is *unknown*, never "false".
fn handling(seqs: &[u32]) -> (Option<bool>, usize) {
    let acks = with_wms(|s| {
        s.input
            .acks()
            .iter()
            .filter(|ack| seqs.contains(&ack.seq))
            .map(|ack| ack.handled)
            .collect::<Vec<_>>()
    });
    let handled = if acks.iter().any(|handled| !*handled) {
        Some(false)
    } else if !acks.is_empty() && acks.len() == seqs.len() {
        Some(true)
    } else {
        None
    };
    (handled, seqs.len())
}

/// A stable summary of a view tree used to detect a visible state change.
fn tree_state_summary(tree: &ViewTree) -> String {
    fn walk(node: &ViewNode, out: &mut String) {
        out.push_str(&node.class);
        out.push('|');
        out.push_str(&node.text);
        out.push('|');
        out.push_str(&format!("{:?}", node.bounds));
        out.push('|');
        out.push_str(if node.visible { "1" } else { "0" });
        out.push_str(if node.focused { "1" } else { "0" });
        out.push_str(if node.enabled { "1" } else { "0" });
        out.push_str(if node.checked { "1" } else { "0" });
        out.push('\n');
        for child in &node.children {
            walk(child, out);
        }
    }
    let mut out = String::new();
    for node in &tree.nodes {
        walk(node, &mut out);
    }
    out
}

/// Depth-first search for the first node whose `resource_id` matches `id`.
///
/// The full `pkg:id/name` id and the bare `name` suffix both match, mirroring
/// [`raydo_protocol::Selector::by_id`].
fn find_node_by_id<'a>(tree: &'a ViewTree, id: &str) -> Option<&'a ViewNode> {
    fn matches(node_id: &str, wanted: &str) -> bool {
        node_id == wanted
            || node_id
                .rsplit_once('/')
                .map(|(_, local)| local == wanted)
                .unwrap_or(false)
    }
    fn search<'a>(node: &'a ViewNode, id: &str) -> Option<&'a ViewNode> {
        if matches(&node.resource_id, id) {
            return Some(node);
        }
        node.children.iter().find_map(|child| search(child, id))
    }
    tree.nodes.iter().find_map(|root| search(root, id))
}

/// Depth-first search for the first node whose `text` equals `label`.
fn find_node_by_text<'a>(tree: &'a ViewTree, label: &str) -> Option<&'a ViewNode> {
    fn search<'a>(node: &'a ViewNode, label: &str) -> Option<&'a ViewNode> {
        if node.text == label {
            return Some(node);
        }
        node.children.iter().find_map(|child| search(child, label))
    }
    tree.nodes.iter().find_map(|root| search(root, label))
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("zero-sized frame".to_string());
    }
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected {
        return Err(format!(
            "frame has {} bytes, expected {expected} for {width}x{height}",
            rgba.len()
        ));
    }
    // Filter type 0 (None) per scanline; zlib stream with stored deflate blocks.
    let mut raw = Vec::with_capacity(expected + height as usize);
    for y in 0..height as usize {
        raw.push(0u8);
        let start = y * width as usize * 4;
        raw.extend_from_slice(&rgba[start..start + width as usize * 4]);
    }
    let idat = zlib_stored(&raw);
    let mut out = Vec::with_capacity(idat.len() + 128);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, no interlace
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &idat);
    push_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = Crc32::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finish().to_be_bytes());
}

/// zlib wrapper around stored (uncompressed) deflate blocks.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 65535 * 5 + 16);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut offset = 0usize;
    while offset < data.len() {
        let len = (data.len() - offset).min(65535);
        let final_block = offset + len == data.len();
        out.push(if final_block { 1 } else { 0 });
        out.extend_from_slice(&(len as u16).to_le_bytes());
        out.extend_from_slice(&(!(len as u16)).to_le_bytes());
        out.extend_from_slice(&data[offset..offset + len]);
        offset += len;
    }
    if data.is_empty() {
        out.push(1);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(!0u16).to_le_bytes());
    }
    let mut adler = Adler32::new();
    adler.update(data);
    out.extend_from_slice(&adler.finish().to_be_bytes());
    out
}

/// Standard reflected CRC-32 (polynomial `0xedb8_8320`) lookup table.
///
/// The previous implementation walked all 8 bits of every byte, which is
/// ~8 branchy iterations per input byte; over a 10.4 MB 1080x2400 frame that
/// dominated screenshot latency. The table is the usual byte-at-a-time form
/// and produces the identical CRC, so the emitted PNG is byte-for-byte the
/// same.
static CRC32_TABLE: std::sync::LazyLock<[u32; 256]> = std::sync::LazyLock::new(|| {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
});

struct Crc32 {
    value: u32,
}

impl Crc32 {
    fn new() -> Self {
        Crc32 { value: 0xffff_ffff }
    }
    fn update(&mut self, data: &[u8]) {
        let table = &*CRC32_TABLE;
        let mut c = self.value;
        for &b in data {
            c = table[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
        }
        self.value = c;
    }
    fn finish(&self) -> u32 {
        self.value ^ 0xffff_ffff
    }
}

struct Adler32 {
    a: u32,
    b: u32,
}

impl Adler32 {
    fn new() -> Self {
        Adler32 { a: 1, b: 0 }
    }
    fn update(&mut self, data: &[u8]) {
        const MOD: u32 = 65521;
        // Defer the modulo to the end of each 5552-byte block, the largest
        // run that cannot overflow a u32 accumulator (zlib's NMAX). This is
        // the same Adler-32 value with two modulos per block instead of two
        // per byte.
        const NMAX: usize = 5552;
        let mut a = self.a;
        let mut b = self.b;
        for chunk in data.chunks(NMAX) {
            for &byte in chunk {
                a += u32::from(byte);
                b += a;
            }
            a %= MOD;
            b %= MOD;
        }
        self.a = a;
        self.b = b;
    }
    fn finish(&self) -> u32 {
        (self.b << 16) | self.a
    }
}

fn current_logs() -> Vec<LogLine> {
    os_log::records().into_iter().map(log_line).collect()
}

fn log_line(record: LogRecord) -> LogLine {
    LogLine {
        priority: record.priority,
        tag: record.tag.clone(),
        message: record.msg.clone(),
        line: os_log::threadtime_line(&record),
    }
}

fn do_launch(state: &mut WorkerState, apk: &Path) -> Result<LaunchReport, SessionError> {
    let started = Instant::now();

    // --- apk_parsed ---------------------------------------------------------
    let __t = Instant::now();
    let apk_file = match Apk::open(apk) {
        Ok(apk) => apk,
        Err(e) => {
            return Err(
                SessionError::new(e.code(), format!("{}: {}", e.code(), e.message())).with_details(
                    vec![
                        ("stage", "apk_parsed".to_string()),
                        ("apk", apk.display().to_string()),
                    ],
                ),
            );
        }
    };
    let (package, activity) = match apk_file.manifest() {
        Ok(manifest) => (
            Some(manifest.package.clone()),
            manifest.launcher_activity().map(|c| c.name.clone()),
        ),
        Err(_) => (None, None),
    };
    raydo_vm::profile::add_stage(
        "apk_parse",
        __t.elapsed().as_nanos().min(u64::MAX as u128) as u64,
    );

    // A fresh launch replaces any prior VM state (the transport/surface seams
    // are process-global). This is the documented `shared-task` behaviour.
    state.runtime = None;
    state.launched = false;
    state.launch_events.clear();
    let _ = os_log::drain();

    let options = VmOptions {
        corelib: CoreLib::Real,
        heap_max_bytes: if state.limits.heap_max_bytes == 0 {
            256 * 1024 * 1024
        } else {
            state.limits.heap_max_bytes
        },
        trace_natives: state.limits.trace_natives,
        ..VmOptions::default()
    };
    let __t = Instant::now();
    let (mut runtime, boot_thread) = match build_launch_runtime(options) {
        Ok(pair) => pair,
        Err(e) => {
            state.stage_reached = "apk_parsed";
            return Err(
                SessionError::new(e.code(), format!("{}: {e}", e.code())).with_details(vec![
                    ("stage", "process_booted".to_string()),
                    ("apk", apk.display().to_string()),
                ]),
            );
        }
    };
    raydo_vm::profile::add_stage(
        "boot_runtime",
        __t.elapsed().as_nanos().min(u64::MAX as u128) as u64,
    );
    runtime.vm_mut().host = HostGuard::new(state.limits.rss_max_bytes, state.limits.wall_secs);

    let __t = Instant::now();
    // Route the APK's DEX `native` methods to the JNI dispatcher. This is
    // unconditional: without a JNI host (the default) a native call reports
    // `UNSUPPORTED_JAVA_API` with the `--native` hint.
    if let Err(e) = runtime.register_app_natives(apk) {
        state.stage_reached = "apk_parsed";
        return Err(e);
    }
    // Opt-in native code (ADR-0018 update). Fail closed: without an active
    // process confinement the first `System.loadLibrary` reports
    // `CONFINEMENT_UNAVAILABLE` and the session still returns a report.
    if state.limits.native {
        if let Err(e) = runtime.enable_native(apk) {
            state.stage_reached = "apk_parsed";
            return Err(e);
        }
    }
    raydo_vm::profile::add_stage(
        "register_natives",
        __t.elapsed().as_nanos().min(u64::MAX as u128) as u64,
    );

    // A cache-restored framework is already past `prepareMainLooper` +
    // `ActivityThread` + `attach`, so it skips `boot_app_process` and runs the
    // same real lifecycle from the restored heap (T-43/W102-A).
    let __t = Instant::now();
    let report: LifecycleReport = match boot_thread {
        Some(thread) => runtime.boot_and_run_lifecycle_from_boot(apk, thread),
        None => runtime.boot_and_run_lifecycle(apk),
    };
    raydo_vm::profile::add_stage(
        "lifecycle",
        __t.elapsed().as_nanos().min(u64::MAX as u128) as u64,
    );
    let log_records = os_log::records();
    let mut lifecycle_msgs: Vec<String> = report.events.clone();
    lifecycle_msgs.extend(log_records.iter().map(|r| r.msg.clone()));

    let boot_ok = report.bind_delivered;
    let bind_ok = report.bind_delivered;
    let app_ok = report.app_created;
    let tx_scheduled = report.transaction_scheduled;
    let activity_ok = report.transaction_delivered;
    let resume_ok = report.resumed || lifecycle_msgs.iter().any(|m| m.contains("onResume"));
    let frame = state.store.latest();
    let frame_ok = frame.is_some();

    let flags = [
        true, // apk_parsed
        boot_ok,
        bind_ok,
        app_ok,
        tx_scheduled,
        activity_ok,
        resume_ok,
        frame_ok,
    ];

    let first_fail = flags.iter().position(|ok| !ok);
    let root_blocker = first_fail.map(|idx| blocker_for(idx, &report, &lifecycle_msgs));

    let mut stages = Vec::with_capacity(STAGES.len());
    for (idx, name) in STAGES.iter().enumerate() {
        let status = if flags[idx] {
            StageStatus::Ok
        } else if Some(idx) == first_fail {
            StageStatus::Blocked
        } else {
            StageStatus::NotReached
        };
        // Every non-ok rung carries the same root blocker: it is the reason
        // this rung did not run. The first non-ok rung is `blocked`, later ones
        // are `not_reached`.
        let blocker = if status == StageStatus::Ok {
            None
        } else {
            root_blocker.clone()
        };
        stages.push(StageEntry {
            name,
            status,
            blocker,
        });
    }

    let reached_stage = match first_fail {
        Some(0) => STAGES[0],
        Some(idx) => STAGES[idx - 1],
        // Every rung completed: the run reached the last stage (`first_frame`).
        None => *STAGES.last().expect("non-empty stage ladder"),
    };

    state.runtime = Some(runtime);
    state.launched = true;
    state.package = package.clone();
    state.activity = activity.clone();
    state.apk = Some(apk.to_path_buf());
    state.stage_reached = reached_stage;
    state.launch_events = lifecycle_msgs.clone();

    if let Some(rt) = state.runtime.as_ref() {
        raydo_vm::profile::note_vm_footprint(rt.vm());
    }
    raydo_vm::profile::emit_if_enabled();

    Ok(LaunchReport {
        stages,
        root_blocker,
        reached_stage,
        package,
        activity,
        classes_loaded: report.classes_loaded,
        events: lifecycle_msgs,
        wall_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
        peak_rss_bytes: peak_rss_bytes(),
    })
}

/// Build the `Runtime` a launch runs on, preferring the on-disk boot-image
/// cache (T-43/W102-A).
///
/// With the cache enabled a warm entry restores the post-attach framework
/// snapshot in milliseconds and returns the preserved `ActivityThread` handle;
/// a miss boots the framework once (populating the cache) and then restores it,
/// exactly as [`crate::session_pool::RuntimeTemplate`] does. With the cache
/// disabled (`RAYDO_NO_BOOT_CACHE=1` / `RAYDO_BOOT_CACHE=0`) or on any template
/// failure this is the plain `Runtime::standard_with` boot and the caller runs
/// the normal `boot_app_process` lifecycle.
fn build_launch_runtime(options: VmOptions) -> Result<(Runtime, Option<u32>), raydo_vm::VmError> {
    if let Some(cache) = crate::boot_image_cache::from_env() {
        if let Ok(template) =
            crate::session_pool::RuntimeTemplate::boot_with_options(options.clone(), Some(&cache))
        {
            let thread = template.activity_thread();
            if let Ok(rt) = template.restore_runtime() {
                return Ok((rt, Some(thread)));
            }
        }
    }
    Ok((Runtime::standard_with(options)?, None))
}

fn blocker_for(idx: usize, report: &LifecycleReport, msgs: &[String]) -> StageBlocker {
    let stage = STAGES[idx];
    if stage == "first_frame" {
        return StageBlocker {
            code: "UNSUPPORTED_BACKEND".to_string(),
            message: format!(
                "the app process reached `{stage}` but no frame has been published; \
                 the render/handoff path has not produced a completed frame"
            ),
            details: vec![
                ("reason".to_string(), "not_ready".to_string()),
                ("stage".to_string(), "first_frame".to_string()),
                ("capability".to_string(), "ui.frame".to_string()),
            ],
        };
    }
    let raw = report.error.clone().unwrap_or_else(|| {
        format!("stage `{stage}` did not complete and the runtime reported no error")
    });
    let code = classify_error(&raw, stage);
    let mut details = vec![
        ("stage".to_string(), stage.to_string()),
        ("classes".to_string(), report.classes_loaded.to_string()),
    ];
    if stage == "application_on_create" {
        details.push((
            "hint".to_string(),
            "handleBindApplication threw before Application.onCreate".to_string(),
        ));
    }
    if stage == "activity_on_create" {
        details.push((
            "hint".to_string(),
            "performLaunchActivity threw before Activity.onCreate".to_string(),
        ));
    }
    if stage == "on_resume" {
        details.push(("last_lifecycle_events".to_string(), msgs.join("; ")));
    }
    // The protocol hints for `UNSUPPORTED_JAVA_API`/`UNSUPPORTED_ANDROID_API`
    // tell the agent to read `details.api`/`details.at`; make that true by
    // pulling the first `Lclass;->name(sig)` and the `(at ... pc=...)` frame out
    // of the runtime message. A framework `RuntimeException` wraps the real
    // blocker several `caused by:` levels deep, so the shallow first line is not
    // enough: surface the deepest cause, and parse its
    // `unsupported Android API: <iface> code <n> (<method>)` form into
    // `api`/`at` when the shallow line did not carry one.
    if code.starts_with("UNSUPPORTED") || code == "JAVA_EXCEPTION" {
        if let Some(api) = extract_api(&raw) {
            details.push(("api".to_string(), api));
        }
        if let Some(at) = extract_at(&raw) {
            details.push(("at".to_string(), at));
        }
        if let Some(root) = extract_root_cause(&raw) {
            if let Some((api, at)) = parse_unsupported_android_api(&root) {
                if !details.iter().any(|(k, _)| k == "api") {
                    details.push(("api".to_string(), api));
                }
                if !details.iter().any(|(k, _)| k == "at") {
                    details.push(("at".to_string(), at));
                }
            }
            details.push(("root_cause".to_string(), root));
        }
    }
    StageBlocker {
        code: code.to_string(),
        message: raw,
        details,
    }
}

/// First `Lclass;->name(sig)` token in a runtime error message.
fn extract_api(raw: &str) -> Option<String> {
    let head = raw.lines().next().unwrap_or(raw);
    let start = head.find('L')?;
    let tail = &head[start..];
    let end = tail
        .find(" is not implemented")
        .unwrap_or_else(|| tail.find(' ').unwrap_or(tail.len()));
    let api = tail[..end].trim();
    if api.contains("->") {
        Some(api.to_string())
    } else {
        None
    }
}

/// The deepest `caused by:` line in a concatenated Java exception message.
/// `Throwable.getMessage` renders causes outermost-first, so the last one is
/// the root cause an agent must act on.
fn extract_root_cause(raw: &str) -> Option<String> {
    raw.lines()
        .filter_map(|line| line.trim_start().strip_prefix("caused by:"))
        .next_back()
        .map(|rest| rest.trim().to_string())
}

/// Parse `unsupported Android API: <iface> code <n> (<method>)` into
/// `("<iface>;-><method>", "<iface>.<method>")`, matching the shape of the
/// `details.api`/`details.at` fields the error hint points at.
fn parse_unsupported_android_api(line: &str) -> Option<(String, String)> {
    let rest = line.split_once("unsupported Android API: ")?.1.trim();
    let (iface, tail) = rest.split_once(" code ")?;
    let method = tail.split_once('(')?.1.trim_end_matches(')').trim();
    if iface.is_empty() || method.is_empty() {
        return None;
    }
    Some((format!("{iface};->{method}"), format!("{iface}.{method}")))
}

/// The `Lclass;.name` inside a `(at ... pc=...)` runtime frame, if present.
fn extract_at(raw: &str) -> Option<String> {
    let head = raw.lines().next().unwrap_or(raw);
    let start = head.find("(at ")? + 4;
    let tail = &head[start..];
    let end = tail.find(" pc=").unwrap_or(tail.len());
    let at = tail[..end].trim();
    if at.is_empty() {
        None
    } else {
        Some(at.to_string())
    }
}

/// Map a [`LifecycleReport`] error string onto a stable Raydo error code.
fn classify_error(raw: &str, stage: &str) -> &'static str {
    let msg = raw.to_ascii_lowercase();
    if msg.contains("unsupported") || msg.contains("is not implemented") {
        "UNSUPPORTED_JAVA_API"
    } else if msg.contains("java exception") {
        "JAVA_EXCEPTION"
    } else if msg.contains("timeout") || msg.contains("not responding") {
        "TIMEOUT"
    } else if msg.contains("dex:") || msg.contains("dex ") {
        "DEX_LOAD_ERROR"
    } else if msg.contains("apk") {
        "APK_IO"
    } else if stage == "first_frame" {
        "UNSUPPORTED_BACKEND"
    } else {
        "VM_INTERNAL"
    }
}

fn peak_rss_bytes() -> u64 {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return 0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            if let Some(kb) = rest.split_whitespace().next() {
                return kb.parse::<u64>().unwrap_or(0) * 1024;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_and_adler32_match_known_vectors() {
        // Standard check values: CRC-32("123456789") = 0xCBF43926,
        // Adler-32("Wikipedia") = 0x11E60398. Also prove the block-split
        // update path agrees with a single update, since `Adler32` now defers
        // the modulo per 5552-byte block.
        let mut crc = Crc32::new();
        crc.update(b"123456789");
        assert_eq!(crc.finish(), 0xcbf4_3926);

        let mut crc = Crc32::new();
        for chunk in b"123456789".chunks(2) {
            crc.update(chunk);
        }
        assert_eq!(crc.finish(), 0xcbf4_3926);

        let mut adler = Adler32::new();
        adler.update(b"Wikipedia");
        assert_eq!(adler.finish(), 0x11e6_0398);

        let mut adler = Adler32::new();
        for chunk in b"Wikipedia".chunks(3) {
            adler.update(chunk);
        }
        assert_eq!(adler.finish(), 0x11e6_0398);

        // A payload larger than the 5552-byte block boundary must also match a
        // reference accumulation (modular sum computed independently).
        let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
        let mut adler = Adler32::new();
        adler.update(&data);
        let (mut a, mut b) = (1u64, 0u64);
        for &byte in &data {
            a = (a + u64::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(adler.finish(), ((b << 16) | a) as u32);
    }

    #[test]
    fn png_encoder_is_a_valid_png() {
        // 2x1 red + transparent green, premultiplied RGBA.
        let rgba = [255, 0, 0, 255, 0, 255, 0, 0];
        let png = encode_png(&rgba, 2, 1).expect("encode");
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert!(png.windows(4).any(|w| w == b"IHDR"));
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));
    }

    #[test]
    fn unsupported_message_yields_api_and_at_details() {
        let raw = "vm: Landroid/graphics/drawable/VectorDrawable;->nCreateGroup()J is not implemented \
                   (at Landroid/graphics/drawable/VectorDrawable;.nCreateGroup pc=0)\n  java-tail: \n    Lx;->y()V";
        assert_eq!(
            extract_api(raw).as_deref(),
            Some("Landroid/graphics/drawable/VectorDrawable;->nCreateGroup()J")
        );
        assert_eq!(
            extract_at(raw).as_deref(),
            Some("Landroid/graphics/drawable/VectorDrawable;.nCreateGroup")
        );
        assert_eq!(extract_api("plain failure with no api token"), None);
    }

    #[test]
    fn buried_java_cause_is_surfaced_and_parsed() {
        let raw = "java exception: java.lang.RuntimeException: Unable to start activity\n    \
                   at android.os.Looper.loop(294)\n  caused by: android.view.InflateException: \
                   Error inflating class android.widget.ListView\n  caused by: \
                   java.lang.UnsupportedOperationException: unsupported Android API: \
                   android.content.IContentProvider code 0 (LIST_config)\n    \
                   at android.view.LayoutInflater.createView(875)";
        assert_eq!(
            extract_root_cause(raw).as_deref(),
            Some(
                "java.lang.UnsupportedOperationException: unsupported Android API: \
                 android.content.IContentProvider code 0 (LIST_config)"
            )
        );
        let root = extract_root_cause(raw).expect("root cause");
        let (api, at) = parse_unsupported_android_api(&root).expect("parsed");
        assert_eq!(api, "android.content.IContentProvider;->LIST_config");
        assert_eq!(at, "android.content.IContentProvider.LIST_config");
        assert_eq!(extract_root_cause("no causes here"), None);
        assert_eq!(parse_unsupported_android_api("no marker"), None);
    }

    #[test]
    fn not_ready_hints_override_the_generic_backend_hint() {
        let details = vec![
            ("reason".to_string(), "not_ready".to_string()),
            ("capability".to_string(), "ui.tree".to_string()),
        ];
        let hint = session_error_hint("UNSUPPORTED_BACKEND", &details).expect("hint");
        assert!(hint.contains("raydo launch"), "{hint}");
        assert!(hint.contains("not treat this as a pass"), "{hint}");

        let details = vec![("kind".to_string(), "NoUiTree".to_string())];
        let hint = session_error_hint("ELEMENT_NOT_FOUND", &details).expect("hint");
        assert!(hint.contains("raydo_observe_tree"), "{hint}");

        assert_eq!(session_error_hint("TIMEOUT", &[]), None);
    }

    #[test]
    fn observe_without_a_frame_is_not_ready() {
        let state = WorkerState {
            limits: SessionOptions::default(),
            runtime: None,
            store: Arc::new(FrameStore::new()),
            launched: false,
            package: None,
            activity: None,
            apk: None,
            stage_reached: "none",
            launch_events: Vec::new(),
        };
        let err = do_observe(&state, None).expect_err("no frame");
        assert_eq!(err.code, "UNSUPPORTED_BACKEND");
        assert!(err
            .details
            .iter()
            .any(|(k, v)| k == "reason" && v == "not_ready"));
    }
}
