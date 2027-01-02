//! Real-ART sessions behind `raydo serve` (W50).
//!
//! `raydo serve` is the daemon/MCP transport agents actually use. Before W50 it
//! held only [`raydo_mcp::SessionBackend`] sessions (the frozen Rust VM
//! `AgentSession`), so every launch through the socket died in the Rust VM and
//! no agent could reach a verdict. This module puts the **same real-ART
//! machinery** `raydo verify --engine art` already uses
//! ([`super::art::ArtSession`], one `raydo-art launch --interactive` guest per
//! session, the line-JSON tree/tap/frames protocol) behind the socket:
//!
//! * the default engine is `art`; the Rust VM stays reachable only through an
//!   explicit `engine: "rust-vm"`, and every reply from it is labelled
//!   `engine: "rust-vm, frozen"`;
//! * an unknown engine is a structured `UNSUPPORTED_BACKEND`, never a silent
//!   fallback to another engine;
//! * a verb ART cannot do (`raydo_swipe`) returns a structured
//!   `UNSUPPORTED_BACKEND` naming the missing capability, never a fake success;
//! * every reply carries `engine`, `trust` and the evidence label
//!   (`host-pixel` when the reply hands over host-observed pixels,
//!   `guest-asserted` for the guest's own tree/logs/input acks), matching the
//!   provenance labels `verify` records (`crates/raydo-cli/src/trust.rs`);
//! * `raydo_reset` is the engine's honest reset: the guest process is stopped and
//!   the same APK is launched again in a fresh process with session-owned
//!   app-data (preserved by `task`, replaced by clearing scopes), so
//!   the frame after a reset is provably newer than the one before it;
//! * `raydo_destroy` closes the guest and reports the teardown check
//!   (process group empty) — a survivor is a failure, never a quiet success.
//!
//! One ART guest per serve session id. The guest is owned by an
//! `Arc<Mutex<ArtSession>>`, so two connections addressing the same session
//! serialise instead of racing two input streams into one app.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use raydo_mcp::{CallContext, SessionBackend as LegacyBackend};
use raydo_protocol::commands::ResetScope;
use raydo_protocol::reply::{self, TreeShapeOptions};
use raydo_protocol::ui::{Bounds, UiNode, UiTree};
use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, LogLevel, Metrics, ProtocolError,
    Selector,
};
use raydo_verify::backend::LogRecord;
use raydo_verify::BackendError;
use serde_json::{json, Value};

use crate::trust::Trust;

use super::art::{
    m5_now_us, m5_trace, p3_enabled, p3_trace, ArtSession, GuestExit, APP_CTL,
};
use super::zygote_host::ZygoteHost;
use super::{Engine, SessionBackend};

mod adb_ops;
pub(crate) use adb_ops::{GuestView, LogBatch, NO_APP};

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

struct OwnedSplitDir(PathBuf);

impl Drop for OwnedSplitDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A socket session held by this daemon.
struct HeldArtSession {
    /// The APK that the app runs now: the launched one, or the last reloaded one.
    apk: Mutex<PathBuf>,
    splits: Vec<PathBuf>,
    split_report: Option<Value>,
    _split_extract_dir: Option<OwnedSplitDir>,
    /// Where this guest's frames and its `session-exit.json` go. Needed to
    /// classify a lost guest (W55).
    artifacts: PathBuf,
    trust: Trust,
    /// The agent's `raydo_launch {label}` (empty when unset): the human handle
    /// `session list` / `raydo_status` print beside the session id.
    label: Mutex<String>,
    /// Optional sanitized display name for `raydo view`.
    device_name: Mutex<Option<String>>,
    /// When the current launch started (ms since the epoch), for the `age_s`
    /// column of `session list`.
    started_ms: Mutex<u64>,
    /// SERVELEAK2/F3: the identity of the **launch** that currently owns this
    /// session id. Every `raydo_launch` renews it, `session_list` reports it and a
    /// client that launched the session records it, so a client whose launch was
    /// replaced by another one can tell that the session is no longer its guest
    /// (and must not destroy it on exit).
    launch_token: Mutex<String>,
    /// Per-guest-instance token published in `LiveEntry.launch_token`. Unlike
    /// `launch_token` (which renews on idempotent relaunch of the same live
    /// guest), `guest_token` changes only when a brand-new guest process takes
    /// over the session id (a replacement launch or `raydo_reset`), letting
    /// interactive `raydo view` sockets reject commands targeted at a replaced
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
    /// METRO6: `raydo_logs` symbolication results. Its own lock, so Metro is
    /// never contacted while `session` is held.
    rn_symbols: Mutex<raydo_verify::symbolicate::SymbolicationMemo>,
    /// Per-session host-side visual annotation store (`raydo_annotations`).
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
    fn apk(&self) -> PathBuf {
        self.apk.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Record a (re)launch: its agent label and its start time. A launch on a
    /// live session is a new launch, so age restarts (the same rule
    /// `raydo_status` uses for its owned sessions).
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
    identity: raydo_mcp::identity::Identity,
    /// VIEW1a: the live-view registry this daemon publishes its sessions to
    /// (`$XDG_RUNTIME_DIR/raydo/live`, protocol v1 §5). It writes nothing until a
    /// session reaches ready.
    live: crate::live_registry::LiveRegistry,
    art: Mutex<HashMap<String, Arc<HeldArtSession>>>,
    routes: Mutex<HashMap<String, Route>>,
    /// ZPROD3: the daemon owns the persistent zygote keepers (`RAYDO_ART_ZYGOTE=on`).
    /// One keeper per `ZygoteKey`, closed on serve exit: a keeper outlives
    /// sessions, never a serve.
    zygote: Arc<ZygoteHost>,
    /// Daemon Unix socket path published in `LiveEntry` so `raydo view` can route
    /// interactive panel input back through this daemon's existing input path.
    serve_socket: Option<PathBuf>,
    /// The adb endpoints of this daemon (`raydo serve --adb`); empty without it.
    adb: std::sync::OnceLock<Arc<crate::adb::AdbManager>>,
    /// Stopped adb sessions, by session id: what the next launch starts on.
    parked: Mutex<HashMap<String, adb_ops::ParkedGuest>>,
}

impl ServeEngine {
    /// Build the multiplexer.
    ///
    /// `artifacts_root` is where ART frame mirrors go; the default is
    /// `$RAYDO_RUNTIME_DIR/art-sessions`, inside the daemon's private runtime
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
    /// (`raydo session …`, the MCP server's private daemon) instead of an
    /// operator running `raydo serve` in a terminal.
    pub fn with_identity(
        legacy: Arc<LegacyBackend>,
        default_engine: Engine,
        max_sessions: usize,
        artifacts_root: PathBuf,
        auto_started: bool,
    ) -> Self {
        // ZPROD3: keepers live inside the daemon's private runtime directory.
        let zygote = Arc::new(ZygoteHost::for_artifacts(&artifacts_root));
        let identity = raydo_mcp::identity::Identity::daemon(default_engine.as_str(), auto_started);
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
            adb: std::sync::OnceLock::new(),
            parked: Mutex::new(HashMap::new()),
        }
    }

    /// Record the daemon's Unix socket path so `LiveEntry` advertises where
    /// `raydo view` should deliver interactive panel input.
    pub fn set_serve_socket(&mut self, socket: PathBuf) {
        self.serve_socket = Some(socket);
    }

    /// This daemon's identity (REL3D).
    #[must_use]
    pub fn identity(&self) -> &raydo_mcp::identity::Identity {
        &self.identity
    }

    /// Number of sessions held (ART + legacy). Used by the idle-exit check and
    /// the `--max-sessions` cap; it never probes a guest.
    pub fn session_count(&self) -> usize {
        let art = self.art.lock().unwrap_or_else(|e| e.into_inner()).len();
        art + self.legacy.session_count()
    }

    /// Reap the Session Controllers that ended on their own, so none stays a
    /// zombie until the next request. The session keeps the exit status and
    /// still reports the loss. A session that answers a request is skipped.
    pub fn reap_ended(&self) {
        let map = self.art.lock().unwrap_or_else(|e| e.into_inner());
        for held in map.values() {
            if let Ok(mut session) = held.session.try_lock() {
                session.child_exit_status();
            }
        }
    }

    /// Close every held ART guest (daemon shutdown). Returns how many were
    /// closed. The legacy backend's sessions die with the process as before.
    pub fn shutdown(&self) -> usize {
        if let Some(adb) = self.adb.get() {
            adb.shutdown();
        }
        let held: Vec<(String, Arc<HeldArtSession>)> = {
            let mut map = self.art.lock().unwrap_or_else(|e| e.into_inner());
            map.drain().collect()
        };
        let count = held.len();
        for (id, held) in held {
            let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
            let _ = session.close();
            eprintln!("raydo serve: closed ART session {id}");
        }
        self.routes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.parked_guests().clear();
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
                    "raydo serve: live view: cannot publish session {id} to {}: {error}",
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
            // `raydo view` runs in its own working directory, so a relative
            // `RAYDO_SERVE_ARTIFACTS` must be resolved here.
            artifacts_dir: Some(
                std::path::absolute(&held.artifacts)
                    .unwrap_or_else(|_| held.artifacts.clone())
                    .display()
                    .to_string(),
            ),
            tree_snapshot: None,
        }
    }

    /// `raydo_reset`: the guest process is replaced in place, so it gets a new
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
            self.unpublish_guest(id, held);
        }
        outcome
    }

    /// Remove the live-view registry entry of a session that lost its guest.
    fn unpublish_guest(&self, id: &str, held: &HeldArtSession) {
        let Some(published) = held.published_guest_token() else {
            return;
        };
        match self.live.remove_if_token(id, Some(&published)) {
            Ok(_) => held.set_published_guest_token(PublishedGuestToken::Gone),
            Err(error) => {
                eprintln!("raydo serve: live view: cannot remove session {id}: {error}");
            }
        }
    }

    /// `raydo_service_ctl {module: app, op: reload}`. A reload that starts the
    /// app again replaces the guest, so it gets a new identity as in
    /// [`Self::reset_guest`]; a swap keeps the process and its identity.
    fn reload_app(
        &self,
        id: &str,
        held: &HeldArtSession,
        session: &mut ArtSession,
        args: &Value,
        allowed_roots: &[PathBuf],
    ) -> Result<Value, BackendError> {
        let mut args = args.clone();
        if let Some(raw) = args.pointer("/args/apk").and_then(Value::as_str) {
            let apk = raydo_mcp::safety::validate_path(raw, allowed_roots)
                .map_err(|reason| files_unsafe_path(reason, "apk", allowed_roots))?;
            args["args"]["apk"] = json!(apk);
        }
        let before = session.guest_pid();
        let outcome = core_service_ctl(session, &args);
        if session.guest_pid() != before {
            let _ = held.rotate_guest_token();
            if session.guest_pid().is_some() {
                self.republish_reset_guest(id, held, session);
            } else {
                self.unpublish_guest(id, held);
            }
        }
        *held.apk.lock().unwrap_or_else(|e| e.into_inner()) = session.apk_path().to_path_buf();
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
                eprintln!("raydo serve: live view: cannot republish session {id}: {error}");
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
            eprintln!("raydo serve: live view: cannot update session {id} activity: {error}");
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
                // costs. `raydo session list` (text) prints exactly these.
                "label": held.label(),
                "age_s": held.age_s(),
                "guest_rss_kb": session.guest_pid().and_then(guest_rss_kb),
                "apk": held.apk().display().to_string(),
                "stage_reached": "first_frame",
                "frame_seq": if exit.is_some() {
                    0
                } else {
                    session.frame_info().map(|f| f.0).unwrap_or(0)
                },
                "engine": ENGINE_ART,
                "abi": session.abi(),
                "translated": session.translated(),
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
            if let (Some(adb), Some(row)) = (self.adb.get(), sessions.last_mut()) {
                row["adb"] = adb.info(id);
            }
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

        if tool == raydo_mcp::identity::TOOL_HELLO {
            // REL3D: identity before any request. The client compares this with
            // its own build and refuses to use a daemon built from other code.
            return Envelope::pass(
                request_id,
                ProtocolBackend::RaydoNative,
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
                ProtocolBackend::RaydoNative,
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
                ProtocolBackend::RaydoNative,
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
            if tool != "raydo_destroy" {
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
            "raydo_launch" => {
                let envelope = self.call_launch(&request_id, &id, args, ctx, explicit);
                self.classify_debugger_stop(&id, envelope)
            }
            "raydo_destroy" => self.call_destroy(&request_id, &id, args, ctx),
            "panel_touch" | "panel_key" | "panel_text" | "panel_rotate" | "panel_capability" => {
                if let Some(held) = held {
                    let envelope = self.call_panel(&request_id, &id, &held, tool, args);
                    return self.classify_debugger_stop(&id, envelope);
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
                    let envelope =
                        self.call_art(&request_id, &id, &held, tool, args, &ctx.allowed_roots);
                    return self.classify_debugger_stop(&id, envelope);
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
                        "Call raydo_launch with this base.session_id first (the default engine \
                         is art). Use `engine: \"rust-vm\"` only if you explicitly want the \
                         frozen Rust VM.",
                    );
                }
                let envelope = self.call_legacy(&request_id, &id, tool, args, ctx);
                self.classify_debugger_stop(&id, envelope)
            }
        }
    }

    /// While a JDWP debugger is attached, a request that times out is reported
    /// as `STOPPED_BY_DEBUGGER` instead of a false app timeout/ANR. A settled
    /// observation that timed out also carries the marker so callers know why.
    fn classify_debugger_stop(&self, id: &str, mut envelope: Envelope) -> Envelope {
        let attached = self.adb.get().is_some_and(|adb| adb.jdwp_attached(id));
        if !attached {
            return envelope;
        }
        if let Some(error) = envelope.error() {
            if !matches!(error.code, ErrorCode::Timeout | ErrorCode::AppNotResponding) {
                return envelope;
            }
            let mut details = error.details.clone().unwrap_or_else(|| json!({}));
            if !details.is_object() {
                details = json!({"detail": details});
            }
            if let Some(object) = details.as_object_mut() {
                object.insert("reason".into(), json!("stopped_by_debugger"));
                object.insert("stopped_by_debugger".into(), json!(true));
                object.insert("original_code".into(), json!(error.code.as_str()));
                object.insert("original_message".into(), json!(error.message));
            }
            let new_error = ProtocolError::new(
                ErrorCode::StoppedByDebugger,
                "a debugger is attached; the app did not answer; it may be stopped at a breakpoint",
            )
            .with_details(details);
            let mut rebuilt = Envelope::failure(
                envelope.request_id().to_string(),
                envelope.backend(),
                envelope.fidelity(),
                new_error,
                envelope.metrics(),
            );
            if let Some(session_id) = envelope.session_id() {
                rebuilt = rebuilt.with_session_id(session_id.to_string());
            }
            if let Some(isolation) = envelope.isolation() {
                rebuilt = rebuilt.with_isolation(isolation);
            }
            if let Some(frame) = envelope.frame() {
                rebuilt = rebuilt.with_frame(frame.clone());
            }
            if let Some(evidence) = envelope.evidence() {
                rebuilt = rebuilt.with_evidence(evidence.clone());
            }
            if !envelope.capabilities_used().is_empty() {
                rebuilt =
                    rebuilt.with_capabilities(envelope.capabilities_used().iter().cloned());
            }
            if let Some(result) = envelope.result() {
                rebuilt = rebuilt.with_value_result(result.clone());
            }
            envelope = rebuilt;
        } else if let Some(result) = envelope.result_mut() {
            let unsettled = result.pointer("/settle/settled").and_then(Value::as_bool)
                == Some(false);
            if unsettled {
                if let Some(object) = result.as_object_mut() {
                    object.insert("stopped_by_debugger".into(), json!(true));
                }
                if let Some(settle) = result.get_mut("settle").and_then(Value::as_object_mut) {
                    settle.insert(
                        "warning".into(),
                        json!(
                            "a debugger is attached; the app did not answer; it may be stopped at \
                             a breakpoint"
                        ),
                    );
                }
            }
        }
        envelope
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
                "raydo_launch needs a string `apk`",
                json!({"field": "apk"}),
            );
        };
        // ART loads the APK's own libraries, so `native`, `flutter` and `rn` pick
        // nothing there: the launch ignores them with a warning. Only a daemon
        // whose default is the Rust VM still sends the first two to the confined
        // child.
        let rust_loader = args.get("native").and_then(Value::as_bool).unwrap_or(false);
        let explicit_flutter = args
            .get("flutter")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let legacy_requested =
            (rust_loader || explicit_flutter) && self.default_engine == Engine::RustVm;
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
            return self.call_legacy(request_id, id, "raydo_launch", args, ctx);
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
        // to the process's `RAYDO_WM_INSETS` (and then the compile-time default)
        // so `raydo verify` and a direct `raydo-art launch` agree.
        let insets: &'static str = match args.get("insets").and_then(Value::as_str) {
            None => match crate::engine::art::insets_mode_from_env() {
                "report" => "report",
                _ => "carve",
            },
            Some(value) => match raydo_services::wms::parse_insets_mode(value) {
                Some(raydo_services::wms::InsetsMode::Carve) => "carve",
                Some(raydo_services::wms::InsetsMode::Report) => "report",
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
                    match raydo_mcp::safety::validate_path(raw, &ctx.allowed_roots) {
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
        let app_files: Vec<raydo_protocol::AppFile> = match args.get("app_files") {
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
        // `raydo-art launch --idle-kill-seconds` takes. An explicit JSON `null`
        // means "not provided" (JSON has no absent-vs-None distinction for a
        // client that serialises an `Option` naively), never 0 and never an
        // invalid integer: the old reading rejected `null` and broke every
        // `raydo launch --keep` (GL1).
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
        let stable_for_ms = match stable_for_arg(args) {
            Ok(ms) => ms,
            Err(value) => {
                return art_failure(
                    request_id,
                    Some(id),
                    trust,
                    ErrorCode::InvalidArgument,
                    "stable_for_ms must be an integer in 0..=600000 (0 or absent adds no                          wait)"
                        .to_string(),
                    json!({"field": "stable_for_ms", "value": value}),
                )
            }
        };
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
        let apk_input = match raydo_mcp::safety::validate_path(apk_arg, &ctx.allowed_roots) {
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
        let raw_splits: Vec<std::path::PathBuf> = match args.get("splits") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let Some(raw) = item.as_str() else {
                        return art_failure(
                            request_id,
                            Some(id),
                            trust,
                            ErrorCode::InvalidArgument,
                            format!("splits[{index}] must be a string APK path"),
                            json!({"field": format!("splits[{index}]")}),
                        );
                    };
                    match raydo_mcp::safety::validate_path(raw, &ctx.allowed_roots) {
                        Ok(path) => out.push(path),
                        Err(reason) => {
                            return art_failure(
                                request_id,
                                Some(id),
                                trust,
                                ErrorCode::UnsafePath,
                                format!("refusing split APK path `{raw}`: {reason}"),
                                json!({"field": format!("splits[{index}]"), "apk": raw}),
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
                        "splits must be an array of APK paths (got {})",
                        json_kind(other)
                    ),
                    json!({"field": "splits"}),
                )
            }
        };
        let extra_package_splits: std::collections::BTreeMap<String, Vec<PathBuf>> =
            match args.get("_extra_package_splits") {
                Some(Value::Object(map)) => {
                    let mut out = std::collections::BTreeMap::new();
                    for (pkg, val) in map {
                        let Some(items) = val.as_array() else {
                            continue;
                        };
                        let mut paths = Vec::with_capacity(items.len());
                        for item in items {
                            if let Some(raw) = item.as_str() {
                                if let Ok(path) =
                                    raydo_mcp::safety::validate_path(raw, &ctx.allowed_roots)
                                {
                                    paths.push(path);
                                }
                            }
                        }
                        if !paths.is_empty() {
                            out.insert(pkg.clone(), paths);
                        }
                    }
                    out
                }
                _ => std::collections::BTreeMap::new(),
            };
        let (apk, splits, split_report, split_extract_dir) = if raw_splits.is_empty()
            && apk_input.is_file()
            && !raydo_apk::is_archive_path(&apk_input)
        {
            (apk_input, Vec::new(), None, None)
        } else {
            let mut inputs = Vec::with_capacity(1 + raw_splits.len());
            inputs.push(apk_input.clone());
            inputs.extend(raw_splits);
            let extract_path = self.artifacts_root.join(format!(
                ".splits-{}-{}",
                sanitize_session_id(id),
                new_launch_token()
            ));
            let needs_extract = inputs.iter().any(|p| raydo_apk::is_archive_path(p));
            let extract_dir = if needs_extract {
                if let Err(e) = std::fs::create_dir_all(&extract_path) {
                    return art_failure(
                        request_id,
                        Some(id),
                        trust,
                        ErrorCode::ApkIo,
                        format!("cannot create split extraction directory: {e}"),
                        json!({"apk": apk_arg}),
                    );
                }
                Some(OwnedSplitDir(extract_path))
            } else {
                None
            };
            let abi_policy = crate::root::abi_policy();
            let selector = raydo_apk::SplitSelector::from_policy(
                &abi_policy,
                display_override
                    .map(|d| d.density_dpi as u32)
                    .unwrap_or(420),
                "en",
            );
            let resolved = match raydo_apk::resolve_package_inputs(
                &inputs,
                &selector,
                extract_dir.as_ref().map(|d| d.0.as_path()),
            ) {
                Ok(resolved) => resolved,
                Err(err) => {
                    let code = ErrorCode::from_str_opt(err.code()).unwrap_or(ErrorCode::Internal);
                    return art_failure(
                        request_id,
                        Some(id),
                        trust,
                        code,
                        err.message().to_string(),
                        json!({"apk": apk_arg}),
                    );
                }
            };
            let report = if !resolved.apks.selected.is_empty() || !resolved.apks.skipped.is_empty()
            {
                Some(json!({
                    "selected": resolved.apks.selected,
                    "skipped": resolved.apks.skipped,
                }))
            } else {
                None
            };
            (
                resolved.apks.base,
                resolved.apks.splits,
                report,
                extract_dir,
            )
        };
        let mut replaced_guest: Option<Value> = None;
        let mut replace_with_new_splits = false;
        if let Some(held) = self.held(id) {
            let dead = {
                let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
                let exit = session.liveness();
                if let Some(exit) = exit {
                    let discarded = session.invalidate_frame();
                    let classified = crate::failure::classify_session_exit(&held.artifacts)
                        .or_else(|| {
                            exit.exit_code.or(exit.signal).and_then(|_| {
                                crate::failure::classify_child_exit(exit_status(&exit))
                            })
                        });
                    let mut details = json!({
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
                    });
                    if held.apk() != apk || held.splits != splits {
                        details["previous_apk"] = json!(held.apk().display().to_string());
                        details["replaced_by_apk"] = json!(apk.display().to_string());
                    }
                    Some(details)
                } else if held.apk() != apk || held.splits != splits {
                    let same_package = replace
                        && raydo_apk::Apk::open(&apk)
                            .and_then(|opened| opened.manifest())
                            .is_ok_and(|manifest| manifest.package == session.package());
                    if same_package {
                        replace_with_new_splits = true;
                        None
                    } else {
                        return with_hint(
                            art_failure(
                                request_id,
                                Some(id),
                                held.trust,
                                ErrorCode::InvalidArgument,
                                format!(
                                    "session `{id}` already runs {} and a live guest cannot switch to {}; \
                                     run `raydo session destroy {id}` before launching another APK",
                                    held.apk().display(),
                                    apk.display()
                                ),
                                json!({
                                    "held_apk": held.apk().display().to_string(),
                                    "requested_apk": apk.display().to_string(),
                                }),
                            ),
                            &format!(
                                "One live serve session is one ART guest. Pass `replace: true` to update \
                                 the same package with a different split set, or run `raydo session destroy {id}` \
                                 (MCP `raydo_destroy`) before launching another package."
                            ),
                        );
                    }
                } else {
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
                        "animations is launch-time: call raydo_destroy for this session id, then \
                         raydo_launch with the new choice.",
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
                        "extra_apks is launch-time: call raydo_destroy for this session id, \
                         then raydo_launch with the package set you want.",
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
                        "idle_kill_seconds is launch-time: call raydo_destroy for this session id, \
                         then raydo_launch with the value you want.",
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
                        "intent_action/data/extras are launch-time: call raydo_destroy for this                          session id, then raydo_launch with the Intent you want.",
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
                        "insets is launch-time: call raydo_destroy for this session id, then \
                         raydo_launch with the new choice.",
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
                        "theme is launch-time on raydo_launch: use raydo_service_ctl {module: \"ui\", op: \"set_theme\", args: {\"theme\": \"dark\"|\"light\"}} for a live change, or raydo_destroy then raydo_launch.",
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
                        "display is launch-time: call raydo_destroy for this session id, then raydo_launch with the display you want.",
                    );
                }
                session.set_settle_timeout(settle_timeout_ms);
                None
                }
            };
            match dead {
                None if replace_with_new_splits => {
                    let _ = self.park_guest(id);
                }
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
                            Ok(tree) => {
                                let tree = match stable_tree(
                                    &mut session,
                                    tree,
                                    stable_for_ms,
                                    settle,
                                    pixels,
                                ) {
                                    Ok(tree) => tree,
                                    Err(StableError::Exited(exit)) => {
                                        return guest_exit_envelope(
                                            request_id,
                                            id,
                                            &held,
                                            &mut session,
                                            "raydo_launch",
                                            &exit,
                                        );
                                    }
                                    Err(StableError::Read(error)) => {
                                        return art_error(request_id, Some(id), held.trust, &error);
                                    }
                                };
                                launch_reply(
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
                                )
                            }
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
                            "Use `raydo_files {op: \"push\", restart_task: true}` to seed this live \
                             session, or pass `replace: true` on raydo_launch so the guest restarts \
                             after seeding.",
                        );
                    }
                    self.publish_live(id, &held, &session);
                    return match session.ensure_launch_tree(settle, pixels) {
                        Ok(tree) => {
                            let tree = match stable_tree(
                                &mut session,
                                tree,
                                stable_for_ms,
                                settle,
                                pixels,
                            ) {
                                Ok(tree) => tree,
                                Err(StableError::Exited(exit)) => {
                                    return guest_exit_envelope(
                                        request_id,
                                        id,
                                        &held,
                                        &mut session,
                                        "raydo_launch",
                                        &exit,
                                    );
                                }
                                Err(StableError::Read(error)) => {
                                    return art_error(request_id, Some(id), held.trust, &error);
                                }
                            };
                            launch_reply(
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
                            )
                        }
                        Err(error) => art_error(request_id, Some(id), held.trust, &error),
                    };
                }
                Some(details) => {
                    // Dead: drop the held session (dropping closes and reaps the
                    // process group) and start a fresh guest for the APK.
                    let different_apk = held.apk() != apk;
                    self.art
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(id);
                    let mut session = held.session.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = session.teardown();
                    if different_apk {
                        self.parked_guests().remove(id);
                    }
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
        // ADR-0029 item 4: `raydo_launch {services: [...]}`. The shapes are
        // validated here so a bad spec is INVALID_ARGUMENT before a guest
        // exists, and the launcher refuses an unknown module/profile itself.
        let services = match args.get("services") {
            None => Vec::new(),
            Some(value) => match raydo_services::module::ModuleSpec::parse_list(value) {
                Ok(specs) => specs
                    .iter()
                    .map(raydo_services::module::ModuleSpec::to_json)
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
        let parked = self.parked_guests().remove(id);
        let wait_for_debugger = args
            .get("wait_for_debugger")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (jdwp_control, jdwp_prepared) = match self.adb.get() {
            Some(adb) => match adb.jdwp_control_for(id) {
                Ok((path, fresh)) => (Some(path), Some(fresh)),
                Err(error) => {
                    eprintln!("raydo serve: adb: jdwp control socket for {id}: {error}");
                    (None, None)
                }
            },
            None => (None, None),
        };
        match ArtSession::start_with_splits_session_and_rn(
            &apk,
            &splits,
            &extra_apks,
            &extra_package_splits,
            &artifacts,
            animations,
            insets,
            theme,
            display_override,
            idle_kill_seconds,
            Some(Arc::clone(&self.zygote)),
            // NET3: the relay session takes this session's id, so `raydo_net`
            // addresses the network of the session the caller holds.
            Some(id),
            &services,
            &launch_intent,
            None,
            parked.as_ref().map(|parked| parked.data.path()),
            &app_files,
            jdwp_control.as_deref(),
            wait_for_debugger,
        ) {
            Ok(mut session) => {
                let parked_args = parked.map(|parked| {
                    if session
                        .app_data_dir()
                        .is_none_or(|path| path == parked.data.path())
                    {
                        session.set_app_data(parked.data);
                    }
                    parked.args
                });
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
                        let data = session.take_app_data();
                        let evidence = session.keep_launch_failure_evidence(&error);
                        if let Some(data) = data {
                            let failed_log = session.log_batch(0).ok();
                            self.parked_guests().insert(
                                id.to_string(),
                                adb_ops::ParkedGuest {
                                    data,
                                    args: parked_args.unwrap_or_else(|| json!({})),
                                    failed_log,
                                },
                            );
                        }
                        if let (Some(adb), Some(fresh)) = (self.adb.get(), jdwp_prepared) {
                            adb.abort_prepared(id, fresh);
                        }
                        return art_error_with_launch_evidence(
                            request_id,
                            Some(id),
                            trust,
                            &error,
                            evidence,
                        );
                    }
                };
                let started = match stable_tree(
                    &mut session,
                    started,
                    stable_for_ms,
                    settle,
                    pixels,
                ) {
                    Ok(tree) => tree,
                    Err(StableError::Exited(exit)) => {
                        return guest_exit_envelope_at(
                            request_id,
                            id,
                            trust,
                            &artifacts,
                            &mut session,
                            "raydo_launch",
                            &exit,
                        );
                    }
                    Err(StableError::Read(error)) => {
                        return art_error(request_id, Some(id), trust, &error);
                    }
                };
                let held = Arc::new(HeldArtSession {
                    apk: Mutex::new(apk.clone()),
                    splits: splits.clone(),
                    split_report: split_report.clone(),
                    _split_extract_dir: split_extract_dir,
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
                let adb = self
                    .adb
                    .get()
                    .map(|adb| adb.attach(id, &apk, &splits, &extra_apks));
                let mut guard = held.session.lock().unwrap_or_else(|e| e.into_inner());
                let mut reply = launch_reply(
                    request_id,
                    id,
                    &held,
                    &mut guard,
                    &started,
                    true,
                    false,
                    replace_with_new_splits,
                    false,
                    replaced_guest,
                    verb_started,
                    args,
                );
                if let (Some(adb), Some(Value::Object(result))) = (adb, reply.result_mut()) {
                    result.insert("adb".into(), adb);
                }
                reply
            }
            Err(error) => {
                if let Some(mut parked) = parked {
                    parked.failed_log = Some(super::art::read_log_dump(&artifacts, 0));
                    self.parked_guests().insert(id.to_string(), parked);
                }
                if let (Some(adb), Some(fresh)) = (self.adb.get(), jdwp_prepared) {
                    adb.abort_prepared(id, fresh);
                }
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
        if let Some(adb) = self.adb.get() {
            adb.detach(id);
            self.parked_guests().remove(id);
        }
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
                ProtocolBackend::RaydoNative,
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
        let env = self.legacy.session_call("raydo_destroy", args, ctx);
        let env = match env {
            Some(env) => relabel_legacy(env, label, Trust::Trusted, frozen),
            None => art_failure(
                request_id,
                Some(id),
                Trust::Trusted,
                ErrorCode::UnsupportedBackend,
                "the legacy backend has no raydo_destroy",
                json!({"tool": "raydo_destroy"}),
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
        if tool == "raydo_record" {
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
                        ProtocolBackend::RaydoNative,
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
            if tool == "raydo_logs" {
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
                            "allowed": ["raydo_observe (frame only)", "raydo_tap", "raydo_key", "raydo_text", "raydo_swipe"],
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
                            ProtocolBackend::RaydoNative,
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
                    "allowed": ["raydo_observe (frame only)", "raydo_tap", "raydo_key", "raydo_text", "raydo_swipe"],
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
        // The part of an `raydo_logs` reply finished after the session is released.
        let mut rn_pending = None;
        let outcome = match tool {
            "raydo_observe_tree" => observe_tree(&mut session, &held.artifacts, allowed_roots, args),
            "raydo_observe" => observe(&mut session, &held.artifacts, allowed_roots, args),
            "raydo_tap" => tap(&mut session, args),
            "raydo_text" => type_text(&mut session, args, allowed_roots),
            "raydo_key" => key(&mut session, args),
            "raydo_assert" => assert(&mut session, args, trust),
            "raydo_logs" => logs(&mut session, &held.artifacts, args).map(|(reply, rn)| {
                rn_pending = rn;
                reply
            }),
            "raydo_status" => Ok(status_value(&session)),
            "raydo_annotations" => {
                annotations_verb(&session, &held.annotations, &held.artifacts, args)
            }
            // ADR-0029 item 4: list/status/attach/detach on the live guest.
            // The launcher's peer thread owns the service table, so this is a
            // command; an `at-launch` module is refused by the launcher with
            // the launch call in the message.
            "raydo_services" => service_control(&mut session, args),
            // MPROC1: session control ops (`raydo_service_ctl`). The module and
            // op are the session's own vocabulary; nothing is translated here.
            "raydo_service_ctl"
                if args.get("module").and_then(Value::as_str) == Some(APP_CTL) =>
            {
                self.reload_app(id, held, &mut session, args, allowed_roots)
            }
            "raydo_service_ctl" => service_ctl(&mut session, args),
            "raydo_reset" => self.reset_guest(id, held, &mut session, args),
            "raydo_files" => files_verb(&session, args, allowed_roots),
            "raydo_swipe" => swipe(&mut session, args),
            "raydo_action" => action(&mut session, args, allowed_roots),
            // NET2/NET4: the session's own network controls (the module wraps
            // this). Host-side only: the relay supervisor owns the rules, the
            // guest is never asked and nothing in it participates. The arm is
            // the module's own verb name, the same constant `raydo-mcp`
            // advertises, so the CLI and MCP surfaces cannot drift.
            raydo_netd::net_ctl::NET_CTL_TOOL => net_ctl(&mut session, args),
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
                if tool == "raydo_files"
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
                                     call raydo_reset {scope:\"task\"} again."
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
                    "raydo_tap" | "raydo_text" | "raydo_key" | "raydo_swipe" | "raydo_action"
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
                    if tool == "raydo_services" {
                        object.insert("modules".into(), json!(session.modules()));
                    } else {
                        object.remove("modules");
                        object.insert("modules_summary".into(), modules_summary(session.modules()));
                    }
                    object.insert("extra_apks".into(), extra_apks_json(session.extra_apks()));
                }
                label_frame(&mut result, &session);
                warn_lost_effects(&mut result, &session);
                label_timing(&mut result, &session, tool, started);
                if tool == "raydo_observe" && !include_frame {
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
                    "raydo_tap" | "raydo_text" | "raydo_key" | "raydo_swipe" | "raydo_action"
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
                    ProtocolBackend::RaydoNative,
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
                    ProtocolBackend::RaydoNative,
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
        if tool == "raydo_launch"
            && args
                .get("stable_for_ms")
                .and_then(Value::as_u64)
                .is_some_and(|ms| ms > 0)
        {
            return art_failure(
                request_id,
                Some(id),
                trust_arg(args),
                ErrorCode::InvalidArgument,
                "stable_for_ms requires the ART engine",
                json!({"field": "stable_for_ms", "value": args.get("stable_for_ms")}),
            );
        }
        let native_requested = ["native", "flutter", "rn"]
            .iter()
            .any(|key| args.get(*key).and_then(Value::as_bool).unwrap_or(false));
        let stored_native = matches!(
            self.route_of(id),
            Some(Route::Legacy { native_child: true })
        );
        let is_native_child = if tool == "raydo_launch" {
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
        if tool == "raydo_launch" {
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
                    .session_call("raydo_status", &json!({"session_id": id}), ctx)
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
        } else if tool == "raydo_destroy" {
            self.routes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
        }
        let envelope = relabel_legacy(envelope, label, trust, frozen);
        if matches!(tool, "raydo_observe_tree" | "raydo_observe") {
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
        query: args
            .get("query")
            .and_then(Value::as_str)
            .map(str::to_string),
        clickable_only: args
            .get("clickable_only")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        omit_bounds: args
            .get("include_bounds")
            .and_then(Value::as_bool)
            .is_some_and(|include| !include),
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
/// * `raydo_observe_tree`, `raydo_assert`, `raydo_observe {tree|text}` -> `observe`
/// * `raydo_logs`                                                  -> `logs_since`
/// * `raydo_observe` with neither `tree` nor `text` (frame/screenshot) -> `capture`
/// * `raydo_tap` / `raydo_key` / `raydo_text` / `raydo_action`          -> `input`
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
        "raydo_observe_tree" | "raydo_assert" => Some((
            "UNTRUSTED_TREE_ASSERTION",
            format!(
                "{tool} on an untrusted run: the UI tree is guest-asserted and cannot justify a \
                 pass. Use a host-observed assertion (raydo_observe frame / screenshot region) \
                 instead; the tree still resolves tap targets for navigation."
            ),
        )),
        "raydo_observe" if wants_tree => Some((
            "UNTRUSTED_TREE_ASSERTION",
            "raydo_observe with `tree`/`text` on an untrusted run: the tree is guest-asserted \
             and cannot justify a pass. Ask for the frame only (tree:false, text:false) or use \
             a host-observed region assertion."
                .to_string(),
        )),
        "raydo_logs" => Some((
            "UNTRUSTED_LOG_ASSERTION",
            "raydo_logs on an untrusted run: the guest log is guest-asserted and cannot justify \
             a pass. Use a host-observed assertion (raydo_observe frame / screenshot region)."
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
    guest_exit_envelope_at(
        request_id,
        id,
        held.trust,
        &held.artifacts,
        session,
        verb,
        exit,
    )
}

fn guest_exit_envelope_at(
    request_id: &str,
    id: &str,
    trust: Trust,
    artifacts: &Path,
    session: &mut ArtSession,
    verb: &str,
    exit: &GuestExit,
) -> Envelope {
    let discarded = session.invalidate_frame();
    if trust == Trust::Trusted {
        if let Err(error) = flush_logcat_from_final(artifacts) {
            eprintln!(
                "raydo serve: persisted log merge failed ({}): {}",
                error.reason, error.detail
            );
        }
    }
    let exit_doc = crate::failure::read_session_exit(artifacts);
    let classified = crate::failure::classify_session_exit(artifacts).or_else(|| {
        exit.exit_code
            .or(exit.signal)
            .and_then(|_| crate::failure::classify_child_exit(exit_status(exit)))
    });
    let (code, facts) = match classified {
        Some((code, facts)) => (code, json!(facts)),
        None => (ErrorCode::GuestExited, Value::Null),
    };
    let crash_summary = (code == ErrorCode::AppCrashed)
        .then(|| crate::failure::crash_headline(&facts))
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
    let crash = crate::failure::crash_record_for_details(&facts);
    let mut facts = facts;
    crate::failure::strip_duplicate_crash_stacks(&mut facts);
    let mut details = json!({
        "verb": verb,
        "guest_exit": exit.to_json(),
        "session_exit": facts,
        "session_exit_path": crate::failure::session_exit_path(artifacts)
            .display()
            .to_string(),
        "discarded_frame": discarded.map(|(seq, md5, at)| json!({
            "frame_seq": seq,
            "md5": md5,
            "captured_at": at,
            "served": false,
        })),
        "launch_hint": "call raydo_launch with this session id to start a fresh guest",
    });
    if let Some(crash) = crash {
        details["crash"] = crash;
    }
    let unsupported_calls = session.unsupported_calls();
    if !unsupported_calls.is_empty() {
        let unsupported = Value::Array(unsupported_calls);
        let existing = details
            .get("session_exit")
            .and_then(|facts| facts.get("unsupported_apis"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if existing.is_empty() {
            if details["session_exit"].is_null() {
                details["session_exit"] = json!({"unsupported_apis": unsupported.clone()});
            } else if let Some(object) = details["session_exit"].as_object_mut() {
                object.insert("unsupported_apis".to_string(), unsupported.clone());
            }
            details["unsupported_apis"] = unsupported;
        }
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
            let sanitized: Vec<Value> = stderr_tail
                .iter()
                .map(|line| match line.as_str() {
                    Some(text) => {
                        json!(crate::failure::redact_crash_stack_text(text))
                    }
                    None => line.clone(),
                })
                .collect();
            details["stderr_tail"] = Value::Array(sanitized);
        }
    }
    let hint = if code == ErrorCode::AppCrashed {
        "The app process crashed (uncaught exception or native signal). Read error.message \
         and details.crash (exception, message, stack, root_cause); `raydo_logs` still serves \
         the persisted logcat and crash record after death (`live:false`). `raydo_launch` on \
         this session id relaunches a fresh guest (the dead session's frame is never returned)."
    } else {
        "The guest process ended. `raydo_launch` on this session id relaunches a fresh guest \
         (it never returns the dead session's frame). Read details.session_exit / \
         details.error_logs / details.unsupported_apis / details.guest_exit and the session's \
         logcat before retrying the same app."
    };
    with_hint(
        art_failure(request_id, Some(id), trust, code, detail, details),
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
        "raydo_observe" | "raydo_screenshot" => EVIDENCE_HOST_PIXEL,
        "raydo_observe_tree" | "raydo_assert" => EVIDENCE_GUEST_ASSERTED,
        "raydo_annotations" | "raydo_files" => EVIDENCE_NO_GUEST,
        _ => EVIDENCE_HOST_PIXEL,
    }
}

fn capabilities_for(tool: &str) -> Vec<&'static str> {
    match tool {
        "raydo_observe_tree" | "raydo_assert" => vec!["ui.tree"],
        "raydo_observe" => vec!["ui.frame", "ui.screenshot"],
        "raydo_tap" | "raydo_text" | "raydo_key" | "raydo_swipe" | "raydo_action" => vec!["input"],
        "raydo_logs" => vec!["logs"],
        "raydo_reset" => vec!["reset"],
        "raydo_files" => vec!["app.files"],
        "raydo_status" => vec!["lifecycle"],
        "raydo_annotations" => vec!["annotations"],
        "raydo_record" => vec!["recording"],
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

/// Add one `RENDER_EFFECT_LOST` warning for each window whose picture lacks a
/// `RenderEffect` or the shadow of a layer.
fn warn_lost_effects(result: &mut Value, session: &ArtSession) {
    for window in session.windows_with_lost_effects() {
        let warning = json!({
            "code": "RENDER_EFFECT_LOST",
            "message": raydo_protocol::ui::LOST_EFFECT_MESSAGE,
            "window": window.label,
            "window_id": window.id,
        });
        match result.get_mut("warnings").and_then(Value::as_array_mut) {
            Some(warnings) => warnings.push(warning),
            None => result["warnings"] = json!([warning]),
        }
    }
}

/// Per-phase timers for one verb (W55).
///
/// `total_ms` is what the caller waited; the phase fields come from the
/// engine's own measurements around the single `raydo-art` round trip and the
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
                 raydo-art round trip and the host-side absorb",
    });
    match tool {
        "raydo_tap" | "raydo_text" | "raydo_key" | "raydo_swipe" | "raydo_action" => {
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
        "raydo_observe" | "raydo_observe_tree" | "raydo_assert" => {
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

/// `raydo_net`: the session's network controls, on the live session API.
///
/// **NET5: this verb is the module's control path, not a second implementation.**
/// The `network` service module owns the relay and its five ops; `raydo_net` is
/// the documented convenience spelling of exactly those ops, so this function
/// parses the arguments (the closed [`raydo_netd::net_ctl::net_ctl_schema`] that
/// `raydo-mcp` also advertises) and forwards them as one module control request
/// `{op: "ctl", id: "network", ctl_op: <action>}`. `raydo_service_ctl {module:
/// "network", op: <action>}` and `raydo_net {action: <action>}` therefore run the
/// same code in the launcher, and `crates/raydo-mcp/tests/net_ctl_parity.rs`
/// pins that neither surface can grow a private copy.
///
/// A session without the module answers `NETWORK_UNAVAILABLE` naming the attach
/// call; a relay that is down does the same (fail closed), never a silent
/// offline.
fn net_ctl(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    use raydo_netd::net_ctl::{action_keys, NetAction};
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
        "id": raydo_services::modules::network::MODULE_ID,
        "ctl_op": action.name(),
        "args": Value::Object(ctl_args),
    }))?;
    if reply.get("ok").and_then(Value::as_bool) == Some(false) {
        // The module's structured refusal, mapped onto the transport's codes: a
        // missing network is `NETWORK_UNAVAILABLE`, never a silent offline.
        let code = match reply.get("code").and_then(Value::as_str) {
            Some(raydo_services::error::codes::NETWORK_UNAVAILABLE) => ErrorCode::NetworkUnavailable,
            Some(raydo_services::error::codes::NETWORK_NO_SUCH_SESSION) => {
                ErrorCode::SessionNotFound
            }
            Some(raydo_services::error::codes::SERVICE_MODULE_REJECTED) => {
                ErrorCode::InvalidArgument
            }
            Some(raydo_services::error::codes::SERVICE_MODULE_UNAVAILABLE) => {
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
        "apk": held.apk().display().to_string(),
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
        // was **observed** — not a guess. `raydo-art`'s ready line proves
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
        raydo_protocol::provenance::block(&held.apk(), None, ENGINE_ART, Fidelity::ArtReference);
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
    result["abi"] = json!(session.abi());
    result["translated"] = json!(session.translated());
    if session.webview_attached() && session.theme() == "dark" {
        result["webview_css_color_scheme"] = json!("unchanged");
        result["fidelity_note"] = json!(
            "WebView CSS prefers-color-scheme is not changed by Raydo theme control: the host-shared Chromium broker has no theme channel; pages using prefers-color-scheme keep the broker default. Android framework resources (-night) and uiMode are changed."
        );
    }
    // ADR-0029 item 4: the attached modules and their fidelity, as the
    // launcher's ready line reported them.
    result["modules"] = json!(session.modules());
    result["extra_apks"] = extra_apks_json(session.extra_apks());
    if !held.splits.is_empty() {
        result["splits"] = json!(held
            .splits
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>());
    }
    if let Some(report) = &held.split_report {
        result["selected_splits"] = report["selected"].clone();
        result["skipped_splits"] = report["skipped"].clone();
    }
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
    for (flag, code) in [
        ("rn", "RN_FLAG_UNNECESSARY_ON_ART"),
        ("flutter", "FLUTTER_FLAG_UNNECESSARY_ON_ART"),
        ("native", "NATIVE_FLAG_UNNECESSARY_ON_ART"),
    ] {
        if !args.get(flag).and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let warning = json!({
            "code": code,
            "message": format!(
                "`{flag}: true` is unnecessary on the ART engine and was ignored: ART loads the \
                 APK's own native libraries, so a plain `raydo_launch {{\"apk\": ...}}` runs every \
                 app (the flag is only for legacy `engine: \"rust-vm\"`)."
            ),
        });
        match result.get_mut("warnings").and_then(Value::as_array_mut) {
            Some(warnings) => warnings.push(warning),
            None => {
                result["warnings"] = json!([warning]);
            }
        }
    }
    let requested_display = display_override_arg(args).ok().flatten();
    let effective_display = json!({
        "width": session.width(),
        "height": session.height(),
        "density": session.density(),
    });
    result["display"] = json!({
        "requested": requested_display.map(|display| json!({
            "width": display.width,
            "height": display.height,
            "density": display.density_dpi,
            "status_bar_top": display.status_bar_top,
            "nav_bar_bottom": display.nav_bar_bottom,
        })),
        "effective": effective_display.clone(),
    });
    if let Some(requested) = requested_display {
        if requested.width != session.width() as i32
            || requested.height != session.height() as i32
            || requested.density_dpi != session.density() as i32
        {
            let warning = json!({
                "code": "DISPLAY_MISMATCH",
                "message": format!(
                    "requested display {}x{}@{} but the guest reports effective {}x{}@{}",
                    requested.width,
                    requested.height,
                    requested.density_dpi,
                    session.width(),
                    session.height(),
                    session.density()
                ),
                "requested": result["display"]["requested"].clone(),
                "effective": effective_display,
            });
            match result.get_mut("warnings").and_then(Value::as_array_mut) {
                Some(warnings) => warnings.push(warning),
                None => result["warnings"] = json!([warning]),
            }
        }
    }
    warn_lost_effects(&mut result, session);
    label_timing(&mut result, session, "raydo_launch", started);
    if args.get("full").and_then(Value::as_bool).unwrap_or(false) {
        result["full_tree"] = json!(true);
    }
    lean_launch_result(&mut result, verbose_requested(args).unwrap_or(false));
    // FB2: a window whose content never mounted is **not** a launch pass. The
    // placeholder label above was the evidence `raydo_launch` used to publish as
    // `pass` / `first_frame` (feedback: launch `pass`, `first_frame`, 9 nodes,
    // `pixels: false`, stuck for 40+ s while SoLoader looped on a missing
    // `libworklets.so`). Report it as `blocked` with `reason:
    // placeholder-content` and the first log line that explains it.
    // FB2c: the label is not sticky — `placeholder_frame_report()` answers only
    // while the *current* bound frame is still the placeholder.
    let logcat_path = held
        .artifacts
        .join(raydo_protocol::artifacts::logcat_file_name());
    let mut cached_log_lines: Option<Vec<String>> = None;
    if held.trust == Trust::Trusted
        && (!logcat_path.is_file() || session.placeholder_frame_report().is_some())
    {
        if let Ok(records) = session.logs_since(0) {
            // Single writer: the `logs` round trip above flushed a live logd
            // mirror; rewriting the file would truncate it under its handle.
            if !session.has_live_logcat_mirror(&logcat_path) {
                let _ = raydo_verify::artifacts::write_logcat(&held.artifacts, &records);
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
            ProtocolBackend::RaydoNative,
            Fidelity::ArtReference,
            error,
            Metrics::wall_ms(started.elapsed().as_millis() as u64),
        )
        .with_session_id(id.to_string())
        .with_value_result(result)
        .with_capabilities(["apk.inspect", "lifecycle", "ui.frame", "ui.tree"]);
    }
    Envelope::pass(
        request_id,
        ProtocolBackend::RaydoNative,
        Fidelity::ArtReference,
        Metrics::wall_ms(started.elapsed().as_millis() as u64),
    )
    .with_session_id(id.to_string())
    .with_value_result(result)
    .with_capabilities(["apk.inspect", "lifecycle", "ui.frame", "ui.tree"])
}

fn format_log_lines_for_hint(records: &[raydo_verify::LogRecord]) -> Vec<String> {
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
/// than a wall of them; `raydo_logs` remains the whole record.
fn log_lines_for_hint(session: &mut ArtSession) -> Vec<String> {
    match session.logs_since(0) {
        Ok(records) => format_log_lines_for_hint(&records),
        // A launch whose guest is wedged cannot promise a log snapshot; the
        // error still says `placeholder-content` and points at `raydo_logs`.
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
                     whole content budget (`RAYDO_ART_FIRST_FRAME_MS`, {} ms), so a longer timeout cannot \
                     mount content that is not there: the guest log names the cause in this line: \
                     `{line}`. A native library the app references but the APK does not ship for the host \
                     ABI is the usual cause: run `raydo_inspect` and read its `warnings`, then `raydo_logs` \
                     around that line.",
                    report.budget_ms
                )
            } else {
                format!(
                    "The window exists; the app's own content never mounted. The launch already waited its \
                     whole content budget (`RAYDO_ART_FIRST_FRAME_MS`, {} ms), so a longer timeout cannot \
                     mount content that is not there: the guest log reported `{line}`. Read `raydo_logs` \
                     around that line for the full error context.",
                    report.budget_ms
                )
            }
        }
        None => format!(
            "The window exists; the app's own content never mounted and the guest log carried no \
             explaining line. The launch already waited its whole content budget \
             (`RAYDO_ART_FIRST_FRAME_MS`, {} ms); a longer timeout only reproduces this. Read \
             `raydo_logs` for the first error, exception, or missing-library line; \
             `raydo_inspect` cross-checks the APK's referenced native libraries against lib/<abi>/.",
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
/// `raydo_observe` schema). It means `screenshot: true` — write under the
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

fn note_same_as_previous(session: &mut ArtSession, result: &mut Value) {
    let Some(md5) = result
        .get("screenshot")
        .and_then(|screenshot| screenshot.get("md5"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return;
    };
    let same = session.last_screenshot_md5() == Some(md5.as_str());
    let same_value = json!(same);
    if let Some(screenshot) = result
        .get_mut("screenshot")
        .and_then(Value::as_object_mut)
    {
        screenshot.insert("same_as_previous".into(), same_value.clone());
    }
    if let Some(object) = result.as_object_mut() {
        object.insert("same_as_previous".into(), same_value);
    }
    session.set_last_screenshot_md5(md5);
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
         not a fresh app frame (reason: placeholder-content). Read `first_frame`/`raydo_logs` for \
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
        let stem = verb.replace("raydo_", "");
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

/// Add the cached pinned PiP snapshot to an observation reply. The key is
/// present only while a task is pinned, so other replies keep their shape.
fn attach_pip(session: &ArtSession, result: &mut Value) {
    if let Some(pip) = session.last_pip() {
        if let Some(object) = result.as_object_mut() {
            object.insert("pip".into(), pip.clone());
        }
    }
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
    let text_boxes = args
        .get("text_boxes")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let t_begin = m5_now_us();
    let tree = session.tree_with_settle_pixels_boxes(
        settle,
        !matches!(screenshot, ScreenshotRequest::None),
        text_boxes,
    )?;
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
        "raydo_observe_tree",
        &mut result,
    )?;
    note_same_as_previous(session, &mut result);
    // LAYER1: the screenshot names the same window stack as the tree it is
    // bound to, so a frame and a tree from one reply cannot disagree.
    if let (Some(shot), false) = (result.get_mut("screenshot"), tree.windows.is_empty()) {
        shot["windows"] = json!(tree.windows.len());
    }
    attach_pip(session, &mut result);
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
            "raydo_observe",
            &mut result,
        )?;
        note_same_as_previous(session, &mut result);
        if let (Some(shot), false) = (result.get_mut("screenshot"), tree.windows.is_empty()) {
            shot["windows"] = json!(tree.windows.len());
        }
        attach_pip(session, &mut result);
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
    attach_pip(session, &mut result);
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
        "raydo_observe",
        (&frame.path, frame.frame_seq, &frame.md5, frame.bytes),
        (session.width(), session.height()),
        session.display_origin(),
        &mut result,
    )?;
    note_same_as_previous(session, &mut result);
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
        let resolve_started = std::time::Instant::now();
        let tree = session.ensure_bound_tree()?;
        let clickable_only = args
            .get("clickable_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let target = resolve_input_node_in(&tree, &selector, &describe, clickable_only)?;
        let resolve_ms = resolve_started.elapsed().as_millis() as u64;
        session.set_settle_mode(settle);
        session.begin_input();
        session.record_bound_resolution(resolve_ms);
        let (x, y) = target.tap_point();
        session.tap_in_window(&target.window, x, y)?;
        // REL3E: the hit-test uses the tree the selector resolved against, i.e.
        // the same geometry `tap_point` came from; no extra traversal.
        let target =
            raydo_protocol::ui::tap_target_json(Some(&describe), Some(&target), Some(&tree), x, y);
        input_result(session, "tap", target, diff)
    } else {
        let (Some(x), Some(y)) = (
            args.get("x").and_then(Value::as_i64),
            args.get("y").and_then(Value::as_i64),
        ) else {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "raydo_tap needs `id`, `text`, `content_desc`, or both `x` and `y`"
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
            raydo_protocol::ui::tap_target_json(None, None, tree.as_ref(), x as i32, y as i32);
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
    reject_selector_with_point(args, "long_press")?;
    let result = if let Some((selector, describe)) = args_selector(args)? {
        let resolve_started = std::time::Instant::now();
        let tree = session.ensure_bound_tree()?;
        let clickable_only = args
            .get("clickable_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let target = resolve_input_node_in(&tree, &selector, &describe, clickable_only)?;
        let resolve_ms = resolve_started.elapsed().as_millis() as u64;
        session.set_settle_mode(settle);
        session.begin_input();
        session.record_bound_resolution(resolve_ms);
        let (x, y) = target.tap_point();
        session.long_press(x, y, duration_ms)?;
        let target = raydo_protocol::ui::tap_target_json(Some(&describe), Some(&target), Some(&tree), x, y);
        input_result(session, "long_press", target, diff)
    } else {
        let (Some(x), Some(y)) = (
            args.get("x").and_then(Value::as_i64),
            args.get("y").and_then(Value::as_i64),
        ) else {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "raydo_action long_press needs a selector (`id`, `text`, `content_desc`) or both `x` and `y`".to_string(),
            });
        };
        let tree = session.bound_tree();
        session.set_settle_mode(settle);
        session.begin_input();
        session.long_press(x as i32, y as i32, duration_ms)?;
        let target = raydo_protocol::ui::tap_target_json(None, None, tree.as_ref(), x as i32, y as i32);
        input_result(session, "long_press", target, diff)
    };
    check_expect_change(args, session, &result)?;
    Ok(result)
}

/// REL3S: `raydo_swipe` / CLI `raydo swipe` / `raydo scroll` on the ART engine.
///
/// One swipe is a real interpolated `MotionEvent` stream on the live input
/// channel (see `raydo-services::input_dispatch::InputDispatch::inject_swipe`),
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
    let hold_ms = args
        .get("hold_ms")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(30_000);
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
        session.swipe(from, to, duration_ms, fling, hold_ms)?;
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
        "up" => raydo_protocol::scenario::SwipeDirection::Up,
        "down" => raydo_protocol::scenario::SwipeDirection::Down,
        "left" => raydo_protocol::scenario::SwipeDirection::Left,
        "right" => raydo_protocol::scenario::SwipeDirection::Right,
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
    let Some(value) = args.get("selector").filter(|value| !value.is_null()) else {
        return selector_of(args);
    };
    let selector = serde_json::from_value::<Selector>(value.clone()).map_err(|error| {
        BackendError::Protocol {
            code: ErrorCode::InvalidArgument,
            detail: format!("invalid argument `selector`: {error}"),
            hint: Some("Pass a selector object with `id`, `text` or `content_desc`.".to_string()),
            details: Some(json!({"field": "selector", "reason": error.to_string()})),
        }
    })?;
    Ok(Some((selector, value.clone())))
}

/// An input names its target once: with a selector or with a point.
fn reject_selector_with_point(args: &Value, verb: &str) -> Result<(), BackendError> {
    let has_selector = args.get("selector").is_some_and(|value| !value.is_null())
        || ["id", "content_desc", "text"]
            .iter()
            .any(|key| args.get(*key).and_then(Value::as_str).is_some());
    let has_point = ["x", "y"]
        .iter()
        .any(|key| args.get(*key).is_some_and(|value| !value.is_null()));
    if has_selector && has_point {
        return Err(BackendError::Protocol {
            code: ErrorCode::InvalidArgument,
            detail: format!("{verb} accepts `selector` or `x`/`y`, not both"),
            hint: Some("Pass a selector or explicit x and y, never both.".to_string()),
            details: Some(
                json!({"field": "selector", "reason": "selector and x/y are mutually exclusive"}),
            ),
        });
    }
    Ok(())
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
        Some(Value::String(text)) => Some(text.parse::<raydo_protocol::ui::Bounds>().map_err(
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
            content_desc: Some(raydo_protocol::ui::TextMatch::exact(desc)),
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
    clickable_only: bool,
) -> Result<UiNode, BackendError> {
    let mut candidates = tree.find_input_candidates(selector);
    if clickable_only && !candidates.is_empty() {
        candidates.retain(|node| node.clickable && node.enabled);
    }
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

/// The reply's echo decision for `raydo_text`: the node the input went to (as the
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
    let node = raydo_protocol::ui::focused_input_node(tree);
    let mask_reason = if forced {
        Some("requested with mask: true")
    } else {
        match node {
            Some(focused) if focused.password => Some(
                "password field (the platform flags the node and still reports its text; Raydo never echoes typed characters)",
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
    raydo_protocol::ui::node_input_json(node, withhold_text)
}

/// `mask: true` on `raydo_text`: the caller knows the field is a secret even when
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

/// The reply's `target` for `raydo_text`. The typed text is echoed only when the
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
        let contents = raydo_mcp::safety::read_text_file(raw, allowed_roots).map_err(|reason| {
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
                    detail: "invalid argument `text`: raydo_text needs `text`, `from_file`, or `clear: true`".to_string(),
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
        .and_then(raydo_protocol::ui::focused_input_node);
    if let Some(delivery) = session.last_input_delivery() {
        if raydo_verify::backend::unhandled_without_focus(&delivery, focused_after) {
            return Err(raydo_verify::backend::unhandled_without_focus_error(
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
            "raydo_key needs `code` as an integer keycode or a symbolic key name \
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
    let kind = action.get("kind").and_then(Value::as_str).unwrap_or("tap").to_string();
    match kind.as_str() {
        "tap" => {
            if action.get("selector").is_some_and(|value| !value.is_null()) {
                reject_selector_with_point(&action, "tap")?;
            }
            tap(session, &action)
        }
        "key" | "back" => {
            let name = if kind == "back" { Some(json!("back")) } else { action.get("key").cloned() };
            if let (Some(name), Some(object)) = (name, action.as_object_mut()) {
                object.entry("code").or_insert(name);
            }
            key(session, &action)
        }
        "type" | "text" => {
            if action.get("selector").is_some_and(|value| !value.is_null()) {
                return Err(BackendError::Protocol {
                    code: ErrorCode::InvalidArgument,
                    detail: "invalid argument `action.selector`: raydo_action type does not tap a selector; tap the field first with raydo_tap or raydo_action tap, then type".to_string(),
                    hint: Some("Tap the field to focus it first, then send type without `selector`.".to_string()),
                    details: Some(json!({
                        "field": "action.selector",
                        "reason": "not supported on raydo_action type; tap the field first",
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
            "raydo_action supports tap, long_press, key, back, type, text, swipe and scroll on the ART engine",
        )),
    }
}

/// SE2b: does `raydo_assert` have to re-prove the content window first?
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
fn validate_assert_settle(args: &Value) -> Result<(), BackendError> {
    match args.get("settle") {
        None => Ok(()),
        Some(Value::String(settle)) if settle == "strict" => Ok(()),
        Some(Value::String(settle)) if settle == "fast" => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "raydo_assert always uses strict settle: fast frames may be                          mid-animation and can never justify an assertion"
                .to_string(),
        }),
        Some(Value::String(other)) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!(
                "settle must be \"fast\" or \"strict\" (got {other:?}); assertions only accept strict"
            ),
        }),
        Some(other) => Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: format!(
                "settle must be a string (\"strict\"); assertions only accept strict (got {other})"
            ),
        }),
    }
}

fn parse_assert_mode_and_expect(args: &Value) -> Result<(String, String), BackendError> {
    let mode = match args.get("mode") {
        None => "exact".to_string(),
        Some(Value::String(mode))
            if matches!(mode.as_str(), "exact" | "contains" | "regex") =>
        {
            mode.clone()
        }
        Some(other) => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!(
                    "mode must be one of exact, contains, regex (got {other})"
                ),
            })
        }
    };
    let expect = match args.get("expect").or_else(|| args.get("text")) {
        Some(Value::String(expect)) => expect.clone(),
        Some(other) => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!("expect must be a string (got {other})"),
            })
        }
        None => {
            return Err(BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: "raydo_assert needs a string `expect` (or `text`) to compare against"
                    .to_string(),
            })
        }
    };
    Ok((mode, expect))
}

fn assert(session: &mut ArtSession, args: &Value, trust: Trust) -> Result<Value, BackendError> {
    // P1: an assertion is strict by construction. A caller may pass
    // `settle:"strict"` (redundant); `settle:"fast"` is rejected rather than
    // silently ignored, because fast frames may be mid-animation.
    validate_assert_settle(args)?;
    if trust == Trust::Untrusted {
        return Err(BackendError::Failed {
            code: ErrorCode::InsufficientHostEvidence,
            detail: "raydo_assert cannot pass on an untrusted run (guest-asserted tree)".to_string(),
        });
    }
    let (mode, expect) = parse_assert_mode_and_expect(args)?;
    // SE2/SE2b: after a `settle: content` step the ONLY honest evidence is a
    // **new** content settle. The bound settle record is session-sticky (it
    // describes the last tree reply), so serving the cached tree here let an
    // `raydo_assert` pass on a screen that had moved since: the assert must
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
                    "raydo_assert uses strict settle and the strict observation timed out \
                     (bound:{}, reason:{}); a timeout is never a pass. Use raydo_observe_tree \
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
        detail: "raydo_assert needs `id`, `content_desc`, or `text` to select the node".to_string(),
    })?;
    let node = resolve_assert_node(&tree, &selector, &describe)?;
    let actual = node.text.clone();
    let matched = match mode.as_str() {
        "contains" => actual.contains(&expect),
        "regex" => match regex_lite_matches(&expect, &actual) {
            Ok(matched) => matched,
            Err(detail) => {
                return Err(BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    detail,
                })
            }
        },
        _ => actual.trim() == expect,
    };
    if !matched {
        return Err(BackendError::Failed {
            code: ErrorCode::AssertionFailed,
            detail: format!(
                "assert {describe} ({mode}): text {actual:?} does not match expected {expect:?}"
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
/// `raydo_protocol`'s selector engine by matching a synthetic tree; a missing
/// regex crate link here is not worth a new dependency.
fn regex_lite_matches(pattern: &str, text: &str) -> Result<bool, String> {
    let tree = UiTree::new(
        raydo_protocol::FrameMeta::new(0, String::new(), "", 0, 0, 0, "", true),
        "",
        vec![UiNode::new("n", "", Bounds::new(0, 0, 0, 0)).with_text(text)],
    );
    let selector = Selector {
        text: Some(raydo_protocol::ui::TextMatch {
            regex: Some(pattern.to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    Ok(tree.find_one(&selector).is_some())
}

/// The **default** log view: `min_priority` `W` plus the app's own package.
///
/// Why: an agent that calls `raydo_logs` to learn what the app said got ~235
/// lines of SoLoader/ViewManagerPropertyUpdater noise before the first
/// app-specific record, and paid for all of it in context. The default now
/// keeps records at warning or above **and** anything whose tag or message
/// names the launched package — a two-line view of the same run.
///
/// Nothing is lost: the guest buffer is untouched (and `logs/logcat.txt` in a
/// verify run is still the full log), `"all": true` or `min_priority: "V"`
/// returns every record, and an explicit `tag` narrows further.
/// MPROC1: `raydo_service_ctl {module, op, args}` — one session service control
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
                detail: "raydo_service_ctl needs a string `module` (a session service name)".into(),
            })?;
    let op = args
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "raydo_service_ctl needs a string `op`".into(),
        })?;
    let inner = args.get("args").cloned().unwrap_or(Value::Null);
    session.ctl(module, op, inner)
}

/// METRO4/METRO6: the React Native block of an `raydo_logs` reply, collected
/// under the session lock and symbolicated after it is released.
struct PendingRn {
    state: raydo_protocol::rn::RnDevState,
    symbolicator: raydo_verify::symbolicate::Symbolicator,
    /// The log `seq` of the error's first line: which occurrence it is.
    occurrence: Option<u64>,
}

/// How long a failed live symbolication is answered from the memo before Metro
/// is asked again.
const RN_LOGS_RETRY: std::time::Duration = std::time::Duration::from_secs(10);

/// Total time budget for live `raydo_logs` symbolication, including waiting for
/// the shared memo lock.
const RN_LOGS_BUDGET: std::time::Duration = std::time::Duration::from_secs(4);

/// Per-read/write bound on the relay status query made for `raydo_logs`.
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
        records: &[raydo_verify::backend::LogRecord],
        configured: Option<u16>,
        opened: &[u16],
    ) -> Option<Self> {
        let parsed = raydo_verify::rn_errors::parse_logs_located(records);
        if parsed.state.is_empty() {
            return None;
        }
        let mut symbolicator = raydo_verify::symbolicate::Symbolicator::new(None, None);
        symbolicator.timeout = std::time::Duration::from_secs(2);
        symbolicator.budget = Some(RN_LOGS_BUDGET);
        if let Some(error) = parsed.state.js_error.as_ref() {
            if error.frames.iter().any(|f| f.line.is_some()) && !error.symbolicated {
                match raydo_verify::rn_errors::authorized_metro_port(error, configured, opened) {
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
        records: &[raydo_verify::backend::LogRecord],
    ) -> Option<Self> {
        let parsed = raydo_verify::rn_errors::parse_logs_located(records);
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
                .or_else(|| std::env::var(raydo_art::rn_prefs::DEBUG_HTTP_HOST_ENV).ok())
                .as_deref()
                .and_then(loopback_host_port);
            let has_network = session
                .modules()
                .iter()
                .any(|m| m.get("id").and_then(Value::as_str) == Some("network"))
                || raydo_netd::enabled();
            let opened = if has_network {
                let relay_session =
                    raydo_services::network::relay_session_name(session.session_id());
                // The session lock is held here: a stalled relay must not hold
                // it. No answer means no opened port, never a guessed one.
                raydo_netd::client::Client::connect_raw()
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
    fn finish(self, memo: &Mutex<raydo_verify::symbolicate::SymbolicationMemo>, reply: &mut Value) {
        self.finish_within(RN_LOGS_BUDGET, memo, reply);
    }

    /// [`PendingRn::finish`] under one deadline that covers both waits for the
    /// shared memo and the Metro requests.
    fn finish_within(
        mut self,
        budget: std::time::Duration,
        memo: &Mutex<raydo_verify::symbolicate::SymbolicationMemo>,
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
            match raydo_runtime::session::parse_log_priority(&text) {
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
    let logcat_file = artifacts.join(raydo_protocol::artifacts::logcat_file_name());
    let written = if session.has_live_logcat_mirror(&logcat_file) {
        Ok(())
    } else {
        raydo_verify::artifacts::write_logcat(artifacts, &records)
    };
    let log_path = written.ok().map(|()| {
        std::fs::canonicalize(artifacts.join(raydo_protocol::artifacts::logcat_file_name()))
            .unwrap_or_else(|_| artifacts.join(raydo_protocol::artifacts::logcat_file_name()))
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
    let logcat_path = artifacts.join(raydo_protocol::artifacts::logcat_file_name());
    let doc = crate::failure::read_session_exit(artifacts);
    let facts = doc
        .as_ref()
        .map(|doc| crate::failure::session_exit_facts_for(doc, artifacts));
    let crash = facts
        .as_ref()
        .and_then(crate::failure::crash_record_for_details);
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

/// Compact summary of attached modules for per-step replies (`raydo_tap`,
/// `raydo_observe_tree`, etc.), keeping the full ~20 KB module catalog on
/// `raydo_launch`, `raydo_services`, and `raydo_capabilities`.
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

fn stable_for_arg(args: &Value) -> Result<u64, Value> {
    match args.get("stable_for_ms") {
        None => Ok(0),
        Some(value) if value.is_null() => Ok(0),
        Some(value) => match value.as_u64() {
            Some(ms) if ms <= 600_000 => Ok(ms),
            _ => Err(value.clone()),
        },
    }
}

enum StableError {
    Exited(GuestExit),
    Read(BackendError),
}

/// Hold a launch for `stable_for_ms` and answer the tree of the screen at the
/// end of that time. Without a wait the launch tree stands.
fn stable_tree(
    session: &mut ArtSession,
    tree: UiTree,
    stable_for_ms: u64,
    settle: &str,
    pixels: bool,
) -> Result<UiTree, StableError> {
    if stable_for_ms == 0 {
        return Ok(tree);
    }
    if let Some(exit) = wait_stable_for(session, stable_for_ms) {
        return Err(StableError::Exited(exit));
    }
    session
        .reread_launch_tree(settle, pixels)
        .map_err(|error| match session.liveness() {
            Some(exit) => StableError::Exited(exit),
            None => StableError::Read(error),
        })
}

fn wait_stable_for(session: &mut ArtSession, stable_for_ms: u64) -> Option<GuestExit> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(stable_for_ms);
    loop {
        if let Some(exit) = session.liveness() {
            return Some(exit);
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return None;
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(now)
                .min(std::time::Duration::from_millis(50)),
        );
    }
}

/// Parse one `--extra KEY=VALUE` (the CLI spelling).
///
/// Delegates to [`raydo_protocol::ExtraValue::parse_key_value`], the one parser
/// `raydo-art launch` uses too: two spellings of the same value must not
/// disagree (a `--extra x=true` that arrived as a string on one surface and a
/// boolean on the other would be the WVFAIR silent-drop class again).
pub fn parse_extra_argument(raw: &str) -> Result<(String, raydo_protocol::ExtraValue), String> {
    raydo_protocol::ExtraValue::parse_key_value(raw)
}

/// LAUNCHEXTRAS: read the launch `Intent` arguments (`intent_action`, `data`,
/// `extras`).
///
/// Returns the Intent and whether the caller named any of the three (a live
/// session cannot replace an Intent it already delivered). An argument of the
/// wrong JSON type is `INVALID_ARGUMENT` naming the field and the type that
/// arrived; a malformed extra is the same error, never a silently dropped key.
///
/// `_launch_intent` is the whole [`raydo_protocol::LaunchIntent`] an adb `am start`
/// parsed; no agent surface advertises it.
fn launch_intent_arg(args: &Value) -> Result<(raydo_protocol::LaunchIntent, bool), BackendError> {
    if let Some(intent) = args.get("_launch_intent") {
        return serde_json::from_value(intent.clone())
            .map(|intent| (intent, true))
            .map_err(|error| BackendError::Failed {
                code: ErrorCode::InvalidArgument,
                detail: format!("`_launch_intent` is not a launch intent: {error}"),
            });
    }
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
            std::collections::BTreeMap<String, raydo_protocol::ExtraValue>,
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
        raydo_protocol::LaunchIntent {
            action: action.map(str::to_string),
            data: data.map(str::to_string),
            extras,
            ..Default::default()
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
    let artifacts_dir = std::fs::canonicalize(session.artifacts_dir())
        .unwrap_or_else(|_| session.artifacts_dir().to_path_buf());
    let mut status = json!({
        "launched": !finished,
        "package": session.package(),
        "activity": session.activity(),
        "guest_pid": session.guest_pid(),
        "apk": session.apk_path().display().to_string(),
        "artifacts_dir": artifacts_dir.display().to_string(),
        "display": {
            "width": session.width(),
            "height": session.height(),
            "density": session.density(),
        },
        "stage_reached": "first_frame",
        "published_frames": session.frame_info().map(|f| f.0).unwrap_or(0),
        "live": true,
        "mode": "live",
        "animations": session.animations(),
        "theme": session.theme(),
        "insets": session.insets(),
        "abi": session.abi(),
        "translated": session.translated(),
        "extra_apks": extra_apks_json(session.extra_apks()),
        "capabilities": {
            "tree": true, "screenshot": true, "tap": true, "tap_text": true,
            "type_text": true, "key": true, "reset": true, "logs": true,
            "assert": true, "swipe": true, "environment": true,
        },
        "unsupported": session.unsupported_calls(),
    });
    if finished {
        status["reason"] = json!("task_finished");
        status["task_finished"] = json!(true);
    }
    merge_zygote_fields(&mut status, session);
    status
}

/// `raydo_service_ctl {module, op, args?}` — the one control spelling, routed to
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

/// ADR-0029 item 4: `raydo_service_ctl {module, op, args?}` on a live session.
///
/// This is the **only** agent spelling of a module control op; it becomes the
/// one engine request `{op: "ctl", id, ctl_op, args}` (the module's own op name
/// travels as `ctl_op` so it cannot collide with the `raydo_services` action
/// word). The module's answer is the peer's own value, never a fabricated
/// success.
fn module_service_ctl(session: &mut ArtSession, args: &Value) -> Result<Value, BackendError> {
    let (Some(module), Some(ctl_op)) = (
        args.get("module").and_then(Value::as_str),
        args.get("op").and_then(Value::as_str),
    ) else {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "raydo_service_ctl needs a string `module` and a string `op`".into(),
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

/// ADR-0029 item 4: `raydo_services {op, id?, profile?, config?}`.
///
/// `op` is closed (`list`, `status`, `attach`, `detach`); an unknown op, a
/// missing id for attach/detach and a bad profile are `InvalidArgument`, never a
/// silent no-op. The launcher performs the mutation and reports the attached
/// set it actually has. A module's own control op is **not** spelled here: it is
/// `raydo_service_ctl {module, op, args}`, which both routes turn into the one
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
                 module control op is `raydo_service_ctl {{module, op, args}}`)"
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
        hint: Some(raydo_mcp::safety::allowed_roots_hint(allowed_roots)),
        details: Some(json!({
            "field": field,
            "allowed_roots": allowed_roots.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "allowed_app_dirs": raydo_protocol::APP_DATA_DIRS,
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
        detail: format!("raydo_files {op} `{raw_path}`: {error}"),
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
        Some(
            op @ ("push"
            | "pull"
            | "ls"
            | "rm"
            | "read"
            | "shared_put"
            | "shared_ls"
            | "shared_read"
            | "shared_rm"),
        ) => op,
        Some(other) => {
            return Err(files_invalid(
                format!(
                    "unknown raydo_files op `{other}`; expected push, pull, ls, rm, read, shared_put, \
                     shared_ls, shared_read or shared_rm"
                ),
                "op",
                Some(json!(other)),
            ))
        }
        None => return Err(files_invalid("raydo_files needs a string `op`", "op", None)),
    };
    let raw_path = match args.get("path").and_then(Value::as_str) {
        Some(path) => path,
        None => return Err(files_invalid("raydo_files needs a string `path`", "path", None)),
    };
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
    if matches!(op, "push" | "pull" | "shared_put") && host_path.is_none() {
        return Err(files_invalid(
            format!("raydo_files {op} needs a string `host_path`"),
            "host_path",
            None,
        ));
    }
    if !matches!(op, "push" | "pull" | "shared_put") && host_path.is_some() {
        return Err(files_invalid(
            format!("raydo_files {op} does not take `host_path`"),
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
    if op.starts_with("shared_") {
        return files_shared_verb(op, raw_path, host_path, overwrite, data, allowed_roots);
    }
    let package = session.package();
    if package.is_empty() {
        return Err(BackendError::Protocol {
            code: ErrorCode::Internal,
            detail: "session has no package name".to_string(),
            hint: None,
            details: Some(json!({"field": "session_id"})),
        });
    }
    let path = raydo_protocol::AppDataPath::parse(raw_path).map_err(|reason| {
        files_unsafe_path(reason, "path", allowed_roots)
    })?;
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
            let canonical = raydo_mcp::safety::validate_path(raw_host, allowed_roots)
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
            if raydo_protocol::is_live_cached(&path) && !restart_task {
                result["live_cache_warning"] = json!(
                    "the app process is running and holds this data in memory (SharedPreferencesImpl \
                     or a SQLite connection/WAL); it will not observe the new bytes until it reloads \
                     them. Restart the task with raydo_reset {scope: \"task\"} (keeps app data), or \
                     repeat this push with restart_task: true."
                );
            }
        }
        "pull" => {
            let raw_host = host_path.expect("checked");
            let canonical = raydo_mcp::safety::validate_path(raw_host, allowed_roots)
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
            if raydo_protocol::is_live_cached(&path) {
                result["live_cache_warning"] = json!(
                    "the app process is running and holds this data in memory (SharedPreferencesImpl \
                     or a SQLite connection/WAL); it will not observe the removal until it reloads. \
                     Restart the task with raydo_reset {scope: \"task\"} (keeps app data)."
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

fn parse_shared_path(raw: &str, allow_root: bool) -> Result<String, String> {
    if raw.contains('\0') {
        return Err("shared storage path must not contain NUL".to_string());
    }
    if raw.starts_with('/') {
        return Err(
            "shared storage path must be relative to the shared storage root (`/storage/emulated/0`)"
                .to_string(),
        );
    }
    if raw.is_empty() || raw == "." {
        if allow_root {
            return Ok(String::new());
        }
        return Err("shared storage path must name a file or directory inside the shared volume"
            .to_string());
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!(
                "invalid shared storage path `{raw}`: empty, `.` and `..` components are refused"
            ));
        }
        if part.len() > 255 {
            return Err(format!(
                "invalid shared storage path `{raw}`: a component is longer than 255 bytes"
            ));
        }
        parts.push(part);
    }
    Ok(parts.join("/"))
}

fn files_shared_verb(
    op: &str,
    raw_path: &str,
    host_path: Option<&str>,
    overwrite: bool,
    app_data: &Path,
    allowed_roots: &[PathBuf],
) -> Result<Value, BackendError> {
    let rel = parse_shared_path(raw_path, op == "shared_ls")
        .map_err(|reason| files_unsafe_path(reason, "path", allowed_roots))?;
    let guest_path = if rel.is_empty() {
        raydo_services::shared_storage::GUEST_ROOT.to_string()
    } else {
        format!(
            "{}/{}",
            raydo_services::shared_storage::GUEST_ROOT,
            rel
        )
    };
    let mut result = json!({
        "op": op,
        "scope": "shared",
        "path": rel,
        "guest_path": guest_path,
    });
    match op {
        "shared_put" => {
            let raw_host = host_path.expect("checked");
            let canonical = raydo_mcp::safety::validate_path(raw_host, allowed_roots).map_err(
                |reason| {
                    files_unsafe_path(
                        format!("refusing host_path `{raw_host}`: {reason}"),
                        "host_path",
                        allowed_roots,
                    )
                },
            )?;
            if !canonical.is_file() {
                return Err(files_invalid(
                    format!("host_path `{raw_host}` is not a regular file"),
                    "host_path",
                    Some(json!(raw_host)),
                ));
            }
            let facts = crate::engine::app_files::shared_put(
                app_data,
                &rel,
                &canonical,
                overwrite,
            )
            .map_err(|error| files_io(error, op, raw_path))?;
            result["bytes"] = json!(facts.bytes);
            result["sha256"] = json!(facts.sha256);
            result["mode"] = json!(format!("{:04o}", facts.mode));
            result["overwritten"] = json!(facts.overwritten);
            result["overwrite"] = json!(overwrite);
        }
        "shared_ls" => {
            let entries = crate::engine::app_files::shared_list(app_data, &rel)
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
        "shared_read" => {
            let facts = crate::engine::app_files::shared_read(app_data, &rel)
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
        "shared_rm" => {
            let facts = crate::engine::app_files::shared_remove(app_data, &rel)
                .map_err(|error| files_io(error, op, raw_path))?;
            result["removed"] = json!(true);
            result["kind"] = json!(facts.kind);
            result["bytes"] = json!(facts.bytes);
        }
        _ => unreachable!(),
    }
    Ok(result)
}

fn seed_session_files(
    session: &ArtSession,
    files: &[raydo_protocol::AppFile],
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
    raydo_art::session_data::create_dir_nofollow(data, package).map_err(|error| {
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
                 RAYDO_ALLOWED_ROOTS."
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
    // SE2b: lo, `settle: content` on `raydo_reset`. The reset binds the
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
/// The raydo-art input reply already carries the settled tree and the bound C1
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
                     reference is returned and `raydo_observe` serves the PNG"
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
            json!({"tree": true, "png": false, "round_trip": "same-raydo-art-reply"}),
        );
    }
    attach_pip(session, result);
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

/// SE2b: `raydo_reset` binds the relaunched guest's first frame with a
/// strict/fast traversal only. `settle:content` is refused as a structured
/// `INVALID_ARGUMENT` instead of being silently mapped to strict (it would
/// otherwise claim a rule the reset never applied).
fn reset_bind(args: &Value) -> Result<(&'static str, bool), BackendError> {
    let (settle, pixels) = launch_bind(args)?;
    if settle == "content" {
        return Err(BackendError::Failed {
            code: ErrorCode::InvalidArgument,
            detail: "raydo_reset does not bind a content-stable frame: the reset's first frame \
                     is strict (or fast navigation). Use settle:\"content\" on raydo_launch, \
                     raydo_observe/raydo_observe_tree or an input verb instead"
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
        "frame_block",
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
        Some(total) => {
            let mut compact = json!({"total_ms": total});
            if let Some(input) = timing.get("input") {
                for key in ["resolve_kind", "resolve_ms", "resolve_age_ms"] {
                    if let Some(value) = input.get(key) {
                        if !value.is_null() {
                            compact[key] = value.clone();
                        }
                    }
                }
            }
            compact
        }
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
    let target_node_id = object
        .get("node")
        .and_then(|value| value.get("id"))
        .and_then(Value::as_str);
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
                    let same_as_target = target_node_id.is_some()
                        && value.get("id").and_then(Value::as_str) == target_node_id;
                    if !same_as_target || key == "suggest" {
                        compact_hit.insert(key.to_string(), compact_node_ref(value));
                    }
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
/// modules this session did not attach. A module that the launch wanted to
/// attach but could not stays in the list, `off` with its reason in `auto`.
fn attached_modules(modules: &[Value]) -> (Vec<Value>, usize) {
    let off = modules.iter().filter(|row| !is_attached_module(row)).count();
    let attached: Vec<Value> = modules
        .iter()
        .filter(|row| is_attached_module(row) || row.get("auto").is_some_and(Value::is_string))
        .map(|row| {
            let mut entry = json!({
                "id": row.get("id").and_then(Value::as_str).unwrap_or(""),
                "profile": row.get("profile").and_then(Value::as_str).unwrap_or(""),
            });
            if let Some(auto) = row.get("auto").and_then(Value::as_str) {
                entry["auto"] = json!(auto);
            }
            entry
        })
        .collect();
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
    if verbose {
        return;
    }
    let compact = launch_reply_can_compact(result);
    let Some(object) = result.as_object_mut() else {
        return;
    };
    let modules = object.remove("modules").unwrap_or(Value::Null);
    let rows = modules.as_array().cloned().unwrap_or_default();
    let (attached, off) = attached_modules(&rows);
    object.insert("modules".into(), Value::Array(attached));
    object.insert("modules_off".into(), json!(off));
    object.insert("modules_total".into(), json!(rows.len()));
    object.insert("modules_note".into(), json!("full catalog: raydo_services"));
    if !compact {
        return;
    }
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
    object.remove("modules_note");
    if object.get("events").and_then(Value::as_array).is_some_and(Vec::is_empty) {
        object.remove("events");
    }
    if object.get("extra_apks").and_then(Value::as_array).is_some_and(Vec::is_empty) {
        object.remove("extra_apks");
    }
    if object.get("label").and_then(Value::as_str).is_some_and(str::is_empty) {
        object.remove("label");
    }
    for key in [
        "engine_frozen",
        "relaunch",
        "replaced_guest",
        "restarted_finished_task",
        "reused_live_session",
        "tree_guest_truncated",
        "tree_max_nodes_truncated",
        "tree_truncated",
    ] {
        if object.get(key).and_then(Value::as_bool) == Some(false) {
            object.remove(key);
        }
    }
    for key in ["tree_truncated_by", "tree_next_cursor"] {
        if object.get(key).is_some_and(Value::is_null) {
            object.remove(key);
        }
    }
    if object.get("display").is_some_and(|display| display["requested"].is_null()) {
        object.remove("display");
    }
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
        "raydo_tap" | "raydo_text" | "raydo_key" | "raydo_swipe" | "raydo_action" | "long_press"
    ) {
        if let Some(target) = object
            .get("target")
            .cloned()
            .filter(|value| value.is_object())
        {
            object.insert("target".into(), compact_target(&target));
        }
        if object.get("handled").and_then(Value::as_bool) == Some(true) {
            for key in [
                "input_evidence",
                "evidence",
                "acks",
                "modules_summary",
                "evidence_label",
                "insets",
                "animations",
                "trust",
            ] {
                object.remove(key);
            }
            if object.get("extra_apks").and_then(Value::as_array).is_some_and(Vec::is_empty) {
                object.remove("extra_apks");
            }
            if object.get("engine_frozen").and_then(Value::as_bool) == Some(false) {
                object.remove("engine_frozen");
            }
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
        let hint = raydo_protocol::ui::handling_hint(object.get("target"), handled, state_changed);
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
fn handled_evidence(delivery: &Option<raydo_verify::backend::InputDelivery>) -> Value {
    let Some(delivery) = delivery else {
        return json!(raydo_protocol::HandledEvidence::none());
    };
    let unhandled: Vec<u64> = delivery
        .acks
        .iter()
        .filter(|ack| !ack.handled)
        .map(|ack| ack.seq)
        .collect();
    let any_handled = delivery.acks.iter().any(|ack| ack.handled);
    json!(raydo_protocol::HandledEvidence::new(
        raydo_protocol::ui::handled_source(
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
        query: args
            .get("query")
            .and_then(Value::as_str)
            .map(str::to_string),
        clickable_only: args
            .get("clickable_only")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        omit_bounds: args
            .get("include_bounds")
            .and_then(Value::as_bool)
            .is_some_and(|include| !include),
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
    if !node.test_id.is_empty() {
        value["test_id"] = json!(node.test_id);
    }
    if node.occluded {
        value["occluded"] = json!(true);
    }
    if node.r#virtual {
        value["virtual"] = json!(true);
    }
    if node.webview {
        value["webview"] = json!(true);
    }
    if !node.text_boxes.is_empty() {
        value["text_boxes"] = json!(
            node.text_boxes
                .iter()
                .map(|b| {
                    let mut item = json!({
                        "kind": b.kind,
                        "bounds": b.bounds.to_string(),
                        "text": b.text,
                    });
                    if !b.url.is_empty() {
                        item["url"] = json!(b.url);
                    }
                    item
                })
                .collect::<Vec<_>>()
        );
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
        ProtocolBackend::RaydoNative,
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
        ProtocolBackend::RaydoNative,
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
        ProtocolBackend::RaydoNative,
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
    let record = raydo_verify::settle::settle_record(settle, 0);
    let error = BackendError::Protocol {
        code: ErrorCode::Timeout,
        detail: format!(
            "the action was delivered but its settle timed out ({reason}); the bound tree/frame \
             is the latest observed state, not a settled one"
        ),
        hint: Some(
            "The input landed in the app; only the settle wait timed out, so this is not a pass. \
             Read `details.delivery` (handled, state_changed, first_change_ms, acks) to see what \
             the input did, call `raydo_observe_tree` to re-observe the current screen, use \
             `settle: \"content\"` for a screen whose content is stable while pixels animate, or \
             `animations: off` for framework animations; raise `settle_timeout_ms` for a slow app."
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
                "infinite_animators": settle.get("infinite_animators").cloned().unwrap_or_else(|| json!([])),
                "active_view_animations": settle.get("active_view_animations").cloned().unwrap_or_else(|| json!([])),
                "changing_regions": settle.get("changing_regions").cloned().unwrap_or_else(|| json!([])),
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
            .get(raydo_protocol::TASK_FINISHED_DETAIL)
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
        ProtocolBackend::RaydoNative,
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
            ProtocolBackend::RaydoNative,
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
            ProtocolBackend::RaydoNative,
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
        ProtocolBackend::RaydoNative,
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
        None => raydo_mcp::session_backend::default_session_id().to_string(),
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
) -> Result<Option<raydo_services::display::DisplayOverride>, BackendError> {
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
        Some(Value::String(spec)) => match raydo_services::display::DisplayOverride::parse_result(spec) {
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
#[path = "serve_tests.rs"]
mod tests;
