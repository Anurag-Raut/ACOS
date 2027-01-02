//! Engine selection and the session-backend seam.
//!
//! `raydo verify --engine {rust-vm,art}` never guesses which engine ran. Each
//! engine is a [`SessionBackend`]: it says which commands it supports
//! ([`SessionCapabilities`]) and performs one command at a time. A scenario
//! step whose command is missing is reported as `unsupported` with that
//! command's name — never silently routed to a different engine and never
//! counted as a pass.
//!
//! Two rules are enforced here rather than left to callers:
//!
//! * the engine is explicit and appears in the verdict (`engine`, `mode`);
//! * a backend that only renders offline is [`Mode::Preview`], and a preview
//!   pass is downgraded to `unsupported` — only a live frame from a launched
//!   Activity can pass (`docs/OWNER_DIRECTION_2026-11-11.md` §5).
//!
//! [`EngineBackend`] adapts a [`SessionBackend`] to the verifier's
//! [`raydo_verify::Backend`]. The Rust VM path forwards to the existing
//! `NativeBackend` unchanged, so default behaviour does not move.

use std::path::Path;

use raydo_protocol::commands::{KeyName, ResetScope};
use raydo_protocol::ui::{Bounds, TextLayoutBox, UiNode, UiTree};
use raydo_protocol::{Backend as ProtocolBackend, ErrorCode, Fidelity, FrameMeta, Selector};
use raydo_verify::backend::{Capabilities, LaunchRequest};
use raydo_verify::{
    Backend, BackendError, EnvironmentChange, InputAction, LaunchOutcome, LogRecord, ManifestInfo,
    SessionObservation,
};

pub mod annotations;
pub mod app_files;
pub mod art;
#[cfg(test)]
pub mod fake;
/// Host memory admission before an ART guest is spawned.
pub mod host_mem;
pub mod record;
pub mod rust_vm;
pub mod serve;
pub mod zygote_host;

/// The explicit execution engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// The in-process Rust VM / native runtime (`raydo-native`).
    RustVm,
    /// Real Google ART driven through `raydo-art session`.
    Art,
}

impl Engine {
    /// The stable CLI/verdict string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Engine::RustVm => "rust-vm",
            Engine::Art => "art",
        }
    }

    /// Parse the `--engine` value. No aliases: an unknown value is an error.
    pub fn parse(value: &str) -> Option<Engine> {
        match value {
            "rust-vm" => Some(Engine::RustVm),
            "art" => Some(Engine::Art),
            _ => None,
        }
    }

    /// The protocol backend label recorded in the envelope.
    pub const fn protocol_backend(self) -> ProtocolBackend {
        match self {
            // The envelope has one runtime label; the precise engine is carried
            // in the verdict's `engine` field and this backend's `id`.
            Engine::RustVm | Engine::Art => ProtocolBackend::RaydoNative,
        }
    }
}

/// Whether the evidence came from a launched Activity or from offline rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// A real app process/Activity produced the frame.
    Live,
    /// Offline render (P3c-style chrome preview). Never a real verification.
    Preview,
}

impl Mode {
    /// The stable verdict string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Mode::Live => "live",
            Mode::Preview => "preview",
        }
    }
}

/// The frame identity a `scroll_until` search found its target in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollUntilReport {
    /// Swipes it took (1 = the first one already revealed the node).
    pub attempts: usize,
    /// The settled traversal's frame sequence the node was found in.
    pub frame_seq: u64,
}

/// The commands a [`SessionBackend`] can actually execute today.
///
/// A `false` field is reported by name when a scenario needs it; the executor's
/// protocol [`Capabilities`] are derived from these, so a capability cannot be
/// advertised to the executor without a command behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionCapabilities {
    /// `launch(apk)` starts an app session.
    pub launch: bool,
    /// `tree()` returns the live View tree.
    pub tree: bool,
    /// `screenshot()` returns fresh PNG bytes.
    pub screenshot: bool,
    /// `tap(x, y)`.
    pub tap: bool,
    /// `tap_text(text)`.
    pub tap_text: bool,
    /// `swipe(from, to, duration_ms)` — a real interpolated MotionEvent stream.
    pub swipe: bool,
    /// `type_text(text)`.
    pub type_text: bool,
    /// `key(name)`.
    pub key: bool,
    /// `rotate(orientation)` — a real display rotation.
    pub rotate: bool,
    /// `reset()`.
    pub reset: bool,
    /// `close()`.
    pub close: bool,
    /// A log stream.
    pub logs: bool,
    /// Environment changes (`set_*`).
    pub environment: bool,
    /// Service-module operations (`service_ctl`).
    pub services: bool,
    /// Crash/ANR reports distinct from logs.
    pub crash_reports: bool,
}

impl SessionCapabilities {
    /// Every capability as a stable command name, in report order.
    pub fn names(self) -> Vec<&'static str> {
        self.all()
            .into_iter()
            .filter(|(name, supported)| {
                let _ = name;
                *supported
            })
            .map(|(name, _)| name)
            .collect()
    }

    /// The commands this backend does **not** support, by name.
    pub fn missing(self) -> Vec<&'static str> {
        self.all()
            .into_iter()
            .filter(|(_, supported)| !supported)
            .map(|(name, _)| name)
            .collect()
    }

    fn all(self) -> Vec<(&'static str, bool)> {
        vec![
            ("launch", self.launch),
            ("tree", self.tree),
            ("screenshot", self.screenshot),
            ("tap", self.tap),
            ("tap_text", self.tap_text),
            ("swipe", self.swipe),
            ("type_text", self.type_text),
            ("key", self.key),
            ("rotate", self.rotate),
            ("reset", self.reset),
            ("close", self.close),
            ("logs", self.logs),
            ("environment", self.environment),
            ("service_ctl", self.services),
            ("crash_reports", self.crash_reports),
        ]
    }

    /// The capability set the scenario executor sees.
    pub fn to_protocol(self) -> Capabilities {
        Capabilities {
            static_manifest: true,
            launch: self.launch,
            ui_tree: self.tree,
            logs: self.logs,
            screenshot: self.screenshot,
            input: self.tap || self.key || self.type_text || self.swipe,
            reset: self.reset,
            environment: self.environment,
            crash_reports: self.crash_reports,
            services: self.services,
        }
    }
}

/// The engine-level code for "there is no live frame right now".
///
/// It is never a pass: it means the session could not hand over a completed live
/// frame (no frame yet, the capture reply carried no pixels, or the engine has
/// no capture command). The protocol code is `NO_FRESH_FRAME`, and this string is
/// the first thing in the detail so an agent sees the exact cause.
pub const LIVE_FRAME_UNAVAILABLE: &str = "LIVE_FRAME_UNAVAILABLE";
/// The engine-level code for "the frame handed back is the one we already had".
///
/// A fresh capture or an input action must complete a *new* frame; a reply whose
/// `frame_seq` did not advance is rejected instead of being reported as fresh
/// evidence (protocol code `NO_FRESH_FRAME`).
pub const STALE_FRAME: &str = "STALE_FRAME";

/// Build the honest "no live frame" error (never a pass, never a preview).
pub fn live_frame_unavailable(detail: impl Into<String>) -> BackendError {
    BackendError::Error {
        code: ErrorCode::NoFreshFrame,
        detail: format!("{LIVE_FRAME_UNAVAILABLE}: {}", detail.into()),
    }
}

/// Build the honest "that frame is not new" error.
pub fn stale_frame(previous: u64, current: u64, context: &str) -> BackendError {
    BackendError::Error {
        code: ErrorCode::NoFreshFrame,
        detail: format!(
            "{STALE_FRAME}: {context} completed frame {current}, which is not newer than the \
             previous completed frame {previous}; refusing to hand a reused frame back as fresh \
             evidence"
        ),
    }
}

/// One completed frame and the evidence that it is new.
///
/// `frame_seq` is the engine's own monotonic sequence number, `captured_at_ms`
/// is the host time at which the pixels were complete (the PNG was read), and
/// `previous_seq` is the sequence the engine had before this capture. A capture
/// is fresh exactly when `frame_seq > previous_seq`; a backend that cannot prove
/// that must fail with [`STALE_FRAME`] rather than return the PNG it cached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameEvidence {
    /// Monotonic frame sequence assigned by the engine.
    pub frame_seq: u64,
    /// The previous sequence the engine had (0 when none).
    pub previous_seq: u64,
    /// Host time the pixels were complete, milliseconds since the Unix epoch.
    pub captured_at_ms: u64,
    /// The same instant as an RFC 3339 UTC string.
    pub captured_at: String,
    /// Encoded-pixel hash as the engine reported it (the ART guest's MD5).
    pub md5: String,
    /// PNG bytes of exactly this frame.
    pub png: Vec<u8>,
}

impl FrameEvidence {
    /// The stale-frame rule: this capture completed a new frame.
    pub const fn is_fresh(&self) -> bool {
        self.frame_seq > self.previous_seq
    }

    /// Stable label for logs/evidence (`frame 7 after 6 at <time>`).
    pub fn label(&self) -> String {
        format!(
            "frame {} after {} at {}",
            self.frame_seq, self.previous_seq, self.captured_at
        )
    }
}

/// One completed frame: the tree and the PNG describe the same traversal.
#[derive(Debug, Clone)]
pub struct ObservedFrame {
    /// The live View tree, with its frame metadata.
    pub tree: UiTree,
    /// The pixels of that traversal, with freshness evidence.
    pub frame: FrameEvidence,
}

impl ObservedFrame {
    /// PNG bytes of this frame.
    pub fn png(&self) -> &[u8] {
        &self.frame.png
    }

    /// The frame sequence of this observation.
    pub fn frame_seq(&self) -> u64 {
        self.frame.frame_seq
    }
}

/// Whether closing a session left its process tree clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeardownReport {
    /// The process group the session owned, when it had one.
    pub process_group: Option<i32>,
    /// Processes still alive in that group after teardown (empty is clean).
    pub survivors: Vec<u32>,
    /// False when this backend cannot verify its process tree.
    pub verified: bool,
}

impl TeardownReport {
    /// A backend that closed but cannot inspect its process tree.
    pub const fn unverified() -> Self {
        TeardownReport {
            process_group: None,
            survivors: Vec::new(),
            verified: false,
        }
    }

    /// True only when the tree was actually inspected and found empty.
    pub fn is_clean(&self) -> bool {
        self.verified && self.survivors.is_empty()
    }
}

/// One engine's command surface.
///
/// Implementations own their process/session and are responsible for cleaning it
/// up in `close` and on drop. Every unsupported command returns
/// [`BackendError::Unsupported`] naming the missing capability. Three rules are
/// part of the contract, not caller convention:
///
/// * `screenshot`/`capture` return a **fresh** frame: a new `frame_seq` strictly
///   greater than the previous one, otherwise [`STALE_FRAME`];
/// * an input action must leave behind its own completed frame, otherwise the
///   action is reported as [`STALE_FRAME`] instead of being claimed as taken;
/// * `close` reaps the whole process tree and `teardown` says whether it is clean;
///   a session that cannot prove it must not report clean.
pub trait SessionBackend {
    /// Which engine this is.
    fn engine(&self) -> Engine;

    /// Live execution or offline preview.
    fn mode(&self) -> Mode;

    /// The commands this backend executes today.
    fn capabilities(&self) -> SessionCapabilities;

    /// ADR-0029 item 4: the service modules the session attached (verdict
    /// rows). Engines with no module registry report none, never a guess.
    fn modules(&self) -> Vec<serde_json::Value> {
        Vec::new()
    }

    /// ADR-0029 item 4: the **one** service-module command on a live session.
    ///
    /// Every agent spelling ends here: `raydo_services {op: list|status|attach|
    /// detach}`, `raydo_service_ctl {module, op, args}` (which the serve route
    /// turns into `{op: "ctl", id, ctl_op, args}`) and a scenario's
    /// `service_ctl:` step. An engine with no service table refuses; none of
    /// them answers a no-op.
    fn service_op(
        &mut self,
        _request: serde_json::Value,
    ) -> Result<serde_json::Value, BackendError> {
        Err(BackendError::unsupported(
            "services",
            format!(
                "the {} engine has no service-module command",
                match self.engine() {
                    Engine::Art => "ART",
                    Engine::RustVm => "Rust VM",
                }
            ),
        ))
    }

    fn screen_record(
        &mut self,
        _request: serde_json::Value,
    ) -> Result<serde_json::Value, BackendError> {
        Err(BackendError::unsupported(
            "recording",
            format!(
                "the {} engine has no screen recording command",
                match self.engine() {
                    Engine::Art => "ART",
                    Engine::RustVm => "Rust VM",
                }
            ),
        ))
    }

    /// The live module rows, when the engine can publish them after the run
    /// (the verdict cites the final state, not the launch snapshot).
    fn module_rows_handle(
        &self,
    ) -> Option<std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>> {
        None
    }

    /// LAUNCHEXTRAS: the launch `Intent` this session started with, when the
    /// engine delivers one. `None` means the engine has no such concept (the
    /// Rust VM builds what it builds); the ART engine returns it so a launch
    /// step can never ask for a different Intent than the process received.
    fn launch_intent(&self) -> Option<&raydo_protocol::LaunchIntent> {
        None
    }

    fn configure(&mut self, change: &EnvironmentChange) -> Result<(), BackendError> {
        Err(BackendError::unsupported(
            "environment",
            format!("this session engine cannot apply `{}`", change.kind()),
        ))
    }

    /// Start the app and return the first completed frame.
    fn launch(&mut self, apk: &Path) -> Result<LaunchOutcome, BackendError>;

    /// Traverse now and return the live tree bound to the new frame.
    fn tree(&mut self) -> Result<UiTree, BackendError>;

    /// SE2c: the tree a **content-settled input** resolves its target on: ONE
    /// fresh traversal, never the cached tree of the previous step.
    ///
    /// The content signature deliberately does not hash `bounds` (they drift
    /// ~1 px per traversal on an animated screen), so the cached tree is not
    /// proof of position for the *next* action: a layout shift between two steps
    /// would land the tap on a neighbour. The engine therefore takes one new
    /// tree-only traversal whose sample is provably newer than everything it has
    /// consumed so far, with no quiet window. A backend without a stale-cache
    /// hazard keeps the plain traversal.
    fn fresh_input_tree(&mut self) -> Result<UiTree, BackendError> {
        self.tree()
    }

    /// A **fresh** capture: a new capture command, and evidence that the frame
    /// sequence advanced. The default has no capture command of its own and says so.
    ///
    /// The seam's tests drive this directly; `raydo verify` reaches a fresh frame
    /// through `capture`, which returns the same evidence bundled with the tree.
    #[allow(dead_code)]
    fn screenshot(&mut self) -> Result<FrameEvidence, BackendError> {
        Err(BackendError::unsupported(
            "screenshot",
            "this session engine has no fresh-capture command",
        ))
    }

    /// One bound observation of a new traversal: the tree and the PNG of the
    /// same completed frame.
    fn frame(&mut self) -> Result<ObservedFrame, BackendError>;

    /// The bound frame the most recent command completed, if any.
    ///
    /// This is the live tree/pixels pair of the last completed traversal — it is
    /// returned without issuing a command, so a pure observation never invents a
    /// newer frame than the one an action produced.
    fn last_frame(&self) -> Option<ObservedFrame>;

    /// Host-observed delivery for the most recent input action, if the engine
    /// records it. `None` means the engine has no delivery record.
    fn last_input_delivery(&self) -> Option<raydo_verify::backend::InputDelivery> {
        None
    }

    /// REL3E: the bound tree of the most recent traversal, **without** issuing a
    /// traversal of its own (a hit-test must not cost a guest round trip).
    fn bound_tree(&self) -> Option<raydo_protocol::ui::UiTree> {
        None
    }

    fn record_bound_resolution(&mut self, _resolve_ms: u64) {}

    /// REL3E: attach the action's resolved-target/hit-test block to its delivery
    /// record, so a scenario step publishes the same `input.target` an MCP reply
    /// carries.
    fn attach_input_target(&mut self, _target: serde_json::Value) {}

    /// P12b: per-request settle deadline (`settle_timeout_ms`). A session
    /// engine with a settle rule applies it to the next observation; the
    /// default has no settle rule and ignores it.
    fn set_settle_timeout(&mut self, _timeout_ms: Option<u64>) {}

    /// P12c: the settle rule for the next input action (`fast` for a scenario
    /// that must drive a screen which never settles). Assertions never use it.
    fn set_input_settle_mode(&mut self, _fast: bool) {}

    /// SE2: the content-stable rule for the next input action (`content` for a
    /// screen that animates forever in pixels). Mutually exclusive with
    /// [`Self::set_input_settle_mode`].
    fn set_input_content_settle(&mut self, _content: bool) {}

    /// REL3A: the settle rule the next **observation** binds its tree/frame with
    /// (`strict` default, `content` for a screen that animates forever in
    /// pixels). Distinct from the input settle mode: the verifier asks for it on
    /// every `wait_for`/`assert_*` it makes, and a `settle: content` tap must not
    /// leak into the next observation (or the reverse). A session engine without
    /// the rule keeps the default no-op and reports no content record, so a step
    /// that asked for content fails closed.
    fn set_observation_settle(&mut self, _mode: raydo_verify::settle::ObservationSettle) {}

    /// Bound how long the next tree / log reads may wait for the session
    /// (`None`: the session's own timeout). The default no-op suits an engine
    /// that cannot cut a read short.
    fn set_read_timeout(&mut self, _timeout: Option<std::time::Duration>) {}

    /// SE2b: the settle rule the next input action will apply (`strict`,
    /// `fast` or `content`). Target resolution reads it so a content action
    /// resolves against the content-settled tree instead of a strict wait.
    fn input_settle_mode(&self) -> &'static str {
        "strict"
    }

    /// SE2: the settle rule a `launch` binds its first tree with (`strict`
    /// default, `content` opt-in).
    fn set_launch_settle_mode(&mut self, _mode: &'static str) {}

    /// SE2: how the bound frame was settled (`strict`, `fast` or `content`),
    /// when the engine reports it. `None` means no record.
    fn bound_settle(&self) -> Option<&serde_json::Value> {
        None
    }

    /// P12b: the settle block of the most recent input when its strict settle
    /// timed out (`settled:false`, `bound:"timeout"`), or `None`.
    ///
    /// `verify` maps this to a `TIMEOUT` step failure: `settle_timeout_ms` moves
    /// the deadline, it never turns a transient, still-changing screen into a
    /// pass. The agent-facing session/MCP reply keeps the latest tree; only the
    /// verifier refuses to assert on it.
    fn input_settle_timeout(&self) -> Option<serde_json::Value> {
        None
    }

    /// P12b: the same for the most recent tree/launch/reset observation.
    fn tree_settle_timeout(&self) -> Option<serde_json::Value> {
        None
    }

    /// REL3H2: the settle record of the most recent traversal, **settled or
    /// not** (`settle: {settled, bound, reason, ...}`).
    ///
    /// `None` means the engine reported no record at all - not "settled". A
    /// `scroll_until` hit may only come from a settled observation, so a search
    /// on an engine that stays silent here fails closed
    /// (`scroll_until_no_settle_record`) instead of trusting the tree.
    fn tree_settle_record(&self) -> Option<serde_json::Value> {
        None
    }

    /// The highest completed frame sequence this session has seen (0 when none).
    ///
    /// A tree-less reply (a pure screenshot) can advance the sequence past the
    /// bound tree, so freshness checks use this, not [`Self::last_frame`].
    fn last_frame_seq(&self) -> u64 {
        self.last_frame()
            .map(|frame| frame.frame_seq())
            .unwrap_or(0)
    }

    /// A *fresh* capture that must complete a new frame (a `capture` step).
    ///
    /// Implementations must fail with [`STALE_FRAME`] when the new traversal
    /// does not advance the frame sequence.
    fn capture(&mut self) -> Result<ObservedFrame, BackendError> {
        let previous = self.last_frame_seq();
        let observed = self.frame()?;
        if observed.frame_seq() <= previous {
            return Err(stale_frame(previous, observed.frame_seq(), "capture"));
        }
        Ok(observed)
    }

    /// Tap a screen point.
    /// Mark the start of one input action, before any traversal the action
    /// needs to resolve its target.
    ///
    /// A selector tap resolves its point from a *fresh* traversal; that
    /// traversal is not the action's frame, and it must not become the baseline
    /// an engine compares the post-action frame against. The executor compares
    /// the action's frame with the observation it handed back at the previous
    /// step, so an engine that measures "did this input change anything" must
    /// snapshot the same frame here.
    fn begin_input(&mut self) {}

    fn tap(&mut self, x: i32, y: i32) -> Result<(), BackendError>;

    /// Tap a screen point inside the window labelled `window`.
    ///
    /// A multi-window tree reports `bounds_on_screen` (display space) but each
    /// window's input channel takes window-local coordinates, so the backend
    /// must subtract that window's origin, not one global offset. Backends that
    /// only have one coordinate space keep [`Self::tap`].
    fn tap_in_window(&mut self, _window: &str, x: i32, y: i32) -> Result<(), BackendError> {
        self.tap(x, y)
    }

    /// Tap the first node whose text equals `text` (host-side selector).
    fn tap_text(&mut self, text: &str) -> Result<(), BackendError>;

    /// Hold a touch at `(x, y)` for `duration_ms` then lift.
    fn long_press(&mut self, _x: i32, _y: i32, _duration_ms: u64) -> Result<(), BackendError> {
        Err(BackendError::unsupported(
            "input.long_press",
            "this session engine has no long-press command",
        ))
    }

    /// Type UTF-8 text into the focused field.
    fn type_text(&mut self, text: &str) -> Result<(), BackendError>;

    fn clear_text(&mut self) -> Result<(), BackendError> {
        Err(BackendError::unsupported(
            "input.clear_text",
            "this session engine has no clear command",
        ))
    }

    /// Swipe/scroll from `from` to `to` over `duration_ms` on the live window.
    ///
    /// This is a real touch gesture: `DOWN`, interpolated `MOVE`s at the display
    /// refresh cadence, `UP`. The list/scroll container's own physics
    /// (`VelocityTracker`/`OverScroller`) decides whether it flings; the engine
    /// only publishes the finger stream. The default has no swipe command and
    /// says so (`input.swipe`) — never a fake send.
    /// The live display size in pixels, when this engine reports it.
    ///
    /// A direction-only swipe/scroll step needs two points; without a display
    /// the executor refuses the step rather than guessing a screen.
    fn display_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn swipe(
        &mut self,
        _from: (f32, f32),
        _to: (f32, f32),
        _duration_ms: u64,
        _fling: bool,
        _hold_ms: u64,
    ) -> Result<(), BackendError> {
        Err(BackendError::unsupported(
            "input.swipe",
            "this session engine has no swipe/scroll command",
        ))
    }

    /// Swipe repeatedly until `selector` is visible in a **settled** observation.
    ///
    /// Bounded by `max_attempts`; every attempt is one real swipe followed by a
    /// fresh traversal (never a cached tree), so "found" can only be reported
    /// for a node the framework was actually showing after the gesture settled.
    ///
    /// REL3H: a swipe that moved nothing (the settled tree before and after it is
    /// identical) has reached the end of the list, so the search stops there
    /// with a structured `END_OF_LIST` instead of spending the remaining
    /// attempts on gestures that cannot reveal anything. A search that used
    /// every attempt without reaching the end stays `ELEMENT_NOT_FOUND`. Both
    /// name the attempts and the last settled tree's texts, and neither is ever
    /// a pass.
    ///
    /// REL3H2: the inference needs a **consumed** gesture, the tree unchanged
    /// across **two** such gestures, and a traversal that actually settled. A
    /// swipe the app window did not consume (`finishInputEvent(handled) = false`,
    /// settle `reason: unhandled_input`) missed the scroller: that is
    /// `ELEMENT_NOT_FOUND` with "gesture not consumed", never `END_OF_LIST`. A
    /// tree reply with no settle record is not evidence of anything and fails
    /// closed. All three rules are the shared ones from `raydo_verify::backend`,
    /// so this engine and the verifier's default search cannot disagree.
    /// Observation rule used for each `scroll_until` traversal (`strict` by
    /// default, or `content` when the caller requested `settle: "content"`).
    fn scroll_until_tree(&mut self) -> Result<UiTree, BackendError> {
        self.tree()
    }

    fn scroll_until(
        &mut self,
        selector: &raydo_protocol::Selector,
        from: (f32, f32),
        to: (f32, f32),
        duration_ms: u64,
        fling: bool,
        max_attempts: usize,
    ) -> Result<ScrollUntilReport, BackendError> {
        let attempts = max_attempts.max(1);
        // The baseline is a settled traversal *before* the first gesture: without
        // it the very first swipe (which may already be at the end) could not be
        // recognised as having moved nothing.
        let mut movement =
            raydo_verify::backend::ScrollUntilMovement::new(self.scroll_until_tree()?);
        let mut last: Option<(u64, usize, Vec<String>)> = None;
        for attempt in 1..=attempts {
            self.swipe(from, to, duration_ms, fling, 0)?;
            // REL3H2: the swipe's own delivery (`handled`) is read before the
            // traversal, which overwrites the engine's last-input record.
            let delivery = self.last_input_delivery();
            let tree = self.scroll_until_tree()?;
            // REL3H: `found` may only come from a *settled* observation. A tree
            // request that timed out still answers with the latest tree (P12b),
            // and the node it shows may be a mid-animation state, so the search
            // stops with the settle's own TIMEOUT instead of claiming a hit.
            if let Some(settle) = self.tree_settle_timeout() {
                return Err(settle_timeout_error(
                    settle,
                    "scroll_until",
                    self.last_frame_seq(),
                ));
            }
            // REL3H2: no settle record at all is *not* "settled" (fail closed).
            let settle = match self.tree_settle_record() {
                Some(record) => record,
                None => {
                    return Err(raydo_verify::backend::scroll_until_no_settle_record(
                        selector,
                        attempt,
                        self.last_frame_seq(),
                    ))
                }
            };
            if settle.get("settled").and_then(serde_json::Value::as_bool) == Some(false) {
                return Err(raydo_verify::backend::scroll_until_not_settled(
                    selector,
                    attempt,
                    self.last_frame_seq(),
                    &settle,
                ));
            }
            let seen = raydo_verify::backend::scroll_until_seen_texts(&tree);
            let frame_seq = tree.frame.frame_seq;
            let hit = tree.find_one(selector).is_some_and(|node| node.visible);
            last = Some((frame_seq, attempt, seen.clone()));
            if hit {
                return Ok(ScrollUntilReport {
                    attempts: attempt,
                    frame_seq,
                });
            }
            // REL3H2: a gesture the app never consumed moved nothing because it
            // missed the scroller - never evidence that the list ended.
            if let Some(reason) = raydo_verify::backend::scroll_until_unconsumed_reason(
                Some(&settle),
                delivery.as_ref(),
            ) {
                return Err(raydo_verify::backend::scroll_until_gesture_not_consumed(
                    selector,
                    attempt,
                    attempts,
                    frame_seq,
                    &seen,
                    reason,
                    Some(settle),
                    delivery.as_ref().and_then(|delivery| delivery.handled),
                ));
            }
            if movement.observe(&tree) {
                return Err(raydo_verify::backend::scroll_until_end_of_list(
                    selector,
                    attempt,
                    attempts,
                    frame_seq,
                    &seen,
                    movement.unchanged(),
                ));
            }
        }
        let (frame_seq, attempt, seen) = last.unwrap_or((0, 0, Vec::new()));
        Err(raydo_verify::backend::scroll_until_not_found(
            selector, attempt, attempts, frame_seq, &seen,
        ))
    }

    /// The first fatal crash signature this session has observed, if any.
    ///
    /// Guest-asserted on ART (from the guest log); an untrusted run must not
    /// expose it. `None` means no signature was seen, never "proven no crash".
    fn last_crash(&self) -> Option<raydo_verify::backend::CrashRecord> {
        None
    }

    fn observation_crash(&mut self) -> Option<raydo_verify::backend::CrashRecord> {
        self.last_crash()
    }

    /// Log records newer than `since` (monotonic per-session sequence).
    ///
    /// A backend that reports `logs: true` must implement this; the default is
    /// the honest "no log command" answer. Provenance is the backend's to
    /// declare (the ART guest log is guest-asserted), and an untrusted run must
    /// refuse it.
    fn logs_since(&mut self, _since: u64) -> Result<Vec<LogRecord>, BackendError> {
        Err(BackendError::unsupported(
            "logs",
            "this session engine has no log-stream command",
        ))
    }

    /// Press a symbolic key (`back`, `enter`, ...).
    fn key(&mut self, key: &str) -> Result<(), BackendError>;

    /// Rotate the display to a target rotation (0 = portrait, 1 = landscape,
    /// 2 = reverse portrait, 3 = reverse landscape; a quarter-turn value, not a
    /// delta).
    ///
    /// The default has no rotation command and says so, naming `input.rotate`
    /// so a scenario `rotate` step on such an engine is a structured
    /// `UNSUPPORTED_*`, never a silent no-op.
    fn rotate(&mut self, _rotation: u8) -> Result<(), BackendError> {
        Err(BackendError::unsupported(
            "input.rotate",
            "this session engine has no display-rotation command",
        ))
    }

    /// Reset app state (fresh Activity).
    fn reset(&mut self, scope: ResetScope) -> Result<(), BackendError>;

    /// Stop the session and reap the process tree.
    fn close(&mut self) -> Result<(), BackendError>;

    /// Close and report whether the whole process tree is gone.
    ///
    /// The default cannot inspect the tree, so it honestly reports
    /// `verified: false`; [`EngineBackend`] never turns that into "clean".
    fn teardown(&mut self) -> Result<TeardownReport, BackendError> {
        self.close()?;
        Ok(TeardownReport::unverified())
    }
}

/// The verifier backend over one [`SessionBackend`].
#[allow(clippy::large_enum_variant)]
pub enum EngineBackend {
    /// The existing Rust VM route, forwarded verbatim.
    Native(Box<dyn Backend>),
    /// A session engine driven command by command.
    Session {
        /// The engine.
        session: Box<dyn SessionBackend>,
        /// Static manifest cache (never execution).
        manifest: Option<ManifestInfo>,
        /// Package of the launched app.
        package: Option<String>,
        /// Cause id recorded on synthesized frame metadata.
        cause_id: String,
    },
}

impl EngineBackend {
    /// Wrap the existing Rust VM backend; every call forwards unchanged.
    pub fn native(backend: Box<dyn Backend>) -> Self {
        EngineBackend::Native(backend)
    }

    /// Wrap a session engine.
    pub fn session(session: Box<dyn SessionBackend>) -> Self {
        EngineBackend::Session {
            session,
            manifest: None,
            package: None,
            cause_id: "req_engine".to_string(),
        }
    }

    /// The engine label, or `None` for the native forwarding path.
    pub fn engine(&self) -> Option<Engine> {
        match self {
            EngineBackend::Native(_) => Some(Engine::RustVm),
            EngineBackend::Session { session, .. } => Some(session.engine()),
        }
    }

    /// Live or preview, or `None` for the native forwarding path.
    pub fn mode(&self) -> Option<Mode> {
        match self {
            EngineBackend::Native(_) => Some(Mode::Live),
            EngineBackend::Session { session, .. } => Some(session.mode()),
        }
    }

    /// The live module rows' shared handle, so a verdict can read the final set.
    #[must_use]
    pub fn module_rows(&self) -> Option<std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>> {
        match self {
            EngineBackend::Native(_) => None,
            EngineBackend::Session { session, .. } => session.module_rows_handle(),
        }
    }

    /// ADR-0029 item 4: the modules the session attached.
    pub fn modules(&self) -> Vec<serde_json::Value> {
        match self {
            EngineBackend::Native(_) => Vec::new(),
            EngineBackend::Session { session, .. } => session.modules(),
        }
    }

    /// The session command surface (empty for the native forwarding path).
    pub fn session_capabilities(&self) -> Option<SessionCapabilities> {
        match self {
            EngineBackend::Native(_) => None,
            EngineBackend::Session { session, .. } => Some(session.capabilities()),
        }
    }

    fn package(&self) -> String {
        match self {
            EngineBackend::Native(_) => String::new(),
            EngineBackend::Session {
                manifest, package, ..
            } => package
                .clone()
                .or_else(|| manifest.as_ref().map(|manifest| manifest.package.clone()))
                .unwrap_or_default(),
        }
    }

    /// The frame sequence the session currently holds (0 when it has none).
    fn current_frame_seq(&self) -> u64 {
        match self {
            EngineBackend::Native(_) => 0,
            EngineBackend::Session { session, .. } => session.last_frame_seq(),
        }
    }

    /// Bind one completed frame into a session observation for the executor.
    ///
    /// The tree and the pixels must be one traversal: a backend that hands over
    /// a tree whose `frame_seq` differs from the capture's is a backend defect
    /// and is reported, never patched over.
    fn bind_observation(
        &mut self,
        observed: ObservedFrame,
    ) -> Result<SessionObservation, BackendError> {
        let seq = observed.frame_seq();
        let evidence = observed.frame.clone();
        let png = observed.png().to_vec();
        let ObservedFrame { tree, .. } = observed;
        if tree.frame.frame_seq != seq {
            return Err(BackendError::Protocol {
                code: ErrorCode::Internal,
                detail: format!(
                    "unbound observation: tree frame_seq {} but capture frame_seq {}; a tree and \
                     its pixels must come from one completed traversal",
                    tree.frame.frame_seq, seq
                ),
                hint: Some(
                    "Backend defect: a UI tree and its PNG must describe the same completed \
                     frame/traversal. Fix the engine; never weaken the evidence binding."
                        .to_string(),
                ),
                details: Some(serde_json::json!({
                    "tree_frame_seq": tree.frame.frame_seq,
                    "capture_frame_seq": seq,
                })),
            });
        }
        let mut tree = tree;
        // The engine's own capture time and cause are the evidence identity.
        tree.frame.produced_at = evidence.captured_at.clone();
        if !evidence.md5.is_empty() {
            tree.frame.content_hash = evidence.md5.clone();
        }
        let package = self.package();
        let package = if package.is_empty() {
            tree.package.clone()
        } else {
            package
        };
        let (crashed, settle) = match self {
            EngineBackend::Session { session, .. } => {
                (session.observation_crash(), session.bound_settle().cloned())
            }
            EngineBackend::Native(_) => (None, None),
        };
        Ok(SessionObservation {
            session_id: format!("s_art_{seq}"),
            package,
            frame: tree.frame.clone(),
            tree,
            screenshot_png: Some(png),
            crashed,
            input: None,
            settle,
        })
    }

    /// The cached live observation. No command is issued: the executor's
    /// frame-binding rule requires a pure assertion to describe the frame the
    /// preceding action produced, not a newer traversal.
    fn observe_session(&mut self) -> Result<SessionObservation, BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.observe(),
            EngineBackend::Session { session, .. } => {
                let observed = session.last_frame().ok_or_else(|| {
                    live_frame_unavailable(
                        "this session has not completed a frame yet; launch or capture first",
                    )
                })?;
                self.bind_observation(observed)
            }
        }
    }

    /// The completed frame an action produced, proving it advanced the sequence.
    fn action_result(
        &mut self,
        previous: u64,
        context: &str,
    ) -> Result<SessionObservation, BackendError> {
        let observed = match self {
            EngineBackend::Native(_) => unreachable!("native input forwards"),
            EngineBackend::Session { session, .. } => session.last_frame().ok_or_else(|| {
                live_frame_unavailable(format!(
                    "{context} completed no live frame; the session did not hand one back"
                ))
            })?,
        };
        if let EngineBackend::Session { session, .. } = self {
            if let Some(settle) = session.input_settle_timeout() {
                return Err(settle_timeout_error(settle, context, observed.frame_seq()));
            }
        }
        if observed.frame_seq() <= previous || !observed.frame.is_fresh() {
            return Err(stale_frame(previous, observed.frame_seq(), context));
        }
        let mut observation = self.bind_observation(observed)?;
        // The delivery record is host-observed: the host injected the input and
        // the guest session accepted it. Guest acks inside it stay guest-asserted.
        observation.input = match self {
            EngineBackend::Native(_) => None,
            EngineBackend::Session { session, .. } => session.last_input_delivery(),
        };
        Ok(observation)
    }

    /// Close the session and report whether its process tree is clean.
    pub fn teardown(&mut self) -> Result<TeardownReport, BackendError> {
        match self {
            EngineBackend::Native(_) => Ok(TeardownReport::unverified()),
            EngineBackend::Session { session, .. } => session.teardown(),
        }
    }

    /// Resolve a selector to a screen point and the window it belongs to, from
    /// a fresh fast traversal of the current tree.
    fn resolve_input_tree(&mut self) -> Result<UiTree, BackendError> {
        match self {
            EngineBackend::Native(_) => unreachable!("native path forwards input"),
            EngineBackend::Session { session, .. } => {
                let started = std::time::Instant::now();
                match session.fresh_input_tree() {
                    Ok(tree) => Ok(tree),
                    Err(error)
                        if session.input_settle_mode() != "content"
                            && is_no_fresh_tree(&error) =>
                    {
                        match session.bound_tree() {
                            Some(tree) => {
                                session.record_bound_resolution(
                                    started.elapsed().as_millis() as u64,
                                );
                                Ok(tree)
                            }
                            None => session.tree(),
                        }
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }

    fn point_for(&mut self, selector: &Selector) -> Result<(String, i32, i32), BackendError> {
        let tree = self.resolve_input_tree()?;
        let node = match if selector.index.is_some() {
            tree.find_input_candidates(selector).into_iter().next()
        } else {
            tree.find_one(selector)
        } {
            Some(node) => node,
            None => {
                // A visible match always wins; only when there is none does the
                // off-screen match explain the failure (and it is never a pass).
                if let Some(offscreen) = tree.find_invisible(selector) {
                    return Err(BackendError::Failed {
                        code: ErrorCode::ElementOffscreen,
                        detail: format!(
                            "selector {selector} matched only a node that is not visible to the user (text {:?}, bounds {}, visible_bounds {}); scroll it into view first",
                            offscreen.text,
                            offscreen.bounds,
                            offscreen.visible_bounds
                                .map_or_else(|| "<none>".to_string(), |b| b.to_string())
                        ),
                    });
                }
                return Err(BackendError::Failed {
                    code: if tree.truncated {
                        ErrorCode::TreeTruncated
                    } else {
                        ErrorCode::AssertionFailed
                    },
                    detail: if tree.truncated {
                        format!(
                            "no node matches selector {selector}, but the tree was truncated at the node budget"
                        )
                    } else {
                        format!("no node matches selector {selector}")
                    },
                });
            }
        };
        // A tap lands on the centre of the node's *visible* rect, never on a
        // point outside what the user can see.
        let (x, y) = node.tap_point();
        Ok((node.window.clone(), x, y))
    }

}

/// LAUNCHEXTRAS: the launch `Intent` a [`LaunchRequest`] declares.
///
/// `activity` is deliberately **not** part of it: a scenario names the Activity
/// it asserts (RefApp's launcher entry is a splash/router alias that starts
/// `MainActivity`), and the executor already refuses an activity the manifest
/// does not declare. The Intent fields are action, data URI and typed extras.
fn request_launch_intent(request: &LaunchRequest) -> raydo_protocol::LaunchIntent {
    raydo_protocol::LaunchIntent {
        action: request.intent_action.clone(),
        data: request.data.clone(),
        extras: request.extras.clone(),
        ..Default::default()
    }
}

impl Backend for EngineBackend {
    fn id(&self) -> &'static str {
        match self {
            EngineBackend::Native(backend) => backend.id(),
            EngineBackend::Session { session, .. } => match session.engine() {
                Engine::Art => "raydo-art-session",
                Engine::RustVm => "raydo-native-session",
            },
        }
    }

    fn protocol_backend(&self) -> ProtocolBackend {
        match self {
            EngineBackend::Native(backend) => backend.protocol_backend(),
            EngineBackend::Session { session, .. } => session.engine().protocol_backend(),
        }
    }

    fn fidelity(&self) -> Fidelity {
        match self {
            EngineBackend::Native(backend) => backend.fidelity(),
            EngineBackend::Session { session, .. } => match session.mode() {
                Mode::Live => Fidelity::ArtReference,
                Mode::Preview => Fidelity::Simulated,
            },
        }
    }

    fn capabilities(&self) -> Capabilities {
        match self {
            EngineBackend::Native(backend) => backend.capabilities(),
            EngineBackend::Session { session, .. } => session.capabilities().to_protocol(),
        }
    }

    fn abi_policy(&self) -> raydo_apk::AbiPolicy {
        match self {
            EngineBackend::Native(_) => crate::root::abi_policy(),
            EngineBackend::Session { session, .. } => match session.engine() {
                Engine::Art => crate::root::abi_policy(),
                Engine::RustVm => raydo_apk::AbiPolicy::x86_64_only(),
            },
        }
    }

    fn last_input_delivery(&self) -> Option<raydo_verify::backend::InputDelivery> {
        match self {
            EngineBackend::Native(backend) => backend.last_input_delivery(),
            EngineBackend::Session { session, .. } => session.last_input_delivery(),
        }
    }

    fn manifest(&mut self, apk: &Path) -> Result<ManifestInfo, BackendError> {
        self.manifest_with_splits(apk, &[])
    }

    fn manifest_with_splits(
        &mut self,
        apk: &Path,
        splits: &[std::path::PathBuf],
    ) -> Result<ManifestInfo, BackendError> {
        let policy = self.abi_policy();
        match self {
            EngineBackend::Native(backend) => backend.manifest_with_splits(apk, splits),
            EngineBackend::Session {
                manifest, package, ..
            } => {
                if manifest.is_none() {
                    let info = raydo_verify::manifest::load_manifest_with_splits_and_policy(
                        apk,
                        splits,
                        &policy,
                    )?;
                    *package = Some(info.package.clone());
                    *manifest = Some(info);
                }
                Ok(manifest.clone().expect("manifest was just loaded"))
            }
        }
    }

    fn launch(&mut self, request: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.launch(request),
            EngineBackend::Session {
                session,
                package,
                cause_id,
                manifest,
            } => {
                // LAUNCHEXTRAS (WVFAIR finding): a scenario's `intent_action`,
                // `data` and typed `extras` reach the guest through the
                // session-start `LaunchActivityItem` Intent (the host builds the
                // transaction), so the activity's real `getIntent()` carries
                // them and the run asserts what the app received. Two honest
                // refusals remain, by name and before anything runs:
                //
                // * a `Parcelable` extra: Raydo cannot build that payload from a
                //   scenario; dropping it would be the old silent bug;
                // * an Intent that differs from the one the live session was
                //   started with: the process already received its first Intent
                //   and a launch step cannot replace it.
                if session.engine() == Engine::Art {
                    let mut declared = request_launch_intent(request);
                    declared.component = manifest.as_ref().and_then(|manifest| {
                        manifest.non_launcher_component(request.activity.as_deref()?)
                    });
                    if let Some(detail) = declared.unsupported_detail() {
                        return Err(BackendError::Error {
                            code: raydo_protocol::ErrorCode::UnsupportedAndroidApi,
                            detail,
                        });
                    }
                    if let Some(held) = session.launch_intent() {
                        if !declared.is_empty() || held.component.is_some() {
                            if held != &declared {
                                return Err(BackendError::Error {
                                    code: raydo_protocol::ErrorCode::InvalidArgument,
                                    detail: format!(
                                        "this launch declares a different Intent than the one the \
                                         live session started with (session {}, scenario {}). One \
                                         guest process receives one first Intent; launch a fresh \
                                         session (clear_state) for a different one.",
                                        serde_json::to_string(held).unwrap_or_default(),
                                        serde_json::to_string(&declared).unwrap_or_default()
                                    ),
                                });
                            }
                        }
                    }
                }
                *cause_id = request.cause_id.clone();
                // SE2: the launch's first tree may be bound by the content rule
                // (a screen whose pixels animate forever); strict stays the
                // default and every other step is unaffected.
                session.set_launch_settle_mode(match request.settle {
                    raydo_protocol::scenario::StepSettle::Content => "content",
                    _ => "strict",
                });
                let outcome = session.launch(&request.apk)?;
                if let Some(settle) = session.tree_settle_timeout() {
                    return Err(settle_timeout_error(
                        settle,
                        "launch",
                        session.last_frame_seq(),
                    ));
                }
                if !outcome.package.is_empty() {
                    *package = Some(outcome.package.clone());
                }
                Ok(outcome)
            }
        }
    }

    fn observe(&mut self) -> Result<SessionObservation, BackendError> {
        self.observe_session()
    }

    fn set_input_settle(&mut self, fast: bool) {
        if let EngineBackend::Session { session, .. } = self {
            session.set_input_settle_mode(fast);
        }
    }

    fn set_input_content_settle(&mut self, content: bool) {
        if let EngineBackend::Session { session, .. } = self {
            session.set_input_content_settle(content);
        }
    }

    fn set_observation_settle(&mut self, mode: raydo_verify::settle::ObservationSettle) {
        if let EngineBackend::Session { session, .. } = self {
            session.set_observation_settle(mode);
        }
    }

    fn set_read_timeout(&mut self, timeout: Option<std::time::Duration>) {
        match self {
            EngineBackend::Native(backend) => backend.set_read_timeout(timeout),
            EngineBackend::Session { session, .. } => session.set_read_timeout(timeout),
        }
    }

    fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.refresh(),
            EngineBackend::Session { session, .. } => {
                // `frame()` issues the live `tree` command and returns the tree
                // and PNG of that completed traversal; a pure `observe()` would
                // only replay the previous frame and can never start waiting.
                let observed = session.frame()?;
                if let Some(settle) = session.tree_settle_timeout() {
                    return Err(settle_timeout_error(
                        settle,
                        "observe",
                        session.last_frame_seq(),
                    ));
                }
                self.bind_observation(observed)
            }
        }
    }

    fn logs_since(&mut self, since: u64) -> Result<Vec<LogRecord>, BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.logs_since(since),
            EngineBackend::Session { session, .. } => {
                if !session.capabilities().logs {
                    return Err(BackendError::unsupported(
                        "logs",
                        "this session engine has no log-stream command",
                    ));
                }
                session.logs_since(since)
            }
        }
    }

    fn input(&mut self, action: &InputAction) -> Result<SessionObservation, BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.input(action),
            EngineBackend::Session { .. } => {
                let caps = match self {
                    EngineBackend::Session { session, .. } => session.capabilities(),
                    EngineBackend::Native(_) => unreachable!(),
                };
                // The action starts here: snapshot the frame the executor will
                // compare against, before any target-resolution traversal.
                if let EngineBackend::Session { session, .. } = self {
                    session.begin_input();
                }
                // Resolve the target first: a selector traversal is not the
                // action's frame and must not count as the action's progress.
                enum Target {
                    Text { tree: UiTree, node: UiNode },
                    Point(String, i32, i32),
                }
                let mut tap_target: Option<serde_json::Value> = None;
                match action {
                    InputAction::Tap { selector, x, y } => {
                        if !caps.tap {
                            return Err(BackendError::unsupported("input.tap", "no tap command"));
                        }
                        let target = if let (Some(text), true) = (
                            selector
                                .as_ref()
                                .and_then(|selector| {
                                    (selector.id.is_none()
                                        && selector.content_desc.is_none()
                                        && selector.index.is_none()
                                        && selector.bounds.is_none())
                                    .then_some(selector)
                                })
                                .and_then(|selector| selector.text.as_ref())
                                .and_then(|text| text.exact.clone()),
                            caps.tap_text,
                        ) {
                            let tree = self.resolve_input_tree()?;
                            let text_selector = Selector::by_text(text.clone());
                            let node = match tree.find_input_target(&text_selector) {
                                Some(node) => node.clone(),
                                None => {
                                    if let Some(offscreen) =
                                        tree.find_invisible(&text_selector)
                                    {
                                        return Err(BackendError::Failed {
                                            code: raydo_protocol::ErrorCode::ElementOffscreen,
                                            detail: format!(
                                                "text {text:?} matches only a node that is not visible to the user (bounds {}, visible_bounds {}); scroll it into view first",
                                                offscreen.bounds,
                                                offscreen.visible_bounds
                                                    .map_or_else(|| "<none>".to_string(), |b| b.to_string())
                                            ),
                                        });
                                    }
                                    return Err(BackendError::Failed {
                                        code: raydo_protocol::ErrorCode::ElementNotFound,
                                        detail: format!(
                                            "no node with text {text:?} in the live ART tree"
                                        ),
                                    });
                                }
                            };
                            Target::Text { tree, node }
                        } else {
                            let point = match (x, y) {
                                (Some(x), Some(y)) => (String::new(), *x, *y),
                                _ => {
                                    let selector = selector.as_ref().ok_or_else(|| {
                                        BackendError::Unsupported {
                                            capability: "input.tap".into(),
                                            detail: "tap needs a selector or explicit x/y".into(),
                                        }
                                    })?;
                                    self.point_for(selector)?
                                }
                            };
                            Target::Point(point.0, point.1, point.2)
                        };
                        let previous = self.current_frame_seq();
                        let selector_json = selector
                            .as_ref()
                            .map(|selector| serde_json::json!({"selector": selector.human()}));
                        tap_target = match (&target, &*self) {
                            (Target::Text { tree, node }, EngineBackend::Session { .. }) => {
                                let (cx, cy) = node.tap_point();
                                Some(raydo_protocol::ui::tap_target_json(
                                    selector_json.as_ref(),
                                    Some(node),
                                    Some(tree),
                                    cx,
                                    cy,
                                ))
                            }
                            (Target::Point(_, x, y), EngineBackend::Session { session, .. }) => {
                                let tree = session.bound_tree();
                                Some(raydo_protocol::ui::tap_target_json(
                                    selector_json.as_ref(),
                                    None,
                                    tree.as_ref(),
                                    *x,
                                    *y,
                                ))
                            }
                            (_, EngineBackend::Native(_)) => None,
                        };
                        match target {
                            Target::Text { node, .. } => {
                                let (x, y) = node.tap_point();
                                if let EngineBackend::Session { session, .. } = self {
                                    session.tap_in_window(&node.window, x, y)?;
                                }
                            }
                            Target::Point(window, x, y) => {
                                if let EngineBackend::Session { session, .. } = self {
                                    session.tap_in_window(&window, x, y)?;
                                }
                            }
                        }
                        if let (Some(target), EngineBackend::Session { session, .. }) =
                            (tap_target, &mut *self)
                        {
                            session.attach_input_target(target);
                        }
                        self.action_result(previous, action.kind())
                    }
                    InputAction::LongPress {
                        selector,
                        x,
                        y,
                        duration_ms,
                    } => {
                        if !caps.tap {
                            return Err(BackendError::unsupported(
                                "input.long_press",
                                "no tap/long-press command",
                            ));
                        }
                        let target = match (selector, x, y) {
                            (Some(selector), _, _) => self.point_for(selector)?,
                            (None, Some(x), Some(y)) => (String::new(), *x, *y),
                            _ => {
                                return Err(BackendError::Error {
                                    code: raydo_protocol::ErrorCode::InvalidArgument,
                                    detail: "long_press needs `selector` or both `x` and `y`"
                                        .to_string(),
                                })
                            }
                        };
                        let target_json = match &*self {
                            EngineBackend::Session { session, .. } => {
                                let tree = session.bound_tree();
                                Some(raydo_protocol::ui::tap_target_json(
                                    selector
                                        .as_ref()
                                        .map(|selector| serde_json::json!({"selector": selector.human()}))
                                        .as_ref(),
                                    None,
                                    tree.as_ref(),
                                    target.1,
                                    target.2,
                                ))
                            }
                            EngineBackend::Native(_) => None,
                        };
                        let previous = self.current_frame_seq();
                        if let EngineBackend::Session { session, .. } = &mut *self {
                            session.long_press(target.1, target.2, *duration_ms)?;
                            if let Some(target_json) = target_json {
                                session.attach_input_target(target_json);
                            }
                        }
                        self.action_result(previous, action.kind())
                    }
                    InputAction::Swipe {
                        from,
                        to,
                        duration_ms,
                        hold_ms,
                        fling,
                    } => {
                        if !caps.swipe {
                            return Err(BackendError::unsupported(
                                "input.swipe",
                                "this session engine has no swipe/scroll command",
                            ));
                        }
                        let previous = self.current_frame_seq();
                        if let EngineBackend::Session { session, .. } = self {
                            session.begin_input();
                            session.swipe(
                                (from.0 as f32, from.1 as f32),
                                (to.0 as f32, to.1 as f32),
                                *duration_ms,
                                *fling,
                                *hold_ms,
                            )?;
                        }
                        self.action_result(previous, action.kind())
                    }
                    InputAction::Type {
                        selector: _,
                        text,
                        clear,
                    } => {
                        if !caps.type_text {
                            return Err(BackendError::unsupported(
                                "input.type_text",
                                "the ART session protocol has no text-input command yet \
                                 (`type_text`); a scenario `type` step cannot run on this engine",
                            ));
                        }
                        let previous = self.current_frame_seq();
                        if let EngineBackend::Session { session, .. } = self {
                            if *clear {
                                session.clear_text()?;
                            }
                            if !text.is_empty() {
                                session.type_text(text)?;
                            }
                        }
                        self.action_result(previous, action.kind())
                    }
                    InputAction::Key(key) => {
                        if !caps.key {
                            return Err(BackendError::unsupported("input.key", "no key command"));
                        }
                        let previous = self.current_frame_seq();
                        if let EngineBackend::Session { session, .. } = self {
                            session.key(key_name(*key))?;
                        }
                        self.action_result(previous, action.kind())
                    }
                    InputAction::Back => {
                        if !caps.key {
                            return Err(BackendError::unsupported("input.back", "no key command"));
                        }
                        let previous = self.current_frame_seq();
                        if let EngineBackend::Session { session, .. } = self {
                            session.key("back")?;
                        }
                        self.action_result(previous, action.kind())
                    }
                    InputAction::Rotate(orientation) => {
                        if !caps.rotate {
                            return Err(BackendError::unsupported(
                                "input.rotate",
                                "this session engine has no display-rotation command",
                            ));
                        }
                        // Portrait -> rotation 0, landscape -> 1. A Reverse
                        // variant would be 2/3; the scenario schema has only
                        // the two named orientations (the same pair the Rust VM
                        // maps to its own relaunch codes).
                        let rotation = match orientation {
                            raydo_protocol::commands::Orientation::Portrait => 0u8,
                            raydo_protocol::commands::Orientation::Landscape => 1u8,
                        };
                        let previous = self.current_frame_seq();
                        if let EngineBackend::Session { session, .. } = self {
                            session.rotate(rotation)?;
                        }
                        self.action_result(previous, action.kind())
                    }
                }
            }
        }
    }

    fn display_size(&self) -> Option<(u32, u32)> {
        match self {
            EngineBackend::Native(backend) => backend.display_size(),
            EngineBackend::Session { session, .. } => session.display_size(),
        }
    }


    fn scroll_until(
        &mut self,
        selector: &Selector,
        from: (f32, f32),
        to: (f32, f32),
        duration_ms: u64,
        fling: bool,
        max_attempts: usize,
    ) -> Result<(raydo_verify::backend::ScrollUntilReport, SessionObservation), BackendError> {
        match self {
            EngineBackend::Native(backend) => {
                backend.scroll_until(selector, from, to, duration_ms, fling, max_attempts)
            }
            EngineBackend::Session { .. } => {
                let caps = match self {
                    EngineBackend::Session { session, .. } => session.capabilities(),
                    EngineBackend::Native(_) => unreachable!(),
                };
                if !caps.swipe {
                    return Err(BackendError::unsupported(
                        "input.swipe",
                        "this session engine has no swipe/scroll command",
                    ));
                }
                let previous = self.current_frame_seq();
                let report = if let EngineBackend::Session { session, .. } = self {
                    session.begin_input();
                    session.scroll_until(selector, from, to, duration_ms, fling, max_attempts)?
                } else {
                    unreachable!()
                };
                // The search's last traversal is the action's frame: bind it and
                // attach the delivery record so the step reports `handled` too.
                let observation = self.action_result(previous, "scroll_until")?;
                Ok((
                    raydo_verify::backend::ScrollUntilReport {
                        attempts: report.attempts,
                        frame_seq: report.frame_seq,
                    },
                    observation,
                ))
            }
        }
    }

    fn reset(&mut self, _scope: ResetScope) -> Result<(), BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.reset(_scope),
            EngineBackend::Session { session, .. } => {
                if !session.capabilities().reset {
                    return Err(BackendError::unsupported("reset", "no reset command"));
                }
                session.reset(_scope)?;
                if let Some(settle) = session.tree_settle_timeout() {
                    return Err(settle_timeout_error(
                        settle,
                        "reset",
                        session.last_frame_seq(),
                    ));
                }
                Ok(())
            }
        }
    }

    fn configure(&mut self, change: &EnvironmentChange) -> Result<(), BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.configure(change),
            EngineBackend::Session { session, .. } => session.configure(change),
        }
    }

    fn screen_record(&mut self, request: serde_json::Value) -> Result<serde_json::Value, BackendError> {
        match self {
            EngineBackend::Native(_) => Err(BackendError::unsupported(
                "recording",
                "the Rust VM backend cannot record the screen",
            )),
            EngineBackend::Session { session, .. } => session.screen_record(request),
        }
    }

    fn service_ctl(
        &mut self,
        request: &raydo_verify::backend::ServiceCtlRequest,
    ) -> Result<serde_json::Value, BackendError> {
        match self {
            // The Rust VM has no service table at all: a structured refusal, not
            // a silent no-op (ADR-0029 item 4).
            EngineBackend::Native(_) => Err(BackendError::unsupported(
                "services",
                format!(
                    "the Rust VM backend has no service modules (asked for `{}`)",
                    request.kind()
                ),
            )),
            EngineBackend::Session { session, .. } => {
                if !session.capabilities().services {
                    return Err(BackendError::unsupported(
                        "services",
                        format!(
                            "this engine has no `services` command (asked for `{}`)",
                            request.kind()
                        ),
                    ));
                }
                session.service_op(request.to_json())
            }
        }
    }

    /// METRO3: the relay-level host-loopback opt-in (`raydo-netd hostport add PORT`),
    /// applied to every session the relay attaches. Only the ART engine has a
    /// network relay; the Rust VM has no session network at all.
    fn expose_host_port(&mut self, port: u16) -> Result<serde_json::Value, BackendError> {
        match self {
            EngineBackend::Native(_) => Err(BackendError::unsupported(
                "environment",
                format!("the Rust VM backend has no session network (asked to open host port {port})"),
            )),
            EngineBackend::Session { .. } => {
                let relay_error = |error: String| BackendError::Failed {
                    code: raydo_protocol::ErrorCode::NetworkUnavailable,
                    detail: format!(
                        "could not open host port {port} on the network relay: {error} \
                         (the `network` module needs the pinned pasta: `raydo doctor`)"
                    ),
                };
                let mut client = raydo_netd::client::Client::ensure_up()
                    .map_err(|error| relay_error(format!("{:?}: {}", error.code, error.message)))?;
                let status = client
                    .host_port(port, true, None)
                    .map_err(|error| relay_error(format!("{:?}: {}", error.code, error.message)))?;
                Ok(serde_json::json!({
                    "port": port,
                    "host_ports": status.host_ports,
                }))
            }
        }
    }

    fn capture(&mut self) -> Result<SessionObservation, BackendError> {
        match self {
            EngineBackend::Native(backend) => backend.capture(),
            EngineBackend::Session { .. } => {
                let caps = match self {
                    EngineBackend::Session { session, .. } => session.capabilities(),
                    EngineBackend::Native(_) => unreachable!(),
                };
                if !caps.screenshot {
                    return Err(BackendError::unsupported(
                        "screenshot",
                        "no screenshot command",
                    ));
                }
                let previous = self.current_frame_seq();
                let observed = match self {
                    EngineBackend::Session { session, .. } => session.capture()?,
                    EngineBackend::Native(_) => unreachable!(),
                };
                if let EngineBackend::Session { session, .. } = self {
                    if let Some(settle) = session.tree_settle_timeout() {
                        return Err(settle_timeout_error(
                            settle,
                            "capture",
                            observed.frame_seq(),
                        ));
                    }
                }
                if observed.frame_seq() <= previous || !observed.frame.is_fresh() {
                    return Err(stale_frame(previous, observed.frame_seq(), "capture"));
                }
                self.bind_observation(observed)
            }
        }
    }

    fn set_settle_timeout(&mut self, timeout_ms: Option<u64>) {
        match self {
            EngineBackend::Native(_) => {}
            EngineBackend::Session { session, .. } => session.set_settle_timeout(timeout_ms),
        }
    }
}

/// True when a fresh input traversal found no guest sample newer than the last
/// one: the screen has not changed since that sample, so the bound tree is current.
fn is_no_fresh_tree(error: &BackendError) -> bool {
    matches!(
        error,
        BackendError::Protocol { details: Some(details), .. }
            if details.get("art_code").and_then(serde_json::Value::as_str) == Some("NO_FRESH_TREE")
    )
}

/// P12b: a strict settle deadline elapsed during a verifier step.
///
/// The MCP/session path answers a timeout with the latest tree and
/// `settled:false` so an agent can still see the screen; `verify` must not
/// assert on that transient state. Keep the guest's settle reason, the
/// animating flag and the latest frame sequence in the step evidence.
fn settle_timeout_error(settle: serde_json::Value, context: &str, frame_seq: u64) -> BackendError {
    let reason = settle
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("the guest reported pending UI work");
    let animating = settle
        .get("animating")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let infinite_animators = settle
        .get("infinite_animators")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let active_view_animations = settle
        .get("active_view_animations")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    let changing_regions = settle
        .get("changing_regions")
        .cloned()
        .unwrap_or_else(|| serde_json::json!([]));
    BackendError::Protocol {
        code: ErrorCode::Timeout,
        detail: format!(
            "{context}: strict settle timed out ({reason}); the step is a non-pass because the \
             screen was still changing when the deadline elapsed"
        ),
        hint: Some(
            "settle_timeout_ms changes only the deadline. In verify, a timed-out settle is a \
             TIMEOUT failure and never a pass. A screen whose pixels keep moving can be read \
             on its content-stable tree with `settle: content` on the step (the UI tree's \
             text, nodes and state stop changing even while the pixels keep moving); tree/text \
             assertions and `wait_for` accept it too, and `wait_for`/`assert_*` fall back to it \
             by default. For framework animations `animations: off` stops the animator scale; it \
             does not stop app-driven loops (React Native `Animated`, custom update-listener \
             animators), where `settle: content` is the honest rule. The latest tree/frame is \
             kept in the step evidence."
                .to_string(),
        ),
        details: Some(serde_json::json!({
            "settle": settle,
            "reason": reason,
            "animating": animating,
            "infinite_animators": infinite_animators,
            "active_view_animations": active_view_animations,
            "changing_regions": changing_regions,
            "frame_seq": frame_seq,
            "context": context,
        })),
    }
}

impl Drop for EngineBackend {
    fn drop(&mut self) {
        // The teardown guarantee: close the session and confirm the process
        // tree is gone. A failure here cannot be returned from `drop`; the
        // engine has already refused to report clean.
        let _ = self.teardown();
    }
}

/// Symbolic key name for a protocol [`KeyName`].
pub const fn key_name(key: KeyName) -> &'static str {
    match key {
        KeyName::Back => "back",
        KeyName::Home => "home",
        KeyName::Enter => "enter",
        KeyName::Tab => "tab",
        KeyName::Delete => "delete",
        KeyName::Escape => "escape",
        KeyName::VolumeUp => "volume_up",
        KeyName::VolumeDown => "volume_down",
        KeyName::Power => "power",
        KeyName::Menu => "menu",
        KeyName::DpadUp => "dpad_up",
        KeyName::DpadDown => "dpad_down",
        KeyName::DpadLeft => "dpad_left",
        KeyName::DpadRight => "dpad_right",
    }
}

/// Android keycode for a symbolic key name (the ART protocol takes integers).
pub fn key_code(key: &str) -> i32 {
    match key {
        "back" => 4,
        "home" => 3,
        "enter" => 66,
        "tab" => 61,
        "delete" => 67,
        "escape" => 111,
        "volume_up" => 24,
        "volume_down" => 25,
        "power" => 26,
        "menu" => 82,
        "dpad_up" => 19,
        "dpad_down" => 20,
        "dpad_left" => 21,
        "dpad_right" => 22,
        _ => -1,
    }
}

/// Build a protocol [`UiTree`] from the ART session's JSON View tree.
///
/// The ART tree is the guest's own hierarchy (`class`, `id`, `text`, `bounds`,
/// `clickable`, `visibility`, children). Nothing is added or inferred beyond
/// what the guest reported; an id is copied verbatim into `resource_id`.
pub fn ui_tree_from_json(
    package: &str,
    frame: FrameMeta,
    value: &serde_json::Value,
) -> Result<UiTree, BackendError> {
    let nodes = value
        .get("nodes")
        .and_then(|nodes| nodes.as_array())
        .ok_or_else(|| BackendError::Unsupported {
            capability: "ui.tree".into(),
            detail: "the ART session reply has no `nodes` array".into(),
        })?;
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        out.push(ui_node_from_json(node, 0));
    }
    let mut tree = UiTree::new(frame, package.to_string(), out);
    tree.truncated = value
        .get("truncated")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    // LAYER1: apply the AOSP layer policy to the guest's window facts and tag
    // every node with its window. The guest sends insertion order + raw
    // `LayoutParams.type`/flags; the host owns the one layer table
    // (`raydo_wm::layers::policy_layer`), so the reply's z order, the tree order
    // and C1's placement cannot drift (D1/D3).
    let covers = window_covers_from_json(value);
    tree.windows = windows_from_json(value);
    apply_window_tags(&mut tree);
    apply_window_occlusion(&mut tree, &covers);
    Ok(tree)
}

fn window_covers_from_json(
    value: &serde_json::Value,
) -> std::collections::HashMap<String, Vec<Bounds>> {
    let mut out = std::collections::HashMap::new();
    let Some(rows) = value.get("windows").and_then(|v| v.as_array()) else {
        return out;
    };
    for row in rows {
        let Some(label) = row.get("window").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(list) = row.get("covers").and_then(|v| v.as_array()) else {
            continue;
        };
        let covers: Vec<Bounds> = list
            .iter()
            .filter_map(|v| {
                let text = v.as_str()?;
                parse_bounds(text).filter(|b| b.width() > 0 && b.height() > 0)
            })
            .collect();
        if !covers.is_empty() {
            out.entry(label.to_string())
                .or_insert_with(Vec::new)
                .extend(covers);
        }
    }
    out
}

/// Parse the probe's `windows:[{z,window,id,type,focus,touch,bounds,parent}]`
/// block into protocol [`WindowInfo`] rows, **ordered by the AOSP layer policy**
/// (bottom first).
///
/// A probe without the block yields no rows; its nodes keep their `window`
/// label, which is the pre-LAYER1 reply shape. A `type` the table does not know
/// is reported as `TYPE_<n>` / kind `unknown`, never merged into the app band.
fn windows_from_json(value: &serde_json::Value) -> Vec<raydo_protocol::ui::WindowInfo> {
    use raydo_protocol::ui::WindowInfo;
    use raydo_wm::layers::{policy_layer, sub_window_layer, type_name, WindowKind};
    let Some(rows) = value.get("windows").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    struct Raw {
        info: WindowInfo,
        layer: i32,
        seq: i64,
        sublayer: i32,
        is_sub: bool,
        pinned: bool,
        parent: String,
        token: Option<String>,
    }
    let mut raw = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let label = row
            .get("window")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let type_ = row.get("type").and_then(|v| v.as_i64());
        let kind = type_
            .map(|t| WindowKind::of(t as i32))
            .unwrap_or(WindowKind::Unknown);
        let type_text = match type_ {
            Some(t) => type_name(t as i32)
                .map(str::to_string)
                .unwrap_or_else(|| format!("TYPE_{t}")),
            None => String::new(),
        };
        let seq = row
            .get("z")
            .and_then(|v| v.as_i64())
            .unwrap_or(index as i64);
        let mut info = WindowInfo::new(0);
        info.id = row
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        info.label = label.clone();
        info.type_name = type_text;
        info.kind = if type_.is_some() {
            kind.name().to_string()
        } else {
            String::new()
        };
        info.focus = row.get("focus").and_then(|v| v.as_bool()).unwrap_or(false);
        info.touchable = row.get("touch").and_then(|v| v.as_bool()).unwrap_or(false);
        info.renderer_fallback = row
            .get("hw_fallback")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        info.render_nodes = row
            .get("render_nodes")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        info.bounds = row
            .get("bounds")
            .and_then(|v| v.as_str())
            .and_then(parse_bounds);
        let is_sub = kind.is_sub_window();
        raw.push(Raw {
            layer: type_
                .map(|t| policy_layer(t as i32, false))
                .unwrap_or(raydo_wm::layers::APPLICATION_LAYER),
            sublayer: type_.map(|t| sub_window_layer(t as i32)).unwrap_or(0),
            parent: row
                .get("parent")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            is_sub,
            pinned: row
                .get("pinned")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            seq,
            token: row
                .get("token")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            info,
        });
    }
    // Top-level windows by (policy layer, picture-in-picture above the other
    // tasks, creation order), with the base window
    // of an activity below the other windows of that activity, as in
    // `WindowManager::raise_above_base`; a sub-window is
    // placed next to its parent at its own sub-layer, exactly as
    // `WindowLayerStack::ordered` does from the WMS records.
    let mut top: Vec<usize> = (0..raw.len()).filter(|i| !raw[*i].is_sub).collect();
    top.sort_by_key(|i| {
        let row = &raw[*i];
        let base = raw.iter().find(|base| {
            base.info.type_name == "TYPE_BASE_APPLICATION"
                && row.info.type_name != base.info.type_name
                && row.layer == base.layer
                && row.token.is_some()
                && row.token == base.token
                && row.seq < base.seq
        });
        (
            row.layer,
            row.pinned,
            base.map_or(row.seq, |base| base.seq),
            base.is_some(),
            row.seq,
        )
    });
    let mut subs: Vec<usize> = (0..raw.len()).filter(|i| raw[*i].is_sub).collect();
    subs.sort_by_key(|i| (raw[*i].sublayer, raw[*i].seq));
    let mut order = Vec::with_capacity(raw.len());
    for i in &top {
        for s in &subs {
            if raw[*s].parent == raw[*i].info.label && raw[*s].sublayer < 0 {
                order.push(*s);
            }
        }
        order.push(*i);
        for s in &subs {
            if raw[*s].parent == raw[*i].info.label && raw[*s].sublayer >= 0 {
                order.push(*s);
            }
        }
    }
    let known: Vec<&str> = top.iter().map(|i| raw[*i].info.label.as_str()).collect();
    for s in subs {
        if !known.contains(&raw[s].parent.as_str()) {
            order.push(s);
        }
    }
    // A label that appeared twice (a guest that reuses a title) is still one
    // row per root: the z index is the row's own position.
    let mut out = Vec::with_capacity(order.len());
    for (z, i) in order.into_iter().enumerate() {
        let mut info = raw[i].info.clone();
        info.z = z as i64;
        out.push(info);
    }
    out
}

/// Tag every node with its window's id/type/kind/z and put the roots in window
/// z order (bottom first). Nodes whose label has no window row are untouched.
fn apply_window_tags(tree: &mut UiTree) {
    use std::collections::HashMap;
    if tree.windows.is_empty() {
        return;
    }
    let by_label: HashMap<String, (String, String, String, i64)> = tree
        .windows
        .iter()
        .map(|w| {
            (
                w.label.clone(),
                (w.id.clone(), w.type_name.clone(), w.kind.clone(), w.z),
            )
        })
        .collect();
    // A single-window probe may leave `window` empty on the nodes; the one row
    // is then the owner.
    let single = (tree.windows.len() == 1).then(|| tree.windows[0].clone());
    fn tag(
        node: &mut UiNode,
        by_label: &HashMap<String, (String, String, String, i64)>,
        single: Option<&raydo_protocol::ui::WindowInfo>,
    ) {
        let found = by_label
            .get(&node.window)
            .cloned()
            .or_else(|| single.map(|w| (w.id.clone(), w.type_name.clone(), w.kind.clone(), w.z)));
        if let Some((id, type_name, kind, z)) = found {
            node.window_id = id;
            node.window_type = type_name;
            node.window_kind = kind;
            node.window_z = Some(z);
        }
        for child in &mut node.children {
            tag(child, by_label, single);
        }
    }
    for node in &mut tree.nodes {
        tag(node, &by_label, single.as_ref());
    }
    tree.nodes.sort_by_key(|node| {
        if node.window.is_empty() && single.is_some() {
            node.window_z.unwrap_or(0)
        } else {
            by_label
                .get(&node.window)
                .map(|(_, _, _, z)| *z)
                .unwrap_or(i64::MAX)
        }
    });
}

fn apply_window_occlusion(
    tree: &mut UiTree,
    covers: &std::collections::HashMap<String, Vec<Bounds>>,
) {
    if covers.is_empty() || tree.windows.len() < 2 {
        return;
    }
    let mut covers_by_z: std::collections::HashMap<i64, Vec<Bounds>> =
        std::collections::HashMap::new();
    for window in &tree.windows {
        if let Some(list) = covers.get(&window.label) {
            covers_by_z
                .entry(window.z)
                .or_insert_with(Vec::new)
                .extend(list.iter().copied());
        }
    }
    fn contains(outer: Bounds, inner: Bounds) -> bool {
        outer.left() <= inner.left()
            && outer.top() <= inner.top()
            && outer.right() >= inner.right()
            && outer.bottom() >= inner.bottom()
    }
    fn mark(node: &mut UiNode, covers_by_z: &std::collections::HashMap<i64, Vec<Bounds>>) {
        if node.visible && !node.occluded {
            if let Some(z) = node.window_z {
                let target = node.visible_bounds.unwrap_or(node.bounds);
                let covered = covers_by_z.iter().any(|(other_z, rects)| {
                    *other_z > z && rects.iter().any(|rect| contains(*rect, target))
                });
                if covered {
                    node.occluded = true;
                }
            }
        }
        for child in &mut node.children {
            mark(child, covers_by_z);
        }
    }
    for node in &mut tree.nodes {
        mark(node, &covers_by_z);
    }
}

fn ui_node_from_json(value: &serde_json::Value, depth: usize) -> UiNode {
    let id = format!(
        "n{depth}_{}",
        value.get("id").and_then(|v| v.as_str()).unwrap_or("")
    );
    let class = value
        .get("class")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // Prefer display-space bounds: W17 measured every failing bounds case as a
    // constant +128 px y delta (the status-bar inset) because the probe's
    // `bounds` is window-local while the reference scenarios are screen-space.
    // `bounds_on_screen` is the same node's stock `getLocationOnScreen()`; a
    // probe that predates the field falls back to the window-local `bounds`.
    let bounds = value
        .get("bounds_on_screen")
        .or_else(|| value.get("bounds"))
        .and_then(|v| v.as_str())
        .and_then(parse_bounds)
        .unwrap_or_else(|| Bounds::new(0, 0, 0, 0));
    let visibility = value
        .get("visibility")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    // User-visible, per the framework's own `isVisibleToUser()` semantics: the
    // probe computes it (shown + clipped global visible rect non-empty) and the
    // host copies it verbatim. A probe that predates the field falls back to the
    // old `visibility == VISIBLE` reading, which never claims more than it knew.
    let visible = value
        .get("visible")
        .and_then(|v| v.as_bool())
        .unwrap_or(visibility == 0);
    let visible_bounds = value
        .get("visible_bounds")
        .and_then(|v| v.as_str())
        .and_then(parse_bounds)
        .filter(|bounds| bounds.is_valid() && bounds.width() > 0 && bounds.height() > 0);
    let resource_id = value
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let mut node = UiNode::new(id, class, bounds)
        .with_resource_id(resource_id)
        .with_text(value.get("text").and_then(|v| v.as_str()).unwrap_or(""));
    node.test_id = value
        .get("test_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    node.hint = value
        .get("hint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    node.content_desc = value
        .get("content_description")
        .or_else(|| value.get("content_desc"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    node.checked = value
        .get("checked")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    node.selected = value
        .get("selected")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    node.r#virtual = value
        .get("virtual")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    node.webview = value
        .get("webview")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // AccessibilityNodeInfo.isPassword(): the probe reports it and the platform
    // does not redact the text, so the flag is what lets an input verb mask the
    // characters it types.
    node.password = value
        .get("password")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    node.scrollable = value
        .get("scrollable")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    node.clickable = value
        .get("clickable")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    node.visible = visible;
    node.occluded = value
        .get("occluded")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !node.password {
        if let Some(boxes) = value.get("text_boxes").and_then(|v| v.as_array()) {
            let mut paragraphs = 0usize;
            let mut links = 0usize;
            for item in boxes {
                let Some(kind) = item.get("kind").and_then(|v| v.as_str()) else {
                    continue;
                };
                if kind != "paragraph" && kind != "link" {
                    continue;
                }
                if kind == "paragraph" {
                    if paragraphs >= 64 {
                        continue;
                    }
                } else if links >= 64 {
                    continue;
                }
                let Some(bounds) = item
                    .get("bounds")
                    .and_then(|v| {
                        v.as_str()
                            .and_then(parse_bounds)
                            .or_else(|| {
                                v.as_array().and_then(|raw| {
                                    let nums: Vec<i32> = raw
                                        .iter()
                                        .filter_map(|n| n.as_i64().and_then(|n| i32::try_from(n).ok()))
                                        .collect();
                                    (nums.len() == 4).then(|| Bounds::new(
                                        nums[0], nums[1], nums[2], nums[3],
                                    ))
                                })
                            })
                    })
                    .filter(|b| b.is_valid() && b.width() > 0 && b.height() > 0)
                else {
                    continue;
                };
                let text = item
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let url = item
                    .get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if kind == "paragraph" {
                    paragraphs += 1;
                } else {
                    links += 1;
                }
                node.text_boxes.push(TextLayoutBox {
                    kind: kind.to_string(),
                    bounds,
                    text,
                    url,
                });
            }
        }
    }
    node.visible_bounds = visible_bounds;
    node.enabled = value
        .get("enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    node.focused = value
        .get("focused")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    node.package = value
        .get("package")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if let Some(children) = value.get("children").and_then(|v| v.as_array()) {
        for child in children {
            node.children.push(ui_node_from_json(child, depth + 1));
        }
    }
    node.window = value
        .get("window")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    node
}

/// `[l,t][r,b]` as protocol bounds.
pub(crate) fn parse_bounds(text: &str) -> Option<Bounds> {
    let cleaned = text
        .trim()
        .trim_start_matches('[')
        .replace("][", ",")
        .trim_end_matches(']')
        .replace(['[', ']'], "");
    let parts: Vec<i32> = cleaned
        .split(',')
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    (parts.len() == 4).then(|| Bounds::new(parts[0], parts[1], parts[2], parts[3]))
}

/// Downgrade a serialized `pass` verdict that came from preview output.
///
/// Returns `true` when the verdict was changed. This is the JSON half of
/// [`enforce_mode`]: the CLI writes the annotated verdict, so both the typed
/// verdict and the evidence file carry the same decision.
pub fn preview_downgrade(verdict: &mut serde_json::Value) -> bool {
    if verdict.get("verdict").and_then(|v| v.as_str()) != Some("pass") {
        return false;
    }
    let error = serde_json::json!({
        "code": "UNSUPPORTED_BACKEND",
        "message": "preview output (mode: preview) is not a real verification",
        "details": {"capability": "mode.live", "mode": "preview"},
    });
    if let Some(object) = verdict.as_object_mut() {
        object.insert("verdict".to_string(), serde_json::json!("unsupported"));
        object.insert(
            "failure".to_string(),
            serde_json::json!({
                "code": "UNSUPPORTED_BACKEND",
                "summary": "preview output never counts as a pass",
                "error": error,
            }),
        );
        object.insert("mode".to_string(), serde_json::json!("preview"));
        let note = "mode: preview — offline-rendered output never counts as a passing real \
                    verification; run the same scenario on a live engine";
        let notes = object
            .entry("notes".to_string())
            .or_insert_with(|| serde_json::json!([]));
        if let Some(notes) = notes.as_array_mut() {
            notes.push(serde_json::json!(note));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use raydo_protocol::ui::Bounds;

    #[test]
    fn engine_parse_is_exact() {
        assert_eq!(Engine::parse("rust-vm"), Some(Engine::RustVm));
        assert_eq!(Engine::parse("art"), Some(Engine::Art));
        assert_eq!(Engine::parse("ART"), None);
        assert_eq!(Engine::parse("native"), None);
    }

    #[test]
    fn missing_capabilities_are_named() {
        let caps = SessionCapabilities {
            launch: true,
            tree: true,
            screenshot: true,
            tap: true,
            reset: true,
            close: true,
            ..SessionCapabilities::default()
        };
        assert_eq!(
            caps.missing(),
            vec![
                "tap_text",
                "swipe",
                "type_text",
                "key",
                "rotate",
                "logs",
                "environment",
                // ADR-0029 item 4: a session without the `services` command
                // cannot run a `service_ctl` step.
                "service_ctl",
                "crash_reports"
            ]
        );
        assert!(!caps.to_protocol().environment);
        assert!(!caps.to_protocol().services);
        assert!(caps.to_protocol().input);
    }

    #[test]
    fn art_bounds_parse() {
        let bounds = parse_bounds("[42,317][63,368]").unwrap();
        assert_eq!(bounds, Bounds::new(42, 317, 63, 368));
    }

    #[test]
    fn ui_tree_keeps_guest_facts() {
        let value = serde_json::json!({
            "nodes": [{
                "class": "android.widget.TextView",
                "id": "dev.acos.fixtures.counter:id/count",
                "text": "0",
                "bounds": "[42,317][63,368]",
                "clickable": false,
                "visibility": 0,
                "children": [{
                    "class": "android.widget.Button",
                    "id": "dev.acos.fixtures.counter:id/inc",
                    "text": "Increment",
                    "bounds": "[42,368][273,494]",
                    "clickable": true,
                    "visibility": 0
                }]
            }]
        });
        let frame = FrameMeta::new(1, "2026-11-11T00:00:00Z", "req", 1080, 2400, 420, "h", true);
        let tree = ui_tree_from_json("dev.acos.fixtures.counter", frame, &value).unwrap();
        let count = tree
            .find_one(&Selector {
                id: Some("count".into()),
                ..Selector::default()
            })
            .expect("count node");
        assert_eq!(count.text, "0");
        assert_eq!(count.bounds, Bounds::new(42, 317, 63, 368));
        assert!(count.visible);
        let inc = tree
            .find_one(&Selector::by_text("Increment"))
            .expect("inc node");
        assert!(inc.clickable);
    }

    #[test]
    fn ui_tree_carries_the_virtual_page_marker() {
        let value = serde_json::json!({
            "nodes": [{
                "class": "android.webkit.WebView",
                "webview": true,
                "bounds": "[0,0][1080,2400]",
                "visibility": 0,
                "children": [{
                    "class": "android.widget.TextView",
                    "text": "Page",
                    "virtual": true,
                    "bounds": "[0,0][1080,100]",
                    "visibility": 0
                }, {
                    "class": "android.widget.TextView",
                    "text": "Native",
                    "bounds": "[0,100][1080,200]",
                    "visibility": 0
                }]
            }]
        });
        let frame = FrameMeta::new(1, "2026-11-11T00:00:00Z", "req", 1080, 2400, 420, "h", true);
        let tree = ui_tree_from_json("app", frame, &value).unwrap();
        assert!(tree.nodes[0].webview);
        let children = &tree.nodes[0].children;
        assert!(children[0].r#virtual);
        assert!(!children[1].r#virtual);
        let wire = serde_json::to_value(&tree).unwrap();
        assert_eq!(wire["nodes"][0]["webview"], serde_json::json!(true));
        assert_eq!(wire["nodes"][0]["children"][0]["virtual"], serde_json::json!(true));
        assert!(wire["nodes"][0]["children"][1].get("virtual").is_none());
        assert!(wire["nodes"][0]["children"][1].get("webview").is_none());
    }

    #[test]
    fn ui_tree_parses_text_boxes_caps_them_and_drops_password_boxes() {
        let boxes: Vec<serde_json::Value> = (0..70)
            .flat_map(|i| {
                [
                    serde_json::json!({
                        "kind": "paragraph",
                        "bounds": format!("[0,{i}][100,{}]", i + 10),
                        "text": format!("paragraph {i}")
                    }),
                    serde_json::json!({
                        "kind": "link",
                        "bounds": format!("[0,{i}][100,{}]", i + 10),
                        "text": format!("link {i}"),
                        "url": "https://example.com"
                    }),
                ]
            })
            .collect();
        let value = serde_json::json!({
            "nodes": [{
                "class": "android.widget.TextView",
                "text": "Long",
                "bounds": "[0,0][100,2000]",
                "visibility": 0,
                "text_boxes": boxes,
                "children": []
            }, {
                "class": "android.widget.EditText",
                "text": "secret",
                "password": true,
                "bounds": "[0,2000][100,2100]",
                "visibility": 0,
                "text_boxes": [{
                    "kind": "paragraph",
                    "bounds": "[0,2000][100,2100]",
                    "text": "secret"
                }],
                "children": []
            }]
        });
        let frame = FrameMeta::new(1, "2026-11-11T00:00:00Z", "req", 1080, 2400, 420, "h", true);
        let tree = ui_tree_from_json("app", frame, &value).unwrap();
        let boxes = &tree.nodes[0].text_boxes;
        assert_eq!(boxes.len(), 128);
        assert_eq!(boxes[0].kind, "paragraph");
        assert_eq!(boxes[1].kind, "link");
        assert_eq!(boxes[1].url, "https://example.com");
        assert_eq!(boxes[1].bounds, Bounds::new(0, 0, 100, 10));
        assert!(tree.nodes[1].text_boxes.is_empty());
    }

    #[test]
    fn ui_tree_parses_react_test_id_only_when_present() {
        let value = serde_json::json!({
            "nodes": [{
                "class": "android.widget.Button",
                "test_id": "hello-button",
                "text": "Increment",
                "bounds": "[0,0][100,100]",
                "visibility": 0
            }, {
                "class": "android.widget.TextView",
                "text": "Plain",
                "bounds": "[0,100][100,200]",
                "visibility": 0
            }]
        });
        let frame = FrameMeta::new(1, "2026-11-11T00:00:00Z", "req", 1080, 2400, 420, "h", true);
        let tree = ui_tree_from_json("app", frame, &value).unwrap();
        assert_eq!(tree.nodes[0].test_id, "hello-button");
        assert!(tree.nodes[1].test_id.is_empty());
        let wire = serde_json::to_value(&tree).unwrap();
        assert_eq!(wire["nodes"][0]["test_id"], serde_json::json!("hello-button"));
        assert!(wire["nodes"][1].get("test_id").is_none());
    }

    #[test]
    fn ui_tree_prefers_screen_bounds_and_carries_hint_and_state() {
        let value = serde_json::json!({
            "nodes": [{
                "class": "android.widget.EditText",
                "id": "dev.acos.fixtures.form:id/name",
                "text": "",
                "hint": "Name",
                "content_description": "player-name",
                "bounds": "[42,189][1038,307]",
                "bounds_on_screen": "[42,317][1038,435]",
                "checked": true,
                "selected": true,
                "visibility": 0
            }]
        });
        let frame = FrameMeta::new(1, "2026-11-11T00:00:00Z", "req", 1080, 2400, 420, "h", true);
        let tree = ui_tree_from_json("dev.acos.fixtures.form", frame, &value).unwrap();
        let node = tree
            .find_one(&Selector {
                hint: Some(raydo_protocol::TextMatch::exact("Name")),
                ..Selector::default()
            })
            .expect("hint selector finds the EditText");
        assert_eq!(node.hint, "Name");
        assert_eq!(node.content_desc, "player-name");
        assert_eq!(node.bounds, Bounds::new(42, 317, 1038, 435));
        assert!(node.checked);
        assert!(node.selected);
        // Selector text also matches a hint, and content-desc selectors work.
        assert!(tree.find_one(&Selector::by_text("Name")).is_some());
        assert!(tree
            .find_one(&Selector {
                content_desc: Some(raydo_protocol::TextMatch::exact("player-name")),
                ..Selector::default()
            })
            .is_some());
    }

    #[test]
    fn edittext_fields_match_the_platforms_accessibility_node_info() {
        // TREE1: the mapping a real Android AccessibilityNodeInfo produces (and
        // `uiautomator dump` prints), verified against a moto g35 (Android 15)
        // dump of RefApp's search field:
        //   <node text="猫, ねこ, neko..." ... class="android.widget.EditText"
        //         content-desc="Search the dictionary" ... />
        // i.e. text = getText() ?: getHint() (TextView.getTextForAccessibility),
        // content-desc = getContentDescription(), hint = getHintText().
        let value = serde_json::json!({
            "nodes": [
                {
                    // RN TextInput: no typed text, a placeholder and an
                    // accessibilityLabel (ReactAccessibilityDelegate).
                    "class": "android.widget.EditText",
                    "text": "猫, ねこ, neko...",
                    "hint": "猫, ねこ, neko...",
                    "content_description": "Search the dictionary",
                    "password": false,
                    "bounds": "[180,336][983,446]",
                    "visibility": 0
                },
                {
                    // EditText with typed text AND a hint: the node text is the
                    // text, the hint stays a separate field.
                    "class": "android.widget.EditText",
                    "text": "Ada",
                    "hint": "Name",
                    "content_description": "",
                    "bounds": "[42,317][1038,435]",
                    "visibility": 0
                },
                {
                    // A password-typed field: AOSP API 34 TextView sets the node
                    // text unconditionally (getTextForAccessibility) and only
                    // FLAGS the node with setPassword(true) -- a device exposes the
                    // characters and the flag. Raydo mirrors that instead of
                    // inventing a redacted tree the platform never produces.
                    "class": "android.widget.EditText",
                    "text": "s3cret",
                    "hint": "Paste your token",
                    "content_description": "",
                    "password": true,
                    "bounds": "[42,435][1038,553]",
                    "visibility": 0
                },
                {
                    // Plain widgets are unchanged: a TextView's text, a Button's
                    // text with its content description.
                    "class": "android.widget.TextView",
                    "text": "Recently looked up",
                    "hint": "",
                    "content_description": "",
                    "bounds": "[58,1343][1025,1398]",
                    "visibility": 0
                },
                {
                    "class": "android.widget.Button",
                    "text": "Skip",
                    "hint": "",
                    "content_description": "Skip onboarding",
                    "bounds": "[498,2163][582,2216]",
                    "visibility": 0
                }
            ]
        });
        let frame = FrameMeta::new(1, "2026-11-11T00:00:00Z", "req", 1080, 2400, 400, "h", true);
        let tree = ui_tree_from_json("com.refapp", frame, &value).unwrap();

        let search = tree
            .find_one(&Selector {
                content_desc: Some(raydo_protocol::TextMatch::exact(
                    "Search the dictionary",
                )),
                ..Selector::default()
            })
            .expect("the RN accessibilityLabel is the node's content description");
        assert_eq!(search.text, "猫, ねこ, neko...");
        assert_eq!(search.hint, "猫, ねこ, neko...");

        let name = tree
            .find_one(&Selector::by_text("Ada"))
            .expect("typed text");
        assert_eq!(name.text, "Ada");
        assert_eq!(name.hint, "Name");

        let token = tree
            .find_one(&Selector {
                hint: Some(raydo_protocol::TextMatch::exact("Paste your token")),
                ..Selector::default()
            })
            .expect("the password field's hint is still readable");
        assert_eq!(
            token.text, "s3cret",
            "the platform's own node text (AOSP sets it for password nodes too)"
        );

        let label = tree
            .find_one(&Selector::by_text("Recently looked up"))
            .expect("TextView text is unchanged");
        assert_eq!(label.content_desc, "");

        let skip = tree
            .find_one(&Selector::by_text("Skip"))
            .expect("Button text");
        assert_eq!(skip.content_desc, "Skip onboarding");
    }

    #[test]
    fn key_names_map_to_android_keycodes() {
        assert_eq!(key_code(key_name(KeyName::Enter)), 66);
        assert_eq!(key_code(key_name(KeyName::Back)), 4);
        assert_eq!(key_code("nope"), -1);
    }

    /// RNTAP: the RefApp bottom tab bar as the API-34 guest reports it
    /// (`.cache/rntap/tabs-home.json`, 1080x2400). The real device shows a
    /// label only for the *active* tab (moto g35 screenshot of the same screen),
    /// and React Native implements each tab as a text-less pressable whose whole
    /// name is its `accessibilityLabel` -> `contentDescription`:
    ///
    /// ```text
    /// pressable  text="" cd="Settings"  bounds [689,2151][862,2316] visible clickable
    /// label Text text="Settings" cd=""   bounds [251,2214][367,2251] NOT visible
    /// ```
    fn refapp_tab_bar() -> serde_json::Value {
        serde_json::json!({
            "nodes": [{
                "class": "android.view.ViewGroup",
                "text": "",
                "bounds": "[0,2151][1080,2400]",
                "visibility": 0,
                "visible": true,
                "visible_bounds": "[0,2151][1080,2400]",
                "children": [
                    {
                        // The inactive labels the tab bar lays out but does not
                        // draw: on screen, but not visible to the user.
                        "class": "b5.g",
                        "text": "",
                        "bounds": "[203,2151][532,2188]",
                        "visibility": 0,
                        "visible": false,
                        "visible_bounds": "[203,2151][532,2188]",
                        "children": [
                            {
                                "class": "X4.e",
                                "text": "Settings",
                                "bounds": "[416,2151][532,2188]",
                                "visibility": 0,
                                "visible": false,
                                "visible_bounds": "[416,2151][532,2188]"
                            }
                        ]
                    },
                    {
                        "class": "b5.g",
                        "text": "",
                        "bounds": "[689,2151][862,2316]",
                        "visibility": 0,
                        "visible": true,
                        "visible_bounds": "[689,2151][862,2316]",
                        "clickable": true,
                        "content_description": "Settings",
                        "children": [
                            {
                                "class": "X4.e",
                                "text": "Home",
                                "bounds": "[362,2214][445,2251]",
                                "visibility": 0,
                                "visible": true,
                                "visible_bounds": "[362,2214][445,2251]"
                            }
                        ]
                    }
                ]
            }]
        })
    }

    fn frame() -> FrameMeta {
        FrameMeta::new(1, "2026-11-11T00:00:00Z", "req", 1080, 2400, 400, "h", true)
    }

    #[test]
    fn rn_tab_labels_keep_the_frameworks_visibility_answer() {
        // The `visible` flag is the guest's `View.isVisibleToUser()` answer and is
        // copied verbatim: the labels the bar lays out but does not draw stay
        // invisible even though they have on-screen geometry, and the pressable
        // stays visible. Nothing here invents visibility for a prettier tree.
        let tree = ui_tree_from_json("com.refapp", frame(), &refapp_tab_bar()).unwrap();
        let label = tree
            .find_one(&Selector {
                content_desc: Some(raydo_protocol::TextMatch::exact("Settings")),
                ..Selector::default()
            })
            .expect("the tab pressable is visible and carries the name");
        assert!(label.visible);
        assert!(label.clickable);
        assert_eq!(label.text, "");

        let invisible: Vec<&UiNode> = tree
            .all_nodes()
            .into_iter()
            .filter(|node| node.text == "Settings")
            .collect();
        assert_eq!(invisible.len(), 1);
        assert!(
            !invisible[0].visible,
            "a label the bar does not draw is not visible to the user"
        );
        assert!(
            invisible[0].visible_bounds.is_some(),
            "...and its geometry is still reported, so the reason is not clipping"
        );
    }

    #[test]
    fn tap_by_text_resolves_the_accessible_name_not_a_decorative_label() {
        // What an agent does on the device: tap the tab by the name it reads.
        // `find_one` (evidence) still resolves only real text, so the selector
        // resolution for *input* uses the platform's accessible name.
        let tree = ui_tree_from_json("com.refapp", frame(), &refapp_tab_bar()).unwrap();
        let selector = Selector::by_text("Settings");
        assert!(
            tree.find_one(&selector).is_none(),
            "no visible node carries this text: the drawn label is another tab's"
        );
        let target = tree
            .find_input_target(&selector)
            .expect("the pressable's accessible name is the tab's name");
        assert_eq!(target.content_desc, "Settings");
        assert!(target.visible && target.clickable);
        assert_eq!(target.bounds, Bounds::new(689, 2151, 862, 2316));
        assert_eq!(target.tap_point(), (775, 2233), "the centre of the tab");
    }

    #[test]
    fn a_real_text_match_still_wins_over_a_content_description() {
        // On the active tab the drawn label *is* visible: the text match must win
        // (its centre lies inside the tab's pressable, so the touch lands there).
        let tree = ui_tree_from_json("com.refapp", frame(), &refapp_tab_bar()).unwrap();
        let target = tree
            .find_input_target(&Selector::by_text("Home"))
            .expect("the drawn label");
        assert_eq!(target.class, "X4.e");
        assert_eq!(target.bounds, Bounds::new(362, 2214, 445, 2251));
        assert_eq!(target.tap_point(), (403, 2232));
    }

    #[test]
    fn an_off_screen_node_is_never_a_tap_target() {
        // The GR2 W4 / `negative/offscreen-pager-visible` shape: a warm-mounted
        // page at x=+displayWidth. It is in the tree (with a name, and with a
        // content description), it is NOT visible to the user, and it must stay
        // untappable -- `tap_text` reports ELEMENT_OFFSCREEN for it.
        let value = serde_json::json!({
            "nodes": [{
                "class": "android.widget.TextView",
                "text": "Hidden",
                "content_description": "Hidden page action",
                "bounds": "[1138,800][1318,853]",
                "visibility": 0,
                "visible": false,
                "visible_bounds": ""
            }, {
                "class": "android.widget.Button",
                "text": "",
                "content_description": "Hidden page action",
                "bounds": "[1138,900][1318,953]",
                "visibility": 0,
                "visible": false,
                "visible_bounds": ""
            }]
        });
        let tree = ui_tree_from_json("dev.acos.fixtures.offscreenpager", frame(), &value).unwrap();
        assert!(tree
            .find_input_target(&Selector::by_text("Hidden"))
            .is_none());
        assert!(tree
            .find_input_target(&Selector::by_text("Hidden page action"))
            .is_none());
        // ...and the off-screen probe that produces ELEMENT_OFFSCREEN still sees
        // both nodes, so the refusal names the node instead of "not found".
        assert!(tree.find_invisible(&Selector::by_text("Hidden")).is_some());
    }
}
#[cfg(test)]
mod engine_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use raydo_protocol::commands::VerifyRequest;
    use raydo_protocol::{RequestBase, ResetScope, Status};
    use raydo_verify::backend::{Capability, InputAction, LaunchRequest};
    use raydo_verify::{Backend, ManifestInfo};

    use crate::engine::fake::FakeSession;

    fn repo() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    fn artifacts(name: &str) -> std::path::PathBuf {
        let dir = repo().join(".cache/engine-tests").join(format!(
            "{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn request(scenario: &str, artifacts: &std::path::Path) -> VerifyRequest {
        VerifyRequest {
            base: RequestBase::new("req_engine_test"),
            apk: Some(
                repo()
                    .join("fixtures/build/apps/counter.apk")
                    .display()
                    .to_string(),
            ),
            splits: None,
            scenario: repo().join(scenario).display().to_string(),
            artifacts: artifacts.display().to_string(),
            overwrite: false,
            reference: None,
            required_fidelity: None,
            engine: raydo_protocol::VerifyEngine::Art,
            flags: Vec::new(),
            animations: None,
            native: false,
        }
    }

    fn args(
        scenario: &str,
        artifacts: &std::path::Path,
        engine: &str,
        json: bool,
    ) -> crate::verify::VerifyArgs {
        crate::verify::VerifyArgs {
            scenario: Some(repo().join(scenario)),
            scenario_flag: None,
            apk: Some(repo().join("fixtures/build/apps/counter.apk")),
            splits: Vec::new(),
            artifacts: Some(artifacts.to_path_buf()),
            reference: None,
            required_fidelity: None,
            flags: Vec::new(),
            native: false,
            engine: Some(engine.to_string()),
            animations: None,
            insets: None,
            untrusted: false,
            overwrite: true,
            keep_artifacts: Some("all".to_string()),
            json,
        }
    }

    /// A `Backend` that records any call: engine=art must never reach it.
    #[derive(Default)]
    struct VmProbe {
        calls: Arc<AtomicUsize>,
    }

    impl Backend for VmProbe {
        fn id(&self) -> &'static str {
            "rust-vm-probe"
        }
        fn protocol_backend(&self) -> raydo_protocol::Backend {
            raydo_protocol::Backend::RaydoNative
        }
        fn fidelity(&self) -> raydo_protocol::Fidelity {
            raydo_protocol::Fidelity::NativeRuntime
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                static_manifest: true,
                launch: true,
                ui_tree: true,
                screenshot: true,
                input: true,
                reset: true,
                ..Capabilities::default()
            }
        }
        fn manifest(&mut self, _apk: &Path) -> Result<ManifestInfo, BackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(BackendError::unsupported(
                "probe",
                "the Rust VM must not run",
            ))
        }
        fn launch(&mut self, _r: &LaunchRequest) -> Result<LaunchOutcome, BackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(BackendError::unsupported(
                "probe",
                "the Rust VM must not run",
            ))
        }
        fn observe(&mut self) -> Result<SessionObservation, BackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(BackendError::unsupported(
                "probe",
                "the Rust VM must not run",
            ))
        }
        fn reset(&mut self, _scope: ResetScope) -> Result<(), BackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(BackendError::unsupported(
                "probe",
                "the Rust VM must not run",
            ))
        }
        fn capture(&mut self) -> Result<SessionObservation, BackendError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(BackendError::unsupported(
                "probe",
                "the Rust VM must not run",
            ))
        }
    }

    #[test]
    fn counter_scenario_passes_through_the_art_backend_path_live() {
        let dir = artifacts("live");
        let fake = FakeSession::live();
        let calls = fake.calls();
        let mut backend = EngineBackend::session(Box::new(fake));
        assert_eq!(backend.engine(), Some(Engine::Art));
        assert_eq!(backend.mode(), Some(Mode::Live));

        let req = request("scenarios/v2-art-counter.yaml", &dir);
        let mut envelope = raydo_verify::verify(&req, &mut backend);
        assert!(
            envelope.status().is_pass(),
            "expected a live pass, got {:?}: {:?}",
            envelope.status(),
            envelope.error()
        );
        crate::verify::annotate(
            &mut envelope,
            &args("scenarios/v2-art-counter.yaml", &dir, "art", true),
            Some(Engine::Art),
            Mode::Live,
            backend.session_capabilities().as_ref(),
            crate::trust::Trust::Trusted,
            &dir,
            // boot ms, animations, insets, extra APKs, boot image, the attached
            // module set, session id (MERGEMPROC: the merged annotate facts; a
            // test session booted no image, attaches no module and holds no
            // serve id).
            None,
            None,
            None,
            None,
            &[],
            None,
            &[],
            false,
            None,
        );
        let verdict = envelope.result().unwrap().get("verdict").unwrap();
        assert_eq!(verdict["engine"], "art");
        assert_eq!(verdict["mode"], "live");
        assert_eq!(verdict["verdict"], "pass");
        assert_eq!(verdict["unsupported_steps"].as_array().unwrap().len(), 0);
        let steps = verdict["steps"].as_array().unwrap();
        assert!(
            steps.iter().all(|step| step["status"] == "pass"),
            "every step must pass: {steps:?}"
        );
        // The decisive transition really happened three times: Increment,
        // Reset (the app's own control; the real launch engine has no reset
        // command), then Increment again.
        let taps = steps.iter().filter(|step| step["step"] == "tap").count();
        assert_eq!(taps, 3);
        let calls = calls.lock().unwrap();
        assert!(
            calls.iter().any(|call| call.starts_with("tap(")),
            "the ART session path must receive a real tap command: {calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call == "type_text"),
            "the counter scenario must not need text input: {calls:?}"
        );
        assert!(dir.join("verdict.json").is_file());
        assert!(dir.join("engine.json").is_file());
    }

    #[test]
    fn timed_out_settle_step_is_a_timeout_never_a_pass() {
        let dir = artifacts("settle-timeout");
        let mut backend = EngineBackend::session(Box::new(FakeSession::timed_out_tap()));
        let req = request("scenarios/v2-art-counter.yaml", &dir);
        let envelope = raydo_verify::verify(&req, &mut backend);
        assert!(
            !envelope.status().is_pass(),
            "a timed-out settle must not pass"
        );
        assert_eq!(envelope.status(), Status::Timeout);
        let verdict = envelope.result().unwrap().get("verdict").unwrap();
        assert_eq!(verdict["verdict"], "timeout");
        let failure = &verdict["failure"];
        assert_eq!(failure["error"]["code"], "TIMEOUT");
        let details = &failure["error"]["details"];
        assert_eq!(details["settle"]["settled"], false);
        assert_eq!(details["settle"]["bound"], "timeout");
        assert_eq!(details["settle"]["reason"], "no-draw-after-action");
        assert_eq!(details["animating"], false);
        assert_eq!(details["settle"]["pixels_changed"], false);
        assert!(
            details["frame_seq"].as_u64().unwrap_or(0) > 0,
            "the latest frame identity must be kept as evidence: {details}"
        );
        // The failing step is the tap, not a later assertion.
        let timed_out = verdict["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["status"] == "timeout")
            .expect("a timed-out step");
        assert_eq!(timed_out["step"], "tap");
        assert_eq!(timed_out["error"]["code"], "TIMEOUT");
    }

    #[test]
    fn settled_tap_with_identical_pixels_reports_pixels_changed_false() {
        let dir = artifacts("no-pixel-change");
        let mut backend = EngineBackend::session(Box::new(FakeSession::settled_no_pixel_change()));
        let req = request("scenarios/v2-art-counter.yaml", &dir);
        let envelope = raydo_verify::verify(&req, &mut backend);
        assert!(
            envelope.status().is_pass(),
            "a post-action draw with identical pixels must settle, got {:?}: {:?}",
            envelope.status(),
            envelope.error()
        );
        let verdict = envelope.result().unwrap().get("verdict").unwrap();
        let tap = verdict["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["step"] == "tap")
            .expect("a tap step");
        assert_eq!(tap["settle"]["pixels_changed"], false);
        assert_eq!(tap["settle"]["settled"], true);
        assert_eq!(tap["settle"]["bound"], "strict-event");
        assert_eq!(tap["status"], "pass");
    }

    /// SE2c: a session whose cached (previous step's) tree carries a different
    /// layout from a fresh traversal, so a content-mode input can be caught
    /// aiming at the stale rect — the review's "layout shift between steps lands
    /// the tap on a neighbour" scenario.
    ///
    /// The content signature never hashes `bounds`, so nothing in the settle
    /// record can tell these two trees apart: only taking a new traversal can.
    struct ContentResolutionSession {
        /// Top edge of the Increment button in the **cached** tree (centre y 431).
        cached_top: i32,
        /// Top edge in every **fresh** traversal (centre y 631: the button moved
        /// down 200 px since the previous step).
        fresh_top: i32,
        seq: u64,
        settle_mode: &'static str,
        no_fresh: bool,
        cached: Option<ObservedFrame>,
        calls: Arc<std::sync::Mutex<Vec<String>>>,
    }

    fn resolution_tree(seq: u64, top: i32) -> UiTree {
        let inc = UiNode::new(
            "n1",
            "android.widget.Button",
            Bounds::new(42, top, 273, top + 126),
        )
        .with_resource_id("dev.acos.fixtures.counter:id/inc")
        .with_text("Increment")
        .clickable(true);
        let root = UiNode::new(
            "n0",
            "android.widget.LinearLayout",
            Bounds::new(0, 0, 1080, 2400),
        )
        .with_children(vec![inc]);
        UiTree::new(
            FrameMeta::new(
                seq,
                "2026-11-01T00:00:00Z",
                "fake",
                1080,
                2400,
                420,
                format!("resolution-{seq}"),
                true,
            ),
            "dev.acos.fixtures.counter",
            vec![root],
        )
    }

    impl ContentResolutionSession {
        fn new(settle_mode: &'static str) -> Self {
            Self::with_no_fresh(settle_mode, false)
        }

        fn with_no_fresh(settle_mode: &'static str, no_fresh: bool) -> Self {
            let mut session = ContentResolutionSession {
                cached_top: 368,
                fresh_top: 568,
                seq: 0,
                settle_mode,
                no_fresh,
                cached: None,
                calls: Arc::new(std::sync::Mutex::new(Vec::new())),
            };
            session.publish(session.cached_top);
            session
        }

        fn calls(&self) -> Arc<std::sync::Mutex<Vec<String>>> {
            Arc::clone(&self.calls)
        }

        fn record(&self, call: impl Into<String>) {
            self.calls.lock().unwrap().push(call.into());
        }

        fn publish(&mut self, top: i32) -> UiTree {
            self.seq += 1;
            let tree = resolution_tree(self.seq, top);
            let captured_at_ms = 0;
            self.cached = Some(ObservedFrame {
                tree: tree.clone(),
                frame: FrameEvidence {
                    frame_seq: tree.frame.frame_seq,
                    previous_seq: tree.frame.frame_seq.saturating_sub(1),
                    captured_at_ms,
                    captured_at: "2026-11-01T00:00:00Z".to_string(),
                    md5: format!("fake-{}-{}", top, tree.frame.frame_seq),
                    png: crate::engine::fake::TINY_PNG.to_vec(),
                },
            });
            tree
        }
    }

    impl SessionBackend for ContentResolutionSession {
        fn engine(&self) -> Engine {
            Engine::Art
        }

        fn mode(&self) -> Mode {
            Mode::Live
        }

        fn capabilities(&self) -> SessionCapabilities {
            SessionCapabilities {
                launch: true,
                tree: true,
                screenshot: true,
                tap: true,
                tap_text: true,
                key: true,
                reset: true,
                close: true,
                ..SessionCapabilities::default()
            }
        }

        fn launch(&mut self, _apk: &Path) -> Result<LaunchOutcome, BackendError> {
            self.record("launch");
            let tree = self.publish(self.cached_top);
            Ok(LaunchOutcome {
                session_id: "s_resolution".to_string(),
                package: "dev.acos.fixtures.counter".to_string(),
                frame: Some(tree.frame.clone()),
                screenshot_png: Some(crate::engine::fake::TINY_PNG.to_vec()),
                crashed: None,
                detail: serde_json::json!({"engine": "fake"}),
            })
        }

        fn tree(&mut self) -> Result<UiTree, BackendError> {
            self.record("tree");
            Ok(self.publish(self.fresh_top))
        }

        fn fresh_input_tree(&mut self) -> Result<UiTree, BackendError> {
            self.record("fresh_input_tree");
            if self.no_fresh {
                return Err(BackendError::Protocol {
                    code: ErrorCode::NoFreshFrame,
                    detail: "no fresh tree".to_string(),
                    hint: None,
                    details: Some(serde_json::json!({"art_code": "NO_FRESH_TREE"})),
                });
            }
            Ok(self.publish(self.fresh_top))
        }

        fn bound_tree(&self) -> Option<UiTree> {
            self.cached.as_ref().map(|frame| frame.tree.clone())
        }

        fn record_bound_resolution(&mut self, _resolve_ms: u64) {
            self.record("record_bound_resolution");
        }

        fn input_settle_mode(&self) -> &'static str {
            self.settle_mode
        }

        fn frame(&mut self) -> Result<ObservedFrame, BackendError> {
            self.record("frame");
            self.publish(self.fresh_top);
            Ok(self.cached.clone().expect("just published"))
        }

        fn last_frame(&self) -> Option<ObservedFrame> {
            self.cached.clone()
        }

        fn last_frame_seq(&self) -> u64 {
            self.seq
        }

        fn tap_in_window(&mut self, window: &str, x: i32, y: i32) -> Result<(), BackendError> {
            self.record(format!("tap_in_window({window},{x},{y})"));
            self.publish(self.fresh_top);
            Ok(())
        }

        fn long_press(&mut self, x: i32, y: i32, duration_ms: u64) -> Result<(), BackendError> {
            self.record(format!("long_press({x},{y},{duration_ms})"));
            self.publish(self.fresh_top);
            Ok(())
        }

        fn tap(&mut self, x: i32, y: i32) -> Result<(), BackendError> {
            self.tap_in_window("", x, y)
        }

        fn tap_text(&mut self, _text: &str) -> Result<(), BackendError> {
            self.record("tap_text");
            Ok(())
        }

        fn type_text(&mut self, _text: &str) -> Result<(), BackendError> {
            Err(BackendError::unsupported(
                "input.type_text",
                "the fake has no text",
            ))
        }

        fn key(&mut self, _key: &str) -> Result<(), BackendError> {
            self.record("key");
            self.publish(self.fresh_top);
            Ok(())
        }

        fn reset(&mut self, _scope: ResetScope) -> Result<(), BackendError> {
            self.record("reset");
            self.publish(self.cached_top);
            Ok(())
        }

        fn close(&mut self) -> Result<(), BackendError> {
            self.record("close");
            Ok(())
        }
    }

    #[test]
    fn every_input_settle_mode_resolves_its_target_on_a_fresh_traversal() {
        let tap = InputAction::Tap {
            selector: Some(Selector::by_id("inc")),
            x: None,
            y: None,
        };
        let text_tap = InputAction::Tap {
            selector: Some(Selector::by_text("Increment")),
            x: None,
            y: None,
        };
        let long_press = InputAction::LongPress {
            selector: Some(Selector::by_id("inc")),
            x: None,
            y: None,
            duration_ms: 600,
        };
        for mode in ["content", "strict", "fast"] {
            for action in [&tap, &long_press, &text_tap] {
                let session = ContentResolutionSession::new(mode);
                let calls = session.calls();
                let mut backend = EngineBackend::session(Box::new(session));
                backend.input(action).expect("input");
                let log = calls.lock().unwrap().clone();
                assert!(
                    log.contains(&"fresh_input_tree".to_string()),
                    "{mode} input must resolve on a fresh traversal: {log:?}"
                );
                assert_eq!(
                    log.iter().filter(|call| *call == "fresh_input_tree").count(),
                    1,
                    "{mode} input resolves on exactly one fresh traversal: {log:?}"
                );
                assert!(
                    !log.iter().any(|call| call == "tap_text"),
                    "{mode} input must not fall back to cached tap_text: {log:?}"
                );
                let expected = match action {
                    InputAction::LongPress { .. } => "long_press(157,631,600)",
                    _ => "tap_in_window(,157,631)",
                };
                assert!(
                    log.iter().any(|call| call == expected),
                    "{mode} input must land on the fresh bounds (157,631), not the cached (157,431): {log:?}"
                );
            }
        }
    }

    #[test]
    fn no_fresh_tree_uses_bound_tree_for_strict_and_fast_and_errors_for_content() {
        let tap = InputAction::Tap {
            selector: Some(Selector::by_id("inc")),
            x: None,
            y: None,
        };
        let text_tap = InputAction::Tap {
            selector: Some(Selector::by_text("Increment")),
            x: None,
            y: None,
        };
        for mode in ["strict", "fast"] {
            for action in [&tap, &text_tap] {
                let session = ContentResolutionSession::with_no_fresh(mode, true);
                let calls = session.calls();
                let mut backend = EngineBackend::session(Box::new(session));
                backend.input(action).expect("bound-tree fallback input");
                let log = calls.lock().unwrap().clone();
                assert!(
                    log.iter().filter(|call| *call == "fresh_input_tree").count() == 1,
                    "{mode} input tries fresh resolution once: {log:?}"
                );
                assert!(
                    !log.contains(&"tree".to_string()),
                    "{mode} NO_FRESH_TREE fallback must use the bound tree, not a strict re-traversal: {log:?}"
                );
                assert!(
                    log.iter().any(|call| call == "tap_in_window(,157,431)"),
                    "{mode} fallback taps the bound-tree bounds (157,431): {log:?}"
                );
                assert!(
                    log.iter().any(|call| call == "record_bound_resolution"),
                    "{mode} fallback records bound-cache resolution evidence: {log:?}"
                );
            }
        }
        for action in [&tap, &text_tap] {
            let session = ContentResolutionSession::with_no_fresh("content", true);
            let calls = session.calls();
            let mut backend = EngineBackend::session(Box::new(session));
            let error = backend.input(action).expect_err("content must not use bound fallback");
            assert!(is_no_fresh_tree(&error), "content error must stay NO_FRESH_TREE: {error:?}");
            let log = calls.lock().unwrap().clone();
            assert_eq!(log.iter().filter(|call| *call == "fresh_input_tree").count(), 1);
            assert!(!log.contains(&"tree".to_string()), "content must not re-traverse: {log:?}");
            assert!(!log.iter().any(|call| call.starts_with("tap_in_window")));
            assert!(!log.iter().any(|call| call == "record_bound_resolution"));
        }
    }

    #[test]
    fn strict_timeout_diagnostics_name_animators_views_and_regions() {
        let settle = serde_json::json!({
            "mode": "strict",
            "settled": false,
            "reason": "animating",
            "animating": true,
            "infinite_animators": [{"kind": "value-animator", "label": "ShimmerView"}],
            "active_view_animations": [{"kind": "view-animation", "label": "Blink"}],
            "changing_regions": ["[0,0][1080,100]"],
        });
        let protocol = settle_timeout_error(settle.clone(), "tap", 42).to_protocol_error();
        assert_eq!(protocol.code, ErrorCode::Timeout);
        let details = protocol.details.expect("details");
        assert_eq!(details["infinite_animators"], settle["infinite_animators"]);
        assert_eq!(details["active_view_animations"], settle["active_view_animations"]);
        assert_eq!(details["changing_regions"], settle["changing_regions"]);
        assert_eq!(details["frame_seq"], 42);
        let hint = protocol.hint;
        assert!(hint.contains("settle: content"), "{hint}");
        assert!(hint.contains("animations: off"), "{hint}");
    }

    #[test]
    fn preview_backend_never_yields_a_pass() {
        let dir = artifacts("preview");
        let mut backend = EngineBackend::session(Box::new(FakeSession::preview()));
        assert_eq!(backend.mode(), Some(Mode::Preview));
        let req = request("scenarios/v2-art-counter.yaml", &dir);
        let mut envelope = raydo_verify::verify(&req, &mut backend);
        // The fake executes every step, but preview can never be a pass.
        assert!(envelope.status().is_pass());
        crate::verify::annotate(
            &mut envelope,
            &args("scenarios/v2-art-counter.yaml", &dir, "rust-vm", true),
            Some(Engine::Art),
            Mode::Preview,
            backend.session_capabilities().as_ref(),
            crate::trust::Trust::Trusted,
            &dir,
            // boot ms, animations, insets, extra APKs, boot image, the attached
            // module set, session id (MERGEMPROC: the merged annotate facts; a
            // test session booted no image, attaches no module and holds no
            // serve id).
            None,
            None,
            None,
            None,
            &[],
            None,
            &[],
            false,
            None,
        );
        assert!(!envelope.status().is_pass());
        assert_eq!(envelope.status(), Status::Unsupported);
        let verdict = envelope.result().unwrap().get("verdict").unwrap();
        assert_eq!(verdict["verdict"], "unsupported");
        assert_eq!(verdict["mode"], "preview");
        assert_eq!(
            verdict["failure"]["error"]["details"]["capability"],
            "mode.live"
        );
        // The written evidence carries the same decision.
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("verdict.json")).unwrap())
                .unwrap();
        assert_eq!(written["verdict"], "unsupported");
        assert_eq!(written["mode"], "preview");
    }

    #[test]
    fn unsupported_step_names_the_missing_capability_and_never_falls_back() {
        let dir = artifacts("unsupported");
        let probe = VmProbe::default();
        let probe_calls = Arc::clone(&probe.calls);
        let mut backend = EngineBackend::session(Box::new(FakeSession::live()));
        // A Rust VM backend exists in this test on purpose: the ART path must
        // never touch it, not even when a step is unsupported.
        let _native_route = EngineBackend::native(Box::new(probe));
        let pinned = std::fs::read_to_string(repo().join("scenarios/v2-art-type-unsupported.yaml"))
            .expect("scenario");
        let head = pinned.split("expectation:").next().expect("head");
        let tail = &pinned[pinned.find("budgets:").expect("budgets")..];
        let scenario = dir.with_extension("yaml");
        std::fs::write(&scenario, format!("{head}expectation: pass\n{tail}")).expect("copy");
        let req = request(&scenario.display().to_string(), &dir);
        let envelope = raydo_verify::verify(&req, &mut backend);
        assert_eq!(
            probe_calls.load(Ordering::SeqCst),
            0,
            "engine=art invoked the Rust VM"
        );
        assert!(!envelope.status().is_pass());
        assert_eq!(envelope.status(), Status::Unsupported);
        let verdict = envelope.result().unwrap().get("verdict").unwrap();
        let unsupported = verdict["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["status"] == "unsupported")
            .expect("a step must be reported unsupported");
        assert_eq!(unsupported["step"], "type");
        assert_eq!(
            unsupported["error"]["details"]["capability"],
            "input.type_text"
        );
        assert_eq!(unsupported["error"]["code"], "UNSUPPORTED_BACKEND");
    }

    /// ROT4: a backend without a rotation command must answer the `rotate`
    /// step with a structured `UNSUPPORTED_BACKEND` naming `input.rotate`, never
    /// a silent no-op and never a pass (the frozen Rust VM and the test fake are
    /// both in this class).
    #[test]
    fn rotate_on_a_session_without_the_command_is_a_structured_unsupported() {
        let mut backend = EngineBackend::session(Box::new(FakeSession::live()));
        assert!(
            !backend.session_capabilities().unwrap().rotate,
            "the fake session must not claim a rotation command"
        );
        let error = backend
            .input(&InputAction::Rotate(
                raydo_protocol::commands::Orientation::Landscape,
            ))
            .expect_err("a rotate step without a command must not succeed");
        match error {
            BackendError::Unsupported { capability, detail } => {
                assert_eq!(capability, "input.rotate");
                assert!(
                    detail.contains("rotation"),
                    "the detail must name the missing rotation command: {detail}"
                );
            }
            other => panic!("expected a structured unsupported, got {other:?}"),
        }
    }

    #[test]
    fn art_session_capabilities_report_the_protocol_gaps() {
        let backend = EngineBackend::session(Box::new(FakeSession::live()));
        let caps = backend.session_capabilities().unwrap();
        for command in [
            "launch",
            "tree",
            "screenshot",
            "tap",
            "tap_text",
            "key",
            "reset",
            "close",
        ] {
            assert!(
                caps.names().contains(&command),
                "{command} must be supported"
            );
        }
        for missing in ["type_text", "logs", "environment", "crash_reports"] {
            assert!(
                caps.missing().contains(&missing),
                "{missing} must be reported missing"
            );
        }
        // `Capability` is the executor's name for the same gap.
        assert_eq!(Capability::UiTree.as_str(), "ui.tree");
    }

    fn launch_request(artifacts: &std::path::Path) -> LaunchRequest {
        LaunchRequest {
            apk: artifacts.join("counter.apk"),
            splits: Vec::new(),
            activity: Some("dev.acos.fixtures.counter/.MainActivity".to_string()),
            intent_action: None,
            data: None,
            extras: Default::default(),
            clear_state: true,
            isolation: raydo_protocol::identity::IsolationLevel::Process,
            display: raydo_protocol::identity::DisplaySpec::offscreen(1080, 2400, 420),
            cause_id: "req_engine_test:launch:0".to_string(),
            settle: raydo_protocol::scenario::StepSettle::Strict,
        }
    }

    /// LAUNCHEXTRAS (WVFAIR finding): a scenario's supported extras are no
    /// longer refused — they reach the session-start Intent. What stays refused
    /// is the type Raydo genuinely cannot carry (`Parcelable`), by name, and a
    /// different Intent than the live session already started with.
    #[test]
    fn a_parcelable_extra_is_refused_loudly_not_silently_dropped() {
        let dir = artifacts("launch-extras");
        let mut backend = EngineBackend::session(Box::new(FakeSession::live()));
        let mut request = launch_request(&dir);
        request.extras.insert(
            "device".to_string(),
            raydo_protocol::ExtraValue::Parcelable("android.os.Bundle".to_string()),
        );
        let err = backend
            .launch(&request)
            .expect_err("a Parcelable extra must be refused, not dropped");
        match err {
            raydo_verify::backend::BackendError::Error { code, detail } => {
                assert_eq!(code, raydo_protocol::ErrorCode::UnsupportedAndroidApi);
                assert!(detail.contains("device"), "the extra is named: {detail}");
                assert!(
                    detail.contains("android.os.Bundle"),
                    "the class is named: {detail}"
                );
            }
            other => panic!("unexpected error {other:?}"),
        }
    }

    /// The pure decision: the normal launch declares nothing; a declared
    /// Activity needs the manifest, so [`Backend::launch`] adds it; and
    /// a typed extra set is representable. Only a `Parcelable` names a refusal.
    #[test]
    fn the_launch_intent_a_session_can_carry_is_named() {
        let dir = artifacts("launch-intent-fields");
        let base = launch_request(&dir);
        assert!(request_launch_intent(&base).is_empty());
        assert!(request_launch_intent(&base).unsupported_extra().is_none());
        let mut other = base.clone();
        other.activity = Some("dev.acos.fixtures.counter/.SecondActivity".to_string());
        assert!(request_launch_intent(&other).is_empty());
        let mut action = base.clone();
        action.intent_action = Some("android.intent.action.SEND".to_string());
        assert_eq!(
            request_launch_intent(&action).action.as_deref(),
            Some("android.intent.action.SEND")
        );
        assert!(request_launch_intent(&action).unsupported_extra().is_none());
        let mut data = base.clone();
        data.data = Some("content://x/y".to_string());
        assert_eq!(
            request_launch_intent(&data).data.as_deref(),
            Some("content://x/y")
        );
        let mut typed = base.clone();
        typed.extras.insert(
            "count".to_string(),
            raydo_protocol::ExtraValue::Long(5_000_000_000),
        );
        assert!(request_launch_intent(&typed).unsupported_extra().is_none());
        let mut parcelable = base;
        parcelable.extras.insert(
            "device".to_string(),
            raydo_protocol::ExtraValue::Parcelable("android.os.Bundle".to_string()),
        );
        assert_eq!(
            request_launch_intent(&parcelable).unsupported_extra(),
            Some(("device", "android.os.Bundle"))
        );
    }

    #[test]
    fn fresh_screenshot_carries_a_new_sequence_and_a_capture_time() {
        let dir = artifacts("fresh-shot");
        let mut backend = EngineBackend::session(Box::new(FakeSession::live()));
        backend.launch(&launch_request(&dir)).expect("fake launch");
        // `SessionBackend::screenshot` is a fresh capture, not the cached PNG.
        let shot = |engine: &mut EngineBackend| match engine {
            EngineBackend::Session { session, .. } => session.screenshot(),
            EngineBackend::Native(_) => unreachable!(),
        };
        let first = shot(&mut backend).expect("first fresh screenshot");
        let second = shot(&mut backend).expect("second fresh screenshot");
        assert!(first.is_fresh(), "{}", first.label());
        assert!(second.is_fresh(), "{}", second.label());
        assert!(
            second.frame_seq > first.frame_seq,
            "a fresh capture must complete a newer frame ({} -> {})",
            first.frame_seq,
            second.frame_seq
        );
        assert_eq!(second.previous_seq, first.frame_seq);
        assert!(second.captured_at_ms >= first.captured_at_ms);
        assert!(
            second.captured_at.contains('T') && second.captured_at.ends_with('Z'),
            "capture time must be an RFC 3339 UTC instant: {}",
            second.captured_at
        );
        assert!(!second.png.is_empty());
    }

    #[test]
    fn stale_tap_is_rejected_as_no_fresh_frame() {
        let dir = artifacts("stale-tap");
        // Both selector styles: a text selector is host-side, an id selector
        // resolves through a traversal first. That traversal is *not* the
        // action's frame and must not mask a tap that completes nothing.
        for selector in [
            Selector::by_text("Increment"),
            Selector {
                id: Some("inc".to_string()),
                ..Selector::default()
            },
        ] {
            let mut backend = EngineBackend::session(Box::new(FakeSession::stale_tap()));
            backend.launch(&launch_request(&dir)).expect("fake launch");
            let error = backend
                .input(&InputAction::Tap {
                    selector: Some(selector.clone()),
                    x: None,
                    y: None,
                })
                .expect_err("a tap that completes no new frame must not be accepted");
            assert_eq!(error.code(), ErrorCode::NoFreshFrame);
            assert!(
                error.to_string().contains(STALE_FRAME),
                "the error must name the stale frame ({selector}): {error}"
            );
            assert!(!error.status().is_pass());
        }
    }

    #[test]
    fn stale_capture_is_rejected_as_no_fresh_frame() {
        let dir = artifacts("stale-capture");
        let mut backend = EngineBackend::session(Box::new(FakeSession::stale_capture()));
        backend.launch(&launch_request(&dir)).expect("fake launch");
        let error = backend
            .capture()
            .expect_err("a capture that reuses the previous frame must fail");
        assert_eq!(error.code(), ErrorCode::NoFreshFrame);
        assert!(error.to_string().contains(STALE_FRAME), "{error}");
    }

    #[test]
    fn no_live_frame_is_an_honest_error_never_a_pass() {
        let dir = artifacts("no-live-frame");
        let mut backend = EngineBackend::session(Box::new(FakeSession::no_live_frame()));
        // Launch can legitimately succeed without a first frame.
        backend
            .launch(&launch_request(&dir))
            .expect("fake launch without a frame");
        let observe = backend
            .observe()
            .expect_err("observe must not invent a frame");
        assert_eq!(observe.code(), ErrorCode::NoFreshFrame);
        assert!(
            observe.to_string().contains(LIVE_FRAME_UNAVAILABLE),
            "{observe}"
        );
        let capture = backend
            .capture()
            .expect_err("capture must not invent a frame");
        assert_eq!(capture.code(), ErrorCode::NoFreshFrame);
        assert!(
            capture.to_string().contains(LIVE_FRAME_UNAVAILABLE),
            "{capture}"
        );
        assert!(!observe.status().is_pass() && !capture.status().is_pass());
    }

    #[test]
    fn the_whole_scenario_fails_honestly_when_no_live_frame_arrives() {
        let dir = artifacts("no-live-frame-scenario");
        let mut backend = EngineBackend::session(Box::new(FakeSession::no_live_frame()));
        let req = request("scenarios/v2-art-counter.yaml", &dir);
        let envelope = raydo_verify::verify(&req, &mut backend);
        assert!(
            !envelope.status().is_pass(),
            "must not pass: {:?}",
            envelope.status()
        );
        let error = envelope.error().expect("a structured failure");
        assert_eq!(error.code, ErrorCode::NoFreshFrame);
        assert!(
            error.message.contains(LIVE_FRAME_UNAVAILABLE),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_pure_observation_does_not_invent_a_newer_frame() {
        let dir = artifacts("observe-no-advance");
        let fake = FakeSession::live();
        let calls = fake.calls();
        let mut backend = EngineBackend::session(Box::new(fake));
        let launched = backend.launch(&launch_request(&dir)).expect("fake launch");
        let launch_seq = launched.frame.as_ref().unwrap().frame_seq;
        let first = backend.observe().expect("observe after launch");
        let second = backend.observe().expect("second observe");
        assert_eq!(first.frame.frame_seq, launch_seq);
        assert_eq!(second.frame.frame_seq, launch_seq);
        assert_eq!(first.tree.frame.frame_seq, first.frame.frame_seq);
        assert_eq!(second.tree.frame.frame_seq, second.frame.frame_seq);
        assert!(first.binding_violation().is_none());
        assert!(second.binding_violation().is_none());
        // No new traversal was issued by a pure observation.
        let calls = calls.lock().unwrap();
        assert!(
            !calls.iter().any(|call| call == "frame" || call == "tree"),
            "observe must not traverse: {calls:?}"
        );
    }

    #[test]
    fn reset_step_binds_the_post_reset_frame_for_the_next_assertion() {
        // W22: the reset step leaves a new completed frame (fresh process,
        // initial UI). Without the executor's post-reset binding, the next pure
        // `assert_text` fails with "observation is frame N but the bound
        // completed frame is N-1" even though the reset really happened.
        let dir = artifacts("reset-binding");
        let mut backend = EngineBackend::session(Box::new(FakeSession::live()));
        let req = request("scenarios/w22-counter-reset.yaml", &dir);
        let envelope = raydo_verify::verify(&req, &mut backend);
        assert!(
            envelope.status().is_pass(),
            "expected a live pass, got {:?}: {:?}",
            envelope.status(),
            envelope.error()
        );
        let verdict = envelope.result().unwrap().get("verdict").unwrap();
        let reset = verdict["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|step| step["step"] == "reset")
            .expect("the scenario has a reset step");
        assert_eq!(reset["status"], "pass");
        let after: Vec<&serde_json::Value> = verdict["steps"]
            .as_array()
            .unwrap()
            .iter()
            .skip_while(|step| step["step"] != "reset")
            .collect();
        assert!(
            after.iter().skip(1).all(|step| step["status"] == "pass"),
            "every step after the reset must be bound to the post-reset frame: {after:?}"
        );
    }

    #[test]
    fn type_with_clear_clears_the_field_before_typing() {
        let dir = artifacts("clear");
        let fake = FakeSession::live_with_type();
        let calls = fake.calls();
        let mut backend = EngineBackend::session(Box::new(fake));
        backend.launch(&launch_request(&dir)).expect("fake launch");
        let selector = Selector {
            id: Some("count".to_string()),
            ..Selector::default()
        };
        backend
            .input(&InputAction::Type {
                selector: Some(selector.clone()),
                text: "7".to_string(),
                clear: true,
            })
            .expect("type with clear");
        {
            let calls = calls.lock().unwrap();
            let clear = calls
                .iter()
                .position(|call| call == "clear_text")
                .expect("clear must use the guest clear command");
            let typed = calls
                .iter()
                .position(|call| call == "type_text(7)")
                .expect("the replacement text is typed");
            assert!(clear < typed, "clear must precede typing: {calls:?}");
            assert!(
                !calls.iter().any(|call| call.starts_with("key(")),
                "clear must not fall back to key events: {calls:?}"
            );
        }
        backend
            .input(&InputAction::Type {
                selector: Some(selector),
                text: "8".to_string(),
                clear: false,
            })
            .expect("type without clear");
        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.iter().filter(|call| *call == "clear_text").count(),
            1,
            "clear: false must not clear anything: {calls:?}"
        );
        assert!(calls.iter().any(|call| call == "type_text(8)"));
    }

    /// LAYER1: the tree applies the AOSP policy order, not the guest's
    /// `WindowManagerGlobal` insertion order, and tags every node with its
    /// window's id/type/kind/z. Fails before `windows_from_json` existed (the
    /// reply kept insertion order and carried no window rows).
    #[test]
    fn a_probe_tree_is_ordered_by_the_layer_policy_and_every_node_is_window_tagged() {
        let probe = serde_json::json!({
            // Insertion order: the overlay was added first, then the activity,
            // then the dialog. The policy order is activity, dialog, overlay.
            "windows": [
                {"z":0,"window":"Overlay#0","id":"aa","type":2038,"focus":false,"touch":true,
                 "bounds":"[0,128][300,428]"},
                {"z":1,"window":"main","id":"bb","type":2,"focus":true,"touch":true,
                 "bounds":"[0,128][1080,2337]"},
                {"z":2,"window":"Dialog#2","id":"cc","type":2,"focus":false,"touch":true,
                 "render_nodes":"replay","bounds":"[28,976][1052,1489]"},
            ],
            "nodes": [
                {"class":"android.widget.TextView","id":"overlay_text","window":"Overlay#0",
                 "bounds":"[0,0][300,300]","bounds_on_screen":"[0,128][300,428]"},
                {"class":"android.widget.FrameLayout","id":"main_root","window":"main",
                 "bounds":"[0,0][1080,2209]","bounds_on_screen":"[0,128][1080,2337]"},
                {"class":"android.widget.TextView","id":"message","window":"Dialog#2",
                 "bounds":"[0,0][1024,513]","bounds_on_screen":"[28,976][1052,1489]"},
            ],
            "truncated": false,
        });
        let tree = ui_tree_from_json(
            "dev.acos.fixtures.overlaystack",
            FrameMeta::new(1, "t", "c", 1080, 2400, 420, "h", true),
            &probe,
        )
        .expect("tree");
        let kinds: Vec<&str> = tree.windows.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(
            kinds,
            vec!["application", "application", "application_overlay"]
        );
        let types: Vec<&str> = tree.windows.iter().map(|w| w.type_name.as_str()).collect();
        assert_eq!(
            types,
            vec![
                "TYPE_APPLICATION",
                "TYPE_APPLICATION",
                "TYPE_APPLICATION_OVERLAY"
            ]
        );
        let zs: Vec<i64> = tree.windows.iter().map(|w| w.z).collect();
        assert_eq!(zs, vec![0, 1, 2]);
        let nodes: Vec<&str> = tree.windows.iter().map(|w| w.render_nodes.as_str()).collect();
        assert_eq!(nodes, vec!["", "replay", ""]);
        assert!(tree.windows[0].focus && !tree.windows[1].focus && !tree.windows[2].focus);
        // The roots are in window z order, and every node carries the window.
        let ids: Vec<&str> = tree.nodes.iter().map(|n| n.resource_id.as_str()).collect();
        assert_eq!(ids, vec!["main_root", "message", "overlay_text"]);
        assert_eq!(tree.nodes[0].window_kind, "application");
        assert_eq!(tree.nodes[0].window_z, Some(0));
        assert_eq!(tree.nodes[1].window_kind, "application");
        assert_eq!(tree.nodes[1].window_z, Some(1));
        assert_eq!(tree.nodes[2].window_kind, "application_overlay");
        assert_eq!(tree.nodes[2].window_z, Some(2));
        assert_eq!(tree.nodes[2].window_id, "aa");
        assert_eq!(tree.nodes[2].window_type, "TYPE_APPLICATION_OVERLAY");
    }

    /// A dialog that an activity shows in `onCreate` is added before the base
    /// window, but it is above it. The base window of a later activity is on top.
    #[test]
    fn a_dialog_added_before_the_base_window_is_above_it_in_the_tree() {
        let probe = serde_json::json!({
            "windows": [
                {"z":0,"window":"Dialog#0","id":"aa","type":2,"token":"t1"},
                {"z":1,"window":"main","id":"bb","type":1,"token":"t1"},
                {"z":2,"window":"Second#2","id":"cc","type":1,"token":"t2"},
            ],
        });
        let order: Vec<(String, i64)> = windows_from_json(&probe)
            .into_iter()
            .map(|w| (w.label, w.z))
            .collect();
        assert_eq!(
            order,
            vec![("main".into(), 0), ("Dialog#0".into(), 1), ("Second#2".into(), 2)]
        );
    }

    #[test]
    fn a_pinned_window_is_above_a_later_window_of_another_task() {
        let value = serde_json::json!({
            "nodes": [],
            "windows": [
                {"z":0,"window":"window-1#0","id":"aa","type":1,"token":"t1","pinned":true},
                {"z":1,"window":"main","id":"bb","type":1,"token":"t2"},
            ],
        });
        let order: Vec<_> = windows_from_json(&value).into_iter().map(|w| w.label).collect();
        assert_eq!(order, ["main", "window-1#0"]);
    }

    #[test]
    fn cross_window_occlusion_uses_policy_z_order() {
        let probe = serde_json::json!({
            "windows": [
                {"z":0,"window":"Dialog#0","id":"aa","type":2,"token":"t1",
                 "bounds":"[100,100][900,900]","covers":["[100,100][900,900]"]},
                {"z":1,"window":"main","id":"bb","type":1,"token":"t1",
                 "bounds":"[0,0][1080,2400]","covers":["[0,0][1080,2400]"]},
            ],
            "nodes": [
                {"class":"android.widget.TextView","id":"dialog_text","window":"Dialog#0",
                 "bounds":"[200,200][800,800]","bounds_on_screen":"[200,200][800,800]",
                 "visible_bounds":"[200,200][800,800]","visible":true},
                {"class":"android.widget.TextView","id":"covered_main","window":"main",
                 "bounds":"[300,300][500,500]","bounds_on_screen":"[300,300][500,500]",
                 "visible_bounds":"[300,300][500,500]","visible":true},
                {"class":"android.widget.TextView","id":"free_main","window":"main",
                 "bounds":"[10,10][90,90]","bounds_on_screen":"[10,10][90,90]",
                 "visible_bounds":"[10,10][90,90]","visible":true},
            ],
            "truncated": false,
        });
        let tree = ui_tree_from_json(
            "p",
            FrameMeta::new(1, "t", "c", 1080, 2400, 420, "h", true),
            &probe,
        )
        .expect("tree");
        let order: Vec<(&str, i64)> = tree
            .windows
            .iter()
            .map(|w| (w.label.as_str(), w.z))
            .collect();
        assert_eq!(order, vec![("main", 0), ("Dialog#0", 1)]);
        let by_id = |id: &str| {
            tree.nodes
                .iter()
                .find(|n| n.resource_id == id)
                .expect("node")
        };
        assert!(!by_id("dialog_text").occluded);
        assert!(by_id("covered_main").occluded);
        assert!(!by_id("free_main").occluded);
    }

    /// A probe that predates the window block keeps its old shape: no window
    /// rows, no invented type, nodes unchanged.
    #[test]
    fn a_legacy_probe_without_windows_keeps_the_pre_layer1_shape() {
        let probe = serde_json::json!({
            "nodes": [{"class":"android.widget.TextView","id":"t","window":"main",
                       "bounds":"[0,0][10,10]","bounds_on_screen":"[0,0][10,10]"}],
        });
        let tree = ui_tree_from_json(
            "p",
            FrameMeta::new(1, "t", "c", 1080, 2400, 420, "h", true),
            &probe,
        )
        .expect("tree");
        assert!(tree.windows.is_empty());
        assert!(tree.nodes[0].window_kind.is_empty());
        assert_eq!(tree.nodes[0].window_z, None);
    }

    #[test]
    fn teardown_says_whether_the_process_tree_is_clean() {
        let dir = artifacts("teardown");
        let mut backend = EngineBackend::session(Box::new(FakeSession::live()));
        backend.launch(&launch_request(&dir)).expect("fake launch");
        let report = backend.teardown().expect("teardown");
        assert!(report.verified, "the fake verifies its (empty) tree");
        assert!(report.is_clean());
        // Closing again is harmless.
        assert!(backend.teardown().expect("second teardown").is_clean());
    }
}
