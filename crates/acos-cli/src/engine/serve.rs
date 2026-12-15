//! Real-ART sessions behind `acos serve` (W50).
//!
//! `acos serve` is the daemon/MCP transport agents actually use. Before W50 it
//! held only [`acos_mcp::SessionBackend`] sessions (the frozen Rust VM
//! `AgentSession`), so every launch through the socket died in the Rust VM and
//! no agent could reach a verdict. This module puts the **same real-ART
//! machinery** `acos verify --engine art` already uses
//! ([`super::art::ArtSession`], one `acos-art launch --interactive` guest per
//! session, the line-JSON tree/tap/frames protocol) behind the socket:
//!
//! * the default engine is `art`; the Rust VM stays reachable only through an
//!   explicit `engine: "rust-vm"`, and every reply from it is labelled
//!   `engine: "rust-vm, frozen"`;
//! * an unknown engine is a structured `UNSUPPORTED_BACKEND`, never a silent
//!   fallback to another engine;
//! * a verb ART cannot do (`acos_swipe`) returns a structured
//!   `UNSUPPORTED_BACKEND` naming the missing capability, never a fake success;
//! * every reply carries `engine`, `trust` and the evidence label
//!   (`host-pixel` when the reply hands over host-observed pixels,
//!   `guest-asserted` for the guest's own tree/logs/input acks), matching the
//!   provenance labels `verify` records (`crates/acos-cli/src/trust.rs`);
//! * `acos_reset` is the engine's honest reset: the guest process is stopped and
//!   the same APK is launched again in a fresh process with session-owned
//!   app-data (preserved by `task`, replaced by clearing scopes), so
//!   the frame after a reset is provably newer than the one before it;
//! * `acos_destroy` closes the guest and reports the teardown check
//!   (process group empty) — a survivor is a failure, never a quiet success.
//!
//! One ART guest per serve session id. The guest is owned by an
//! `Arc<Mutex<ArtSession>>`, so two connections addressing the same session
//! serialise instead of racing two input streams into one app.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use acos_mcp::{CallContext, SessionBackend as LegacyBackend};
use acos_protocol::commands::ResetScope;
use acos_protocol::reply::{self, TreeShapeOptions};
use acos_protocol::ui::{Bounds, UiNode, UiTree};
use acos_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, LogLevel, Metrics, ProtocolError,
    Selector,
};
use acos_verify::backend::LogRecord;
use acos_verify::BackendError;
use serde_json::{json, Value};

use crate::trust::Trust;

use super::art::{m5_now_us, m5_trace, p3_enabled, p3_trace, ArtSession, GuestExit};
use super::zygote_host::ZygoteHost;
use super::{Engine, SessionBackend};

/// The engine label every ART reply carries.
pub const ENGINE_ART: &str = "art";
/// The engine label every Rust VM reply carries. It is frozen by policy.
pub const ENGINE_RUST_VM: &str = "rust-vm, frozen";
/// The engine label for the confined native child (Flutter/RN/native), which is
/// real host native code, not the frozen Rust VM.
pub const ENGINE_NATIVE_CHILD: &str = "native-child";

/// The evidence label for pixels the host captured from the guest surface.
pub const EVIDENCE_HOST_PIXEL: &str = "host-pixel";
/// The evidence label for anything only the guest asserts (tree, logs, acks).
pub const EVIDENCE_GUEST_ASSERTED: &str = "guest-asserted";

/// A socket session held by this daemon.
struct HeldArtSession {
    apk: PathBuf,
    /// Where this guest's frames and its `session-exit.json` go. Needed to
    /// classify a lost guest (W55).
    artifacts: PathBuf,
    trust: Trust,
    /// The agent's `acos_launch {label}` (empty when unset): the human handle
    /// `session list` / `acos_status` print beside the session id.
    label: Mutex<String>,
    /// Optional sanitized display name for `acos view`.
    device_name: Mutex<Option<String>>,
    /// When the current launch started (ms since the epoch), for the `age_s`
    /// column of `session list`.
    started_ms: Mutex<u64>,
    /// SERVELEAK2/F3: the identity of the **launch** that currently owns this
    /// session id. Every `acos_launch` renews it, `session_list` reports it and a
    /// client that launched the session records it, so a client whose launch was
    /// replaced by another one can tell that the session is no longer its guest
    /// (and must not destroy it on exit).
    launch_token: Mutex<String>,
    /// Per-guest-instance token published in `LiveEntry.launch_token`. Unlike
    /// `launch_token` (which renews on idempotent relaunch of the same live
    /// guest), `guest_token` changes only when a brand-new guest process takes
    /// over the session id (a replacement launch or `acos_reset`), letting
    /// interactive `acos view` sockets reject commands targeted at a replaced
    /// guest (`SESSION_REPLACED`) without breaking live viewers on idempotent
    /// relaunch. Read and rotated only under `session`.
    guest_token: Mutex<String>,
    /// Last `guest_token` successfully persisted to the live-view registry
    /// (distinct from `guest_token`, which stays rotated even when a registry
    /// write fails so stale requests are never re-enabled).
    published_guest_token: Mutex<PublishedGuestToken>,
    /// Default verb settle inherited by `observe*`/input verbs when `settle`
    /// is omitted (`"content"` if launched with `settle: "content"`, else `"strict"`).
    default_settle: Mutex<&'static str>,
    /// `Mutex` because two connections may address the same session id; the
    /// guest takes one command at a time.
    session: Mutex<ArtSession>,
    /// METRO6: `acos_logs` symbolication results. Its own lock, so Metro is
    /// never contacted while `session` is held.
    rn_symbols: Mutex<acos_verify::symbolicate::SymbolicationMemo>,
    /// Per-session host-side visual annotation store (`acos_annotations`).
    annotations: Mutex<super::annotations::AnnotationStore>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum PublishedGuestToken {
    #[default]
    Unpublished,
    Published(String),
    Gone,
}

impl HeldArtSession {
    /// Record a (re)launch: its agent label and its start time. A launch on a
    /// live session is a new launch, so age restarts (the same rule
    /// `acos_status` uses for its owned sessions).
    fn note_launch(&self, label: &str) {
        *self.label.lock().unwrap_or_else(|e| e.into_inner()) = label.to_string();
        *self.started_ms.lock().unwrap_or_else(|e| e.into_inner()) = crate::live_registry::now_ms();
    }

    fn set_device_name(&self, name: Option<String>) {
        *self.device_name.lock().unwrap_or_else(|e| e.into_inner()) = name;
    }

    fn set_default_settle(&self, settle: &'static str) {
        *self
            .default_settle
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = if settle == "content" {
            "content"
        } else {
            "strict"
        };
    }

    #[allow(dead_code)]
    fn default_settle(&self) -> &'static str {
        *self
            .default_settle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn device_name(&self) -> Option<String> {
        self.device_name
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn label(&self) -> String {
        self.label.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn age_s(&self) -> u64 {
        let started = *self.started_ms.lock().unwrap_or_else(|e| e.into_inner());
        crate::live_registry::now_ms().saturating_sub(started) / 1000
    }

    fn guest_token(&self) -> String {
        self.guest_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Give the next guest instance a new identity; returns the old one.
    fn rotate_guest_token(&self) -> String {
        std::mem::replace(
            &mut self.guest_token.lock().unwrap_or_else(|e| e.into_inner()),
            new_launch_token(),
        )
    }

    fn published_guest_token_state(&self) -> PublishedGuestToken {
        self.published_guest_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn published_guest_token(&self) -> Option<String> {
        match self.published_guest_token_state() {
            PublishedGuestToken::Published(token) => Some(token),
            PublishedGuestToken::Unpublished | PublishedGuestToken::Gone => None,
        }
    }

    fn set_published_guest_token(&self, state: PublishedGuestToken) {
        *self
            .published_guest_token
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = state;
    }

    /// Renew and return this session's launch token (SERVELEAK2/F3).
    fn renew_launch_token(&self) -> String {
        let token = new_launch_token();
        *self.launch_token.lock().unwrap_or_else(|e| e.into_inner()) = token.clone();
        token
    }

    fn launch_token(&self) -> String {
        self.launch_token
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A fresh per-launch identity (SERVELEAK2/F3).
fn new_launch_token() -> String {
    let mut bytes = [0u8; 8];
    let read = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut bytes))
        .is_ok();
    if !read {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        bytes.copy_from_slice(&nanos.to_le_bytes());
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `/proc/<pid>/status` `VmRSS`, in KiB, for a live guest (`None` when the pid
/// is gone). `session_list` reports it so an agent sees what a parked session
/// costs; it is the guest's own RSS, not the whole tree's.
fn guest_rss_kb(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        let Some(rest) = line.strip_prefix("VmRSS:") else {
            continue;
        };
        return rest.split_whitespace().next()?.parse().ok();
    }
    None
}

/// Session routing for the daemon: which engine owns a session id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    Art,
    Legacy { native_child: bool },
}

/// The daemon's engine multiplexer.
pub struct ServeEngine {
    legacy: Arc<LegacyBackend>,
    default_engine: Engine,
    max_sessions: usize,
    artifacts_root: PathBuf,
    /// REL3D: what this daemon reports in `hello`/`ping` (crate version, build
    /// id, binary hash, pid, engine). A client compares it with its own before
    /// it sends any request.
    identity: acos_mcp::identity::Identity,
    /// VIEW1a: the live-view registry this daemon publishes its sessions to
    /// (`$XDG_RUNTIME_DIR/acos/live`, protocol v1 §5). It writes nothing until a
    /// session reaches ready.
    live: crate::live_registry::LiveRegistry,
    art: Mutex<HashMap<String, Arc<HeldArtSession>>>,
    routes: Mutex<HashMap<String, Route>>,
    /// ZPROD3: the daemon owns the persistent zygote keepers (`ACOS_ART_ZYGOTE=on`).
    /// One keeper per `ZygoteKey`, closed on serve exit: a keeper outlives
    /// sessions, never a serve.
    zygote: Arc<ZygoteHost>,
    /// Daemon Unix socket path published in `LiveEntry` so `acos view` can route
    /// interactive panel input back through this daemon's existing input path.
    serve_socket: Option<PathBuf>,
}

impl ServeEngine {
    /// Build the multiplexer.
    ///
    /// `artifacts_root` is where ART frame mirrors go; the default is
    /// `$ACOS_RUNTIME_DIR/art-sessions`, inside the daemon's private runtime
    /// directory (never `/tmp`, never the repo root).
    pub fn new(
        legacy: Arc<LegacyBackend>,
        default_engine: Engine,
        max_sessions: usize,
        artifacts_root: PathBuf,
    ) -> Self {
        Self::with_identity(legacy, default_engine, max_sessions, artifacts_root, false)
    }

    /// [`Self::new`] with the provenance a client needs to decide whether this
    /// daemon may be replaced: `auto_started` is true when a client started it
    /// (`acos session …`, the MCP server's private daemon) instead of an
    /// operator running `acos serve` in a terminal.
    pub fn with_identity(
        legacy: Arc<LegacyBackend>,
        default_engine: Engine,
        max_sessions: usize,
        artifacts_root: PathBuf,
        auto_started: bool,
    ) -> Self {
        // ZPROD3: keepers live inside the daemon's private runtime directory.
        let zygote = Arc::new(ZygoteHost::for_artifacts(&artifacts_root));
        let identity = acos_mcp::identity::Identity::daemon(default_engine.as_str(), auto_started);
        ServeEngine {
            legacy,
            default_engine,
            max_sessions: max_sessions.max(1),
            artifacts_root,
            identity,
            live: crate::live_registry::LiveRegistry::from_env(),
            art: Mutex::new(HashMap::new()),
            routes: Mutex::new(HashMap::new()),
            zygote,
            serve_socket: None,
        }
    }

    /// Record the daemon's Unix socket path so `LiveEntry` advertises where
    /// `acos view` should deliver interactive panel input.
    pub fn set_serve_socket(&mut self, socket: PathBuf) {
        self.serve_socket = Some(socket);
    }

    /// This daemon's identity (REL3D).
    #[must_use]
    pub fn identity(&self) -> &acos_mcp::identity::Identity {
        &self.identity
    }

    /// Number of sessions held (ART + legacy). Used by the idle-exit check and
    /// the `--max-sessions` cap; it never probes a guest.
    pub fn session_count(&self) -> usize {
        let art = self.art.lock().unwrap_or_else(|e| e.into_inner()).len();
        art + self.legacy.session_count()
    }

    /// Close every held ART guest (daemon shutdown). Returns how many were
    /// closed. The legacy backend's sessions die with the process as before.
    pub fn shutdown(&self) -> usize {
        let held: Vec<(String, Arc<HeldArtSession>)> = {
            let mut map = self.art.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().collect()
        };
        let count = held.len();
        for (id, held) in held {
            let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
            let _ = session.close();
            eprintln!("acos serve: closed ART session {id}");
        }
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        // ZPROD3 (design §3/§6): the keeper outlives sessions, never a serve.
        // Closing every keeper ends the zygote and every child it forked, so no
        // keeper or app child pid survives serve exit.
        self.zygote.shutdown_all();
        // VIEW1a: the daemon is exiting; no entry it published may survive it.
        self.live.remove_all();
        count
    }

    /// VIEW1a: publish one ready session to the live-view registry.
    fn publish_live(&self, id: &str, held: &HeldArtSession, session: &ArtSession) {
        let entry = self.live_entry(id, held, session);
        let token = entry.launch_token.clone();
        match self.live.write(&entry) {
            Ok(_) => {
                if let Some(token) = token {
                    held.set_published_guest_token(PublishedGuestToken::Published(token));
                }
            }
            Err(error) => {
                eprintln!(
                    "acos serve: live view: cannot publish session {id} to {}: {error}",
                    self.live.dir().display()
                );
            }
        }
    }

    /// The registry entry describing `session` as it is now.
    fn live_entry(
        &self,
        id: &str,
        held: &HeldArtSession,
        session: &ArtSession,
    ) -> crate::live_registry::LiveEntry {
        let (client_name, client_version) = self.live.client();
        crate::live_registry::LiveEntry {
            session_id: id.to_string(),
            daemon_pid: std::process::id(),
            launcher_pid: session.launcher_pid(),
            started_ms: crate::live_registry::now_ms(),
            client_name: client_name.to_string(),
            client_version: client_version.to_string(),
            project_dir: self.live.project_dir().to_string(),
            apk: session.apk_path().display().to_string(),
            package: session.package().to_string(),
            app_label: session.app_label().map(str::to_string),
            device_name: held.device_name(),
            watch_only: false,
            serve_socket: self
                .serve_socket
                .as_ref()
                .map(|path| path.display().to_string()),
            activity: session.activity().map(str::to_string),
            display: session.display_size(),
            stream_socket: session
                .stream_socket()
                .map(|path| path.display().to_string()),
            has_home: session.has_home(),
            launch_token: Some(held.guest_token()),
            // `acos view` runs in its own working directory, so a relative
            // `ACOS_SERVE_ARTIFACTS` must be resolved here.
            artifacts_dir: Some(
                std::path::absolute(&held.artifacts)
                    .unwrap_or_else(|_| held.artifacts.clone())
                    .display()
                    .to_string(),
            ),
        }
    }

    /// `acos_reset`: the guest process is replaced in place, so it gets a new
    /// identity and a new registry entry (its pid and stream socket changed).
    /// The caller holds `held.session`, so a control op validated against the
    /// old guest is refused once it gets the lock.
    fn reset_guest(
        &self,
        id: &str,
        held: &HeldArtSession,
        session: &mut ArtSession,
        args: &Value,
    ) -> Result<Value, BackendError> {
        // A refused request never touches the guest, so it keeps its identity.
        reset_scope_arg(args)?;
        reset_bind(args)?;
        let _ = held.rotate_guest_token();
        let mut republished = false;
        let outcome = reset(session, &held.artifacts, args, |fresh| {
            republished = true;
            self.republish_reset_guest(id, held, fresh);
        });
        if !republished {
            if let Some(published) = held.published_guest_token() {
                match self.live.remove_if_token(id, Some(&published)) {
                    Ok(_) => held.set_published_guest_token(PublishedGuestToken::Gone),
                    Err(error) => {
                        eprintln!("acos serve: live view: cannot remove session {id}: {error}");
                    }
                }
            }
        }
        outcome
    }

    /// Replace the live-view registry entry of a session whose guest was just
    /// replaced (`reset_guest`), tracking what is actually persisted.
    fn republish_reset_guest(&self, id: &str, held: &HeldArtSession, session: &ArtSession) {
        let entry = self.live_entry(id, held, session);
        let new_token = entry.launch_token.clone();
        let publish_result = match held.published_guest_token_state() {
            PublishedGuestToken::Unpublished => self.live.write(&entry).map(|_| true),
            PublishedGuestToken::Published(ref expected) => {
                self.live.replace_if_token(&entry, expected)
            }
            PublishedGuestToken::Gone => return,
        };
        match publish_result {
            Ok(true) => {
                if let Some(token) = new_token {
                    held.set_published_guest_token(PublishedGuestToken::Published(token));
                }
            }
            Ok(false) => {
                // Entry on disk is already removed or owned by a replacement
                // session; stop trying to replace or remove it.
                held.set_published_guest_token(PublishedGuestToken::Gone);
            }
            Err(error) => {
                eprintln!("acos serve: live view: cannot republish session {id}: {error}");
            }
        }
    }

    /// VIEW1a: refresh a session's `activity` in the registry.
    fn refresh_live_activity(&self, id: &str, held: &HeldArtSession, session: &ArtSession) {
        let Some(published) = held.published_guest_token() else {
            return;
        };
        if let Err(error) =
            self.live
                .update_activity_if_token(id, Some(&published), session.activity())
        {
            eprintln!("acos serve: live view: cannot update session {id} activity: {error}");
        }
    }

    /// The daemon's session list, ART sessions and legacy sessions merged.
    pub fn list_sessions(&self) -> Value {
        let mut merged = self.legacy.list_sessions();
        let mut sessions = merged
            .get("sessions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let art = self.art.lock().unwrap_or_else(|e| e.into_inner());
        for (id, held) in art.iter() {
            let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
            // A dead guest is reported as dead, with its own exit facts, never
            // as a live frame sequence (W55).
            let exit = session.liveness();
            let finished = exit.is_none() && session.task_finished();
            sessions.push(json!({
                "session_id": id,
                "launched": exit.is_none() && !finished,
                "package": session.package(),
                // FB5: the launcher activity and the guest's own pid, so the
                // owning MCP server can list its sessions with `activity` and a
                // guest RSS read from `/proc/<pid>/status`.
                "activity": session.activity(),
                "guest_pid": session.guest_pid(),
                // FB5 hygiene, now also on the daemon's own list: the agent's
                // label, how long this launch has been up, and what the guest
                // costs. `acos session list` (text) prints exactly these.
                "label": held.label(),
                "age_s": held.age_s(),
                "guest_rss_kb": session.guest_pid().and_then(guest_rss_kb),
                "apk": held.apk.display().to_string(),
                "stage_reached": "first_frame",
                "frame_seq": if exit.is_some() {
                    0
                } else {
                    session.frame_info().map(|f| f.0).unwrap_or(0)
                },
                "engine": ENGINE_ART,
                "boot_image": session.boot_image().cloned().unwrap_or(Value::Null),
                "mode": if exit.is_some() {
                    "dead"
                } else if finished {
                    "finished"
                } else {
                    "live"
                },
                "live": exit.is_none(),
                "task_finished": finished,
                "reason": if finished { "task_finished" } else { "" },
                "guest_exit": exit.as_ref().map(GuestExit::to_json),
                "native": true,
                "trust": held.trust.as_str(),
                // SERVELEAK2/F3: which launch owns the id right now, so a client
                // can check that the session it is about to destroy is still the
                // guest *it* launched.
                "session_token": held.launch_token(),
            }));
        }
        let count = sessions.len();
        merged["sessions"] = Value::Array(sessions);
        merged["count"] = json!(count);
        merged["engine"] = json!(self.default_engine.as_str());
        merged
    }

    fn route_of(&self, id: &str) -> Option<Route> {
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .copied()
    }

    fn set_route(&self, id: &str, route: Route) {
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), route);
    }

    fn held(&self, id: &str) -> Option<Arc<HeldArtSession>> {
        self.art
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    /// Serve one session-tool request.
    pub fn call(&self, tool: &str, args: &Value, ctx: &CallContext) -> Envelope {
        let request_id = request_id(args);
        let id = session_id(args);

        if tool == acos_mcp::identity::TOOL_HELLO {
            // REL3D: identity before any request. The client compares this with
            // its own build and refuses to use a daemon built from other code.
            return Envelope::pass(
                request_id,
                ProtocolBackend::AcosNative,
                Fidelity::NativeRuntime,
                Metrics::wall_ms(0),
            )
            .with_value_result(json!({
                "identity": self.identity,
                "engine": self.default_engine.as_str(),
                "sessions": self.session_count(),
                "trust": Trust::Trusted.as_str(),
                "evidence": EVIDENCE_NO_GUEST,
            }));
        }
        if tool == "ping" {
            return Envelope::pass(
                request_id,
                ProtocolBackend::AcosNative,
                Fidelity::NativeRuntime,
                Metrics::wall_ms(0),
            )
            .with_value_result(json!({
                "pong": true,
                "pid": std::process::id(),
                "engine": self.default_engine.as_str(),
                "default_engine": self.default_engine.as_str(),
                "sessions": self.session_count(),
                // REL3D: `ping` reports the same identity `hello` does, so a
                // status probe can never be answered without it.
                "identity": self.identity,
                "build_id": self.identity.build_id,
                "version": self.identity.version,
                "trust": Trust::Trusted.as_str(),
                "evidence": EVIDENCE_NO_GUEST,
            }));
        }
        if tool == "session_list" {
            return Envelope::pass(
                request_id,
                ProtocolBackend::AcosNative,
                Fidelity::NativeRuntime,
                Metrics::wall_ms(0),
            )
            .with_value_result(self.list_sessions());
        }

        // Engine selection: explicit wins; a held ART session wins over an
        // unspoken default (an agent that launched ART keeps talking to it).
        let explicit = match parse_engine_arg(args) {
            Ok(value) => value,
            Err(message) => {
                return unsupported_engine(&request_id, &message, self.default_engine);
            }
        };
        let held = self.held(&id);
        let art_target = match explicit {
            Some(Engine::RustVm) => None,
            Some(Engine::Art) => held.clone(),
            None => match self.route_of(&id) {
                Some(Route::Legacy { .. }) => None,
                Some(Route::Art) | None => held.clone(),
            },
        };
        if let (Some(Engine::RustVm), Some(_)) = (explicit, held.as_ref()) {
            if tool != "acos_destroy" {
                return art_failure(
                    &request_id,
                    Some(&id),
                    Trust::Trusted,
                    ErrorCode::SessionBusy,
                    format!(
                        "session `{id}` is held by the ART engine; `engine: rust-vm` cannot \
                         address it"
                    ),
                    json!({"held_engine": ENGINE_ART, "requested_engine": ENGINE_RUST_VM}),
                );
            }
        }

        match tool {
            "acos_launch" => self.call_launch(&request_id, &id, args, ctx, explicit),
            "acos_destroy" => self.call_destroy(&request_id, &id, args, ctx),
            "panel_touch" | "panel_key" | "panel_text" | "panel_rotate" | "panel_capability" => {
                if let Some(held) = held {
                    return self.call_panel(&request_id, &id, &held, tool, args);
                }
                art_failure(
                    &request_id,
                    Some(&id),
                    Trust::Trusted,
                    ErrorCode::SessionNotFound,
                    format!("no live ART session `{id}`; {tool} needs a launched session"),
                    json!({"engine": ENGINE_ART, "tool": tool}),
                )
            }
            _ => {
                if let Some(held) = art_target {
                    return self.call_art(&request_id, &id, &held, tool, args, &ctx.allowed_roots);
                }
                // Decide which engine owns this id without guessing: an
                // explicit engine wins, otherwise only a session this daemon
                // routed to the legacy backend may use it. Never silently fall
                // back to the Rust VM for an ART (or unknown) session.
                let wants_legacy = match explicit {
                    Some(Engine::RustVm) => true,
                    Some(Engine::Art) => false,
                    None => matches!(self.route_of(&id), Some(Route::Legacy { .. })),
                };
                if !wants_legacy {
                    return with_hint(
                        art_failure(
                            &request_id,
                            Some(&id),
                            Trust::Trusted,
                            ErrorCode::SessionNotFound,
                            format!("no live ART session `{id}`; {tool} needs a launched session"),
                            json!({
                                "engine": explicit.unwrap_or(self.default_engine).as_str(),
                                "tool": tool,
                            }),
                        ),
                        "Call acos_launch with this base.session_id first (the default engine \
                         is art). Use `engine: \"rust-vm\"` only if you explicitly want the \
                         frozen Rust VM.",
                    );
                }
                self.call_legacy(&request_id, &id, tool, args, ctx)
            }
        }
    }

    // -- launch ------------------------------------------------------------ //

    fn call_launch(
        &self,
        request_id: &str,
        id: &str,
        args: &Value,
        ctx: &CallContext,
        explicit: Option<Engine>,
    ) -> Envelope {
        let Some(apk_arg) = args.get("apk").and_then(Value::as_str) else {
            return art_failure(
                request_id,
                Some(id),
                Trust::Trusted,
                ErrorCode::InvalidArgument,
                "acos_launch needs a string `apk`",
                json!({"field": "apk"}),
            );
        };
        // The Rust loader (`native: true`) and Flutter (`flutter: true`) keep
        // the legacy confined-child route when no engine is specified. `rn: true`
        // is legacy-only (`engine: "rust-vm"`) because real ART boots React
        // Native APKs natively through the normal launcher path and must not be
        // hijacked into `rn-bridge-probe.dex` on the frozen VM path.
        let rust_loader = args.get("native").and_then(Value::as_bool).unwrap_or(false);
        let explicit_flutter = args
            .get("flutter")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let legacy_requested = rust_loader || explicit_flutter;
        if explicit == Some(Engine::Art) && rust_loader {
            return with_hint(
                art_failure(
                    request_id,
                    Some(id),
                    Trust::Trusted,
                    ErrorCode::UnsupportedBackend,
                    "`native: true` (the Rust loader) cannot be combined with engine: \"art\"",
                    json!({
                        "capability": "engine.art.native-loader",
                        "requested_engine": ENGINE_ART,
                        "fallback_used": false,
                    }),
                ),
                "ART has its own process and loads the APK's libraries itself: drop `native` and \
                 launch with engine: \"art\", or ask for engine: \"rust-vm\" to use the Rust loader.",
            );
        }
        let engine = explicit.unwrap_or(if legacy_requested {
            // Flutter/native sessions on the *default* route are real host
            // native code in a confined child, not the Rust VM; they keep the
            // legacy route and are labelled `native-child`.
            Engine::RustVm
        } else {
            self.default_engine
        });
        if engine == Engine::RustVm {
            if args.get("theme").is_some() {
                return art_failure(
                    request_id,
                    Some(id),
                    Trust::Trusted,
                    ErrorCode::UnsupportedBackend,
                    "theme requires the ART engine",
                    json!({"capability": "theme", "requested_engine": ENGINE_RUST_VM}),
                );
            }
            // Explicit Rust VM request (or a native-child APK): the legacy
            // route is frozen, and every reply is labelled with the engine that
            // actually ran.
            return self.call_legacy(request_id, id, "acos_launch", args, ctx);
        }
        self.launch_art(request_id, id, apk_arg, args, ctx)
    }

    fn launch_art(
        &self,
        request_id: &str,
        id: &str,
        apk_arg: &str,
        args: &Value,
        ctx: &CallContext,
    ) -> Envelope {
        let trust = trust_arg(args);
        let replace = match args.get("replace") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(other) => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::InvalidArgument,
                    format!("replace must be a boolean (got {})", json_kind(other)),
                    json!({"field": "replace"}),
                )
            }
        };
        let agent_label = args
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let device_name: Option<String> = match args.get("device_name") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => crate::live_registry::sanitize_device_name(s),
            Some(other) => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::InvalidArgument,
                    format!("device_name must be a string (got {})", json_kind(other)),
                    json!({"field": "device_name"}),
                )
            }
        };
        let display_requested = matches!(args.get("display"), Some(value) if !value.is_null());
        let display_override = match display_override_arg(args) {
            Ok(display) => display,
            Err(error) => return art_error(request_id, Some(id), trust, &error),
        };
        let verb_started = std::time::Instant::now();
        if let Err(error) = verbose_requested(args) {
            return art_error(request_id, Some(id), trust, &error);
        }
        // P9: launch consumes P1/P3b's settle vocabulary. `strict` is the
        // default and unchanged; `fast` binds the first traversal's probe sample
        // instead of waiting out the 150 ms quiet window. The reply says which
        // mode produced it, and a fast reply is never assertion evidence.
        let (settle, pixels) = match launch_bind(args) {
            Ok(bind) => bind,
            Err(error) => return art_error(request_id, Some(id), trust, &error),
        };
        // P12: `animations:"on"|"off"` is a launch-time choice (default on).
        // Every reply for the session states it.
        let animations: &'static str = match args.get("animations").and_then(Value::as_str) {
            None => "on",
            Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                "on" => "on",
                "off" => "off",
                other => {
                    return art_failure(
                        request_id,
                        Some(id),
                        trust,
                        ErrorCode::InvalidArgument,
                        format!("animations must be \"on\" or \"off\" (got {other:?})"),
                        json!({"field": "animations"}),
                    )
                }
            },
        };
        let settle_timeout_ms = match settle_timeout_arg(args) {
            Ok(value) => value,
            Err(error) => return art_error(request_id, Some(id), trust, &error),
        };
        // W7: app-window inset model, launch-time like `animations`. Defaults
        // to the process's `ACOS_WM_INSETS` (and then the compile-time default)
        // so `acos verify` and a direct `acos-art launch` agree.
        let insets: &'static str = match args.get("insets").and_then(Value::as_str) {
            None => match crate::engine::art::insets_mode_from_env() {
                "report" => "report",
                _ => "carve",
            },
            Some(value) => match acos_services::wms::parse_insets_mode(value) {
                Some(acos_services::wms::InsetsMode::Carve) => "carve",
                Some(acos_services::wms::InsetsMode::Report) => "report",
                None => {
                    return art_failure(
                        request_id,
                        Some(id),
                        trust,
                        ErrorCode::InvalidArgument,
                        format!("insets must be \"carve\" or \"report\" (got {value:?})"),
                        json!({"field": "insets"}),
                    )
                }
            },
        };
        let theme: &'static str = match args.get("theme").and_then(Value::as_str) {
            None => "light",
            Some(value) => match value.trim().to_ascii_lowercase().as_str() {
                "light" => "light",
                "dark" => "dark",
                other => {
                    return art_failure(
                        request_id,
                        Some(id),
                        trust,
                        ErrorCode::InvalidArgument,
                        format!("theme must be \"light\" or \"dark\" (got {other:?})"),
                        json!({"field": "theme"}),
                    )
                }
            },
        };
        // MPROC1: `extra_apks` installs more packages in this session beside the
        // launched APK (each at its own uid, with its own guest paths). Launch
        // time only, like `animations`/`insets`: a live session cannot gain a
        // package, so a differing list is refused by name.
        let extra_apks: Vec<std::path::PathBuf> = match args.get("extra_apks") {
            None => Vec::new(),
            Some(Value::Array(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let Some(raw) = item.as_str() else {
                        return art_failure(
                            request_id,
                            Some(id),
                            trust,
                            ErrorCode::InvalidArgument,
                            format!("extra_apks[{index}] must be a string APK path"),
                            json!({"field": format!("extra_apks[{index}]")}),
                        );
                    };
                    match acos_mcp::safety::validate_path(raw, &ctx.allowed_roots) {
                        Ok(path) => out.push(path),
                        Err(reason) => {
                            return art_failure(
                                request_id,
                                Some(id),
                                trust,
                                ErrorCode::InvalidArgument,
                                format!("refusing extra APK path `{raw}`: {reason}"),
                                json!({"field": format!("extra_apks[{index}]"), "apk": raw}),
                            )
                        }
                    }
                }
                out
            }
            Some(other) => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::InvalidArgument,
                    format!(
                        "extra_apks must be an array of APK paths (got {})",
                        json_kind(other)
                    ),
                    json!({"field": "extra_apks"}),
                )
            }
        };
        let app_files: Vec<acos_protocol::AppFile> = match args.get("app_files") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    if !item.is_object() {
                        return art_failure(
                            request_id,
                            Some(id),
                            trust,
                            ErrorCode::InvalidArgument,
                            format!("app_files[{index}] must be an object with path and host_path"),
                            json!({"field": format!("app_files[{index}]")}),
                        );
                    }
                    for key in item.as_object().expect("object").keys() {
                        if key != "path" && key != "host_path" {
                            return art_failure(
                                request_id,
                                Some(id),
                                trust,
                                ErrorCode::InvalidArgument,
                                format!("app_files[{index}] has unknown field `{key}`"),
                                json!({"field": format!("app_files[{index}].{key}")}),
                            );
                        }
                    }
                    let (Some(path), Some(host_path)) = (
                        item.get("path").and_then(Value::as_str),
                        item.get("host_path").and_then(Value::as_str),
                    ) else {
                        return art_failure(
                            request_id,
                            Some(id),
                            trust,
                            ErrorCode::InvalidArgument,
                            format!("app_files[{index}] needs string `path` and `host_path`"),
                            json!({"field": format!("app_files[{index}]")}),
                        );
                    };
                    match crate::engine::app_files::resolve_spec(path, host_path, &ctx.allowed_roots)
                    {
                        Ok(spec) => out.push(spec),
                        Err(reason) => {
                            return art_failure(
                                request_id,
                                Some(id),
                                trust,
                                ErrorCode::UnsafePath,
                                format!("refusing app_files[{index}] `{path}`: {reason}"),
                                json!({
                                    "field": format!("app_files[{index}]"),
                                    "path": path,
                                    "host_path": host_path,
                                    "allowed_roots": ctx.allowed_roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
                                }),
                            )
                        }
                    }
                }
                let mut seen = std::collections::BTreeSet::new();
                for (index, file) in out.iter().enumerate() {
                    if !seen.insert(file.path.clone()) {
                        return art_failure(
                            request_id,
                            Some(id),
                            trust,
                            ErrorCode::InvalidArgument,
                            format!("duplicate app_files path `{}` at index {index}", file.path),
                            json!({"field": format!("app_files[{index}].path")}),
                        );
                    }
                }
                out
            }
            Some(other) => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::InvalidArgument,
                    format!("app_files must be an array (got {})", json_kind(other)),
                    json!({"field": "app_files"}),
                )
            }
        };
        // MPROC7: the launcher's idle kill, launch-time like `extra_apks`.
        // `0` disables it. The same value the scenario launch step carries and
        // `acos-art launch --idle-kill-seconds` takes. An explicit JSON `null`
        // means "not provided" (JSON has no absent-vs-None distinction for a
        // client that serialises an `Option` naively), never 0 and never an
        // invalid integer: the old reading rejected `null` and broke every
        // `acos launch --keep` (GL1).
        let idle_kill_seconds = match idle_kill_seconds_arg(args) {
            Ok(seconds) => seconds,
            Err(value) => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::InvalidArgument,
                    "idle_kill_seconds must be an integer in 0..=86400 (0 disables the idle                          kill)"
                        .to_string(),
                    json!({"field": "idle_kill_seconds", "value": value}),
                )
            }
        };
        let idle_kill_requested = idle_kill_seconds.is_some();
        // LAUNCHEXTRAS: `intent_action`, `data` and typed `extras` are
        // launch-time like `animations`/`extra_apks`. A `parcelable` extra is
        // refused by name here, before a guest exists (the encoder cannot send
        // it and silently dropping it would be the WVFAIR bug again).
        let (launch_intent, intent_requested) = match launch_intent_arg(args) {
            Ok(value) => value,
            Err(error) => return art_error(request_id, Some(id), trust, &error),
        };
        if let Some(detail) = launch_intent.unsupported_detail() {
            return art_failure(
                request_id,
                Some(id),
                trust,
                ErrorCode::UnsupportedAndroidApi,
                detail,
                json!({"field": "extras", "extra_type": "parcelable"}),
            );
        }
        let apk = match acos_mcp::safety::validate_path(apk_arg, &ctx.allowed_roots) {
            Ok(path) => path,
            Err(reason) => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::InvalidArgument,
                    format!("refusing APK path `{apk_arg}`: {reason}"),
                    json!({"apk": apk_arg}),
                );
            }
        };
        // A previous guest for this id that has died is never served. Its frame
        // is discarded and a fresh guest replaces it below; the reply says so.
        let mut replaced_guest: Option<Value> = None;
        if let Some(held) = self.held(id) {
            if held.apk != apk {
                return with_hint(
                    art_failure(
                        request_id,
                        Some(id),
                        held.trust,
                        ErrorCode::InvalidArgument,
                        format!(
                            "session `{id}` already runs {}; it cannot switch to {}",
                            held.apk.display(),
                            apk.display()
                        ),
                        json!({
                            "held_apk": held.apk.display().to_string(),
                            "requested_apk": apk.display().to_string(),
                        }),
                    ),
                    "One serve session is one ART guest. Call acos_destroy for this session id, \
                     then acos_launch the other APK.",
                );
            }
            let dead = {
                let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
                // P12: animations are launch-time. A relaunch of a live session
                // cannot silently change them.
                if args.get("animations").is_some() && session.animations() != animations {
                    return with_hint(
                        art_failure(
                            request_id,
                            Some(id),
                            held.trust,
                            ErrorCode::InvalidArgument,
                            format!(
                                "session `{id}` runs with animations:{} and a live session cannot \
                                 change it",
                                session.animations()
                            ),
                            json!({
                                "held_animations": session.animations(),
                                "requested_animations": animations,
                            }),
                        ),
                        "animations is launch-time: call acos_destroy for this session id, then \
                         acos_launch with the new choice.",
                    );
                }
                if args.get("extra_apks").is_some() && session.extra_apks() != extra_apks {
                    return with_hint(
                        art_failure(
                            request_id,
                            Some(id),
                            held.trust,
                            ErrorCode::InvalidArgument,
                            format!(
                                "session `{id}` already runs with {} extra package(s) and a live \
                                 session cannot change its installed packages",
                                session.extra_apks().len()
                            ),
                            json!({
                                "held_extra_apks": extra_apks_json(session.extra_apks()),
                                "requested_extra_apks": extra_apks_json(&extra_apks),
                            }),
                        ),
                        "extra_apks is launch-time: call acos_destroy for this session id, \
                         then acos_launch with the package set you want.",
                    );
                }
                if idle_kill_requested && session.idle_kill_seconds() != idle_kill_seconds {
                    return with_hint(
                        art_failure(
                            request_id,
                            Some(id),
                            held.trust,
                            ErrorCode::InvalidArgument,
                            format!(
                                "session `{id}` runs with idle_kill_seconds={} and a live session \
                                 cannot change it",
                                session
                                    .idle_kill_seconds()
                                    .map(|s| s.to_string())
                                    .unwrap_or_else(|| "default".into())
                            ),
                            json!({
                                "held_idle_kill_seconds": session.idle_kill_seconds(),
                                "requested_idle_kill_seconds": idle_kill_seconds,
                            }),
                        ),
                        "idle_kill_seconds is launch-time: call acos_destroy for this session id, \
                         then acos_launch with the value you want.",
                    );
                }
                if intent_requested && session.intent() != &launch_intent {
                    return with_hint(
                        art_failure(
                            request_id,
                            Some(id),
                            held.trust,
                            ErrorCode::InvalidArgument,
                            format!(
                                "session `{id}` was launched with a different Intent and a live                                  session cannot replace it (the activity already received it)"
                            ),
                            json!({
                                "held_intent": session.intent(),
                                "requested_intent": launch_intent,
                            }),
                        ),
                        "intent_action/data/extras are launch-time: call acos_destroy for this                          session id, then acos_launch with the Intent you want.",
                    );
                }
                if args.get("insets").is_some() && session.insets() != insets {
                    return with_hint(
                        art_failure(
                            request_id,
                            Some(id),
                            held.trust,
                            ErrorCode::InvalidArgument,
                            format!(
                                "session `{id}` runs with insets:{} and a live session cannot \
                                 change it",
                                session.insets()
                            ),
                            json!({
                                "held_insets": session.insets(),
                                "requested_insets": insets,
                            }),
                        ),
                        "insets is launch-time: call acos_destroy for this session id, then \
                         acos_launch with the new choice.",
                    );
                }
                if args.get("theme").is_some() && session.theme() != theme {
                    return with_hint(
                        art_failure(
                            request_id,
                            Some(id),
                            held.trust,
                            ErrorCode::InvalidArgument,
                            format!(
                                "session `{id}` runs with theme:{} and a live launch cannot \
                                 change it",
                                session.theme()
                            ),
                            json!({
                                "held_theme": session.theme(),
                                "requested_theme": theme,
                            }),
                        ),
                        "theme is launch-time on acos_launch: use acos_service_ctl {module: \"ui\", op: \"set_theme\", args: {\"theme\": \"dark\"|\"light\"}} for a live change, or acos_destroy then acos_launch.",
                    );
                }
                if display_requested && session.display_override() != display_override {
                    let held_display = session.display_override().map(|o| o.spec());
                    let requested_display = display_override.map(|o| o.spec());
                    return with_hint(
                        art_failure(
                            request_id,
                            Some(id),
                            held.trust,
                            ErrorCode::InvalidArgument,
                            format!(
                                "session `{id}` runs with display {} and a live session cannot change it",
                                held_display.as_deref().unwrap_or("default")
                            ),
                            json!({
                                "held_display": held_display,
                                "requested_display": requested_display,
                            }),
                        ),
                        "display is launch-time: call acos_destroy for this session id, then acos_launch with the display you want.",
                    );
                }
                session.set_settle_timeout(settle_timeout_ms);
                session.liveness().map(|exit| {
                    let discarded = session.invalidate_frame();
                    let classified = crate::failure::classify_session_exit(&held.artifacts)
                        .or_else(|| {
                            exit.exit_code.or(exit.signal).and_then(|_| {
                                crate::failure::classify_child_exit(exit_status(&exit))
                            })
                        });
                    json!({
                        "guest_exit": exit.to_json(),
                        "session_exit": classified.map(|(code, facts)| json!({
                            "code": code.as_str(),
                            "facts": facts,
                        })),
                        "discarded_frame": discarded.map(|(seq, md5, at)| json!({
                            "frame_seq": seq,
                            "md5": md5,
                            "captured_at": at,
                            "served": false,
                        })),
                    })
                })
            };
            match dead {
                None => {
                    // Re-launch on the live session = hand back its bound live
                    // frame (the daemon's whole point); never boot a second
                    // guest. Serialize metadata updates and registry write
                    // under `held.session` so concurrent relaunches cannot
                    // interleave `set_device_name` and `publish_live`.
                    let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
                    held.note_launch(&agent_label);
                    if args.get("settle").is_some() {
                        let default_settle = if settle == "content" {
                            "content"
                        } else {
                            "strict"
                        };
                        held.set_default_settle(default_settle);
                        session.set_default_verb_settle(default_settle);
                    }
                    if device_name.is_some() {
                        held.set_device_name(device_name.clone());
                    }
                    let task_finished = session.task_finished();
                    if replace || task_finished {
                        if !app_files.is_empty() {
                            if let Err(error) = seed_session_files(&session, &app_files) {
                                return art_error(request_id, Some(id), held.trust, &error);
                            }
                        }
                        let mut task_args = args.clone();
                        if let Some(object) = task_args.as_object_mut() {
                            object.insert("scope".into(), json!("task"));
                        }
                        if let Err(error) = self.reset_guest(id, &held, &mut session, &task_args) {
                            return art_error(request_id, Some(id), held.trust, &error);
                        }
                        return match session.ensure_bound_tree() {
                            Ok(tree) => launch_reply(
                                request_id,
                                id,
                                &held,
                                &mut session,
                                &tree,
                                true,
                                false,
                                true,
                                task_finished,
                                None,
                                verb_started,
                                args,
                            ),
                            Err(error) => art_error(request_id, Some(id), held.trust, &error),
                        };
                    }
                    if !app_files.is_empty() {
                        return with_hint(
                            art_failure(
                                request_id,
                                Some(id),
                                held.trust,
                                ErrorCode::InvalidArgument,
                                "app_files is launch-time and this session already has a live guest",
                                json!({"field": "app_files"}),
                            ),
                            "Use `acos_files {op: \"push\", restart_task: true}` to seed this live \
                             session, or pass `replace: true` on acos_launch so the guest restarts \
                             after seeding.",
                        );
                    }
                    self.publish_live(id, &held, &session);
                    return match session.ensure_launch_tree(settle, pixels) {
                        Ok(tree) => launch_reply(
                            request_id,
                            id,
                            &held,
                            &mut session,
                            &tree,
                            false,
                            true,
                            false,
                            false,
                            None,
                            verb_started,
                            args,
                        ),
                        Err(error) => art_error(request_id, Some(id), held.trust, &error),
                    };
                }
                Some(details) => {
                    // Dead: drop the held session (dropping closes and reaps the
                    // process group) and start a fresh guest for the same APK.
                    self.art
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(id);
                    let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = session.teardown();
                    replaced_guest = Some(details);
                }
            }
        }
        if self.session_count() >= self.max_sessions {
            return art_failure(
                request_id,
                Some(id),
                trust,
                ErrorCode::ResourceLimit,
                format!(
                    "session cap reached ({}); destroy a session first",
                    self.max_sessions
                ),
                json!({"max_sessions": self.max_sessions}),
            );
        }
        let artifacts = self.artifacts_root.join(format!(
            "{}-{}",
            sanitize_session_id(id),
            new_launch_token()
        ));
        // ADR-0029 item 4: `acos_launch {services: [...]}`. The shapes are
        // validated here so a bad spec is INVALID_ARGUMENT before a guest
        // exists, and the launcher refuses an unknown module/profile itself.
        let services = match args.get("services") {
            None => Vec::new(),
            Some(value) => match acos_services::module::ModuleSpec::parse_list(value) {
                Ok(specs) => specs
                    .iter()
                    .map(acos_services::module::ModuleSpec::to_json)
                    .collect(),
                Err(error) => {
                    return art_failure(
                        request_id,
                        Some(id),
                        trust,
                        ErrorCode::InvalidArgument,
                        error.to_string(),
                        json!({"field": "services", "value": value}),
                    )
                }
            },
        };
        match ArtSession::start_with_apks_and_session(
            &apk,
            &extra_apks,
            &artifacts,
            animations,
            insets,
            theme,
            display_override,
            idle_kill_seconds,
            Some(Arc::clone(&self.zygote)),
            // NET3: the relay session takes this session's id, so `acos_net`
            // addresses the network of the session the caller holds.
            Some(id),
            &services,
            &launch_intent,
            &app_files,
        ) {
            Ok(mut session) => {
                let default_settle = if settle == "content" {
                    "content"
                } else {
                    "strict"
                };
                session.set_default_verb_settle(default_settle);
                session.set_settle_timeout(settle_timeout_ms);
                let started = match session.ensure_launch_tree(settle, pixels) {
                    Ok(tree) => tree,
                    Err(error) => {
                        // G3f1: a guest that dies before its first frame must
                        // keep its evidence and be classified. The launcher
                        // writes `session-exit.json` (exit status, logd tail,
                        // native-crash record) as it tears down, i.e. after the
                        // reply the engine already classified; closing first and
                        // re-reading is what makes the record complete.
                        let evidence = session.keep_launch_failure_evidence(&error);
                        return art_error_with_launch_evidence(
                            request_id,
                            Some(id),
                            trust,
                            &error,
                            evidence,
                        );
                    }
                };
                let held = Arc::new(HeldArtSession {
                    apk: apk.clone(),
                    artifacts: artifacts.clone(),
                    trust,
                    label: Mutex::new(String::new()),
                    device_name: Mutex::new(device_name),
                    started_ms: Mutex::new(0),
                    launch_token: Mutex::new(String::new()),
                    guest_token: Mutex::new(new_launch_token()),
                    published_guest_token: Mutex::new(PublishedGuestToken::default()),
                    default_settle: Mutex::new(default_settle),
                    session: Mutex::new(session),
                    rn_symbols: Mutex::default(),
                    annotations: Mutex::new(super::annotations::AnnotationStore::new()),
                });
                held.note_launch(&agent_label);
                self.art
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.to_string(), Arc::clone(&held));
                self.set_route(id, Route::Art);
                // VIEW1a: publish the session so a viewer hub can find its
                // stream socket. A registry write failure is logged and never
                // fails the launch (the session itself is fine).
                {
                    let session = held.session.lock().unwrap_or_else(|e| e.into_inner());
                    self.publish_live(id, &held, &session);
                }
                let mut guard = held.session.lock().unwrap_or_else(|e| e.into_inner());
                launch_reply(
                    request_id,
                    id,
                    &held,
                    &mut guard,
                    &started,
                    true,
                    false,
                    false,
                    false,
                    replaced_guest,
                    verb_started,
                    args,
                )
            }
            Err(error) => {
                // Structured, and never a silent fallback to the Rust VM.
                art_error(request_id, Some(id), trust, &error)
            }
        }
    }

    // -- destroy ----------------------------------------------------------- //

    fn call_destroy(
        &self,
        request_id: &str,
        id: &str,
        args: &Value,
        ctx: &CallContext,
    ) -> Envelope {
        let held = self
            .art
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        if let Some(held) = held {
            let trust = held.trust;
            self.routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
            // Lock the session before removing its registry entry so an
            // in-flight `call_art`/`panel_rotate` finishes its registry update
            // first, and gate removal by the published guest token so failed
            // reset writes still clean up cleanly without touching replacements.
            let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(published) = held.published_guest_token() {
                let _ = self.live.remove_if_token(id, Some(&published));
            }
            // Also when nothing was ever published: a late reset on this held
            // session must not create an entry now.
            held.set_published_guest_token(PublishedGuestToken::Gone);
            let report = session.teardown();
            // GL1: name the destruction path and prove the *session*, not just
            // the spawned process group, is gone. `lifecycle` = the guest ended
            // by itself after the close (onPause/onStop/onDestroy delivered and
            // returned); `killed` = the bounded grace expired and the tree was
            // killed, which is what Android's AMS does to a process whose
            // threads never exit. Neither path waits for app threads.
            let (path, teardown_ms) = session
                .last_teardown()
                .map(|(path, ms)| (path.as_str(), ms))
                .unwrap_or(("unknown", 0));
            // SERVELEAK: a destroy that names a leftover must kill it. The
            // teardown proves every process group the session owns (launcher and
            // guest); this is the wider session check (a launcher left behind
            // outside those groups) and it *acts*: it SIGKILLs what it finds and
            // reports only what is still alive afterwards.
            let leftovers = session.reap_leftovers();
            let (ok, detail) = match report {
                Ok(report) => {
                    let clean = report.is_clean() && leftovers.is_empty();
                    (
                        clean,
                        json!({
                            "process_group": report.process_group,
                            "survivors": report.survivors,
                            "verified": report.verified,
                            "lifecycle": path,
                            "teardown_ms": teardown_ms,
                            "session_leftovers": leftovers,
                            "session_leftovers_reaped": true,
                        }),
                    )
                }
                // The cleanup above still ran: the reply reports the failure
                // **after** the tree was killed and proven, never instead.
                Err(error) => (
                    false,
                    json!({
                        "error": error.to_protocol_error(),
                        "lifecycle": path,
                        "teardown_ms": teardown_ms,
                        "session_leftovers": leftovers,
                        "session_leftovers_reaped": true,
                    }),
                ),
            };
            let mut result = json!({
                "session_id": id,
                "destroyed": true,
                "already_absent": false,
                "teardown": detail,
                "engine": ENGINE_ART,
            });
            label_meta(&mut result, ENGINE_ART, trust, EVIDENCE_NO_GUEST);
            if !ok {
                return with_hint(
                    art_failure(
                        request_id,
                        Some(id),
                        trust,
                        ErrorCode::Internal,
                        format!("PROCESS_TREE_DIRTY: session `{id}` teardown is not clean"),
                        json!({"teardown": result["teardown"].clone()}),
                    ),
                    "The guest process group was signalled but processes survive. Inspect /proc \
                     and systemd-cgls for the session group before starting another session.",
                );
            }
            return Envelope::pass(
                request_id,
                ProtocolBackend::AcosNative,
                Fidelity::ArtReference,
                Metrics::wall_ms(0),
            )
            .with_session_id(id.to_string())
            .with_value_result(result);
        }
        let prev_route = self
            .routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        let existed = prev_route.is_some();
        let explicit = parse_engine_arg(args).ok().flatten();
        let (label, frozen) = match prev_route {
            Some(Route::Art) => (ENGINE_ART, false),
            Some(Route::Legacy { native_child: true }) => (ENGINE_NATIVE_CHILD, false),
            Some(Route::Legacy {
                native_child: false,
            }) => (ENGINE_RUST_VM, true),
            None => {
                if explicit == Some(Engine::RustVm)
                    || (explicit.is_none() && self.default_engine == Engine::RustVm)
                {
                    (ENGINE_RUST_VM, true)
                } else {
                    (ENGINE_ART, false)
                }
            }
        };
        let env = self.legacy.session_call("acos_destroy", args, ctx);
        let env = match env {
            Some(env) => relabel_legacy(env, label, Trust::Trusted, frozen),
            None => art_failure(
                request_id,
                Some(id),
                Trust::Trusted,
                ErrorCode::UnsupportedBackend,
                "the legacy backend has no acos_destroy",
                json!({"tool": "acos_destroy"}),
            ),
        };
        if !existed {
            // A destroy of an unknown id is an honest no-op, as before.
            if let Some(result) = env.result().cloned() {
                let mut result = result;
                if let Some(object) = result.as_object_mut() {
                    object.insert("already_absent".into(), json!(true));
                }
                return with_result(env, result);
            }
        }
        env
    }

    // -- ART verbs --------------------------------------------------------- //

    fn call_art(
        &self,
        request_id: &str,
        id: &str,
        held: &Arc<HeldArtSession>,
        tool: &str,
        args: &Value,
        allowed_roots: &[PathBuf],
    ) -> Envelope {
        let trust = held.trust;
        let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rejection) =
            check_expected_launch_token(request_id, id, trust, &held.guest_token(), tool, args)
        {
            return rejection;
        }
        if tool == "acos_record" {
            let started = std::time::Instant::now();
            if args.get("action").and_then(Value::as_str) == Some("start") {
                if let Some(exit) = session.liveness() {
                    return guest_exit_envelope(request_id, id, held, &mut session, tool, &exit);
                }
            }
            let verbose = match verbose_requested(args) {
                Ok(value) => value,
                Err(error) => return art_error(request_id, Some(id), trust, &error),
            };
            return match session.record_action(args) {
                Ok(mut result) => {
                    result["session_id"] = json!(id);
                    label_meta(&mut result, ENGINE_ART, trust, EVIDENCE_HOST_PIXEL);
                    if let Some(object) = result.as_object_mut() {
                        object.insert("animations".into(), json!(session.animations()));
                        object.insert("insets".into(), json!(session.insets()));
                        object.insert(
                            "modules_summary".into(),
                            modules_summary(session.modules()),
                        );
                        object.insert("extra_apks".into(), extra_apks_json(session.extra_apks()));
                    }
                    label_timing(&mut result, &session, tool, started);
                    lean_art_result(&mut result, tool, verbose);
                    Envelope::pass(
                        request_id,
                        ProtocolBackend::AcosNative,
                        Fidelity::ArtReference,
                        Metrics::wall_ms(started.elapsed().as_millis() as u64),
                    )
                    .with_session_id(id.to_string())
                    .with_value_result(result)
                    .with_capabilities(capabilities_for(tool))
                }
                Err(error) => art_error(request_id, Some(id), trust, &error),
            };
        }
        // REL3A: every serve verb starts from the strict observation rule. Serve
        // never asks for a content observation (its tree verbs select
        // `settle: strict|fast|content` explicitly through `tree_with_settle`),
        // and a rule left over from a verify step must never leak into a verb's
        // capture/pixel evidence.
        session.set_observation_settle("strict");
        // Correctness first: a dead guest must never answer from its cache.
        // Every verb starts with the child's own liveness, not with a frame.
        if let Some(exit) = session.liveness() {
            if tool == "acos_logs" {
                let started = std::time::Instant::now();
                if let Some((assertion, message)) = trust_refusal(trust, tool, args) {
                    return art_failure(
                        request_id,
                        Some(id),
                        trust,
                        ErrorCode::InsufficientHostEvidence,
                        message,
                        json!({
                            "engine": ENGINE_ART,
                            "verb": tool,
                            "assertion": assertion,
                            "trust_guard": "crate::trust::TrustGuard (observe/logs_since fail closed)",
                            "allowed": ["acos_observe (frame only)", "acos_tap", "acos_key", "acos_text", "acos_swipe"],
                        }),
                    );
                }
                return match dead_logs(&mut session, &held.artifacts, args) {
                    Ok(result) => {
                        let mut result = result;
                        result["session_id"] = json!(id);
                        label_meta(&mut result, ENGINE_ART, trust, evidence_for(tool));
                        if let Some(object) = result.as_object_mut() {
                            object.insert("animations".into(), json!(session.animations()));
                            object.insert("insets".into(), json!(session.insets()));
                            object.insert(
                                "modules_summary".into(),
                                modules_summary(session.modules()),
                            );
                            object.insert(
                                "extra_apks".into(),
                                extra_apks_json(session.extra_apks()),
                            );
                        }
                        label_timing(&mut result, &session, tool, started);
                        Envelope::pass(
                            request_id,
                            ProtocolBackend::AcosNative,
                            Fidelity::ArtReference,
                            Metrics::wall_ms(started.elapsed().as_millis() as u64),
                        )
                        .with_session_id(id.to_string())
                        .with_value_result(result)
                        .with_capabilities(capabilities_for(tool))
                    }
                    Err(error) => art_error(request_id, Some(id), trust, &error),
                };
            }
            return guest_exit_envelope(request_id, id, held, &mut session, tool, &exit);
        }
        // Then policy: the same fail-closed rules verify's TrustGuard applies.
        if let Some((assertion, message)) = trust_refusal(trust, tool, args) {
            return art_failure(
                request_id,
                Some(id),
                trust,
                ErrorCode::InsufficientHostEvidence,
                message,
                json!({
                    "engine": ENGINE_ART,
                    "verb": tool,
                    "assertion": assertion,
                    "trust_guard": "crate::trust::TrustGuard (observe/logs_since fail closed)",
                    "allowed": ["acos_observe (frame only)", "acos_tap", "acos_key", "acos_text", "acos_swipe"],
                }),
            );
        }
        // A verb that mutates the guest but was refused above never reaches it;
        // a verb whose *own* preconditions need the tree (tap by selector) is
        // still allowed: navigation only, never a pass.
        let started = std::time::Instant::now();
        let verbose = match verbose_requested(args) {
            Ok(value) => value,
            Err(error) => return art_error(request_id, Some(id), trust, &error),
        };
        let include_frame = match include_frame_requested(args) {
            Ok(value) => value,
            Err(error) => return art_error(request_id, Some(id), trust, &error),
        };
        let p3_t_call = m5_now_us();
        // P12b: one per-request settle deadline for whichever verb runs next;
        // the guest still answers a timeout with the latest tree/frame identity.
        let settle_timeout_ms = match settle_timeout_arg(args) {
            Ok(value) => value,
            Err(error) => return art_error(request_id, Some(id), trust, &error),
        };
        session.set_settle_timeout(settle_timeout_ms);
        // The part of an `acos_logs` reply finished after the session is released.
        let mut rn_pending = None;
        let outcome = match tool {
            "acos_observe_tree" => observe_tree(&mut session, &held.artifacts, allowed_roots, args),
            "acos_observe" => observe(&mut session, &held.artifacts, allowed_roots, args),
            "acos_tap" => tap(&mut session, args),
            "acos_text" => type_text(&mut session, args, allowed_roots),
            "acos_key" => key(&mut session, args),
            "acos_assert" => assert(&mut session, args, trust),
            "acos_logs" => logs(&mut session, &held.artifacts, args).map(|(reply, rn)| {
                rn_pending = rn;
                reply
            }),
            "acos_status" => Ok(status_value(&session)),
            "acos_annotations" => {
                annotations_verb(&session, &held.annotations, &held.artifacts, args)
            }
            // ADR-0029 item 4: list/status/attach/detach on the live guest.
            // The launcher's peer thread owns the service table, so this is a
            // command; an `at-launch` module is refused by the launcher with
            // the launch call in the message.
            "acos_services" => service_control(&mut session, args),
            // MPROC1: session control ops (`acos_service_ctl`). The module and
            // op are the session's own vocabulary; nothing is translated here.
            "acos_service_ctl" => service_ctl(&mut session, args),
            "acos_reset" => self.reset_guest(id, held, &mut session, args),
            "acos_files" => files_verb(&session, args, allowed_roots),
            "acos_swipe" => swipe(&mut session, args),
            "acos_action" => action(&mut session, args, allowed_roots),
            // NET2/NET4: the session's own network controls (the module wraps
            // this). Host-side only: the relay supervisor owns the rules, the
            // guest is never asked and nothing in it participates. The arm is
            // the module's own verb name, the same constant `acos-mcp`
            // advertises, so the CLI and MCP surfaces cannot drift.
            acos_netd::net_ctl::NET_CTL_TOOL => net_ctl(&mut session, args),
            other => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::UnsupportedBackend,
                    format!("unknown session tool `{other}`"),
                    json!({"tool": other, "engine": ENGINE_ART}),
                )
            }
        };
        match outcome {
            Ok(result) => {
                let p3_t_outcome = m5_now_us();
                let mut result = result;
                result["session_id"] = json!(id);
                if tool == "acos_files"
                    && args.get("op").and_then(Value::as_str) == Some("push")
                    && args.get("restart_task").and_then(Value::as_bool) == Some(true)
                {
                    let task_args = json!({"scope": "task"});
                    if let Err(error) = self.reset_guest(id, held, &mut session, &task_args) {
                        let protocol = error.to_protocol_error();
                        let mut details = protocol
                            .details
                            .clone()
                            .filter(Value::is_object)
                            .unwrap_or_else(|| json!({}));
                        details["files"] = result;
                        return art_error(
                            request_id,
                            Some(id),
                            trust,
                            &BackendError::Protocol {
                                code: protocol.code,
                                detail: format!(
                                    "the file was pushed, but restarting the task failed: {}",
                                    protocol.message
                                ),
                                hint: Some(
                                    "The pushed bytes are already in the app's data directory; \
                                     call acos_reset {scope:\"task\"} again."
                                        .to_string(),
                                ),
                                details: Some(details),
                            },
                        );
                    }
                    result["restarted"] = json!(true);
                    result["restart_scope"] = json!("task");
                }
                if matches!(
                    tool,
                    "acos_tap" | "acos_text" | "acos_key" | "acos_swipe" | "acos_action"
                ) && !secret_file_input(args)
                {
                    if let Err(error) =
                        attach_observation(&mut session, &held.artifacts, &mut result, args)
                    {
                        return art_error(request_id, Some(id), trust, &error);
                    }
                }
                label_meta(&mut result, ENGINE_ART, trust, evidence_for(tool));
                if let Some(object) = result.as_object_mut() {
                    object.insert("animations".into(), json!(session.animations()));
                    object.insert("insets".into(), json!(session.insets()));
                    if tool == "acos_services" {
                        object.insert("modules".into(), json!(session.modules()));
                    } else {
                        object.remove("modules");
                        object.insert("modules_summary".into(), modules_summary(session.modules()));
                    }
                    object.insert("extra_apks".into(), extra_apks_json(session.extra_apks()));
                }
                label_frame(&mut result, &session);
                label_timing(&mut result, &session, tool, started);
                if tool == "acos_observe" && !include_frame {
                    if let Some(object) = result.as_object_mut() {
                        object.remove("frame");
                        object.remove("last_frame_seq");
                        object.remove("frame_seq");
                    }
                }
                lean_art_result(&mut result, tool, verbose);
                // VIEW1a: keep the registry's `activity` in step with the
                // session's own state (a no-op when it has not changed).
                self.refresh_live_activity(id, held, &session);
                // REL3A §3: an action whose own settle timed out is never a plain
                // pass. The input was delivered (the reply keeps `state_changed`,
                // the tree and the frame identity so an agent can still see the
                // screen), but the frame it produced is not a settled one and no
                // assertion may be built on `status: pass`.
                if matches!(
                    tool,
                    "acos_tap" | "acos_text" | "acos_key" | "acos_swipe" | "acos_action"
                ) {
                    if let Some(settle) = session.input_settle_timeout() {
                        return settle_timeout_envelope(request_id, id, trust, &settle, result);
                    }
                }
                // Everything the reply reads from the guest is in hand: release
                // it before any request to Metro.
                drop(session);
                if let Some(pending) = rn_pending {
                    pending.finish(&held.rn_symbols, &mut result);
                    if let Some(total) = result.pointer_mut("/timing/total_ms") {
                        *total = json!(started.elapsed().as_millis() as u64);
                    }
                }
                let envelope = Envelope::pass(
                    request_id,
                    ProtocolBackend::AcosNative,
                    Fidelity::ArtReference,
                    Metrics::wall_ms(started.elapsed().as_millis() as u64),
                )
                .with_session_id(id.to_string())
                .with_value_result(result);
                let envelope = envelope.with_capabilities(capabilities_for(tool));
                if p3_enabled() {
                    p3_trace(
                        "serve",
                        "serve.call_art",
                        p3_t_call,
                        m5_now_us(),
                        &format!(
                            "tool={tool} outcome_us={}",
                            p3_t_outcome.saturating_sub(p3_t_call)
                        ),
                    );
                }
                envelope
            }
            Err(error) => art_error(request_id, Some(id), trust, &error),
        }
    }

    /// Fast internal dispatch for interactive panel events (`panel_touch`,
    /// `panel_key`, `panel_text`, `panel_rotate`). Goes through the held
    /// session's existing `InputDispatch` launcher channel with `source: panel`
    /// and skips tree-settle / screenshot capture on the reply path so browser
    /// touch/scroll/typing stays low-latency.
    fn call_panel(
        &self,
        request_id: &str,
        id: &str,
        held: &Arc<HeldArtSession>,
        tool: &str,
        args: &Value,
    ) -> Envelope {
        let trust = held.trust;
        let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rejection) =
            check_expected_launch_token(request_id, id, trust, &held.guest_token(), tool, args)
        {
            return rejection;
        }
        if let Some(exit) = session.liveness() {
            return guest_exit_envelope(request_id, id, held, &mut session, tool, &exit);
        }
        let outcome: Result<Value, BackendError> = match tool {
            "panel_touch" => (|| {
                let action = args
                    .get("action")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_touch requires integer `action`".to_string(),
                    })?;
                let down_time = args
                    .get("down_time")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_touch requires integer `down_time`".to_string(),
                    })?;
                let event_time =
                    args.get("event_time")
                        .and_then(Value::as_i64)
                        .ok_or_else(|| BackendError::Failed {
                            code: ErrorCode::InvalidArgument,
                            detail: "panel_touch requires integer `event_time`".to_string(),
                        })?;
                let ptrs_raw = args
                    .get("pointers")
                    .and_then(Value::as_array)
                    .ok_or_else(|| BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_touch requires `pointers` array".to_string(),
                    })?;
                let mut pointers = Vec::with_capacity(ptrs_raw.len());
                for item in ptrs_raw {
                    if let Some(arr) = item.as_array() {
                        if arr.len() >= 3 {
                            let pid = arr[0].as_i64().and_then(|v| i32::try_from(v).ok());
                            let x = arr[1].as_f64().map(|v| v as f32);
                            let y = arr[2].as_f64().map(|v| v as f32);
                            if let (Some(pid), Some(x), Some(y)) = (pid, x, y) {
                                pointers.push((pid, x, y));
                                continue;
                            }
                        }
                    } else if let Some(obj) = item.as_object() {
                        let pid = obj
                            .get("id")
                            .and_then(Value::as_i64)
                            .and_then(|v| i32::try_from(v).ok());
                        let x = obj.get("x").and_then(Value::as_f64).map(|v| v as f32);
                        let y = obj.get("y").and_then(Value::as_f64).map(|v| v as f32);
                        if let (Some(pid), Some(x), Some(y)) = (pid, x, y) {
                            pointers.push((pid, x, y));
                            continue;
                        }
                    }
                    return Err(BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_touch pointer entry must be [id, x, y]".to_string(),
                    });
                }
                let target: Option<(f32, f32)> = match args.get("target") {
                    None | Some(Value::Null) => None,
                    Some(v) => {
                        let parsed = v.as_array().and_then(|arr| {
                            if arr.len() != 2 {
                                return None;
                            }
                            let tx = arr[0].as_f64()? as f32;
                            let ty = arr[1].as_f64()? as f32;
                            if tx.is_finite() && ty.is_finite() {
                                Some((tx, ty))
                            } else {
                                None
                            }
                        });
                        let Some(pt) = parsed else {
                            return Err(BackendError::Failed {
                                code: ErrorCode::InvalidArgument,
                                detail: "panel_touch `target` must be [x, y]".to_string(),
                            });
                        };
                        Some(pt)
                    }
                };
                let gesture = match args.get("gesture") {
                    None | Some(Value::Null) => None,
                    Some(v) => match v.as_str() {
                        Some(g @ ("scroll" | "pinch")) => Some(g),
                        _ => {
                            return Err(BackendError::Failed {
                                code: ErrorCode::InvalidArgument,
                                detail: "panel_touch `gesture` must be \"scroll\" or \"pinch\""
                                    .to_string(),
                            });
                        }
                    },
                };
                session.panel_touch_with_opts(
                    action, down_time, event_time, &pointers, target, gesture,
                )?;
                Ok(json!({ "ok": true, "session_id": id }))
            })(),
            "panel_key" => (|| {
                let code = if let Some(c) = args.get("code").and_then(Value::as_i64) {
                    i32::try_from(c).map_err(|_| BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_key `code` out of range".to_string(),
                    })?
                } else if let Some(name) = args.get("key").and_then(Value::as_str) {
                    let c = super::key_code(name);
                    if c < 0 {
                        return Err(BackendError::Failed {
                            code: ErrorCode::InvalidArgument,
                            detail: format!("unknown symbolic key {name:?}"),
                        });
                    }
                    c
                } else {
                    return Err(BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_key requires integer `code` or string `key`".to_string(),
                    });
                };
                let event_type = args
                    .get("event_type")
                    .or_else(|| args.get("phase"))
                    .and_then(Value::as_str)
                    .unwrap_or("press");
                let meta_state = args
                    .get("meta_state")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .unwrap_or(0);
                let device_id = args
                    .get("device_id")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .unwrap_or(0);
                let event_time = match args.get("event_time") {
                    None | Some(Value::Null) => None,
                    Some(v) => Some(v.as_i64().ok_or_else(|| BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_key `event_time` must be an integer".to_string(),
                    })?),
                };
                session.panel_key(code, event_type, meta_state, device_id, event_time)?;
                Ok(json!({ "ok": true, "session_id": id }))
            })(),
            "panel_text" => (|| {
                let text = args.get("text").and_then(Value::as_str).ok_or_else(|| {
                    BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_text requires string `text`".to_string(),
                    }
                })?;
                session.panel_text(text)?;
                Ok(json!({ "ok": true, "session_id": id }))
            })(),
            "panel_rotate" => (|| {
                let rotation = args
                    .get("rotation")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .ok_or_else(|| BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_rotate requires integer `rotation` (0..=3)".to_string(),
                    })?;
                let (w, h, applied) = session.panel_rotate(rotation)?;
                Ok(json!({
                    "ok": true,
                    "session_id": id,
                    "width": w,
                    "height": h,
                    "rotation": applied,
                }))
            })(),
            "panel_capability" => (|| {
                let modules = args
                    .get("modules")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let control = args.get("control").and_then(Value::as_object);
                let replay_intent = args.get("replay_intent").and_then(Value::as_u64);
                if modules.is_empty() && control.is_none() && replay_intent.is_none() {
                    return Err(BackendError::Failed {
                        code: ErrorCode::InvalidArgument,
                        detail: "panel_capability requires at least one of `modules`, `control`, or `replay_intent`"
                            .to_string(),
                    });
                }
                let mut attached: Vec<Value> = Vec::new();
                for spec in &modules {
                    let Some(mod_id) = spec.get("id").and_then(Value::as_str) else {
                        return Err(BackendError::Failed {
                            code: ErrorCode::InvalidArgument,
                            detail: "panel_capability modules[] entry needs string `id`"
                                .to_string(),
                        });
                    };
                    let profile = spec
                        .get("profile")
                        .and_then(Value::as_str)
                        .unwrap_or("real");
                    let reply = session.service_op(json!({
                        "op": "attach",
                        "id": mod_id,
                        "profile": profile,
                    }))?;
                    if let Some(arr) = reply.get("attached").and_then(Value::as_array) {
                        attached = arr.clone();
                    }
                }
                let mut control_result = Value::Null;
                if let Some(ctl) = control {
                    let Some(mod_id) = ctl.get("module").and_then(Value::as_str) else {
                        return Err(BackendError::Failed {
                            code: ErrorCode::InvalidArgument,
                            detail: "panel_capability control needs string `module`".to_string(),
                        });
                    };
                    let Some(ctl_op) = ctl.get("op").and_then(Value::as_str) else {
                        return Err(BackendError::Failed {
                            code: ErrorCode::InvalidArgument,
                            detail: "panel_capability control needs string `op`".to_string(),
                        });
                    };
                    let ctl_args = ctl.get("args").cloned().unwrap_or(Value::Null);
                    control_result = session.service_op(json!({
                        "op": "ctl",
                        "id": mod_id,
                        "ctl_op": ctl_op,
                        "args": ctl_args,
                    }))?;
                }
                let mut replay_result = Value::Null;
                if let Some(intent_id) = replay_intent {
                    replay_result = session.service_op(json!({
                        "op": "replay_intent",
                        "intent_id": intent_id,
                    }))?;
                }
                Ok(json!({
                    "ok": true,
                    "session_id": id,
                    "attached": attached,
                    "control": control_result,
                    "replay": replay_result,
                }))
            })(),
            other => Err(BackendError::Unsupported {
                capability: other.to_string(),
                detail: format!("unknown panel tool {other}"),
            }),
        };
        match outcome {
            Ok(result) => {
                self.refresh_live_activity(id, held, &session);
                if tool == "panel_rotate" {
                    if let Some(published) = held.published_guest_token() {
                        let _ = self.live.update_display_if_token(
                            id,
                            Some(&published),
                            session.display_size(),
                        );
                    }
                }
                Envelope::pass(
                    request_id,
                    ProtocolBackend::AcosNative,
                    Fidelity::ArtReference,
                    Metrics::wall_ms(0),
                )
                .with_session_id(id.to_string())
                .with_value_result(result)
            }
            Err(error) => art_error(request_id, Some(id), trust, &error),
        }
    }

    // -- legacy (frozen Rust VM / confined native child) -------------------- //

    fn call_legacy(
        &self,
        request_id: &str,
        id: &str,
        tool: &str,
        args: &Value,
        ctx: &CallContext,
    ) -> Envelope {
        let native_requested = ["native", "flutter", "rn"]
            .iter()
            .any(|key| args.get(*key).and_then(Value::as_bool).unwrap_or(false));
        let stored_native = matches!(
            self.route_of(id),
            Some(Route::Legacy { native_child: true })
        );
        let is_native_child = if tool == "acos_launch" {
            native_requested
        } else {
            native_requested || stored_native
        };
        let label = if is_native_child {
            ENGINE_NATIVE_CHILD
        } else {
            ENGINE_RUST_VM
        };
        let frozen = label == ENGINE_RUST_VM;
        let trust = trust_arg(args);
        let Some(envelope) = self.legacy.session_call(tool, args, ctx) else {
            return art_failure(
                request_id,
                Some(id),
                trust,
                ErrorCode::UnsupportedBackend,
                format!("unknown session tool `{tool}`"),
                json!({"tool": tool, "engine": self.default_engine.as_str()}),
            );
        };
        if tool == "acos_launch" {
            if envelope.ok() {
                self.set_route(
                    id,
                    Route::Legacy {
                        native_child: is_native_child,
                    },
                );
            } else {
                // Only drop the route when no live legacy session survives for
                // `id` (for example, an early validation failure like a missing
                // APK or bad display returns before replacing the held session).
                let still_live = self
                    .legacy
                    .session_call("acos_status", &json!({"session_id": id}), ctx)
                    .and_then(|status| {
                        status
                            .result()
                            .and_then(|r| r.get("launched"))
                            .and_then(Value::as_bool)
                    })
                    .unwrap_or(false);
                if !still_live {
                    self.routes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(id);
                }
            }
        } else if tool == "acos_destroy" {
            self.routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
        }
        let envelope = relabel_legacy(envelope, label, trust, frozen);
        if matches!(tool, "acos_observe_tree" | "acos_observe") {
            shape_legacy_tree_reply(envelope, id, args, &self.artifacts_root)
        } else {
            envelope
        }
    }
}

fn shape_legacy_tree_reply(
    envelope: Envelope,
    id: &str,
    args: &Value,
    artifacts_root: &Path,
) -> Envelope {
    if !envelope.ok() {
        return envelope;
    }
    let Ok(mut value) = serde_json::to_value(&envelope) else {
        return envelope;
    };
    if value.pointer("/result/tree").is_none() {
        return envelope;
    }
    let session = value
        .get("session_id")
        .and_then(Value::as_str)
        .or_else(|| value.pointer("/result/session_id").and_then(Value::as_str))
        .unwrap_or(id);
    let safe: String = session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let dir = artifacts_root
        .join("legacy-sessions")
        .join(if safe.is_empty() { "session" } else { &safe });
    let full = args.get("full").and_then(Value::as_bool).unwrap_or(false)
        || args
            .get("full_tree")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || args
            .get("tree")
            .and_then(Value::as_str)
            .is_some_and(|mode| mode.eq_ignore_ascii_case("full"));
    let cursor = args.get("cursor").and_then(Value::as_u64).unwrap_or(0) as usize;
    let max_nodes = args
        .get("max_nodes")
        .and_then(Value::as_u64)
        .map(|max| max.max(1) as usize)
        .unwrap_or(2000);
    let opts = TreeShapeOptions {
        cursor,
        page_size: reply::DEFAULT_PAGE_SIZE,
        full,
        artifacts_dir: Some(dir),
        session: Some(session.to_string()),
        max_nodes: Some(max_nodes),
        include_occluded: args
            .get("include_occluded")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    if !reply::shape_result_tree(&mut value, None, &opts) {
        return envelope;
    }
    serde_json::from_value(value).unwrap_or(envelope)
}

/// The trust rules serve applies to an untrusted session, mirroring
/// [`crate::trust::TrustGuard`] on the verify path.
///
/// `TrustGuard` refuses exactly two channels on an untrusted run: `observe`
/// (the UI tree) and `logs_since` (guest log lines), with
/// `INSUFFICIENT_HOST_EVIDENCE`. It still allows `capture` (host pixels),
/// `input` (host-injected; a selector only navigates) and session lifecycle.
/// Serve maps the same channels:
///
/// * `acos_observe_tree`, `acos_assert`, `acos_observe {tree|text}` -> `observe`
/// * `acos_logs`                                                  -> `logs_since`
/// * `acos_observe` with neither `tree` nor `text` (frame/screenshot) -> `capture`
/// * `acos_tap` / `acos_key` / `acos_text` / `acos_action`          -> `input`
///
/// A refusal names the assertion class in the message so an agent can tell a
/// policy refusal from a guest failure.
fn trust_refusal(trust: Trust, tool: &str, args: &Value) -> Option<(&'static str, String)> {
    if trust != Trust::Untrusted {
        return None;
    }
    let wants_tree = args.get("tree").and_then(Value::as_bool).unwrap_or(false)
        || args.get("text").and_then(Value::as_bool).unwrap_or(false);
    match tool {
        "acos_observe_tree" | "acos_assert" => Some((
            "UNTRUSTED_TREE_ASSERTION",
            format!(
                "{tool} on an untrusted run: the UI tree is guest-asserted and cannot justify a \
                 pass. Use a host-observed assertion (acos_observe frame / screenshot region) \
                 instead; the tree still resolves tap targets for navigation."
            ),
        )),
        "acos_observe" if wants_tree => Some((
            "UNTRUSTED_TREE_ASSERTION",
            "acos_observe with `tree`/`text` on an untrusted run: the tree is guest-asserted \
             and cannot justify a pass. Ask for the frame only (tree:false, text:false) or use \
             a host-observed region assertion."
                .to_string(),
        )),
        "acos_logs" => Some((
            "UNTRUSTED_LOG_ASSERTION",
            "acos_logs on an untrusted run: the guest log is guest-asserted and cannot justify \
             a pass. Use a host-observed assertion (acos_observe frame / screenshot region)."
                .to_string(),
        )),
        _ => None,
    }
}

/// One ART verb's reply when the guest behind the session is not alive.
///
/// A dead session has no frame to serve. The cached frame is dropped first
/// (its identity is reported, never handed over), and the code comes from the
/// session's own `session-exit.json` when it wrote one, else from the child's
/// exit status (`crate::failure::classify_child_exit`), else `GUEST_EXITED`.
/// `INTERNAL` is never used for a guest death (W53/W55).
/// Ensure `<artifacts>/logs/logcat.txt` exists and carries any entries written
/// to `art-frames/logd-final.jsonl` at teardown (trusted runs only).
fn flush_logcat_from_final(
    artifacts: &Path,
) -> Result<(), crate::verify::LogdMergeError> {
    crate::verify::merge_final_logd(artifacts)
}

fn guest_exit_envelope(
    request_id: &str,
    id: &str,
    held: &HeldArtSession,
    session: &mut ArtSession,
    verb: &str,
    exit: &GuestExit,
) -> Envelope {
    let discarded = session.invalidate_frame();
    if held.trust == Trust::Trusted {
        if let Err(error) = flush_logcat_from_final(&held.artifacts) {
            eprintln!(
                "acos serve: persisted log merge failed ({}): {}",
                error.reason, error.detail
            );
        }
    }
    let exit_doc = crate::failure::read_session_exit(&held.artifacts);
    let classified = crate::failure::classify_session_exit(&held.artifacts).or_else(|| {
        exit.exit_code
            .or(exit.signal)
            .and_then(|_| crate::failure::classify_child_exit(exit_status(exit)))
    });
    let (code, facts) = match classified {
        Some((code, facts)) => (code, json!(facts)),
        None => (ErrorCode::GuestExited, Value::Null),
    };
    let crash_summary = (code == ErrorCode::AppCrashed)
        .then(|| crate::failure::crash_summary(&facts))
        .flatten();
    let detail = match crash_summary {
        Some(summary) => format!(
            "{}: the ART guest for session `{id}` crashed ({}; {}), so `{verb}` has no live \
             frame to observe; the cached frame was discarded, not served",
            code.as_str(),
            describe_exit(exit),
            summary
        ),
        None => format!(
            "{}: the ART guest for session `{id}` is not alive ({}), so `{verb}` has no \
             live frame to observe; the cached frame was discarded, not served",
            code.as_str(),
            describe_exit(exit)
        ),
    };
    let mut details = json!({
        "verb": verb,
        "guest_exit": exit.to_json(),
        "session_exit": facts,
        "session_exit_path": crate::failure::session_exit_path(&held.artifacts)
            .display()
            .to_string(),
        "discarded_frame": discarded.map(|(seq, md5, at)| json!({
            "frame_seq": seq,
            "md5": md5,
            "captured_at": at,
            "served": false,
        })),
        "launch_hint": "call acos_launch with this session id to start a fresh guest",
    });
    if let Some(crash) = crate::failure::crash_record(&details["session_exit"]) {
        details["crash"] = crash;
    }
    if let Some(doc) = exit_doc.as_ref() {
        if let Some(error_logs) = doc
            .get("error_logs")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            details["error_logs"] = Value::Array(error_logs.clone());
        } else if let Some(logd_tail) = doc
            .get("logd_tail")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            details["logd_tail"] = Value::Array(logd_tail.clone());
        }
        if let Some(unsupported) = doc
            .get("unsupported_apis")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            details["unsupported_apis"] = Value::Array(unsupported.clone());
        }
        if let Some(stderr_tail) = doc
            .get("stderr_tail")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            details["stderr_tail"] = Value::Array(stderr_tail.clone());
        }
    }
    let hint = if code == ErrorCode::AppCrashed {
        "The app process crashed (uncaught exception or native signal). Read error.message \
         and details.crash (exception, message, stack, root_cause); `acos_logs` still serves \
         the persisted logcat and crash record after death (`live:false`). `acos_launch` on \
         this session id relaunches a fresh guest (the dead session's frame is never returned)."
    } else {
        "The guest process ended. `acos_launch` on this session id relaunches a fresh guest \
         (it never returns the dead session's frame). Read details.session_exit / \
         details.error_logs / details.unsupported_apis / details.guest_exit and the session's \
         logcat before retrying the same app."
    };
    with_hint(
        art_failure(request_id, Some(id), held.trust, code, detail, details),
        hint,
    )
}

/// Rebuild the exit status the child reported (`classify_child_exit` takes a
/// real `ExitStatus`). `GuestExit` keeps the raw code/signal for exactly this.
fn exit_status(exit: &GuestExit) -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    match (exit.signal, exit.exit_code) {
        // Signal-only: the wait status stores the signal in the low 7 bits.
        (Some(signal), _) => std::process::ExitStatus::from_raw(signal),
        (None, Some(code)) => std::process::ExitStatus::from_raw(code << 8),
        (None, None) => std::process::ExitStatus::from_raw(0),
    }
}

fn describe_exit(exit: &GuestExit) -> String {
    match (exit.signal, exit.exit_code) {
        (Some(signal), _) => format!("{}: signal {signal}", exit.state),
        (None, Some(code)) => format!("{}: exit {code}", exit.state),
        (None, None) => exit.state.clone(),
    }
}

/// The labels of a reply that carries no guest observation (status/destroy).
const EVIDENCE_NO_GUEST: &str = "none";

fn evidence_for(tool: &str) -> &'static str {
    match tool {
        "acos_observe" | "acos_screenshot" => EVIDENCE_HOST_PIXEL,
        "acos_observe_tree" | "acos_assert" => EVIDENCE_GUEST_ASSERTED,
        "acos_annotations" | "acos_files" => EVIDENCE_NO_GUEST,
        _ => EVIDENCE_HOST_PIXEL,
    }
}

fn capabilities_for(tool: &str) -> Vec<&'static str> {
    match tool {
        "acos_observe_tree" | "acos_assert" => vec!["ui.tree"],
        "acos_observe" => vec!["ui.frame", "ui.screenshot"],
        "acos_tap" | "acos_text" | "acos_key" | "acos_swipe" | "acos_action" => vec!["input"],
        "acos_logs" => vec!["logs"],
        "acos_reset" => vec!["reset"],
        "acos_files" => vec!["app.files"],
        "acos_status" => vec!["lifecycle"],
        "acos_annotations" => vec!["annotations"],
        "acos_record" => vec!["recording"],
        _ => Vec::new(),
    }
}

/// Insert `engine`, `trust` and the evidence labels into a reply result.
fn label_meta(result: &mut Value, engine: &str, trust: Trust, evidence_label: &str) {
    if !result.is_object() {
        *result = json!({"value": result.take()});
    }
    let object = result.as_object_mut().expect("object");
    object.insert("engine".into(), json!(engine));
    object.insert("engine_frozen".into(), json!(engine == ENGINE_RUST_VM));
    object.insert("trust".into(), json!(trust.as_str()));
    object.insert("evidence_label".into(), json!(evidence_label));
    let labels = match engine {
        ENGINE_ART => json!({
            "frame": "host-observed",
            "tree": "guest-asserted",
            "logs": "guest-asserted",
            "input_acks": "guest-asserted",
            "state_change": "host-observed",
        }),
        ENGINE_NATIVE_CHILD => json!({
            "frame": "host-observed",
            "tree": "guest-asserted",
            "logs": "guest-asserted",
        }),
        _ => json!({
            "frame": "guest-asserted",
            "tree": "guest-asserted",
            "logs": "guest-asserted",
        }),
    };
    object.insert("evidence".into(), labels);
}

/// Add the bound frame's identity (sequence, hash, capture time) when there is
/// one. The sequence is what proves a frame is new; it is never invented.
fn label_frame(result: &mut Value, session: &ArtSession) {
    let Some((seq, md5, captured_at)) = session.frame_info() else {
        return;
    };
    let (_, buffer_generation, frame_number) =
        session.frame_identity_meta().unwrap_or((seq, None, None));
    if let Some(object) = result.as_object_mut() {
        object.entry("frame".to_string()).or_insert_with(|| {
            let mut frame = json!({
                "frame_seq": seq,
                "md5": md5,
                "captured_at": captured_at,
                // P3b: a tree-only reply carries no PNG, so its identity is the
                // C1 store counter/producer frame number, never a copied buffer.
                "buffer_generation": buffer_generation,
                "frame_number": frame_number,
            });
            if md5.is_empty() {
                // P9: this reply bound the tree to C1 **metadata**, not pixels.
                // Say so instead of implying a capture the caller never asked
                // for; a later screenshot is still checkable against
                // `buffer_generation`/`frame_number`.
                frame["pixels"] = json!(false);
                frame["identity"] = json!("C1 buffer metadata (no pixel copy)");
            }
            frame
        });
        object.insert("last_frame_seq".into(), json!(session.last_frame_seq()));
    }
}

/// Per-phase timers for one verb (W55).
///
/// `total_ms` is what the caller waited; the phase fields come from the
/// engine's own measurements around the single `acos-art` round trip and the
/// host-side absorb. Nothing here is estimated except
/// `settle_estimate_ms`, which is defined as the remainder and says so.
fn label_timing(result: &mut Value, session: &ArtSession, tool: &str, started: std::time::Instant) {
    let total_ms = started.elapsed().as_millis() as u64;
    let Some(object) = result.as_object_mut() else {
        return;
    };
    let mut timing = json!({
        "total_ms": total_ms,
        "note": "total_ms is the whole serve verb; the other fields are measured around the \
                 acos-art round trip and the host-side absorb",
    });
    match tool {
        "acos_tap" | "acos_text" | "acos_key" | "acos_swipe" | "acos_action" => {
            if let Some(input) = session.last_input_timing() {
                let mut input_json = input.to_json();
                // P1: copy the guest's settle block into `timing.input` as
                // well as the reply's top-level `settle`, so either consumer
                // sees the same five phase fields.
                if let (Some(settle), Some(input_map)) =
                    (session.last_input_settle(), input_json.as_object_mut())
                {
                    for key in [
                        "mode",
                        "settled",
                        "ack_ms",
                        "first_change_ms",
                        "frame_ms",
                        "state_changed",
                        "bound",
                    ] {
                        if let Some(value) = settle.get(key) {
                            input_map.insert(key.to_string(), value.clone());
                        }
                    }
                }
                if let Some(map) = timing.as_object_mut() {
                    map.insert("input".into(), input_json);
                }
            }
        }
        "acos_observe" | "acos_observe_tree" | "acos_assert" => {
            if let Some(phase) = session.last_phase_timing() {
                if let Some(map) = timing.as_object_mut() {
                    map.insert("read".into(), phase.to_json());
                }
            }
        }
        _ => {}
    }
    object.insert("timing".into(), timing);
}

// -- verb implementations --------------------------------------------------- //

/// `acos_net`: the session's network controls, on the live session API.
///
/// **NET5: this verb is the module's control path, not a second implementation.**
/// The `network` service module owns the relay and its five ops; `acos_net` is
/// the documented convenience spelling of exactly those ops, so this function
/// parses the arguments (the closed [`acos_netd::net_ctl::net_ctl_schema`] that
/// `acos-mcp` also advertises) and forwards them as one module control request
/// `{op: "ctl", id: "network", ctl_op: <action>}`. `acos_service_ctl {module:
/// "network", op: <action>}` and `acos_net {action: <action>}` therefore run the
/// same code in the launcher, and `crates/acos-mcp/tests/net_ctl_parity.rs`
/// pins that neither surface can grow a private copy.
///
/// A session without the module answers `NETWORK_UNAVAILABLE` naming the attach
/// call; a relay that is down does the same (fail closed), never a silent
/// offline.
fn net_ctl(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    use acos_netd::net_ctl::{action_keys, NetAction};
    let action = NetAction::from_args(args).map_err(|e| BackendError::Error {
        code: ErrorCode::InvalidArgument,
        detail: e.message,
    })?;
    // The module's control op is the action name; its arguments are the keys that
    // action owns (the parser above already refused every other key).
    let mut ctl_args = serde_json::Map::new();
    for key in action_keys(action.name()) {
        if let Some(value) = args.get(*key) {
            ctl_args.insert((*key).to_string(), value.clone());
        }
    }
    let reply = session.service_op(json!({
        "op": "ctl",
        "id": acos_services::modules::network::MODULE_ID,
        "ctl_op": action.name(),
        "args": Value::Object(ctl_args),
    }))?;
    if reply.get("ok").and_then(Value::as_bool) == Some(false) {
        // The module's structured refusal, mapped onto the transport's codes: a
        // missing network is `NETWORK_UNAVAILABLE`, never a silent offline.
        let code = match reply.get("code").and_then(Value::as_str) {
            Some(acos_services::error::codes::NETWORK_UNAVAILABLE) => ErrorCode::NetworkUnavailable,
            Some(acos_services::error::codes::NETWORK_NO_SUCH_SESSION) => {
                ErrorCode::SessionNotFound
            }
            Some(acos_services::error::codes::SERVICE_MODULE_REJECTED) => {
                ErrorCode::InvalidArgument
            }
            Some(acos_services::error::codes::SERVICE_MODULE_UNAVAILABLE) => {
                ErrorCode::NetworkUnavailable
            }
            _ => ErrorCode::Internal,
        };
        return Err(BackendError::Error {
            code,
            detail: reply
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("the network module refused the control")
                .to_string(),
        });
    }
    let mut value = reply.get("value").cloned().unwrap_or(Value::Null);
    value["session_id"] = json!(args
        .pointer("/base/session_id")
        .or_else(|| args.get("session_id"))
        .and_then(Value::as_str)
        .unwrap_or(""));
    Ok(value)
}

fn launch_reply(
    request_id: &str,
    id: &str,
    held: &HeldArtSession,
    session: &mut ArtSession,
    tree: &UiTree,
    fresh_guest: bool,
    reused_live_session: bool,
    restarted_on_live_session: bool,
    restarted_finished_task: bool,
    replaced_guest: Option<Value>,
    started: std::time::Instant,
    args: &Value,
) -> Envelope {
    let shaped = shaped_tree(&held.artifacts, tree, 2000, args);
    // SERVELEAK2/F3: this launch now owns the id. A client that launched the
    // session earlier keeps its old token and can see that its guest was
    // replaced (see `SessionBackend::shutdown`).
    let session_token = held.renew_launch_token();
    let mut result = json!({
        "session_id": id,
        "session_token": session_token,
        "launched": true,
        "relaunch": restarted_on_live_session,
        "reused_live_session": reused_live_session,
        "restarted_finished_task": restarted_finished_task,
        "data_preserved": restarted_on_live_session,
        "replaced_guest": replaced_guest,
        "activity": session.activity(),
        "apk": held.apk.display().to_string(),
        "artifacts_dir": std::fs::canonicalize(&held.artifacts)
            .unwrap_or_else(|_| held.artifacts.clone())
            .display()
            .to_string(),
        "stage_reached": "first_frame",
        "isolation": if fresh_guest { "fresh-guest-process" } else { "live-session" },
        "tree": shaped.view,
        "tree_shaped": true,
        "tree_max_nodes": shaped.max_nodes,
        "tree_node_count": shaped.node_count,
        "tree_truncated": shaped.truncated,
        "tree_complete": shaped.complete,
        "tree_truncated_by": shaped.truncated_by,
        "tree_guest_truncated": shaped.guest_truncated,
        "tree_max_nodes_truncated": shaped.max_nodes_truncated,
        "tree_path": shaped.tree_path,
        "tree_next_cursor": shaped.next_cursor,
        "events": [],
        // FB5: `ms` is the time from launch start to when this rung's evidence
        // was **observed** — not a guess. `acos-art`'s ready line proves
        // `process`, `activity_resumed` and `first_frame` in one observation,
        // so the three carry the measured boot time; rungs a future launcher
        // reports earlier would carry their own. `ms_basis` says which.
        "boot_ms": session.session_start_ms(),
        "ms_basis": "observed_at_ready",
        "stages": [
            {"stage": "process", "ok": true, "status": "ok", "ms": session.session_start_ms()},
            {"stage": "activity_resumed", "ok": true, "status": "ok", "ms": session.session_start_ms()},
            {"stage": "first_frame", "ok": true, "status": "ok", "ms": session.session_start_ms()}
        ],
    });
    // PROVENANCE: which APK this guest booted, with its digest, the engine and
    // the fidelity. The digest is what makes "the launch passed" checkable
    // against the build under test (feedback 2026-11-14: a stale APK passed).
    result["provenance"] =
        acos_protocol::provenance::block(&held.apk, None, ENGINE_ART, Fidelity::ArtReference);
    if let Some(name) = held.device_name() {
        result["device_name"] = json!(name);
    }
    if restarted_finished_task {
        result["note"] = json!(
            "the previous task had finished; the guest was restarted with app-data preserved"
        );
    }
    label_meta(&mut result, ENGINE_ART, held.trust, EVIDENCE_HOST_PIXEL);
    // ZPROD3: a session that really runs a zygote child says so, with the facts
    // the keeper acked. With the flag off `merge_zygote_fields` changes nothing,
    // so the launch reply is unchanged byte for byte.
    merge_zygote_fields(&mut result, session);
    result["animations"] = json!(session.animations());
    result["theme"] = json!(session.theme());
    result["insets"] = json!(session.insets());
    if session.webview_attached() && session.theme() == "dark" {
        result["webview_css_color_scheme"] = json!("unchanged");
        result["fidelity_note"] = json!(
            "WebView CSS prefers-color-scheme is not changed by ACOS theme control: the host-shared Chromium broker has no theme channel; pages using prefers-color-scheme keep the broker default. Android framework resources (-night) and uiMode are changed."
        );
    }
    // ADR-0029 item 4: the attached modules and their fidelity, as the
    // launcher's ready line reported them.
    result["modules"] = json!(session.modules());
    result["extra_apks"] = extra_apks_json(session.extra_apks());
    // H13b: which boot image this session booted and whether its cache hit.
    result["boot_image"] = session
        .boot_image()
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    label_frame(&mut result, session);
    // P9: the same `settle` object the tree verbs return, so a launch says how
    // its tree was bound (`strict-event` on the P12 event rule, or
    // `probe-fresh` from the first traversal with no quiet window).
    result["settle"] = session.last_tree_settle().cloned().unwrap_or(Value::Null);
    // G3c: how the first frame was bound. A frame that is still only the window
    // skeleton is published as `first_frame.placeholder: true` *and* with
    // `frame.meaningful: false`, so an assertion can never rest on it.
    if let Some(report) = session.first_frame_report() {
        result["first_frame"] = report.to_json();
        if report.placeholder || report.suspect {
            if let Some(frame) = result.get_mut("frame").and_then(Value::as_object_mut) {
                frame.insert("meaningful".into(), json!(!report.placeholder));
                frame.insert("placeholder".into(), json!(report.placeholder));
                if report.suspect {
                    // FB2c: a text-free skeleton whose frame moved is a normal
                    // frame with a warning, never a blocked verdict.
                    frame.insert("placeholder_suspect".into(), json!(true));
                }
            }
            if report.suspect {
                result["warnings"] = json!([{
                    "code": "PLACEHOLDER_SUSPECT",
                    "message": "the first frame is the window skeleton (no app text), but its pixels \
                                changed and/or a newer frame was published: reported as a normal frame \
                                (a text-free custom View / SurfaceView / GL / image-only screen looks \
                                like this), not as a placeholder. If the screen should show app UI, \
                                check that the content actually mounted.",
                    "frame_seq": report.frame_seq,
                    "pixels_changed": report.pixels_changed,
                    "frames_advanced": report.frames_advanced,
                }]);
            }
        }
    }
    if args.get("rn").and_then(Value::as_bool).unwrap_or(false) {
        let warning = json!({
            "code": "RN_FLAG_UNNECESSARY_ON_ART",
            "message": "`rn: true` is unnecessary on the ART engine and was ignored; \
                        React Native APKs boot natively via plain `acos_launch {\"apk\": ...}` \
                        (`rn: true` is only for legacy `engine: \"rust-vm\"`).",
        });
        match result.get_mut("warnings").and_then(Value::as_array_mut) {
            Some(warnings) => warnings.push(warning),
            None => {
                result["warnings"] = json!([warning]);
            }
        }
    }
    label_timing(&mut result, session, "acos_launch", started);
    if args.get("full").and_then(Value::as_bool).unwrap_or(false) {
        result["full_tree"] = json!(true);
    }
    // FB2: a window whose content never mounted is **not** a launch pass. The
    // placeholder label above was the evidence `acos_launch` used to publish as
    // `pass` / `first_frame` (feedback: launch `pass`, `first_frame`, 9 nodes,
    // `pixels: false`, stuck for 40+ s while SoLoader looped on a missing
    // `libworklets.so`). Report it as `blocked` with `reason:
    // placeholder-content` and the first log line that explains it.
    // FB2c: the label is not sticky — `placeholder_frame_report()` answers only
    // while the *current* bound frame is still the placeholder.
    let logcat_path = held
        .artifacts
        .join(acos_protocol::artifacts::logcat_file_name());
    let mut cached_log_lines: Option<Vec<String>> = None;
    if held.trust == Trust::Trusted
        && (!logcat_path.is_file() || session.placeholder_frame_report().is_some())
    {
        if let Ok(records) = session.logs_since(0) {
            // Single writer: the `logs` round trip above flushed a live logd
            // mirror; rewriting the file would truncate it under its handle.
            if !session.has_live_logcat_mirror(&logcat_path) {
                let _ = acos_verify::artifacts::write_logcat(&held.artifacts, &records);
            }
            cached_log_lines = Some(format_log_lines_for_hint(&records));
        }
    }
    let placeholder_failure = match session.placeholder_frame_report().cloned() {
        Some(report) => {
            let lines = cached_log_lines.unwrap_or_else(|| log_lines_for_hint(session));
            Some(placeholder_launch_error(
                id,
                &report,
                session.last_frame_number(),
                placeholder_hint_line(&lines),
            ))
        }
        None => None,
    };
    if let Some(error) = placeholder_failure {
        // The ladder is published with the reply, so a caller sees *where* the
        // launch stopped even though the envelope is a failure.
        result["stage_reached"] = json!("window");
        result["content"] = json!({
            "mounted": false,
            "reason": "placeholder-content",
            "note": "the window and its decor exist; the app's own content never mounted",
        });
        if let Some(stages) = result.get_mut("stages").and_then(Value::as_array_mut) {
            for stage in stages.iter_mut() {
                if stage.get("stage").and_then(Value::as_str) == Some("first_frame") {
                    *stage = json!({
                        "stage": "first_frame",
                        "ok": false,
                        "status": "blocked",
                        "blocker": {
                            "code": ErrorCode::PlaceholderContent.as_str(),
                            "message": error.message,
                        },
                    });
                }
            }
        }
        return Envelope::failure(
            request_id,
            ProtocolBackend::AcosNative,
            Fidelity::ArtReference,
            error,
            Metrics::wall_ms(started.elapsed().as_millis() as u64),
        )
        .with_session_id(id.to_string())
        .with_value_result(result)
        .with_capabilities(["apk.inspect", "lifecycle", "ui.frame", "ui.tree"]);
    }
    lean_launch_result(&mut result, verbose_requested(args).unwrap_or(false));
    Envelope::pass(
        request_id,
        ProtocolBackend::AcosNative,
        Fidelity::ArtReference,
        Metrics::wall_ms(started.elapsed().as_millis() as u64),
    )
    .with_session_id(id.to_string())
    .with_value_result(result)
    .with_capabilities(["apk.inspect", "lifecycle", "ui.frame", "ui.tree"])
}

fn format_log_lines_for_hint(records: &[acos_verify::LogRecord]) -> Vec<String> {
    let priority = |level: LogLevel| match level {
        LogLevel::Verbose => "V",
        LogLevel::Debug => "D",
        LogLevel::Info => "I",
        LogLevel::Warn => "W",
        LogLevel::Error => "E",
    };
    records
        .iter()
        .map(|record| {
            format!(
                "{} {:<8} {}",
                priority(record.level),
                record.tag,
                record.message
            )
        })
        .collect()
}

/// FB2: the guest log lines a launch reply may quote.
///
/// The sink drops oldest first and a React Native launch opens with hundreds of
/// SoLoader lines, so the launch reply carries at most one *chosen* line rather
/// than a wall of them; `acos_logs` remains the whole record.
fn log_lines_for_hint(session: &mut ArtSession) -> Vec<String> {
    match session.logs_since(0) {
        Ok(records) => format_log_lines_for_hint(&records),
        // A launch whose guest is wedged cannot promise a log snapshot; the
        // error still says `placeholder-content` and points at `acos_logs`.
        Err(_) => Vec::new(),
    }
}

/// FB2: the first line that *explains* a launch whose content never mounted.
///
/// Ordered by how much it tells an agent: a missing native symbol names the
/// library, SoLoader's "couldn't find" line names it too, then a fatal JS/
/// runtime line, then the first Error/Fatal (`E`/`F`) line. Benign `I`/`W`
/// `SoLoader` startup chatter is skipped so real `ReactNativeJS` /
/// `AndroidRuntime` errors are surfaced instead.
fn placeholder_hint_line(lines: &[String]) -> Option<String> {
    const MARKERS: [&str; 4] = [
        "UnsatisfiedLinkError",
        "couldn't find",
        "FATAL EXCEPTION",
        "FATAL",
    ];
    for marker in MARKERS {
        if let Some(line) = lines.iter().find(|line| line.contains(marker)) {
            return Some(line.trim().to_string());
        }
    }
    lines
        .iter()
        .find(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("E ")
                || trimmed.starts_with("E/")
                || trimmed.starts_with("F ")
                || trimmed.starts_with("F/")
        })
        .map(|line| line.trim().to_string())
}

fn is_native_library_hint(line: &str) -> bool {
    line.contains("UnsatisfiedLinkError")
        || line.contains("couldn't find")
        || line.contains("dlopen")
        || line.contains("SoLoader")
}

/// FB2: the structured failure for a launch that reached only the window.
///
/// `blocked` / `PLACEHOLDER_CONTENT` (reason `placeholder-content`), with the
/// bound-skeleton facts and one log line. Never a pass: the whole point is that
/// `pass` + `first_frame` on a splash that never mounts is a false green.
fn placeholder_launch_error(
    id: &str,
    report: &crate::engine::art::FirstFrameReport,
    frame_number: Option<u64>,
    log_hint: Option<String>,
) -> ProtocolError {
    let sentence = crate::engine::art::placeholder_evidence_sentence(report);
    let detail = format!(
        "launch reached the window skeleton and nothing about the frame moved, so the app's content \
         never mounted ({} node(s), no app text) after {} traversal(s)/{} ms ({} event wait(s)); \
         {sentence}; reason: placeholder-content",
        report.nodes, report.traversals, report.waited_ms, report.event_waits
    );
    let mut details = json!({
        "reason": "placeholder-content",
        "session_id": id,
        "nodes": report.nodes,
        "traversals": report.traversals,
        "event_waits": report.event_waits,
        "waited_ms": report.waited_ms,
        "settled": report.settled,
        "bound": report.bound,
        "frame_number": frame_number,
        "frame_number_advanced": report.frames_advanced,
        "pixels_compared": report.pixels_compared,
        "pixels_changed": report.pixels_changed,
        "budget_ms": report.budget_ms,
    });
    let hint = match &log_hint {
        Some(line) => {
            details["log_hint"] = json!(line);
            if is_native_library_hint(line) {
                format!(
                    "The window exists; the app's own content never mounted. The launch already waited its \
                     whole content budget (`ACOS_ART_FIRST_FRAME_MS`, {} ms), so a longer timeout cannot \
                     mount content that is not there: the guest log names the cause in this line: \
                     `{line}`. A native library the app references but the APK does not ship for the host \
                     ABI is the usual cause: run `acos_inspect` and read its `warnings`, then `acos_logs` \
                     around that line.",
                    report.budget_ms
                )
            } else {
                format!(
                    "The window exists; the app's own content never mounted. The launch already waited its \
                     whole content budget (`ACOS_ART_FIRST_FRAME_MS`, {} ms), so a longer timeout cannot \
                     mount content that is not there: the guest log reported `{line}`. Read `acos_logs` \
                     around that line for the full error context.",
                    report.budget_ms
                )
            }
        }
        None => format!(
            "The window exists; the app's own content never mounted and the guest log carried no \
             explaining line. The launch already waited its whole content budget \
             (`ACOS_ART_FIRST_FRAME_MS`, {} ms); a longer timeout only reproduces this. Read \
             `acos_logs` for the first error, exception, or missing-library line; \
             `acos_inspect` cross-checks the APK's referenced native libraries against lib/<abi>/.",
            report.budget_ms
        ),
    };
    ProtocolError::new(ErrorCode::PlaceholderContent, detail)
        .with_hint(hint)
        .with_details(details)
}

/// FB2: what a caller asked for with `screenshot`.
///
/// `true` means "write it where this session keeps its frames and tell me the
/// path" (the agent-facing form: no path to invent); a string keeps the CLI's
/// `--screenshot <path>` contract. Anything else is an argument error, never a
/// silent no-op.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScreenshotRequest {
    None,
    Default,
    Path(PathBuf),
}

fn screenshot_request(args: &Value) -> Result<ScreenshotRequest, BackendError> {
    match args.get("screenshot") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(ScreenshotRequest::None),
        Some(Value::Bool(true)) => Ok(ScreenshotRequest::Default),
        Some(Value::String(s)) if s.trim().eq_ignore_ascii_case("true") => {
            Ok(ScreenshotRequest::Default)
        }
        Some(Value::String(s)) if s.trim().eq_ignore_ascii_case("false") => {
            Ok(ScreenshotRequest::None)
        }
        Some(Value::String(path)) if !path.trim().is_empty() => {
            let path = screenshot_path(path)?;
            Ok(ScreenshotRequest::Path(PathBuf::from(path)))
        }
        Some(other) => Err(BackendError::Error {
            code: ErrorCode::InvalidArgument,
            detail: format!(
                "`screenshot` must be true (write under the session's artifacts and return the \
                 path) or a file path (got {other})"
            ),
        }),
    }
}

fn screenshot_path(raw: &str) -> Result<&str, BackendError> {
    let trimmed = raw.trim();
    let Some(first) = trimmed.chars().next() else {
        return Err(BackendError::Error {
            code: ErrorCode::InvalidArgument,
            detail: "`screenshot` path must not be empty".to_string(),
        });
    };
    if first == '"' || first == '\'' {
        if trimmed.len() < 2 || trimmed.chars().last() != Some(first) {
            return Err(BackendError::Error {
                code: ErrorCode::InvalidArgument,
                detail: "`screenshot` path has an unbalanced surrounding quote".to_string(),
            });
        }
        let inner = &trimmed[first.len_utf8()..trimmed.len() - first.len_utf8()];
        if inner.trim().is_empty() {
            return Err(BackendError::Error {
                code: ErrorCode::InvalidArgument,
                detail: "`screenshot` path must not be empty".to_string(),
            });
        }
        return Ok(inner);
    }
    if matches!(trimmed.chars().last(), Some('"') | Some('\'')) {
        return Err(BackendError::Error {
            code: ErrorCode::InvalidArgument,
            detail: "`screenshot` path has an unbalanced surrounding quote".to_string(),
        });
    }
    Ok(trimmed)
}

/// `png: true` is the documented shorthand for "write this frame's PNG"
/// (docs/AGENT_API.md, `tools/art-runtime/agent_loop.py`, the MCP
/// `acos_observe` schema). It means `screenshot: true` — write under the
/// session's artifacts and report the path — unless the caller named a
/// destination. Silently ignoring it (the old behaviour) made a documented
/// argument a no-op.
fn png_shorthand(request: ScreenshotRequest, args: &Value) -> ScreenshotRequest {
    match (request, args.get("png").and_then(Value::as_bool)) {
        (ScreenshotRequest::None, Some(true)) => ScreenshotRequest::Default,
        (request, _) => request,
    }
}

/// The pixel size in a PNG's IHDR chunk (16-byte signature + 8-byte length/type
/// header, then width and height). Header-only: an 80 KB frame is never decoded
/// just to say how big it is.
#[cfg(test)]
fn png_pixel_size(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read as _;
    let mut header = [0u8; 24];
    let mut file = std::fs::File::open(path).ok()?;
    file.read_exact(&mut header).ok()?;
    png_header_size(&header)
}

/// Width and height from a PNG's first 24 bytes (signature + `IHDR`).
fn png_header_size(header: &[u8; 24]) -> Option<(u32, u32)> {
    if &header[..8] != b"\x89PNG\r\n\x1a\n" || &header[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let height = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    Some((width, height))
}

/// FB2: write the session's current frame as a PNG and describe it.
///
/// The bytes are the launcher's own artifact — already a compressed lossless
/// PNG (SHOTZ), so this is one kernel-side copy and never a re-encode. The reply
/// carries the absolute path, the pixel size, the display size and
/// `display_origin` (so a screenshot coordinate converts to a tree coordinate),
/// and the frame identity it is bound to.
///
/// A frame with no app pixels (the launch placeholder, or a guest that published
/// nothing) is a structured `NO_FRESH_FRAME`, never an empty success and never
/// a file the caller mistakes for the app.
fn attach_screenshot(
    session: &mut ArtSession,
    artifacts: &Path,
    allowed_roots: &[PathBuf],
    request: ScreenshotRequest,
    verb: &str,
    result: &mut Value,
) -> Result<(), BackendError> {
    let request_dest = match request {
        ScreenshotRequest::None => return Ok(()),
        ScreenshotRequest::Default => None,
        ScreenshotRequest::Path(path) => Some(path),
    };
    if session.placeholder_frame() {
        return Err(placeholder_screenshot_error(verb));
    }
    let (source, frame_seq, md5, bytes) = session.screenshot_source()?;
    write_screenshot(
        artifacts,
        allowed_roots,
        request_dest,
        verb,
        (&source, frame_seq, &md5, bytes),
        (session.width(), session.height()),
        session.display_origin(),
        result,
    )
}

/// FB2: a screenshot requested on the launch placeholder.
///
/// Structured `NO_FRESH_FRAME` — not an empty success, not a silent no-op, and
/// not splash pixels presented as the app: the window skeleton has no app
/// content to photograph.
fn placeholder_screenshot_error(verb: &str) -> BackendError {
    super::live_frame_unavailable(format!(
        "the current frame is the launch placeholder (the window skeleton: the app's content \
         never mounted), so it has no screenshot to give; this is a placeholder/no-pixel frame, \
         not a fresh app frame (reason: placeholder-content). Read `first_frame`/`acos_logs` for \
         why the content did not mount ({verb})"
    ))
}

/// FB2c: confine a screenshot destination to a safe allowed root.
///
/// The argument came from an MCP/CLI caller, so it is untrusted input: `true`
/// means the session's own `screenshots/` dir, a relative path resolves
/// **against the session artifacts directory** (never the daemon's cwd), and
/// an absolute path must stay inside the session artifacts directory, one of
/// the server's `allowed_roots` (workspace/cwd), or the OS temp directory.
/// `..` components, a symlink leaving the allowed roots, a symlink leaf, and a
/// destination that is the source frame itself are all refused before anything
/// is created or copied.
fn confine_screenshot_dest(
    artifacts: &Path,
    allowed_roots: &[PathBuf],
    request_dest: Option<PathBuf>,
    verb: &str,
    frame_seq: u64,
    source: &Path,
    temp_dir: &Path,
) -> Result<(PathBuf, Vec<PathBuf>), BackendError> {
    let base = std::fs::canonicalize(artifacts).map_err(|error| BackendError::Error {
        code: ErrorCode::RenderIo,
        detail: format!(
            "the session artifacts directory {} is not usable: {error}",
            artifacts.display()
        ),
    })?;
    let Some(requested) = request_dest else {
        let dir = base.join("screenshots");
        std::fs::create_dir_all(&dir).map_err(|error| BackendError::Error {
            code: ErrorCode::RenderIo,
            detail: format!("cannot create {}: {error}", dir.display()),
        })?;
        let stem = verb.replace("acos_", "");
        let roots = vec![base.clone()];
        let primary = dir.join(format!("{stem}-{frame_seq}.png"));
        if std::fs::symlink_metadata(&primary).is_err() {
            return Ok((primary, roots));
        }
        let mut suffix = 1u64;
        loop {
            let candidate = dir.join(format!("{stem}-{frame_seq}-{suffix}.png"));
            if std::fs::symlink_metadata(&candidate).is_err() {
                return Ok((candidate, roots));
            }
            suffix += 1;
        }
    };
    let mut permitted_roots = vec![base.clone()];
    for root in allowed_roots {
        if let Ok(real) = std::fs::canonicalize(root) {
            if !permitted_roots.contains(&real) {
                permitted_roots.push(real);
            }
        }
    }
    let temp_root = std::fs::canonicalize(temp_dir).unwrap_or_else(|_| temp_dir.to_path_buf());
    if !permitted_roots.contains(&temp_root) {
        permitted_roots.push(temp_root.clone());
    }
    let within_permitted = |path: &Path| permitted_roots.iter().any(|root| path.starts_with(root));
    let reject = |why: &str| BackendError::Error {
        code: ErrorCode::InvalidArgument,
        detail: format!(
            "`screenshot` must be true or a path inside the session's artifacts directory ({}), \
             an allowed workspace root, or {}; {why}",
            base.display(),
            temp_root.display()
        ),
    };
    if requested
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(reject("a `..` component is refused"));
    }
    if requested.as_os_str().is_empty() {
        return Err(reject("an empty path is refused"));
    }
    let candidate = if requested.is_absolute() {
        requested.clone()
    } else {
        base.join(&requested)
    };
    let Some(name) = candidate.file_name().map(|n| n.to_os_string()) else {
        return Err(reject("the path names no file"));
    };
    let Some(parent) = candidate.parent() else {
        return Err(reject("the path names no directory"));
    };
    // Refuse *before* creating anything: resolve the deepest ancestor that
    // already exists, so a symlink that leaves the allowed roots is caught
    // without mkdir'ing through it.
    let mut probe = parent.to_path_buf();
    while !probe.exists() {
        let Some(up) = probe.parent().map(Path::to_path_buf) else {
            return Err(reject("no existing ancestor directory"));
        };
        probe = up;
    }
    let probe_real = std::fs::canonicalize(&probe).map_err(|error| BackendError::Error {
        code: ErrorCode::RenderIo,
        detail: format!("cannot resolve {}: {error}", probe.display()),
    })?;
    if !within_permitted(&probe_real) {
        return Err(reject(&format!(
            "{} is outside the allowed roots",
            probe_real.display()
        )));
    }
    std::fs::create_dir_all(parent).map_err(|error| BackendError::Error {
        code: ErrorCode::RenderIo,
        detail: format!("cannot create {}: {error}", parent.display()),
    })?;
    // Canonicalize *after* creating the directory: symlinks resolve, so a link
    // that leaves the allowed roots is caught here, not by the write.
    let parent_real = std::fs::canonicalize(parent).map_err(|error| BackendError::Error {
        code: ErrorCode::RenderIo,
        detail: format!("cannot resolve {}: {error}", parent.display()),
    })?;
    if !within_permitted(&parent_real) {
        return Err(reject(&format!(
            "{} is outside the allowed roots",
            parent_real.display()
        )));
    }
    let dest = parent_real.join(name);
    // A symlink as the last component would be followed by `fs::copy` (writing
    // through it, wherever it points).
    if std::fs::symlink_metadata(&dest).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(reject(&format!("{} is a symlink", dest.display())));
    }
    let source_real = std::fs::canonicalize(source).unwrap_or_else(|_| source.to_path_buf());
    let dest_real = std::fs::canonicalize(&dest).unwrap_or_else(|_| dest.clone());
    if dest_real == source_real {
        return Err(reject(
            "the destination is the frame artifact itself; copying it would truncate the frame",
        ));
    }
    Ok((dest, permitted_roots))
}

/// Copy `source` to `dest` without a check-then-use window (CWE-367).
///
/// The parent is opened `O_DIRECTORY|O_NOFOLLOW` and its *opened* real path
/// (`/proc/self/fd`) must still be inside `permitted_roots`; the leaf is then
/// opened relative to that descriptor with `openat(.., O_NOFOLLOW)`, so a
/// symlink swapped in after [`confine_screenshot_dest`] is refused (`ELOOP`)
/// instead of followed. A regular file is overwritten in place. The PNG size
/// is read back from the same handle: there is no second path-based open.
fn copy_screenshot_no_follow(
    source: &Path,
    dest: &Path,
    permitted_roots: &[PathBuf],
) -> std::io::Result<(u32, u32)> {
    use std::io::{Read as _, Seek as _};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let invalid = |why: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, why);
    let (Some(parent), Some(leaf)) = (dest.parent(), dest.file_name()) else {
        return Err(invalid(format!("{} names no file", dest.display())));
    };
    let c_parent = std::ffi::CString::new(parent.as_os_str().as_bytes())
        .map_err(|e| invalid(e.to_string()))?;
    let c_leaf = std::ffi::CString::new(leaf.as_bytes()).map_err(|e| invalid(e.to_string()))?;
    // SAFETY: open(2) on a NUL-terminated path; ownership moves into `dir`.
    let dir_fd = unsafe {
        libc::open(
            c_parent.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(invalid(format!("{} is a symlink", parent.display())));
        }
        return Err(err);
    }
    // SAFETY: `dir_fd` is a freshly opened descriptor this function owns.
    let dir = unsafe { std::fs::File::from_raw_fd(dir_fd) };
    let dir_real = std::fs::read_link(format!("/proc/self/fd/{}", dir.as_raw_fd()))?;
    if !permitted_roots
        .iter()
        .any(|root| dir_real.starts_with(root))
    {
        return Err(invalid(format!(
            "{} is outside the allowed roots",
            dir_real.display()
        )));
    }
    let mut input = std::fs::File::open(source)?;
    let source_meta = input.metadata()?;
    // SAFETY: openat(2) relative to the directory descriptor held above.
    let out_fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_leaf.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if out_fd < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ELOOP) {
            return Err(invalid(format!("{} is a symlink", dest.display())));
        }
        return Err(err);
    }
    // SAFETY: `out_fd` is a freshly opened descriptor this function owns.
    let mut output = unsafe { std::fs::File::from_raw_fd(out_fd) };
    let dest_meta = output.metadata()?;
    if !dest_meta.is_file() {
        return Err(invalid(format!("{} is not a regular file", dest.display())));
    }
    if dest_meta.dev() == source_meta.dev() && dest_meta.ino() == source_meta.ino() {
        return Err(invalid(
            "the destination is the frame artifact itself; copying it would truncate the frame"
                .to_string(),
        ));
    }
    // Truncate only after the identity checks, through the verified handle.
    output.set_len(0)?;
    std::io::copy(&mut input, &mut output)?;
    output.rewind()?;
    let mut header = [0u8; 24];
    output.read_exact(&mut header)?;
    png_header_size(&header).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} is not a readable PNG; refusing to describe it",
                dest.display()
            ),
        )
    })
}

/// The write/report half of [`attach_screenshot`], for a caller that already
/// holds the frame's artifact (a verb that just captured one).
fn write_screenshot(
    artifacts: &Path,
    allowed_roots: &[PathBuf],
    request_dest: Option<PathBuf>,
    verb: &str,
    frame: (&Path, u64, &str, u64),
    display: (u32, u32),
    origin: (i32, i32),
    result: &mut Value,
) -> Result<(), BackendError> {
    write_screenshot_with_temp_root(
        artifacts,
        allowed_roots,
        request_dest,
        verb,
        frame,
        display,
        origin,
        result,
        &std::env::temp_dir(),
    )
}

/// [`write_screenshot`] with the OS-temp allowed root made explicit, so tests
/// can keep rejection fixtures outside *every* permitted root even when the
/// checkout itself lives under `/tmp`.
#[allow(clippy::too_many_arguments)]
fn write_screenshot_with_temp_root(
    artifacts: &Path,
    allowed_roots: &[PathBuf],
    request_dest: Option<PathBuf>,
    verb: &str,
    (source, frame_seq, md5, bytes): (&Path, u64, &str, u64),
    (display_width, display_height): (u32, u32),
    (origin_x, origin_y): (i32, i32),
    result: &mut Value,
    temp_dir: &Path,
) -> Result<(), BackendError> {
    if bytes == 0 {
        return Err(super::live_frame_unavailable(
            "the frame artifact for this screenshot is empty",
        ));
    }
    let (dest, permitted_roots) = confine_screenshot_dest(
        artifacts,
        allowed_roots,
        request_dest,
        verb,
        frame_seq,
        source,
        temp_dir,
    )?;
    let (width, height) =
        copy_screenshot_no_follow(source, &dest, &permitted_roots).map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidInput {
                BackendError::Error {
                    code: ErrorCode::InvalidArgument,
                    detail: format!(
                        "`screenshot` destination {} refused: {error}",
                        dest.display()
                    ),
                }
            } else {
                BackendError::Error {
                    code: ErrorCode::RenderIo,
                    detail: format!(
                        "cannot write the screenshot {} from {}: {error}",
                        dest.display(),
                        source.display()
                    ),
                }
            }
        })?;
    // `dest` is already `canonical parent + leaf` and the leaf is a regular
    // file (never a symlink), so it is the absolute path.
    let absolute = dest;
    result["screenshot"] = json!({
        "path": absolute.display().to_string(),
        "bytes": bytes,
        "format": "png",
        "frame_seq": frame_seq,
        "md5": md5,
        "width": width,
        "height": height,
        "display_size": [display_width, display_height],
        "display_origin": [origin_x, origin_y],
        "note": "lossless PNG of the frame above; png_x = display_x - display_origin.x, png_y = display_y - display_origin.y (tree bounds are display space)",
    });
    Ok(())
}

fn observe_tree(
    session: &mut ArtSession,
    artifacts: &Path,
    allowed_roots: &[PathBuf],
    args: &Value,
) -> Result<Value, BackendError> {
    // FB2: `screenshot: true` is an argument error before any work is done.
    let screenshot = screenshot_request(args)?;
    let max_nodes = args
        .get("max_nodes")
        .and_then(Value::as_u64)
        .unwrap_or(2000) as usize;
    // P3b: the tree verb consumes P1's settle vocabulary. `strict` is the
    // default and unchanged; `fast` is for inspection/navigation, labelled in
    // the reply, and never accepted by an assertion.
    let settle = requested_settle_or(args, session.default_verb_settle())?;
    let t_begin = m5_now_us();
    // FB2c item 6: a screenshot is captured by the same traversal as the tree,
    // so the two cannot disagree about which frame is on screen.
    let tree =
        session.tree_with_settle_pixels(settle, !matches!(screenshot, ScreenshotRequest::None))?;
    let t_tree = m5_now_us();
    let shaped = shaped_tree(artifacts, &tree, max_nodes, args);
    let t_end = m5_now_us();
    if p3_enabled() {
        p3_trace(
            "serve",
            "serve.observe_tree",
            t_begin,
            t_end,
            &format!(
                "engine_us={} tree_json_us={} nodes={} tree_bytes={}",
                t_tree.saturating_sub(t_begin),
                t_end.saturating_sub(t_tree),
                shaped.node_count,
                serde_json::to_vec(&shaped.view)
                    .map(|v| v.len())
                    .unwrap_or(0)
            ),
        );
    }
    let (display_w, display_h) = session.display_size();
    let mut result = json!({
        "package": session.package(),
        "activity": session.activity(),
        "display": {"w": display_w, "h": display_h},
        "stage_reached": "first_frame",
        "windows": distinct_windows(&tree),
        "truncated": shaped.truncated,
        "tree_complete": shaped.complete,
        "tree_truncated_by": shaped.truncated_by,
        "tree_guest_truncated": shaped.guest_truncated,
        "tree_max_nodes_truncated": shaped.max_nodes_truncated,
        "max_nodes": shaped.max_nodes,
        "node_count": shaped.node_count,
        "tree": shaped.view,
        "tree_shaped": true,
        "tree_path": shaped.tree_path,
        "tree_next_cursor": shaped.next_cursor,
        "settle": session.last_tree_settle().cloned(),
    });
    if args.get("full").and_then(Value::as_bool).unwrap_or(false)
        || args
            .get("full_tree")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        result["full_tree"] = json!(true);
    }
    // FB2: the screenshot is of *this* bound frame, and its `display_origin`
    // says how a PNG pixel maps to a tree bound.
    attach_screenshot(
        session,
        artifacts,
        allowed_roots,
        screenshot,
        "acos_observe_tree",
        &mut result,
    )?;
    // LAYER1: the screenshot names the same window stack as the tree it is
    // bound to, so a frame and a tree from one reply cannot disagree.
    if let (Some(shot), false) = (result.get_mut("screenshot"), tree.windows.is_empty()) {
        shot["windows"] = json!(tree.windows.len());
    }
    Ok(result)
}

fn annotations_verb(
    session: &ArtSession,
    store: &Mutex<super::annotations::AnnotationStore>,
    artifacts: &Path,
    args: &Value,
) -> Result<Value, BackendError> {
    let (w, h) = session.display_size();
    let defaults = super::annotations::AnnotationDefaults {
        activity: session.activity().map(str::to_string),
        package: (!session.package().is_empty()).then(|| session.package().to_string()),
        display: (w > 0 && h > 0).then_some(super::annotations::DisplaySize { w, h }),
    };
    store
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .apply(args, artifacts, defaults)
}

fn observe(
    session: &mut ArtSession,
    artifacts: &Path,
    allowed_roots: &[PathBuf],
    args: &Value,
) -> Result<Value, BackendError> {
    let want_tree = args.get("tree").and_then(Value::as_bool).unwrap_or(false);
    let want_text = args.get("text").and_then(Value::as_bool).unwrap_or(false);
    let settle = requested_settle_or(args, session.default_verb_settle())?;
    let screenshot = png_shorthand(screenshot_request(args)?, args);
    let path = match &screenshot {
        ScreenshotRequest::Path(path) => Some(path.clone()),
        _ => None,
    };
    if want_tree || want_text {
        let tree = session
            .tree_with_settle_pixels(settle, !matches!(screenshot, ScreenshotRequest::None))?;
        let mut result = json!({
            "package": session.package(),
            "stage_reached": "first_frame",
            "frame": {
                "frame_seq": tree.frame.frame_seq,
                "width": tree.frame.width,
                "height": tree.frame.height,
                "content_hash": tree.frame.content_hash,
                "meaningful": true,
            },
        });
        if want_tree || want_text {
            let max_nodes = args
                .get("max_nodes")
                .and_then(Value::as_u64)
                .unwrap_or(2000) as usize;
            let shaped = shaped_tree(artifacts, &tree, max_nodes, args);
            let text_reply = if want_text {
                if shaped
                    .view
                    .get("compact")
                    .and_then(Value::as_bool)
                    == Some(true)
                {
                    let page_nodes = shaped
                        .view
                        .get("nodes")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    Some((
                        reply::compact_page_text(page_nodes),
                        shaped.node_count,
                        shaped.next_cursor,
                    ))
                } else {
                    let full_tree = tree_json_full(&tree);
                    let cursor =
                        args.get("cursor").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let (text, total, text_next) =
                        reply::compact_text(&full_tree, cursor, reply::DEFAULT_PAGE_SIZE);
                    Some((text, total, text_next))
                }
            } else {
                None
            };
            result["tree"] = shaped.view;
            result["tree_shaped"] = json!(true);
            result["truncated"] = json!(shaped.truncated);
            result["tree_complete"] = json!(shaped.complete);
            result["tree_truncated_by"] = json!(shaped.truncated_by);
            result["tree_guest_truncated"] = json!(shaped.guest_truncated);
            result["tree_max_nodes_truncated"] = json!(shaped.max_nodes_truncated);
            result["node_count"] = json!(shaped.node_count);
            result["tree_max_nodes"] = json!(shaped.max_nodes);
            result["tree_path"] = json!(shaped.tree_path);
            result["tree_next_cursor"] = json!(shaped.next_cursor);
            if let Some((text, total, text_next)) = text_reply {
                result["text"] = json!(text);
                result["text_node_count"] = json!(total);
                result["text_next_cursor"] = json!(text_next);
            }
        }
        result["settle"] = session.last_tree_settle().cloned().unwrap_or(Value::Null);
        if args.get("full").and_then(Value::as_bool).unwrap_or(false)
            || args
                .get("full_tree")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            result["full_tree"] = json!(true);
        }
        // FB2: `screenshot` used to be silently ignored on the tree path (the
        // agent got a tree, no file, no error). It is honoured here on the same
        // bound frame.
        attach_screenshot(
            session,
            artifacts,
            allowed_roots,
            screenshot,
            "acos_observe",
            &mut result,
        )?;
        if let (Some(shot), false) = (result.get_mut("screenshot"), tree.windows.is_empty()) {
            shot["windows"] = json!(tree.windows.len());
        }
        return Ok(result);
    }
    // A frame-only observe is a real, fresh host capture.
    // P2: the daemon keeps the PNG where the launcher wrote it and copies that
    // artifact to the caller's path with one kernel-side copy, instead of reading
    // 9.5 MiB into the daemon only to write the same bytes back out.
    let frame = session.capture_frame()?;
    let mut result = json!({
        "package": session.package(),
        "stage_reached": "first_frame",
        "frame": {
            "frame_seq": frame.frame_seq,
            "previous_seq": frame.previous_seq,
            "width": session.width(),
            "height": session.height(),
            "md5": frame.md5,
            "captured_at": frame.captured_at,
            "meaningful": frame.bytes > 0,
            "bytes": frame.bytes,
        },
    });
    // FB2: the capture above *is* the frame this verb answers with, so the
    // screenshot is written from it (never a second capture) and reported with
    // its `display_origin`. No `screenshot` argument keeps the previous shape:
    // the capture is reported, no copy is made.
    if screenshot == ScreenshotRequest::None {
        return Ok(result);
    }
    let t_write = m5_now_us();
    write_screenshot(
        artifacts,
        allowed_roots,
        path,
        "acos_observe",
        (&frame.path, frame.frame_seq, &frame.md5, frame.bytes),
        (session.width(), session.height()),
        session.display_origin(),
        &mut result,
    )?;
    m5_trace(
        "cli.serve_shot_write",
        t_write,
        m5_now_us(),
        &format!("png_bytes={}", frame.bytes),
    );
    Ok(result)
}

fn tap(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let settle = requested_settle_or(args, session.default_verb_settle())?;
    // FB3: the reply describes what the action changed (default on).
    let diff = diff_mode(args)?;
    session.set_diff_requested(diff.requests_diff());
    // SE1: reject an unverifiable pass before the input is injected.
    reject_expect_change_without_pixel_evidence(args)?;
    reject_expect_change_for_settle(args, settle)?;
    let result = if let Some((selector, describe)) = args_selector(args)? {
        // Input resolution, not evidence resolution: a `text` selector reaches
        // the platform's accessible name (text, else content description among
        // nodes the user can see) -- see `UiTree::find_input_target`. An
        // explicit `content_desc` selector names that field exactly instead.
        // Either way several user-visible matches are refused, never silently
        // picked.
        let tree = session.ensure_bound_tree()?;
        let target = resolve_input_node_in(&tree, &selector, &describe)?;
        session.set_settle_mode(settle);
        session.begin_input();
        let (x, y) = target.tap_point();
        session.tap_in_window(&target.window, x, y)?;
        // REL3E: the hit-test uses the tree the selector resolved against, i.e.
        // the same geometry `tap_point` came from; no extra traversal.
        let target =
            acos_protocol::ui::tap_target_json(Some(&describe), Some(&target), Some(&tree), x, y);
        input_result(session, "tap", target, diff)
    } else {
        let (Some(x), Some(y)) = (
            args.get("x").and_then(Value::as_i64),
            args.get("y").and_then(Value::as_i64),
        ) else {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "acos_tap needs `id`, `text`, `content_desc`, or both `x` and `y`"
                    .to_string(),
            });
        };
        // A coordinate tap has no selector; its hit-test still comes from the
        // already-bound tree (never a new traversal).
        let tree = session.bound_tree();
        session.set_settle_mode(settle);
        session.begin_input();
        session.tap(x as i32, y as i32)?;
        let target =
            acos_protocol::ui::tap_target_json(None, None, tree.as_ref(), x as i32, y as i32);
        input_result(session, "tap", target, diff)
    };
    check_expect_change(args, session, &result)?;
    Ok(result)
}

fn long_press(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let settle = requested_settle_or(args, session.default_verb_settle())?;
    let diff = diff_mode(args)?;
    session.set_diff_requested(diff.requests_diff());
    reject_expect_change_without_pixel_evidence(args)?;
    reject_expect_change_for_settle(args, settle)?;
    let duration_ms = match args.get("duration_ms") {
        None | Some(Value::Null) => 600,
        Some(Value::Number(number)) => match number.as_u64() {
            Some(ms) if (1..=30_000).contains(&ms) => ms,
            Some(_) | None => {
                return Err(BackendError::Protocol {
                    code: ErrorCode::InvalidArgument,
                    detail: "invalid argument `duration_ms`: must be an integer in 1..=30000"
                        .to_string(),
                    hint: Some("Pass a positive hold duration in milliseconds (1..=30000).".to_string()),
                    details: Some(json!({"field": "duration_ms", "reason": "must be in 1..=30000"})),
                })
            }
        },
        Some(other) => {
            return Err(BackendError::Protocol {
                code: ErrorCode::InvalidArgument,
                detail: format!("invalid argument `duration_ms`: must be an integer (got {other})"),
                hint: None,
                details: Some(json!({"field": "duration_ms", "reason": "must be a positive integer"})),
            })
        }
    };
    let has_selector = args.get("selector").is_some_and(|value| !value.is_null())
        || ["id", "content_desc", "text"].iter().any(|key| {
            args.get(*key)
                .and_then(Value::as_str)
                .is_some()
        });
    let has_point = args.get("x").is_some_and(|value| !value.is_null())
        || args.get("y").is_some_and(|value| !value.is_null());
    if has_selector && has_point {
        return Err(BackendError::Protocol {
            code: ErrorCode::InvalidArgument,
            detail: "long_press accepts `selector` or `x`/`y`, not both".to_string(),
            hint: Some("Pass a selector or explicit x and y, never both.".to_string()),
            details: Some(json!({"field": "selector", "reason": "selector and x/y are mutually exclusive"})),
        });
    }
    let nested_selector = match args.get("selector") {
        Some(value) if !value.is_null() => Some(
            serde_json::from_value::<Selector>(value.clone()).map_err(|error| BackendError::Protocol {
                code: ErrorCode::InvalidArgument,
                detail: format!("invalid argument `selector`: {error}"),
                hint: Some("Pass a selector object with `id`, `text` or `content_desc`.".to_string()),
                details: Some(json!({"field": "selector", "reason": error.to_string()})),
            })?,
        ),
        _ => None,
    };
    let selected = nested_selector
        .map(|selector| {
            let describe = args.get("selector").cloned().unwrap_or_else(|| json!({}));
            (selector, describe)
        })
        .or(args_selector(args)?);
    let result = if let Some((selector, describe)) = selected {
        let tree = session.ensure_bound_tree()?;
        let target = resolve_input_node_in(&tree, &selector, &describe)?;
        session.set_settle_mode(settle);
        session.begin_input();
        let (x, y) = target.tap_point();
        session.long_press(x, y, duration_ms)?;
        let target = acos_protocol::ui::tap_target_json(Some(&describe), Some(&target), Some(&tree), x, y);
        input_result(session, "long_press", target, diff)
    } else {
        let (Some(x), Some(y)) = (
            args.get("x").and_then(Value::as_i64),
            args.get("y").and_then(Value::as_i64),
        ) else {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "acos_action long_press needs a selector (`id`, `text`, `content_desc`) or both `x` and `y`".to_string(),
            });
        };
        let tree = session.bound_tree();
        session.set_settle_mode(settle);
        session.begin_input();
        session.long_press(x as i32, y as i32, duration_ms)?;
        let target = acos_protocol::ui::tap_target_json(None, None, tree.as_ref(), x as i32, y as i32);
        input_result(session, "long_press", target, diff)
    };
    check_expect_change(args, session, &result)?;
    Ok(result)
}

/// REL3S: `acos_swipe` / CLI `acos swipe` / `acos scroll` on the ART engine.
///
/// One swipe is a real interpolated `MotionEvent` stream on the live input
/// channel (see `acos-services::input_dispatch::InputDispatch::inject_swipe`),
/// delivered through the same path a tap uses and settled with the same rules;
/// the reply carries REL3E's `handled` contract and FB3's `changes`.
///
/// `until` turns it into a bounded `scroll_until` search: swipe, take a fresh
/// **settled** traversal, look for the selector, repeat. "Found" is only ever
/// reported from such a traversal, and a miss is a structured `ELEMENT_NOT_FOUND`
/// naming the attempts and the last tree's texts.
fn swipe(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let settle = requested_settle_or(args, session.default_verb_settle())?;
    let diff = diff_mode(args)?;
    session.set_diff_requested(diff.requests_diff());
    reject_expect_change_without_pixel_evidence(args)?;
    reject_expect_change_for_settle(args, settle)?;
    let (from, to, duration_ms) = swipe_points(session, args)?;
    let fling = fling_requested(args);
    let result = if let Some(until) = args.get("until").filter(|value| !value.is_null()) {
        if settle == "fast" {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!(
                    "`until` needs a settled observation (`strict` or `content`) so a found node \
                     is backed by a settled observation; `settle: {settle}` cannot prove that"
                ),
            });
        }
        let (selector, describe) = selector_of(until)?.ok_or_else(|| BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "`until` needs a selector (`id`, `content_desc` or `text`)".to_string(),
        })?;
        let max_attempts = args
            .get("max_attempts")
            .and_then(Value::as_u64)
            .unwrap_or(if fling { 10 } else { 6 })
            .clamp(1, 50) as usize;
        session.set_settle_mode(settle);
        session.begin_input();
        let report = session.scroll_until(&selector, from, to, duration_ms, fling, max_attempts)?;
        let mut result = input_result(session, "swipe", Value::Null, diff);
        result["until"] = json!({
            "selector": describe,
            "found": true,
            "attempts": report.attempts,
            "frame_seq": report.frame_seq,
            "settle": settle,
        });
        result
    } else {
        session.set_settle_mode(settle);
        session.begin_input();
        session.swipe(from, to, duration_ms, fling)?;
        input_result(session, "swipe", Value::Null, diff)
    };
    check_expect_change(args, session, &result)?;
    Ok(result)
}

/// Resolve a swipe's two points: explicit `from`/`to`, else a `direction`
/// (+ optional `distance` in pixels) over the session's display.
fn swipe_points(
    session: &ArtSession,
    args: &Value,
) -> Result<((f32, f32), (f32, f32), u64), BackendError> {
    let point = |value: Option<&Value>| -> Option<(f32, f32)> {
        let value = value?;
        let x = value.get("x").and_then(Value::as_f64)?;
        let y = value.get("y").and_then(Value::as_f64)?;
        Some((x as f32, y as f32))
    };
    let duration_ms = args
        .get("duration_ms")
        .and_then(Value::as_u64)
        .unwrap_or(if fling_requested(args) { 120 } else { 400 })
        .clamp(1, 30_000);
    if let (Some(from), Some(to)) = (point(args.get("from")), point(args.get("to"))) {
        return Ok((from, to, duration_ms));
    }
    let (width, height) = session.display_size();
    let direction = args
        .get("direction")
        .and_then(Value::as_str)
        .unwrap_or("up")
        .to_ascii_lowercase();
    let direction = match direction.as_str() {
        // Finger up = the content scrolls up = later rows come into view.
        "up" => acos_protocol::scenario::SwipeDirection::Up,
        "down" => acos_protocol::scenario::SwipeDirection::Down,
        "left" => acos_protocol::scenario::SwipeDirection::Left,
        "right" => acos_protocol::scenario::SwipeDirection::Right,
        other => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!(
                    "unknown swipe direction {other:?}; use up, down, left or right, or explicit \
                     `from`/`to` points"
                ),
            })
        }
    };
    let distance = args
        .get("distance")
        .and_then(Value::as_f64)
        .map(|distance| distance.abs() as u32);
    // One source for the direction semantics: the scenario `SwipeStep` resolves
    // its points with the same `endpoints` rule (centre, 60 % of the axis by
    // default).
    let (from, to) = direction.endpoints(distance, width, height);
    Ok((from, to, duration_ms))
}

fn fling_requested(args: &Value) -> bool {
    args.get("fling").and_then(Value::as_bool).unwrap_or(false)
}

/// The selector an input/assert argument names, with the JSON that describes it.
///
/// Precedence is `id` > `content_desc` > `text` (an id is the narrowest thing an
/// agent can name, a content description the platform's other *explicit* field,
/// and `text` the accessible-name convenience). `index`, when given, is ANDed
/// with whichever field was used, so `{"text": "Continue", "index": 1}` is the
/// escape hatch for a legitimately repeated label.
fn args_selector(args: &Value) -> Result<Option<(Selector, Value)>, BackendError> {
    selector_of(args)
}

/// Build a selector from an object's `id` / `content_desc` / `text` (+`index`)
/// with the JSON that describes it. Shared by an input's own selector and a
/// `until` search target, so both resolve the same way.
fn selector_of(args: &Value) -> Result<Option<(Selector, Value)>, BackendError> {
    let index = match args.get("index") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => match number.as_u64() {
            Some(value) => Some(value as usize),
            None => {
                return Err(BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    detail: format!(
                        "`index` must be a non-negative integer (got {number})"
                    ),
                })
            }
        },
        Some(other) => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!(
                    "`index` must be a non-negative integer (got {other})"
                ),
            })
        }
    };
    let bounds = match args.get("bounds") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.parse::<acos_protocol::ui::Bounds>().map_err(
            |error| BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!("`bounds` {error}"),
            },
        )?),
        Some(other) => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!(
                    "`bounds` must be the string `[left,top][right,bottom]` (got {other})"
                ),
            })
        }
    };
    let mut selector = if let Some(id) = args.get("id").and_then(Value::as_str) {
        Selector::by_id(id)
    } else if let Some(desc) = args.get("content_desc").and_then(Value::as_str) {
        Selector {
            content_desc: Some(acos_protocol::ui::TextMatch::exact(desc)),
            ..Selector::default()
        }
    } else if let Some(text) = args.get("text").and_then(Value::as_str) {
        Selector::by_text(text)
    } else if bounds.is_some() {
        Selector::default()
    } else {
        return Ok(None);
    };
    selector.index = index;
    selector.bounds = bounds;
    let mut describe = json!({});
    let map = describe.as_object_mut().expect("object");
    if let Some(id) = selector.id.clone() {
        map.insert("id".into(), json!(id));
    }
    if let Some(text) = selector.text.as_ref().and_then(|t| t.exact.clone()) {
        map.insert("text".into(), json!(text));
    }
    if let Some(desc) = selector.content_desc.as_ref().and_then(|t| t.exact.clone()) {
        map.insert("content_desc".into(), json!(desc));
    }
    if let Some(bounds) = selector.bounds {
        map.insert("bounds".into(), json!(bounds.to_string()));
    }
    if let Some(index) = index {
        map.insert("index".into(), json!(index));
    }
    Ok(Some((selector, describe)))
}

/// Resolve a selector to exactly one node the user can see.
///
/// One match is the answer. Several are **refused** with `AMBIGUOUS_SELECTOR` and
/// the full candidate list, because a silent first match is how an agent taps
/// the wrong control (two React Native tabs can share a label); the caller can
/// then name one with `id`/`content_desc`/`bounds` or `index`. No match keeps the
/// established ladder: a node that exists but is not visible is
/// `ELEMENT_OFFSCREEN` (with its bounds), a complete tree with nothing is
/// `ELEMENT_NOT_FOUND`, a truncated tree is `TREE_TRUNCATED`.
fn resolve_input_node_in(
    tree: &UiTree,
    selector: &Selector,
    describe: &Value,
) -> Result<UiNode, BackendError> {
    let candidates = tree.find_input_candidates(selector);
    match candidates.len() {
        1 => return Ok(candidates[0].clone()),
        0 => {}
        _ => return Err(ambiguous_selector(describe, &candidates)),
    }
    if let Some(offscreen) = tree.find_invisible(selector) {
        return Err(BackendError::Failed {
            code: ErrorCode::ElementOffscreen,
            detail: format!(
                "{describe} matches only a node that is not visible to the user (text {:?}, bounds {}, visible_bounds {}); scroll it into view first",
                offscreen.text,
                offscreen.bounds,
                offscreen
                    .visible_bounds
                    .map_or_else(|| "<none>".to_string(), |b| b.to_string())
            ),
        });
    }
    Err(BackendError::Failed {
        code: if tree.truncated {
            ErrorCode::TreeTruncated
        } else {
            ErrorCode::ElementNotFound
        },
        detail: format!(
            "no node matching {describe} in the live ART tree{}",
            if tree.truncated {
                " (the tree was truncated: absence is not proven)"
            } else {
                ""
            }
        ),
    })
}

/// The structured refuse for a selector that names more than one visible node.
///
/// `BackendError::Protocol` keeps the shape: `error.details.candidates` is the
/// machine-readable list (`id`, `resource_id`, `text`, `content_desc`, `class`,
/// `bounds`), so an agent can pick one without re-observing and without ever
/// having to parse a message.
fn ambiguous_selector(describe: &Value, candidates: &[&UiNode]) -> BackendError {
    let listed: Vec<Value> = candidates
        .iter()
        .map(|node| {
            json!({
                "id": node.id,
                "resource_id": node.resource_id,
                "text": node.text,
                "content_desc": node.content_desc,
                "class": node.class,
                "bounds": node.bounds.to_string(),
                "visible": node.visible,
                "clickable": node.clickable,
            })
        })
        .collect();
    BackendError::Protocol {
        code: ErrorCode::AmbiguousSelector,
        detail: format!(
            "{describe} matches {} nodes the user can see; nothing was tapped or asserted. \
             Name one with `id`, `content_desc`, `bounds`, or `index` (candidates: {})",
            candidates.len(),
            listed
                .iter()
                .map(|c| format!(
                    "{} text={:?} content_desc={:?} {}",
                    c["id"], c["text"], c["content_desc"], c["bounds"]
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        hint: Some(
            "A silent first match is how an agent acts on the wrong control. Pass `id`, \
             `content_desc` or `index`, or narrow with `content_desc`; the candidates are in \
             `error.details.candidates`."
                .to_string(),
        ),
        details: Some(json!({
            "selector": describe,
            "count": candidates.len(),
            "candidates": listed,
        })),
    }
}

/// The reply's echo decision for `acos_text`: the node the input went to (as the
/// tree shows it) and, when the typed characters must be withheld, why.
struct EchoDecision<'a> {
    node: Option<&'a UiNode>,
    /// `None` = the typed text may be echoed. `Some(reason)` = it is masked.
    mask_reason: Option<&'static str>,
}

/// Mask unless the typed text is known to land in a non-password field:
/// - `mask: true` always masks (the caller knows it is a secret);
/// - a focused `password` node masks;
/// - no focused node at all (target unknown) masks, never a guess.
/// Only a focused, non-password node is echoed.
fn echo_decision(tree: &UiTree, forced: bool) -> EchoDecision<'_> {
    let node = acos_protocol::ui::focused_input_node(tree);
    let mask_reason = if forced {
        Some("requested with mask: true")
    } else {
        match node {
            Some(focused) if focused.password => Some(
                "password field (the platform flags the node and still reports its text; ACOS never echoes typed characters)",
            ),
            Some(_) => None,
            None => Some(
                "target unknown: the tree names no focused field, so the typed text is withheld",
            ),
        }
    };
    EchoDecision { node, mask_reason }
}

/// The node as the reply describes it: identity, its accessible name, its
/// geometry and the input flags an agent has to reason about.
///
/// A password node's own text is withheld too: it is the secret the field holds,
/// not the agent's typing.
fn node_summary(node: &UiNode, withhold_text: bool) -> Value {
    acos_protocol::ui::node_input_json(node, withhold_text)
}

/// `mask: true` on `acos_text`: the caller knows the field is a secret even when
/// the tree reports no focus (some React Native trees do not expose it).
fn mask_requested(args: &Value) -> Result<bool, BackendError> {
    match args.get("mask") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!("`mask` must be a boolean (got {other})"),
        }),
    }
}

/// The reply's `target` for `acos_text`. The typed text is echoed only when the
/// decision allows it; otherwise the count is honest and the characters are not.
/// `node` is the field the input went to, or null when the target is unknown.
fn input_target(text: &str, decision: &EchoDecision<'_>) -> Value {
    match decision.mask_reason {
        Some(reason) => json!({
            "text": "*",
            "text_masked": true,
            "chars": text.chars().count(),
            "reason": reason,
            "node": decision.node.map(|node| node_summary(node, true)),
        }),
        None => json!({
            "text": text,
            "node": decision.node.map(|node| node_summary(node, false)),
        }),
    }
}

fn clear_requested(args: &Value) -> Result<bool, BackendError> {
    match args.get("clear") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(BackendError::Protocol {
            code: ErrorCode::InvalidArgument,
            detail: format!("invalid argument `clear`: must be a boolean (got {other})"),
            hint: None,
            details: Some(json!({"field": "clear", "reason": "must be a boolean"})),
        }),
    }
}

fn secret_file_input(args: &Value) -> bool {
    args.get("from_file").is_some_and(|value| !value.is_null())
        || args
            .get("action")
            .and_then(Value::as_object)
            .and_then(|action| action.get("from_file"))
            .is_some_and(|value| !value.is_null())
}

fn type_text(
    session: &mut ArtSession,
    args: &Value,
    allowed_roots: &[PathBuf],
) -> Result<Value, BackendError> {
    let settle = requested_settle_or(args, session.default_verb_settle())?;
    let diff = diff_mode(args)?;
    session.set_diff_requested(diff.requests_diff());
    reject_expect_change_for_settle(args, settle)?;
    let clear = clear_requested(args)?;
    let secret = secret_file_input(args);
    let text = if let Some(raw) = args.get("from_file").filter(|value| !value.is_null()) {
        if clear {
            return Err(BackendError::Protocol {
                code: ErrorCode::InvalidArgument,
                detail: "invalid argument `from_file`: cannot be combined with `clear`".to_string(),
                hint: None,
                details: Some(json!({"field": "from_file", "reason": "cannot be combined with clear"})),
            });
        }
        if args.get("text").is_some() {
            return Err(BackendError::Protocol {
                code: ErrorCode::InvalidArgument,
                detail: "invalid argument `from_file`: cannot be combined with `text`".to_string(),
                hint: None,
                details: Some(json!({"field": "from_file", "reason": "cannot be combined with text"})),
            });
        }
        let Some(raw) = raw.as_str() else {
            return Err(BackendError::Protocol {
                code: ErrorCode::InvalidArgument,
                detail: "invalid argument `from_file`: must be a string".to_string(),
                hint: None,
                details: Some(json!({"field": "from_file", "reason": "must be a string"})),
            });
        };
        let contents = acos_mcp::safety::read_text_file(raw, allowed_roots).map_err(|reason| {
            let code = if reason.contains("outside the allowed roots") {
                ErrorCode::UnsafePath
            } else {
                ErrorCode::InvalidArgument
            };
            BackendError::Protocol {
                code,
                detail: format!("invalid argument `from_file`: {reason}"),
                hint: None,
                details: Some(json!({"field": "from_file", "reason": reason})),
            }
        })?;
        if contents.is_empty() {
            return Err(BackendError::Protocol {
                code: ErrorCode::InvalidArgument,
                detail: "invalid argument `from_file`: the file is empty".to_string(),
                hint: None,
                details: Some(json!({"field": "from_file", "reason": "must not be empty"})),
            });
        }
        Some(contents)
    } else {
        match args.get("text") {
            None | Some(Value::Null) if clear => None,
            Some(Value::String(value)) if value.is_empty() && clear => None,
            Some(Value::String(value)) if value.is_empty() => {
                return Err(BackendError::Protocol {
                    code: ErrorCode::InvalidArgument,
                    detail: "invalid argument `text`: must not be empty".to_string(),
                    hint: Some("Pass at least one character to type; an empty text action is a caller error.".to_string()),
                    details: Some(json!({"field": "text", "reason": "must not be empty"})),
                })
            }
            Some(Value::String(value)) => Some(value.clone()),
            Some(_) => {
                return Err(BackendError::Protocol {
                    code: ErrorCode::InvalidArgument,
                    detail: "invalid argument `text`: must be a string".to_string(),
                    hint: None,
                    details: Some(json!({"field": "text", "reason": "must be a string"})),
                })
            }
            None => {
                return Err(BackendError::Protocol {
                    code: ErrorCode::InvalidArgument,
                    detail: "invalid argument `text`: acos_text needs `text`, `from_file`, or `clear: true`".to_string(),
                    hint: None,
                    details: Some(json!({"field": "text", "reason": "must be a string"})),
                })
            }
        }
    };
    let tree = session.ensure_bound_tree()?;
    let forced_mask = mask_requested(args)? || secret;
    let decision = echo_decision(&tree, forced_mask);
    session.set_settle_mode(settle);
    session.begin_input();
    if clear {
        session.clear_text()?;
    }
    if let Some(text) = text.as_deref() {
        if forced_mask {
            session.type_text_masked(text)?;
        } else {
            session.type_text(text)?;
        }
    }
    let target = if secret {
        let chars = text.as_deref().map_or(0, |text| text.chars().count());
        json!({
            "masked": true,
            "text_masked": true,
            "chars": chars,
            "reason": "typed from `from_file`: the text is never echoed",
        })
    } else {
        input_target(text.as_deref().unwrap_or(""), &decision)
    };
    let mut result = input_result(session, "text", target, diff);
    if secret {
        if let Some(object) = result.as_object_mut() {
            object.remove("changes");
        }
    }
    let post_tree = session.bound_tree();
    let focused_after = post_tree
        .as_ref()
        .and_then(acos_protocol::ui::focused_input_node);
    if let Some(delivery) = session.last_input_delivery() {
        if acos_verify::backend::unhandled_without_focus(&delivery, focused_after) {
            return Err(acos_verify::backend::unhandled_without_focus_error(
                "text",
                &delivery,
                focused_after,
            ));
        }
    }
    check_expect_change(args, session, &result)?;
    Ok(result)
}

fn key(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let settle = requested_settle_or(args, session.default_verb_settle())?;
    let diff = diff_mode(args)?;
    session.set_diff_requested(diff.requests_diff());
    reject_expect_change_for_settle(args, settle)?;
    let code = args.get("code").cloned().unwrap_or(Value::Null);
    let value = if let Some(name) = code.as_str() {
        if let Ok(numeric) = name.trim().parse::<i32>() {
            session.set_settle_mode(settle);
            session.begin_input();
            session.key_code_i32(numeric)?;
            json!({"code": numeric})
        } else {
            let name = name.to_ascii_lowercase();
            session.set_settle_mode(settle);
            session.begin_input();
            session.key(&name)?;
            json!({"key": name})
        }
    } else if let Some(code) = code.as_i64() {
        session.set_settle_mode(settle);
        session.begin_input();
        session.key_code_i32(code as i32)?;
        json!({"code": code})
    } else {
        return Err(BackendError::unsupported(
            "input.key",
            "acos_key needs `code` as an integer keycode or a symbolic key name \
             (enter, back, tab, ...)",
        ));
    };
    let result = input_result(session, "key", value, diff);
    check_expect_change(args, session, &result)?;
    Ok(result)
}

fn action(
    session: &mut ArtSession,
    args: &Value,
    allowed_roots: &[PathBuf],
) -> Result<Value, BackendError> {
    let mut action = args.get("action").cloned().unwrap_or(Value::Null);
    // A top-level `settle` applies to the inner input verb as well.
    if let (Some(settle), Some(object)) = (args.get("settle"), action.as_object_mut()) {
        object.entry("settle").or_insert_with(|| settle.clone());
    }
    // FB3: so does a top-level `diff`.
    if let (Some(diff), Some(object)) = (args.get("diff"), action.as_object_mut()) {
        object.entry("diff").or_insert_with(|| diff.clone());
    }
    // SE1: so does a top-level `expect_change`.
    if let (Some(flag), Some(object)) = (args.get("expect_change"), action.as_object_mut()) {
        object
            .entry("expect_change")
            .or_insert_with(|| flag.clone());
    }
    let kind = action.get("kind").and_then(Value::as_str).unwrap_or("tap");
    match kind {
        "tap" => tap(session, &action),
        "key" => key(session, &action),
        "type" | "text" => {
            if action.get("selector").is_some_and(|value| !value.is_null()) {
                return Err(BackendError::Protocol {
                    code: ErrorCode::InvalidArgument,
                    detail: "invalid argument `action.selector`: acos_action type does not tap a selector; tap the field first with acos_tap or acos_action tap, then type".to_string(),
                    hint: Some("Tap the field to focus it first, then send type without `selector`.".to_string()),
                    details: Some(json!({
                        "field": "action.selector",
                        "reason": "not supported on acos_action type; tap the field first",
                    })),
                });
            }
            type_text(session, &action, allowed_roots)
        }
        // REL3S: the generic multi-action path reaches the same real gesture.
        "long_press" => long_press(session, &action),
        "swipe" | "scroll" => swipe(session, &action),
        other => Err(BackendError::unsupported(
            format!("input.{other}"),
            "acos_action supports tap, long_press, key, type, text, swipe and scroll on the ART engine",
        )),
    }
}

/// SE2b: does `acos_assert` have to re-prove the content window first?
///
/// A content-settled bound frame is only evidence while it is the frame being
/// asserted. `bound_settle` records the *last* tree reply's rule, so in content
/// mode an assert must take a new content settle (fresh, distinct traversals)
/// instead of reading the cached tree. Strict/fast-bound sessions keep their
/// existing single-traversal behaviour.
fn assert_needs_fresh_content_settle(bound_settle: Option<&Value>) -> bool {
    bound_settle
        .and_then(|settle| settle.get("mode"))
        .and_then(Value::as_str)
        == Some("content")
}

/// The server-side assertion over the live tree.
///
/// One round trip instead of "observe_tree then compare in the client". It is
/// a pass only when the node is found **and** its text matches; anything else is
/// a structured failure (never a quiet `ok: true`).
fn assert(session: &mut ArtSession, args: &Value, trust: Trust) -> Result<Value, BackendError> {
    // P1: an assertion is strict by construction. A caller may pass
    // `settle:"strict"` (redundant); `settle:"fast"` is rejected rather than
    // silently ignored, because fast frames may be mid-animation.
    match args.get("settle").and_then(Value::as_str) {
        None | Some("strict") => {}
        Some("fast") => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "acos_assert always uses strict settle: fast frames may be                          mid-animation and can never justify an assertion"
                    .to_string(),
            })
        }
        Some(other) => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!(
                    "settle must be \"fast\" or \"strict\" (got {other:?}); assertions only accept strict"
                ),
            })
        }
    }
    if trust == Trust::Untrusted {
        return Err(BackendError::Failed {
            code: ErrorCode::InsufficientHostEvidence,
            detail: "acos_assert cannot pass on an untrusted run (guest-asserted tree)".to_string(),
        });
    }
    let mode = args.get("mode").and_then(Value::as_str).unwrap_or("exact");
    let expect = args
        .get("expect")
        .or_else(|| args.get("text"))
        .and_then(Value::as_str)
        .map(str::to_string);
    // SE2/SE2b: after a `settle: content` step the ONLY honest evidence is a
    // **new** content settle. The bound settle record is session-sticky (it
    // describes the last tree reply), so serving the cached tree here let an
    // `acos_assert` pass on a screen that had moved since: the assert must
    // re-prove the content window on fresh traversals, and never read the cache.
    let tree = if assert_needs_fresh_content_settle(session.bound_settle()) {
        session.content_settle()?;
        session.ensure_bound_tree()?
    } else {
        session.tree()?
    };
    // P12b: a settle timeout is an observation, not evidence. Assertions stay
    // strict: the tree may be mid-animation, so it can never justify a pass.
    if let Some(settle) = session.last_tree_settle() {
        if settle.get("settled").and_then(Value::as_bool) == Some(false) {
            return Err(BackendError::Failed {
                code: ErrorCode::Timeout,
                detail: format!(
                    "acos_assert uses strict settle and the strict observation timed out \
                     (bound:{}, reason:{}); a timeout is never a pass. Use acos_observe_tree \
                     with settle:\"fast\" or settle_timeout_ms to inspect the screen instead.",
                    settle
                        .get("bound")
                        .and_then(Value::as_str)
                        .unwrap_or("timeout"),
                    settle
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown"),
                ),
            });
        }
    }
    let (selector, describe) = args_selector(args)?.ok_or_else(|| BackendError::Failed {
        code: ErrorCode::InvalidArgument,
        detail: "acos_assert needs `id`, `content_desc`, or `text` to select the node".to_string(),
    })?;
    let node = resolve_assert_node(&tree, &selector, &describe)?;
    let actual = node.text.clone();
    let matched = match (mode, expect.as_deref()) {
        ("contains", Some(expect)) => actual.contains(expect),
        ("regex", Some(expect)) => match regex_lite_matches(expect, &actual) {
            Ok(matched) => matched,
            Err(detail) => {
                return Err(BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    detail,
                })
            }
        },
        ("exact" | _, Some(expect)) => actual.trim() == expect,
        (_, None) => true,
    };
    if !matched {
        return Err(BackendError::Failed {
            code: ErrorCode::AssertionFailed,
            detail: format!(
                "assert {} ({}): text {:?} does not match expected {:?}",
                describe,
                mode,
                actual,
                expect.unwrap_or_default()
            ),
        });
    }
    Ok(json!({
        "assert": true,
        "mode": mode,
        "selector": describe,
        "text": actual,
        "expect": expect,
        "resource_id": node.resource_id,
        "bounds": node.bounds.to_string(),
        "tree_truncated": tree.truncated,
    }))
}

/// A tiny, dependency-free exact/contains fallback. `regex` is delegated to
/// `acos_protocol`'s selector engine by matching a synthetic tree; a missing
/// regex crate link here is not worth a new dependency.
fn regex_lite_matches(pattern: &str, text: &str) -> Result<bool, String> {
    let tree = UiTree::new(
        acos_protocol::FrameMeta::new(0, String::new(), "", 0, 0, 0, "", true),
        "",
        vec![UiNode::new("n", "", Bounds::new(0, 0, 0, 0)).with_text(text)],
    );
    let selector = Selector {
        text: Some(acos_protocol::ui::TextMatch {
            regex: Some(pattern.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    Ok(tree.find_one(&selector).is_some())
}

/// The **default** log view: `min_priority` `W` plus the app's own package.
///
/// Why: an agent that calls `acos_logs` to learn what the app said got ~235
/// lines of SoLoader/ViewManagerPropertyUpdater noise before the first
/// app-specific record, and paid for all of it in context. The default now
/// keeps records at warning or above **and** anything whose tag or message
/// names the launched package — a two-line view of the same run.
///
/// Nothing is lost: the guest buffer is untouched (and `logs/logcat.txt` in a
/// verify run is still the full log), `"all": true` or `min_priority: "V"`
/// returns every record, and an explicit `tag` narrows further.
/// MPROC1: `acos_service_ctl {module, op, args}` — one session service control
/// op on a **core** session service (not an ADR-0029 module). `intents` is the
/// capture target: `op:"last"`/`"list"` read what the app
/// shared/picked, `op:"result"` scripts the answer a picker returns (and the
/// session delivers it as the framework's own `ActivityResultItem`), `op:"clear"`
/// empties the record. Every capture says `handled_by:"captured"`.
fn core_service_ctl(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let module =
        args.get("module")
            .and_then(Value::as_str)
            .ok_or_else(|| BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "acos_service_ctl needs a string `module` (a session service name)".into(),
            })?;
    let op = args
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "acos_service_ctl needs a string `op`".into(),
        })?;
    let inner = args.get("args").cloned().unwrap_or(Value::Null);
    session.ctl(module, op, inner)
}

/// METRO4/METRO6: the React Native block of an `acos_logs` reply, collected
/// under the session lock and symbolicated after it is released.
struct PendingRn {
    state: acos_protocol::rn::RnDevState,
    symbolicator: acos_verify::symbolicate::Symbolicator,
    /// The log `seq` of the error's first line: which occurrence it is.
    occurrence: Option<u64>,
}

/// How long a failed live symbolication is answered from the memo before Metro
/// is asked again.
const RN_LOGS_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

/// Total time budget for live `acos_logs` symbolication, including waiting for
/// the shared memo lock.
const RN_LOGS_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

/// Per-read/write bound on the relay status query made for `acos_logs`.
const RN_RELAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// `memo`'s lock, or `None` when it is still held at `deadline`.
fn lock_until<T>(
    memo: &Mutex<T>,
    deadline: std::time::Instant,
) -> Option<std::sync::MutexGuard<'_, T>> {
    loop {
        match memo.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return None;
                }
                std::thread::sleep(left.min(std::time::Duration::from_millis(5)));
            }
        }
    }
}

/// Parse a `localhost:<port>` or `127.0.0.1:<port>` setting into its port.
fn loopback_host_port(value: &str) -> Option<u16> {
    let (host, port) = value.trim().rsplit_once(':')?;
    matches!(host, "localhost" | "127.0.0.1")
        .then(|| port.parse().ok())
        .flatten()
}

impl PendingRn {
    /// The block for `records`; `None` for an app that is not React Native.
    ///
    /// Only an app that logged on a React Native tag has one; symbolication runs
    /// only for an error that needs it, and only against a Metro port that the
    /// session authorized (`configured`: `debug_http_host`, `opened`: relay
    /// `hostport` opt-ins) and that the selected error's own frames match.
    /// A live session cannot know which bundle revision is being served (the
    /// project is edited outside it), so no source map is cached on disk: the
    /// answer is remembered per error occurrence instead.
    fn from_records(
        records: &[acos_verify::backend::LogRecord],
        configured: Option<u16>,
        opened: &[u16],
    ) -> Option<Self> {
        let parsed = acos_verify::rn_errors::parse_logs_located(records);
        if parsed.state.is_empty() {
            return None;
        }
        let mut symbolicator = acos_verify::symbolicate::Symbolicator::new(None, None);
        symbolicator.timeout = std::time::Duration::from_secs(2);
        symbolicator.budget = Some(RN_LOGS_BUDGET);
        if let Some(error) = parsed.state.js_error.as_ref() {
            if error.frames.iter().any(|f| f.line.is_some()) && !error.symbolicated {
                match acos_verify::rn_errors::authorized_metro_port(error, configured, opened) {
                    Ok(port) => symbolicator.port = Some(port),
                    Err(reason) => symbolicator.no_port_reason = Some(reason),
                }
            }
        }
        Some(Self {
            occurrence: parsed.js_error_at.map(|at| records[at].seq),
            state: parsed.state,
            symbolicator,
        })
    }

    fn from_session(
        session: &ArtSession,
        records: &[acos_verify::backend::LogRecord],
    ) -> Option<Self> {
        let parsed = acos_verify::rn_errors::parse_logs_located(records);
        if parsed.state.is_empty() {
            return None;
        }
        let needs_port = parsed
            .state
            .js_error
            .as_ref()
            .is_some_and(|e| e.frames.iter().any(|f| f.line.is_some()) && !e.symbolicated);
        let (configured, opened) = if needs_port {
            let configured = session
                .rn_debug_http_host()
                .map(str::to_string)
                .or_else(|| std::env::var(acos_art::rn_prefs::DEBUG_HTTP_HOST_ENV).ok())
                .as_deref()
                .and_then(loopback_host_port);
            let has_network = session
                .modules()
                .iter()
                .any(|m| m.get("id").and_then(Value::as_str) == Some("network"))
                || acos_netd::enabled();
            let opened = if has_network {
                let relay_session = format!("acos-{}", session.session_id());
                // The session lock is held here: a stalled relay must not hold
                // it. No answer means no opened port, never a guessed one.
                acos_netd::client::Client::connect_raw()
                    .and_then(|c| c.with_io_timeout(RN_RELAY_TIMEOUT))
                    .and_then(|mut c| c.status())
                    .ok()
                    .and_then(|st| {
                        st.sessions
                            .into_iter()
                            .find(|s| s.name == relay_session)
                            .map(|s| s.host_ports)
                    })
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            (configured, opened)
        } else {
            (None, Vec::new())
        };
        Self::from_records(records, configured, &opened)
    }

    /// Symbolicate (or recall) the error and put the block into `reply["rn"]`,
    /// within [`RN_LOGS_BUDGET`].
    fn finish(self, memo: &Mutex<acos_verify::symbolicate::SymbolicationMemo>, reply: &mut Value) {
        self.finish_within(RN_LOGS_BUDGET, memo, reply);
    }

    /// [`PendingRn::finish`] under one deadline that covers both waits for the
    /// shared memo and the Metro requests.
    fn finish_within(
        mut self,
        budget: std::time::Duration,
        memo: &Mutex<acos_verify::symbolicate::SymbolicationMemo>,
        reply: &mut Value,
    ) {
        if let Some(error) = self.state.js_error.as_mut() {
            // Start the budget before locking `memo`, and release `memo`
            // during Metro I/O so another poll's memo hit never stalls behind
            // an unrelated slow Metro.
            let deadline = std::time::Instant::now() + budget;
            let recalled = lock_until(memo, deadline).map(|mut memo| {
                memo.recall(&self.symbolicator, self.occurrence, error, RN_LOGS_RETRY)
            });
            match recalled {
                Some(true) => {}
                None => {
                    if !error.symbolicated {
                        error.symbolication_reason = Some(
                            "the symbolication memo stayed busy past the time budget".to_string(),
                        );
                    }
                }
                Some(false) => {
                    let asked = error.clone();
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    self.symbolicator.budget = Some(left);
                    self.symbolicator.symbolicate(error);
                    // Only a real attempt is remembered. Metro may have used the
                    // whole budget: then the memo is taken only if it is free.
                    if !left.is_zero() {
                        if let Some(mut memo) = lock_until(memo, deadline) {
                            memo.remember(&self.symbolicator, self.occurrence, asked, error);
                        }
                    }
                }
            }
        }
        if let Some(object) = reply.as_object_mut() {
            object.insert(
                "rn".to_string(),
                serde_json::to_value(&self.state).unwrap_or(Value::Null),
            );
        }
    }
}

fn log_filter_args(args: &Value) -> Result<(bool, Option<i32>, Option<String>), BackendError> {
    let all = args.get("all").and_then(Value::as_bool).unwrap_or(false);
    let requested = args.get("min_priority");
    let explicit_priority = match requested {
        None | Some(Value::Null) => None,
        Some(value) => {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => number.to_string(),
                other => other.to_string(),
            };
            match acos_runtime::session::parse_log_priority(&text) {
                Some(priority) => Some(priority),
                None => {
                    return Err(BackendError::Error {
                        code: ErrorCode::InvalidArgument,
                        detail: format!(
                            "min_priority `{text}` is not a logcat priority; use V/D/I/W/E/F or 2..7"
                        ),
                    })
                }
            }
        }
    };
    let tag = args
        .get("tag")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase);
    Ok((all, explicit_priority, tag))
}

fn logs(
    session: &mut ArtSession,
    artifacts: &Path,
    args: &Value,
) -> Result<(Value, Option<PendingRn>), BackendError> {
    let (all, explicit_priority, tag) = log_filter_args(args)?;
    let records = session.logs_since(0)?;
    // METRO4/METRO6: the React Native redbox as data, read from the whole
    // buffer (not the filtered view).
    let rn = PendingRn::from_session(session, &records);
    let crash = session.last_crash();
    // The default view is small, but the guest's full buffer is still evidence:
    // write it before filtering so `log_path` always names the whole run.
    // Single writer for `logs/logcat.txt`: a live logd mirror (flushed by the
    // `logs` round trip above) owns the file; only without one is it written
    // here.
    let logcat_file = artifacts.join(acos_protocol::artifacts::logcat_file_name());
    let written = if session.has_live_logcat_mirror(&logcat_file) {
        Ok(())
    } else {
        acos_verify::artifacts::write_logcat(artifacts, &records)
    };
    let log_path = written.ok().map(|()| {
        std::fs::canonicalize(artifacts.join(acos_protocol::artifacts::logcat_file_name()))
            .unwrap_or_else(|_| artifacts.join(acos_protocol::artifacts::logcat_file_name()))
            .display()
            .to_string()
    });
    let view = build_log_view(
        all,
        explicit_priority,
        tag.as_deref(),
        session.package(),
        false,
        records,
    );
    let total = view.total;
    let matched = view.matched;
    let reply = json!({
        "launched": true,
        "stage_reached": "first_frame",
        "total": total,
        "count": matched,
        "matched": matched,
        "collapsed": 0,
        "filter": view.filter,
        "logs": view.lines,
        "log_path": log_path,
        "crash": crash.map(|crash| json!({
            "exception": crash.exception,
            "message": crash.message,
            "fatal": crash.fatal,
        })),
        "note": logs_empty_note(total, matched),
    });
    Ok((reply, rn))
}

struct LogView {
    lines: Vec<Value>,
    filter: Value,
    total: usize,
    matched: usize,
}

fn build_log_view(
    all: bool,
    explicit_priority: Option<i32>,
    tag: Option<&str>,
    package: &str,
    persisted: bool,
    records: Vec<LogRecord>,
) -> LogView {
    let default_view = !all && explicit_priority.is_none() && tag.is_none();
    let floor = if all {
        2
    } else {
        explicit_priority.unwrap_or(5)
    };
    let package_filter = default_view && !package.is_empty();
    let total = records.len();
    let package = if package_filter {
        Some(package)
    } else {
        None
    };
    let records: Vec<_> = records
        .into_iter()
        .filter(|record| {
            keep_log_record(
                log_level_rank(record.level),
                &record.tag,
                &record.message,
                floor,
                tag,
                package,
            )
        })
        .collect();
    let filtered = total - records.len();
    let min_priority = match floor {
        2 => "V",
        3 => "D",
        4 => "I",
        5 => "W",
        6 => "E",
        _ => "F",
    };
    let lines: Vec<Value> = records
        .iter()
        .map(|record| {
            let priority = match record.level {
                LogLevel::Verbose => "V",
                LogLevel::Debug => "D",
                LogLevel::Info => "I",
                LogLevel::Warn => "W",
                LogLevel::Error => "E",
            };
            json!({
                "seq": record.seq,
                "priority": priority,
                "tag": record.tag,
                "message": record.message,
                "line": format!("{} {:<8} {}", priority, record.tag, record.message),
                "repeat_count": 1,
            })
        })
        .collect();
    let note = if default_view {
        "default view: priority >= W plus records naming the app package; pass \"all\": true (or min_priority \"V\") for the whole buffer"
    } else if persisted {
        "explicit filter applied; the persisted logs/logcat.txt keeps every record"
    } else {
        "explicit filter applied; the guest buffer and logs/logcat.txt keep every record"
    };
    LogView {
        matched: records.len(),
        total,
        lines,
        filter: json!({
            "min_priority": min_priority,
            "package": if package_filter { json!(package) } else { Value::Null },
            "default_view": default_view,
            "dropped": filtered,
            "note": note,
        }),
    }
}

fn logs_empty_note(total: usize, matched: usize) -> String {
    if matched > 0 {
        String::new()
    } else if total == 0 {
        "the guest logd sink is empty; the app reached first_frame, so this is an empty sink, not a missing one".to_string()
    } else {
        format!(
            "0 of {total} buffered log records matched the active filter; pass \"all\": true (or min_priority \"V\") or inspect logs/logcat.txt for the full buffer"
        )
    }
}

fn parse_logcat_line(line: &str) -> Option<LogRecord> {
    let mut rest = line.trim_start();
    let ts_end = rest.find(char::is_whitespace)?;
    let timestamp_ms: u64 = rest[..ts_end].parse().ok()?;
    rest = rest[ts_end..].trim_start();
    let seq_end = rest.find(char::is_whitespace)?;
    let seq: u64 = rest[..seq_end].parse().ok()?;
    rest = rest[seq_end..].trim_start();
    let level_end = rest.find(char::is_whitespace)?;
    let token = &rest[..level_end];
    if token.chars().count() != 1 {
        return None;
    }
    let level = match token {
        "V" => LogLevel::Verbose,
        "D" => LogLevel::Debug,
        "W" => LogLevel::Warn,
        "E" | "F" => LogLevel::Error,
        "I" => LogLevel::Info,
        _ => return None,
    };
    rest = rest[level_end..].trim_start_matches(' ');
    let (tag, message) = rest.split_once(": ").unwrap_or((rest, ""));
    Some(LogRecord {
        seq,
        timestamp_ms,
        level,
        tag: tag.to_string(),
        message: message.to_string(),
    })
}

fn parse_logcat_records(text: &str) -> Vec<LogRecord> {
    let mut records: Vec<LogRecord> = Vec::new();
    for raw in text.lines() {
        if raw.starts_with("--------- ") || raw.starts_with("--- logcat mirror truncated") {
            continue;
        }
        if let Some(record) = parse_logcat_line(raw) {
            records.push(record);
        } else if let Some(last) = records.last_mut() {
            last.message.push('\n');
            last.message.push_str(raw);
        }
    }
    records
}

fn logcat_has_body(text: &str) -> bool {
    text.lines().any(|raw| {
        let trimmed = raw.trim();
        !trimmed.is_empty()
            && !raw.starts_with("--------- ")
            && !raw.starts_with("--- logcat mirror truncated")
    })
}

fn dead_logs_read_error(
    artifacts: &Path,
    logcat_path: &Path,
    reason: &str,
    detail: String,
    crash: &Value,
) -> BackendError {
    BackendError::Protocol {
        code: ErrorCode::ArtifactsInvalid,
        detail,
        hint: Some(format!(
            "The persisted log evidence at {} is unavailable. The session's runtime artifacts are              under {}; check that logs/logcat.txt exists, is a regular file owned by this user,              and is valid logcat text. Never treat missing evidence as an empty log buffer.",
            logcat_path.display(),
            artifacts.display()
        )),
        details: Some(json!({
            "reason": reason,
            "path": logcat_path.display().to_string(),
            "live": false,
            "crash": crash,
        })),
    }
}

fn dead_logs(
    session: &ArtSession,
    artifacts: &Path,
    args: &Value,
) -> Result<Value, BackendError> {
    let (all, explicit_priority, tag) = log_filter_args(args)?;
    let logcat_path = artifacts.join(acos_protocol::artifacts::logcat_file_name());
    let doc = crate::failure::read_session_exit(artifacts);
    let facts = doc
        .as_ref()
        .map(|doc| crate::failure::session_exit_facts_for(doc, artifacts));
    let crash = facts.as_ref().and_then(crate::failure::crash_record);
    let crash_json = crash.clone().unwrap_or(Value::Null);
    if let Err(error) = flush_logcat_from_final(artifacts) {
        return Err(dead_logs_read_error(
            artifacts,
            &logcat_path,
            error.reason,
            error.detail,
            &crash_json,
        ));
    }
    let text = match crate::failure::read_confined_file(&logcat_path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|error| {
            dead_logs_read_error(
                artifacts,
                &logcat_path,
                "logcat_invalid",
                format!(
                    "persisted logcat {} is not valid UTF-8: {error}",
                    logcat_path.display()
                ),
                &crash_json,
            )
        })?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(dead_logs_read_error(
                artifacts,
                &logcat_path,
                "logcat_missing",
                format!(
                    "persisted logcat {} is missing; the guest died before writing log evidence",
                    logcat_path.display()
                ),
                &crash_json,
            ))
        }
        Err(error) => {
            return Err(dead_logs_read_error(
                artifacts,
                &logcat_path,
                "logcat_unreadable",
                format!(
                    "persisted logcat {} cannot be read: {error}",
                    logcat_path.display()
                ),
                &crash_json,
            ))
        }
    };
    let records = parse_logcat_records(&text);
    if records.is_empty() && logcat_has_body(&text) {
        return Err(dead_logs_read_error(
            artifacts,
            &logcat_path,
            "logcat_invalid",
            format!(
                "persisted logcat {} contains no valid logcat records",
                logcat_path.display()
            ),
            &crash_json,
        ));
    }
    let view = build_log_view(
        all,
        explicit_priority,
        tag.as_deref(),
        session.package(),
        true,
        records,
    );
    let total = view.total;
    let matched = view.matched;
    let log_path = Some(
        std::fs::canonicalize(&logcat_path)
            .unwrap_or_else(|_| logcat_path.clone())
            .display()
            .to_string(),
    );
    Ok(json!({
        "launched": true,
        "stage_reached": "first_frame",
        "live": false,
        "total": total,
        "count": matched,
        "matched": matched,
        "collapsed": 0,
        "filter": view.filter,
        "logs": view.lines,
        "log_path": log_path,
        "crash": crash,
        "session_exit": facts,
        "note": logs_empty_note(total, matched),
    }))
}

/// MPROC1: the session's extra APKs as reply data — the caller's spelling of
/// each path, in launch order. An empty list is still `[]` (not absent), so a
/// reply never leaves "which packages are installed?" to a default.
fn extra_apks_json(extra_apks: &[std::path::PathBuf]) -> Value {
    Value::Array(
        extra_apks
            .iter()
            .map(|path| json!(path.display().to_string()))
            .collect(),
    )
}

/// Compact summary of attached modules for per-step replies (`acos_tap`,
/// `acos_observe_tree`, etc.), keeping the full ~20 KB module catalog on
/// `acos_launch`, `acos_services`, and `acos_capabilities`.
fn modules_summary(modules: &[Value]) -> Value {
    let attached: Vec<Value> = modules
        .iter()
        .filter(|row| {
            let state = row.get("state").and_then(Value::as_str);
            let attached_flag = row.get("attached").and_then(Value::as_bool);
            let profile = row.get("profile").and_then(Value::as_str).unwrap_or("off");
            state == Some("attached")
                || attached_flag == Some(true)
                || (state.is_none()
                    && attached_flag.is_none()
                    && profile != "off"
                    && !profile.is_empty())
        })
        .map(|row| {
            json!({
                "id": row.get("id").and_then(Value::as_str).unwrap_or(""),
                "profile": row.get("profile").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect();
    json!({
        "attached": attached,
        "total": modules.len(),
    })
}

/// MPROC7: read the launch-time `idle_kill_seconds` argument.
///
/// Absent and explicit `null` both mean "not provided" (`Ok(None)`); anything
/// else must be an integer in `0..=86400`, where `0` disables the idle kill.
/// `Err` carries the offending value so the caller's error can name it.
fn idle_kill_seconds_arg(args: &Value) -> Result<Option<u64>, Value> {
    match args.get("idle_kill_seconds") {
        None => Ok(None),
        Some(value) if value.is_null() => Ok(None),
        Some(value) => match value.as_u64() {
            Some(seconds) if seconds <= 86_400 => Ok(Some(seconds)),
            _ => Err(value.clone()),
        },
    }
}

/// Parse one `--extra KEY=VALUE` (the CLI spelling).
///
/// Delegates to [`acos_protocol::ExtraValue::parse_key_value`], the one parser
/// `acos-art launch` uses too: two spellings of the same value must not
/// disagree (a `--extra x=true` that arrived as a string on one surface and a
/// boolean on the other would be the WVFAIR silent-drop class again).
pub fn parse_extra_argument(raw: &str) -> Result<(String, acos_protocol::ExtraValue), String> {
    acos_protocol::ExtraValue::parse_key_value(raw)
}

/// LAUNCHEXTRAS: read the launch `Intent` arguments (`intent_action`, `data`,
/// `extras`).
///
/// Returns the Intent and whether the caller named any of the three (a live
/// session cannot replace an Intent it already delivered). An argument of the
/// wrong JSON type is `INVALID_ARGUMENT` naming the field and the type that
/// arrived; a malformed extra is the same error, never a silently dropped key.
fn launch_intent_arg(args: &Value) -> Result<(acos_protocol::LaunchIntent, bool), BackendError> {
    let field = |name: &str| -> Result<Option<&str>, BackendError> {
        match args.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.as_str())),
            Some(other) => Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!("`{name}` must be a string (got {})", json_kind(other)),
            }),
        }
    };
    let action = field("intent_action")?;
    let data = field("data")?;
    let extras = match args.get("extras") {
        None | Some(Value::Null) => std::collections::BTreeMap::new(),
        Some(value) => match serde_json::from_value::<
            std::collections::BTreeMap<String, acos_protocol::ExtraValue>,
        >(value.clone())
        {
            Ok(extras) => extras,
            Err(error) => {
                return Err(BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    detail: format!("`extras` is not a typed extra map: {error}"),
                })
            }
        },
    };
    let requested = action.is_some() || data.is_some() || !extras.is_empty();
    Ok((
        acos_protocol::LaunchIntent {
            action: action.map(str::to_string),
            data: data.map(str::to_string),
            extras,
        },
        requested,
    ))
}

/// The JSON type of an argument, for an error that names what arrived instead of
/// guessing (FB-series: a mistyped argument is never silently accepted).
fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// ZPROD3: copy the zygote fields into a reply (flag-on sessions only). With the
/// flag off the map is `None` and the reply object is untouched; with it on the
/// fields replace the generic `isolation` string, because a reset/status reply
/// must never describe a zygote child as an ordinary fresh process.
fn merge_zygote_fields(result: &mut Value, session: &ArtSession) {
    let Some(fields) = session.zygote_reply_fields() else {
        return;
    };
    let Some(object) = result.as_object_mut() else {
        return;
    };
    for (key, value) in fields {
        object.insert(key, value);
    }
}

/// logcat priority rank for a [`LogLevel`] (`2` = verbose … `6`/`7` = error).
fn log_level_rank(level: LogLevel) -> i32 {
    match level {
        LogLevel::Verbose => 2,
        LogLevel::Debug => 3,
        LogLevel::Info => 4,
        LogLevel::Warn => 5,
        LogLevel::Error => 6,
    }
}

/// One record's fate under the applied filter.
///
/// * an explicit `tag` substring is a hard AND filter (the caller asked for it);
/// * a record at or above `floor` is kept;
/// * otherwise a record is kept only when the default view is on **and** its tag
///   or message names the app's own package (so the app's `I`-level line about
///   itself survives the `W` floor while framework noise does not).
fn keep_log_record(
    rank: i32,
    tag: &str,
    message: &str,
    floor: i32,
    tag_filter: Option<&str>,
    package: Option<&str>,
) -> bool {
    if let Some(filter) = tag_filter {
        if !tag.to_ascii_lowercase().contains(filter) {
            return false;
        }
    }
    if rank >= floor {
        return true;
    }
    package.is_some_and(|package| tag.contains(package) || message.contains(package))
}

fn status_value(session: &ArtSession) -> Value {
    let finished = session.task_finished();
    let mut status = json!({
        "launched": !finished,
        "package": session.package(),
        "activity": session.activity(),
        "guest_pid": session.guest_pid(),
        "apk": session.apk_path().display().to_string(),
        "stage_reached": "first_frame",
        "published_frames": session.frame_info().map(|f| f.0).unwrap_or(0),
        "live": true,
        "mode": "live",
        "animations": session.animations(),
        "theme": session.theme(),
        "insets": session.insets(),
        "extra_apks": extra_apks_json(session.extra_apks()),
        "capabilities": {
            "tree": true, "screenshot": true, "tap": true, "tap_text": true,
            "type_text": true, "key": true, "reset": true, "logs": true,
            "assert": true, "swipe": true, "environment": true,
        },
        "unsupported": [],
    });
    if finished {
        status["reason"] = json!("task_finished");
        status["task_finished"] = json!(true);
    }
    merge_zygote_fields(&mut status, session);
    status
}

/// `acos_service_ctl {module, op, args?}` — the one control spelling, routed to
/// the owner of `module`.
///
/// ADR-0029 gives the **module framework** the single control path, so an id the
/// session's module registry knows (`network`, `notifications`, …) goes through
/// [`module_service_ctl`]. MPROC1's intent capture target is a core session
/// service, not a module, so its id (`intents`) goes to the session's own ctl
/// path ([`core_service_ctl`]); an id neither side knows is answered by the core
/// path's structured refusal, which names the module. The choice is made from
/// the registry's own rows, never from a failed call (no fallback that would
/// mask a typo as success).
fn service_ctl(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let module = args.get("module").and_then(Value::as_str).unwrap_or("");
    let known = session
        .modules()
        .iter()
        .any(|row| row.get("id").and_then(Value::as_str) == Some(module));
    if known {
        module_service_ctl(session, args)
    } else {
        core_service_ctl(session, args)
    }
}

/// ADR-0029 item 4: `acos_service_ctl {module, op, args?}` on a live session.
///
/// This is the **only** agent spelling of a module control op; it becomes the
/// one engine request `{op: "ctl", id, ctl_op, args}` (the module's own op name
/// travels as `ctl_op` so it cannot collide with the `acos_services` action
/// word). The module's answer is the peer's own value, never a fabricated
/// success.
fn module_service_ctl(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let (Some(module), Some(ctl_op)) = (
        args.get("module").and_then(Value::as_str),
        args.get("op").and_then(Value::as_str),
    ) else {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "acos_service_ctl needs a string `module` and a string `op`".into(),
        });
    };
    let mut request = json!({
        "op": "ctl",
        "id": module,
        "ctl_op": ctl_op,
    });
    if let Some(module_args) = args.get("args") {
        request["args"] = module_args.clone();
    }
    let mut reply = session.service_op(request)?;
    reply["session_id"] = json!(args
        .pointer("/base/session_id")
        .or_else(|| args.get("session_id"))
        .and_then(Value::as_str)
        .unwrap_or(""));
    Ok(reply)
}

/// ADR-0029 item 4: `acos_services {op, id?, profile?, config?}`.
///
/// `op` is closed (`list`, `status`, `attach`, `detach`); an unknown op, a
/// missing id for attach/detach and a bad profile are `InvalidArgument`, never a
/// silent no-op. The launcher performs the mutation and reports the attached
/// set it actually has. A module's own control op is **not** spelled here: it is
/// `acos_service_ctl {module, op, args}`, which both routes turn into the one
/// engine request `{op: "ctl", id, ctl_op, args}`.
fn service_control(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
    if !matches!(
        op,
        "list" | "status" | "attach" | "detach" | "ctl" | "replay_intent"
    ) {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!(
                "unknown op {op:?}; use list, status, attach, detach, ctl or replay_intent (a \
                 module control op is `acos_service_ctl {{module, op, args}}`)"
            ),
        });
    }
    let mut request = json!({"op": op});
    if matches!(op, "attach" | "detach" | "ctl") {
        let Some(id) = args.get("id").and_then(Value::as_str) else {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!("{op} needs a string `id` (the module id)"),
            });
        };
        request["id"] = json!(id);
    }
    if op == "attach" {
        if let Some(profile) = args.get("profile").and_then(Value::as_str) {
            request["profile"] = json!(profile);
        }
        if let Some(config) = args.get("config") {
            request["config"] = config.clone();
        }
    }
    if op == "ctl" {
        // The MCP/CLI spelling carries the module control op in `ctl_op` (a
        // scenario `service_ctl` step). `op` is already taken by the outer
        // operation, so the inner one is never inferred.
        let Some(ctl_op) = args.get("ctl_op").and_then(Value::as_str) else {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "ctl needs a string `ctl_op` (the module control operation)".into(),
            });
        };
        request["ctl_op"] = json!(ctl_op);
        if let Some(ctl_args) = args.get("args") {
            request["args"] = ctl_args.clone();
        }
    }
    if op == "replay_intent" {
        let Some(intent_id) = args.get("intent_id").and_then(Value::as_u64) else {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "replay_intent needs an integer `intent_id`".into(),
            });
        };
        request["intent_id"] = json!(intent_id);
    }
    let mut reply = session.service_op(request)?;
    reply["session_id"] = json!(args
        .pointer("/base/session_id")
        .or_else(|| args.get("session_id"))
        .and_then(Value::as_str)
        .unwrap_or(""));
    Ok(reply)
}

fn check_expected_launch_token(
    request_id: &str,
    id: &str,
    trust: Trust,
    current_token: &str,
    tool: &str,
    args: &Value,
) -> Option<Envelope> {
    let expected = args.get("expected_launch_token").and_then(Value::as_str)?;
    if expected == current_token {
        return None;
    }
    Some(art_failure(
        request_id,
        Some(id),
        trust,
        ErrorCode::SessionNotFound,
        format!("SESSION_REPLACED: session `{id}` was replaced by a newer guest"),
        json!({
            "reason": "SESSION_REPLACED",
            "tool": tool,
            "expected_launch_token": expected,
        }),
    ))
}

fn files_invalid(message: impl Into<String>, field: &str, value: Option<Value>) -> BackendError {
    let message = message.into();
    let mut details = json!({"field": field});
    if let Some(value) = value {
        details["value"] = value;
    }
    BackendError::Protocol {
        code: ErrorCode::InvalidArgument,
        detail: message,
        hint: None,
        details: Some(details),
    }
}

fn files_unsafe_path(
    message: impl Into<String>,
    field: &str,
    allowed_roots: &[PathBuf],
) -> BackendError {
    BackendError::Protocol {
        code: ErrorCode::UnsafePath,
        detail: message.into(),
        hint: Some(acos_mcp::safety::allowed_roots_hint(allowed_roots)),
        details: Some(json!({
            "field": field,
            "allowed_roots": allowed_roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "allowed_app_dirs": acos_protocol::APP_DATA_DIRS,
        })),
    }
}

fn files_io(error: std::io::Error, op: &str, raw_path: &str) -> BackendError {
    let code = match error.raw_os_error() {
        Some(libc::ELOOP) => ErrorCode::UnsafePath,
        Some(libc::ENOTEMPTY) | Some(libc::ENOTDIR) => ErrorCode::InvalidArgument,
        Some(libc::ENOENT) => ErrorCode::ElementNotFound,
        Some(libc::EEXIST) => ErrorCode::InvalidArgument,
        Some(libc::EACCES) | Some(libc::EPERM) => ErrorCode::UnsafePath,
        _ => match error.kind() {
            std::io::ErrorKind::NotFound => ErrorCode::ElementNotFound,
            std::io::ErrorKind::AlreadyExists => ErrorCode::InvalidArgument,
            std::io::ErrorKind::PermissionDenied => ErrorCode::UnsafePath,
            std::io::ErrorKind::InvalidInput => ErrorCode::InvalidArgument,
            _ => ErrorCode::RenderIo,
        },
    };
    BackendError::Protocol {
        code,
        detail: format!("acos_files {op} `{raw_path}`: {error}"),
        hint: match error.kind() {
            std::io::ErrorKind::AlreadyExists => {
                Some("Pass overwrite:true to replace an existing file.".to_string())
            }
            std::io::ErrorKind::PermissionDenied => {
                Some("Only regular files and empty directories inside the app's data directory are addressable; symlinks and non-empty directories are refused.".to_string())
            }
            _ => None,
        },
        details: Some(json!({
            "op": op,
            "path": raw_path,
            "os_error": error.raw_os_error(),
        })),
    }
}

fn files_verb(
    session: &ArtSession,
    args: &Value,
    allowed_roots: &[PathBuf],
) -> Result<Value, BackendError> {
    let op = match args.get("op").and_then(Value::as_str) {
        Some(op @ ("push" | "pull" | "ls" | "rm" | "read")) => op,
        Some(other) => {
            return Err(files_invalid(
                format!("unknown acos_files op `{other}`; expected push, pull, ls, rm or read"),
                "op",
                Some(json!(other)),
            ))
        }
        None => return Err(files_invalid("acos_files needs a string `op`", "op", None)),
    };
    let raw_path = match args.get("path").and_then(Value::as_str) {
        Some(path) => path,
        None => return Err(files_invalid("acos_files needs a string `path`", "path", None)),
    };
    let path = acos_protocol::AppDataPath::parse(raw_path).map_err(|reason| {
        files_unsafe_path(reason, "path", allowed_roots)
    })?;
    let overwrite = match args.get("overwrite") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(other) => {
            return Err(files_invalid(
                format!("overwrite must be a boolean (got {})", json_kind(other)),
                "overwrite",
                Some(other.clone()),
            ))
        }
    };
    let restart_task = match args.get("restart_task") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(other) => {
            return Err(files_invalid(
                format!("restart_task must be a boolean (got {})", json_kind(other)),
                "restart_task",
                Some(other.clone()),
            ))
        }
    };
    if restart_task && op != "push" {
        return Err(files_invalid(
            "restart_task is only valid with op: \"push\"",
            "restart_task",
            Some(json!(true)),
        ));
    }
    let host_path = match args.get("host_path") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(raw.as_str()),
        Some(other) => {
            return Err(files_invalid(
                format!("host_path must be a string (got {})", json_kind(other)),
                "host_path",
                Some(other.clone()),
            ))
        }
    };
    if matches!(op, "push" | "pull") && host_path.is_none() {
        return Err(files_invalid(
            format!("acos_files {op} needs a string `host_path`"),
            "host_path",
            None,
        ));
    }
    if matches!(op, "ls" | "rm" | "read") && host_path.is_some() {
        return Err(files_invalid(
            format!("acos_files {op} does not take `host_path`"),
            "host_path",
            None,
        ));
    }
    let data = session.app_data_dir().ok_or_else(|| BackendError::Protocol {
        code: ErrorCode::Internal,
        detail: "session has no app-data directory".to_string(),
        hint: None,
        details: Some(json!({"field": "session_id"})),
    })?;
    let package = session.package();
    if package.is_empty() {
        return Err(BackendError::Protocol {
            code: ErrorCode::Internal,
            detail: "session has no package name".to_string(),
            hint: None,
            details: Some(json!({"field": "session_id"})),
        });
    }
    let guest_path = format!("/data/app-data/{package}/{}", path.as_str());
    let mut result = json!({
        "op": op,
        "package": package,
        "path": path.as_str(),
        "guest_path": guest_path,
    });
    match op {
        "push" => {
            let raw_host = host_path.expect("checked");
            let canonical = acos_mcp::safety::validate_path(raw_host, allowed_roots)
                .map_err(|reason| {
                    files_unsafe_path(
                        format!("refusing host_path `{raw_host}`: {reason}"),
                        "host_path",
                        allowed_roots,
                    )
                })?;
            if !canonical.is_file() {
                return Err(files_invalid(
                    format!("host_path `{raw_host}` is not a regular file"),
                    "host_path",
                    Some(json!(raw_host)),
                ));
            }
            let facts = crate::engine::app_files::push(
                data,
                package,
                &path,
                &canonical,
                overwrite,
            )
            .map_err(|error| files_io(error, op, raw_path))?;
            result["bytes"] = json!(facts.bytes);
            result["sha256"] = json!(facts.sha256);
            result["mode"] = json!(format!("{:04o}", facts.mode));
            result["overwritten"] = json!(facts.overwritten);
            result["overwrite"] = json!(overwrite);
            if acos_protocol::is_live_cached(&path) && !restart_task {
                result["live_cache_warning"] = json!(
                    "the app process is running and holds this data in memory (SharedPreferencesImpl \
                     or a SQLite connection/WAL); it will not observe the new bytes until it reloads \
                     them. Restart the task with acos_reset {scope: \"task\"} (keeps app data), or \
                     repeat this push with restart_task: true."
                );
            }
        }
        "pull" => {
            let raw_host = host_path.expect("checked");
            let canonical = acos_mcp::safety::validate_path(raw_host, allowed_roots)
                .map_err(|reason| {
                    files_unsafe_path(
                        format!("refusing host_path `{raw_host}`: {reason}"),
                        "host_path",
                        allowed_roots,
                    )
                })?;
            let facts = crate::engine::app_files::pull(
                data,
                package,
                &path,
                &canonical,
                overwrite,
            )
            .map_err(|error| files_io(error, op, raw_path))?;
            result["bytes"] = json!(facts.bytes);
            result["sha256"] = json!(facts.sha256);
            result["host_path"] = json!(facts.host_path.display().to_string());
            result["overwrite"] = json!(overwrite);
        }
        "ls" => {
            let entries = crate::engine::app_files::list(data, package, &path)
                .map_err(|error| files_io(error, op, raw_path))?;
            let count = entries.len();
            let rows: Vec<Value> = entries
                .into_iter()
                .map(|entry| {
                    json!({
                        "name": entry.name,
                        "kind": entry.kind,
                        "bytes": entry.bytes,
                        "mode": format!("{:04o}", entry.mode),
                    })
                })
                .collect();
            result["entries"] = json!(rows);
            result["count"] = json!(count);
        }
        "rm" => {
            let facts = crate::engine::app_files::remove(data, package, &path)
                .map_err(|error| files_io(error, op, raw_path))?;
            result["removed"] = json!(true);
            result["kind"] = json!(facts.kind);
            result["bytes"] = json!(facts.bytes);
            if acos_protocol::is_live_cached(&path) {
                result["live_cache_warning"] = json!(
                    "the app process is running and holds this data in memory (SharedPreferencesImpl \
                     or a SQLite connection/WAL); it will not observe the removal until it reloads. \
                     Restart the task with acos_reset {scope: \"task\"} (keeps app data)."
                );
            }
        }
        "read" => {
            let facts = crate::engine::app_files::read(data, package, &path)
                .map_err(|error| files_io(error, op, raw_path))?;
            result["bytes"] = json!(facts.bytes);
            result["sha256"] = json!(facts.sha256);
            result["mode"] = json!(format!("{:04o}", facts.mode));
            result["content_inline_cap"] = json!(crate::engine::app_files::READ_INLINE_CAP);
            match facts.content {
                Some(content) => result["content"] = json!(content),
                None => result["content"] = Value::Null,
            }
            if let Some(reason) = facts.content_omitted {
                result["content_omitted"] = json!(reason);
            }
        }
        _ => unreachable!(),
    }
    Ok(result)
}

fn seed_session_files(
    session: &ArtSession,
    files: &[acos_protocol::AppFile],
) -> Result<(), BackendError> {
    let data = session.app_data_dir().ok_or_else(|| BackendError::Protocol {
        code: ErrorCode::Internal,
        detail: "session has no app-data directory to seed".to_string(),
        hint: None,
        details: Some(json!({"field": "app_files"})),
    })?;
    let package = session.package();
    if package.is_empty() {
        return Err(BackendError::Protocol {
            code: ErrorCode::Internal,
            detail: "session has no package name to seed".to_string(),
            hint: None,
            details: Some(json!({"field": "app_files"})),
        });
    }
    acos_art::session_data::create_dir_nofollow(data, package).map_err(|error| {
        BackendError::Protocol {
            code: ErrorCode::RenderIo,
            detail: format!("cannot create the app data directory: {error}"),
            hint: None,
            details: Some(json!({"field": "app_files"})),
        }
    })?;
    crate::engine::app_files::seed(data, package, files)
        .map(|_| ())
        .map_err(|error| BackendError::Protocol {
            code: ErrorCode::InvalidArgument,
            detail: format!("app_files: {error}"),
            hint: Some(
                "app_files.path is relative to the app's data directory (files, shared_prefs, \
                 databases, cache, no_backup); app_files.host_path must be an existing file under \
                 ACOS_ALLOWED_ROOTS."
                    .to_string(),
            ),
            details: Some(json!({"field": "app_files"})),
        })
}

fn reset_scope_arg(args: &Value) -> Result<ResetScope, BackendError> {
    let Some(value) = args.get("scope") else {
        return Ok(ResetScope::All);
    };
    match value.as_str() {
        Some("task") => Ok(ResetScope::Task),
        Some("app") => Ok(ResetScope::App),
        Some("data") => Ok(ResetScope::Data),
        Some("all") => Ok(ResetScope::All),
        _ => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "reset scope must be one of task, app, data or all".to_string(),
        }),
    }
}

fn reset<F>(
    session: &mut ArtSession,
    artifacts: &Path,
    args: &Value,
    on_process_replaced: F,
) -> Result<Value, BackendError>
where
    F: FnOnce(&ArtSession),
{
    // P9: reset consumes the same settle vocabulary as launch. `strict` is the
    // default and unchanged (150 ms quiet window + capture); `fast` binds the
    // relaunched guest's first traversal from a fresh probe sample, with no
    // quiet window and no PNG.
    // SE2b: lo, `settle: content` on `acos_reset`. The reset binds the
    // relaunched guest's first frame with a strict/fast traversal; a content
    // rule there was silently coerced to strict, which is exactly the kind of
    // quiet downgrade the rule must never allow. Refuse it instead.
    let scope = reset_scope_arg(args)?;
    let (settle, pixels) = reset_bind(args)?;
    let before = session.last_frame_seq();
    session.set_reset_bind(settle, pixels, settle_timeout_arg(args)?);
    session.reset(scope)?;
    // Rotate `guest_token` and republish the live registry entry under the
    // held session lock as soon as the fresh guest process replaces the old
    // one, so stale viewers bound to the pre-reset guest fail closed with
    // `SESSION_REPLACED`.
    on_process_replaced(session);
    let tree = session.ensure_bound_tree()?;
    // P9: the reset reply carries the relaunched app's bound tree, so "reset ->
    // first correct screen" is one round trip (the tree was already bound by
    // reset; serializing it costs ~1 ms). Same shape as the launch reply.
    let shaped = shaped_tree(artifacts, &tree, 2000, args);
    let data_cleared = !matches!(scope, ResetScope::Task);
    let note = match scope {
        ResetScope::Task => {
            "the guest process was stopped and the same APK relaunched with preserved app-data"
        }
        ResetScope::App => {
            "the guest process was stopped and the same APK relaunched with empty app-data"
        }
        ResetScope::Data => {
            "the guest process was stopped and the same APK relaunched with empty app-data and caches"
        }
        ResetScope::All => {
            "the guest process was stopped and the same APK relaunched with empty app-data and reset session state"
        }
    };
    let mut reply = json!({
        "state_reset": true,
        "data_cleared": data_cleared,
        "scope": scope,
        "isolation": "fresh-guest-process",
        "stage_reached": "first_frame",
        "previous_frame_seq": before,
        "frame_seq": tree.frame.frame_seq,
        "package": session.package(),
        "tree": shaped.view,
        "tree_shaped": true,
        "tree_max_nodes": shaped.max_nodes,
        "tree_node_count": shaped.node_count,
        "tree_truncated": shaped.truncated,
        "tree_complete": shaped.complete,
        "tree_truncated_by": shaped.truncated_by,
        "tree_guest_truncated": shaped.guest_truncated,
        "tree_max_nodes_truncated": shaped.max_nodes_truncated,
        "tree_path": shaped.tree_path,
        "tree_next_cursor": shaped.next_cursor,
        "settle": session.last_tree_settle().cloned().unwrap_or(Value::Null),
        "note": note,
    });
    merge_zygote_fields(&mut reply, session);
    // S3b: never a silent retry. The first host-transport failure and the path
    // to its preserved evidence travel with the successful reset reply.
    if let Some(retry) = session.relaunch_retry() {
        reply["relaunch_retry"] = retry.clone();
    }
    // FB2c item 3: the reset reply publishes the same first-frame evidence a
    // launch does. The reset bound the relaunched guest's first frame through
    // the launch's content wait and placeholder rule, so a relaunch that never
    // mounted is a `PLACEHOLDER_CONTENT` error (returned above), never a
    // `stage_reached: first_frame` pass.
    if let Some(report) = session.first_frame_report() {
        reply["first_frame"] = report.to_json();
        if report.placeholder || report.suspect {
            if let Some(frame) = reply.get_mut("frame").and_then(Value::as_object_mut) {
                frame.insert("meaningful".into(), json!(!report.placeholder));
                frame.insert("placeholder".into(), json!(report.placeholder));
            }
        }
    }
    Ok(reply)
}

/// P1 part 3: `observe: {tree:true, png:false}` on an input verb.
///
/// The acos-art input reply already carries the settled tree and the bound C1
/// frame; `absorb` caches both. Attaching the cached tree here returns ack +
/// changed tree + frame reference in the **same** serve round trip, with no
/// extra traversal. The frame reference itself is added by `label_frame`.
fn attach_observation(
    session: &mut ArtSession,
    artifacts: &Path,
    result: &mut Value,
    args: &Value,
) -> Result<(), BackendError> {
    let Some(observe) = args.get("observe") else {
        return Ok(());
    };
    let Some(observe) = observe.as_object() else {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "observe must be an object, for example {\"tree\":true,\"png\":false}"
                .to_string(),
        });
    };
    let want_tree = observe
        .get("tree")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let want_png = observe.get("png").and_then(Value::as_bool).unwrap_or(false);
    if want_png {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "observe.png is not available on an input verb; the reply's `frame` \
                     reference is returned and `acos_observe` serves the PNG"
                .to_string(),
        });
    }
    if !want_tree {
        return Ok(());
    }
    let max_nodes = observe
        .get("max_nodes")
        .and_then(Value::as_u64)
        .unwrap_or(2000) as usize;
    let tree = session.ensure_bound_tree()?;
    let shaped = shaped_tree(artifacts, &tree, max_nodes, args);
    if let Some(object) = result.as_object_mut() {
        object.insert("tree".into(), shaped.view);
        object.insert("tree_shaped".into(), json!(true));
        object.insert("tree_max_nodes".into(), json!(shaped.max_nodes));
        object.insert("tree_node_count".into(), json!(shaped.node_count));
        object.insert("tree_truncated".into(), json!(shaped.truncated));
        object.insert("tree_complete".into(), json!(shaped.complete));
        object.insert("tree_truncated_by".into(), json!(shaped.truncated_by));
        object.insert("tree_guest_truncated".into(), json!(shaped.guest_truncated));
        object.insert(
            "tree_max_nodes_truncated".into(),
            json!(shaped.max_nodes_truncated),
        );
        object.insert("tree_path".into(), json!(shaped.tree_path));
        object.insert("tree_next_cursor".into(), json!(shaped.next_cursor));
        object.insert(
            "observe".into(),
            json!({"tree": true, "png": false, "round_trip": "same-acos-art-reply"}),
        );
    }
    Ok(())
}

/// P9: the settle mode and pixel capture a launch / reset reply binds with.
///
/// `settle` reuses P1's vocabulary (`strict` default, `fast` opt-in). `pixels`
/// defaults to **false**: a launch reply needs the bound frame's *identity*
/// (P3b's C1 metadata: `buffer_generation`, `frame_number`), not a 9.5 MiB PNG
/// nobody asked for. `pixels:true` keeps the old capture reply, and is refused
/// together with `settle:"fast"` because a fast frame may be mid-animation and
/// must never back a pixel claim.
fn launch_bind(args: &Value) -> Result<(&'static str, bool), BackendError> {
    let settle = requested_settle(args)?;
    let pixels = match args.get("pixels") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(want)) => *want,
        Some(_) => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "`pixels` must be a boolean (default false: the reply carries C1 frame \
                         identity, not a PNG)"
                    .to_string(),
            })
        }
    };
    if (settle == "fast" || settle == "content") && pixels {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!(
                "settle:{settle} is a tree-only mode; its pixels may still be animating and \
                 cannot back a PNG capture (pass pixels:false, or settle:strict)"
            ),
        });
    }
    Ok((settle, pixels))
}

/// SE2b: `acos_reset` binds the relaunched guest's first frame with a
/// strict/fast traversal only. `settle:content` is refused as a structured
/// `INVALID_ARGUMENT` instead of being silently mapped to strict (it would
/// otherwise claim a rule the reset never applied).
fn reset_bind(args: &Value) -> Result<(&'static str, bool), BackendError> {
    let (settle, pixels) = launch_bind(args)?;
    if settle == "content" {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "acos_reset does not bind a content-stable frame: the reset's first frame \
                     is strict (or fast navigation). Use settle:\"content\" on acos_launch, \
                     acos_observe/acos_observe_tree or an input verb instead"
                .to_string(),
        });
    }
    Ok((settle, pixels))
}

fn requested_settle(args: &Value) -> Result<&'static str, BackendError> {
    requested_settle_or(args, "strict")
}

fn requested_settle_or(args: &Value, default: &'static str) -> Result<&'static str, BackendError> {
    match args.get("settle").and_then(Value::as_str) {
        None => Ok(default),
        Some("strict") => Ok("strict"),
        Some("fast") => Ok("fast"),
        // SE2: the content-stable rule for a screen that animates forever in
        // pixels (ADR-0026 decision 3). Backs UI/text observations and input verbs.
        Some("content") => Ok("content"),
        Some(other) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!("settle must be \"strict\", \"fast\" or \"content\" (got {other:?})"),
        }),
    }
}

/// P12b: `settle_timeout_ms` (integer, 1..=600000). `None` keeps the engine's
/// documented default. On timeout the guest still answers with the latest tree
/// and frame identity and `settled:false`, so the agent can use what is on
/// screen; assertions and `verify` never count that as a pass.
fn settle_timeout_arg(args: &Value) -> Result<Option<u64>, BackendError> {
    let invalid = |reason: String| {
        BackendError::Protocol {
        code: ErrorCode::InvalidArgument,
        detail: format!("invalid argument `settle_timeout_ms`: {reason}"),
        hint: Some("settle_timeout_ms is a positive integer in milliseconds (1..=600000); omit it for the engine default.".to_string()),
        details: Some(json!({"field": "settle_timeout_ms", "reason": reason})),
    }
    };
    match args.get("settle_timeout_ms") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => match number.as_u64() {
            Some(0) => Err(invalid("must be > 0".to_string())),
            Some(ms) if ms > 600_000 => Err(invalid("must be in 1..=600000".to_string())),
            Some(ms) => Ok(Some(ms)),
            None => Err(invalid(format!(
                "must be a positive integer (got {})",
                Value::Number(number.clone())
            ))),
        },
        Some(other) => Err(invalid(format!("must be a positive integer (got {other})"))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffMode {
    None,
    Summary,
    Full,
}

impl DiffMode {
    fn requests_diff(self) -> bool {
        self != DiffMode::None
    }
}

/// Parse `diff`: absent = bounded summary, `false` = off, `true` = full (the
/// pre-v0.8.0 shape), `"full"` = full and `"summary"` = the bounded summary.
fn diff_mode(args: &Value) -> Result<DiffMode, BackendError> {
    match args.get("diff") {
        None => Ok(DiffMode::Summary),
        Some(Value::Bool(false)) => Ok(DiffMode::None),
        Some(Value::Bool(true)) => Ok(DiffMode::Full),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("full") => Ok(DiffMode::Full),
        Some(Value::String(value)) if value.eq_ignore_ascii_case("summary") => {
            Ok(DiffMode::Summary)
        }
        Some(other) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!("`diff` must be a boolean or \"full\"/\"summary\" (got {other})"),
        }),
    }
}

/// Parse the v0.8.0 lean-reply opt-in. A non-bool is an argument error: a typo
/// must never silently leave the compact reply in place.
fn verbose_requested(args: &Value) -> Result<bool, BackendError> {
    match args.get("verbose") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!("`verbose` must be a boolean (got {other})"),
        }),
    }
}

fn include_frame_requested(args: &Value) -> Result<bool, BackendError> {
    match args.get("include_frame") {
        None => Ok(true),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!("`include_frame` must be a boolean (got {other})"),
        }),
    }
}

fn compact_settle(settle: &Value) -> Value {
    let mut compact = serde_json::Map::new();
    for key in [
        "mode",
        "settled",
        "bound",
        "reason",
        "state_changed",
        "pixels_changed",
        "task_finished",
        "animating",
        "waited_ms",
    ] {
        if let Some(value) = settle.get(key) {
            compact.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(compact)
}

fn compact_timing(timing: &Value) -> Value {
    match timing.get("total_ms") {
        Some(total) => json!({"total_ms": total}),
        None => timing.clone(),
    }
}

fn compact_node_ref(node: &Value) -> Value {
    let mut compact = serde_json::Map::new();
    for key in [
        "id",
        "resource_id",
        "class",
        "text",
        "content_desc",
        "bounds",
        "clickable",
        "window",
    ] {
        if let Some(value) = node.get(key) {
            compact.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(compact)
}

fn compact_target(target: &Value) -> Value {
    let Some(object) = target.as_object() else {
        return target.clone();
    };
    if !object.contains_key("point") && !object.contains_key("hit") {
        let mut compact = object.clone();
        if let Some(node) = object.get("node").filter(|value| value.is_object()) {
            compact.insert("node".to_string(), compact_node_ref(node));
        }
        return Value::Object(compact);
    }
    let mut compact = serde_json::Map::new();
    for key in ["selector", "point"] {
        if let Some(value) = object.get(key) {
            compact.insert(key.to_string(), value.clone());
        }
    }
    if let Some(node) = object.get("node").filter(|value| value.is_object()) {
        compact.insert("node".to_string(), compact_node_ref(node));
    }
    if let Some(hit) = object.get("hit").and_then(Value::as_object) {
        let mut compact_hit = serde_json::Map::new();
        for key in ["method", "clickable", "note"] {
            if let Some(value) = hit.get(key) {
                compact_hit.insert(key.to_string(), value.clone());
            }
        }
        for key in ["node", "consumer", "suggest"] {
            match hit.get(key) {
                Some(value) if value.is_object() => {
                    compact_hit.insert(key.to_string(), compact_node_ref(value));
                }
                Some(value) => {
                    compact_hit.insert(key.to_string(), value.clone());
                }
                None => {}
            }
        }
        compact.insert("hit".to_string(), Value::Object(compact_hit));
    }
    Value::Object(compact)
}

fn compact_first_frame(report: &Value) -> Value {
    let mut compact = serde_json::Map::new();
    for key in [
        "traversals",
        "settled",
        "bound",
        "placeholder",
        "placeholder_suspect",
        "frame_seq",
    ] {
        if let Some(value) = report.get(key) {
            compact.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(compact)
}

fn compact_provenance(provenance: &Value) -> Value {
    let mut compact = serde_json::Map::new();
    if let Some(apk) = provenance.get("apk").and_then(Value::as_object) {
        let mut compact_apk = serde_json::Map::new();
        for key in ["path", "sha256_12", "size_bytes"] {
            if let Some(value) = apk.get(key) {
                compact_apk.insert(key.to_string(), value.clone());
            }
        }
        compact.insert("apk".to_string(), Value::Object(compact_apk));
    }
    for key in ["engine", "fidelity"] {
        if let Some(value) = provenance.get(key) {
            compact.insert(key.to_string(), value.clone());
        }
    }
    Value::Object(compact)
}

fn is_attached_module(row: &Value) -> bool {
    let state = row.get("state").and_then(Value::as_str);
    let attached_flag = row.get("attached").and_then(Value::as_bool);
    let profile = row.get("profile").and_then(Value::as_str).unwrap_or("off");
    state == Some("attached")
        || attached_flag == Some(true)
        || (state.is_none() && attached_flag.is_none() && profile != "off" && !profile.is_empty())
}

/// The launch reply's attached-module list: compact rows plus the count of
/// modules this session did not attach.
fn attached_modules(modules: &[Value]) -> (Vec<Value>, usize) {
    let attached: Vec<Value> = modules
        .iter()
        .filter(|row| is_attached_module(row))
        .map(|row| {
            json!({
                "id": row.get("id").and_then(Value::as_str).unwrap_or(""),
                "profile": row.get("profile").and_then(Value::as_str).unwrap_or(""),
            })
        })
        .collect();
    let off = modules.len().saturating_sub(attached.len());
    (attached, off)
}

fn launch_reply_can_compact(result: &Value) -> bool {
    result
        .pointer("/settle/settled")
        .and_then(Value::as_bool)
        != Some(false)
        && result
            .pointer("/first_frame/placeholder")
            .and_then(Value::as_bool)
            != Some(true)
}

fn lean_launch_result(result: &mut Value, verbose: bool) {
    if verbose || !launch_reply_can_compact(result) {
        return;
    }
    let Some(object) = result.as_object_mut() else {
        return;
    };
    let modules = object.remove("modules").unwrap_or(Value::Null);
    let rows = modules.as_array().cloned().unwrap_or_default();
    let (attached, off) = attached_modules(&rows);
    object.insert("modules".into(), Value::Array(attached));
    object.insert("modules_off".into(), json!(off));
    object.insert("modules_total".into(), json!(rows.len()));
    object.insert("modules_note".into(), json!("full catalog: acos_services"));
    if let Some(settle) = object
        .get("settle")
        .cloned()
        .filter(|value| value.is_object())
    {
        object.insert("settle".into(), compact_settle(&settle));
    }
    if let Some(timing) = object
        .get("timing")
        .cloned()
        .filter(|value| value.is_object())
    {
        object.insert("timing".into(), compact_timing(&timing));
    }
    if let Some(first_frame) = object.get("first_frame").cloned() {
        object.insert("first_frame".into(), compact_first_frame(&first_frame));
    }
    if let Some(provenance) = object.get("provenance").cloned() {
        object.insert("provenance".into(), compact_provenance(&provenance));
    }
    object.remove("boot_image");
    object.remove("evidence");
}

fn lean_art_result(result: &mut Value, tool: &str, verbose: bool) {
    if verbose
        || result
            .pointer("/settle/settled")
            .and_then(Value::as_bool)
            == Some(false)
    {
        return;
    }
    let Some(object) = result.as_object_mut() else {
        return;
    };
    if let Some(settle) = object
        .get("settle")
        .cloned()
        .filter(|value| value.is_object())
    {
        object.insert("settle".into(), compact_settle(&settle));
    }
    if let Some(timing) = object
        .get("timing")
        .cloned()
        .filter(|value| value.is_object())
    {
        object.insert("timing".into(), compact_timing(&timing));
    }
    if matches!(
        tool,
        "acos_tap" | "acos_text" | "acos_key" | "acos_swipe" | "acos_action" | "long_press"
    ) {
        if let Some(target) = object
            .get("target")
            .cloned()
            .filter(|value| value.is_object())
        {
            object.insert("target".into(), compact_target(&target));
        }
    }
}

fn input_result(session: &mut ArtSession, kind: &str, target: Value, diff: DiffMode) -> Value {
    // REL3E: the resolved target and its hit-test are the action's own evidence,
    // so they travel with the delivery the verifier reads (a scenario step's JSON
    // carries the same block the MCP reply does).
    session.attach_input_target(target.clone());
    let delivery = session.last_input_delivery();
    let settle = session.last_input_settle().cloned();
    let (delivered, state_changed, acks) = match &delivery {
        Some(delivery) => (
            delivery.delivered,
            delivery.visual_change,
            json!(delivery
                .acks
                .iter()
                .map(|ack| json!({
                    "seq": ack.seq,
                    "handled": ack.handled,
                    "latency_us": ack.latency_us,
                }))
                .collect::<Vec<_>>()),
        ),
        None => (true, false, json!([])),
    };
    let handled = delivery.as_ref().and_then(|delivery| delivery.handled);
    let mut result = input_reply(
        kind,
        delivered,
        state_changed,
        handled,
        handled_evidence(&delivery),
        acks,
        target,
        settle,
    );
    // REL3E: the reply must answer "did the app handle it", not just "did we
    // send it". The hint is written against the *same* target block, so the
    // agent reads one object: what was resolved, what the point hit, what the
    // framework did with it.
    if let Some(object) = result.as_object_mut() {
        let hint = acos_protocol::ui::handling_hint(object.get("target"), handled, state_changed);
        if let Some(hint) = hint {
            object.insert("handled_hint".into(), json!(hint));
        }
    }
    // FB3: what the action changed, from the two trees the session already
    // holds (the pre-action tree and the tree this action's settle bound). Only
    // present when asked for: `diff:false` is the pre-FB3 reply, byte for byte.
    match diff {
        DiffMode::None => {}
        DiffMode::Summary => result["changes"] = session.tree_changes_summary(),
        DiffMode::Full => {
            result["changes"] = serde_json::to_value(session.tree_changes()).unwrap_or(Value::Null)
        }
    }
    let prompts = session.last_capability_prompts();
    if !prompts.is_empty() {
        result["capability_prompts"] = json!(prompts);
    }
    result
}

/// REL3E: the delivery evidence behind `handled`, never a boolean on its own.
fn handled_evidence(delivery: &Option<acos_verify::backend::InputDelivery>) -> Value {
    let Some(delivery) = delivery else {
        return json!(acos_protocol::HandledEvidence::none());
    };
    let unhandled: Vec<u64> = delivery
        .acks
        .iter()
        .filter(|ack| !ack.handled)
        .map(|ack| ack.seq)
        .collect();
    let any_handled = delivery.acks.iter().any(|ack| ack.handled);
    json!(acos_protocol::HandledEvidence::new(
        acos_protocol::ui::handled_source(
            delivery.published,
            delivery.acks.len(),
            any_handled,
            delivery.window_removed,
        ),
        delivery.published,
        delivery.acks.len(),
        unhandled,
    ))
}

/// The action reply every backend has always produced. REL3E adds `handled` and
/// `handled_evidence` after `state_changed`, and nothing else: `target` keeps
/// its position and `diff:false` keeps every pre-REL3E key.
fn input_reply(
    kind: &str,
    delivered: bool,
    state_changed: bool,
    handled: Option<bool>,
    handled_evidence: Value,
    acks: Value,
    target: Value,
    settle: Option<Value>,
) -> Value {
    json!({
        "action": kind,
        "accepted": delivered,
        "state_changed": state_changed,
        "handled": handled,
        "handled_evidence": handled_evidence,
        "acks": acks,
        "target": target,
        "settle": settle,
        "input_evidence": "`handled` is the app window's own finishInputEvent(handled) answer (guest-asserted, one ack per InputMessage); state_changed is the host's own strict pixel+tree comparison in strict mode, the content-signature comparison in content mode (icons/geometry animation excluded), and the guest's tree-change verdict in fast mode (a fast frame may be mid-animation)",
    })
}

/// SE1: parse the per-action `expect_change` flag. Strict-only, exactly like the
/// scenario step flag; a non-bool is an argument error, never ignored.
fn expect_change_arg(args: &Value) -> Result<bool, BackendError> {
    match args.get("expect_change") {
        None => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(other) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!("`expect_change` must be a boolean (got {other})"),
        }),
    }
}

/// SE1/SE2b: `expect_change: true` is a **pixel** claim. Neither a fast frame
/// (mid-animation, never verification evidence) nor a content-settled frame
/// (content stable, pixels may still be animating) can measure it, so both are
/// rejected before any input is injected, exactly like the scenario parser
/// rejects `expect_change` + `settle: content` as `INVALID_SCENARIO`.
fn reject_expect_change_without_pixel_evidence(args: &Value) -> Result<(), BackendError> {
    let Some(settle) = args.get("settle").and_then(Value::as_str) else {
        return Ok(());
    };
    reject_expect_change_for_settle(args, settle)
}

fn reject_expect_change_for_settle(args: &Value, settle: &str) -> Result<(), BackendError> {
    if !expect_change_arg(args)? {
        return Ok(());
    }
    let why = match settle {
        "fast" => {
            "a fast frame may be mid-animation and is never verification evidence; use \
             `settle: strict` (the default)"
        }
        "content" => {
            "a content-stable frame proves the UI tree content, never the pixels; a pixel-change \
             claim needs `settle: strict` (the default)"
        }
        _ => return Ok(()),
    };
    Err(BackendError::Failed {
        code: ErrorCode::InvalidArgument,
        detail: format!("`expect_change: true` cannot be combined with `settle: {settle}`: {why}"),
    })
}

/// SE1: enforce `expect_change: true` on a per-action reply.
///
/// The rule reads the same fact the reply carries (`settle.pixels_changed`): a
/// settled action that changed no pixel fails with `ASSERTION_FAILED` and
/// `details.reason = "expect_change"`. A reply with no measured pixel fact is
/// `UNSUPPORTED_ASSERTION` - an unmeasured change never passes.
fn check_expect_change(
    args: &Value,
    session: &ArtSession,
    result: &Value,
) -> Result<(), BackendError> {
    if !expect_change_arg(args)? {
        return Ok(());
    }
    let settle = result.get("settle").filter(|settle| !settle.is_null());
    let pixels_changed = settle
        .and_then(|settle| settle.get("pixels_changed"))
        .and_then(Value::as_bool);
    if pixels_changed == Some(true) {
        return Ok(());
    }
    let after_frame_seq = session.last_frame_seq();
    let details = json!({
        "reason": "expect_change",
        "pixels_changed": pixels_changed,
        "frame_seq": after_frame_seq,
        "settle": settle.cloned().unwrap_or(Value::Null),
    });
    if pixels_changed == Some(false) {
        return Err(BackendError::Protocol {
            code: ErrorCode::AssertionFailed,
            detail: format!(
                "the settled frame is pixel-identical to the pre-action frame \
                 (`settle.pixels_changed:false`); the action proved no visual change"
            ),
            hint: Some(
                "The input was delivered and settled, but nothing on screen changed, so anything \
                 asserted afterwards would describe state this action never produced (GR4 G4c). \
                 Target the control that really writes the state, or drop `expect_change`."
                    .to_string(),
            ),
            details: Some(details),
        });
    }
    Err(BackendError::Protocol {
        code: ErrorCode::UnsupportedAssertion,
        detail: "`expect_change` cannot be verified: the reply carries no measured \
                 `settle.pixels_changed`"
            .to_string(),
        hint: Some(
            "A pixel-change claim needs a strict settle record that measures the pixels. Use \
             `settle: strict` (the default) on a backend that reports `pixels_changed`, or drop \
             `expect_change`; an unmeasured change never passes."
                .to_string(),
        ),
        details: Some(details),
    })
}

/// Resolve an **assertion** selector to exactly one visible node.
///
/// Assertions stay field-exact: `text` matches a node's own text (or hint), never
/// its content description, so nothing that is a failure today can become a pass
/// (RNTAP's accessible-name rule is an *input* rule). What is shared with input
/// is the refusal to pick silently: several user-visible matches are
/// `AMBIGUOUS_SELECTOR` with the candidate list, not the first one.
fn resolve_assert_node(
    tree: &UiTree,
    selector: &Selector,
    describe: &Value,
) -> Result<UiNode, BackendError> {
    let candidates = tree.find_all(selector);
    match candidates.len() {
        1 => return Ok(candidates[0].clone()),
        0 => {}
        _ => return Err(ambiguous_selector(describe, &candidates)),
    }
    if let Some(offscreen) = tree.find_invisible(selector) {
        return Err(BackendError::Failed {
            code: ErrorCode::ElementOffscreen,
            detail: format!(
                "{describe} matches only a node that is not visible to the user (text {:?}, bounds {}, visible_bounds {}); scroll it into view first",
                offscreen.text,
                offscreen.bounds,
                offscreen
                    .visible_bounds
                    .map_or_else(|| "<none>".to_string(), |b| b.to_string())
            ),
        });
    }
    Err(BackendError::Failed {
        code: if tree.truncated {
            ErrorCode::TreeTruncated
        } else {
            ErrorCode::ElementNotFound
        },
        detail: format!(
            "no node matching {describe} in the live ART tree{}",
            if tree.truncated {
                " (the tree was truncated: absence is not proven)"
            } else {
                ""
            }
        ),
    })
}

struct ShapedTreeReply {
    view: Value,
    max_nodes: usize,
    node_count: usize,
    truncated: bool,
    complete: bool,
    truncated_by: Option<&'static str>,
    guest_truncated: bool,
    max_nodes_truncated: bool,
    tree_path: Option<String>,
    next_cursor: Option<usize>,
}

fn shaped_tree(artifacts: &Path, tree: &UiTree, max_nodes: usize, args: &Value) -> ShapedTreeReply {
    let full_value = tree_json_full(tree);
    let max_nodes = max_nodes.max(1);
    let full = args.get("full").and_then(Value::as_bool).unwrap_or(false)
        || args
            .get("full_tree")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        || args
            .get("tree")
            .and_then(Value::as_str)
            .is_some_and(|mode| mode.eq_ignore_ascii_case("full"));
    let cursor = args.get("cursor").and_then(Value::as_u64).unwrap_or(0) as usize;
    let opts = TreeShapeOptions {
        cursor,
        page_size: reply::DEFAULT_PAGE_SIZE,
        full,
        artifacts_dir: Some(artifacts.to_path_buf()),
        session: None,
        max_nodes: Some(max_nodes),
        include_occluded: args
            .get("include_occluded")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    let shaped =
        reply::shape_tree_with_disk(&full_value, &full_value, Some(tree.frame.frame_seq), &opts);
    ShapedTreeReply {
        view: shaped.view,
        max_nodes,
        node_count: shaped.total,
        truncated: !shaped.complete,
        complete: shaped.complete,
        truncated_by: shaped.truncated_by,
        guest_truncated: shaped.guest_truncated,
        max_nodes_truncated: shaped.max_nodes_truncated,
        tree_path: shaped.tree_path,
        next_cursor: shaped.next_cursor,
    }
}

fn tree_json_full(tree: &UiTree) -> Value {
    fn count(nodes: &[UiNode]) -> usize {
        nodes
            .iter()
            .map(|node| usize::from(node.occluded) + count(&node.children))
            .sum()
    }
    json!({
        "truncated": tree.truncated,
        "windows": tree.windows,
        "occluded_hidden": count(&tree.nodes),
        "nodes": tree.nodes.iter().map(node_json_full).collect::<Vec<_>>(),
    })
}

fn node_json_full(node: &UiNode) -> Value {
    let mut value = json!({
        "id": node.id,
        "class": node.class,
        "resource_id": node.resource_id,
        "text": node.text,
        "hint": node.hint,
        "content_desc": node.content_desc,
        "bounds": node.bounds.to_string(),
        "visible_bounds": node.visible_bounds.map(|b| b.to_string()),
        "visible": node.visible,
        "enabled": node.enabled,
        "focused": node.focused,
        "clickable": node.clickable,
        "scrollable": node.scrollable,
        "checked": node.checked,
        "selected": node.selected,
        "password": node.password,
        "window": node.window,
        "window_id": node.window_id,
        "window_type": node.window_type,
        "window_kind": node.window_kind,
        "window_z": node.window_z,
        "package": node.package,
        "children": node.children.iter().map(node_json_full).collect::<Vec<_>>(),
    });
    if node.occluded {
        value["occluded"] = json!(true);
    }
    value
}

fn distinct_windows(tree: &UiTree) -> usize {
    // LAYER1: the probe's window block is authoritative (it includes a window
    // with no visible node). Fall back to the per-node labels for an older
    // probe that has no block.
    if !tree.windows.is_empty() {
        return tree.windows.len();
    }
    fn collect(node: &UiNode, seen: &mut Vec<String>) {
        if !node.window.is_empty() && !seen.contains(&node.window) {
            seen.push(node.window.clone());
        }
        for child in &node.children {
            collect(child, seen);
        }
    }
    let mut windows = Vec::new();
    for node in &tree.nodes {
        collect(node, &mut windows);
    }
    windows.len()
}

fn flat_text(tree: &UiTree) -> String {
    fn walk(node: &UiNode, depth: usize, out: &mut String) {
        let text = if !node.text.is_empty() {
            format!(" {:?}", node.text)
        } else if !node.hint.is_empty() {
            format!(" hint={:?}", node.hint)
        } else {
            String::new()
        };
        out.push_str(&"  ".repeat(depth));
        out.push_str(&node.class);
        if !node.resource_id.is_empty() {
            out.push('#');
            out.push_str(&node.resource_id);
        }
        out.push_str(&text);
        if node.clickable {
            out.push_str(" clickable");
        }
        out.push('\n');
        for child in &node.children {
            walk(child, depth + 1, out);
        }
    }
    let mut out = String::new();
    for node in &tree.nodes {
        walk(node, 0, &mut out);
    }
    out
}

// -- engine selection and error envelopes ----------------------------------- //

/// Parse `args.engine`. `Ok(None)` means "not given" (the daemon default).
///
/// No aliases and no guessing: anything but `art` / `rust-vm` is an error.
pub fn parse_engine_arg(args: &Value) -> Result<Option<Engine>, String> {
    match args.get("engine") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Engine::parse(value).map(Some).ok_or_else(|| {
            format!(
                "unknown engine {value:?}; supported engines are `art` (default, real ART) and \
                 `rust-vm` (frozen). No silent fallback is performed."
            )
        }),
        Some(other) => Err(format!(
            "engine must be a string (`art` or `rust-vm`), got {other}"
        )),
    }
}

/// The daemon's `--engine` value; an unknown value is refused at startup.
pub fn parse_engine_flag(value: &str) -> Result<Engine, String> {
    Engine::parse(value).ok_or_else(|| {
        format!("unknown --engine {value:?}; use `art` (default) or `rust-vm` (frozen)")
    })
}

fn unsupported_engine(request_id: &str, message: &str, default_engine: Engine) -> Envelope {
    art_failure(
        request_id,
        None,
        Trust::Trusted,
        ErrorCode::UnsupportedBackend,
        message.to_string(),
        json!({
            "supported_engines": ["art", "rust-vm"],
            "default_engine": default_engine.as_str(),
            "fallback_used": false,
        }),
    )
}

/// Rebuild a failure envelope with a situation-specific hint.
///
/// `Envelope` has no mutable hint accessor, so the envelope is reconstructed
/// from its own fields; no status or evidence field is touched.
fn with_hint(envelope: Envelope, hint: &str) -> Envelope {
    let Some(error) = envelope.error() else {
        return envelope;
    };
    let error = error.clone().with_hint(hint);
    let mut rebuilt = Envelope::failure(
        envelope.request_id().to_string(),
        ProtocolBackend::AcosNative,
        envelope.fidelity(),
        error,
        envelope.metrics(),
    );
    if let Some(id) = envelope.session_id() {
        rebuilt = rebuilt.with_session_id(id.to_string());
    }
    rebuilt
}

/// An ART failure with the engine/trust/evidence labels attached.
fn art_failure(
    request_id: &str,
    session_id: Option<&str>,
    trust: Trust,
    code: ErrorCode,
    message: impl Into<String>,
    details: Value,
) -> Envelope {
    let mut details = details;
    if !details.is_object() {
        details = json!({"value": details});
    }
    {
        let object = details.as_object_mut().expect("object");
        object.insert("engine".into(), json!(ENGINE_ART));
        object.insert("engine_frozen".into(), json!(false));
        object.insert("trust".into(), json!(trust.as_str()));
        object.insert("evidence_label".into(), json!(EVIDENCE_NO_GUEST));
    }
    let error = ProtocolError::new(code, message).with_details(details);
    let envelope = Envelope::failure(
        request_id,
        ProtocolBackend::AcosNative,
        Fidelity::ArtReference,
        error,
        Metrics::wall_ms(0),
    );
    match session_id {
        Some(id) => envelope.with_session_id(id.to_string()),
        None => envelope,
    }
}

/// G3f1: the launch failure plus the evidence the dead guest left behind.
///
/// The classification is the point: a reply that says only `GUEST_EXITED` is not
/// diagnosable (E13.8 lost one launch that way). `details.launch_failure` names
/// the class, the exit status/signal, the last logd lines and the artifact paths
/// that were kept; the hint says where the rest is.
fn art_error_with_launch_evidence(
    request_id: &str,
    session_id: Option<&str>,
    trust: Trust,
    error: &BackendError,
    evidence: Value,
) -> Envelope {
    let protocol = error.to_protocol_error();
    let mut details = protocol.details.clone().unwrap_or_else(|| json!({}));
    if !details.is_object() {
        details = json!({"detail": details});
    }
    {
        let object = details.as_object_mut().expect("object");
        object.insert("engine".into(), json!(ENGINE_ART));
        object.insert("engine_frozen".into(), json!(false));
        object.insert("trust".into(), json!(trust.as_str()));
        object.insert("evidence_label".into(), json!(EVIDENCE_NO_GUEST));
        object.insert("launch_failure".into(), evidence.clone());
    }
    let classification = evidence
        .get("classification")
        .cloned()
        .unwrap_or(Value::Null);
    let class = classification
        .get("class")
        .and_then(Value::as_str)
        .unwrap_or("unclassified-guest-death");
    let reason = classification
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("the guest died before its first frame");
    let kept = evidence
        .get("kept_path")
        .and_then(Value::as_str)
        .unwrap_or("(not written)");
    let hint = format!(
        "{class}: {reason}. Evidence kept under the session's artifacts: {kept} \
         (session-exit.json, the logd tail, stdout/stderr tails and any native-crash record \
         are listed in launch_failure.evidence_files). This launch produced no first frame; a \
         placeholder is never substituted for it."
    );
    let mut failure = ProtocolError::new(protocol.code, protocol.message.clone())
        .with_details(details)
        .with_hint(hint);
    failure.retryable = protocol.retryable;
    let envelope = Envelope::failure(
        request_id,
        ProtocolBackend::AcosNative,
        Fidelity::ArtReference,
        failure,
        Metrics::wall_ms(0),
    );
    match session_id {
        Some(id) => envelope.with_session_id(id.to_string()),
        None => envelope,
    }
}

/// REL3A §3: the reply for an action whose own settle timed out.
///
/// The action *was* delivered, so the caller keeps the measured delivery facts
/// (`state_changed`, the bound tree, the frame identity, the settle record), but
/// the envelope status is `timeout` with `error.code: TIMEOUT` (error class
/// `infra_timeout`) and `details.reason: "settle_timeout"`. Before this the same
/// reply was `status: pass` with `settle.settled:false`, i.e. a false green for
/// an agent that reads only `status` (F-06 in the v0.3.0 feedback).
fn settle_timeout_envelope(
    request_id: &str,
    id: &str,
    trust: Trust,
    settle: &Value,
    delivered: Value,
) -> Envelope {
    let reason = settle
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("the guest still reported pending UI work")
        .to_string();
    let record = acos_verify::settle::settle_record(settle, 0);
    let error = BackendError::Protocol {
        code: ErrorCode::Timeout,
        detail: format!(
            "the action was delivered but its settle timed out ({reason}); the bound tree/frame \
             is the latest observed state, not a settled one"
        ),
        hint: Some(
            "The input landed in the app; only the settle wait timed out, so this is not a pass. \
             Read `details.delivery` (handled, state_changed, first_change_ms, acks) to see what \
             the input did, call `acos_observe_tree` to re-observe the current screen, or use \
             `settle: \"content\"` for a screen that animates forever and raise `settle_timeout_ms` \
             for a slow app."
                .to_string(),
        ),
        details: Some({
            let first_change_ms = settle
                .get("first_change_ms")
                .cloned()
                .or_else(|| {
                    delivered
                        .get("settle")
                        .and_then(|value| value.get("first_change_ms"))
                        .cloned()
                })
                .unwrap_or(Value::Null);
            json!({
                "reason": "settle_timeout",
                "settle": record,
                "delivery": delivered,
                "handled": delivered.get("handled").cloned().unwrap_or(Value::Null),
                "state_changed": delivered.get("state_changed").cloned().unwrap_or(Value::Null),
                "first_change_ms": first_change_ms,
                "acks": delivered.get("acks").cloned().unwrap_or_else(|| json!([])),
            })
        }),
    };
    let envelope = art_error(request_id, Some(id), trust, &error);
    envelope.with_value_result(delivered)
}

fn art_error(
    request_id: &str,
    session_id: Option<&str>,
    trust: Trust,
    error: &BackendError,
) -> Envelope {
    let protocol = error.to_protocol_error();
    let mut details = protocol.details.clone().unwrap_or_else(|| json!({}));
    if !details.is_object() {
        details = json!({"detail": details});
    }
    {
        let object = details.as_object_mut().expect("object");
        object.insert("engine".into(), json!(ENGINE_ART));
        object.insert("engine_frozen".into(), json!(false));
        object.insert("trust".into(), json!(trust.as_str()));
        object.insert("evidence_label".into(), json!(EVIDENCE_NO_GUEST));
    }
    let task_finished = protocol.code == ErrorCode::NoFreshFrame
        && details
            .get(acos_protocol::TASK_FINISHED_DETAIL)
            .and_then(Value::as_bool)
            == Some(true);
    let is_frame_error = protocol.code == ErrorCode::NoFreshFrame && !task_finished;
    let mut error = ProtocolError::new(protocol.code, protocol.message.clone())
        .with_details(details)
        .with_hint(protocol.hint.clone());
    if !is_frame_error {
        error.retryable = protocol.retryable;
        error.class = protocol.class;
    }
    let envelope = Envelope::failure(
        request_id,
        ProtocolBackend::AcosNative,
        Fidelity::ArtReference,
        error,
        Metrics::wall_ms(0),
    );
    match session_id {
        Some(id) => envelope.with_session_id(id.to_string()),
        None => envelope,
    }
}

/// Rebuild a legacy envelope with the engine/trust/evidence labels injected.
fn relabel_legacy(envelope: Envelope, engine: &str, trust: Trust, frozen: bool) -> Envelope {
    let request_id = envelope.request_id().to_string();
    let metrics = envelope.metrics();
    let session_id = envelope.session_id().map(str::to_string);
    let capabilities = envelope.capabilities_used().to_vec();
    let frame = envelope.frame().cloned();
    let mut labeled = if envelope.ok() {
        let mut result = envelope.result().cloned().unwrap_or_else(|| json!({}));
        label_meta(&mut result, engine, trust, EVIDENCE_NO_GUEST);
        if let Some(object) = result.as_object_mut() {
            object.insert("engine_frozen".into(), json!(frozen));
            if frozen {
                object.insert(
                    "note".into(),
                    json!("the frozen Rust VM produced this reply; it is not real ART"),
                );
            } else if engine == ENGINE_NATIVE_CHILD {
                object.insert(
                    "note".into(),
                    json!("the confined native child produced this reply"),
                );
            }
        }
        Envelope::pass(
            request_id,
            ProtocolBackend::AcosNative,
            envelope.fidelity(),
            metrics,
        )
        .with_value_result(result)
    } else {
        let mut error = envelope
            .error()
            .cloned()
            .unwrap_or_else(|| ProtocolError::new(ErrorCode::Internal, "daemon error"));
        let mut details = error.details.clone().unwrap_or_else(|| json!({}));
        if !details.is_object() {
            details = json!({"detail": details});
        }
        {
            let object = details.as_object_mut().expect("object");
            object.insert("engine".into(), json!(engine));
            object.insert("engine_frozen".into(), json!(frozen));
            object.insert("trust".into(), json!(trust.as_str()));
            object.insert("evidence_label".into(), json!(EVIDENCE_GUEST_ASSERTED));
        }
        error.details = Some(details);
        Envelope::failure(
            request_id,
            ProtocolBackend::AcosNative,
            envelope.fidelity(),
            error,
            metrics,
        )
    };
    if let Some(id) = session_id {
        labeled = labeled.with_session_id(id);
    }
    if let Some(frame) = frame {
        labeled = labeled.with_frame(frame);
    }
    if !capabilities.is_empty() {
        labeled = labeled.with_capabilities(capabilities);
    }
    labeled
}

fn with_result(envelope: Envelope, result: Value) -> Envelope {
    let request_id = envelope.request_id().to_string();
    let metrics = envelope.metrics();
    let mut rebuilt = Envelope::pass(
        request_id,
        ProtocolBackend::AcosNative,
        envelope.fidelity(),
        metrics,
    )
    .with_value_result(result);
    if let Some(id) = envelope.session_id() {
        rebuilt = rebuilt.with_session_id(id.to_string());
    }
    if !envelope.capabilities_used().is_empty() {
        rebuilt = rebuilt.with_capabilities(envelope.capabilities_used().to_vec());
    }
    rebuilt
}

fn trust_arg(args: &Value) -> Trust {
    match args.get("trust").and_then(Value::as_str) {
        Some("untrusted") => Trust::Untrusted,
        _ => Trust::Trusted,
    }
}

fn request_id(args: &Value) -> String {
    args.pointer("/base/request_id")
        .and_then(Value::as_str)
        .unwrap_or("req_daemon")
        .to_string()
}

fn session_id(args: &Value) -> String {
    match args.pointer("/base/session_id").and_then(Value::as_str) {
        Some(id) => id.to_string(),
        None => acos_mcp::session_backend::default_session_id().to_string(),
    }
}

/// Session ids become directory names, so keep them path-safe.
fn sanitize_session_id(id: &str) -> String {
    let cleaned: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('.').to_string();
    if cleaned.is_empty() {
        "session".to_string()
    } else {
        cleaned
    }
}

fn display_override_arg(
    args: &Value,
) -> Result<Option<acos_services::display::DisplayOverride>, BackendError> {
    let invalid = |reason: String, details: Value| BackendError::Protocol {
        code: ErrorCode::InvalidArgument,
        detail: format!("invalid argument `display`: {reason}"),
        hint: Some(
            "Use `display: \"WIDTHxHEIGHT\"` or `\"WIDTHxHEIGHT@DPI[/STATUS[/NAV]]\"`, for example \
             `1125x2436@420`."
                .to_string(),
        ),
        details: Some(details),
    };
    match args.get("display") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(spec)) => match acos_services::display::DisplayOverride::parse_result(spec) {
            Ok(display) => Ok(Some(display)),
            Err(reason) => Err(invalid(
                reason,
                json!({"field": "display", "value": spec}),
            )),
        },
        Some(other) => Err(invalid(
            format!("must be a string spec (got {})", json_kind(other)),
            json!({"field": "display"}),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        idle_kill_seconds_arg, keep_log_record, launch_intent_arg, log_level_rank,
        parse_extra_argument,
    };
    use acos_protocol::LogLevel;
    use serde_json::json;

    /// GL1/MPROC7: an absent key and an explicit JSON `null` both mean "not
    /// provided". A client that serialises `Option<u64>` as `null` (the `acos
    /// launch` CLI did) must not be rejected, and `null` must never be read as
    /// `0` (which would disable the idle kill).
    #[test]
    fn idle_kill_seconds_treats_an_absent_or_null_field_as_not_provided() {
        assert_eq!(idle_kill_seconds_arg(&json!({})), Ok(None));
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": null})),
            Ok(None)
        );
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": 0})),
            Ok(Some(0))
        );
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": 30})),
            Ok(Some(30))
        );
        assert_eq!(
            idle_kill_seconds_arg(&json!({"idle_kill_seconds": 86_400})),
            Ok(Some(86_400))
        );
        // Out of range, a string, a float and a negative all name the value.
        for bad in [json!(86_401), json!("30"), json!(1.5), json!(-1)] {
            let err = idle_kill_seconds_arg(&json!({"idle_kill_seconds": bad}))
                .expect_err("must be rejected");
            assert_eq!(err, bad);
        }
    }

    /// FB6 (5): the default log view is `W` + the app's own package.
    #[test]
    fn default_log_view_drops_framework_info_but_keeps_app_lines_and_warnings() {
        let pkg = Some("dev.acos.fixtures.counter");
        // Framework `I` noise before the app ever spoke.
        assert!(!keep_log_record(
            log_level_rank(LogLevel::Info),
            "SoLoader",
            "libworklets.so found",
            5,
            None,
            pkg
        ));
        // The app's own `I` line names the package: kept in the default view.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Info),
            "AcosCounter",
            "dev.acos.fixtures.counter: onCreate",
            5,
            None,
            pkg
        ));
        // A warning is agent-relevant even when it names nothing.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Warn),
            "ViewRootImpl",
            "sendUserActionEvent() returned",
            5,
            None,
            pkg
        ));
        // An error is kept.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Error),
            "AndroidRuntime",
            "FATAL EXCEPTION",
            5,
            None,
            pkg
        ));
        // `min_priority: "V"` (floor 2) or `all: true` keeps everything, package or not.
        assert!(keep_log_record(
            log_level_rank(LogLevel::Verbose),
            "SoLoader",
            "noise",
            2,
            None,
            pkg
        ));
        // An explicit tag filter is a hard AND filter: nothing else survives it.
        assert!(!keep_log_record(
            log_level_rank(LogLevel::Error),
            "AndroidRuntime",
            "FATAL EXCEPTION",
            5,
            Some("acoscounter"),
            pkg
        ));
        // An explicit `tag` narrows but does not lift the priority floor: an
        // `I`-level record of that tag needs `min_priority: "V"` (floor 2) —
        // which is also what `all: true` selects.
        assert!(!keep_log_record(
            log_level_rank(LogLevel::Info),
            "AcosCounter",
            "onCreate",
            5,
            Some("acoscounter"),
            pkg
        ));
        assert!(keep_log_record(
            log_level_rank(LogLevel::Info),
            "AcosCounter",
            "onCreate",
            2,
            Some("acoscounter"),
            pkg
        ));
    }

    use super::*;

    use acos_protocol::ui::Bounds;

    #[test]
    fn a_stale_launch_token_is_refused_as_session_replaced() {
        let refusal = |args: Value| {
            check_expected_launch_token("r", "s1", Trust::Trusted, "new", "acos_service_ctl", &args)
        };
        assert!(refusal(json!({})).is_none());
        assert!(refusal(json!({"expected_launch_token": "new"})).is_none());
        let envelope = refusal(json!({"expected_launch_token": "old"})).expect("refused");
        let wire = serde_json::to_string(&envelope).expect("serialize");
        assert!(wire.contains("SESSION_REPLACED"), "{wire}");
    }
    fn node(id: &str, text: &str, children: Vec<UiNode>) -> UiNode {
        let mut node = UiNode::new("n0", "android.widget.TextView", Bounds::new(0, 0, 10, 10))
            .with_resource_id(id)
            .with_text(text);
        node.children = children;
        node
    }

    fn tree(nodes: Vec<UiNode>) -> UiTree {
        UiTree::new(
            acos_protocol::FrameMeta::new(1, String::new(), "", 1080, 2400, 420, "", true),
            "dev.acos.fixtures.counter",
            nodes,
        )
    }

    /// REL3C: the launch/observe default is the compact screen, and the full
    /// tree is on disk under the session's artifacts directory.
    #[test]
    fn shaped_tree_defaults_to_the_compact_screen_and_writes_the_full_tree() {
        let mut nodes = Vec::new();
        for i in 0..80 {
            let mut node = node(&format!("row{i}"), &format!("settings row {i}"), Vec::new());
            node.bounds = Bounds::new(0, i * 40, 1080, i * 40 + 36);
            node.visible = true;
            nodes.push(node);
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/acos-serve-reply-tests")
            .join(format!("{}-{}", std::process::id(), 1));
        let shaped = shaped_tree(&dir, &tree(nodes), 2000, &json!({}));
        assert_eq!(shaped.node_count, 80);
        assert!(!shaped.truncated);
        assert!(shaped.complete);
        assert_eq!(shaped.truncated_by, None);
        assert_eq!(shaped.view["compact"], true);
        assert_eq!(shaped.view["nodes"].as_array().unwrap().len(), 40);
        assert_eq!(shaped.view["next_cursor"], 40);
        let path = shaped.tree_path.expect("full tree path");
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["nodes"].as_array().unwrap().len(), 80);
        // The explicit `full` argument restores the old inline tree when it
        // fits the reply cap.
        let full = shaped_tree(
            &dir,
            &tree(vec![node("row0", "settings row 0", Vec::new())]),
            2000,
            &json!({"full": true}),
        );
        assert!(
            full.view.get("compact").is_none(),
            "full mode must not compact"
        );
        assert_eq!(full.view["complete"], true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB1: the live channel's selector precedence, field by field.
    #[test]
    fn live_selectors_prefer_id_then_content_desc_then_text() {
        let (selector, describe) = args_selector(&json!({
            "id": "search", "content_desc": "Search Japanese dictionary", "text": "kayou"
        }))
        .unwrap()
        .expect("a selector");
        assert_eq!(selector.id.as_deref(), Some("search"));
        assert_eq!(describe, json!({"id": "search"}));

        let (selector, describe) =
            args_selector(&json!({"content_desc": "Search Japanese dictionary", "text": "x"}))
                .unwrap()
                .expect("a selector");
        assert!(selector.id.is_none() && selector.text.is_none());
        assert_eq!(
            selector.content_desc.and_then(|t| t.exact).as_deref(),
            Some("Search Japanese dictionary")
        );
        assert_eq!(
            describe,
            json!({"content_desc": "Search Japanese dictionary"})
        );

        let (selector, describe) =
            args_selector(&json!({"text": "kayou", "index": 1})).unwrap().expect("a selector");
        assert_eq!(
            selector.text.and_then(|t| t.exact).as_deref(),
            Some("kayou")
        );
        assert_eq!(selector.index, Some(1), "index is ANDed with the field");
        assert_eq!(describe, json!({"text": "kayou", "index": 1}));

        let (selector, describe) = args_selector(&json!({
            "text": "Continue", "bounds": "[0,60][100,120]"
        }))
        .unwrap()
        .expect("a selector");
        assert_eq!(
            selector.bounds,
            Some(acos_protocol::ui::Bounds::new(0, 60, 100, 120))
        );
        assert_eq!(
            describe,
            json!({"text": "Continue", "bounds": "[0,60][100,120]"})
        );

        let (selector, describe) = args_selector(&json!({"bounds": "[0,60][100,120]"}))
            .unwrap()
            .expect("bounds alone is a selector");
        assert_eq!(
            selector.bounds,
            Some(acos_protocol::ui::Bounds::new(0, 60, 100, 120))
        );
        assert_eq!(describe, json!({"bounds": "[0,60][100,120]"}));

        let (selector, _) = args_selector(&json!({
            "bounds": "[0,60][100,120]", "index": 1
        }))
        .unwrap()
        .expect("bounds and index alone are a selector");
        assert_eq!(selector.index, Some(1));

        assert!(args_selector(&json!({"x": 10, "y": 20})).unwrap().is_none());
        assert!(args_selector(&json!({"bounds": "not-bounds"})).is_err());
        assert!(args_selector(&json!({"bounds": "[1,2,3][4,5]", "index": -1})).is_err());
        assert!(args_selector(&json!({"bounds": "[1,2][3,4]", "index": "one"})).is_err());
    }

    /// FB1: two visible nodes with the same label are refused with both
    /// candidates in `details`, for input and for assertions.
    #[test]
    fn several_live_matches_are_refused_with_their_candidates() {
        let a = node("continue-a", "Continue", vec![]);
        let b = node("continue-b", "Continue", vec![]);
        let both = tree(vec![a, b]);
        let selector = Selector::by_text("Continue");
        let describe = json!({"text": "Continue"});

        let error = resolve_assert_node(&both, &selector, &describe)
            .expect_err("two matches must not resolve silently");
        match error {
            BackendError::Protocol {
                code,
                details,
                hint,
                ..
            } => {
                assert_eq!(code, ErrorCode::AmbiguousSelector);
                let details = details.expect("structured candidates");
                assert_eq!(details["count"], json!(2));
                let candidates = details["candidates"].as_array().expect("candidates");
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0]["resource_id"], json!("continue-a"));
                assert_eq!(candidates[1]["resource_id"], json!("continue-b"));
                assert_eq!(candidates[0]["text"], json!("Continue"));
                assert!(candidates[0]["bounds"].as_str().unwrap().contains("]["));
                assert!(hint.unwrap_or_default().contains("index"));
            }
            other => panic!("expected a structured ambiguous-selector error, got {other:?}"),
        }

        // One match still resolves; `index` picks explicitly.
        let single = tree(vec![node("only", "Continue", vec![])]);
        assert!(resolve_assert_node(&single, &selector, &describe).is_ok());
    }

    /// FB1: the reply's target is the node that received the input, as the tree
    /// shows it; the echo is masked only for a focused password node, or when
    /// the target is unknown, or when the caller forces it.
    fn typing_node(id: &str, focused: bool, password: bool) -> UiNode {
        let mut node = UiNode::new(id, "android.widget.EditText", Bounds::new(0, 0, 10, 10))
            .with_password(password)
            .with_focused(focused);
        node.window = "main".to_string();
        node
    }

    #[test]
    fn focused_search_field_is_echoed_and_named_as_the_target() {
        // Gaten's case: the search field holds focus; an unfocused credential
        // field sits on the same screen. The reply names the search field and
        // echoes the text -- never the credential field.
        let search = typing_node("search", true, false);
        let token = typing_node("token", false, true);
        let screen = tree(vec![search, token]);
        let decision = echo_decision(&screen, false);
        assert!(
            decision.mask_reason.is_none(),
            "a focused non-password field echoes"
        );
        let target = input_target("kayou", &decision);
        assert_eq!(target["text"], json!("kayou"));
        assert!(target.get("text_masked").is_none());
        assert_eq!(target["node"]["id"], json!("search"));
        assert_eq!(target["node"]["password"], json!(false));
    }

    #[test]
    fn focused_password_field_is_masked_and_its_text_withheld() {
        let secret = typing_node("pw", true, true);
        let screen = tree(vec![secret]);
        let decision = echo_decision(&screen, false);
        assert!(decision.mask_reason.is_some());
        let target = input_target("s3cret", &decision);
        assert_eq!(target["text"], json!("*"));
        assert_eq!(target["text_masked"], json!(true));
        assert_eq!(target["chars"], json!(6));
        assert_eq!(target["node"]["id"], json!("pw"));
        assert_eq!(
            target["node"]["text"],
            Value::Null,
            "password text is withheld"
        );
        assert!(!target.to_string().contains("s3cret"));
    }

    #[test]
    fn unknown_target_is_masked_and_names_no_node() {
        // No focused node at all: even a single password field elsewhere is not
        // substituted as the target; the reply withholds the text with the
        // reason "target unknown" and claims no node.
        let lone_password = typing_node("pw", false, true);
        let tree_with_password = tree(vec![lone_password]);
        let decision = echo_decision(&tree_with_password, false);
        let target = input_target("kayou", &decision);
        assert_eq!(target["text_masked"], json!(true));
        assert!(target["reason"]
            .as_str()
            .unwrap()
            .starts_with("target unknown"));
        assert_eq!(target["node"], Value::Null, "no node is claimed");
        assert!(!target.to_string().contains("kayou"));

        let plain_unfocused = typing_node("plain", false, false);
        let plain_tree = tree(vec![plain_unfocused]);
        let decision = echo_decision(&plain_tree, false);
        assert!(
            decision.mask_reason.is_some(),
            "unknown target is masked by default"
        );
    }

    #[test]
    fn mask_true_forces_masking_on_a_focused_plain_field() {
        let search = typing_node("search", true, false);
        let screen = tree(vec![search]);
        let decision = echo_decision(&screen, true);
        let target = input_target("abc", &decision);
        assert_eq!(target["text_masked"], json!(true));
        assert!(target["reason"].as_str().unwrap().starts_with("requested"));
        assert_eq!(target["node"]["id"], json!("search"));
        assert!(mask_requested(&json!({"mask": true})).unwrap());
        assert!(!mask_requested(&json!({"text": "x"})).unwrap());
        assert!(mask_requested(&json!({"mask": "yes"})).is_err());
    }

    #[test]
    fn engine_argument_is_explicit_and_unknown_engines_are_refused() {
        assert_eq!(parse_engine_arg(&json!({})).unwrap(), None);
        assert_eq!(
            parse_engine_arg(&json!({"engine": "art"})).unwrap(),
            Some(Engine::Art)
        );
        assert_eq!(
            parse_engine_arg(&json!({"engine": "rust-vm"})).unwrap(),
            Some(Engine::RustVm)
        );
        let err = parse_engine_arg(&json!({"engine": "artx"})).unwrap_err();
        assert!(err.contains("unknown engine"), "{err}");
        assert!(err.contains("no silent fallback") || err.contains("No silent fallback"));
        assert!(parse_engine_arg(&json!({"engine": 7})).is_err());
        assert_eq!(parse_engine_flag("art").unwrap(), Engine::Art);
        assert_eq!(parse_engine_flag("rust-vm").unwrap(), Engine::RustVm);
        assert!(parse_engine_flag("native").is_err());
    }

    #[test]
    fn tree_json_full_serializes_every_node_and_keeps_guest_truncation() {
        let child = node("count", "1", vec![]);
        let root = node("", "", vec![child]);
        let mut guest_truncated = tree(vec![root]);
        guest_truncated.truncated = true;
        let value = tree_json_full(&guest_truncated);
        assert_eq!(value["truncated"], json!(true));
        assert_eq!(value["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(
            value["nodes"][0]["children"].as_array().unwrap().len(),
            1
        );
        let complete = tree_json_full(&tree(vec![node("inc", "0", vec![])]));
        assert_eq!(complete["truncated"], json!(false));
        assert_eq!(complete["nodes"][0]["resource_id"], json!("inc"));
        assert_eq!(complete["nodes"][0]["bounds"], json!("[0,0][10,10]"));
        assert!(complete["nodes"][0]["children"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    /// FB3: `diff:false` must be the pre-FB3 reply, byte for byte; the diff is
    /// only ever an *added* key after the existing ones. REL3E adds `handled`
    /// and `handled_evidence`, and the byte-exact expectation carries them.
    #[test]
    fn fb3_diff_false_reply_is_byte_identical_and_changes_are_appended() {
        let base = input_reply(
            "tap",
            true,
            true,
            Some(true),
            handled_evidence(&None),
            json!([{"seq": 3, "handled": true, "latency_us": 1200}]),
            json!({"id": "inc"}),
            Some(json!({"mode": "strict", "settled": true})),
        );
        let expected = concat!(
            "{\"accepted\":true,\"acks\":[{\"handled\":true,\"latency_us\":1200,\"seq\":3}],",
            "\"action\":\"tap\",\"handled\":true,",
            "\"handled_evidence\":{\"acked\":0,\"published\":0,\"source\":\"none\"},",
            "\"input_evidence\":\"`handled` is the app window's own ",
            "finishInputEvent(handled) answer (guest-asserted, one ack per InputMessage); ",
            "state_changed is the host's own strict pixel+tree comparison in strict mode, the ",
            "content-signature comparison in content mode (icons/geometry animation excluded), ",
            "and the guest's tree-change verdict in fast mode (a fast frame may be mid-animation)\",",
            "\"settle\":{\"mode\":\"strict\",\"settled\":true},\"state_changed\":true,",
            "\"target\":{\"id\":\"inc\"}}"
        );
        assert_eq!(serde_json::to_string(&base).unwrap(), expected);
        // The diff path only adds one key: strip it and the reply is the same
        // object, byte for byte.
        let mut with_changes = base.clone();
        with_changes["changes"] = json!({"baseline": "none"});
        let serialized = serde_json::to_string(&with_changes).unwrap();
        assert!(
            serialized.contains("\"changes\":{\"baseline\":\"none\"}"),
            "the changes block must be present: {serialized}"
        );
        let mut round_tripped: Value = serde_json::from_str(&serialized).unwrap();
        round_tripped
            .as_object_mut()
            .unwrap()
            .remove("changes")
            .expect("the diff is the only added key");
        assert_eq!(
            serde_json::to_string(&round_tripped).unwrap(),
            expected,
            "removing `changes` must give back the pre-FB3 reply exactly"
        );
    }

    /// REL3E: a tap reply answers "did the app handle it", and the target block
    /// names what the point hit plus the clickable node to tap instead.
    #[test]
    fn rel3e_tap_target_names_the_hit_and_the_clickable_sibling() {
        // The Gaten settings row: a non-clickable label whose clickable switch
        // sits beside it, inside a row that is not clickable either.
        let mut label = UiNode::new(
            "n1",
            "android.widget.TextView",
            Bounds::new(40, 300, 460, 360),
        )
        .with_resource_id("title")
        .with_text("Floating button");
        label.window = "main".into();
        let mut switch = UiNode::new(
            "n2",
            "android.widget.Switch",
            Bounds::new(900, 300, 1040, 360),
        )
        .with_resource_id("toggle")
        .with_text("Floating button");
        switch.clickable = true;
        switch.checked = false;
        switch.window = "main".into();
        let mut row = UiNode::new(
            "n0",
            "android.widget.LinearLayout",
            Bounds::new(0, 296, 1080, 364),
        );
        row.window = "main".into();
        row.children = vec![label, switch];
        let screen = tree(vec![row]);

        let target = acos_protocol::ui::tap_target_json(
            Some(&json!({"text": "Floating button"})),
            None,
            Some(&screen),
            250,
            330,
        );
        assert_eq!(target["selector"], json!({"text": "Floating button"}));
        assert_eq!(target["point"], json!({"x": 250, "y": 330}));
        assert_eq!(target["hit"]["method"], json!("tree-geometry"));
        assert_eq!(target["hit"]["node"]["resource_id"], json!("title"));
        assert_eq!(
            target["hit"]["node"]["class"],
            json!("android.widget.TextView")
        );
        assert_eq!(target["hit"]["node"]["bounds"], json!("[40,300][460,360]"));
        assert_eq!(target["hit"]["clickable"], json!(false));
        assert_eq!(
            target["hit"]["consumer"],
            Value::Null,
            "no ancestor is clickable"
        );
        assert_eq!(target["hit"]["suggest"]["resource_id"], json!("toggle"));
        assert_eq!(target["hit"]["suggest"]["clickable"], json!(true));

        let hint =
            acos_protocol::ui::handling_hint(Some(&target), Some(false), false).expect("a hint");
        assert!(hint.contains("nothing tappable there"), "{hint}");
        assert!(hint.contains("Floating button"), "{hint}");
        assert!(hint.contains("android.widget.Switch"), "{hint}");
        assert!(hint.contains("nearest clickable"), "{hint}");
        assert!(hint.contains("finishInputEvent(handled) = false"), "{hint}");
    }

    /// REL3E: a hit on a clickable control needs no suggestion, and a handled
    /// input with no visible change explains itself.
    #[test]
    fn rel3e_handled_true_with_or_without_a_change() {
        let mut button = UiNode::new("n1", "android.widget.Button", Bounds::new(0, 0, 100, 60))
            .with_resource_id("inc")
            .with_text("Increment");
        button.clickable = true;
        let screen = tree(vec![button]);
        let target = acos_protocol::ui::tap_target_json(None, None, Some(&screen), 50, 30);
        assert_eq!(target["hit"]["node"]["resource_id"], json!("inc"));
        assert_eq!(target["hit"]["clickable"], json!(true));
        assert_eq!(target["hit"]["consumer"]["resource_id"], json!("inc"));
        assert_eq!(target["hit"]["suggest"], Value::Null);
        assert_eq!(
            acos_protocol::ui::handling_hint(Some(&target), Some(true), true),
            None
        );
        let hint =
            acos_protocol::ui::handling_hint(Some(&target), Some(true), false).expect("a hint");
        assert!(hint.contains("consumed the input"), "{hint}");
        assert!(hint.contains("no change"), "{hint}");
    }

    /// REL3E: a missing ack is "unknown", never "not handled"; a point with no
    /// node and no tree is described as such.
    #[test]
    fn rel3e_unknown_handling_is_reported_as_unknown() {
        let hint = acos_protocol::ui::handling_hint(None, None, false).expect("a hint");
        assert!(hint.contains("unknown"), "{hint}");
        assert!(!hint.contains("did NOT consume"), "{hint}");

        let empty = tree(vec![UiNode::new(
            "n0",
            "android.view.View",
            Bounds::new(0, 0, 10, 10),
        )]);
        let target = acos_protocol::ui::tap_target_json(None, None, Some(&empty), 5, 5);
        assert_eq!(target["hit"]["node"]["class"], json!("android.view.View"));
        let hint =
            acos_protocol::ui::handling_hint(Some(&target), Some(false), false).expect("a hint");
        assert!(hint.contains("nothing tappable there"), "{hint}");
        assert!(hint.contains("no clickable node"), "{hint}");

        let no_tree = acos_protocol::ui::tap_target_json(None, None, None, 5, 5);
        assert_eq!(no_tree["hit"]["node"], Value::Null);
        assert_eq!(no_tree["hit"]["clickable"], Value::Null);
        assert!(no_tree["hit"]["note"]
            .as_str()
            .unwrap()
            .contains("no bound tree"));
        let hint =
            acos_protocol::ui::handling_hint(Some(&no_tree), Some(false), false).expect("a hint");
        assert!(hint.contains("no node there"), "{hint}");
    }

    /// REL3E: `target` for a resolved tap carries the node's input fields, and
    /// the delivery evidence counts published vs acked events.
    #[test]
    fn rel3e_reply_carries_handled_and_evidence() {
        let mut button = UiNode::new("n1", "android.widget.Button", Bounds::new(0, 0, 100, 60))
            .with_resource_id("inc")
            .with_text("Increment");
        button.clickable = true;
        button.focused = true;
        button.enabled = false;
        let target = acos_protocol::ui::tap_target_json(
            Some(&json!({"id": "inc"})),
            Some(&button),
            None,
            50,
            30,
        );
        let node = &target["node"];
        assert_eq!(node["id"], json!("n1"));
        assert_eq!(node["class"], json!("android.widget.Button"));
        assert_eq!(node["text"], json!("Increment"));
        assert_eq!(node["content_desc"], json!(""));
        assert_eq!(node["bounds"], json!("[0,0][100,60]"));
        assert_eq!(node["clickable"], json!(true));
        assert_eq!(node["enabled"], json!(false));
        assert_eq!(node["focused"], json!(true));

        let evidence = handled_evidence(&None);
        assert_eq!(evidence["source"], json!("none"));
        assert_eq!(evidence["published"], json!(0));
        assert_eq!(evidence["acked"], json!(0));
    }

    #[test]
    fn diff_defaults_to_the_bounded_summary_and_rejects_unknown_modes() {
        assert_eq!(diff_mode(&json!({})).unwrap(), DiffMode::Summary);
        assert_eq!(diff_mode(&json!({"diff": true})).unwrap(), DiffMode::Full);
        assert_eq!(diff_mode(&json!({"diff": "full"})).unwrap(), DiffMode::Full);
        assert_eq!(
            diff_mode(&json!({"diff": "summary"})).unwrap(),
            DiffMode::Summary
        );
        assert_eq!(diff_mode(&json!({"diff": false})).unwrap(), DiffMode::None);
        let err = diff_mode(&json!({"diff": "no"})).unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        assert!(
            err.to_string().contains("`diff` must be a boolean"),
            "{err}"
        );
    }

    #[test]
    fn verbose_and_include_frame_reject_non_booleans() {
        assert!(!verbose_requested(&json!({})).unwrap());
        assert!(verbose_requested(&json!({"verbose": true})).unwrap());
        assert!(verbose_requested(&json!({"verbose": "yes"})).is_err());
        assert!(include_frame_requested(&json!({})).unwrap());
        assert!(!include_frame_requested(&json!({"include_frame": false})).unwrap());
        assert!(include_frame_requested(&json!({"include_frame": "no"})).is_err());
    }

    #[test]
    fn lean_launch_lists_attached_modules_only_and_drops_verbose_blocks() {
        let modules = vec![
            json!({"id": "core", "profile": "real", "state": "attached", "fidelity": "real",
                   "reason": "x".repeat(400)}),
            json!({"id": "network", "profile": "real", "state": "attached"}),
            json!({"id": "hw.camera", "profile": "off", "state": "off"}),
        ];
        let (attached, off) = attached_modules(&modules);
        assert_eq!(attached.len(), 2);
        assert_eq!(off, 1);
        assert_eq!(attached[0], json!({"id": "core", "profile": "real"}));

        let mut result = json!({
            "modules": modules,
            "settle": {"mode": "strict", "settled": true, "bound": "strict-event",
                       "ack_ms": 2, "first_change_ms": 120, "meaning": "x".repeat(300)},
            "timing": {"total_ms": 12, "note": "x".repeat(100), "input": {"ack_ms": 2}},
            "first_frame": {"traversals": 1, "waited_ms": 4, "settled": true,
                            "bound": "strict-event", "nodes": 4, "placeholder": false,
                            "placeholder_suspect": false, "frame_seq": 1,
                            "frame_number": 1, "frames_advanced": false,
                            "pixels_changed": true, "window_ms": 4},
            "provenance": {"apk": {"path": "/x.apk", "sha256": "ab".repeat(32),
                                   "sha256_12": "abababababab", "size_bytes": 10},
                           "engine": "art", "fidelity": "art-reference", "warnings": []},
            "boot_image": {"boot_image": "x".repeat(200)},
        });
        lean_launch_result(&mut result, false);
        assert_eq!(result["modules"].as_array().unwrap().len(), 2);
        assert_eq!(result["modules_off"], json!(1));
        assert_eq!(result["modules_total"], json!(3));
        assert!(result.get("boot_image").is_none());
        assert!(result["settle"].get("meaning").is_none());
        assert!(result["timing"].get("input").is_none());
        assert!(result["first_frame"].get("window_ms").is_none());
        assert_eq!(
            result["provenance"]["apk"]["sha256_12"],
            json!("abababababab")
        );
        assert!(result["provenance"]["apk"].get("sha256").is_none());

        let mut verbose_result = json!({"modules": modules, "boot_image": {"x": 1}});
        lean_launch_result(&mut verbose_result, true);
        assert_eq!(verbose_result["modules"].as_array().unwrap().len(), 3);
        assert!(verbose_result.get("boot_image").is_some());
    }

    #[test]
    fn lean_art_result_compacts_target_settle_and_timing() {
        let mut result = json!({
            "target": {
                "selector": {"id": "inc"},
                "node": {"id": "n1", "resource_id": "inc", "class": "Button", "text": "Increment",
                         "content_desc": "", "bounds": "[0,0][10,10]", "clickable": true,
                         "enabled": true, "focused": false, "password": false,
                         "scrollable": false, "visible_bounds": "[0,0][10,10]", "window": "main"},
                "point": {"x": 5, "y": 5},
                "hit": {"method": "tree-geometry",
                        "node": {"id": "n1", "resource_id": "inc", "class": "Button",
                                 "text": "Increment", "content_desc": "", "bounds": "[0,0][10,10]",
                                 "clickable": true, "enabled": true, "focused": false,
                                 "password": false, "scrollable": false,
                                 "visible_bounds": "[0,0][10,10]", "window": "main"},
                        "clickable": true, "consumer": null, "suggest": null}
            },
            "settle": {"mode": "strict", "settled": true, "bound": "strict-event",
                       "ack_ms": 2, "first_change_ms": 120, "meaning": "x".repeat(300)},
            "timing": {"total_ms": 12, "note": "x", "input": {"ack_ms": 2}},
        });
        lean_art_result(&mut result, "acos_tap", false);
        assert_eq!(result["target"]["node"]["resource_id"], json!("inc"));
        assert!(result["target"]["node"].get("visible_bounds").is_none());
        assert_eq!(result["target"]["hit"]["clickable"], json!(true));
        assert!(result["settle"].get("meaning").is_none());
        assert_eq!(result["settle"]["reason"], Value::Null);
        assert!(result["timing"].get("input").is_none());
        assert_eq!(result["timing"], json!({"total_ms": 12}));

        let mut verbose_result = json!({
            "target": {"node": {"id": "n1", "visible_bounds": "x"}},
            "settle": {"mode": "strict", "meaning": "kept"},
            "timing": {"total_ms": 1, "input": {"ack_ms": 2}},
        });
        lean_art_result(&mut verbose_result, "acos_tap", true);
        assert_eq!(
            verbose_result["target"]["node"]["visible_bounds"],
            json!("x")
        );
        assert_eq!(verbose_result["settle"]["meaning"], json!("kept"));
        assert_eq!(verbose_result["timing"]["input"]["ack_ms"], json!(2));
    }

    #[test]
    fn lean_text_target_keeps_the_echo_and_compacts_only_the_node() {
        let mut result = json!({
            "target": {
                "text": "Ada",
                "text_masked": false,
                "node": {"id": "n1", "text": "Ada", "visible_bounds": "[0,0][10,10]",
                         "password": false, "scrollable": false},
            },
        });
        lean_art_result(&mut result, "acos_text", false);
        assert_eq!(result["target"]["text"], json!("Ada"));
        assert_eq!(result["target"]["text_masked"], json!(false));
        assert_eq!(result["target"]["node"]["text"], json!("Ada"));
        assert!(result["target"]["node"].get("visible_bounds").is_none());
    }

    #[test]
    fn settle_timeout_envelope_carries_delivery_evidence_and_hint() {
        let settle = json!({
            "mode": "strict",
            "settled": false,
            "bound": "timeout",
            "reason": "newer-store",
            "first_change_ms": 442,
            "pixels_changed": true
        });
        let delivered = json!({
            "action": "tap",
            "accepted": true,
            "handled": true,
            "state_changed": true,
            "acks": [{"seq": 1, "handled": true, "latency_us": 5}],
            "settle": settle
        });
        let envelope = settle_timeout_envelope(
            "req_timeout",
            "s_timeout",
            Trust::Trusted,
            &settle,
            delivered.clone(),
        );
        assert!(!envelope.ok());
        let error = envelope.error().expect("error");
        assert_eq!(error.code, ErrorCode::Timeout);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "settle_timeout");
        assert_eq!(details["delivery"]["handled"], true);
        assert_eq!(details["handled"], true);
        assert_eq!(details["state_changed"], true);
        assert_eq!(details["first_change_ms"], 442);
        assert_eq!(details["acks"][0]["seq"], 1);
        assert_eq!(envelope.result(), Some(&delivered));
        let hint = error.hint.as_str();
        assert!(hint.contains("input landed"), "{hint}");
        assert!(hint.contains("settle: \"content\""), "{hint}");
        assert!(hint.contains("acos_observe_tree"), "{hint}");
    }

    fn budget_tree() -> Value {
        let nodes: Vec<Value> = (0..4)
            .map(|i| {
                json!({
                    "id": format!("n{i}_dev.acos.fixtures.counter:id/id{i}"),
                    "resource_id": format!("dev.acos.fixtures.counter:id/id{i}"),
                    "class": "android.widget.Button",
                    "text": format!("Control {i}"),
                    "content_desc": "",
                    "bounds": format!("[42,{}][1022,{}]", 300 + i * 120, 420 + i * 120),
                    "clickable": true,
                    "visible": true,
                    "window": "main",
                    "package": "dev.acos.fixtures.counter",
                    "enabled": true,
                    "focused": false,
                    "password": false,
                    "scrollable": false,
                    "checked": false,
                    "selected": false,
                })
            })
            .collect();
        json!({
            "compact": true,
            "complete": true,
            "truncated": false,
            "truncated_by": null,
            "guest_truncated": false,
            "max_nodes_truncated": false,
            "max_nodes": 2000,
            "node_count": 4,
            "returned": 4,
            "cursor": 0,
            "next_cursor": null,
            "windows": [],
            "nodes": nodes,
            "note": "compact view: visible text/content_desc nodes in reading order; full tree: /run/user/1000/acos/art-sessions/s_budget-0123456789abcdef/tree/1.json"
        })
    }

    fn budget_settle() -> Value {
        json!({
            "mode": "strict",
            "settled": true,
            "bound": "strict-event",
            "ack_ms": 5,
            "first_change_ms": 120,
            "frame_ms": 606,
            "pixels_changed": true,
            "state_changed": true,
            "meaning": "mode=strict frames are event-settled; ack_ms is publish -> the gesture's own FINISHED, first_change_ms is publish -> the probe sample that differs from the pre-action tree, frame_ms is publish -> the bound C1 store",
            "strict_rule": "event",
        })
    }

    fn budget_timing() -> Value {
        json!({
            "total_ms": 806,
            "note": "total_ms is the whole serve verb; the other fields are measured around the acos-art round trip and the host-side absorb",
            "input": {
                "absorb_ms": 0,
                "ack_ms": 5,
                "bound": "strict-event",
                "first_change_ms": 120,
                "frame_ms": 606,
                "frame_seq_after": 4,
                "frame_seq_before": 2,
                "guest_command_ms": 805,
                "host_recovery_ms": 0,
                "how": "guest_command_ms is the whole tap/key/type_text round trip (guest delivery + its settle window + C1 capture); input_ack_ms is the guest's own delivery ack; absorb_ms is host PNG read + tree parse; settle_estimate_ms is the remainder",
                "input_ack_ms": 5,
                "mode": "strict",
                "recovery_polls": 0,
                "settle_estimate_ms": 800,
                "settled": true,
            }
        })
    }

    fn budget_launch_result() -> Value {
        let modules: Vec<Value> = (0..32)
            .map(|i| {
                json!({
                    "id": if i == 0 { "core".to_string() } else { format!("module.{i}") },
                    "profile": if i == 0 { "real" } else { "off" },
                    "attach": "hot",
                    "state": if i == 0 { "attached" } else { "off" },
                    "fidelity": if i == 0 { "real" } else { "off" },
                    "reason": "x".repeat(300),
                    "details": {"services": 24, "note": "y".repeat(200)},
                })
            })
            .collect();
        let mut result = json!({
            "session_id": "s_budget",
            "session_token": "0123456789abcdef",
            "launched": true,
            "relaunch": false,
            "reused_live_session": false,
            "restarted_finished_task": false,
            "data_preserved": false,
            "replaced_guest": null,
            "activity": "dev.acos.fixtures.counter/.MainActivity",
            "apk": "/home/Qui/Projects/acos/fixtures/build/apps/counter.apk",
            "artifacts_dir": "/run/user/1000/acos/art-sessions/s_budget-0123456789abcdef",
            "stage_reached": "first_frame",
            "isolation": "fresh-guest-process",
            "tree": budget_tree(),
        });
        result["tree_shaped"] = json!(true);
        result["tree_max_nodes"] = json!(2000);
        result["tree_node_count"] = json!(4);
        result["tree_truncated"] = json!(false);
        result["tree_complete"] = json!(true);
        result["tree_truncated_by"] = Value::Null;
        result["tree_guest_truncated"] = json!(false);
        result["tree_max_nodes_truncated"] = json!(false);
        result["tree_path"] = json!("/run/user/1000/acos/art-sessions/s_budget-0123456789abcdef/tree/1.json");
        result["tree_next_cursor"] = Value::Null;
        result["events"] = json!([]);
        result["boot_ms"] = json!(3);
        result["ms_basis"] = json!("observed_at_ready");
        result["stages"] = json!([
            {"stage": "process", "ok": true, "status": "ok", "ms": 3},
            {"stage": "activity_resumed", "ok": true, "status": "ok", "ms": 3},
            {"stage": "first_frame", "ok": true, "status": "ok", "ms": 3}
        ]);
        result["provenance"] = json!({
            "apk": {"path": "/home/Qui/Projects/acos/fixtures/build/apps/counter.apk",
                    "sha256": "ab".repeat(32), "sha256_12": "abababababab", "size_bytes": 12756},
            "engine": "art",
            "fidelity": "art-reference",
            "warnings": [],
            "rule": "x".repeat(120),
        });
        result["animations"] = json!("on");
        result["theme"] = json!("light");
        result["insets"] = json!("carve");
        result["modules"] = json!(modules);
        result["extra_apks"] = json!([]);
        result["boot_image"] = json!({"boot_image": "z".repeat(120), "cache": "hit"});
        result["frame"] = json!({"frame_seq": 1, "md5": "", "captured_at": "2026-01-01T00:00:00Z",
                                 "buffer_generation": 1, "frame_number": 1, "pixels": false,
                                 "identity": "C1 buffer metadata (no pixel copy)"});
        result["last_frame_seq"] = json!(1);
        result["settle"] = budget_settle();
        result["first_frame"] = json!({"traversals": 1, "waited_ms": 4, "event_waits": 0,
                                       "settled": true, "bound": "strict-event", "nodes": 4,
                                       "placeholder": false, "placeholder_suspect": false,
                                       "budget_ms": 3000, "frame_seq": 1, "frame_number": 1,
                                       "frames": 1, "frames_advanced": false,
                                       "pixels_compared": false, "pixels_changed": false,
                                       "window_ms": 3000, "window_spent": false});
        result["timing"] = json!({"total_ms": 350, "note": "total_ms is the whole serve verb; the other fields are measured around the acos-art round trip and the host-side absorb"});
        result["engine"] = json!("art");
        result["engine_frozen"] = json!(false);
        result["trust"] = json!("trusted");
        result["evidence_label"] = json!("host-pixel");
        result["evidence"] = json!({"frame": "host-observed", "tree": "guest-asserted",
                                    "logs": "guest-asserted", "input_acks": "guest-asserted",
                                    "state_change": "host-observed"});
        result
    }

    fn budget_tap_result() -> Value {
        let mut button = UiNode::new(
            "n4_dev.acos.fixtures.counter:id/inc",
            "android.widget.Button",
            Bounds::new(42, 368, 273, 494),
        )
        .with_resource_id("dev.acos.fixtures.counter:id/inc")
        .with_text("Increment");
        button.clickable = true;
        button.window = "main".into();
        let target = acos_protocol::ui::tap_target_json(
            Some(&json!({"id": "inc"})),
            Some(&button),
            None,
            157,
            431,
        );
        let changes = acos_protocol::TreeChanges::none(Default::default(), "Main").summary(0, 0);
        json!({
            "action": "tap",
            "accepted": true,
            "state_changed": true,
            "handled": true,
            "handled_evidence": {"source": "guest", "published": 2, "acked": 2, "unhandled": []},
            "acks": [{"seq": 1, "handled": true, "latency_us": 5}],
            "target": target,
            "settle": budget_settle(),
            "input_evidence": "`handled` is the app window's own finishInputEvent(handled) answer (guest-asserted, one ack per InputMessage); state_changed is the host's own strict pixel+tree comparison in strict mode, the content-signature comparison in content mode (icons/geometry animation excluded), and the guest's tree-change verdict in fast mode (a fast frame may be mid-animation)",
            "changes": changes,
            "timing": budget_timing(),
            "session_id": "s_budget",
            "animations": "on",
            "theme": "light",
            "insets": "carve",
            "engine": "art",
            "engine_frozen": false,
            "trust": "trusted",
            "evidence_label": "host-pixel",
            "evidence": {"frame": "host-observed", "tree": "guest-asserted",
                         "logs": "guest-asserted", "input_acks": "guest-asserted",
                         "state_change": "host-observed"},
            "modules_summary": {"attached": [{"id": "core", "profile": "real"}], "total": 32},
            "extra_apks": [],
            "frame": {"frame_seq": 4, "md5": "", "captured_at": "2026-01-01T00:00:00Z",
                      "buffer_generation": 4, "frame_number": 4, "pixels": false,
                      "identity": "C1 buffer metadata (no pixel copy)"},
            "last_frame_seq": 4,
        })
    }

    fn budget_observe_result() -> Value {
        json!({
            "package": "dev.acos.fixtures.counter",
            "activity": "dev.acos.fixtures.counter/.MainActivity",
            "display": {"w": 1080, "h": 2400},
            "stage_reached": "first_frame",
            "windows": 1,
            "truncated": false,
            "tree_complete": true,
            "tree_truncated_by": null,
            "tree_guest_truncated": false,
            "tree_max_nodes_truncated": false,
            "max_nodes": 2000,
            "node_count": 4,
            "tree": budget_tree(),
            "tree_shaped": true,
            "tree_path": "/run/user/1000/acos/art-sessions/s_budget-0123456789abcdef/tree/1.json",
            "tree_next_cursor": null,
            "settle": budget_settle(),
            "timing": {"total_ms": 180, "note": "x".repeat(120), "read": {"traverse_ms": 40}},
            "session_id": "s_budget",
            "animations": "on",
            "theme": "light",
            "insets": "carve",
            "engine": "art",
            "engine_frozen": false,
            "trust": "trusted",
            "evidence_label": "guest-asserted",
            "evidence": {"frame": "host-observed", "tree": "guest-asserted",
                         "logs": "guest-asserted", "input_acks": "guest-asserted",
                         "state_change": "host-observed"},
            "modules_summary": {"attached": [{"id": "core", "profile": "real"}], "total": 32},
            "extra_apks": [],
            "frame": {"frame_seq": 1, "md5": "", "captured_at": "2026-01-01T00:00:00Z",
                      "buffer_generation": 1, "frame_number": 1, "pixels": false,
                      "identity": "C1 buffer metadata (no pixel copy)"},
            "last_frame_seq": 1,
        })
    }

    fn envelope_bytes(result: Value) -> usize {
        let envelope = Envelope::pass(
            "req_budget",
            ProtocolBackend::AcosNative,
            Fidelity::ArtReference,
            Metrics::wall_ms(1),
        )
        .with_session_id("s_budget".to_string())
        .with_value_result(result);
        serde_json::to_string(&envelope).unwrap().len()
    }

    #[test]
    fn default_launch_observe_and_tap_envelopes_fit_the_byte_budgets() {
        let mut launch = budget_launch_result();
        lean_launch_result(&mut launch, false);
        let launch_bytes = envelope_bytes(launch);
        assert!(
            launch_bytes < 4096,
            "default counter-shaped launch envelope is {launch_bytes} bytes"
        );

        let mut observe = budget_observe_result();
        lean_art_result(&mut observe, "acos_observe_tree", false);
        let observe_bytes = envelope_bytes(observe);
        assert!(
            observe_bytes < 8192,
            "default counter-shaped observe_tree envelope is {observe_bytes} bytes"
        );

        let mut tap = budget_tap_result();
        lean_art_result(&mut tap, "acos_tap", false);
        let tap_bytes = envelope_bytes(tap);
        assert!(
            tap_bytes < 6144,
            "default counter-shaped tap envelope is {tap_bytes} bytes"
        );
    }

    #[test]
    fn unsettled_observe_keeps_the_full_settle_diagnostics() {
        let mut result = budget_observe_result();
        result["settle"] = json!({
            "mode": "strict",
            "settled": false,
            "bound": "timeout",
            "reason": "newer-store",
            "pending": {"views": 2, "messages": 1},
            "stall_pending_ms": 442,
            "stale_samples": [{"seq": 1, "age_ms": 900}],
            "anim_callbacks": 3,
            "meaning": "strict settle could not prove a quiet window",
            "waited_ms": 3000,
        });
        lean_art_result(&mut result, "acos_observe_tree", false);
        assert_eq!(result["settle"]["settled"], json!(false));
        assert_eq!(result["settle"]["reason"], json!("newer-store"));
        assert!(result["settle"]["meaning"].is_string());
        assert!(result["settle"]["pending"].is_object());
        assert_eq!(result["settle"]["stall_pending_ms"], json!(442));
        assert!(result["settle"]["stale_samples"].is_array());
        assert_eq!(result["settle"]["anim_callbacks"], json!(3));
        assert!(result["settle"]["waited_ms"].is_number());
    }

    #[test]
    fn unsettled_and_placeholder_launches_keep_full_failure_diagnostics() {
        let mut unsettled = budget_launch_result();
        unsettled["settle"] = json!({
            "mode": "strict",
            "settled": false,
            "bound": "timeout",
            "reason": "newer-store",
            "meaning": "strict settle could not prove a quiet window",
            "pending": {"views": 2},
            "stall_pending_ms": 442,
            "stale_samples": [{"seq": 1}],
            "anim_callbacks": 3,
        });
        unsettled["first_frame"]["settled"] = json!(false);
        lean_launch_result(&mut unsettled, false);
        assert_eq!(unsettled["modules"].as_array().unwrap().len(), 32);
        assert!(unsettled.get("modules_off").is_none());
        assert!(unsettled.get("boot_image").is_some());
        assert!(unsettled.get("evidence").is_some());
        assert!(unsettled["settle"]["meaning"].is_string());
        assert!(unsettled["settle"]["pending"].is_object());
        assert_eq!(unsettled["settle"]["stall_pending_ms"], json!(442));
        assert!(unsettled["settle"]["stale_samples"].is_array());
        assert_eq!(unsettled["settle"]["anim_callbacks"], json!(3));
        assert_eq!(unsettled["first_frame"]["window_ms"], json!(3000));

        let mut placeholder = budget_launch_result();
        placeholder["first_frame"]["placeholder"] = json!(true);
        placeholder["settle"]["settled"] = json!(true);
        lean_launch_result(&mut placeholder, false);
        assert_eq!(placeholder["modules"].as_array().unwrap().len(), 32);
        assert!(placeholder.get("modules_off").is_none());
        assert!(placeholder.get("boot_image").is_some());
        assert!(placeholder["first_frame"]["placeholder"].is_boolean());
        assert!(placeholder["settle"]["meaning"].is_string());
    }

    #[test]
    fn frozen_label_and_default_engine_are_distinct_strings() {
        // The gate W50 exists for: a caller can tell the frozen Rust VM apart
        // from real ART in every reply.
        assert_eq!(ENGINE_ART, "art");
        assert_eq!(ENGINE_RUST_VM, "rust-vm, frozen");
        assert_ne!(ENGINE_ART, ENGINE_RUST_VM);
    }

    #[test]
    fn session_ids_are_path_safe() {
        assert_eq!(sanitize_session_id("s_w50_counter"), "s_w50_counter");
        assert_eq!(sanitize_session_id("../../etc/passwd"), "_.._etc_passwd");
        assert!(!sanitize_session_id("../../etc/passwd").contains('/'));
        assert!(!sanitize_session_id("../..").contains('/'));
        assert_eq!(sanitize_session_id(""), "session");
    }

    #[test]
    fn labels_are_written_into_results_and_errors() {
        let mut result = json!({"ok": true});
        label_meta(
            &mut result,
            ENGINE_RUST_VM,
            Trust::Untrusted,
            EVIDENCE_NO_GUEST,
        );
        assert_eq!(result["engine"], json!(ENGINE_RUST_VM));
        assert_eq!(result["engine_frozen"], json!(true));
        assert_eq!(result["trust"], json!("untrusted"));
        assert_eq!(result["evidence"]["tree"], json!("guest-asserted"));

        let failure = art_failure(
            "req",
            Some("s"),
            Trust::Trusted,
            ErrorCode::UnsupportedBackend,
            "no swipe",
            json!({"verb": "acos_swipe"}),
        );
        assert!(!failure.ok());
        let details = failure.error().unwrap().details.clone().unwrap();
        assert_eq!(details["engine"], json!(ENGINE_ART));
        assert_eq!(details["trust"], json!("trusted"));
        assert_eq!(details["verb"], json!("acos_swipe"));
    }

    /// P9: launch/reset bind with P1's vocabulary, are pixel-free by default,
    /// and refuse the one combination that would let a mid-animation frame back
    /// a pixel claim.
    fn fb2_scratch(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/fb2-tests");
        let dir = root.join(format!(
            "{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // `CARGO_MANIFEST_DIR/../..` keeps `..` components, which compare
        // component-wise against a canonicalized reply path; resolve it once.
        std::fs::canonicalize(&dir).unwrap_or(dir)
    }

    /// FB2: `screenshot: true` writes the frame's (already compressed) PNG under
    /// the session's artifacts and reports an absolute path, the pixel geometry
    /// and `display_origin`.
    #[test]
    fn a_screenshot_request_writes_a_png_and_reports_its_geometry() {
        let dir = fb2_scratch("shotz");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let mut result = json!({"node_count": 9});
        write_screenshot(
            &artifacts,
            &[],
            None,
            "acos_observe_tree",
            (&source, 7, "m7", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 128),
            &mut result,
        )
        .expect("the screenshot is written");
        let shot = &result["screenshot"];
        let path = std::path::Path::new(shot["path"].as_str().unwrap());
        assert!(
            path.is_absolute(),
            "the reply names an absolute path: {shot}"
        );
        assert_eq!(
            path.file_name().unwrap(),
            "observe_tree-7.png",
            "the default name carries the verb and the frame sequence: {shot}"
        );
        assert!(
            path.starts_with(&artifacts),
            "the default destination is the session's own artifacts dir: {shot}"
        );
        assert_eq!(
            std::fs::read(path).unwrap(),
            crate::engine::fake::TINY_PNG,
            "the PNG is copied byte for byte (never re-encoded)"
        );
        assert_eq!(shot["format"], json!("png"));
        assert_eq!(shot["frame_seq"], json!(7));
        assert_eq!(shot["md5"], json!("m7"));
        assert_eq!(shot["bytes"], json!(crate::engine::fake::TINY_PNG.len()));
        assert_eq!(shot["display_size"], json!([1080, 2400]));
        assert_eq!(
            shot["display_origin"],
            json!([0, 128]),
            "the reply carries the offset between PNG pixels and tree bounds"
        );
        // The pixel size comes from the PNG's own IHDR, not from the display.
        let (w, h) = png_pixel_size(path).expect("a real PNG header");
        assert_eq!(shot["width"], json!(w));
        assert_eq!(shot["height"], json!(h));
        assert!(
            shot["note"].as_str().unwrap().contains("display_origin"),
            "{shot}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB2/FB2c: an explicit path is honoured (the CLI's `--screenshot <path>`
    /// form) and made absolute; a **relative** path resolves against the
    /// session's artifacts directory, never the daemon's cwd.
    #[test]
    fn a_screenshot_path_argument_is_honoured_and_made_absolute() {
        let dir = fb2_scratch("path");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();
        let dest = artifacts.join("out/agent.png");
        let mut result = json!({});
        write_screenshot(
            &artifacts,
            &[],
            Some(PathBuf::from("out/agent.png")),
            "acos_observe",
            (&source, 3, "m3", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 0),
            &mut result,
        )
        .unwrap();
        assert_eq!(
            result["screenshot"]["path"],
            json!(std::fs::canonicalize(&dest).unwrap().display().to_string())
        );
        assert!(
            dest.is_file(),
            "a relative path lands under the artifacts dir"
        );
        // An absolute path inside an allowed workspace root or OS temp dir is
        // also permitted.
        let workspace = dir.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        let ws_dest = workspace.join("sub/ws.png");
        let mut ws_result = json!({});
        write_screenshot(
            &artifacts,
            std::slice::from_ref(&workspace),
            Some(ws_dest.clone()),
            "acos_observe",
            (&source, 4, "m4", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 0),
            &mut ws_result,
        )
        .unwrap();
        assert!(ws_dest.is_file(), "allowed workspace root should succeed");

        let tmp_dest = std::env::temp_dir()
            .join(format!("acos-shot-tmp-{}", std::process::id()))
            .join("capture.png");
        let mut tmp_result = json!({});
        write_screenshot(
            &artifacts,
            &[],
            Some(tmp_dest.clone()),
            "acos_observe",
            (&source, 5, "m5", crate::engine::fake::TINY_PNG.len() as u64),
            (1080, 2400),
            (0, 0),
            &mut tmp_result,
        )
        .unwrap();
        assert!(tmp_dest.is_file(), "temp dir destination should succeed");
        let _ = std::fs::remove_dir_all(tmp_dest.parent().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_screenshot_path_strips_one_level_of_literal_quotes() {
        assert_eq!(screenshot_path("\"quoted.png\"").unwrap(), "quoted.png");
        assert_eq!(screenshot_path(" 'quoted.png' ").unwrap(), "quoted.png");
        assert_eq!(screenshot_path("relshot.png").unwrap(), "relshot.png");
        assert_eq!(screenshot_path("\"\"x.png\"\"").unwrap(), "\"x.png\"");
        assert!(screenshot_path("\"unbalanced.png").is_err());
        assert!(screenshot_path("unbalanced.png\"").is_err());
        assert!(screenshot_path("\"\"").is_err());
        match screenshot_request(&json!({"screenshot": "\"quoted.png\""})).unwrap() {
            ScreenshotRequest::Path(path) => assert_eq!(path, PathBuf::from("quoted.png")),
            other => panic!("expected a path request, got {other:?}"),
        }
    }

    /// FB2c item 5: the screenshot destination is caller input, so it is confined
    /// to safe allowed roots: `..`, an absolute path outside them, a symlink that
    /// leaves them and the frame artifact itself are all refused, and a refusal
    /// writes nothing.
    #[test]
    fn a_screenshot_destination_cannot_leave_the_session_artifacts() {
        let dir = fb2_scratch("confine");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(artifacts.join("screenshots")).unwrap();
        // A controlled temp root: `outside.png` and the symlink target below
        // sit outside the artifacts dir, every allowed root *and* the temp
        // root, even when this checkout itself lives under `/tmp`.
        let fake_temp = dir.join("fake-temp");
        std::fs::create_dir_all(&fake_temp).unwrap();
        let attempt = |dest: Option<PathBuf>| {
            let mut result = json!({});
            write_screenshot_with_temp_root(
                &artifacts,
                &[],
                dest,
                "acos_observe",
                (&source, 3, "m3", crate::engine::fake::TINY_PNG.len() as u64),
                (1080, 2400),
                (0, 0),
                &mut result,
                &fake_temp,
            )
        };
        for (why, dest) in [
            ("a `..` component", PathBuf::from("../../../escape.png")),
            ("an absolute path outside", dir.join("outside.png")),
            (
                "a `..` even when it lands inside",
                PathBuf::from("screenshots/../x.png")
                    .join("..")
                    .join("y.png"),
            ),
        ] {
            let error = attempt(Some(dest)).expect_err(why);
            match error {
                BackendError::Error { code, detail } => {
                    assert_eq!(code, ErrorCode::InvalidArgument, "{why}: {detail}");
                    assert!(detail.contains("artifacts directory"), "{why}: {detail}");
                }
                other => panic!("{why}: expected an argument error, got {other:?}"),
            }
        }
        // A symlink inside the artifacts dir that points outside it.
        let link = artifacts.join("screenshots/escape.png");
        std::os::unix::fs::symlink(dir.join("target-dir"), &link).unwrap();
        std::fs::create_dir_all(dir.join("target-dir")).unwrap();
        let error = attempt(Some(PathBuf::from("screenshots/escape.png/x.png")))
            .expect_err("a symlink out of the directory is refused");
        assert!(matches!(error, BackendError::Error { .. }), "{error:?}");
        assert!(
            !dir.join("target-dir/x.png").exists(),
            "nothing may be created through the symlink"
        );
        // The frame artifact itself: copying it onto itself truncates it to 0.
        let error = attempt(Some(source.clone())).expect_err("the source is refused");
        assert!(matches!(error, BackendError::Error { .. }), "{error:?}");
        assert_eq!(
            std::fs::read(&source).unwrap(),
            crate::engine::fake::TINY_PNG,
            "the frame artifact is untouched"
        );
        // Nothing was created outside the artifacts dir by any refusal.
        assert!(!dir.join("escape.png").exists());
        assert!(!dir.join("outside.png").exists());
        // ... and the controlled temp root itself is still a permitted root.
        let inside_temp = fake_temp.join("ok.png");
        attempt(Some(inside_temp.clone())).expect("the temp root is permitted");
        assert!(inside_temp.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// CWE-367: the leaf is opened `O_NOFOLLOW` relative to the verified parent
    /// descriptor, so a symlink that appears at the destination after
    /// confinement is refused instead of followed, while a regular file is
    /// overwritten in place on repeated captures.
    #[test]
    fn a_screenshot_write_refuses_a_symlink_leaf_atomically() {
        let dir = fb2_scratch("nofollow");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let roots = vec![std::fs::canonicalize(&dir).unwrap()];
        let dest = roots[0].join("shot.png");
        // Repeated overwrites of a regular file succeed.
        for _ in 0..2 {
            let (w, h) = copy_screenshot_no_follow(&source, &dest, &roots).expect("regular file");
            assert_eq!((w, h), png_pixel_size(&source).expect("a real PNG header"));
            assert_eq!(std::fs::read(&dest).unwrap(), crate::engine::fake::TINY_PNG);
        }
        // A symlink swapped in at the leaf (the race window) is refused.
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"precious").unwrap();
        let link = roots[0].join("swapped.png");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        let error = copy_screenshot_no_follow(&source, &link, &roots).expect_err("symlink leaf");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert_eq!(
            std::fs::read(&victim).unwrap(),
            b"precious",
            "never followed"
        );
        // A parent outside the permitted roots is refused by its opened path.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let narrow = vec![std::fs::canonicalize(&source).unwrap()];
        let error = copy_screenshot_no_follow(&source, &other.join("x.png"), &narrow)
            .expect_err("outside roots");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert!(!other.join("x.png").exists());
        // The source itself is refused through its inode, untouched.
        let error = copy_screenshot_no_follow(&source, &roots[0].join("frame.png"), &roots)
            .expect_err("source");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput, "{error}");
        assert_eq!(
            std::fs::read(&source).unwrap(),
            crate::engine::fake::TINY_PNG
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `png: true` — the documented shorthand (MCP `acos_observe {png: true}`,
    /// docs/AGENT_API.md, `tools/art-runtime/agent_loop.py`) — asks for this
    /// frame's PNG. On the ART daemon it means `screenshot: true` unless a
    /// destination is named; before this it was read by nobody on this route, so
    /// a documented, accepted argument quietly produced no file.
    #[test]
    fn png_true_writes_the_frame_and_a_named_destination_wins() {
        assert_eq!(
            png_shorthand(ScreenshotRequest::None, &json!({"png": true})),
            ScreenshotRequest::Default
        );
        assert_eq!(
            png_shorthand(
                ScreenshotRequest::Path(PathBuf::from("out/x.png")),
                &json!({"png": true, "screenshot": "out/x.png"})
            ),
            ScreenshotRequest::Path(PathBuf::from("out/x.png"))
        );
        assert_eq!(
            png_shorthand(ScreenshotRequest::None, &json!({"png": false})),
            ScreenshotRequest::None
        );
        assert_eq!(
            png_shorthand(ScreenshotRequest::None, &json!({})),
            ScreenshotRequest::None
        );
    }

    #[test]
    fn the_screenshot_argument_is_true_or_a_path_and_nothing_else() {
        assert_eq!(
            screenshot_request(&json!({})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": false})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": true})).unwrap(),
            ScreenshotRequest::Default
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": "out/x.png"})).unwrap(),
            ScreenshotRequest::Path(PathBuf::from("out/x.png"))
        );
        // A value the verb cannot honour is an argument error, never a silent
        // no-op (the reported bug: no file, no error, no screenshot field).
        let err = screenshot_request(&json!({"screenshot": 7})).unwrap_err();
        match err {
            BackendError::Error { code, detail } => {
                assert_eq!(code, ErrorCode::InvalidArgument);
                assert!(detail.contains("`screenshot` must be"), "{detail}");
            }
            other => panic!("expected an argument error, got {other:?}"),
        }
        let err = screenshot_request(&json!({"screenshot": ""})).unwrap_err();
        assert!(matches!(err, BackendError::Error { .. }));
    }

    /// FB2: a placeholder/no-pixel frame is a structured `NO_FRESH_FRAME`, not an
    /// empty success.
    #[test]
    fn a_placeholder_frame_has_no_screenshot_to_give() {
        let err = placeholder_screenshot_error("acos_observe_tree");
        match err {
            BackendError::Error { code, detail } => {
                assert_eq!(code, ErrorCode::NoFreshFrame);
                assert_eq!(code.as_str(), "NO_FRESH_FRAME");
                assert!(detail.contains("placeholder"), "{detail}");
                assert!(detail.contains("acos_observe_tree"), "{detail}");
            }
            other => panic!("expected NO_FRESH_FRAME, got {other:?}"),
        }
    }

    /// The serve reply keeps the engine's own class and retryability for a
    /// `NO_FRESH_FRAME` that follows an input removing the app's last window,
    /// and keeps the code's defaults for every other missing frame.
    #[test]
    fn the_serve_reply_keeps_the_task_finished_classification() {
        use acos_protocol::error::ErrorClass;
        let finished = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "acos-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: Some(json!({"task_finished": true})),
        };
        let envelope = art_error("r1", Some("s1"), Trust::Trusted, &finished);
        let error = envelope.error().expect("an error envelope");
        assert_eq!(error.code, ErrorCode::NoFreshFrame);
        assert_eq!(error.class, ErrorClass::Assertion);
        assert!(!error.retryable);
        assert_eq!(error.hint, acos_protocol::NO_FRAME_TASK_FINISHED_HINT);

        let plain = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "acos-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: None,
        };
        let envelope = art_error("r2", Some("s1"), Trust::Trusted, &plain);
        let error = envelope.error().expect("an error envelope");
        assert_eq!(error.class, ErrorClass::InfraTimeout);
        assert!(error.retryable);
    }

    /// FB2: a launch that reached only the window skeleton is `blocked` with
    /// reason `placeholder-content` — never `pass` / `first_frame`.
    fn placeholder_report(nodes: usize, placeholder: bool) -> crate::engine::art::FirstFrameReport {
        crate::engine::art::FirstFrameReport {
            traversals: 2,
            waited_ms: 5003,
            event_waits: 1,
            settled: true,
            bound: Some("strict-event".to_string()),
            nodes,
            placeholder,
            suspect: false,
            frame_seq: Some(7),
            frame_number: Some(1),
            frames: 2,
            frames_advanced: false,
            pixels_compared: true,
            pixels_changed: false,
            budget_ms: 5000,
            window_ms: 5000,
            window_spent: true,
        }
    }

    #[test]
    fn a_placeholder_launch_is_blocked_not_a_pass() {
        let error = placeholder_launch_error(
            "s_gaten",
            &placeholder_report(9, true),
            Some(1),
            Some("E SoLoader: couldn't find libworklets.so".to_string()),
        );
        let envelope = Envelope::failure(
            "req_fb2",
            ProtocolBackend::AcosNative,
            Fidelity::ArtReference,
            error.clone(),
            Metrics::wall_ms(0),
        );
        assert!(
            !envelope.status().is_pass(),
            "a placeholder is never a pass"
        );
        assert_eq!(envelope.status(), acos_protocol::Status::Blocked);
        assert_eq!(error.code, ErrorCode::PlaceholderContent);
        assert_eq!(error.code.as_str(), "PLACEHOLDER_CONTENT");
        assert_eq!(
            error.details.as_ref().unwrap()["reason"],
            json!("placeholder-content")
        );
        assert_eq!(error.details.as_ref().unwrap()["nodes"], json!(9));
        assert_eq!(error.details.as_ref().unwrap()["frame_number"], json!(1));
        assert_eq!(
            error.details.as_ref().unwrap()["session_id"],
            json!("s_gaten")
        );
        // The hint carries the log line that names the cause, so an agent does
        // not have to guess why the content never mounted.
        let hint = error.hint.clone();
        assert!(
            hint.contains("libworklets.so"),
            "the hint quotes the explaining log line: {hint}"
        );
        assert!(hint.contains("acos_inspect"), "{hint}");
        assert!(
            error.message.contains("placeholder-content"),
            "the message names the reason: {}",
            error.message
        );
        // FB2c: the budget and its env knob are named, and the frame number is
        // quoted as a *measured* fact, never asserted as "did not advance" when
        // nothing measured it.
        assert!(
            error.message.contains("ACOS_ART_FIRST_FRAME_MS=5000"),
            "the message names the budget it spent: {}",
            error.message
        );
        assert!(
            error.message.contains("frame_number stayed 1"),
            "a measured frame number is quoted: {}",
            error.message
        );
        assert!(
            error.hint.contains("ACOS_ART_FIRST_FRAME_MS"),
            "the hint says a longer timeout cannot help: {}",
            error.hint
        );

        // The same facts with no explaining log line still name the reason and
        // point at the log, never at a guessed cause.
        let bare = placeholder_launch_error("s_x", &placeholder_report(9, true), None, None);
        assert_eq!(bare.code, ErrorCode::PlaceholderContent);
        assert!(bare.hint.contains("acos_logs"), "{}", bare.hint);
        assert_eq!(
            bare.details.as_ref().unwrap().get("log_hint"),
            None,
            "no guessed cause"
        );
        // A report that never measured a frame number says so instead of
        // claiming it did not advance.
        let mut unmeasured = placeholder_report(9, true);
        unmeasured.frame_number = None;
        let unmeasured = placeholder_launch_error("s_y", &unmeasured, None, None);
        assert!(
            !unmeasured.message.contains("did not advance"),
            "an unmeasured frame number is never asserted: {}",
            unmeasured.message
        );
    }

    #[test]
    fn the_placeholder_hint_line_prefers_the_missing_native_library() {
        let lines = vec![
            "I SoLoader: libappmodules.so not found on /data/app/lib/x86_64".to_string(),
            "E SoLoader: couldn't find libworklets.so".to_string(),
            r#"E SoLoader: java.lang.UnsatisfiedLinkError: dlopen failed: library "libworklets.so" not found"#
                .to_string(),
            "E unknown: FATAL EXCEPTION: mqt_native_modules".to_string(),
        ];
        assert_eq!(
            placeholder_hint_line(&lines).as_deref(),
            Some(
                r#"E SoLoader: java.lang.UnsatisfiedLinkError: dlopen failed: library "libworklets.so" not found"#
            )
        );
        // A SoLoader "couldn't find" line is next, then a fatal runtime line,
        // then any error-level line, then nothing.
        let without_symbol = [lines[1].clone(), lines[3].clone()];
        assert_eq!(
            placeholder_hint_line(&without_symbol).as_deref(),
            Some("E SoLoader: couldn't find libworklets.so")
        );
        assert_eq!(
            placeholder_hint_line(&lines[3..]).as_deref(),
            Some("E unknown: FATAL EXCEPTION: mqt_native_modules")
        );
        assert_eq!(
            placeholder_hint_line(&["W Choreographer: skipped 32 frames".to_string()]).as_deref(),
            None
        );
        assert_eq!(placeholder_hint_line(&[]), None);
    }

    /// The normal path is untouched: a content report is not turned into a
    /// failure by any of the placeholder machinery.
    #[test]
    fn a_content_launch_stays_the_normal_pass_path() {
        let report = placeholder_report(243, false);
        let envelope = Envelope::pass(
            "req_fb2_ok",
            ProtocolBackend::AcosNative,
            Fidelity::ArtReference,
            Metrics::wall_ms(0),
        );
        assert!(envelope.status().is_pass());
        assert!(
            !report.placeholder,
            "content must never be labelled a placeholder"
        );
    }

    #[test]
    fn launch_bind_defaults_to_strict_pixel_free_and_refuses_fast_pixels() {
        assert_eq!(launch_bind(&json!({})).unwrap(), ("strict", false));
        assert_eq!(
            launch_bind(&json!({"settle": "strict", "pixels": true})).unwrap(),
            ("strict", true)
        );
        assert_eq!(
            launch_bind(&json!({"settle": "fast"})).unwrap(),
            ("fast", false)
        );
        // Unknown settle values are refused, never coerced to fast.
        let err = launch_bind(&json!({"settle": "quick"})).unwrap_err();
        assert!(err.to_string().contains("settle must be"), "{err}");
        // A non-boolean `pixels` is a typed argument error.
        let err = launch_bind(&json!({"pixels": "yes"})).unwrap_err();
        assert!(
            err.to_string().contains("`pixels` must be a boolean"),
            "{err}"
        );
        // fast + pixels would be a pixel claim from a possibly mid-animation
        // frame; the launcher refuses it and so does serve.
        let err = launch_bind(&json!({"settle": "fast", "pixels": true})).unwrap_err();
        assert!(
            err.to_string().contains("tree-only mode"),
            "fast+pixels must be refused, got {err}"
        );
        // SE2: content settle is tree-content evidence only; a PNG claim from it
        // is refused exactly like fast.
        assert_eq!(
            launch_bind(&json!({"settle": "content"})).unwrap(),
            ("content", false)
        );
        let err = launch_bind(&json!({"settle": "content", "pixels": true})).unwrap_err();
        assert!(
            err.to_string().contains("tree-only mode"),
            "content+pixels must be refused, got {err}"
        );
    }

    /// SE2b finding 2: a content-mode `acos_assert` must take a **new** content
    /// settle, never the cached bound tree. Before the fix the assert served the
    /// sticky cache, so it could pass on a screen that had moved since the
    /// content step.
    #[test]
    fn a_content_assert_reproves_the_settle_instead_of_reading_the_cache() {
        let content = json!({"mode": "content", "settled": true, "frame_seq": 5});
        assert!(
            assert_needs_fresh_content_settle(Some(&content)),
            "a content-bound assert must re-settle"
        );
        // An *unsettled* content record is still a content session (the rule is
        // the one in force) - re-settling is what says whether it holds now.
        let unsettled = json!({"mode": "content", "settled": false});
        assert!(assert_needs_fresh_content_settle(Some(&unsettled)));
        // Strict/fast sessions keep their single traversal.
        assert!(!assert_needs_fresh_content_settle(Some(
            &json!({"mode": "strict", "settled": true})
        )));
        assert!(!assert_needs_fresh_content_settle(Some(
            &json!({"mode": "fast", "settled": true})
        )));
        assert!(!assert_needs_fresh_content_settle(None));
    }

    /// SE2b finding 6: `acos_reset{settle:"content"}` must be a structured
    /// INVALID_ARGUMENT, never a silent mapping to strict.
    #[test]
    fn reset_refuses_a_content_settle_instead_of_silently_binding_strict() {
        let err = reset_bind(&json!({"settle": "content"})).expect_err("content reset is refused");
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        assert!(
            err.to_string()
                .contains("does not bind a content-stable frame"),
            "the refusal must say why: {err}"
        );
        // The accepted shapes are unchanged.
        assert_eq!(reset_bind(&json!({})).unwrap(), ("strict", false));
        assert_eq!(
            reset_bind(&json!({"settle": "strict"})).unwrap(),
            ("strict", false)
        );
        assert_eq!(
            reset_bind(&json!({"settle": "fast"})).unwrap(),
            ("fast", false)
        );
    }

    /// SE2b finding 7: `expect_change` is a pixel claim, so BOTH unmeasured
    /// settle rules are refused up front (before any input is injected) - the
    /// content combination was previously refused only by accident, at the
    /// pixel-change check after the tap.
    #[test]
    fn expect_change_is_refused_with_every_unmeasured_settle() {
        let err = reject_expect_change_without_pixel_evidence(
            &json!({"settle": "content", "expect_change": true}),
        )
        .expect_err("content + expect_change is a pixel claim with no pixel evidence");
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        assert!(err.to_string().contains("settle: content"), "{err}");
        let err = reject_expect_change_without_pixel_evidence(
            &json!({"settle": "fast", "expect_change": true}),
        )
        .expect_err("fast + expect_change is refused as before");
        assert_eq!(err.code(), ErrorCode::InvalidArgument);
        // Strict (the default) still measures the pixels, and a content step
        // that does not claim a pixel change is fine.
        assert!(reject_expect_change_without_pixel_evidence(
            &json!({"settle": "strict", "expect_change": true})
        )
        .is_ok());
        assert!(reject_expect_change_without_pixel_evidence(&json!({"settle": "content"})).is_ok());
        assert!(
            reject_expect_change_without_pixel_evidence(&json!({"expect_change": true})).is_ok()
        );
    }

    /// LAUNCHEXTRAS: the `acos_launch`/`acos launch --keep` arguments become the
    /// `LaunchIntent` the session-start Intent carries, so each extra's Java
    /// type must arrive unchanged. `float` and a small `long` are the two the
    /// untyped JSON spelling loses, so they are asserted by type here (the
    /// protocol write/read is `acos-protocol`'s test; this is the daemon's
    /// argument reader).
    #[test]
    fn launch_intent_arguments_keep_each_extras_java_type() {
        let (intent, requested) = launch_intent_arg(&json!({
            "intent_action": "dev.acos.test.ACTION",
            "data": "acos://x/y",
            "extras": {
                "s": "hello",
                "i": 42,
                "l": {"type": "long", "value": 7},
                "b": true,
                "f": {"type": "float", "value": 1.5},
                "d": 0.25,
                "a": ["x", "y"]
            }
        }))
        .expect("a full Intent");
        assert!(requested);
        assert_eq!(intent.action.as_deref(), Some("dev.acos.test.ACTION"));
        assert_eq!(intent.data.as_deref(), Some("acos://x/y"));
        use acos_protocol::ExtraValue as E;
        for (key, expected) in [
            ("s", E::String("hello".to_string())),
            ("i", E::Int(42)),
            ("l", E::Long(7)),
            ("b", E::Boolean(true)),
            ("f", E::Float(1.5)),
            ("d", E::Double(0.25)),
            ("a", E::StringArray(vec!["x".to_string(), "y".to_string()])),
        ] {
            assert_eq!(intent.extras.get(key), Some(&expected), "extra `{key}`");
        }
        assert!(intent.unsupported_extra().is_none());
    }

    /// The one honest refusal: a `Parcelable` is named by key and class before
    /// any guest exists, and a mistyped argument is `INVALID_ARGUMENT`, never
    /// silently ignored (the WVFAIR silent-drop class).
    #[test]
    fn a_parcelable_extra_is_named_and_a_mistyped_argument_is_refused() {
        let (intent, requested) = launch_intent_arg(&json!({
            "extras": {"device": {"type": "parcelable", "value": "android.os.Bundle"}}
        }))
        .expect("a legal declaration");
        assert!(requested);
        assert_eq!(
            intent.unsupported_extra(),
            Some(("device", "android.os.Bundle"))
        );
        // Nothing declared is not a request (a live session may be re-addressed).
        assert_eq!(
            launch_intent_arg(&json!({})).expect("empty"),
            (Default::default(), false)
        );
        assert_eq!(
            launch_intent_arg(&json!({"intent_action": null})).expect("null"),
            (Default::default(), false)
        );
        let error = launch_intent_arg(&json!({"intent_action": 5})).expect_err("not a string");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.to_string().contains("intent_action"), "{error}");
        let error = launch_intent_arg(&json!({"extras": [1, 2]})).expect_err("not a map");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        let error = launch_intent_arg(&json!({"extras": {"x": {"type": "nope", "value": 1}}}))
            .expect_err("unknown type");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        assert!(error.to_string().contains("unknown extra type"), "{error}");
    }

    /// `--extra` is the same spelling on the CLI and in the launcher.
    #[test]
    fn the_cli_extra_argument_is_the_protocol_parser() {
        assert_eq!(
            parse_extra_argument("f={\"type\":\"float\",\"value\":1.5}").expect("float"),
            ("f".to_string(), acos_protocol::ExtraValue::Float(1.5))
        );
        assert!(parse_extra_argument("novalue").is_err());
    }

    #[test]
    fn modules_summary_keeps_only_attached_modules_and_stays_compact() {
        let mut catalog = vec![
            json!({
                "id": "core",
                "profile": "real",
                "attach": "at-launch",
                "state": "attached",
                "fidelity": "real",
                "reason": "core binder services",
                "details": {"services": 24, "note": "long catalog details"}
            }),
            json!({
                "id": "network",
                "profile": "real",
                "attach": "hot",
                "state": "attached",
                "fidelity": "real",
                "reason": "host pasta relay",
                "details": {"relay": "active"}
            }),
        ];
        for i in 0..26 {
            catalog.push(json!({
                "id": format!("mod.{i}"),
                "profile": "off",
                "attach": "hot",
                "state": "off",
                "fidelity": "off",
                "reason": "not attached at launch; attach with acos_services",
                "details": {"large_field": "x".repeat(400)}
            }));
        }
        let summary = modules_summary(&catalog);
        assert_eq!(
            summary,
            json!({
                "attached": [
                    {"id": "core", "profile": "real"},
                    {"id": "network", "profile": "real"}
                ],
                "total": 28
            })
        );
        assert!(
            serde_json::to_string(&summary).unwrap().len() < 200,
            "modules_summary must stay compact: {summary}"
        );
    }

    #[test]
    fn shaped_tree_excludes_occluded_nodes_and_counts_them() {
        let dir = fb2_scratch("occluded");
        let mut hidden = node("hidden", "Covered", vec![]);
        hidden.visible = true;
        hidden.occluded = true;
        let mut shown = node("shown", "Visible", vec![]);
        shown.visible = true;
        let t = tree(vec![shown, hidden]);

        let default = shaped_tree(&dir, &t, 2000, &json!({}));
        assert_eq!(default.node_count, 1);
        assert_eq!(default.view["occluded_hidden"], json!(1));
        assert_eq!(default.view["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(default.view["nodes"][0]["text"], json!("Visible"));

        let included = shaped_tree(&dir, &t, 2000, &json!({"include_occluded": true}));
        assert_eq!(included.node_count, 2);
        assert_eq!(included.view["occluded_hidden"], json!(1));
        assert_eq!(included.view["nodes"].as_array().unwrap().len(), 2);
        assert_eq!(included.view["nodes"][1]["text"], json!("Covered"));
        assert_eq!(included.view["nodes"][1]["occluded"], json!(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shaped_tree_with_small_max_nodes_writes_full_tree_to_disk_and_handles_cursor() {
        let mut nodes = Vec::new();
        for i in 0..15 {
            let mut n = node(&format!("row{i}"), &format!("item {i}"), Vec::new());
            n.bounds = Bounds::new(0, i * 40, 1080, i * 40 + 36);
            n.visible = true;
            nodes.push(n);
        }
        let dir = fb2_scratch("max-nodes-disk");
        let shaped = shaped_tree(&dir, &tree(nodes.clone()), 3, &json!({}));
        assert_eq!(shaped.max_nodes, 3);
        assert!(shaped.truncated, "inline reply must report max_nodes truncation");
        assert_eq!(
            shaped.node_count, 3,
            "inline compact count reflects max_nodes cap"
        );
        assert_eq!(shaped.next_cursor, None);
        assert_eq!(shaped.view["nodes"].as_array().unwrap().len(), 3);
        assert!(!shaped.complete);
        assert_eq!(shaped.truncated_by, Some("max_nodes"));
        assert!(!shaped.guest_truncated);
        assert!(shaped.max_nodes_truncated);
        assert_eq!(shaped.view["complete"], json!(false));
        assert_eq!(shaped.view["truncated_by"], json!("max_nodes"));
        assert_eq!(shaped.view["guest_truncated"], json!(false));
        assert_eq!(shaped.view["max_nodes_truncated"], json!(true));
        let path = shaped.tree_path.expect("tree_path");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            on_disk["nodes"].as_array().unwrap().len(),
            15,
            "on-disk tree JSON must keep all 15 nodes even when max_nodes=3"
        );
        assert_eq!(on_disk["truncated"], json!(false));

        let oor = shaped_tree(&dir, &tree(nodes), 2000, &json!({"cursor": 99}));
        assert_eq!(oor.node_count, 15);
        assert_eq!(oor.next_cursor, None);
        assert_eq!(oor.view["cursor"], json!(99));
        assert_eq!(oor.view["cursor_out_of_range"], json!(true));
        assert_eq!(oor.view["returned"], json!(0));
        assert_eq!(oor.view["nodes"], json!([]));
        let note = oor.view["note"].as_str().unwrap();
        assert!(note.contains("out of range"), "{note}");
        assert!(note.contains(&oor.tree_path.expect("path")), "{note}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shaped_tree_caps_visible_compact_nodes_not_raw_wrappers() {
        let dir = fb2_scratch("max-nodes-compact");
        let mut nodes = Vec::new();
        for _ in 0..50 {
            nodes.push(node("", "", vec![]));
        }
        let mut first = node("first", "First visible", vec![]);
        first.visible = true;
        let mut second = node("second", "Second visible", vec![]);
        second.visible = true;
        nodes.push(first);
        nodes.push(second);

        let one = shaped_tree(&dir, &tree(nodes.clone()), 1, &json!({}));
        assert_eq!(one.node_count, 1);
        assert_eq!(one.view["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(one.view["nodes"][0]["text"], json!("First visible"));
        assert!(!one.complete);
        assert_eq!(one.truncated_by, Some("max_nodes"));
        let path = one.tree_path.expect("tree_path");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk["nodes"].as_array().unwrap().len(), 52);

        let all = shaped_tree(&dir, &tree(nodes), 2, &json!({}));
        assert_eq!(all.node_count, 2);
        assert_eq!(all.view["nodes"].as_array().unwrap().len(), 2);
        assert!(all.complete);
        assert_eq!(all.truncated_by, None);

        let mut guest_truncated = tree(vec![node("only", "Only", vec![])]);
        guest_truncated.truncated = true;
        let guest = shaped_tree(&dir, &guest_truncated, 2000, &json!({}));
        assert_eq!(guest.node_count, 1);
        assert!(!guest.complete);
        assert_eq!(guest.truncated_by, Some("guest"));
        assert!(guest.guest_truncated);
        assert!(!guest.max_nodes_truncated);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_daemon_tree_reply_shapes_and_echoes_max_nodes() {
        let dir = fb2_scratch("legacy-max-nodes");
        let mut raw_nodes = Vec::new();
        for i in 0..10 {
            raw_nodes.push(json!({
                "id": format!("w{i}"),
                "class": "android.view.View",
                "resource_id": "",
                "text": "",
                "content_desc": "",
                "bounds": "[0,0][1,1]",
                "visible": true,
                "clickable": false,
                "children": []
            }));
        }
        for (id, text, top) in [("a", "First visible", 0), ("b", "Second visible", 10)] {
            raw_nodes.push(json!({
                "id": id,
                "class": "android.widget.TextView",
                "resource_id": format!("app:id/{id}"),
                "text": text,
                "content_desc": "",
                "bounds": format!("[0,{top}][100,{}]", top + 10),
                "visible": true,
                "clickable": false,
                "children": []
            }));
        }
        let raw = json!({"nodes": raw_nodes, "truncated": false, "windows": []});
        let envelope = Envelope::pass(
            "req_legacy_tree",
            ProtocolBackend::AcosNative,
            Fidelity::NativeRuntime,
            Metrics::wall_ms(0),
        )
        .with_session_id("s_legacy".to_string())
        .with_value_result(json!({"session_id": "s_legacy", "tree": raw}));
        let shaped =
            shape_legacy_tree_reply(envelope.clone(), "s_legacy", &json!({"max_nodes": 1}), &dir);
        let result = shaped.result().expect("result");
        assert_eq!(result["max_nodes"], json!(1));
        assert_eq!(result["tree_max_nodes"], json!(1));
        assert_eq!(result["tree_node_count"], json!(1));
        assert_eq!(result["tree_returned"], json!(1));
        assert_eq!(result["tree_complete"], json!(false));
        assert_eq!(result["tree_truncated_by"], json!("max_nodes"));
        assert_eq!(result["tree"]["complete"], json!(false));
        assert_eq!(result["tree"]["truncated_by"], json!("max_nodes"));
        assert_eq!(result["tree"]["nodes"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["tree"]["nodes"][0]["text"],
            json!("First visible")
        );
        let path = result["tree_path"].as_str().expect("tree_path");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(on_disk["nodes"].as_array().unwrap().len(), 12);

        let default = shape_legacy_tree_reply(envelope, "s_legacy", &json!({}), &dir);
        let result = default.result().expect("result");
        assert_eq!(result["max_nodes"], json!(2000));
        assert_eq!(result["tree_max_nodes"], json!(2000));
        assert_eq!(result["tree_node_count"], json!(2));
        assert_eq!(result["tree_complete"], json!(true));
        assert_eq!(result["tree_truncated_by"], Value::Null);
        assert_eq!(result["tree"]["nodes"].as_array().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screenshot_string_booleans_and_non_overwrite_filenames() {
        assert_eq!(
            screenshot_request(&json!({"screenshot": "true"})).unwrap(),
            ScreenshotRequest::Default
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": " TRUE "})).unwrap(),
            ScreenshotRequest::Default
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": "false"})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": " FALSE "})).unwrap(),
            ScreenshotRequest::None
        );
        assert_eq!(
            screenshot_request(&json!({"screenshot": "out/shot.png"})).unwrap(),
            ScreenshotRequest::Path(PathBuf::from("out/shot.png"))
        );

        let dir = fb2_scratch("shot-no-overwrite");
        let source = dir.join("frame.png");
        std::fs::write(&source, crate::engine::fake::TINY_PNG).unwrap();
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).unwrap();

        let mut paths = Vec::new();
        for _ in 0..3 {
            let mut result = json!({});
            write_screenshot(
                &artifacts,
                &[],
                None,
                "acos_observe_tree",
                (&source, 7, "m7", crate::engine::fake::TINY_PNG.len() as u64),
                (1080, 2400),
                (0, 128),
                &mut result,
            )
            .unwrap();
            paths.push(result["screenshot"]["path"].as_str().unwrap().to_string());
        }
        assert!(paths[0].ends_with("/observe_tree-7.png"), "{paths:?}");
        assert!(paths[1].ends_with("/observe_tree-7-1.png"), "{paths:?}");
        assert!(paths[2].ends_with("/observe_tree-7-2.png"), "{paths:?}");
        for path in &paths {
            assert!(Path::new(path).is_file(), "missing {path}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn placeholder_hint_skips_benign_soloader_warnings_and_quotes_real_errors() {
        let lines = vec![
            "I SoLoader: Initializing SoLoader".to_string(),
            "W SoLoader: libfoo.so already loaded from backup source".to_string(),
            "E ReactNativeJS: TypeError: undefined is not a function".to_string(),
        ];
        assert_eq!(
            placeholder_hint_line(&lines).as_deref(),
            Some("E ReactNativeJS: TypeError: undefined is not a function")
        );
        let err = placeholder_launch_error(
            "s_rn",
            &placeholder_report(9, true),
            Some(1),
            placeholder_hint_line(&lines),
        );
        assert!(
            err.hint.contains("ReactNativeJS: TypeError"),
            "hint should quote the real error line: {}",
            err.hint
        );
        assert!(
            !err.hint.contains("host ABI"),
            "non-native error should not blame host ABI: {}",
            err.hint
        );
    }

    #[test]
    fn logs_empty_note_distinguishes_empty_sink_from_filtered_buffer() {
        assert_eq!(logs_empty_note(10, 3), "");
        assert!(logs_empty_note(0, 0).contains("guest logd sink is empty"));
        let filtered = logs_empty_note(42, 0);
        assert!(
            filtered.contains("0 of 42 buffered log records matched"),
            "unexpected filtered note: {filtered}"
        );
        assert!(!filtered.contains("guest logd sink is empty"));
    }

    fn test_serve_engine(artifacts_root: PathBuf) -> ServeEngine {
        let cli =
            acos_mcp::CliBackend::new(acos_mcp::BackendConfig::for_binary("/nonexistent/acos"));
        let legacy = Arc::new(LegacyBackend::with_cli(
            cli,
            acos_runtime::session::SessionOptions::default(),
        ));
        ServeEngine::new(legacy, Engine::Art, 4, artifacts_root)
    }

    fn serve_held_art_from_script(
        dir: &Path,
        script: &Path,
    ) -> (ServeEngine, Arc<HeldArtSession>) {
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        std::env::set_var("ACOS_ART_BIN", script);
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(dir.join("live"));
        let session = ArtSession::start(&apk, dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk,
            artifacts: dir.to_path_buf(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_serve", &held, &held.session.lock().unwrap());
        (engine, held)
    }

    fn serve_write_files_script(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art-files-serve.sh");
        let body = format!(
            "#!/bin/sh\n\
             echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"tree\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"probe_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"strict-event\"}},\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Ready\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"window\":\"main\"}}]}}}}'\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"close\"}}'\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"probe_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"strict-event\"}},\"tree\":{{\"nodes\":[]}}}}'\n\
                   ;;\n\
               esac\n\
             done\n",
            png.display(),
            png.display()
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    #[test]
    fn files_verb_rejects_host_paths_outside_roots_for_every_op_and_warns_live_cache() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = fb2_scratch("serve-files-host-root");
        let script = serve_write_files_script(&dir);
        let _guard = crate::engine::art::tests::art_bin_env_lock();
        let (_engine, held) = serve_held_art_from_script(&dir, &script);
        let session = held.session.lock().unwrap();
        let data = session.app_data_dir().expect("app data").to_path_buf();
        let pkg = acos_art::session_data::create_dir_nofollow(&data, "dev.test").unwrap();
        std::fs::create_dir_all(pkg.join("files/dir")).unwrap();
        std::fs::write(pkg.join("files/dir/a.txt"), b"x").unwrap();
        std::fs::create_dir_all(pkg.join("shared_prefs")).unwrap();
        std::fs::set_permissions(pkg.join("shared_prefs"), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        std::fs::write(pkg.join("shared_prefs/app.xml"), b"x").unwrap();

        let allowed_dir = dir.join("allowed");
        std::fs::create_dir_all(&allowed_dir).unwrap();
        let allowed = vec![allowed_dir.clone()];
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"x").unwrap();
        for (op, expected) in [
            ("push", ErrorCode::UnsafePath),
            ("pull", ErrorCode::UnsafePath),
            ("ls", ErrorCode::InvalidArgument),
            ("rm", ErrorCode::InvalidArgument),
            ("read", ErrorCode::InvalidArgument),
        ] {
            let error = files_verb(
                &session,
                &json!({"op": op, "path": "files/x", "host_path": outside}),
                &allowed,
            )
            .expect_err("host_path must be rejected");
            assert_eq!(error.code(), expected, "op {op}: {error}");
        }

        let host = allowed_dir.join("seed.xml");
        std::fs::write(&host, b"seed").unwrap();
        let pushed = files_verb(
            &session,
            &json!({"op": "push", "path": "shared_prefs/new.xml", "host_path": host}),
            &allowed,
        )
        .expect("push");
        assert!(pushed["live_cache_warning"].as_str().is_some());
        let pushed = files_verb(
            &session,
            &json!({"op": "push", "path": "files/plain.txt", "host_path": host}),
            &allowed,
        )
        .expect("push plain");
        assert!(pushed.get("live_cache_warning").is_none());
        let removed = files_verb(
            &session,
            &json!({"op": "rm", "path": "shared_prefs/app.xml"}),
            &allowed,
        )
        .expect("rm prefs");
        assert!(removed["live_cache_warning"].as_str().is_some());
        let removed = files_verb(
            &session,
            &json!({"op": "rm", "path": "files/plain.txt"}),
            &allowed,
        )
        .expect("rm plain");
        assert!(removed.get("live_cache_warning").is_none());

        symlink(&outside, pkg.join("files/leaf")).unwrap();
        let error =
            files_verb(&session, &json!({"op": "read", "path": "files/leaf"}), &allowed)
                .expect_err("symlink");
        assert_eq!(error.code(), ErrorCode::UnsafePath);
        let error =
            files_verb(&session, &json!({"op": "rm", "path": "files/dir"}), &allowed)
                .expect_err("non-empty dir");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);
        let error = files_verb(
            &session,
            &json!({"op": "ls", "path": "files/dir/a.txt"}),
            &allowed,
        )
        .expect_err("not a directory");
        assert_eq!(error.code(), ErrorCode::InvalidArgument);

        drop(session);
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn serve_write_swipe_script(dir: &Path, swipe_reply: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art-swipe-serve.sh");
        let reply = swipe_reply.replace("__PNG__", &png.display().to_string());
        let body = format!(
            "#!/bin/sh\n\
             echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"swipe\"'*)\n\
                   printf '%s\\n' '{reply}'\n\
                   ;;\n\
                 *'\"cmd\":\"tree\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"probe_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"strict-event\"}},\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Counter\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"window\":\"main\"}}]}}}}'\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo '{{\"ok\":true,\"cmd\":\"close\"}}'\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo '{{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}}'\n\
                   ;;\n\
               esac\n\
             done\n",
            png.display()
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    #[test]
    fn swipe_strict_settle_timeout_is_not_a_pass() {
        use crate::engine::art::tests::art_bin_env_lock;
        let dir = fb2_scratch("serve-swipe-timeout");
        let script = serve_write_swipe_script(
            &dir,
            r#"{"ok":true,"cmd":"swipe","frame_seq":1,"probe_seq":1,"md5":"m1","png":"__PNG__","tree":{"nodes":[{"class":"android.widget.TextView","text":"Counter","bounds":"[0,0][100,100]","visible":true,"window":"main"}]},"gesture":{"seqs":[1,2],"acks":[{"seq":1,"handled":true,"latency_us":10},{"seq":2,"handled":true,"latency_us":10}]},"settle":{"mode":"strict","settled":false,"bound":"timeout","reason":"newer-store","first_change_ms":442,"pixels_changed":true}}"#,
        );
        let _guard = art_bin_env_lock();
        let (engine, held) = serve_held_art_from_script(&dir, &script);
        let reply = engine.call_art(
            "r",
            "s_serve",
            &held,
            "acos_swipe",
            &json!({"from":{"x":1,"y":1},"to":{"x":2,"y":2},"settle":"strict","settle_timeout_ms":100}),
            &[],
        );
        assert!(!reply.ok(), "{reply:?}");
        let error = reply.error().expect("error envelope");
        assert_eq!(error.code, ErrorCode::Timeout, "{error:?}");
        assert_eq!(error.details.as_ref().unwrap()["reason"], "settle_timeout");
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn swipe_expect_change_fails_when_the_frame_did_not_change() {
        use crate::engine::art::tests::art_bin_env_lock;
        let dir = fb2_scratch("serve-swipe-expect-change");
        let script = serve_write_swipe_script(
            &dir,
            r#"{"ok":true,"cmd":"swipe","frame_seq":1,"probe_seq":1,"md5":"m1","png":"__PNG__","tree":{"nodes":[{"class":"android.widget.TextView","text":"Counter","bounds":"[0,0][100,100]","visible":true,"window":"main"}]},"gesture":{"seqs":[1,2],"acks":[{"seq":1,"handled":true,"latency_us":10},{"seq":2,"handled":true,"latency_us":10}]},"settle":{"mode":"strict","settled":true,"bound":"strict-event","pixels_changed":false}}"#,
        );
        let _guard = art_bin_env_lock();
        let (engine, held) = serve_held_art_from_script(&dir, &script);
        let reply = engine.call_art(
            "r",
            "s_serve",
            &held,
            "acos_swipe",
            &json!({"from":{"x":1,"y":1},"to":{"x":2,"y":2},"expect_change":true}),
            &[],
        );
        assert!(!reply.ok(), "{reply:?}");
        let error = reply.error().expect("error envelope");
        assert_eq!(error.code, ErrorCode::AssertionFailed, "{error:?}");
        assert_eq!(error.details.as_ref().unwrap()["reason"], "expect_change");
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn long_press_rejects_out_of_range_duration_and_selector_with_point() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};
        let dir = fb2_scratch("serve-long-press-validation");
        let script = fake_art_binary(&dir);
        let _guard = art_bin_env_lock();
        let (engine, held) = serve_held_art_from_script(&dir, &script);
        let too_long = engine.call_art(
            "r",
            "s_serve",
            &held,
            "acos_action",
            &json!({"action":{"kind":"long_press","x":1,"y":2,"duration_ms":30001}}),
            &[],
        );
        assert_eq!(
            too_long.error().map(|error| error.code),
            Some(ErrorCode::InvalidArgument),
            "{too_long:?}"
        );
        let both = engine.call_art(
            "r",
            "s_serve",
            &held,
            "acos_action",
            &json!({"action":{"kind":"long_press","selector":{"id":"inc"},"x":1,"y":2}}),
            &[],
        );
        assert_eq!(
            both.error().map(|error| error.code),
            Some(ErrorCode::InvalidArgument),
            "{both:?}"
        );
        let _ = held.session.lock().unwrap().close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_scope_is_honoured_and_invalid_scope_is_refused_before_destruction() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-scope");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(dir.join("live"));
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let app_data = session
            .app_data_dir()
            .expect("session owns app-data")
            .to_path_buf();
        let state = app_data.join("dev.test/files/state.txt");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(&state, b"kept").unwrap();
        let held = Arc::new(HeldArtSession {
            apk: apk.clone(),
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_scope", &held, &held.session.lock().unwrap());
        let guest_token = held.guest_token();

        let invalid = engine.call_art(
            "r",
            "s_scope",
            &held,
            "acos_reset",
            &json!({"scope": "bogus"}),
            &[],
        );
        assert!(!invalid.ok());
        assert_eq!(
            invalid.error().unwrap().code,
            ErrorCode::InvalidArgument,
            "{invalid:?}"
        );
        assert_eq!(held.guest_token(), guest_token);
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        let numeric = engine.call_art(
            "r",
            "s_scope",
            &held,
            "acos_reset",
            &json!({"scope": 7}),
            &[],
        );
        assert_eq!(numeric.error().unwrap().code, ErrorCode::InvalidArgument);
        let null_scope = engine.call_art(
            "r",
            "s_scope",
            &held,
            "acos_reset",
            &json!({"scope": null}),
            &[],
        );
        assert_eq!(null_scope.error().unwrap().code, ErrorCode::InvalidArgument);
        assert_eq!(held.guest_token(), guest_token);
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        let task = engine.call_art(
            "r",
            "s_scope",
            &held,
            "acos_reset",
            &json!({"scope": "task"}),
            &[],
        );
        assert!(task.ok(), "{task:?}");
        assert_eq!(task.result().unwrap()["scope"], json!("task"));
        assert_eq!(task.result().unwrap()["data_cleared"], json!(false));
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        for scope in ["app", "data", "all"] {
            std::fs::create_dir_all(state.parent().unwrap()).unwrap();
            std::fs::write(&state, b"clear").unwrap();
            let reply = engine.call_art(
                "r",
                "s_scope",
                &held,
                "acos_reset",
                &json!({"scope": scope}),
                &[],
            );
            assert!(reply.ok(), "{reply:?}");
            assert_eq!(reply.result().unwrap()["scope"], json!(scope));
            assert_eq!(reply.result().unwrap()["data_cleared"], json!(true));
            assert!(!state.exists(), "scope {scope} must clear app data");
        }

        held.session.lock().unwrap().close().expect("close");
        assert!(!app_data.exists(), "close removes session app-data");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_relaunch_is_honest_and_replace_restarts_the_task() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-launch-reuse");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);
        let base = json!({"request_id": "r1", "session_id": "s_live"});

        let first = engine.call(
            "acos_launch",
            &json!({"base": base, "apk": apk, "settle": "fast", "pixels": false}),
            &ctx,
        );
        assert!(first.ok(), "{first:?}");
        assert_eq!(first.result().unwrap()["reused_live_session"], json!(false));
        assert_eq!(first.result().unwrap()["relaunch"], json!(false));
        let app_data = engine
            .held("s_live")
            .expect("held session")
            .session
            .lock()
            .unwrap()
            .app_data_dir()
            .expect("session owns app-data")
            .to_path_buf();
        assert_eq!(first.result().unwrap()["data_preserved"], json!(false));
        let state = app_data.join("dev.test/files/state.txt");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(&state, b"kept").unwrap();

        let reused = engine.call(
            "acos_launch",
            &json!({"base": base, "apk": apk, "settle": "fast", "pixels": false}),
            &ctx,
        );
        assert!(reused.ok(), "{reused:?}");
        assert_eq!(reused.result().unwrap()["reused_live_session"], json!(true));
        assert_eq!(reused.result().unwrap()["relaunch"], json!(false));

        let bad = engine.call(
            "acos_launch",
            &json!({"base": base, "apk": apk, "replace": "yes"}),
            &ctx,
        );
        assert_eq!(bad.error().unwrap().code, ErrorCode::InvalidArgument);

        let replaced = engine.call(
            "acos_launch",
            &json!({"base": base, "apk": apk, "settle": "fast", "pixels": false, "replace": true}),
            &ctx,
        );
        assert!(replaced.ok(), "{replaced:?}");
        assert_eq!(replaced.result().unwrap()["reused_live_session"], json!(false));
        assert_eq!(replaced.result().unwrap()["relaunch"], json!(true));
        assert_eq!(replaced.result().unwrap()["data_preserved"], json!(true));
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");

        let destroyed = engine.call("acos_destroy", &json!({"base": base}), &ctx);
        assert!(destroyed.ok(), "{destroyed:?}");
        assert!(!app_data.exists(), "destroy removes session app-data");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_reports_task_finished_after_the_last_window_is_gone() {
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-task-finished");
        let script = dir.join("fake-acos-art-gone.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"key\"'*)\n\
                   echo '{\"ok\":true,\"cmd\":\"key\",\"frame_seq\":1,\"window_gone\":true,\"task_finished\":true,\"tree\":{\"nodes\":[],\"windows\":[]},\"gesture\":{\"seqs\":[1,2],\"acks\":[],\"window_removed\":true},\"settle\":{\"mode\":\"strict\",\"settled\":true,\"bound\":\"window-gone\",\"task_finished\":true,\"window_gone\":true}}'\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo '{\"ok\":true,\"cmd\":\"close\"}'\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n\
                   ;;\n\
               esac\n\
             done\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = crate::engine::art::tests::art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        session.key("back").expect("key finishes the task");
        assert!(session.task_finished());
        let status = status_value(&session);
        assert_eq!(status["launched"], json!(false));
        assert_eq!(status["reason"], json!("task_finished"));
        assert_eq!(status["task_finished"], json!(true));
        session.close().expect("clean close");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `acos_reset` replaces the guest, so a control op validated against the
    /// old one (`expected_launch_token`) is refused, including one that was
    /// already waiting for the session when the reset ran.
    #[test]
    fn a_reset_refuses_control_ops_bound_to_the_replaced_guest() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-token");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(dir.join("live"));
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: apk.clone(),
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_reset", &held, &held.session.lock().unwrap());
        let published = || -> String {
            let reads = crate::live_registry::read_entries(&dir.join("live"));
            assert_eq!(reads.len(), 1);
            reads[0].doc["launch_token"].as_str().unwrap().to_string()
        };
        let ctl_env = |token: &str| {
            engine.call_art(
                "r",
                "s_reset",
                &held,
                "acos_service_ctl",
                &json!({"module": "intents", "op": "list", "expected_launch_token": token}),
                &[],
            )
        };
        let ctl = |token: &str| serde_json::to_string(&ctl_env(token)).unwrap();
        let first = published();
        let first_reply = ctl_env(&first);
        assert!(first_reply.ok(), "{first_reply:?}");

        // A refused reset leaves the guest, and its identity, alone.
        let refused = engine.call_art(
            "r",
            "s_reset",
            &held,
            "acos_reset",
            &json!({"settle": "content"}),
            &[],
        );
        assert!(!refused.ok());
        assert_eq!(published(), first);

        let reset = engine.call_art("r", "s_reset", &held, "acos_reset", &json!({}), &[]);
        assert!(reset.ok(), "{reset:?}");
        let second = published();
        assert_ne!(second, first);
        assert_eq!(second, held.guest_token());
        assert!(ctl(&first).contains("SESSION_REPLACED"));
        let second_reply = ctl_env(&second);
        assert!(second_reply.ok(), "{second_reply:?}");

        // An op that arrives while the session is busy resetting.
        std::thread::scope(|scope| {
            let mut session = held.session.lock().unwrap();
            let waiting = scope.spawn(|| ctl(&second));
            std::thread::sleep(std::time::Duration::from_millis(200));
            engine
                .reset_guest("s_reset", &held, &mut session, &json!({}))
                .expect("reset");
            drop(session);
            assert!(waiting.join().unwrap().contains("SESSION_REPLACED"));
        });

        // A destroyed entry is not recreated by a late republish.
        let _ = engine
            .live
            .remove_if_token("s_reset", held.published_guest_token().as_deref());
        engine
            .reset_guest(
                "s_reset",
                &held,
                &mut held.session.lock().unwrap(),
                &json!({}),
            )
            .expect("reset");
        assert!(crate::live_registry::read_entries(&dir.join("live")).is_empty());

        held.session.lock().unwrap().close().expect("close");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_recovers_live_registry_after_failed_publication() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-reset-recover");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: apk.clone(),
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_rec", &held, &held.session.lock().unwrap());
        let published = || -> String {
            let reads = crate::live_registry::read_entries(&live_dir);
            assert_eq!(reads.len(), 1);
            reads[0].doc["launch_token"].as_str().unwrap().to_string()
        };
        let first = published();

        // Fail registry writes during reset: active guest_token must still
        // rotate (refusing `first`), while `published_guest_token` stays `first`.
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let reset1 = engine.call_art("r", "s_rec", &held, "acos_reset", &json!({}), &[]);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(reset1.ok(), "{reset1:?}");
        let second_active = held.guest_token();
        assert_ne!(second_active, first);
        assert_eq!(published(), first);
        let stale_reply = engine.call_art(
            "r",
            "s_rec",
            &held,
            "acos_service_ctl",
            &json!({"module": "intents", "op": "list", "expected_launch_token": first}),
            &[],
        );
        assert!(serde_json::to_string(&stale_reply)
            .unwrap()
            .contains("SESSION_REPLACED"));

        // Once writes recover, a subsequent reset compares against `first` and
        // replaces the stale entry on disk.
        let reset2 = engine.call_art("r", "s_rec", &held, "acos_reset", &json!({}), &[]);
        assert!(reset2.ok(), "{reset2:?}");
        let third = published();
        assert_ne!(third, first);
        assert_ne!(third, second_active);
        assert_eq!(third, held.guest_token());

        // A failed reset immediately before destroy must still remove the disk entry.
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let reset3 = engine.call_art("r", "s_rec", &held, "acos_reset", &json!({}), &[]);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(reset3.ok(), "{reset3:?}");
        assert_eq!(published(), third);
        engine
            .art
            .lock()
            .unwrap()
            .insert("s_rec".into(), Arc::clone(&held));
        let destroy = engine.call_destroy("r", "s_rec", &json!({}), &test_call_ctx(&dir));
        assert!(destroy.ok(), "{destroy:?}");
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_reset_removes_old_live_entry_without_publishing_closed_session() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-fail");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: apk.clone(),
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_fail_reset", &held, &held.session.lock().unwrap());
        let initial_token = held.guest_token();
        assert_eq!(crate::live_registry::read_entries(&live_dir).len(), 1);

        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"ok\":false,\"code\":\"ART_CRASH\",\"error\":\"relaunch failed\"}'\nexit 1\n",
        )
        .unwrap();

        let reset = engine.call_art("r", "s_fail_reset", &held, "acos_reset", &json!({}), &[]);
        assert!(!reset.ok(), "relaunch failure must fail acos_reset");
        assert_ne!(held.guest_token(), initial_token);
        assert_eq!(held.published_guest_token_state(), PublishedGuestToken::Gone);
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_reset_retains_published_token_when_registry_removal_fails() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-reset-rm-err");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: apk.clone(),
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_rm_err", &held, &held.session.lock().unwrap());
        let initial_token = held.guest_token();

        let bad_script = dir.join("bad-art");
        std::fs::write(&bad_script, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&bad_script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::env::set_var("ACOS_ART_BIN", &bad_script);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o500)).unwrap();

        let reset = engine.call_art("r", "s_rm_err", &held, "acos_reset", &json!({}), &[]);
        std::fs::set_permissions(&live_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!reset.ok(), "relaunch failure must fail acos_reset");
        assert_eq!(
            held.published_guest_token_state(),
            PublishedGuestToken::Published(initial_token)
        );
        assert_eq!(crate::live_registry::read_entries(&live_dir).len(), 1);

        engine
            .art
            .lock()
            .unwrap()
            .insert("s_rm_err".into(), Arc::clone(&held));
        let destroy = engine.call_destroy("r", "s_rm_err", &json!({}), &test_call_ctx(&dir));
        assert!(destroy.ok(), "{destroy:?}");
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_retains_published_token_on_registry_read_parse_error() {
        use crate::engine::art::tests::{art_bin_env_lock, fake_art_binary};

        let dir = fb2_scratch("serve-reset-parse-err");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let live_dir = dir.join("live");
        let mut engine = test_serve_engine(dir.join("art-sessions"));
        engine.live = crate::live_registry::LiveRegistry::at(live_dir.clone());
        let session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let held = Arc::new(HeldArtSession {
            apk: apk.clone(),
            artifacts: dir.clone(),
            trust: Trust::Trusted,
            label: Mutex::new(String::new()),
            device_name: Mutex::new(None),
            started_ms: Mutex::new(0),
            launch_token: Mutex::new(String::new()),
            guest_token: Mutex::new(new_launch_token()),
            published_guest_token: Mutex::new(PublishedGuestToken::default()),
            default_settle: Mutex::new("strict"),
            session: Mutex::new(session),
            rn_symbols: Mutex::default(),
            annotations: Mutex::new(crate::engine::annotations::AnnotationStore::new()),
        });
        engine.publish_live("s_parse_err", &held, &held.session.lock().unwrap());
        let entry_path = live_dir.join(engine.live.file_name("s_parse_err", std::process::id()));
        let original_text = std::fs::read_to_string(&entry_path).unwrap();
        let first_token = held.guest_token();

        std::fs::write(&entry_path, b"{truncated").unwrap();
        let reset1 = engine.call_art("r", "s_parse_err", &held, "acos_reset", &json!({}), &[]);
        assert!(reset1.ok(), "{reset1:?}");
        assert_eq!(
            held.published_guest_token_state(),
            PublishedGuestToken::Published(first_token.clone())
        );

        std::fs::write(&entry_path, &original_text).unwrap();
        let reset2 = engine.call_art("r", "s_parse_err", &held, "acos_reset", &json!({}), &[]);
        assert!(reset2.ok(), "{reset2:?}");
        let second_token = held.guest_token();
        assert_ne!(second_token, first_token);
        assert_eq!(
            held.published_guest_token_state(),
            PublishedGuestToken::Published(second_token.clone())
        );
        let reads = crate::live_registry::read_entries(&live_dir);
        assert_eq!(reads.len(), 1);
        assert_eq!(reads[0].doc["launch_token"].as_str(), Some(second_token.as_str()));

        engine
            .art
            .lock()
            .unwrap()
            .insert("s_parse_err".into(), Arc::clone(&held));
        let destroy = engine.call_destroy("r", "s_parse_err", &json!({}), &test_call_ctx(&dir));
        assert!(destroy.ok(), "{destroy:?}");
        assert!(crate::live_registry::read_entries(&live_dir).is_empty());

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_call_ctx(dir: &Path) -> CallContext {
        CallContext {
            cancel: acos_mcp::CancelToken::new(),
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
            wall_budget_ms: 30_000,
            budget: acos_protocol::ResourceBudget::default(),
            allowed_roots: vec![dir.to_path_buf()],
            artifacts_dir: dir.to_path_buf(),
            max_arg_chars: 8 * 1024,
            max_output_bytes: 16 * 1024 * 1024,
        }
    }

    #[test]
    fn failed_art_launch_and_rn_true_do_not_misreport_rust_vm_frozen() {
        let dir = fb2_scratch("serve-engine-fail");
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);

        // Plain failed ART launch followed by acos_status & acos_destroy.
        let launch = engine.call(
            "acos_launch",
            &json!({"base": {"request_id": "r1", "session_id": "s_fail"}, "apk": "/nonexistent/app.apk"}),
            &ctx,
        );
        assert!(!launch.ok());
        let launch_details = launch.error().unwrap().details.as_ref().unwrap();
        assert_eq!(launch_details["engine"], json!(ENGINE_ART));
        assert_eq!(launch_details["engine_frozen"], json!(false));

        let status = engine.call(
            "acos_status",
            &json!({"base": {"request_id": "r2", "session_id": "s_fail"}}),
            &ctx,
        );
        assert!(!status.ok());
        assert_eq!(status.error().unwrap().code, ErrorCode::SessionNotFound);
        let status_details = status.error().unwrap().details.as_ref().unwrap();
        assert_eq!(status_details["engine"], json!(ENGINE_ART));
        assert_eq!(status_details["engine_frozen"], json!(false));

        let destroy = engine.call(
            "acos_destroy",
            &json!({"base": {"request_id": "r3", "session_id": "s_fail"}}),
            &ctx,
        );
        assert!(destroy.ok());
        let destroy_result = destroy.result().unwrap();
        assert_eq!(destroy_result["engine"], json!(ENGINE_ART));
        assert_eq!(destroy_result["engine_frozen"], json!(false));
        assert_eq!(destroy_result["already_absent"], json!(true));
        assert!(destroy_result.get("note").is_none(), "{destroy_result}");

        // `rn: true` on default ART engine routes to ART (not legacy `rn-bridge-probe.dex`).
        let rn_launch = engine.call(
            "acos_launch",
            &json!({"base": {"request_id": "r4", "session_id": "s_rn"}, "apk": "/nonexistent/rn.apk", "rn": true}),
            &ctx,
        );
        assert!(!rn_launch.ok());
        let rn_details = rn_launch.error().unwrap().details.as_ref().unwrap();
        assert_eq!(rn_details["engine"], json!(ENGINE_ART));
        assert_eq!(rn_details["engine_frozen"], json!(false));

        let rn_status = engine.call(
            "acos_status",
            &json!({"base": {"request_id": "r5", "session_id": "s_rn"}}),
            &ctx,
        );
        assert!(!rn_status.ok());
        assert_eq!(rn_status.error().unwrap().code, ErrorCode::SessionNotFound);
        assert_eq!(
            rn_status.error().unwrap().details.as_ref().unwrap()["engine"],
            json!(ENGINE_ART)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_child_route_preserves_label_and_failed_legacy_launch_clears_route() {
        let dir = fb2_scratch("serve-engine-legacy");
        let engine = test_serve_engine(dir.join("art-sessions"));
        let ctx = test_call_ctx(&dir);

        // Failed legacy native-child launch must not leave Route::Legacy behind.
        let failed_legacy = engine.call(
            "acos_launch",
            &json!({
                "base": {"request_id": "r1", "session_id": "s_leg_fail"},
                "apk": "/nonexistent/app.apk",
                "engine": "rust-vm",
                "flutter": true
            }),
            &ctx,
        );
        assert!(!failed_legacy.ok());
        assert!(engine.route_of("s_leg_fail").is_none());

        // Stored Route::Legacy { native_child: true } preserves ENGINE_NATIVE_CHILD on follow-ups.
        engine.set_route("s_nc", Route::Legacy { native_child: true });
        let status = engine.call(
            "acos_status",
            &json!({"base": {"request_id": "r2", "session_id": "s_nc"}}),
            &ctx,
        );
        assert!(status.ok());
        assert_eq!(
            status.result().unwrap()["engine"],
            json!(ENGINE_NATIVE_CHILD)
        );
        assert_eq!(status.result().unwrap()["engine_frozen"], json!(false));

        let destroy = engine.call(
            "acos_destroy",
            &json!({"base": {"request_id": "r3", "session_id": "s_nc"}}),
            &ctx,
        );
        assert!(destroy.ok());
        assert_eq!(
            destroy.result().unwrap()["engine"],
            json!(ENGINE_NATIVE_CHILD)
        );
        assert_eq!(destroy.result().unwrap()["engine_frozen"], json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// METRO6: polling `acos_logs` on the same error asks Metro once. The work
    /// is done by `PendingRn::finish`, which has no session to hold.
    #[test]
    fn repeated_log_polls_symbolicate_one_error_once() {
        use super::PendingRn;
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(0));
        let count = Arc::clone(&requests);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                while !raw.ends_with(b"]}") {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                }
                *count.lock().unwrap() += 1;
                let body =
                    json!({"stack": [{"file": "App.js", "lineNumber": 26, "column": 4}]}).to_string();
                let _ = stream.write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                        .as_bytes(),
                );
            }
        });
        let record = |seq, tag: &str, message: String| acos_verify::backend::LogRecord {
            seq,
            timestamp_ms: seq,
            level: LogLevel::Error,
            tag: tag.to_string(),
            message,
        };
        assert!(
            PendingRn::from_records(&[record(1, "AcosFixture", "Error: x".into())], None, &[])
                .is_none()
        );

        let thrown = |seq| {
            record(
                seq,
                "ReactNativeJS",
                format!("TypeError: x\n    at onPress (http://localhost:{port}/index.bundle?platform=android:1:120)"),
            )
        };
        let memo = Mutex::default();
        let poll_with = |records: &[acos_verify::backend::LogRecord], configured, opened: &[u16]| {
            let mut reply = json!({});
            PendingRn::from_records(records, configured, opened)
                .expect("a React Native error")
                .finish(&memo, &mut reply);
            reply["rn"]["js_error"].clone()
        };
        // Guest log URL alone never authorizes a host request.
        let denied = poll_with(&[thrown(1)], None, &[]);
        assert_eq!(denied["symbolicated"], json!(false));
        assert_eq!(*requests.lock().unwrap(), 0);
        // Same occurrence on a different record seq is unauthorized if another port is opened.
        let wrong_port = poll_with(&[thrown(9)], Some(port + 1), &[port + 1]);
        assert_eq!(wrong_port["symbolicated"], json!(false));
        assert_eq!(*requests.lock().unwrap(), 0);

        // Authorized via host-configured `debug_http_host` (or opened `hostport`): asked once.
        let first = poll_with(&[thrown(1)], Some(port), &[]);
        assert_eq!(first["symbolicated"], json!(true), "{first}");
        assert_eq!(first["frames"][0]["file"], json!("App.js"));
        assert_eq!(poll_with(&[thrown(1)], Some(port), &[]), first);
        assert_eq!(*requests.lock().unwrap(), 1);
        // A later informational log naming another Metro never redirects the selected error.
        let later_hint = record(
            2,
            "ReactNative",
            format!("Loading from http://localhost:{}/index.bundle", port + 1),
        );
        let with_later = poll_with(&[thrown(1), later_hint], Some(port), &[port, port + 1]);
        assert_eq!(with_later, first);
        assert_eq!(*requests.lock().unwrap(), 1);
        // The same text thrown again is a new occurrence (authorized via opened hostport).
        let second = poll_with(&[thrown(1), thrown(3)], None, &[port]);
        assert_eq!(second["symbolicated"], json!(true));
        assert_eq!(*requests.lock().unwrap(), 2);
    }

    /// A frame that names no server is never mapped against a port the session
    /// merely opened: only the configured `debug_http_host` may answer for it.
    #[test]
    fn a_bare_bundle_frame_is_not_mapped_against_an_opened_port() {
        use super::PendingRn;
        use std::sync::Mutex;

        let (port, asked, release) = gated_metro();
        release.send(()).unwrap();
        let record = acos_verify::backend::LogRecord {
            seq: 1,
            timestamp_ms: 1,
            level: LogLevel::Error,
            tag: "ReactNativeJS".to_string(),
            message: "TypeError: x\n    at onPress (index.bundle:1:120)".to_string(),
        };
        let memo = Mutex::default();
        let poll = |configured, opened: &[u16]| {
            let mut reply = json!({});
            PendingRn::from_records(std::slice::from_ref(&record), configured, opened)
                .expect("a React Native error")
                .finish(&memo, &mut reply);
            reply["rn"]["js_error"].clone()
        };

        let unconfigured = poll(None, &[port]);
        assert_eq!(unconfigured["symbolicated"], json!(false), "{unconfigured}");
        assert_eq!(unconfigured["frames"][0]["file"], json!("index.bundle"));
        assert_eq!(unconfigured["frames"][0]["line"], json!(1));
        let reason = unconfigured["symbolication_reason"].as_str().unwrap();
        assert!(reason.contains("no configured `debug_http_host`"), "{reason}");
        assert!(asked.try_recv().is_err(), "metro was asked");

        // a fresh memo: the failure above is otherwise replayed for a while
        let memo = Mutex::default();
        let mut reply = json!({});
        PendingRn::from_records(std::slice::from_ref(&record), Some(port), &[])
            .expect("a React Native error")
            .finish(&memo, &mut reply);
        let mapped = &reply["rn"]["js_error"];
        assert_eq!(mapped["symbolicated"], json!(true), "{mapped}");
        assert_eq!(mapped["frames"][0]["file"], json!("App.js"));
        asked.try_recv().expect("metro was asked");
    }

    /// One `/symbolicate` answer, sent only once the returned sender fires; the
    /// receiver fires when the request has arrived.
    fn gated_metro() -> (
        u16,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (asked_tx, asked) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = [0u8; 1024];
            let _ = stream.read(&mut head);
            let _ = asked_tx.send(());
            let _ = released.recv_timeout(std::time::Duration::from_secs(10));
            let body =
                json!({"stack": [{"file": "App.js", "lineNumber": 26, "column": 4}]}).to_string();
            let _ = stream.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len())
                    .as_bytes(),
            );
        });
        (port, asked, release)
    }

    /// METRO6: a `memo` held past the budget never holds an `acos_logs` poll,
    /// before the Metro request or after it.
    #[test]
    fn pending_rn_finish_gives_up_on_a_busy_memo_at_its_deadline() {
        use super::PendingRn;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        let record = |port| {
            acos_verify::backend::LogRecord {
            seq: 1,
            timestamp_ms: 1,
            level: LogLevel::Error,
            tag: "ReactNativeJS".to_string(),
            message: format!("TypeError: x\n    at onPress (http://localhost:{port}/index.bundle?platform=android:1:120)"),
        }
        };
        let wait = Duration::from_secs(5);
        let poll = |memo: Arc<Mutex<acos_verify::symbolicate::SymbolicationMemo>>, port, budget| {
            let (done, reply) = std::sync::mpsc::channel();
            let line = record(port);
            std::thread::spawn(move || {
                let mut reply = json!({});
                PendingRn::from_records(&[line], Some(port), &[])
                    .unwrap()
                    .finish_within(budget, &memo, &mut reply);
                let _ = done.send(reply);
            });
            reply
        };

        // held before the poll: no request, an honest reason, back on time
        let (port, asked, _release) = gated_metro();
        let memo = Arc::new(Mutex::new(
            acos_verify::symbolicate::SymbolicationMemo::default(),
        ));
        let held = memo.lock().unwrap();
        let started = Instant::now();
        let reply = poll(Arc::clone(&memo), port, Duration::from_millis(100))
            .recv_timeout(wait)
            .expect("the poll returns while the memo is still held");
        assert!(started.elapsed() >= Duration::from_millis(100));
        assert_eq!(reply["rn"]["js_error"]["symbolicated"], json!(false));
        assert!(reply["rn"]["js_error"]["symbolication_reason"]
            .as_str()
            .unwrap()
            .contains("memo stayed busy"));
        assert!(asked.try_recv().is_err(), "Metro is not asked after the budget");
        drop(held);

        // taken while Metro is being asked: the answer still arrives on time
        let (port, asked, release) = gated_metro();
        let reply = poll(Arc::clone(&memo), port, Duration::from_millis(1500));
        asked.recv_timeout(wait).expect("Metro asked");
        let held = memo.lock().unwrap();
        release.send(()).unwrap();
        let reply = reply
            .recv_timeout(wait)
            .expect("the poll returns while the memo is still held");
        assert_eq!(reply["rn"]["js_error"]["symbolicated"], json!(true), "{reply}");
        drop(held);
    }

    /// METRO6: `PendingRn::finish` starts the budget before locking `memo` and
    /// releases `memo` before talking to Metro, so a memo hit never waits behind
    /// another poll's slow Metro request.
    #[test]
    fn pending_rn_finish_does_not_hold_memo_lock_across_metro_io() {
        use super::PendingRn;
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        // A Metro that says when it was asked and answers only when released.
        let (slow_port, slow_asked, release_slow) = gated_metro();

        let fast_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let fast_port = fast_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in fast_listener.incoming().flatten() {
                let body = json!({"stack": [{"file": "App.js", "lineNumber": 26, "column": 4}]})
                    .to_string();
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });

        let record = |seq, p| {
            acos_verify::backend::LogRecord {
            seq,
            timestamp_ms: seq,
            level: LogLevel::Error,
            tag: "ReactNativeJS".to_string(),
            message: format!("TypeError: x\n    at onPress (http://localhost:{p}/index.bundle?platform=android:1:120)"),
        }
        };

        let memo = Arc::new(Mutex::new(
            acos_verify::symbolicate::SymbolicationMemo::default(),
        ));
        let mut warm_reply = json!({});
        PendingRn::from_records(&[record(1, fast_port)], Some(fast_port), &[])
            .unwrap()
            .finish(&memo, &mut warm_reply);
        assert_eq!(warm_reply["rn"]["js_error"]["symbolicated"], json!(true));

        let slow_memo = Arc::clone(&memo);
        let (slow_done, slow_reply) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reply = json!({});
            let mut pending =
                PendingRn::from_records(&[record(2, slow_port)], Some(slow_port), &[]).unwrap();
            pending.symbolicator.timeout = std::time::Duration::from_secs(10);
            pending.finish(&slow_memo, &mut reply);
            let _ = slow_done.send(reply);
        });
        let wait = std::time::Duration::from_secs(5);
        slow_asked.recv_timeout(wait).expect("the slow poll reached Metro");
        let started = std::time::Instant::now();
        let mut hit_reply = json!({});
        PendingRn::from_records(&[record(1, fast_port)], Some(fast_port), &[])
            .unwrap()
            .finish(&memo, &mut hit_reply);
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "{:?}", started.elapsed());
        assert_eq!(hit_reply["rn"]["js_error"]["symbolicated"], json!(true));
        assert!(slow_reply.try_recv().is_err(), "the slow poll is still waiting for Metro");
        release_slow.send(()).unwrap();
        let slow = slow_reply.recv_timeout(wait).expect("the released poll ends");
        assert_eq!(slow["rn"]["js_error"]["symbolicated"], json!(true), "{slow}");
    }

    #[test]
    fn guest_token_rotation_rejects_stale_token_with_session_replaced() {
        let initial_token = new_launch_token();
        let token_slot = Mutex::new(initial_token.clone());

        // Matching token is accepted (idempotent launch retains the same guest token).
        let ok = check_expected_launch_token(
            "req-1",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "acos_annotations",
            &json!({ "expected_launch_token": initial_token }),
        );
        assert!(ok.is_none(), "matching token must be accepted");

        // Omitting expected_launch_token is also accepted for direct MCP callers.
        let omitted = check_expected_launch_token(
            "req-2",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "acos_annotations",
            &json!({}),
        );
        assert!(omitted.is_none(), "missing expected_launch_token must be accepted");

        // Simulate acos_reset rotating the guest token under the session lock.
        let rotated_token = new_launch_token();
        assert_ne!(initial_token, rotated_token);
        *token_slot.lock().unwrap() = rotated_token.clone();

        // Stale pre-reset token is rejected with SESSION_REPLACED.
        let rejected = check_expected_launch_token(
            "req-3",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "acos_annotations",
            &json!({ "expected_launch_token": initial_token }),
        )
        .expect("stale pre-reset token must be rejected");
        assert!(!rejected.ok());
        let err = rejected.error().expect("error envelope");
        assert_eq!(err.code, ErrorCode::SessionNotFound);
        assert!(
            err.message.contains("SESSION_REPLACED"),
            "expected SESSION_REPLACED message, got: {}",
            err.message
        );
        assert_eq!(
            err.details.as_ref().unwrap()["reason"],
            json!("SESSION_REPLACED")
        );

        // Fresh post-reset token is accepted.
        let accepted = check_expected_launch_token(
            "req-4",
            "sess-reset",
            Trust::Trusted,
            &token_slot.lock().unwrap(),
            "acos_annotations",
            &json!({ "expected_launch_token": rotated_token }),
        );
        assert!(accepted.is_none(), "post-reset token must be accepted");
    }
    #[test]
    fn type_checks_focus_on_the_fresh_post_action_tree() {
        use crate::engine::art::tests::art_bin_env_lock;
        use std::os::unix::fs::PermissionsExt;

        let dir = fb2_scratch("serve-type-fresh-tree");
        let png = dir.join("tiny.png");
        std::fs::write(&png, crate::engine::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-type-art.sh");
        let body = format!(
            "#!/bin/sh\n\
echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}}'\n\
while IFS= read -r line; do\n\
  case \"$line\" in\n\
    *'\"cmd\":\"tree\"'*)\n\
      echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"md5\":\"m1\",\"png\":\"{png}\",\"tree\":{{\"nodes\":[{{\"id\":\"field\",\"class\":\"android.widget.EditText\",\"text\":\"\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"focused\":true,\"window\":\"main\",\"children\":[]}}]}}}}'\n\
      ;;\n\
    *'\"cmd\":\"type_text\"'*)\n\
      echo '{{\"ok\":true,\"cmd\":\"type_text\",\"frame_seq\":2,\"probe_seq\":2,\"md5\":\"m2\",\"png\":\"{png}\",\"tree\":{{\"nodes\":[{{\"id\":\"field\",\"class\":\"android.widget.EditText\",\"text\":\"\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"focused\":false,\"window\":\"main\",\"children\":[]}}]}},\"gesture\":{{\"seqs\":[1],\"acks\":[{{\"seq\":1,\"handled\":false,\"latency_us\":10}}]}},\"settle\":{{\"mode\":\"strict\",\"settled\":true,\"bound\":\"event\",\"first_change_ms\":1}}}}'\n\
      ;;\n\
    *'\"cmd\":\"close\"'*)\n\
      echo '{{\"ok\":true,\"cmd\":\"close\"}}'\n\
      exit 0\n\
      ;;\n\
    *)\n\
      echo '{{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}}'\n\
      ;;\n\
  esac\n\
done\n",
            png = png.display()
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();

        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        session.frame().expect("bind focused pre-action tree");
        let error = type_text(&mut session, &json!({"text": "abc"}), &[])
            .expect_err("focus lost after typing must not pass");
        assert_eq!(error.code(), ErrorCode::InputNotHandled);
        let details = error.to_protocol_error().details.expect("details");
        assert_eq!(details["focused_node"], Value::Null);
        assert_eq!(details["acks"][0]["handled"], json!(false));

        let empty = type_text(&mut session, &json!({"text": ""}), &[])
            .expect_err("empty text is a caller error");
        assert_eq!(empty.code(), ErrorCode::InvalidArgument);
        let details = empty.to_protocol_error().details.expect("details");
        assert_eq!(details["field"], json!("text"));

        let _ = session.close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settle_timeout_ms_rejects_zero_negative_and_non_integer_values() {
        for bad in [
            json!({"settle_timeout_ms": 0}),
            json!({"settle_timeout_ms": -5}),
            json!({"settle_timeout_ms": 1.5}),
            json!({"settle_timeout_ms": "10"}),
        ] {
            let error = settle_timeout_arg(&bad).expect_err(&format!("{bad} must be rejected"));
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad}");
            let details = error.to_protocol_error().details.expect("details");
            assert_eq!(details["field"], json!("settle_timeout_ms"), "{bad}");
            assert!(details["reason"].as_str().is_some(), "{bad}: {details}");
        }
        let too_large = settle_timeout_arg(&json!({"settle_timeout_ms": 900000}))
            .expect_err("above the schema maximum must be rejected");
        assert_eq!(too_large.code(), ErrorCode::InvalidArgument);
        let details = too_large.to_protocol_error().details.expect("details");
        assert_eq!(details["field"], json!("settle_timeout_ms"));
        assert_eq!(
            settle_timeout_arg(&json!({})).unwrap(),
            None
        );
        assert_eq!(
            settle_timeout_arg(&json!({"settle_timeout_ms": null})).unwrap(),
            None
        );
        assert_eq!(
            settle_timeout_arg(&json!({"settle_timeout_ms": 200})).unwrap(),
            Some(200)
        );
    }

    #[test]
    fn nested_action_from_file_is_treated_as_secret_file_input() {
        assert!(secret_file_input(&json!({"from_file": "/allowed/a.txt"})));
        assert!(secret_file_input(
            &json!({"action": {"kind": "type", "from_file": "/allowed/a.txt"}})
        ));
        assert!(!secret_file_input(&json!({"from_file": null})));
        assert!(!secret_file_input(
            &json!({"action": {"kind": "type", "from_file": null}})
        ));
        assert!(!secret_file_input(&json!({"action": {"kind": "type", "clear": true}})));
        assert!(!secret_file_input(&json!({"action": {"kind": "tap"}})));
    }

    #[test]
    fn corrupt_final_dump_is_invalid_evidence_not_an_empty_buffer() {
        let dir = repo_root_for_test().join(format!(
            "serve-corrupt-dump-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art-frames")).unwrap();
        std::fs::write(
            dir.join("art-frames/logd-final.jsonl"),
            "{\"seq\":1,\"tag\":\"t\",\"message\":\"ok\"}\nnot json\n",
        )
        .unwrap();
        let error = flush_logcat_from_final(&dir).expect_err("corrupt dump must fail");
        assert_eq!(error.reason, "dump_invalid", "{}", error.detail);
        assert!(!dir.join("logs/logcat.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launch_display_argument_validation() {
        assert_eq!(display_override_arg(&json!({})).unwrap(), None);
        assert_eq!(display_override_arg(&json!({"display": null})).unwrap(), None);
        let parsed = display_override_arg(&json!({"display": "1125x2436"}))
            .unwrap()
            .expect("plain display");
        assert_eq!(
            (parsed.width, parsed.height, parsed.density_dpi),
            (1125, 2436, 420)
        );
        let parsed = display_override_arg(&json!({"display": "1125x2436@420"}))
            .unwrap()
            .expect("density display");
        assert_eq!(parsed.width, 1125);
        assert_eq!(parsed.height, 2436);
        for bad in [
            json!({"display": ""}),
            json!({"display": "not-a-size"}),
            json!({"display": "0x2436"}),
            json!({"display": 1125}),
            json!({"display": ["1125x2436"]}),
        ] {
            let error = display_override_arg(&bad).expect_err("invalid display");
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad}");
            let protocol = error.to_protocol_error();
            let details = protocol.details.expect("details");
            assert_eq!(details["field"], json!("display"), "{bad}");
        }
    }

    fn repo_root_for_test() -> std::path::PathBuf {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cache = dir.join(".cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::canonicalize(&cache).unwrap_or(cache)
    }
}
