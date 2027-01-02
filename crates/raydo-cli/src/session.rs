//! `raydo observe` / `tap` / `key` / `swipe` / `logs` / `session` — the
//! stateful agent commands over an in-process [`AgentSession`].
//!
//! Each CLI invocation owns its session for the duration of the command; there
//! is no daemon yet (the task explicitly defers `raydo serve`). `--apk` seeds the
//! session with a real launch before the command runs, so
//! `raydo observe --apk counter.apk` observes the state a real launch reached.
//! Without `--apk` the session is a fresh, un-launched VM-less session: `observe`
//! then returns `not_ready` (never a blank image) and `tap`/`key`/`swipe` return
//! the input dispatcher's structured `NoWindowAtPoint`/`NoFocusedWindow`.
//!
//! The MCP server holds the same [`AgentSession`] across tool calls; use it when
//! a session must persist between requests.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError,
};
use raydo_runtime::session::{AgentSession, SessionError, SessionOptions};
use serde_json::{json, Value};

use crate::launch::session_error_envelope;
use crate::new_request_id;
use crate::serve;

use raydo_mcp::daemon::{self, DaemonClient};

fn start_session(timeout: u64) -> AgentSession {
    AgentSession::start(SessionOptions {
        wall_secs: timeout,
        ..SessionOptions::default()
    })
}

fn fail(request_id: &str, code: ErrorCode, message: impl Into<String>, details: Value) -> Envelope {
    Envelope::failure(
        request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::NativeRuntime,
        ProtocolError::new(code, message).with_details(details),
        Metrics::wall_ms(0),
    )
}

fn emit(envelope: &Envelope, json: bool) -> ExitCode {
    emit_with_text(envelope, json, None)
}

/// A tool's result rendered as the human lines after the status line.
///
/// Without one, text mode answers only with the envelope line (`req_…:
/// ok=true status=pass`), which is unreadable for a tool whose result *is* the
/// answer (`session list`: "how many sessions are live?" was only answerable
/// with `--json`).
type ResultText = fn(&Envelope) -> String;

fn emit_with_text(envelope: &Envelope, json: bool, text: Option<ResultText>) -> ExitCode {
    if json {
        crate::print_json(envelope);
    } else {
        // The request id is labelled as a *request*: it looked like a session
        // handle, so an agent tried `raydo session destroy req_…`.
        print!("{}", status_line(envelope));
        if envelope.status().is_pass() {
            if let (Some(render), Some(_)) = (text, envelope.result()) {
                print!("{}", render(envelope));
            }
        } else if let Some(error) = envelope.error() {
            eprintln!("  error: {}: {}", error.code, error.message);
        }
    }
    if envelope.status().is_pass() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn status_line(envelope: &Envelope) -> String {
    format!(
        "request {}: ok={} status={}\n",
        envelope.request_id(),
        envelope.ok(),
        envelope.status()
    )
}

fn daemon_base(session: &str) -> Value {
    json!({"request_id": new_request_id(), "session_id": session})
}

fn emit_daemon_call_with(
    mut client: DaemonClient,
    tool: &str,
    args: &Value,
    json: bool,
    text: Option<ResultText>,
) -> ExitCode {
    match client.call(tool, args) {
        Ok(envelope) => emit_with_text(&envelope, json, text),
        Err(e) => {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::Internal,
                format!("session daemon: {e}"),
                json!({"tool": tool}),
            );
            emit_with_text(&envelope, json, text)
        }
    }
}

/// Use a daemon that is already running. Top-level commands never auto-start.
fn call_running_daemon(tool: &str, args: &Value, json: bool) -> Option<ExitCode> {
    call_running_daemon_with(tool, args, json, None)
}

fn call_running_daemon_with(
    tool: &str,
    args: &Value,
    json: bool,
    text: Option<ResultText>,
) -> Option<ExitCode> {
    let client = serve::try_daemon()?;
    Some(emit_daemon_call_with(client, tool, args, json, text))
}

/// Use the daemon, starting one detached if needed (`raydo session …`).
fn call_ensure_daemon(tool: &str, args: &Value, json: bool) -> Option<ExitCode> {
    call_ensure_daemon_with(tool, args, json, None)
}

fn call_ensure_daemon_with(
    tool: &str,
    args: &Value,
    json: bool,
    text: Option<ResultText>,
) -> Option<ExitCode> {
    if !serve::daemon_enabled() {
        return None;
    }
    match serve::ensure_daemon() {
        Ok(client) => Some(emit_daemon_call_with(client, tool, args, json, text)),
        Err(e) => {
            let envelope = fail(&new_request_id(), ErrorCode::Internal, e, json!({}));
            Some(emit_with_text(&envelope, json, text))
        }
    }
}

/// Seed the session with a real launch when `--apk` was given.
fn maybe_launch(
    session: &AgentSession,
    apk: &Option<PathBuf>,
    request_id: &str,
) -> Option<Envelope> {
    let apk = apk.as_ref()?;
    match session.launch(apk) {
        Ok(_) => None,
        Err(err) => Some(session_error_envelope(request_id, &err)),
    }
}

// ---------------------------------------------------------------------------
// observe
// ---------------------------------------------------------------------------

/// Arguments for `raydo observe`.
#[derive(Debug, clap::Args)]
pub struct ObserveArgs {
    /// Session id label (default `s_cli`); the CLI session is process-local.
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Launch this APK first, then observe the state it reached.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Write the completed frame as PNG to this path (requires a frame).
    #[arg(long)]
    pub screenshot: Option<PathBuf>,

    /// Request the structured UI tree.
    #[arg(long)]
    pub tree: bool,

    /// Request the compact visible-text rendering.
    #[arg(long)]
    pub text: bool,

    /// Return the full tree inline instead of the compact screen (the full
    /// tree is always written to `tree_path`).
    #[arg(long)]
    pub full: bool,

    /// Compact-screen page cursor (`tree_next_cursor` from a previous reply).
    #[arg(long, default_value_t = 0)]
    pub cursor: usize,

    /// Maximum visible compact tree nodes (default 2000).
    #[arg(long)]
    pub max_nodes: Option<usize>,

    /// Explicitly request the frame (the default `observe` result). Mutually
    /// exclusive with `--tree`/`--text`; accepted so `observe --frame` works.
    #[arg(long)]
    pub frame: bool,

    /// Wall-clock ceiling for an `--apk` launch, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

fn observe_flag_conflict(
    frame: bool,
    tree: bool,
    text: bool,
    full: bool,
) -> Option<(&'static str, &'static str)> {
    if frame && (tree || text) {
        return Some(("`--frame` cannot be combined with `--tree`/`--text`", "frame"));
    }
    if full && text {
        return Some((
            "`--full` cannot be combined with `--text`; text renders the compact visible page",
            "full",
        ));
    }
    None
}

/// Run `raydo observe`.
pub fn observe(args: ObserveArgs) -> ExitCode {
    if let Some((message, field)) =
        observe_flag_conflict(args.frame, args.tree, args.text, args.full)
    {
        let envelope = fail(
            &new_request_id(),
            ErrorCode::InvalidArgument,
            message,
            json!({"field": field}),
        );
        return emit(&envelope, args.json);
    }
    let started = std::time::Instant::now();
    if args.apk.is_none() {
        let tool = if args.tree || args.text {
            "raydo_observe_tree"
        } else {
            "raydo_observe"
        };
        // Route `--screenshot` through the daemon too: the live Flutter session
        // only exists there. The daemon writes the PNG to this absolute path.
        let screenshot = args
            .screenshot
            .as_ref()
            .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()));
        let mut daemon_args = json!({
            "base": daemon_base(&args.session),
            "tree": args.tree,
            "text": args.text,
            "full": args.full,
            "cursor": args.cursor,
            "png": screenshot.is_some(),
            "screenshot": screenshot.as_ref().map(|p| p.display().to_string()),
        });
        if let Some(max_nodes) = args.max_nodes {
            daemon_args["max_nodes"] = json!(max_nodes);
        }
        if let Some(code) = call_running_daemon(tool, &daemon_args, args.json) {
            return code;
        }
        if serve::daemon_enabled() {
            let socket = raydo_mcp::daemon::socket_path();
            let envelope = fail(
                &new_request_id(),
                ErrorCode::SessionNotFound,
                format!(
                    "no session daemon is running on {}; `raydo observe --session {}` needs a live \
                     session",
                    socket.display(),
                    args.session
                ),
                json!({
                    "reason": "daemon_not_running",
                    "session_id": args.session,
                    "socket": socket.display().to_string(),
                }),
            );
            return emit(&envelope, args.json);
        }
    }
    let request_id = new_request_id();
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }

    let status = session.status().unwrap_or_else(|_| {
        // The worker should always answer status; a dead worker is reported
        // through the command's own error path below.
        empty_status()
    });

    // `--tree`/`--text` walk the live View hierarchy instead of the frame
    // store: a tree exists as soon as the app has built one, even before a
    // frame is published. An empty tree is never returned as a pass.
    if args.tree || args.text {
        let envelope = match session.observe_tree(2000) {
            Ok(tree) => {
                let mut result = json!({
                    "session_id": args.session,
                    "package": status.package.clone().unwrap_or_default(),
                    "stage_reached": status.stage_reached,
                    "windows": tree.windows,
                    "truncated": tree.truncated,
                    "tree": crate::observe_tree::tree_to_json(&tree),
                    "full_tree": args.full,
                    "cursor": args.cursor,
                });
                if let Some(max_nodes) = args.max_nodes {
                    result["max_nodes"] = json!(max_nodes);
                }
                if args.text {
                    let full_tree = crate::observe_tree::tree_to_json(&tree);
                    let opts = raydo_protocol::reply::TreeShapeOptions {
                        cursor: args.cursor,
                        page_size: raydo_protocol::reply::DEFAULT_PAGE_SIZE,
                        full: false,
                        artifacts_dir: None,
                        session: None,
                        max_nodes: Some(args.max_nodes.unwrap_or(2000).max(1)),
                        include_occluded: false,
                        ..Default::default()
                    };
                    let shaped = raydo_protocol::reply::shape_tree(&full_tree, None, &opts);
                    let page_nodes = shaped
                        .view
                        .get("nodes")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    result["text"] =
                        json!(raydo_protocol::reply::compact_page_text(page_nodes));
                    result["text_node_count"] = json!(shaped.total);
                    result["text_next_cursor"] = json!(shaped.next_cursor);
                }
                Envelope::pass(
                    &request_id,
                    ProtocolBackend::RaydoNative,
                    Fidelity::NativeRuntime,
                    Metrics::wall_ms(started.elapsed().as_millis() as u64),
                )
                .with_session_id(args.session.clone())
                .with_value_result(result)
                .with_capabilities(["ui.tree"])
            }
            Err(err) => session_error_envelope(&request_id, &err),
        };
        return emit(&envelope, args.json);
    }

    match session.observe(args.screenshot.clone()) {
        Ok(report) => {
            let frame = report.frame.as_ref().map(|frame| {
                json!({
                    "frame_seq": frame.frame_id,
                    "width": frame.width,
                    "height": frame.height,
                    "density": 0,
                    "content_hash": frame.content_hash,
                    "cause_id": frame.cause_id.to_string(),
                    "meaningful": !frame.pixels.is_empty(),
                })
            });
            let mut result = json!({
                "session_id": args.session,
                "package": status.package.clone().unwrap_or_default(),
                "stage_reached": report.stage_reached,
                "published_frames": report.published_frames,
                "frame": frame,
            });
            if let Some((path, bytes)) = &report.screenshot {
                result["screenshot"] = json!({"path": path, "bytes": bytes});
            }
            let envelope = Envelope::pass(
                &request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::NativeRuntime,
                Metrics::wall_ms(started.elapsed().as_millis() as u64),
            )
            .with_session_id(args.session.clone())
            .with_value_result(result)
            .with_capabilities(["ui.frame"]);
            emit(&envelope, args.json)
        }
        Err(err) => {
            let envelope = session_error_envelope(&request_id, &err);
            emit(&envelope, args.json)
        }
    }
}

fn empty_status() -> raydo_runtime::session::SessionState {
    raydo_runtime::session::SessionState {
        launched: false,
        package: None,
        apk: None,
        stage_reached: "none",
        published_frames: 0,
    }
}

// ---------------------------------------------------------------------------
// tap / key / swipe
// ---------------------------------------------------------------------------

/// Arguments for `raydo tap`.
#[derive(Debug, clap::Args)]
pub struct TapArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// X coordinate.
    pub x: Option<i32>,

    /// Y coordinate.
    pub y: Option<i32>,

    /// Tap the node whose text equals this label (requires a UI tree).
    #[arg(long = "text", allow_hyphen_values = true)]
    pub label: Option<String>,

    /// Tap the node whose `resource_id` equals this value (or its bare local
    /// name after `/`), the same value `observe --tree` exposes.
    #[arg(long = "id")]
    pub id: Option<String>,
    /// Tap the node whose `content_desc` equals this value — the accessibility
    /// label a React Native pressable carries its whole name in (for example
    /// `--content-desc "Search the dictionary"`). Exactly one visible
    /// match; several are `AMBIGUOUS_SELECTOR` with the candidates listed.
    #[arg(long = "content-desc", allow_hyphen_values = true)]
    pub content_desc: Option<String>,
    /// Tap the React Native node with this `testID` (resolves to the nearest
    /// clickable ancestor; requires an RN session).
    #[arg(long = "testID")]
    pub test_id: Option<String>,

    /// Launch this APK first, then tap.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Wall-clock ceiling for an `--apk` launch, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Run `raydo tap`.
pub fn tap(args: TapArgs) -> ExitCode {
    if args.apk.is_none() {
        let daemon_args = json!({
            "base": daemon_base(&args.session),
            "x": args.x,
            "y": args.y,
            "text": args.label,
            "id": args.id,
            "content_desc": args.content_desc,
            "testID": args.test_id,
        });
        if let Some(code) = call_running_daemon("raydo_tap", &daemon_args, args.json) {
            return code;
        }
    }
    let request_id = new_request_id();
    if let Some(desc) = &args.content_desc {
        if args.apk.is_none() {
            // A content description can only be resolved against a live tree,
            // which the daemon owns. Say so instead of falling back to a
            // tree-less session that cannot honour the selector.
            let envelope = fail(
                &request_id,
                ErrorCode::UnsupportedBackend,
                format!(
                    "`--content-desc {desc}` needs a live session in the `raydo serve` daemon \
                     (start one, or launch with `raydo launch --keep`); the stateless path has no \
                     UI tree to resolve it against"
                ),
                json!({"field": "content_desc", "engine": "daemon"}),
            );
            return emit(&envelope, args.json);
        }
    }
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }

    let result = if let Some(id) = &args.id {
        session.tap_id(id.clone())
    } else if let Some(test_id) = &args.test_id {
        // A testID selector only exists on a React Native tree, which is owned
        // by the session daemon's confined child; the stateless CLI cannot
        // resolve it.
        let envelope = fail(
            &request_id,
            ErrorCode::InvalidArgument,
            format!(
                "`--testID {test_id}` needs a live React Native session in the `raydo serve` daemon"
            ),
            json!({"field": "testID"}),
        );
        return emit(&envelope, args.json);
    } else if let Some(label) = &args.label {
        session.tap_text(label.clone())
    } else {
        match (args.x, args.y) {
            (Some(x), Some(y)) => session.tap(x as f32, y as f32),
            _ => {
                let envelope = fail(
                    &request_id,
                    ErrorCode::InvalidArgument,
                    "tap needs both `x` and `y`, `--text <label>`, `--id <resource_id>`, or `--testID <id>`",
                    json!({"field": "x/y"}),
                );
                return emit(&envelope, args.json);
            }
        }
    };
    finish_input(&session, &request_id, &args.session, args.json, result)
}

/// Arguments for `raydo key`.
#[derive(Debug, clap::Args)]
pub struct KeyArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Key code (`4` = BACK, `66` = ENTER) or a name (`back`, `home`, `enter`,
    /// `tab`, `delete`, `escape`, `menu`, `volume_up`, `volume_down`, `power`,
    /// `dpad_up`, `dpad_down`, `dpad_left`, `dpad_right`).
    pub code: String,

    /// Launch this APK first, then send the key.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Wall-clock ceiling for an `--apk` launch, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Run `raydo key`.
pub fn key(args: KeyArgs) -> ExitCode {
    if args.apk.is_none() {
        let daemon_args = json!({
            "base": daemon_base(&args.session),
            "code": args.code,
        });
        if let Some(code) = call_running_daemon("raydo_key", &daemon_args, args.json) {
            return code;
        }
    }
    let request_id = new_request_id();
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }
    let Some(code) = parse_key(&args.code) else {
        let envelope = fail(
            &request_id,
            ErrorCode::InvalidArgument,
            format!(
                "unknown key {:?}; accepted names: back, home, enter, tab, delete, escape, \
                 menu, volume_up, volume_down, power, dpad_up, dpad_down, dpad_left, \
                 dpad_right (or a numeric Android keycode)",
                args.code
            ),
            json!({"field": "code", "value": args.code}),
        );
        return emit(&envelope, args.json);
    };
    let result = session.key(code);
    finish_input(&session, &request_id, &args.session, args.json, result)
}

fn parse_key(value: &str) -> Option<i32> {
    if let Ok(code) = value.parse::<i32>() {
        return Some(code);
    }
    match value.to_ascii_lowercase().as_str() {
        "home" => Some(3),
        "back" => Some(4),
        "menu" => Some(82),
        "enter" => Some(66),
        "tab" => Some(61),
        "escape" => Some(111),
        "delete" => Some(67),
        "volume_up" => Some(24),
        "volume_down" => Some(25),
        "power" => Some(26),
        "dpad_up" => Some(19),
        "dpad_down" => Some(20),
        "dpad_left" => Some(21),
        "dpad_right" => Some(22),
        _ => None,
    }
}

/// Arguments for `raydo swipe`.
#[derive(Debug, clap::Args)]
pub struct SwipeArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Start X.
    pub x1: i32,
    /// Start Y.
    pub y1: i32,
    /// End X.
    pub x2: i32,
    /// End Y.
    pub y2: i32,

    /// Gesture duration in milliseconds.
    #[arg(long, default_value_t = 300)]
    pub duration_ms: u64,

    /// Hold the finger down at the start point for this many milliseconds before moving.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=30000))]
    pub hold_ms: Option<u64>,

    /// Number of interpolated motion steps.
    #[arg(long, default_value_t = 8)]
    pub steps: usize,

    /// Launch this APK first, then swipe.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Wall-clock ceiling for an `--apk` launch, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Run `raydo swipe`.
pub fn swipe(args: SwipeArgs) -> ExitCode {
    if args.apk.is_none() {
        let mut daemon_args = json!({
            "base": daemon_base(&args.session),
            "from": {"x": args.x1, "y": args.y1},
            "to": {"x": args.x2, "y": args.y2},
            "duration_ms": args.duration_ms,
        });
        if let Some(hold_ms) = args.hold_ms {
            daemon_args["hold_ms"] = json!(hold_ms);
        }
        if let Some(code) = call_running_daemon("raydo_swipe", &daemon_args, args.json) {
            return code;
        }
    }
    let request_id = new_request_id();
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }
    if args.hold_ms.is_some_and(|hold| hold > 0) {
        let envelope = fail(
            &request_id,
            ErrorCode::UnsupportedBackend,
            "`--hold-ms` needs the session daemon; start one or run without `RAYDO_NO_DAEMON`",
            json!({"field": "hold_ms"}),
        );
        return emit(&envelope, args.json);
    }
    let result = session.swipe(
        (args.x1 as f32, args.y1 as f32),
        (args.x2 as f32, args.y2 as f32),
        Duration::from_millis(args.duration_ms),
        args.steps.max(1),
    );
    finish_input(&session, &request_id, &args.session, args.json, result)
}

/// Arguments for `raydo scroll`.
///
/// A scroll is a vertical MotionEvent gesture: DOWN at `(x, y1)`, interpolated
/// MOVEs, UP at `(x, y2)`. It is the tool an agent uses to scroll a list that
/// has no scroll button; `raydo swipe` delivers the same sequence but `scroll`
/// names the intent and takes a single axis.
#[derive(Debug, clap::Args)]
pub struct ScrollArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// X coordinate of the gesture (finger stays on this column).
    pub x: i32,

    /// Start Y (finger down).
    pub y1: i32,

    /// End Y (finger up). A smaller `y2` scrolls content down (finger up).
    pub y2: i32,

    /// Gesture duration in milliseconds.
    #[arg(long, default_value_t = 300)]
    pub duration_ms: u64,

    /// Number of interpolated motion steps.
    #[arg(long, default_value_t = 8)]
    pub steps: usize,

    /// Launch this APK first, then scroll.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Wall-clock ceiling for an `--apk` launch, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Run `raydo scroll`.
pub fn scroll(args: ScrollArgs) -> ExitCode {
    if args.apk.is_none() {
        let daemon_args = json!({
            "base": daemon_base(&args.session),
            "from": {"x": args.x, "y": args.y1},
            "to": {"x": args.x, "y": args.y2},
            "duration_ms": args.duration_ms,
        });
        if let Some(code) = call_running_daemon("raydo_swipe", &daemon_args, args.json) {
            return code;
        }
    }
    let request_id = new_request_id();
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }
    let result = session.swipe(
        (args.x as f32, args.y1 as f32),
        (args.x as f32, args.y2 as f32),
        Duration::from_millis(args.duration_ms),
        args.steps.max(1),
    );
    finish_input(&session, &request_id, &args.session, args.json, result)
}

fn finish_input(
    _session: &AgentSession,
    request_id: &str,
    session_id: &str,
    json: bool,
    result: Result<raydo_runtime::session::InputReport, SessionError>,
) -> ExitCode {
    let envelope = match result {
        Ok(report) => Envelope::pass(
            request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            Metrics::wall_ms(0),
        )
        .with_session_id(session_id)
        .with_value_result(json!({
            "session_id": session_id,
            "action": report.kind,
            "accepted": report.accepted,
            "state_changed": report.state_changed,
            "input_ack_seq": report.ack_seqs.last().copied(),
            "text_path": report.path,
        }))
        .with_capabilities(["input"]),
        Err(err) => session_error_envelope(request_id, &err),
    };
    emit(&envelope, json)
}

// ---------------------------------------------------------------------------
// logs
// ---------------------------------------------------------------------------

/// Arguments for `raydo logs`.
#[derive(Debug, clap::Args)]
pub struct LogsArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Launch this APK first, then read its log buffer.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Wall-clock ceiling for an `--apk` launch, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Only keep records whose tag contains this substring (case-insensitive).
    #[arg(long)]
    pub tag: Option<String>,

    /// Only keep records at or above this logcat priority (`V`/`D`/`I`/`W`/`E`/`F`
    /// or `2`..=`7`). Defaults to `W`; pass `V` for the whole buffer.
    #[arg(long = "min-priority")]
    pub min_priority: Option<String>,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Run `raydo logs`.
pub fn logs(args: LogsArgs) -> ExitCode {
    if args.apk.is_none() {
        let daemon_args = json!({
            "base": daemon_base(&args.session),
            "tag": args.tag,
            "min_priority": args.min_priority,
        });
        if let Some(code) = call_running_daemon_with(
            "raydo_logs",
            &daemon_args,
            args.json,
            Some(session_logs_text),
        ) {
            return code;
        }
    }
    let request_id = new_request_id();
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }
    let envelope = match session.logs() {
        Ok(lines) => {
            let status = session.status().ok();
            // Default view: `W` and above (an agent reading logs wants the app's
            // problems, not 235 lines of SoLoader noise); `--min-priority V`
            // still returns the whole buffer, which is also what stays in
            // `logs/logcat.txt` on an artifacts run.
            let min_priority = match args.min_priority.as_deref() {
                Some(text) => raydo_runtime::session::parse_log_priority(text),
                None => Some(5),
            };
            let records: Vec<Value> =
                raydo_runtime::session::summarize_logs(&lines, args.tag.as_deref(), min_priority)
                    .into_iter()
                    .map(|record| {
                        let repeat = record.repeat_count;
                        let line = if repeat > 1 {
                            format!("{} (repeated {repeat} times)", record.line)
                        } else {
                            record.line.clone()
                        };
                        json!({
                            "priority": record.priority,
                            "tag": record.tag,
                            "message": record.message,
                            "line": line,
                            "repeat_count": repeat,
                        })
                    })
                    .collect();
            let kept = records
                .iter()
                .map(|r| r["repeat_count"].as_u64().unwrap_or(1))
                .sum::<u64>();
            let collapsed = kept - records.len() as u64;
            // An empty buffer is a real pass, but it is misleading right after a
            // launch that stopped before `Activity.onCreate`; carry the launch
            // stage so the agent can tell the two apart.
            let stage_reached = status.as_ref().map(|s| s.stage_reached).unwrap_or("none");
            Envelope::pass(
                &request_id,
                ProtocolBackend::RaydoNative,
                Fidelity::NativeRuntime,
                Metrics::wall_ms(0),
            )
            .with_session_id(args.session.clone())
            .with_value_result(json!({
                "session_id": args.session,
                "launched": status.as_ref().map(|s| s.launched).unwrap_or(false),
                "stage_reached": stage_reached,
                "total": lines.len(),
                "count": records.len(),
                "matched": records.len(),
                "collapsed": collapsed,
                "filter": {
                    "min_priority": args.min_priority.clone().unwrap_or_else(|| "W".to_string()),
                    "default_view": args.min_priority.is_none(),
                },
                "logs": records,
                "note": if records.is_empty() {
                    "empty is valid only if the app reached onCreate; check stage_reached (and `raydo launch`) before concluding anything"
                } else {
                    ""
                },
            }))
            .with_capabilities(["logs"])
        }
        Err(err) => session_error_envelope(&request_id, &err),
    };
    emit_with_text(&envelope, args.json, Some(session_logs_text))
}

fn session_logs_text(envelope: &Envelope) -> String {
    let Some(result) = envelope.result() else {
        return String::new();
    };
    let matched = result
        .get("matched")
        .and_then(Value::as_u64)
        .or_else(|| result.get("count").and_then(Value::as_u64))
        .unwrap_or(0);
    let total = result.get("total").and_then(Value::as_u64).unwrap_or(0);
    let mut out = String::new();
    if let Some(logs) = result.get("logs").and_then(Value::as_array) {
        for record in logs {
            if let Some(line) = record.get("line").and_then(Value::as_str) {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out.push_str(&format!("{matched} records matched (total {total})\n"));
    out
}

// ---------------------------------------------------------------------------
// session status|reset|close
// ---------------------------------------------------------------------------

/// Arguments of `raydo session reload`.
#[derive(Debug, clap::Args)]
pub struct SessionReloadArgs {
    /// Session id or label.
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// The new build. It must have the package and the signer of the running app.
    #[arg(long)]
    pub apk: PathBuf,

    /// Emit the standard Raydo JSON response envelope.
    #[arg(long)]
    pub json: bool,
}

/// Arguments common to the `raydo session` subcommands.
#[derive(Debug, clap::Args)]
pub struct SessionCmdArgs {
    /// Session id or label (positional form, e.g. `raydo session destroy s_cli`).
    #[arg(value_name = "SESSION")]
    pub session_id: Option<String>,

    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Launch this APK first.
    #[arg(long)]
    pub apk: Option<PathBuf>,

    /// Wall-clock ceiling for an `--apk` launch, in seconds.
    #[arg(long, default_value_t = 120)]
    pub timeout: u64,

    /// Only keep log records whose tag contains this substring (`session logs`).
    #[arg(long)]
    pub tag: Option<String>,

    /// Only keep log records at or above this priority (`session logs`).
    /// Defaults to `W`; pass `V` for the whole buffer.
    #[arg(long = "min-priority")]
    pub min_priority: Option<String>,

    #[arg(long, value_name = "task|app|data|all", help = "Reset scope (`task` keeps app data; `app`, `data` and `all` clear it).")]
    pub scope: Option<String>,

    #[arg(long, conflicts_with = "scope", help = "Keep app data (alias for `--scope task`).")]
    pub keep_data: bool,

    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

impl SessionCmdArgs {
    /// The addressed session: the positional id wins, `--session` stays as the
    /// default-bearing flag. Before this, `raydo session destroy s_cli` was a
    /// clap error ("unexpected argument") and only `--session` worked, while
    /// the printed request id looked like the handle an agent tried there.
    pub fn resolve_session(&self) -> String {
        self.session_id
            .clone()
            .unwrap_or_else(|| self.session.clone())
    }
}

/// Arguments for `raydo session list`.
#[derive(Debug, clap::Args)]
pub struct SessionListArgs {
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `raydo session observe`.
#[derive(Debug, clap::Args)]
pub struct SessionObserveArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    /// Request the structured UI tree.
    #[arg(long)]
    pub tree: bool,
    /// Request the compact visible-text rendering.
    #[arg(long)]
    pub text: bool,
    /// Return the full tree inline instead of the compact screen.
    #[arg(long)]
    pub full: bool,
    /// Compact-screen page cursor.
    #[arg(long, default_value_t = 0)]
    pub cursor: usize,
    /// Maximum visible compact tree nodes (default 2000).
    #[arg(long)]
    pub max_nodes: Option<usize>,
    /// Explicitly request the frame (the default result).
    #[arg(long)]
    pub frame: bool,
    /// Write the completed frame as PNG to this path.
    #[arg(long)]
    pub screenshot: Option<PathBuf>,
    /// P12b: strict/fast settle deadline in milliseconds (default: engine).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=600000))]
    pub settle_timeout_ms: Option<u64>,
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `raydo session tap`.
#[derive(Debug, clap::Args)]
pub struct SessionTapArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    /// X coordinate.
    pub x: Option<i32>,
    /// Y coordinate.
    pub y: Option<i32>,
    /// Tap the node whose text equals this label.
    #[arg(long = "text", allow_hyphen_values = true)]
    pub label: Option<String>,
    /// Tap the node whose `resource_id` equals this value.
    #[arg(long = "id")]
    pub id: Option<String>,
    /// Tap the node whose `content_desc` equals this value (the accessibility
    /// label RN pressables carry their name in); exactly one visible match.
    #[arg(long = "content-desc", allow_hyphen_values = true)]
    pub content_desc: Option<String>,
    /// Tap the React Native node with this `testID`.
    #[arg(long = "testID")]
    pub test_id: Option<String>,
    /// Pick the Nth match of the other selector fields, document order.
    #[arg(long)]
    pub index: Option<u32>,
    /// Tap the node with exactly these screen bounds (`[left,top][right,bottom]`).
    #[arg(long, value_name = "BOUNDS")]
    pub bounds: Option<String>,
    /// Settle rule for this input (`strict`, `fast` or `content`).
    #[arg(long, value_name = "MODE")]
    pub settle: Option<String>,
    /// P12b: strict/fast settle deadline in milliseconds (default: engine).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=600000))]
    pub settle_timeout_ms: Option<u64>,
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `raydo session long-press`.
#[derive(Debug, clap::Args)]
pub struct SessionLongPressArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    /// X coordinate.
    pub x: Option<i32>,
    /// Y coordinate.
    pub y: Option<i32>,
    /// Long-press the node whose text equals this label.
    #[arg(long = "text", allow_hyphen_values = true)]
    pub label: Option<String>,
    /// Long-press the node whose `resource_id` equals this value.
    #[arg(long = "id")]
    pub id: Option<String>,
    /// Long-press the node whose `content_desc` equals this value.
    #[arg(long = "content-desc", allow_hyphen_values = true)]
    pub content_desc: Option<String>,
    /// Hold duration in milliseconds (default 600).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=30000))]
    pub duration_ms: Option<u64>,
    /// Settle rule for this input (`strict`, `fast` or `content`).
    #[arg(long, value_name = "MODE")]
    pub settle: Option<String>,
    /// P12b: strict/fast settle deadline in milliseconds (default: engine).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=600000))]
    pub settle_timeout_ms: Option<u64>,
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `raydo session swipe`.
#[derive(Debug, clap::Args)]
pub struct SessionSwipeArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    /// Finger-down X coordinate.
    #[arg(long)]
    pub from_x: Option<i32>,
    /// Finger-down Y coordinate.
    #[arg(long)]
    pub from_y: Option<i32>,
    /// Finger-up X coordinate.
    #[arg(long)]
    pub to_x: Option<i32>,
    /// Finger-up Y coordinate.
    #[arg(long)]
    pub to_y: Option<i32>,
    /// Finger-down X coordinate (positional form).
    #[arg(value_name = "X1")]
    pub pos_from_x: Option<i32>,
    /// Finger-down Y coordinate (positional form).
    #[arg(value_name = "Y1")]
    pub pos_from_y: Option<i32>,
    /// Finger-up X coordinate (positional form).
    #[arg(value_name = "X2")]
    pub pos_to_x: Option<i32>,
    /// Finger-up Y coordinate (positional form).
    #[arg(value_name = "Y2")]
    pub pos_to_y: Option<i32>,
    /// Gesture direction (`up`, `down`, `left`, `right`).
    #[arg(long)]
    pub direction: Option<String>,
    /// Direction-based gesture length in pixels.
    #[arg(long)]
    pub distance: Option<u32>,
    /// Gesture duration in milliseconds (default 400; 120 with `--fling`).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=30000))]
    pub duration_ms: Option<u64>,
    /// Hold the finger down at the start point for this many milliseconds before moving.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=30000))]
    pub hold_ms: Option<u64>,
    /// A quick gesture (short duration, high velocity).
    #[arg(long)]
    pub fling: bool,
    /// Settle rule for this input (`strict`, `fast` or `content`).
    #[arg(long, value_name = "MODE")]
    pub settle: Option<String>,
    /// P12b: strict/fast settle deadline in milliseconds (default: engine).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=600000))]
    pub settle_timeout_ms: Option<u64>,
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `raydo session net`.
#[derive(Debug, clap::Args)]
pub struct SessionNetArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    /// `status`, `offline`, `online`, `delay`, `speed` or `hostport`.
    #[arg(default_value = "status", value_name = "ACTION")]
    pub action: String,
    /// Delay: one-way latency in milliseconds.
    #[arg(long)]
    pub ms: Option<u32>,
    /// Delay: jitter in milliseconds.
    #[arg(long = "jitter-ms")]
    pub jitter_ms: Option<u32>,
    /// Delay: packet loss percentage.
    #[arg(long = "loss-pct")]
    pub loss_pct: Option<u32>,
    /// Speed: downlink cap in kbps (0 clears the downlink cap).
    #[arg(long = "down-kbps")]
    pub down_kbps: Option<u32>,
    /// Speed: uplink cap in kbps (0 clears the uplink cap).
    #[arg(long = "up-kbps")]
    pub up_kbps: Option<u32>,
    /// Speed: named preset (`gsm`, `edge`, `umts`, `hsdpa`, `lte`, `full`).
    #[arg(long)]
    pub preset: Option<String>,
    /// Host-port: the host port to open for this session.
    #[arg(long)]
    pub port: Option<u16>,
    /// Host-port: open (`true`, default) or revoke (`false`).
    #[arg(long)]
    pub on: Option<bool>,
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `raydo session key`.
#[derive(Debug, clap::Args)]
pub struct SessionKeyArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    /// Key code (`4` = BACK, `66` = ENTER) or a name (`back`, `home`, `enter`,
    /// `tab`, `delete`, `escape`, `menu`, `volume_up`, `volume_down`, `power`,
    /// `dpad_up`, `dpad_down`, `dpad_left`, `dpad_right`).
    pub code: String,
    /// Settle rule for this input (`strict`, `fast` or `content`).
    #[arg(long, value_name = "MODE")]
    pub settle: Option<String>,
    /// P12b: strict/fast settle deadline in milliseconds (default: engine).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=600000))]
    pub settle_timeout_ms: Option<u64>,
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `raydo session text`.
#[derive(Debug, clap::Args)]
pub struct SessionTextArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    /// Text to type into the focused editor (positional form).
    pub text: Option<String>,
    /// Text to type into the focused editor (flag form, matching `raydo tap --text`).
    #[arg(long = "text", value_name = "TEXT", allow_hyphen_values = true)]
    pub text_flag: Option<String>,
    /// Clear the focused field (select all, then delete) before typing.
    #[arg(long)]
    pub clear: bool,
    /// Read the text from this file under RAYDO_ALLOWED_ROOTS; never echoed.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["text", "text_flag", "clear"])]
    pub from_file: Option<PathBuf>,
    /// Settle rule for this input (`strict`, `fast` or `content`).
    #[arg(long, value_name = "MODE")]
    pub settle: Option<String>,
    /// P12b: strict/fast settle deadline in milliseconds (default: engine).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..=600000))]
    pub settle_timeout_ms: Option<u64>,
    /// Emit the standard Raydo JSON envelope instead of a text summary.
    #[arg(long)]
    pub json: bool,
}

impl SessionTextArgs {
    /// The text from either the positional or the `--text` flag.
    fn resolve_text(&self) -> Result<String, String> {
        self.text_flag
            .clone()
            .or_else(|| self.text.clone())
            .ok_or_else(|| "missing text (pass it positionally or with `--text`)".to_string())
    }
}

/// `raydo session` subcommands. Every one talks to the `raydo serve` daemon and
/// auto-starts it when it is not running (unless `RAYDO_NO_DAEMON=1`).
#[derive(Debug, clap::Subcommand)]
pub enum SessionCommand {
    /// List the sessions the daemon is holding.
    List(SessionListArgs),
    /// Report the session's launched state and last reached stage.
    Status(SessionCmdArgs),
    /// Observe the session's latest frame or UI tree.
    Observe(SessionObserveArgs),
    /// Tap a point or a text label.
    Tap(SessionTapArgs),
    /// Long-press a point or a selector.
    LongPress(SessionLongPressArgs),
    /// Swipe between two points or in a direction.
    Swipe(SessionSwipeArgs),
    /// Scroll the session (same gesture and flags as `swipe`).
    Scroll(SessionSwipeArgs),
    /// Press a key code.
    Key(SessionKeyArgs),
    /// Control the session's network (`offline`, `online`, `status`, `delay`, `speed`, `hostport`).
    Net(SessionNetArgs),
    /// Type text into the focused editor (real InputConnection.commitText path).
    Text(SessionTextArgs),
    /// Read the guest log buffer.
    Logs(SessionCmdArgs),
    /// Seed, read or remove files in the app's private data directory.
    Files(SessionFilesArgs),
    /// MPROC1: run a session service control op (`--module`, `--op`, `--args`).
    ///
    /// `--module intents` is the capture and deep-link target: `--op open_url`
    /// delivers an `ACTION_VIEW` deep link, `--op pick_file` fulfills or
    /// cancels a captured file/photo picker via `content://com.raydo.picker/…`,
    /// `--op pick_tree` fulfills or cancels a captured directory tree picker,
    /// `--op last`/`list` read what the app shared or picked, `--op result`
    /// scripts a raw activity result, and `--op clear` empties the record.
    Ctl(SessionCtlArgs),
    /// Deliver an `ACTION_VIEW` deep link / App Link to a live session.
    OpenUrl(SessionOpenUrlArgs),
    /// Fulfill (with a host file) or cancel a captured file/photo picker intent.
    PickFile(SessionPickFileArgs),
    /// Start, stop or inspect a screen recording.
    Record(SessionRecordArgs),
    #[command(about = "Reset session state; default scope `task` restarts the guest and keeps app data.")]
    Reset(SessionCmdArgs),
    /// Run a new build of the app: swap it into the running process, or start
    /// the app again with its data when the change does not allow a swap.
    Reload(SessionReloadArgs),
    /// Destroy the session (idempotent).
    Destroy(SessionCmdArgs),
    /// Alias of `destroy`.
    Close(SessionCmdArgs),
}

/// Run `raydo session <subcommand>`.
pub fn session(command: SessionCommand) -> ExitCode {
    match command {
        SessionCommand::List(args) => session_list(args),
        SessionCommand::Status(args) => session_status(args),
        SessionCommand::Observe(args) => session_observe(args),
        SessionCommand::Tap(args) => session_tap(args),
        SessionCommand::LongPress(args) => session_long_press(args),
        SessionCommand::Swipe(args) => session_swipe(args),
        SessionCommand::Scroll(args) => session_swipe(args),
        SessionCommand::Key(args) => session_key(args),
        SessionCommand::Net(args) => session_net(args),
        SessionCommand::Text(args) => session_text(args),
        SessionCommand::Logs(args) => session_logs(args),
        SessionCommand::Files(args) => session_files(args),
        SessionCommand::Ctl(args) => session_ctl(args),
        SessionCommand::OpenUrl(args) => session_open_url(args),
        SessionCommand::PickFile(args) => session_pick_file(args),
        SessionCommand::Record(args) => session_record(args),
        SessionCommand::Reset(args) => session_reset(args),
        SessionCommand::Reload(args) => session_reload(args),
        SessionCommand::Destroy(args) => session_destroy(args),
        SessionCommand::Close(args) => session_destroy(args),
    }
}

fn session_list(args: SessionListArgs) -> ExitCode {
    let daemon_args = json!({"base": daemon_base("s_cli")});
    if let Some(code) = call_ensure_daemon_with(
        daemon::TOOL_LIST,
        &daemon_args,
        args.json,
        Some(session_list_text),
    ) {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session list` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": daemon::TOOL_LIST}),
    );
    emit(&envelope, args.json)
}

/// Text mode for `raydo session list`: the count and one line per session.
///
/// `0 sessions (art)` answers "is anything live?" without `--json`; each row
/// carries the id, the agent's launch label, the age and the guest's RSS (the
/// same hygiene fields `raydo_status` reports). Missing fields print `-` rather
/// than disappearing: an older daemon must still produce readable rows.
fn session_list_text(envelope: &Envelope) -> String {
    let Some(result) = envelope.result() else {
        return String::new();
    };
    let engine = result
        .get("engine")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let sessions = result
        .get("sessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out = format!(
        "{} session{} ({engine})\n",
        sessions.len(),
        if sessions.len() == 1 { "" } else { "s" }
    );
    for session in &sessions {
        let text = |key: &str| {
            session
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or("-")
        };
        let age = session
            .get("age_s")
            .and_then(Value::as_u64)
            .map_or_else(|| "-".to_string(), |secs| format!("{secs}s"));
        let rss = session
            .get("guest_rss_kb")
            .and_then(Value::as_u64)
            .map_or_else(|| "-".to_string(), |kb| format!("{kb} kB"));
        out.push_str(&format!(
            "  {}  label={}  age={age}  rss={rss}\n",
            text("session_id"),
            text("label"),
        ));
    }
    out
}

fn session_status(args: SessionCmdArgs) -> ExitCode {
    let daemon_args = json!({"base": daemon_base(&args.resolve_session())});
    if let Some(code) = call_ensure_daemon("raydo_status", &daemon_args, args.json) {
        return code;
    }
    run_status(args)
}

fn session_observe(args: SessionObserveArgs) -> ExitCode {
    if let Some((message, field)) =
        observe_flag_conflict(args.frame, args.tree, args.text, args.full)
    {
        let envelope = fail(
            &new_request_id(),
            ErrorCode::InvalidArgument,
            message,
            json!({"field": field}),
        );
        return emit(&envelope, args.json);
    }
    let tool = if args.tree || args.text {
        "raydo_observe_tree"
    } else {
        "raydo_observe"
    };
    let mut daemon_args = json!({
        "base": daemon_base(&args.session),
        "tree": args.tree,
        "text": args.text,
        "full": args.full,
        "cursor": args.cursor,
        "png": args.screenshot.is_some(),
        "screenshot": args.screenshot.as_ref().map(|p| p.display().to_string()),
    });
    // P12b's settle deadline is a property of the tree route: the reference
    // `raydo_observe` (frame/text) has no settle rule, so it is not sent there —
    // its closed schema rejects an argument it cannot honour.
    if tool == "raydo_observe_tree" {
        daemon_args["settle_timeout_ms"] = json!(args.settle_timeout_ms);
    }
    if let Some(max_nodes) = args.max_nodes {
        daemon_args["max_nodes"] = json!(max_nodes);
    }
    if let Some(code) = call_ensure_daemon(tool, &daemon_args, args.json) {
        return code;
    }
    observe(ObserveArgs {
        session: args.session,
        apk: None,
        screenshot: args.screenshot,
        tree: args.tree,
        text: args.text,
        full: args.full,
        cursor: args.cursor,
        max_nodes: args.max_nodes,
        frame: args.frame,
        timeout: 120,
        json: args.json,
    })
}

fn session_tap(args: SessionTapArgs) -> ExitCode {
    let mut daemon_args = json!({
        "base": daemon_base(&args.session),
        "x": args.x,
        "y": args.y,
        "text": args.label,
        "id": args.id,
        "content_desc": args.content_desc,
        "testID": args.test_id,
        "index": args.index,
        "bounds": args.bounds,
        "settle_timeout_ms": args.settle_timeout_ms,
    });
    if let Some(mode) = &args.settle {
        if !matches!(mode.as_str(), "strict" | "content" | "fast") {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                format!("settle must be \"strict\", \"fast\" or \"content\" (got {mode:?})"),
                json!({"field": "settle", "reason": "unknown settle mode"}),
            );
            return emit(&envelope, args.json);
        }
        daemon_args["settle"] = json!(mode);
    }
    if let Some(code) = call_ensure_daemon("raydo_tap", &daemon_args, args.json) {
        return code;
    }
    if args.index.is_some() || args.bounds.is_some() {
        let envelope = fail(
            &new_request_id(),
            ErrorCode::UnsupportedBackend,
            "`--index`/`--bounds` need the session daemon: the standalone tree has no selector candidates",
            json!({"engine": "daemon"}),
        );
        return emit(&envelope, args.json);
    }
    tap(TapArgs {
        session: args.session,
        x: args.x,
        y: args.y,
        label: args.label,
        id: args.id,
        content_desc: args.content_desc,
        test_id: args.test_id,
        apk: None,
        timeout: 120,
        json: args.json,
    })
}

fn session_long_press(args: SessionLongPressArgs) -> ExitCode {
    let mut action = json!({
        "kind": "long_press",
        "x": args.x,
        "y": args.y,
        "text": args.label,
        "id": args.id,
        "content_desc": args.content_desc,
    });
    if let Some(duration_ms) = args.duration_ms {
        action["duration_ms"] = json!(duration_ms);
    }
    let mut daemon_args = json!({
        "base": daemon_base(&args.session),
        "action": action,
        "settle_timeout_ms": args.settle_timeout_ms,
    });
    if let Some(mode) = &args.settle {
        if !matches!(mode.as_str(), "strict" | "content" | "fast") {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                format!("settle must be \"strict\", \"fast\" or \"content\" (got {mode:?})"),
                json!({"field": "settle", "reason": "unknown settle mode"}),
            );
            return emit(&envelope, args.json);
        }
        daemon_args["settle"] = json!(mode);
    }
    if let Some(code) = call_ensure_daemon("raydo_action", &daemon_args, args.json) {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session long-press` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_action"}),
    );
    emit(&envelope, args.json)
}

fn build_session_swipe_args(args: &SessionSwipeArgs) -> Result<Value, (&'static str, String)> {
    let positional = [
        args.pos_from_x,
        args.pos_from_y,
        args.pos_to_x,
        args.pos_to_y,
    ];
    let positional_any = positional.iter().any(Option::is_some);
    let positional_all = positional.iter().all(Option::is_some);
    let flagged_any = args.from_x.is_some()
        || args.from_y.is_some()
        || args.to_x.is_some()
        || args.to_y.is_some();
    if positional_any && !positional_all {
        return Err((
            "coordinates",
            "`session swipe` needs all four positional coordinates X1 Y1 X2 Y2".to_string(),
        ));
    }
    if positional_any && flagged_any {
        return Err((
            "coordinates",
            "`session swipe` takes either positional X1 Y1 X2 Y2 or --from-x/--from-y/--to-x/--to-y, not both"
                .to_string(),
        ));
    }
    let (from_x, from_y, to_x, to_y) = if positional_all {
        (
            args.pos_from_x,
            args.pos_from_y,
            args.pos_to_x,
            args.pos_to_y,
        )
    } else {
        (args.from_x, args.from_y, args.to_x, args.to_y)
    };
    let from_any = from_x.is_some() || from_y.is_some();
    let to_any = to_x.is_some() || to_y.is_some();
    if from_any && (from_x.is_none() || from_y.is_none()) {
        return Err((
            "from",
            "`session swipe` needs both `--from-x` and `--from-y`".to_string(),
        ));
    }
    if to_any && (to_x.is_none() || to_y.is_none()) {
        return Err((
            "to",
            "`session swipe` needs both `--to-x` and `--to-y`".to_string(),
        ));
    }
    if from_any != to_any {
        return Err((
            if from_any { "to" } else { "from" },
            "`session swipe` needs both `from` and `to` points".to_string(),
        ));
    }
    let mut daemon_args = json!({"fling": args.fling});
    if let Some(duration_ms) = args.duration_ms {
        daemon_args["duration_ms"] = json!(duration_ms);
    }
    if let Some(hold_ms) = args.hold_ms {
        daemon_args["hold_ms"] = json!(hold_ms);
    }
    if let (Some(x), Some(y)) = (from_x, from_y) {
        daemon_args["from"] = json!({"x": x, "y": y});
    }
    if let (Some(x), Some(y)) = (to_x, to_y) {
        daemon_args["to"] = json!({"x": x, "y": y});
    }
    if let Some(direction) = &args.direction {
        daemon_args["direction"] = json!(direction);
    }
    if let Some(distance) = args.distance {
        daemon_args["distance"] = json!(distance);
    }
    Ok(daemon_args)
}

fn session_swipe(args: SessionSwipeArgs) -> ExitCode {
    let mut daemon_args = match build_session_swipe_args(&args) {
        Ok(value) => value,
        Err((field, reason)) => {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                reason,
                json!({"field": field}),
            );
            return emit(&envelope, args.json);
        }
    };
    daemon_args["base"] = daemon_base(&args.session);
    if let Some(mode) = &args.settle {
        if !matches!(mode.as_str(), "strict" | "content" | "fast") {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                format!("settle must be \"strict\", \"fast\" or \"content\" (got {mode:?})"),
                json!({"field": "settle", "reason": "unknown settle mode"}),
            );
            return emit(&envelope, args.json);
        }
        daemon_args["settle"] = json!(mode);
    }
    if let Some(timeout) = args.settle_timeout_ms {
        daemon_args["settle_timeout_ms"] = json!(timeout);
    }
    if let Some(code) = call_ensure_daemon("raydo_swipe", &daemon_args, args.json) {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session swipe` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_swipe"}),
    );
    emit(&envelope, args.json)
}

fn session_key(args: SessionKeyArgs) -> ExitCode {
    let code_value = match args.code.trim().parse::<i64>() {
        Ok(numeric) => json!(numeric),
        Err(_) => json!(args.code),
    };
    let mut daemon_args = json!({
        "base": daemon_base(&args.session),
        "code": code_value,
        "settle_timeout_ms": args.settle_timeout_ms,
    });
    if let Some(mode) = &args.settle {
        if !matches!(mode.as_str(), "strict" | "content" | "fast") {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                format!("settle must be \"strict\", \"fast\" or \"content\" (got {mode:?})"),
                json!({"field": "settle", "reason": "unknown settle mode"}),
            );
            return emit(&envelope, args.json);
        }
        daemon_args["settle"] = json!(mode);
    }
    if let Some(code) = call_ensure_daemon("raydo_key", &daemon_args, args.json) {
        return code;
    }
    key(KeyArgs {
        session: args.session,
        code: args.code,
        apk: None,
        timeout: 120,
        json: args.json,
    })
}

fn cli_allowed_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(std::fs::canonicalize(&cwd).unwrap_or(cwd));
    }
    if let Some(extra) = std::env::var_os("RAYDO_ALLOWED_ROOTS") {
        for path in std::env::split_paths(&extra) {
            if let Ok(canonical) = path.canonicalize() {
                roots.push(canonical);
            }
        }
    }
    roots
}

fn session_net(args: SessionNetArgs) -> ExitCode {
    if !matches!(
        args.action.as_str(),
        "status" | "offline" | "online" | "delay" | "speed" | "hostport"
    ) {
        let envelope = fail(
            &new_request_id(),
            ErrorCode::InvalidArgument,
            format!(
                "unknown net action {:?}; use status, offline, online, delay, speed or hostport",
                args.action
            ),
            json!({"field": "action", "value": args.action}),
        );
        return emit(&envelope, args.json);
    }
    let mut daemon_args = json!({
        "base": daemon_base(&args.session),
        "action": args.action,
    });
    if let Some(ms) = args.ms {
        daemon_args["ms"] = json!(ms);
    }
    if let Some(jitter_ms) = args.jitter_ms {
        daemon_args["jitter_ms"] = json!(jitter_ms);
    }
    if let Some(loss_pct) = args.loss_pct {
        daemon_args["loss_pct"] = json!(loss_pct);
    }
    if let Some(down_kbps) = args.down_kbps {
        daemon_args["down_kbps"] = json!(down_kbps);
    }
    if let Some(up_kbps) = args.up_kbps {
        daemon_args["up_kbps"] = json!(up_kbps);
    }
    if let Some(preset) = args.preset {
        daemon_args["preset"] = json!(preset);
    }
    if let Some(port) = args.port {
        daemon_args["port"] = json!(port);
    }
    if let Some(on) = args.on {
        daemon_args["on"] = json!(on);
    }
    if let Some(code) =
        call_ensure_daemon(raydo_netd::net_ctl::NET_CTL_TOOL, &daemon_args, args.json)
    {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session net` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": raydo_netd::net_ctl::NET_CTL_TOOL}),
    );
    emit(&envelope, args.json)
}

fn session_text(args: SessionTextArgs) -> ExitCode {
    let text = if args.from_file.is_none() {
        match args.resolve_text() {
            Ok(text) if text.is_empty() && !args.clear => {
                let envelope = fail(
                    &new_request_id(),
                    ErrorCode::InvalidArgument,
                    "`text` must not be empty",
                    json!({"field": "text", "reason": "must not be empty"}),
                );
                return emit(&envelope, args.json);
            }
            Ok(text) => Some(text),
            Err(_) if args.clear => None,
            Err(reason) => {
                let envelope = fail(
                    &new_request_id(),
                    ErrorCode::InvalidArgument,
                    reason,
                    json!({"field": "text"}),
                );
                return emit(&envelope, args.json);
            }
        }
    } else {
        None
    };
    let from_file = args.from_file.as_ref().map(|path| {
        if path.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.clone())
        } else {
            path.clone()
        }
    });
    let mut daemon_args = json!({
        "base": daemon_base(&args.session),
        "settle_timeout_ms": args.settle_timeout_ms,
    });
    if let Some(text) = &text {
        daemon_args["text"] = json!(text);
    }
    if args.clear {
        daemon_args["clear"] = json!(true);
    }
    if let Some(path) = &from_file {
        daemon_args["from_file"] = json!(path.display().to_string());
        daemon_args["mask"] = json!(true);
    }
    if let Some(mode) = &args.settle {
        if !matches!(mode.as_str(), "strict" | "content" | "fast") {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                format!("settle must be \"strict\", \"fast\" or \"content\" (got {mode:?})"),
                json!({"field": "settle", "reason": "unknown settle mode"}),
            );
            return emit(&envelope, args.json);
        }
        daemon_args["settle"] = json!(mode);
    }
    if let Some(code) = call_ensure_daemon("raydo_text", &daemon_args, args.json) {
        return code;
    }
    let request_id = new_request_id();
    if args.clear {
        let envelope = fail(
            &request_id,
            ErrorCode::UnsupportedBackend,
            "`--clear` needs the session daemon: the standalone text path has no InputConnection",
            json!({"field": "clear", "engine": "daemon"}),
        );
        return emit(&envelope, args.json);
    }
    let text = if let Some(path) = &from_file {
        match raydo_mcp::safety::read_text_file(&path.display().to_string(), &cli_allowed_roots()) {
            Ok(text) => text,
            Err(reason) => {
                let code = if reason.contains("outside the allowed roots") {
                    ErrorCode::UnsafePath
                } else {
                    ErrorCode::InvalidArgument
                };
                let envelope = fail(
                    &request_id,
                    code,
                    format!("--from-file: {reason}"),
                    json!({"field": "from_file"}),
                );
                return emit(&envelope, args.json);
            }
        }
    } else {
        text.unwrap_or_default()
    };
    if text.is_empty() {
        let envelope = fail(
            &request_id,
            ErrorCode::InvalidArgument,
            "`text` must not be empty",
            json!({"field": "text", "reason": "must not be empty"}),
        );
        return emit(&envelope, args.json);
    }
    let session = start_session(120);
    let result = session.text(text);
    finish_input(&session, &request_id, &args.session, args.json, result)
}

fn session_logs(args: SessionCmdArgs) -> ExitCode {
    let session = args.resolve_session();
    let daemon_args = json!({
        "base": daemon_base(&session),
        "tag": args.tag,
        "min_priority": args.min_priority,
    });
    if let Some(code) = call_ensure_daemon_with(
        "raydo_logs",
        &daemon_args,
        args.json,
        Some(session_logs_text),
    ) {
        return code;
    }
    logs(LogsArgs {
        session,
        apk: None,
        timeout: args.timeout,
        tag: args.tag.clone(),
        min_priority: args.min_priority.clone(),
        json: args.json,
    })
}

/// Arguments for `raydo session files`.
#[derive(Debug, clap::Args)]
pub struct SessionFilesArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli", global = true)]
    pub session: String,
    /// Emit the standard Raydo JSON envelope instead of a summary.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: SessionFilesCommand,
}

#[derive(Debug, clap::Subcommand)]
pub enum SessionFilesCommand {
    /// Copy a host file into the app's private data directory.
    Push {
        /// Data-relative path (`shared_prefs/app_prefs.xml`, `files/a.bin`).
        path: String,
        /// Host file under RAYDO_ALLOWED_ROOTS.
        #[arg(long = "host-path")]
        host_path: PathBuf,
        /// Replace an existing destination file.
        #[arg(long)]
        overwrite: bool,
        /// Restart the task (keep app data) after a successful push.
        #[arg(long = "restart-task")]
        restart_task: bool,
    },
    /// Copy a file out of the app's private data directory.
    Pull {
        /// Data-relative path.
        path: String,
        /// Host destination under RAYDO_ALLOWED_ROOTS.
        #[arg(long = "host-path")]
        host_path: PathBuf,
        /// Replace an existing host file.
        #[arg(long)]
        overwrite: bool,
    },
    /// List one directory inside the app's private data directory.
    Ls {
        /// Data-relative directory path.
        path: String,
    },
    /// Remove one file or empty directory inside the app's private data directory.
    Rm {
        /// Data-relative path.
        path: String,
    },
    /// Copy a host file into the Session's shared storage volume.
    SharedPut {
        /// Path relative to the shared storage root (`Download/report.txt`).
        path: String,
        /// Host file under RAYDO_ALLOWED_ROOTS.
        #[arg(long = "host-path")]
        host_path: PathBuf,
        /// Replace an existing shared-storage file.
        #[arg(long)]
        overwrite: bool,
    },
    /// List one directory in the Session's shared storage volume.
    SharedLs {
        /// Path relative to the shared storage root (or `.` for the root).
        path: String,
    },
    /// Read one file from the Session's shared storage volume.
    SharedRead {
        /// Path relative to the shared storage root.
        path: String,
    },
    /// Remove one file or empty directory from the Session's shared storage volume.
    SharedRm {
        /// Path relative to the shared storage root.
        path: String,
    },
}

fn resolve_cli_host_path(path: &std::path::Path) -> String {
    if path.is_absolute() {
        return path.display().to_string();
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let resolved = std::path::absolute(path).unwrap_or_else(|_| cwd.join(path));
    resolved.display().to_string()
}

fn session_files_daemon_args(args: &SessionFilesArgs) -> Value {
    let mut daemon_args = json!({"base": daemon_base(&args.session)});
    match &args.command {
        SessionFilesCommand::Push {
            path,
            host_path,
            overwrite,
            restart_task,
        } => {
            daemon_args["op"] = json!("push");
            daemon_args["path"] = json!(path);
            daemon_args["host_path"] = json!(resolve_cli_host_path(host_path));
            daemon_args["overwrite"] = json!(overwrite);
            daemon_args["restart_task"] = json!(restart_task);
        }
        SessionFilesCommand::Pull {
            path,
            host_path,
            overwrite,
        } => {
            daemon_args["op"] = json!("pull");
            daemon_args["path"] = json!(path);
            daemon_args["host_path"] = json!(resolve_cli_host_path(host_path));
            daemon_args["overwrite"] = json!(overwrite);
        }
        SessionFilesCommand::Ls { path } => {
            daemon_args["op"] = json!("ls");
            daemon_args["path"] = json!(path);
        }
        SessionFilesCommand::Rm { path } => {
            daemon_args["op"] = json!("rm");
            daemon_args["path"] = json!(path);
        }
        SessionFilesCommand::SharedPut {
            path,
            host_path,
            overwrite,
        } => {
            daemon_args["op"] = json!("shared_put");
            daemon_args["path"] = json!(path);
            daemon_args["host_path"] = json!(resolve_cli_host_path(host_path));
            daemon_args["overwrite"] = json!(overwrite);
        }
        SessionFilesCommand::SharedLs { path } => {
            daemon_args["op"] = json!("shared_ls");
            daemon_args["path"] = json!(path);
        }
        SessionFilesCommand::SharedRead { path } => {
            daemon_args["op"] = json!("shared_read");
            daemon_args["path"] = json!(path);
        }
        SessionFilesCommand::SharedRm { path } => {
            daemon_args["op"] = json!("shared_rm");
            daemon_args["path"] = json!(path);
        }
    }
    daemon_args
}

fn session_files(args: SessionFilesArgs) -> ExitCode {
    let daemon_args = session_files_daemon_args(&args);
    if let Some(code) =
        call_ensure_daemon_with("raydo_files", &daemon_args, args.json, Some(session_files_text))
    {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session files` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_files"}),
    );
    emit(&envelope, args.json)
}

fn session_files_text(envelope: &Envelope) -> String {
    let Some(result) = envelope.result() else {
        return String::new();
    };
    let op = result.get("op").and_then(Value::as_str).unwrap_or("files");
    let path = result
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match op {
        "ls" | "shared_ls" => {
            let entries = result
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut out = format!("{} entr{} in {path}\n", entries.len(), if entries.len() == 1 { "y" } else { "ies" });
            for entry in entries {
                out.push_str(&format!(
                    "  {} {} {} {}\n",
                    entry.get("kind").and_then(Value::as_str).unwrap_or("-"),
                    entry.get("mode").and_then(Value::as_str).unwrap_or("-"),
                    entry.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                    entry.get("name").and_then(Value::as_str).unwrap_or("-"),
                ));
            }
            out
        }
        "rm" | "shared_rm" => format!(
            "removed {path} ({})\n",
            result.get("kind").and_then(Value::as_str).unwrap_or("entry")
        ),
        "read" | "shared_read" => {
            let mut out = format!(
                "{path}: {} bytes sha256={}\n",
                result.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                result.get("sha256").and_then(Value::as_str).unwrap_or("-")
            );
            if let Some(content) = result.get("content").and_then(Value::as_str) {
                out.push_str(content);
                if !content.ends_with('\n') {
                    out.push('\n');
                }
            }
            out
        }
        _ => {
            let mut out = format!(
                "{op} {path}: {} bytes sha256={}\n",
                result.get("bytes").and_then(Value::as_u64).unwrap_or(0),
                result.get("sha256").and_then(Value::as_str).unwrap_or("-")
            );
            if let Some(host) = result.get("host_path").and_then(Value::as_str) {
                out.push_str(&format!("  host: {host}\n"));
            }
            if result.get("restarted").and_then(Value::as_bool) == Some(true) {
                out.push_str("  restarted task; app data preserved\n");
            }
            if let Some(warning) = result.get("live_cache_warning").and_then(Value::as_str) {
                out.push_str(&format!("  warning: {warning}\n"));
            }
            out
        }
    }
}

/// Arguments for `raydo session ctl` (MPROC1).
#[derive(Debug, clap::Args)]
pub struct SessionCtlArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Session service to control (`intents`).
    #[arg(long, default_value = "intents")]
    pub module: String,

    /// The service's operation (`last`, `list`, `clear`, `result`, `open_url`, `pick_file`, `pick_tree`).
    #[arg(long)]
    pub op: String,

    /// Operation arguments, as JSON (e.g. `{"data":"content://…"}`).
    #[arg(long)]
    pub args: Option<String>,

    /// Emit the standard Raydo JSON envelope instead of a summary.
    #[arg(long)]
    pub json: bool,
}

fn session_ctl(args: SessionCtlArgs) -> ExitCode {
    // An argument string that is not JSON is refused here: the session must not
    // receive a silently empty argument map.
    let inner = match args.args.as_deref() {
        None => json!({}),
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) => value,
            Err(error) => {
                let envelope = fail(
                    &new_request_id(),
                    ErrorCode::InvalidArgument,
                    &format!("--args is not JSON: {error}"),
                    json!({"field": "args"}),
                );
                return emit(&envelope, args.json);
            }
        },
    };
    let daemon_args = json!({
        "base": daemon_base(&args.session),
        "module": args.module,
        "op": args.op,
        "args": inner,
    });
    if let Some(code) = call_ensure_daemon("raydo_service_ctl", &daemon_args, args.json) {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session ctl` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_service_ctl"}),
    );
    emit(&envelope, args.json)
}

fn session_reload(args: SessionReloadArgs) -> ExitCode {
    let apk = std::path::absolute(&args.apk).unwrap_or_else(|_| args.apk.clone());
    let daemon_args = json!({
        "base": daemon_base(&args.session),
        "module": "app",
        "op": "reload",
        "args": {"apk": apk},
    });
    if let Some(code) = call_ensure_daemon("raydo_service_ctl", &daemon_args, args.json) {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session reload` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_service_ctl"}),
    );
    emit(&envelope, args.json)
}

/// Arguments for `raydo session open-url`.
#[derive(Debug, clap::Args)]
pub struct SessionOpenUrlArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Deep link or App Link URL (e.g. `myapp://item/42` or `https://example.com/item/42`).
    pub url: String,

    /// Optional explicit target package name.
    #[arg(long)]
    pub package: Option<String>,

    /// Optional MIME type for `ACTION_VIEW`.
    #[arg(long = "mime-type")]
    pub mime_type: Option<String>,

    /// Optional Android Intent flags bitmask.
    #[arg(long)]
    pub flags: Option<i32>,

    /// Emit the standard Raydo JSON envelope instead of a summary.
    #[arg(long)]
    pub json: bool,
}

fn build_open_url_ctl_args(args: &SessionOpenUrlArgs) -> Result<Value, String> {
    let url = args.url.trim();
    if url.is_empty() {
        return Err("url must not be empty".to_string());
    }
    let mut inner = json!({ "url": url });
    if let Some(pkg) = args.package.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        inner["package"] = json!(pkg);
    }
    if let Some(mime) = args.mime_type.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        inner["mime_type"] = json!(mime);
    }
    if let Some(flags) = args.flags {
        inner["flags"] = json!(flags);
    }
    Ok(inner)
}

fn session_open_url(args: SessionOpenUrlArgs) -> ExitCode {
    let inner = match build_open_url_ctl_args(&args) {
        Ok(value) => value,
        Err(reason) => {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                reason,
                json!({"field": "url"}),
            );
            return emit(&envelope, args.json);
        }
    };
    let daemon_args = json!({
        "base": daemon_base(&args.session),
        "module": "intents",
        "op": "open_url",
        "args": inner,
    });
    if let Some(code) = call_ensure_daemon("raydo_service_ctl", &daemon_args, args.json) {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session open-url` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_service_ctl"}),
    );
    emit(&envelope, args.json)
}

/// Arguments for `raydo session pick-file`.
#[derive(Debug, clap::Args)]
pub struct SessionPickFileArgs {
    /// Session id label (default `s_cli`).
    #[arg(long, default_value = "s_cli")]
    pub session: String,

    /// Host file path to hand to the app via `content://com.raydo.picker/…` (positional).
    pub path: Option<PathBuf>,

    /// Host file path to hand to the app (flag form).
    #[arg(long = "path", value_name = "FILE")]
    pub path_flag: Option<PathBuf>,

    /// Cancel the pending picker (`RESULT_CANCELED`, `data = null`).
    #[arg(long)]
    pub cancel: bool,

    /// Override `_display_name` reported by `com.raydo.picker`.
    #[arg(long = "display-name")]
    pub display_name: Option<String>,

    /// Override MIME type reported by `com.raydo.picker`.
    #[arg(long = "mime-type")]
    pub mime_type: Option<String>,

    /// Allow write access (also enabled automatically for `ACTION_CREATE_DOCUMENT`).
    #[arg(long)]
    pub writable: bool,

    /// Optional captured picker sequence number to target.
    #[arg(long = "capture-seq")]
    pub capture_seq: Option<u64>,

    /// Emit the standard Raydo JSON envelope instead of a summary.
    #[arg(long)]
    pub json: bool,
}

fn build_pick_file_ctl_args(args: &SessionPickFileArgs) -> Result<Value, String> {
    let chosen_path = args.path_flag.as_ref().or(args.path.as_ref());
    if args.cancel && chosen_path.is_some() {
        return Err("`--cancel` cannot be combined with a file path".to_string());
    }
    let mut inner = if args.cancel {
        json!({ "cancel": true })
    } else if let Some(path) = chosen_path {
        let abs = std::fs::canonicalize(path).unwrap_or_else(|_| {
            if path.is_absolute() {
                path.clone()
            } else {
                std::env::current_dir()
                    .map(|cwd| cwd.join(path))
                    .unwrap_or_else(|_| path.clone())
            }
        });
        // The daemon takes the path as JSON text. A lossy conversion could
        // name a different file, so refuse instead.
        let Some(text) = abs.to_str() else {
            return Err(format!(
                "file path {abs:?} is not valid UTF-8; rename or copy the file to a UTF-8 path"
            ));
        };
        let mut obj = json!({ "path": text });
        if let Some(name) = args
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj["display_name"] = json!(name);
        }
        if let Some(mime) = args
            .mime_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj["mime_type"] = json!(mime);
        }
        if args.writable {
            obj["writable"] = json!(true);
        }
        obj
    } else {
        return Err("provide a file path (positional or `--path <FILE>`) or `--cancel`".to_string());
    };
    if let Some(seq) = args.capture_seq {
        inner["capture_seq"] = json!(seq);
    }
    Ok(inner)
}

fn session_pick_file(args: SessionPickFileArgs) -> ExitCode {
    let inner = match build_pick_file_ctl_args(&args) {
        Ok(value) => value,
        Err(reason) => {
            let envelope = fail(
                &new_request_id(),
                ErrorCode::InvalidArgument,
                reason,
                json!({"field": "path"}),
            );
            return emit(&envelope, args.json);
        }
    };
    let daemon_args = json!({
        "base": daemon_base(&args.session),
        "module": "intents",
        "op": "pick_file",
        "args": inner,
    });
    if let Some(code) = call_ensure_daemon("raydo_service_ctl", &daemon_args, args.json) {
        return code;
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session pick-file` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_service_ctl"}),
    );
    emit(&envelope, args.json)
}

#[derive(Debug, clap::Args)]
pub struct SessionRecordArgs {
    #[command(subcommand)]
    pub action: SessionRecordAction,
}

#[derive(Debug, clap::Subcommand)]
pub enum SessionRecordAction {
    Start(SessionRecordStartArgs),
    Stop(SessionRecordTargetArgs),
    Status(SessionRecordTargetArgs),
}

#[derive(Debug, clap::Args)]
pub struct SessionRecordTargetArgs {
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, clap::Args)]
pub struct SessionRecordStartArgs {
    #[arg(long, default_value = "s_cli")]
    pub session: String,
    #[arg(long)]
    pub max_fps: Option<u32>,
    #[arg(long)]
    pub scale: Option<f32>,
    #[arg(long, value_name = "frames|apng|mp4")]
    pub format: Option<String>,
    #[arg(long = "max-duration-ms")]
    pub max_duration_ms: Option<u64>,
    #[arg(long = "max-frames")]
    pub max_frames: Option<u64>,
    #[arg(long = "max-bytes")]
    pub max_bytes: Option<u64>,
    #[arg(long)]
    pub json: bool,
}

fn session_record_text(envelope: &Envelope) -> String {
    let Some(result) = envelope.result() else {
        return String::new();
    };
    let mut out = String::new();
    if let Some(id) = result.get("recording_id").and_then(Value::as_str) {
        out.push_str(&format!("recording {id}\n"));
    }
    if result.get("active").and_then(Value::as_bool) == Some(false)
        && result.get("recording_id").is_none()
        && result.get("manifest_path").is_none()
    {
        out.push_str("no active recording\n");
        return out;
    }
    let number = |key: &str| result.get(key).and_then(Value::as_u64);
    if let Some(frames) = number("frames") {
        let dropped = number("dropped").unwrap_or(0);
        let duration = number("duration_ms").unwrap_or(0);
        let fps = result.get("fps").and_then(Value::as_f64).unwrap_or(0.0);
        let vfr = result
            .get("variable_frame_rate")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let reason = result
            .get("stop_reason")
            .and_then(Value::as_str)
            .unwrap_or("");
        out.push_str(&format!(
            "frames={frames} dropped={dropped} duration_ms={duration} fps={fps:.3} variable_frame_rate={vfr}"
        ));
        if !reason.is_empty() {
            out.push_str(&format!(" stop_reason={reason}"));
        }
        out.push('\n');
    }
    if let Some(paths) = result.get("paths").and_then(Value::as_object) {
        for key in ["dir", "manifest", "apng", "mp4"] {
            if let Some(value) = paths.get(key).and_then(Value::as_str) {
                out.push_str(&format!("{key}: {value}\n"));
            }
        }
    }
    out
}

fn session_record(args: SessionRecordArgs) -> ExitCode {
    match args.action {
        SessionRecordAction::Start(start) => {
            let mut daemon_args = json!({
                "base": daemon_base(&start.session),
                "action": "start",
            });
            if let Some(value) = start.max_fps {
                daemon_args["max_fps"] = json!(value);
            }
            if let Some(value) = start.scale {
                daemon_args["scale"] = json!(value);
            }
            if let Some(value) = &start.format {
                daemon_args["format"] = json!(value);
            }
            if let Some(value) = start.max_duration_ms {
                daemon_args["max_duration_ms"] = json!(value);
            }
            if let Some(value) = start.max_frames {
                daemon_args["max_frames"] = json!(value);
            }
            if let Some(value) = start.max_bytes {
                daemon_args["max_bytes"] = json!(value);
            }
            if let Some(code) = call_ensure_daemon_with(
                "raydo_record",
                &daemon_args,
                start.json,
                Some(session_record_text),
            ) {
                return code;
            }
        }
        SessionRecordAction::Stop(target) => {
            let daemon_args = json!({
                "base": daemon_base(&target.session),
                "action": "stop",
            });
            if let Some(code) = call_ensure_daemon_with(
                "raydo_record",
                &daemon_args,
                target.json,
                Some(session_record_text),
            ) {
                return code;
            }
        }
        SessionRecordAction::Status(target) => {
            let daemon_args = json!({
                "base": daemon_base(&target.session),
                "action": "status",
            });
            if let Some(code) = call_ensure_daemon_with(
                "raydo_record",
                &daemon_args,
                target.json,
                Some(session_record_text),
            ) {
                return code;
            }
        }
    }
    let envelope = fail(
        &new_request_id(),
        ErrorCode::UnsupportedBackend,
        "`raydo session record` requires the session daemon; unset RAYDO_NO_DAEMON to enable it",
        json!({"tool": "raydo_record"}),
    );
    emit(&envelope, false)
}

fn session_reset(args: SessionCmdArgs) -> ExitCode {
    let scope = if args.keep_data {
        "task".to_string()
    } else {
        args.scope.clone().unwrap_or_else(|| "task".to_string())
    };
    if !matches!(scope.as_str(), "task" | "app" | "data" | "all") {
        let envelope = fail(
            &new_request_id(),
            ErrorCode::InvalidArgument,
            format!("reset scope must be one of task, app, data or all (got {scope:?})"),
            json!({"field": "scope", "value": scope}),
        );
        return emit(&envelope, args.json);
    }
    let daemon_args = json!({
        "base": daemon_base(&args.resolve_session()),
        "scope": scope,
    });
    if let Some(code) = call_ensure_daemon("raydo_reset", &daemon_args, args.json) {
        return code;
    }
    run_reset(args, &scope)
}

fn session_destroy(args: SessionCmdArgs) -> ExitCode {
    let daemon_args = json!({"base": daemon_base(&args.resolve_session())});
    if let Some(code) = call_ensure_daemon("raydo_destroy", &daemon_args, args.json) {
        return code;
    }
    run_close(args)
}

fn run_status(args: SessionCmdArgs) -> ExitCode {
    let request_id = new_request_id();
    let session_id = args.resolve_session();
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }
    let envelope = match session.status() {
        Ok(state) => Envelope::pass(
            &request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            Metrics::wall_ms(0),
        )
        .with_session_id(session_id.clone())
        .with_value_result(json!({
            "session_id": session_id,
            "launched": state.launched,
            "package": state.package,
            "apk": state.apk,
            "stage_reached": state.stage_reached,
            "published_frames": state.published_frames,
            "live": true,
        })),
        Err(err) => session_error_envelope(&request_id, &err),
    };
    emit(&envelope, args.json)
}

fn run_reset(args: SessionCmdArgs, scope: &str) -> ExitCode {
    let request_id = new_request_id();
    let session_id = args.resolve_session();
    let session = start_session(args.timeout);
    if let Some(envelope) = maybe_launch(&session, &args.apk, &request_id) {
        return emit(&envelope, args.json);
    }
    let envelope = match session.reset() {
        Ok(state) => Envelope::pass(
            &request_id,
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            Metrics::wall_ms(0),
        )
        .with_session_id(session_id.clone())
        .with_value_result(json!({
            "session_id": session_id,
            "scope": scope,
            "state_reset": true,
            "data_cleared": false,
            "note": "in-process session: the guest VFS and log sink are process-global, so app data is not cleared",
            "stage_reached": state.stage_reached,
        })),
        Err(err) => session_error_envelope(&request_id, &err),
    };
    emit(&envelope, args.json)
}

fn run_close(args: SessionCmdArgs) -> ExitCode {
    let request_id = new_request_id();
    let session_id = args.resolve_session();
    // `close` never launches; it just tears the (process-local) session down.
    start_session(args.timeout).close();
    let envelope = Envelope::pass(
        &request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::NativeRuntime,
        Metrics::wall_ms(0),
    )
    .with_session_id(session_id.clone())
    .with_value_result(json!({
        "session_id": session_id,
        "destroyed": true,
        "already_absent": false,
    }));
    emit(&envelope, args.json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pass_with(result: Value) -> Envelope {
        Envelope::pass(
            "req_test",
            ProtocolBackend::RaydoNative,
            Fidelity::NativeRuntime,
            Metrics::wall_ms(0),
        )
        .with_value_result(result)
    }

    #[test]
    fn session_list_text_answers_the_count_without_json() {
        let envelope = pass_with(json!({"sessions": [], "count": 0, "engine": "art"}));
        assert_eq!(session_list_text(&envelope), "0 sessions (art)\n");
    }

    #[test]
    fn session_list_text_prints_id_label_age_and_rss_per_session() {
        let envelope = pass_with(json!({
            "sessions": [
                {"session_id": "s_cli", "label": "counter", "age_s": 12, "guest_rss_kb": 204800},
                {"session_id": "mcp-1", "label": "", "age_s": 1, "guest_rss_kb": 1024},
            ],
            "count": 2,
            "engine": "art",
        }));
        let text = session_list_text(&envelope);
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("2 sessions (art)"));
        assert_eq!(
            lines.next(),
            Some("  s_cli  label=counter  age=12s  rss=204800 kB")
        );
        assert_eq!(lines.next(), Some("  mcp-1  label=-  age=1s  rss=1024 kB"));
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn session_list_text_keeps_rows_readable_when_fields_are_absent() {
        // An older daemon reports only the id: the row still prints, with `-`
        // for every hygiene field (never a silently missing row).
        let envelope = pass_with(json!({"sessions": [{"session_id": "s_cli"}]}));
        let text = session_list_text(&envelope);
        assert!(text.starts_with("1 session (unknown)\n"), "{text}");
        assert!(text.contains("  s_cli  label=-  age=-  rss=-"), "{text}");
    }

    #[test]
    fn text_status_line_labels_the_request_id() {
        let envelope = pass_with(json!({}));
        let line = status_line(&envelope);
        assert!(line.starts_with("request req_test: "), "{line}");
        assert!(line.contains("ok=true status=pass"), "{line}");
    }

    #[test]
    fn open_url_args_trim_and_omit_unset_fields() {
        let args = SessionOpenUrlArgs {
            session: "s_cli".to_string(),
            url: "  myapp://item/42  ".to_string(),
            package: Some("com.example.app".to_string()),
            mime_type: None,
            flags: Some(0x10000000),
            json: true,
        };
        let payload = build_open_url_ctl_args(&args).expect("valid open-url args");
        assert_eq!(payload["url"], "myapp://item/42");
        assert_eq!(payload["package"], "com.example.app");
        assert_eq!(payload["flags"], 0x10000000);
        assert!(payload.get("mime_type").is_none());

        let empty = SessionOpenUrlArgs {
            session: "s_cli".to_string(),
            url: "   ".to_string(),
            package: None,
            mime_type: None,
            flags: None,
            json: false,
        };
        assert!(build_open_url_ctl_args(&empty).is_err());
    }

    #[test]
    fn pick_file_args_support_path_cancel_and_reject_conflicts() {
        let cancel = SessionPickFileArgs {
            session: "s_cli".to_string(),
            path: None,
            path_flag: None,
            cancel: true,
            display_name: None,
            mime_type: None,
            writable: false,
            capture_seq: Some(3),
            json: false,
        };
        assert_eq!(
            build_pick_file_ctl_args(&cancel).unwrap(),
            json!({"cancel": true, "capture_seq": 3})
        );

        let missing = SessionPickFileArgs {
            session: "s_cli".to_string(),
            path: None,
            path_flag: None,
            cancel: false,
            display_name: None,
            mime_type: None,
            writable: false,
            capture_seq: None,
            json: false,
        };
        assert!(build_pick_file_ctl_args(&missing).is_err());

        let conflict = SessionPickFileArgs {
            session: "s_cli".to_string(),
            path: Some(PathBuf::from("/tmp/example.png")),
            path_flag: None,
            cancel: true,
            display_name: None,
            mime_type: None,
            writable: false,
            capture_seq: None,
            json: false,
        };
        assert!(build_pick_file_ctl_args(&conflict).is_err());

        let non_utf8 = SessionPickFileArgs {
            session: "s_cli".to_string(),
            path: Some(PathBuf::from(
                <std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(
                    b"/nonexistent-pick-\xff.pdf".to_vec(),
                ),
            )),
            path_flag: None,
            cancel: false,
            display_name: None,
            mime_type: None,
            writable: false,
            capture_seq: None,
            json: false,
        };
        let refusal = build_pick_file_ctl_args(&non_utf8).unwrap_err();
        assert!(refusal.contains("not valid UTF-8"), "{refusal}");

        let file = SessionPickFileArgs {
            session: "s_cli".to_string(),
            path: None,
            path_flag: Some(PathBuf::from("/tmp/nonexistent-pick-test.pdf")),
            cancel: false,
            display_name: Some("report.pdf".to_string()),
            mime_type: Some("application/pdf".to_string()),
            writable: true,
            capture_seq: Some(5),
            json: false,
        };
        let payload = build_pick_file_ctl_args(&file).unwrap();
        assert_eq!(payload["path"], "/tmp/nonexistent-pick-test.pdf");
        assert_eq!(payload["display_name"], "report.pdf");
        assert_eq!(payload["mime_type"], "application/pdf");
        assert_eq!(payload["writable"], true);
        assert_eq!(payload["capture_seq"], 5);
    }

    #[test]
    fn observe_rejects_full_with_text_and_frame_with_tree() {
        let frame_tree = observe_flag_conflict(true, true, false, false).expect("frame/tree");
        assert_eq!(frame_tree.1, "frame");
        let full_text = observe_flag_conflict(false, true, true, true).expect("full/text");
        assert_eq!(full_text.1, "full");
        assert!(full_text.0.contains("--full"));
        assert!(observe_flag_conflict(false, true, true, false).is_none());
        assert!(observe_flag_conflict(false, true, false, true).is_none());
    }

    #[test]
    fn session_swipe_omits_duration_when_unset_and_rejects_partial_points() {
        let make = |from: (Option<i32>, Option<i32>),
                    to: (Option<i32>, Option<i32>),
                    duration_ms: Option<u64>,
                    fling: bool| SessionSwipeArgs {
            session: "s_cli".to_string(),
            from_x: from.0,
            from_y: from.1,
            to_x: to.0,
            to_y: to.1,
            pos_from_x: None,
            pos_from_y: None,
            pos_to_x: None,
            pos_to_y: None,
            direction: Some("up".to_string()),
            distance: None,
            duration_ms,
            hold_ms: None,
            fling,
            settle: None,
            settle_timeout_ms: None,
            json: false,
        };
        let payload = build_session_swipe_args(&make((None, None), (None, None), None, true))
            .expect("valid fling swipe");
        assert_eq!(payload["fling"], json!(true));
        assert!(
            payload.get("duration_ms").is_none(),
            "a fling without --duration-ms must let the engine pick its 120 ms default: {payload}"
        );
        let payload = build_session_swipe_args(&make((None, None), (None, None), Some(250), false))
            .expect("explicit duration");
        assert_eq!(payload["duration_ms"], json!(250));

        let partial_from = make((Some(10), None), (None, None), Some(200), false);
        assert_eq!(build_session_swipe_args(&partial_from).unwrap_err().0, "from");
        let partial_to = make((None, None), (None, Some(20)), Some(200), false);
        assert_eq!(build_session_swipe_args(&partial_to).unwrap_err().0, "to");
        let from_without_to = make((Some(10), Some(20)), (None, None), Some(200), false);
        assert_eq!(build_session_swipe_args(&from_without_to).unwrap_err().0, "to");
        let to_without_from = make((None, None), (Some(10), Some(20)), Some(200), false);
        assert_eq!(build_session_swipe_args(&to_without_from).unwrap_err().0, "from");

        let mut positional = make((None, None), (None, None), None, false);
        positional.direction = None;
        positional.pos_from_x = Some(10);
        positional.pos_from_y = Some(20);
        positional.pos_to_x = Some(30);
        positional.pos_to_y = Some(40);
        let payload = build_session_swipe_args(&positional).expect("positional points");
        assert_eq!(payload["from"], json!({"x": 10, "y": 20}));
        assert_eq!(payload["to"], json!({"x": 30, "y": 40}));

        let mut partial_positional = make((None, None), (None, None), None, false);
        partial_positional.pos_from_x = Some(10);
        partial_positional.pos_from_y = Some(20);
        let error = build_session_swipe_args(&partial_positional).unwrap_err();
        assert_eq!(error.0, "coordinates");
        assert!(error.1.contains("X1 Y1 X2 Y2"), "{}", error.1);

        let mut mixed = make((Some(1), Some(2)), (Some(3), Some(4)), None, false);
        mixed.pos_from_x = Some(10);
        mixed.pos_from_y = Some(20);
        mixed.pos_to_x = Some(30);
        mixed.pos_to_y = Some(40);
        let error = build_session_swipe_args(&mixed).unwrap_err();
        assert_eq!(error.0, "coordinates");
        assert!(error.1.contains("not both"), "{}", error.1);
    }

    #[test]
    fn session_files_resolves_relative_host_path_against_cli_cwd() {
        let cwd = std::env::current_dir().unwrap();
        for command in [
            SessionFilesCommand::Push {
                path: "files/a.bin".to_string(),
                host_path: PathBuf::from("out/files.xml"),
                overwrite: false,
                restart_task: false,
            },
            SessionFilesCommand::Pull {
                path: "files/a.bin".to_string(),
                host_path: PathBuf::from("out/files.xml"),
                overwrite: false,
            },
        ] {
            let payload = session_files_daemon_args(&SessionFilesArgs {
                session: "s_cli".to_string(),
                json: false,
                command,
            });
            assert_eq!(payload["host_path"], json!(cwd.join("out/files.xml").display().to_string()));
        }
        assert_eq!(
            resolve_cli_host_path(std::path::Path::new("/abs/files.xml")),
            "/abs/files.xml"
        );
    }

    #[test]
    fn logs_text_reports_zero_records_when_the_filter_matches_nothing() {
        let envelope = pass_with(json!({
            "total": 40,
            "count": 0,
            "matched": 0,
            "logs": [],
        }));
        assert_eq!(session_logs_text(&envelope), "0 records matched (total 40)\n");
    }
}
