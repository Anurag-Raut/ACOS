//! The Unix-socket server the guest provider talks to: one socket per session,
//! framed messages exactly as `results/handoff/WVB/WIRE.md` specifies, and the
//! per-view event pumps that turn DevTools events into `navigation.*`,
//! `render.invalidated`, `req.intercept` and `js.call`.
//!
//! Failure behaviour, in one place:
//! * an unknown op is `UNSUPPORTED`;
//! * an op on a view the engine no longer has is `NO_VIEW` (never a silent
//!   success against a stale target);
//! * a guest that does not answer a host request within 30 s makes the page side
//!   fail, and the count is reported in `engineStatus.unanswered`.

use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::broker::{Broker, Session};
use crate::error::{Error, Result};
use crate::view::bridge::{BridgeEvent, CALL_PROMPT};
use crate::view::page::{MainAnswer, MainRequest};
use crate::view::{base64_encode, truncate, Viewport};
use crate::wire::{
    err_response, event, ok_response, read_frame, write_frame, Blob, ErrorBody, Frame,
    HOST_REQUEST_TIMEOUT, PROTO,
};

/// How many requests one connection handles concurrently.
const WORKERS: usize = 4;

/// Connection identity for per-Session data-directory bookkeeping.
static NEXT_CONN_ID: AtomicU64 = AtomicU64::new(1);

/// An op that took at least this long is reported in the broker's log (the
/// normal `ax`/`render`/`input.*` op is milliseconds; the measured pathologies
/// are 1-30 s, and an unattributed 30 s wait was exactly what the merge's
/// `NO_VIEW` investigation could not explain).
const SLOW_OP_MS: u128 = 1500;
/// Cap on concurrent `Fetch.requestPaused` round trips per connection.
const MAX_INTERCEPTS: usize = 128;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub socket_path: PathBuf,
    pub session_id: String,
}

/// A running server. Dropping it stops the accept loop and removes the socket.
pub struct ServerHandle {
    socket: PathBuf,
    /// `(st_dev, st_ino)` of the socket node bound by this server, so `Drop`
    /// never unlinks a replacement broker's socket at the same path.
    socket_id: Option<SocketId>,
    stop: Arc<AtomicBool>,
    stop_cv: Arc<(Mutex<()>, Condvar)>,
    threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
    broker: Arc<Broker>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SocketId {
    dev: u64,
    ino: u64,
    ctime: i64,
    ctime_nsec: i64,
}

fn path_dev_ino(path: &Path) -> Option<SocketId> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some(SocketId {
        dev: meta.dev(),
        ino: meta.ino(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
    })
}

impl ServerHandle {
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    pub fn broker(&self) -> &Arc<Broker> {
        &self.broker
    }

    /// Block until the server has stopped. The watcher's idle exit sets the
    /// flag; this call never signals the broker itself, so a daemon's main loop
    /// is "serve until something stops us".
    pub fn wait(&self) {
        while !self.stopped() {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Whether every server thread has finished.
    fn stopped(&self) -> bool {
        self.threads
            .lock()
            .map(|t| t.iter().all(|h| h.is_finished()))
            .unwrap_or(true)
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.stop_cv.1.notify_all();
        self.broker.shutdown();
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop();
        if let Ok(mut threads) = self.threads.lock() {
            for t in threads.drain(..) {
                let _ = t.join();
            }
        }
        // Only unlink if the path still refers to the socket node this instance
        // created; an exiting old broker must never delete a newer broker's
        // live socket.
        if let Some(expected) = self.socket_id {
            if path_dev_ino(&self.socket) == Some(expected) {
                let _ = std::fs::remove_file(&self.socket);
            }
        }
    }
}

/// File name of the per-session socket inside the session directory
/// (`WIRE.md` §0: the guest connects to `/run/acos/webview.sock`).
pub const SESSION_SOCKET_FILE: &str = "webview.sock";

/// How a server names the sessions that arrive on its listener.
#[derive(Debug, Clone)]
enum AcceptMode {
    /// One fixed session: the per-session socket `serve()` binds.
    Single(String),
    /// Many sessions on one host-wide socket (the shared daemon): each
    /// connection announces its session with one attach line first.
    Attached,
}

/// Shared-daemon options (`acos-webview --shared`, WV5b).
#[derive(Debug, Clone, Default)]
pub struct SharedConfig {
    /// Exit the daemon once no session has been attached for this long. The
    /// engine idle-stops on `BrokerConfig::idle_shutdown`; this is the process
    /// going away too, so the *next* WebView starts a fresh daemon.
    pub idle_exit: Option<Duration>,
}

/// Serve one session socket.
pub fn serve(broker: Arc<Broker>, cfg: &ServerConfig) -> Result<ServerHandle> {
    let listener = bind_socket(&cfg.socket_path)?;
    Ok(start_server(
        broker,
        cfg.socket_path.clone(),
        listener,
        AcceptMode::Single(cfg.session_id.clone()),
        SharedConfig::default(),
    ))
}

/// Serve the **host-wide** socket: one connection per session, each with its own
/// browser context (ADR-0031 item 3, one engine per host). This is what
/// `acos-webview --shared` runs; per-session gates attach to it.
pub fn serve_shared(
    broker: Arc<Broker>,
    socket: &Path,
    shared: SharedConfig,
) -> Result<ServerHandle> {
    let listener = bind_socket(socket)?;
    Ok(start_server(
        broker,
        socket.to_path_buf(),
        listener,
        AcceptMode::Attached,
        shared,
    ))
}

/// Bind a server socket **without stealing a live endpoint**.
///
/// A stale node (a broker that died without cleaning up) is removed and
/// re-bound; a node somebody is still listening on is an error the caller
/// reports. Blindly unlinking first would let a second daemon take over the
/// endpoint of a running one, splitting sessions across two engines — measured
/// in the WV5b two-session test before this was written.
fn bind_socket(path: &Path) -> Result<UnixListener> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            Error::proto("INTERNAL", format!("socket dir {}: {e}", parent.display()))
        })?;
    }
    let listener = match UnixListener::bind(path) {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if UnixStream::connect(path).is_ok() {
                return Err(Error::proto(
                    "ADDR_IN_USE",
                    format!("another broker is listening on {}", path.display()),
                ));
            }
            // Nobody answers: the node is stale.
            let _ = std::fs::remove_file(path);
            UnixListener::bind(path)
                .map_err(|e| Error::proto("INTERNAL", format!("bind {}: {e}", path.display())))?
        }
        Err(e) => {
            return Err(Error::proto(
                "INTERNAL",
                format!("bind {}: {e}", path.display()),
            ))
        }
    };
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    listener.set_nonblocking(true).ok();
    Ok(listener)
}

fn start_server(
    broker: Arc<Broker>,
    socket: PathBuf,
    listener: UnixListener,
    mode: AcceptMode,
    shared: SharedConfig,
) -> ServerHandle {
    let socket_id = path_dev_ino(&socket);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_cv = Arc::new((Mutex::new(()), Condvar::new()));
    let conns: Arc<Mutex<Vec<Arc<Conn>>>> = Arc::new(Mutex::new(Vec::new()));
    let mut threads = Vec::new();

    // Accept loop.
    {
        let stop = Arc::clone(&stop);
        let stop_cv = Arc::clone(&stop_cv);
        let conns = Arc::clone(&conns);
        let broker = Arc::clone(&broker);
        let mode = mode.clone();
        if let Ok(h) = std::thread::Builder::new()
            .name("wv-accept".into())
            .spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let mut live = conns.lock().expect("conns");
                            live.retain(|c| !c.closed());
                            // One connection per **session** socket. The shared
                            // broker is one socket for the whole host, so its
                            // connections are one per session and all allowed;
                            // a per-session socket takes exactly one.
                            let single = matches!(mode, AcceptMode::Single(_));
                            if single && !live.is_empty() {
                                // One connection per session socket.
                                let body = err_response(
                                    "g?",
                                    &ErrorBody::new(
                                        crate::wire::code::ALREADY_CONNECTED,
                                        "a guest connection is already attached to this session socket",
                                    ),
                                );
                                if let Ok(bytes) = crate::wire::encode_json(&body) {
                                    let _ = write_frame(&mut stream, &bytes);
                                }
                                continue;
                            }
                            let Some((session_id, unsupported_log, network)) = session_for(
                                &mut stream,
                                &mode,
                                live.iter().filter(|c| !c.closed()).count(),
                                &stop,
                                &stop_cv,
                            ) else {
                                if stop.load(Ordering::SeqCst) {
                                    break;
                                }
                                continue;
                            };
                            let conn = Arc::new(Conn::new(
                                stream,
                                Arc::clone(&broker),
                                session_id,
                                unsupported_log,
                                network,
                            ));
                            live.push(Arc::clone(&conn));
                            drop(live);
                            let c = Arc::clone(&conn);
                            std::thread::Builder::new()
                                .name("wv-conn".into())
                                .spawn(move || c.run())
                                .ok();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(20)),
                    }
                }
            })
        {
            threads.push(h);
        }
    }

    // Watcher: engine health, idle shutdown, the events the guest must see, and
    // (shared mode) the daemon's own idle exit.
    {
        let stop = Arc::clone(&stop);
        let stop_cv = Arc::clone(&stop_cv);
        let conns = Arc::clone(&conns);
        let broker = Arc::clone(&broker);
        let socket = socket.clone();
        if let Ok(h) = std::thread::Builder::new()
            .name("wv-watch".into())
            .spawn(move || {
                let mut last_restarts = broker.restarts();
                let mut idle_since = Instant::now();
                while !stop.load(Ordering::SeqCst) {
                    {
                        let guard = stop_cv.0.lock().expect("stop_cv");
                        if !stop.load(Ordering::SeqCst) {
                            let _ = stop_cv.1.wait_timeout(guard, Duration::from_millis(250));
                        }
                    }
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match broker.tick() {
                        crate::broker::Tick::Restarted { .. } => {
                            let _ = broker.restart_now();
                        }
                        crate::broker::Tick::IdleShutdown => {
                            for c in conns.lock().expect("conns").iter() {
                                c.send_event(
                                    "session.closing",
                                    json!({"reason": "idle", "idleShutdownMs": broker.config().idle_shutdown.as_millis() as u64}),
                                );
                            }
                        }
                        crate::broker::Tick::Nothing => {}
                    }
                    let now = broker.restarts();
                    if now != last_restarts {
                        last_restarts = now;
                        for c in conns.lock().expect("conns").iter() {
                            c.on_engine_restart();
                        }
                    }
                    let no_session = {
                        let live = conns.lock().expect("conns");
                        live.iter().all(|c| c.closed())
                    };
                    if !no_session {
                        idle_since = Instant::now();
                    }
                    if let Some(limit) = shared.idle_exit {
                        if no_session && idle_since.elapsed() >= limit {
                            // No session has been attached for `limit`: stop the
                            // engine and go away, so the next WebView starts a
                            // fresh daemon instead of an idle resident process.
                            eprintln!(
                                "acos-webview: no session for {}s, exiting ({})",
                                limit.as_secs(),
                                socket.display()
                            );
                            stop.store(true, Ordering::SeqCst);
                        }
                    }
                }
            })
        {
            threads.push(h);
        }
    }

    ServerHandle {
        socket,
        socket_id,
        stop,
        stop_cv,
        threads: Mutex::new(threads),
        broker,
    }
}

/// The session id for a freshly accepted connection, answering the attach line
/// in shared mode. `None` means the peer did not identify itself and the
/// connection is dropped (it never became a session).
///
/// **WVSCOPE:** the line carries the client's build id and the answer carries
/// this daemon's (`results/handoff/WVB/WIRE.md` §0.1). A client of another build
/// is refused with `BUILD_MISMATCH`; a daemon that has no session left then stops
/// itself, so the newer build can start its own broker on the same endpoint
/// instead of running a second one beside a daemon nobody uses. A client with a
/// session attached is never signalled: that engine belongs to a live session.
fn session_for(
    stream: &mut UnixStream,
    mode: &AcceptMode,
    live_sessions: usize,
    stop: &AtomicBool,
    stop_cv: &(Mutex<()>, Condvar),
) -> Option<(String, Option<PathBuf>, Option<crate::NetworkPolicy>)> {
    match mode {
        AcceptMode::Single(id) => Some((id.clone(), None, None)),
        AcceptMode::Attached => {
            let line = read_line(stream, Duration::from_secs(2))?;
            let v: Value = serde_json::from_slice(&line).ok()?;
            let attach = v["attach"].as_u64();
            let sid = v["session"].as_str().unwrap_or("").to_string();
            let sid = if sid.is_empty() {
                "session".to_string()
            } else {
                sid
            };
            let unsupported_log = v["unsupportedLog"]
                .as_str()
                .filter(|p| !p.is_empty())
                .map(PathBuf::from);
            let network = match v.get("network") {
                None | Some(Value::Null) => None,
                Some(raw) => match serde_json::from_value::<crate::NetworkPolicy>(raw.clone()) {
                    Ok(policy) => Some(policy),
                    Err(e) => {
                        eprintln!("acos-webview: invalid attach network policy: {e}");
                        return None;
                    }
                },
            };
            match attach {
                // v1 (a gate that predates the build check). Served, because it
                // is the *client* that must not trust a stranger; the answer
                // still names this build so a v2 client can tell.
                Some(1) => {
                    eprintln!(
                        "acos-webview: attach v1 (no build id) from a client of another build; \
                         serving it (this broker is {})",
                        crate::build_id()
                    );
                }
                Some(n) if n == crate::gate::ATTACH_PROTO as u64 => {
                    let client = v["build"].as_str().unwrap_or("");
                    if client != crate::build_id() {
                        let exiting = live_sessions == 0;
                        eprintln!(
                            "acos-webview: BUILD_MISMATCH: client build {} != broker build {} \
                             ({} session(s) attached{})",
                            if client.is_empty() { "<none>" } else { client },
                            crate::build_id(),
                            live_sessions,
                            if exiting { "; exiting, nothing is left to serve" } else { "" }
                        );
                        let answer = json!({
                            "ok": false,
                            "code": crate::wire::code::BUILD_MISMATCH,
                            "build": crate::build_id(),
                            "sessions": live_sessions,
                            "exiting": exiting,
                        });
                        let mut bytes = answer.to_string().into_bytes();
                        bytes.push(b'\n');
                        let _ = stream.write_all(&bytes);
                        let _ = stream.flush();
                        if exiting {
                            stop.store(true, Ordering::SeqCst);
                            stop_cv.1.notify_all();
                        }
                        return None;
                    }
                }
                _ => {
                    let _ = stream.write_all(
                        b"{\"ok\":false,\"error\":\"attach version unsupported\"}\n",
                    );
                    let _ = stream.flush();
                    return None;
                }
            }
            let mut bytes = json!({"ok": true, "build": crate::build_id()})
                .to_string()
                .into_bytes();
            bytes.push(b'\n');
            stream.write_all(&bytes).ok()?;
            stream.flush().ok()?;
            stream.set_read_timeout(None).ok()?;
            Some((sid, unsupported_log, network))
        }
    }
}

/// One `\n`-terminated line, read byte-wise so no guest frame is ever swallowed
/// by a buffered reader (the attach line is the only thing read outside the
/// framing).
fn read_line(stream: &mut UnixStream, timeout: Duration) -> Option<Vec<u8>> {
    stream.set_read_timeout(Some(timeout)).ok()?;
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while buf.len() < 4096 {
        match stream.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => return Some(buf),
            Ok(1) => buf.push(byte[0]),
            Ok(_) => return None,
            Err(_) => return None,
        }
    }
    None
}

/// One guest connection.
pub struct Conn {
    writer: Mutex<BufWriter<UnixStream>>,
    reader: Mutex<Option<BufReader<UnixStream>>>,
    broker: Arc<Broker>,
    session_id: String,
    conn_id: u64,
    data_dir_suffix: Mutex<Option<String>>,
    session: Mutex<Option<Arc<Session>>>,
    pending: Mutex<HashMap<String, SyncSender<Value>>>,
    next_host_id: AtomicU32,
    closed: AtomicBool,
    unanswered: AtomicU32,
    intercepts: AtomicUsize,
    /// Frame pulls dispatched on their own threads (bounded, see
    /// [`Conn::dispatch_render`]).
    frame_pulls: AtomicUsize,
    pumps: Mutex<Vec<std::thread::JoinHandle<()>>>,
    hello: AtomicBool,
    unsupported_log: Option<PathBuf>,
    network: Option<crate::NetworkPolicy>,
    limitations: Mutex<std::collections::HashSet<(i64, String)>>,
}

impl Conn {
    fn new(
        stream: UnixStream,
        broker: Arc<Broker>,
        session_id: String,
        unsupported_log: Option<PathBuf>,
        network: Option<crate::NetworkPolicy>,
    ) -> Self {
        let read_half = stream
            .try_clone()
            .unwrap_or_else(|_| stream.try_clone().expect("clone socket"));
        Self {
            writer: Mutex::new(BufWriter::new(stream)),
            reader: Mutex::new(Some(BufReader::new(read_half))),
            broker,
            session_id,
            conn_id: NEXT_CONN_ID.fetch_add(1, Ordering::SeqCst),
            data_dir_suffix: Mutex::new(None),
            session: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            next_host_id: AtomicU32::new(1),
            closed: AtomicBool::new(false),
            unanswered: AtomicU32::new(0),
            intercepts: AtomicUsize::new(0),
            frame_pulls: AtomicUsize::new(0),
            pumps: Mutex::new(Vec::new()),
            hello: AtomicBool::new(false),
            unsupported_log,
            network,
            limitations: Mutex::new(std::collections::HashSet::new()),
        }
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn send_value(&self, msg: &Value) -> bool {
        let Ok(bytes) = crate::wire::encode_json(msg) else {
            return false;
        };
        let mut w = self.writer.lock().expect("writer");
        if write_frame(&mut *w, &bytes).is_err() {
            drop(w);
            self.closed.store(true, Ordering::SeqCst);
            return false;
        }
        true
    }

    fn send_event(&self, name: &str, fields: Value) -> bool {
        self.send_value(&event(name, fields))
    }

    /// Send a JSON response and (for `render`) its blob atomically, so no other
    /// response can be interleaved between them.
    fn send_response(&self, value: &Value, blob: Option<&Blob>) -> bool {
        let Ok(bytes) = crate::wire::encode_json(value) else {
            return false;
        };
        let blob_bytes = match blob {
            Some(b) => match crate::wire::encode_blob(b) {
                Ok(v) => Some(v),
                Err(_) => return false,
            },
            None => None,
        };
        let mut w = self.writer.lock().expect("writer");
        if write_frame(&mut *w, &bytes).is_err() {
            drop(w);
            self.closed.store(true, Ordering::SeqCst);
            return false;
        }
        if let Some(b) = blob_bytes {
            if write_frame(&mut *w, &b).is_err() {
                drop(w);
                self.closed.store(true, Ordering::SeqCst);
                return false;
            }
        }
        true
    }

    /// Ask the guest something and wait for the answer (host→guest request).
    fn host_request(&self, op: &str, params: Value) -> Result<Value> {
        let n = self.next_host_id.fetch_add(1, Ordering::SeqCst);
        let id = format!("h{n}");
        let (tx, rx) = sync_channel(1);
        self.pending.lock().expect("pending").insert(id.clone(), tx);
        let mut msg = params;
        msg["id"] = json!(id);
        msg["op"] = json!(op);
        if !self.send_value(&msg) {
            self.pending.lock().expect("pending").remove(&id);
            return Err(Error::proto(
                crate::wire::code::INTERNAL,
                "connection closed while sending a host request",
            ));
        }
        match rx.recv_timeout(HOST_REQUEST_TIMEOUT) {
            Ok(answer) => {
                if answer["ok"].as_bool().unwrap_or(false) {
                    Ok(answer["result"].clone())
                } else {
                    let body: ErrorBody = serde_json::from_value(answer["error"].clone())
                        .unwrap_or_else(|_| {
                            ErrorBody::new(crate::wire::code::INTERNAL, answer["error"].to_string())
                        });
                    Err(Error::proto(body.code, body.message))
                }
            }
            Err(_) => {
                self.pending.lock().expect("pending").remove(&id);
                self.unanswered.fetch_add(1, Ordering::SeqCst);
                Err(Error::proto(
                    crate::wire::code::TIMEOUT,
                    format!("guest did not answer {op} within {HOST_REQUEST_TIMEOUT:?}"),
                ))
            }
        }
    }

    fn record_limitation(&self, view_id: i64, method: &str, message: &str) -> bool {
        if !self
            .limitations
            .lock()
            .expect("limitations")
            .insert((view_id, method.to_string()))
        {
            return false;
        }
        let Some(path) = self.unsupported_log.as_deref() else {
            return false;
        };
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        else {
            return false;
        };
        use std::io::Write as _;
        let line = json!({
            "method": method,
            "call": method,
            "view": view_id,
            "message": message,
            "kind": "webview_limitation",
        });
        writeln!(file, "{line}").is_ok()
    }

    fn on_engine_restart(&self) {
        if let Some(session) = self.session.lock().expect("session").clone() {
            let views = session.drop_views();
            // Every target died with the engine, so the session's map is empty
            // from here on: the guest must re-create its views (it is told with
            // `engine.restarted`). Say so in the log, with the count: a
            // `NO_VIEW: no view <id>` in a guest log is this line or nothing.
            eprintln!(
                "acos-webview: session {}: engine restarted (restart {}, generation {}), \
                 dropped {} view(s): every target died with the engine",
                session.id,
                self.broker.restarts(),
                session.generation,
                views.len()
            );
        }
        self.send_event(
            "engine.restarted",
            json!({"restarts": self.broker.restarts(), "reason": "engine exited"}),
        );
    }

    fn run(self: Arc<Self>) {
        let (tx, rx) = sync_channel::<Value>(64);
        let rx = Arc::new(Mutex::new(rx));
        for i in 0..WORKERS {
            let conn = Arc::clone(&self);
            let rx = Arc::clone(&rx);
            std::thread::Builder::new()
                .name(format!("wv-worker-{i}"))
                .spawn(move || loop {
                    let req = {
                        let guard = rx.lock().expect("rx");
                        guard.recv()
                    };
                    let Ok(req) = req else { return };
                    conn.dispatch(req);
                })
                .ok();
        }
        let mut reader = self
            .reader
            .lock()
            .expect("reader")
            .take()
            .expect("reader taken once");
        loop {
            match read_frame(&mut reader) {
                Ok(Frame::Json(msg)) => {
                    self.route(msg, &tx);
                }
                Ok(Frame::Blob(b)) => {
                    // Blobs only travel host→guest; one arriving is a protocol
                    // error the guest must see.
                    self.send_value(&err_response(
                        &b.id,
                        &ErrorBody::new(
                            crate::wire::code::BAD_FRAME,
                            "the broker does not accept blobs from the guest",
                        ),
                    ));
                }
                Err(crate::wire::WireError::Eof) => break,
                Err(e) => {
                    self.send_value(&err_response(
                        "g?",
                        &ErrorBody::new(crate::wire::code::BAD_FRAME, e.to_string()),
                    ));
                    break;
                }
            }
        }
        self.closed.store(true, Ordering::SeqCst);
        // Close both directions so a proxy waiting on this side sees EOF now,
        // not when the accept loop next drops this connection.
        if let Ok(w) = self.writer.lock() {
            let _ = w.get_ref().shutdown(std::net::Shutdown::Both);
        }
        // Wake every local waiter.
        for (_, tx) in self.pending.lock().expect("pending").drain() {
            let _ = tx.send(
                json!({"ok": false, "error": {"code": "INTERNAL", "message": "connection closed"}}),
            );
        }
        if let Some(session) = self.session.lock().expect("session").as_ref() {
            session.detach_dir_suffix(self.conn_id);
            self.broker.release_session(session);
        }
        let pumps: Vec<_> = self
            .pumps
            .lock()
            .map(|mut p| p.drain(..).collect())
            .unwrap_or_default();
        for p in pumps {
            let _ = p.join();
        }
    }

    fn route(self: &Arc<Self>, msg: Value, work: &SyncSender<Value>) {
        let id = msg["id"].as_str().unwrap_or("").to_string();
        if id.starts_with('h') {
            // Answer to one of our host→guest requests.
            if let Some(tx) = self.pending.lock().expect("pending").remove(&id) {
                let _ = tx.send(msg);
            }
            return;
        }
        if msg.get("op").is_some() {
            // WVFAIR: a frame pull gets its own thread, never one of the
            // connection's shared workers. A slow page's `render` used to
            // occupy a worker for seconds, and input / JavaScript-interface
            // calls queued behind it on the same channel — the guest's tap ack
            // arrived 2 s late and the click was lost (WV8 §5). Bounded by
            // [`Conn::dispatch_render`]; the fair gate
            // ([`crate::fair::FrameGate`]) bounds the per-view engine work.
            if msg["op"].as_str() == Some("render") {
                let view = self.view_for_frame_order(&msg);
                self.dispatch_render(msg, view);
                return;
            }
            if work.send(msg).is_err() {
                self.closed.store(true, Ordering::SeqCst);
            }
            return;
        }
        // No id and no op: an unsolicited event. v1 guests do not send events;
        // say so instead of dropping it on the floor.
        self.send_value(&err_response(
            &id,
            &ErrorBody::new(
                crate::wire::code::BAD_REQUEST,
                "unsolicited messages must be requests ({id, op}) or responses ({id, ok})",
            ),
        ));
    }

    // --- request dispatch -------------------------------------------------

    /// Run a frame pull on its own thread.
    ///
    /// In-flight pulls are bounded by the session's view budget (plus a small
    /// margin): the gate coalesces per view, so the bound is the number of
    /// views a guest can name, and a guest that floods `render` after its views
    /// are gone gets a structured `FRAME_FAILED` instead of an unbounded thread
    /// spawn.
    /// Claim this render op in the view's order before it is spawned, so a
    /// navigation dispatched after it waits for that frame first.
    fn view_for_frame_order(&self, msg: &Value) -> Option<Arc<crate::view::View>> {
        let id = msg["view"].as_i64()?;
        let session = self.session.lock().ok().and_then(|g| g.clone())?;
        let view = session.view(id)?;
        view.note_render_queued();
        Some(view)
    }

    fn dispatch_render(
        self: &Arc<Self>,
        msg: Value,
        view: Option<Arc<crate::view::View>>,
    ) {
        let limit = self.broker.config().max_views * 2 + 4;
        let in_flight = self.frame_pulls.fetch_add(1, Ordering::SeqCst) + 1;
        if in_flight > limit {
            self.frame_pulls.fetch_sub(1, Ordering::SeqCst);
            let id = msg["id"].as_str().unwrap_or("g?").to_string();
            self.send_value(&err_response(
                &id,
                &ErrorBody::new(
                    crate::wire::code::FRAME_FAILED,
                    format!(
                        "{in_flight} frame pulls are already in flight on this session \
                         (max {limit}); a view has at most one outstanding pull"
                    ),
                ),
            ));
            return;
        }
        let conn = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("wv-frame-{}", in_flight))
            .spawn(move || {
                conn.dispatch(msg);
                if let Some(view) = view {
                    view.note_render_done();
                }
                conn.frame_pulls.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.frame_pulls.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn dispatch(self: &Arc<Self>, req: Value) {
        let id = req["id"].as_str().unwrap_or("g?").to_string();
        let op = req["op"].as_str().unwrap_or("").to_string();
        let started = Instant::now();
        if op != "hello" && !self.hello.load(Ordering::SeqCst) {
            self.send_value(&err_response(
                &id,
                &ErrorBody::new(
                    crate::wire::code::BAD_REQUEST,
                    "hello must be the first message on a session socket",
                ),
            ));
            return;
        }
        let outcome = self.handle(&op, &req);
        // Honest instrumentation, not a trace switch: an op that took longer
        // than any op should names itself in the broker's log, so "the engine
        // answered nothing for 30 s" has a line pointing at what was waiting
        // (measured: `ax`/`view.evaluateJavascript` on a page whose main thread
        // is busy in 1.9 s slices, blocked behind a `beginFrame`).
        let ms = started.elapsed().as_millis();
        if ms >= SLOW_OP_MS {
            eprintln!(
                "acos-webview: slow op {op} view={} id={id} took {ms}ms",
                req["view"].as_i64().unwrap_or(-1)
            );
        }
        match outcome {
            Ok(Outcome::Value(v)) => {
                self.send_response(&ok_response(&id, v), None);
            }
            Ok(Outcome::Frame(v, blob)) => {
                self.send_response(&ok_response(&id, v), Some(&blob));
            }
            Err(e) => {
                let mut body = ErrorBody::new(e.code(), e.to_string());
                if let Error::Proto { code, .. } = &e {
                    body.code = code.clone();
                }
                self.send_value(&err_response(&id, &body));
            }
        }
    }

    fn handle(self: &Arc<Self>, op: &str, req: &Value) -> Result<Outcome> {
        let sid = req["session"].as_str().unwrap_or("");
        match op {
            "hello" => {
                // A version is an integer (`proto: 2`). A guest that spells a
                // float (WV6's `1.1`) or an older number is refused with
                // `PROTO_VERSION` naming this broker's version — never coerced.
                if req["proto"].as_u64().map(|v| v as u32) != Some(PROTO) {
                    return Err(Error::proto(
                        crate::wire::code::PROTO_VERSION,
                        format!(
                            "proto {:?} unsupported; this broker speaks {PROTO}",
                            req["proto"]
                        ),
                    ));
                }
                if !sid.is_empty() && sid != self.session_id {
                    return Err(Error::proto(
                        crate::wire::code::BAD_REQUEST,
                        "hello session does not match this connection's gate-assigned Session",
                    ));
                }
                let suffix = req["dataDirSuffix"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let session_id = self.session_id.clone();
                let previous = self.session.lock().expect("session").clone();
                let session = self.broker.open_session_with_policy(
                    &session_id,
                    self.network.clone(),
                    self.unsupported_log.clone(),
                )?;
                if let Some(previous) = previous.as_ref() {
                    previous.detach_dir_suffix(self.conn_id);
                }
                if !session.attach_dir_suffix(self.conn_id, suffix.clone()) {
                    return Err(Error::proto(
                        crate::wire::code::BAD_REQUEST,
                        "Using WebView from more than one process at once with the same data directory is not supported",
                    ));
                }
                let same_session = previous
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(p, &session));
                if !same_session {
                    session.connections.fetch_add(1, Ordering::SeqCst);
                }
                *self.data_dir_suffix.lock().expect("data dir suffix") = suffix;
                *self.session.lock().expect("session") = Some(Arc::clone(&session));
                self.hello.store(true, Ordering::SeqCst);
                let v = self.broker.engine_version()?;
                Ok(Outcome::Value(json!({
                    "proto": PROTO,
                    "session": session_id,
                    // WYSIWYG about *which code* answers (WVSCOPE): a guest that
                    // reconnects after a broker restart can tell whether it is
                    // talking to the same build. The gate refuses a broker of
                    // another build outright (WIRE.md §0.1); this is the same
                    // fact on the guest wire.
                    "broker": {
                        "build": crate::build_id(),
                        "pid": std::process::id(),
                    },
                    "engine": {
                        "product": v.product,
                        "version": v.version,
                        "revision": v.revision,
                        "protocolVersion": v.protocol_version,
                        "userAgent": v.user_agent,
                    },
                    "limits": {
                        "maxViews": self.broker.config().max_views,
                        "maxFrameBytes": crate::wire::MAX_FRAME,
                    },
                })))
            }
            "ping" => {
                let t0 = Instant::now();
                let _ = self.broker.engine_status();
                Ok(Outcome::Value(json!({
                    "pong": true,
                    "engineMs": (t0.elapsed().as_secs_f64() * 1000.0 * 10.0).round() / 10.0,
                })))
            }
            "engineStatus" => {
                let mut v = self.broker.engine_status();
                v["unanswered"] = json!(self.unanswered.load(Ordering::SeqCst));
                v["build"] = json!(crate::build_id());
                Ok(Outcome::Value(v))
            }
            "memory" => {
                let mut v = self.broker.memory(req["detail"].as_bool().unwrap_or(false));
                v["blobBytes"] = json!(0);
                Ok(Outcome::Value(v))
            }
            _ => {
                let session = self
                    .session
                    .lock()
                    .expect("session")
                    .clone()
                    .ok_or_else(|| {
                        Error::proto(crate::wire::code::INTERNAL, "no session; send hello first")
                    })?;
                if op.starts_with("cookie.") {
                    return self.handle_cookie_op(op, req, &session);
                }
                if op == "session.setTimersPaused" {
                    let paused = req["paused"].as_bool().ok_or_else(|| {
                        Error::proto(
                            crate::wire::code::BAD_REQUEST,
                            "session.setTimersPaused needs paused",
                        )
                    })?;
                    let views = session.set_timers_paused(paused)?;
                    return Ok(Outcome::Value(json!({
                        "paused": paused,
                        "views": views,
                    })));
                }
                self.handle_view_op(op, req, &session)
            }
        }
    }

    fn handle_view_op(
        self: &Arc<Self>,
        op: &str,
        req: &Value,
        session: &Arc<Session>,
    ) -> Result<Outcome> {
        use crate::wire::code;
        let view_id = req["view"].as_i64().unwrap_or(-1);
        // Ops that create/destroy a view are answered before the id lookup.
        match op {
            "view.create" => {
                let vp = Viewport::new(
                    req["width"].as_u64().unwrap_or(0) as u32,
                    req["height"].as_u64().unwrap_or(0) as u32,
                    req["density"].as_f64().unwrap_or(0.0),
                )?;
                let url = req["url"].as_str().unwrap_or("about:blank").to_string();
                let adopted_target = req["targetId"].as_str().map(str::to_string);
                let (view, deferred) = if let Some(target_id) = adopted_target.as_deref() {
                    self.broker
                        .create_view_from_target(session, view_id, vp, target_id)?
                } else {
                    (self.broker.create_view(session, view_id, vp)?, false)
                };
                let apply_create_settings = |view: &Arc<crate::view::View>| -> Result<()> {
                    if let Some(ua) = req["userAgent"].as_str() {
                        view.set_user_agent(ua)?;
                    }
                    if let Some(enabled) = req.get("javascriptEnabled").and_then(Value::as_bool) {
                        view.apply_settings(&json!({"javascriptEnabled": enabled}))?;
                    }
                    if let Some(settings) = req.get("settings") {
                        let (_applied, rejected) = view.apply_settings(settings)?;
                        if !rejected.is_empty() {
                            return Err(Error::proto(
                                code::UNSUPPORTED,
                                format!(
                                    "view.create settings rejected: {}",
                                    rejected.join(", ")
                                ),
                            ));
                        }
                    }
                    Ok(())
                };
                let apply_create_interfaces = |view: &Arc<crate::view::View>| -> Result<()> {
                    let Some(value) = req.get("javascriptInterfaces") else {
                        return Ok(());
                    };
                    let map = value.as_object().ok_or_else(|| {
                        Error::proto(
                            code::BAD_REQUEST,
                            "javascriptInterfaces must be an object of name -> [methods]",
                        )
                    })?;
                    for (name, methods) in map {
                        let methods = methods.as_array().ok_or_else(|| {
                            Error::proto(
                                code::BAD_REQUEST,
                                format!("javascriptInterfaces[{name}] must be an array"),
                            )
                        })?;
                        let mut names = Vec::with_capacity(methods.len());
                        for method in methods {
                            let method = method.as_str().ok_or_else(|| {
                                Error::proto(
                                    code::BAD_REQUEST,
                                    format!(
                                        "javascriptInterfaces[{name}] methods must be strings"
                                    ),
                                )
                            })?;
                            names.push(method.to_string());
                        }
                        view.add_javascript_interface(name, &names)?;
                    }
                    Ok(())
                };
                let setup = |view: &Arc<crate::view::View>| -> Result<()> {
                    view.enable_navigation_intercepts()?;
                    if req["loopbackIntercepts"].as_bool() == Some(true) {
                        view.enable_loopback_intercepts()?;
                    }
                    if req["resourceEvents"].as_bool() == Some(true) {
                        view.set_resource_events(true)?;
                    }
                    if req["interceptAll"].as_bool() == Some(true) {
                        view.set_intercept_all(true)?;
                    }
                    if req["httpAuthEnabled"].as_bool() == Some(true) {
                        view.set_http_auth_enabled(true)?;
                    }
                    if req["sslErrorEnabled"].as_bool() == Some(true) {
                        view.set_ssl_error_enabled(true)?;
                    }
                    if deferred {
                        view.install_deferred_view()?;
                    }
                    apply_create_settings(view)?;
                    if req.get("javascriptInterfaces").is_some() {
                        self.ensure_bridge_pump(view);
                    }
                    apply_create_interfaces(view)?;
                    if deferred {
                        view.finish_deferred_init()?;
                    }
                    Ok(())
                };
                let is_adoption_cancelled = |session: &Arc<Session>,
                                             view: &Arc<crate::view::View>,
                                             target: &str| {
                    session.is_target_cancelled(target)
                        || view.is_popup_cancelled(target)
                        || matches!(self.broker.target_exists(target), Some(false))
                };
                let classify = |session: &Arc<Session>,
                                view: &Arc<crate::view::View>,
                                target: &str,
                                e: Error| {
                    let cancelled = is_adoption_cancelled(session, view, target);
                    let exists = if e.is_target_loss() {
                        self.broker.target_exists(target)
                    } else {
                        None
                    };
                    classify_adoption_error(e, target, cancelled, exists)
                };
                if let Err(e) = setup(&view) {
                    let classified = match adopted_target.as_deref() {
                        Some(target) => classify(session, &view, target, e),
                        None => e,
                    };
                    let _ = self.broker.destroy_view(session, view_id);
                    return Err(classified);
                }
                let initial_url = if deferred {
                    view.take_deferred_url()
                } else if !url.is_empty() && url != "about:blank" {
                    Some(url.clone())
                } else {
                    None
                };
                let initial_ticket = initial_url
                    .as_ref()
                    .map(|_| view.reserve_navigation_ticket());
                self.ensure_bridge_pump(&view);
                self.spawn_pump(&view);
                if deferred {
                    if let Some(target) = adopted_target.as_deref() {
                        eprintln!("acos-webview: adoption release target={target}");
                        if let Ok(gate) = std::env::var("ACOS_WEBVIEW_TEST_RELEASE_GATE") {
                            let deadline = Instant::now() + Duration::from_secs(10);
                            while Instant::now() < deadline {
                                let held = std::fs::read_to_string(&gate)
                                    .map(|text| text.lines().any(|line| line.trim() == target))
                                    .unwrap_or(false);
                                if !held {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(5));
                            }
                        }
                    }
                    if let Err(e) = view.release_deferred_pause() {
                        let classified = match adopted_target.as_deref() {
                            Some(target) => classify(session, &view, target, e),
                            None => e,
                        };
                        let _ = self.broker.destroy_view(session, view_id);
                        return Err(classified);
                    }
                    if let Err(e) = session.apply_timers_policy(&view) {
                        let classified = match adopted_target.as_deref() {
                            Some(target) => classify(session, &view, target, e),
                            None => e,
                        };
                        let _ = self.broker.destroy_view(session, view_id);
                        return Err(classified);
                    }
                }
                if let Some(target) = adopted_target.as_deref() {
                    if is_adoption_cancelled(session, &view, target) {
                        let _ = self.broker.destroy_view(session, view_id);
                        return Err(cancelled_adoption(target));
                    }
                }
                if let Some(url) = initial_url {
                    let ticket = initial_ticket.expect("initial navigation ticket");
                    if adopted_target.is_some() {
                        view.allow_initial_override(&url);
                    }
                    if let Err(e) = self.spawn_initial_navigation(&view, url, ticket) {
                        let classified = match adopted_target.as_deref() {
                            Some(target) => classify(session, &view, target, e),
                            None => e,
                        };
                        let _ = self.broker.destroy_view(session, view_id);
                        return Err(classified);
                    }
                }
                if let Some(target) = adopted_target.as_deref() {
                    if is_adoption_cancelled(session, &view, target) {
                        let _ = self.broker.destroy_view(session, view_id);
                        return Err(cancelled_adoption(target));
                    }
                    self.nudge_render(&view, "load");
                }
                Ok(Outcome::Value(json!({
                    "view": view_id,
                    "width": vp.width,
                    "height": vp.height,
                    "density": vp.density,
                })))
            }
            "view.destroy" => {
                self.broker.destroy_view(session, view_id)?;
                Ok(Outcome::Value(json!({"view": view_id, "destroyed": true})))
            }
            _ => {
                let view = self.view(session, view_id)?;
                match op {
                    "view.closeWindow" => {
                        let target_id = req["targetId"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.closeWindow needs targetId")
                        })?;
                        if session
                            .popups
                            .lock()
                            .expect("popups")
                            .remove(target_id)
                            .is_none()
                        {
                            return Err(Error::proto(
                                code::NO_VIEW,
                                format!("no pending window target {target_id}"),
                            ));
                        }
                        view.cancel_popup(target_id);
                        self.broker.close_target(target_id)?;
                        Ok(Outcome::Value(json!({
                            "view": view_id,
                            "targetId": target_id,
                            "closed": true
                        })))
                    }
                    "view.setViewport" => {
                        let vp = Viewport::new(
                            req["width"].as_u64().unwrap_or(0) as u32,
                            req["height"].as_u64().unwrap_or(0) as u32,
                            req["density"].as_f64().unwrap_or(0.0),
                        )?;
                        view.set_viewport(vp)?;
                        Ok(Outcome::Value(json!({
                            "view": view_id, "width": vp.width, "height": vp.height, "density": vp.density
                        })))
                    }
                    "view.loadUrl" => {
                        let url = req["url"]
                            .as_str()
                            .ok_or_else(|| Error::proto(code::BAD_REQUEST, "loadUrl needs url"))?;
                        let headers = req["headers"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                            .collect();
                        let post = match req["postB64"].as_str() {
                            Some(body) => Some(crate::view::base64_decode(body).ok_or_else(
                                || Error::proto(code::BAD_REQUEST, "loadUrl: invalid postB64"),
                            )?),
                            None => None,
                        };
                        if url.starts_with("content://") && post.is_none() {
                            let answer = self.host_request(
                                "req.intercept",
                                json!({
                                    "view": view.id, "requestId": "content-main",
                                    "url": url, "method": "GET", "headers": {},
                                    "resourceType": "Document", "isAsset": false,
                                    "frameId": "", "isForMainFrame": true,
                                    "hasGesture": false, "isRedirect": false,
                                }),
                            )?;
                            if answer["action"].as_str() == Some("fulfill") {
                                let body = answer["bodyB64"].as_str().unwrap_or("");
                                let mime = answer["mime"].as_str().unwrap_or("text/html");
                                let r = view.load_data(body, mime, "base64", Some(url))?;
                                return Ok(Outcome::Value(r));
                            }
                            if answer["action"].as_str() == Some("fail") {
                                return Err(Error::proto(
                                    code::NAVIGATION_FAILED,
                                    answer["reason"].as_str().unwrap_or("content load failed"),
                                ));
                            }
                        }
                        let mut request = MainRequest::default();
                        request.headers = headers;
                        request.post = post;
                        request.replace_history = req["replaceHistory"].as_bool().unwrap_or(false);
                        let mut r = view.load_request(url, request)?;
                        r["view"] = json!(view_id);
                        Ok(Outcome::Value(r))
                    }
                    "view.loadData" => {
                        let data = req["data"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "loadData needs data")
                        })?;
                        let r = view.load_document(
                            data,
                            req["mime"].as_str().unwrap_or("text/html"),
                            req["encoding"].as_str().unwrap_or("utf8"),
                            req["baseUrl"].as_str(),
                        );
                        let r = r?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "url": r["url"], "loadMs": r["loadMs"]}),
                        ))
                    }
                    "view.reload" => {
                        view.reload()?;
                        Ok(Outcome::Value(json!({"view": view_id})))
                    }
                    "view.stop" => {
                        view.stop()?;
                        Ok(Outcome::Value(json!({"view": view_id})))
                    }
                    "view.clearCache" => {
                        let include_disk_files = req
                            .get("includeDiskFiles")
                            .and_then(Value::as_bool)
                            .ok_or_else(|| {
                                Error::proto(
                                    code::BAD_REQUEST,
                                    "view.clearCache needs includeDiskFiles as a boolean",
                                )
                            })?;
                        let r = self
                            .broker
                            .clear_cache(session, view_id, include_disk_files)?;
                        Ok(Outcome::Value(r))
                    }
                    "view.setUserAgent" => {
                        let ua = req["userAgent"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "setUserAgent needs userAgent")
                        })?;
                        view.set_user_agent(ua)?;
                        Ok(Outcome::Value(json!({"view": view_id, "userAgent": ua})))
                    }
                    "view.setVisibility" => {
                        let visible = req["visible"].as_bool().unwrap_or(true);
                        let window_visible = req["windowVisible"].as_bool().unwrap_or(true);
                        view.set_visibility(visible, window_visible)?;
                        Ok(Outcome::Value(json!({
                            "view": view_id,
                            "requestedVisible": visible,
                            "requestedWindowVisible": window_visible,
                            "engineApplied": false,
                            "engineVisibility": "unchanged"
                        })))
                    }
                    "view.setNetworkAvailable" => {
                        let available = req["available"].as_bool().unwrap_or(true);
                        view.set_network_available(available)?;
                        Ok(Outcome::Value(json!({
                            "view": view_id, "available": available
                        })))
                    }
                    "view.settings" => {
                        let settings = req.get("settings").ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.settings needs settings")
                        })?;
                        let (applied, rejected) = view.apply_settings(settings)?;
                        Ok(Outcome::Value(json!({
                            "view": view_id, "applied": applied, "rejected": rejected
                        })))
                    }
                    "view.limitation" => {
                        let method = req["method"].as_str().unwrap_or("").trim().to_string();
                        if method.is_empty() {
                            return Err(Error::proto(
                                code::BAD_REQUEST,
                                "view.limitation needs method",
                            ));
                        }
                        let message = req["message"].as_str().unwrap_or("").to_string();
                        let recorded = self.record_limitation(view_id, &method, &message);
                        Ok(Outcome::Value(json!({
                            "view": view_id,
                            "method": method,
                            "recorded": recorded,
                        })))
                    }
                    "view.scrollTo" => {
                        let x = req["x"].as_f64().unwrap_or(0.0);
                        let y = req["y"].as_f64().unwrap_or(0.0);
                        let metrics = view.scroll_to(x, y)?;
                        self.nudge_render(&view, "scroll");
                        let mut out = json!({"view": view_id, "x": x, "y": y});
                        if let (Some(dst), Some(src)) = (out.as_object_mut(), metrics.as_object()) {
                            for (k, v) in src {
                                dst.insert(k.clone(), v.clone());
                            }
                        }
                        Ok(Outcome::Value(out))
                    }
                    "view.evaluateJavascript" => {
                        let script = req["script"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "evaluateJavascript needs script")
                        })?;
                        let timeout = Duration::from_millis(
                            req["timeoutMs"]
                                .as_u64()
                                .unwrap_or(30_000)
                                .clamp(1, 300_000),
                        );
                        let mut r = view.evaluate(
                            script,
                            timeout,
                            req["userGesture"].as_bool().unwrap_or(false),
                        )?;
                        r["view"] = json!(view_id);
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(r))
                    }
                    "view.printToPdf" => {
                        let mut r = view.print_to_pdf(&req["options"])?;
                        r["view"] = json!(view_id);
                        Ok(Outcome::Value(r))
                    }
                    "view.addJavascriptInterface" => {
                        let name = req["name"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "addJavascriptInterface needs name")
                        })?;
                        let methods: Vec<String> = req["methods"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|m| m.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.ensure_bridge_pump(&view);
                        view.add_javascript_interface(name, &methods)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "name": name, "methods": methods}),
                        ))
                    }
                    "view.removeJavascriptInterface" => {
                        let name = req["name"].as_str().unwrap_or("");
                        view.remove_javascript_interface(name)?;
                        Ok(Outcome::Value(json!({"view": view_id, "name": name})))
                    }
                    "view.addWebMessageListener" => {
                        let name = req["name"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "addWebMessageListener needs name")
                        })?;
                        let rules: Vec<String> = req["allowedOriginRules"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|r| r.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.ensure_bridge_pump(&view);
                        view.add_message_listener(name, &rules)?;
                        Ok(Outcome::Value(json!({"view": view_id, "name": name})))
                    }
                    "view.removeWebMessageListener" => {
                        let name = req["name"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "removeWebMessageListener needs name")
                        })?;
                        view.remove_message_listener(name)?;
                        Ok(Outcome::Value(json!({"view": view_id, "name": name})))
                    }
                    "view.replyToListener" => {
                        let name = req["name"].as_str().unwrap_or("");
                        let context_id = req["contextId"].as_i64().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "replyToListener needs contextId")
                        })?;
                        let data = req["data"].as_str().unwrap_or("");
                        let delivered = view.reply_to_listener(name, context_id, data)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "delivered": delivered}),
                        ))
                    }
                    "view.addDocumentStartScript" => {
                        let script = req["script"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "addDocumentStartScript needs script")
                        })?;
                        let rules: Vec<String> = req["allowedOriginRules"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|r| r.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        self.ensure_bridge_pump(&view);
                        let identifier = view.add_start_script(script, &rules)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "identifier": identifier}),
                        ))
                    }
                    "view.removeDocumentStartScript" => {
                        let identifier = req["identifier"].as_u64().ok_or_else(|| {
                            Error::proto(
                                code::BAD_REQUEST,
                                "removeDocumentStartScript needs identifier",
                            )
                        })?;
                        view.remove_start_script(identifier)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "identifier": identifier}),
                        ))
                    }
                    "webmessage.createChannel" => {
                        let (first, second) = view.create_message_channel();
                        Ok(Outcome::Value(json!({
                            "view": view_id, "ports": [first, second]
                        })))
                    }
                    "webmessage.postToMainFrame" => {
                        self.ensure_bridge_pump(&view);
                        let data = req["data"].as_str().unwrap_or("");
                        let target_origin = req["targetOrigin"].as_str().unwrap_or("*");
                        let ports = req["ports"].as_array().cloned().unwrap_or_default();
                        let delivered = view.port_op(
                            "message",
                            &json!({"data": data, "targetOrigin": target_origin, "ports": ports}),
                        )?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "delivered": delivered}),
                        ))
                    }
                    "webmessage.portPost" => {
                        self.ensure_bridge_pump(&view);
                        let port = req["port"].as_str().unwrap_or("");
                        let data = req["data"].as_str().unwrap_or("");
                        let ports = req["ports"].as_array().cloned().unwrap_or_default();
                        let delivered = view.port_op(
                            "post",
                            &json!({"port": port, "data": data, "ports": ports}),
                        )?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "delivered": delivered}),
                        ))
                    }
                    "webmessage.portStart" => {
                        self.ensure_bridge_pump(&view);
                        let port = req["port"].as_str().unwrap_or("");
                        let started = view.port_op("start", &json!({"port": port}))?;
                        Ok(Outcome::Value(json!({"view": view_id, "started": started})))
                    }
                    "webmessage.portClose" => {
                        self.ensure_bridge_pump(&view);
                        let port = req["port"].as_str().unwrap_or("");
                        let closed = view.port_op("close", &json!({"port": port}))?;
                        Ok(Outcome::Value(json!({"view": view_id, "closed": closed})))
                    }
                    "view.history" => {
                        let action = req["action"].as_str().unwrap_or("back");
                        let mut r = match action {
                            "go" => view.history_go(req["delta"].as_i64().unwrap_or(0))?,
                            other => view.history(other)?,
                        };
                        r["view"] = json!(view_id);
                        Ok(Outcome::Value(r))
                    }
                    "render" => {
                        let format = req["format"].as_str().unwrap_or("png");
                        let timeout = Duration::from_millis(
                            req["timeoutMs"]
                                .as_u64()
                                .unwrap_or(10_000)
                                .clamp(1, 120_000),
                        );
                        let f = view.render(format, timeout)?;
                        let metrics = view.layout_metrics(false).unwrap_or_else(|_| json!({}));
                        let (dx, dy, dw, dh) = f.damage;
                        let mut meta = json!({
                            "view": view_id,
                            "seq": f.seq,
                            "width": f.width,
                            "height": f.height,
                            "density": f.density,
                            "format": if f.format == crate::wire::FMT_PNG { "png" } else { "rgba" },
                            "bytes": f.bytes.len(),
                            "damage": {"x": dx, "y": dy, "w": dw, "h": dh},
                            "hasDamage": f.has_damage,
                            "engineMs": (f.engine_ms * 10.0).round() / 10.0,
                        });
                        if let (Some(dst), Some(src)) = (meta.as_object_mut(), metrics.as_object())
                        {
                            for (k, v) in src {
                                dst.insert(k.clone(), v.clone());
                            }
                        }
                        let blob = Blob {
                            id: req["id"].as_str().unwrap_or("g?").to_string(),
                            format: f.format,
                            width: f.width,
                            height: f.height,
                            stride: f.stride,
                            seq: f.seq,
                            data: f.bytes.clone(),
                        };
                        Ok(Outcome::Frame(meta, blob))
                    }
                    "ax" => {
                        let mut r = view.ax(
                            req["maxNodes"].as_u64().map(|n| n as usize),
                            req["includeIgnored"].as_bool().unwrap_or(false),
                        )?;
                        r["view"] = json!(view_id);
                        Ok(Outcome::Value(r))
                    }
                    "input.tap" => {
                        let x = req["x"].as_f64().unwrap_or(0.0);
                        let y = req["y"].as_f64().unwrap_or(0.0);
                        let hold = Duration::from_millis(req["holdMs"].as_u64().unwrap_or(40));
                        let acks = view.tap(x, y, hold)?;
                        self.emit_focus_event(&view, false);
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(json!({
                            "view": view_id,
                            "delivered": true,
                            "acked": acks.all_acked(),
                            "events": acks.events,
                            "acks": acks.acked,
                            "frameMs": acks.frame_ms,
                            "ackMs": acks.ack_ms,
                        })))
                    }
                    "input.touch" => {
                        let action = req["action"].as_str().unwrap_or("down");
                        let acks = view.touch(action, req["points"].clone())?;
                        if action == "up" || action == "cancel" {
                            self.nudge_render(&view, "damage");
                        }
                        Ok(Outcome::Value(json!({
                            "view": view_id,
                            "delivered": true,
                            "acked": acks.all_acked(),
                            "events": acks.events,
                            "acks": acks.acked,
                            "frameMs": acks.frame_ms,
                            "ackMs": acks.ack_ms,
                        })))
                    }
                    "input.scroll" => {
                        view.scroll(
                            req["x"].as_f64().unwrap_or(0.0),
                            req["y"].as_f64().unwrap_or(0.0),
                            req["dx"].as_f64().unwrap_or(0.0),
                            req["dy"].as_f64().unwrap_or(0.0),
                        )?;
                        Ok(Outcome::Value(json!({"view": view_id, "delivered": true})))
                    }
                    "input.key" => {
                        let action = req["action"].as_str().unwrap_or("press");
                        let key = req["key"].as_str().unwrap_or("");
                        let code_name = req["code"].as_str().unwrap_or("");
                        let modifiers: Vec<String> = req["modifiers"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|m| m.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        view.key(action, key, code_name, &modifiers, req["text"].as_str())?;
                        if action != "down" {
                            self.emit_focus_event(&view, false);
                            self.nudge_render(&view, "damage");
                        }
                        Ok(Outcome::Value(json!({"view": view_id, "delivered": true})))
                    }
                    "input.text" => {
                        let text = req["text"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "input.text needs text")
                        })?;
                        view.insert_text(text)?;
                        self.emit_focus_event(&view, false);
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(json!({"view": view_id, "delivered": true})))
                    }
                    "input.setFocus" => {
                        let focused = req["focused"].as_bool().unwrap_or(true);
                        view.set_focus(focused)?;
                        if focused && req["initialFocus"].as_bool().unwrap_or(false) {
                            let _ = view.focus_initial_node();
                        }
                        self.emit_focus_event(&view, false);
                        Ok(Outcome::Value(json!({"view": view_id, "focused": focused})))
                    }
                    "view.metrics" => {
                        let mut r = view.content_metrics()?;
                        r["view"] = json!(view_id);
                        Ok(Outcome::Value(r))
                    }
                    "view.zoom" => {
                        let mut r = view.zoom(req["factor"].as_f64(), req["scale"].as_f64())?;
                        r["view"] = json!(view_id);
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(r))
                    }
                    "view.archive" => {
                        let mut r = view.archive()?;
                        r["view"] = json!(view_id);
                        Ok(Outcome::Value(r))
                    }
                    "view.certificate" => {
                        let mut r = view.certificate(req["origin"].as_str().unwrap_or(""))?;
                        r["view"] = json!(view_id);
                        Ok(Outcome::Value(r))
                    }
                    "view.clearStorage" => {
                        let origin = req["origin"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.clearStorage needs origin")
                        })?;
                        view.clear_storage(origin)?;
                        Ok(Outcome::Value(json!({"view": view_id, "origin": origin})))
                    }
                    "view.storageUsage" => {
                        let r = view.storage_usage(req["origin"].as_str().unwrap_or(""))?;
                        Ok(Outcome::Value(r))
                    }
                    "view.setResourceEvents" => {
                        let enabled = req["enabled"].as_bool().unwrap_or(false);
                        view.set_resource_events(enabled)?;
                        Ok(Outcome::Value(json!({"view": view_id, "enabled": enabled})))
                    }
                    "view.setIconDownloads" => {
                        let enabled = req["enabled"].as_bool().unwrap_or(false);
                        view.set_icon_downloads(enabled)?;
                        Ok(Outcome::Value(json!({"view": view_id, "enabled": enabled})))
                    }
                    "view.answerDialog" => {
                        let accept = req["accept"].as_bool().unwrap_or(false);
                        view.answer_dialog(accept, req["text"].as_str().unwrap_or(""))?;
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(json!({"view": view_id, "accept": accept})))
                    }
                    "view.answerFileChooser" => {
                        let request_id = req["requestId"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.answerFileChooser needs requestId")
                        })?;
                        let files = match req.get("files") {
                            None | Some(Value::Null) => Vec::new(),
                            Some(Value::Array(items)) => items.clone(),
                            Some(_) => {
                                return Err(Error::proto(
                                    code::BAD_REQUEST,
                                    "view.answerFileChooser files must be an array",
                                ));
                            }
                        };
                        let reply = view.answer_file_chooser(request_id, &files)?;
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(reply))
                    }
                    "view.answerGeolocation" => {
                        let id = req["requestId"].as_i64().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.answerGeolocation needs requestId")
                        })?;
                        let ok = req["ok"].as_bool().unwrap_or(false);
                        let keep = req["keep"].as_bool().unwrap_or(false);
                        let payload = if ok {
                            let lat = req["latitude"].as_f64().ok_or_else(|| {
                                Error::proto(code::BAD_REQUEST, "geolocation fix needs latitude")
                            })?;
                            let lng = req["longitude"].as_f64().ok_or_else(|| {
                                Error::proto(code::BAD_REQUEST, "geolocation fix needs longitude")
                            })?;
                            let accuracy = req["accuracy"].as_f64().unwrap_or(0.0);
                            let mut obj = json!({
                                "ok": true,
                                "latitude": lat,
                                "longitude": lng,
                                "accuracy": accuracy,
                            });
                            for field in ["altitude", "altitudeAccuracy", "heading", "speed", "timestamp"] {
                                if let Some(v) = req.get(field) {
                                    if !v.is_null() {
                                        obj[field] = v.clone();
                                    }
                                }
                            }
                            obj
                        } else {
                            json!({
                                "ok": false,
                                "code": req["code"].as_i64().unwrap_or(2),
                                "message": req["message"].as_str().unwrap_or("Position unavailable"),
                            })
                        };
                        let reply = view.answer_geolocation(id, &payload, keep)?;
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(reply))
                    }
                    "view.answerPermission" => {
                        let id = req["requestId"].as_i64().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.answerPermission needs requestId")
                        })?;
                        let granted = req["granted"].as_bool().unwrap_or(false);
                        let reply = view.answer_permission(
                            id,
                            granted,
                            req["errorName"].as_str(),
                            req["message"].as_str(),
                        )?;
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(reply))
                    }
                    "view.setFullscreenSupported" => {
                        let supported = req["supported"].as_bool().unwrap_or(false);
                        view.set_fullscreen_supported(supported)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "supported": supported}),
                        ))
                    }
                    "view.exitFullscreen" => {
                        let reply = view.exit_fullscreen()?;
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(reply))
                    }
                    "view.setHttpAuthEnabled" => {
                        let enabled = req["enabled"].as_bool().unwrap_or(false);
                        view.set_http_auth_enabled(enabled)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "enabled": enabled}),
                        ))
                    }
                    "view.answerHttpAuth" => {
                        let request_id = req["requestId"].as_str().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.answerHttpAuth needs requestId")
                        })?;
                        let action = req["action"].as_str().unwrap_or("cancel");
                        let reply = view.answer_http_auth(
                            request_id,
                            action,
                            req["username"].as_str(),
                            req["password"].as_str(),
                        )?;
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(reply))
                    }
                    "view.setSslErrorEnabled" => {
                        let enabled = req["enabled"].as_bool().unwrap_or(false);
                        view.set_ssl_error_enabled(enabled)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "enabled": enabled}),
                        ))
                    }
                    "view.clearSslPreferences" => {
                        view.clear_ssl_preferences();
                        Ok(Outcome::Value(json!({"view": view_id, "cleared": true})))
                    }
                    "view.answerSslError" => {
                        let event_id = req["eventId"].as_i64().ok_or_else(|| {
                            Error::proto(code::BAD_REQUEST, "view.answerSslError needs eventId")
                        })?;
                        let action = req["action"].as_str().unwrap_or("cancel");
                        let reply = view.answer_ssl_error(event_id, action)?;
                        self.nudge_render(&view, "damage");
                        Ok(Outcome::Value(reply))
                    }
                    "view.setInterceptAll" => {
                        let enabled = req["enabled"].as_bool().unwrap_or(false);
                        view.set_intercept_all(enabled)?;
                        Ok(Outcome::Value(
                            json!({"view": view_id, "interceptAll": enabled}),
                        ))
                    }
                    other => Err(Error::proto(
                        code::UNSUPPORTED,
                        format!("unknown op {other:?}"),
                    )),
                }
            }
        }
    }

    fn spawn_initial_navigation(
        self: &Arc<Self>,
        view: &Arc<crate::view::View>,
        url: String,
        ticket: u64,
    ) -> Result<()> {
        let conn = Arc::clone(self);
        let nav = Arc::clone(view);
        let spawned = std::thread::Builder::new()
            .name(format!("wv-nav-{}", view.id))
            .spawn(move || match nav.load_url_with_ticket(&url, ticket) {
                Ok(_) => {}
                Err(e) => {
                    conn.send_event(
                        "navigation.failed",
                        json!({
                            "view": nav.id,
                            "url": url,
                            "code": e.code(),
                            "message": e.to_string(),
                        }),
                    );
                }
            });
        if spawned.is_err() {
            return Err(Error::proto(
                crate::wire::code::INTERNAL,
                format!("failed to launch initial navigation for view {}", view.id),
            ));
        }
        Ok(())
    }

    fn view(&self, session: &Arc<Session>, id: i64) -> Result<Arc<crate::view::View>> {
        let view = session.view(id).ok_or_else(|| match session.miss(id) {
            crate::broker::ViewMiss::Unknown => {
                Error::proto(crate::wire::code::NO_VIEW, format!("no view {id}"))
            }
            crate::broker::ViewMiss::EngineRestarted { generation } => Error::proto(
                crate::wire::code::ENGINE_RESTARTED,
                format!(
                    "view {id} is gone: the engine restarted (generation {generation}) and every \
                     target died with it; re-create the view (the broker sent engine.restarted)"
                ),
            ),
        })?;
        if view.closed.load(Ordering::SeqCst) || view.browser.generation != self.broker.generation()
        {
            return Err(Error::proto(
                crate::wire::code::NO_VIEW,
                format!("view {id} belonged to a previous engine generation; re-create it"),
            ));
        }
        Ok(view)
    }

    // --- per-view event pump ----------------------------------------------

    fn spawn_pump(self: &Arc<Self>, view: &Arc<crate::view::View>) {
        let conn = Arc::clone(self);
        let view = Arc::clone(view);
        let handle = std::thread::Builder::new()
            .name(format!("wv-pump-{}", view.id))
            .spawn(move || conn.pump_loop(view));
        if let Ok(h) = handle {
            if let Ok(mut pumps) = self.pumps.lock() {
                pumps.push(h);
            }
        }
    }

    fn ensure_bridge_pump(self: &Arc<Self>, view: &Arc<crate::view::View>) {
        let Some(lane) = view.open_bridge_lane() else {
            return;
        };
        let conn = Arc::clone(self);
        let view = Arc::clone(view);
        let handle = std::thread::Builder::new()
            .name(format!("wv-bridge-{}", view.id))
            .spawn(move || conn.bridge_loop(view, lane));
        if let Ok(h) = handle {
            if let Ok(mut pumps) = self.pumps.lock() {
                pumps.push(h);
            }
        }
    }

    fn bridge_loop(
        self: &Arc<Self>,
        view: Arc<crate::view::View>,
        lane: Arc<crate::cdp::EventQueue>,
    ) {
        while !self.closed() && !view.closed.load(Ordering::SeqCst) {
            let item = match lane.pop_item(Duration::from_millis(200)) {
                Some(crate::cdp::QueueItem::Event(ev)) => ev,
                Some(_) => continue,
                None => continue,
            };
            let Some(event) = view.bridge_event(&item) else {
                continue;
            };
            match event {
                BridgeEvent::Call {
                    name,
                    method,
                    args,
                    call_id,
                } => {
                    let conn = Arc::clone(self);
                    let view = Arc::clone(&view);
                    std::thread::Builder::new()
                        .name("wv-jsi".into())
                        .spawn(move || {
                            let args = serde_json::to_string(&args).unwrap_or_else(|_| "[]".into());
                            let answer = conn.host_request(
                                "js.call",
                                json!({"view": view.id, "name": name, "method": method,
                                       "argsJson": args, "callId": call_id}),
                            );
                            match answer {
                                Ok(a) => view.answer_js_call(
                                    call_id,
                                    a["resultJson"].as_str(),
                                    a["error"].as_str(),
                                ),
                                Err(e) => view.answer_js_call(
                                    call_id,
                                    None,
                                    Some(&e.to_string()),
                                ),
                            }
                        })
                        .ok();
                }
                BridgeEvent::Dialog {
                    kind,
                    message,
                    default_prompt,
                    url,
                } => {
                    if let Some(call_id) = message.strip_prefix(CALL_PROMPT) {
                        let deadline = Instant::now() + HOST_REQUEST_TIMEOUT + Duration::from_secs(5);
                        let reply = loop {
                            if let Some(reply) = view.take_js_answer(call_id) {
                                break reply;
                            }
                            if Instant::now() >= deadline || self.closed() {
                                break json!({"error": "js.call TIMEOUT"}).to_string();
                            }
                            std::thread::sleep(Duration::from_millis(5));
                        };
                        let _ = view.close_dialog(true, &reply);
                    } else {
                        view.dialog_opened();
                        self.send_event(
                            "js.dialog",
                            json!({
                                "view": view.id, "kind": kind, "message": message,
                                "defaultPrompt": default_prompt, "url": url,
                            }),
                        );
                    }
                }
                BridgeEvent::ListenerMessage {
                    listener,
                    data,
                    context_id,
                    origin,
                    is_main_frame,
                } => {
                    self.send_event(
                        "webmessage.received",
                        json!({
                            "view": view.id, "listener": listener, "data": data,
                            "origin": origin, "isMainFrame": is_main_frame,
                            "contextId": context_id,
                        }),
                    );
                }
                BridgeEvent::PortMessage(payload) => {
                    self.send_event(
                        "webmessage.portMessage",
                        json!({
                            "view": view.id, "port": payload["port"], "type": payload["type"],
                            "data": payload["data"], "ports": payload["ports"],
                        }),
                    );
                }
                BridgeEvent::WebApi {
                    context_id,
                    origin,
                    payload,
                } => match payload["kind"].as_str().unwrap_or("") {
                    "geo.request" => {
                        if let Some(id) = payload["id"].as_i64() {
                            view.remember_webapi_context(format!("geo:{id}"), context_id);
                            self.send_event(
                                "geolocation.request",
                                json!({
                                    "view": view.id,
                                    "requestId": id,
                                    "watch": payload["watch"].as_bool().unwrap_or(false),
                                    "origin": origin,
                                    "href": payload["href"].as_str().unwrap_or(""),
                                    "secure": payload["secure"].as_bool().unwrap_or(false),
                                    "highAccuracy": payload["highAccuracy"].as_bool().unwrap_or(false),
                                    "maximumAge": payload["maximumAge"].as_i64().unwrap_or(0),
                                }),
                            );
                        }
                    }
                    "geo.cancel" => {
                        if let Some(id) = payload["id"].as_i64() {
                            view.forget_webapi_context(&format!("geo:{id}"));
                            self.send_event(
                                "geolocation.cancel",
                                json!({"view": view.id, "requestId": id}),
                            );
                        }
                    }
                    "perm.request" => {
                        if let Some(id) = payload["id"].as_i64() {
                            view.remember_webapi_context(format!("perm:{id}"), context_id);
                            self.send_event(
                                "permission.request",
                                json!({
                                    "view": view.id,
                                    "requestId": id,
                                    "origin": origin,
                                    "resources": payload["resources"],
                                }),
                            );
                        }
                    }
                    "title" => {
                        if payload["main"].as_bool() == Some(true) {
                            let title = payload["title"].as_str().unwrap_or("").to_string();
                            self.send_event(
                                "title.changed",
                                json!({"view": view.id, "title": title}),
                            );
                        }
                    }
                    "damage" => self.nudge_render(&view, "damage"),
                    "fullscreen.enter" => {
                        self.send_event("fullscreen.enter", json!({"view": view.id}));
                        self.nudge_render(&view, "damage");
                    }
                    "fullscreen.exit" => {
                        self.send_event("fullscreen.exit", json!({"view": view.id}));
                        self.nudge_render(&view, "damage");
                    }
                    _ => {}
                },
            }
        }
    }

    fn pump_loop(self: &Arc<Self>, view: Arc<crate::view::View>) {
        let mut last_render_event = Instant::now() - Duration::from_secs(1);
        while !self.closed() && !view.closed.load(Ordering::SeqCst) {
            for ev in view.pump_once(Duration::from_millis(200)) {
                if self.closed() {
                    return;
                }
                match ev {
                    crate::view::ViewEvent::NavigationRequested { url, is_redirect } => {
                        // shouldOverrideUrlLoading: the guest decides, and a
                        // "no" cancels the navigation before it commits.
                        let conn = Arc::clone(self);
                        let view = Arc::clone(&view);
                        let view_id = view.id;
                        let gesture = view.has_user_gesture();
                        std::thread::Builder::new()
                            .name(format!("wv-override-{view_id}"))
                            .spawn(move || {
                                let answer = conn.host_request(
                                    "nav.shouldOverride",
                                    json!({
                                        "view": view_id, "url": url, "isRedirect": is_redirect,
                                        "isMainFrame": true, "gesture": gesture,
                                    }),
                                );
                                match answer {
                                    Ok(a) if a["allow"].as_bool().unwrap_or(true) => {}
                                    Ok(_) => {
                                        let _ = view.cancel_overridden_navigation();
                                        conn.send_event(
                                            "navigation.failed",
                                            json!({"view": view_id, "url": url,
                                                   "code": crate::view::ERR_ABORTED,
                                                   "message": "cancelled by shouldOverrideUrlLoading"}),
                                        );
                                    }
                                    Err(_) => {
                                        // No provider answer: fail closed (cancel) but do
                                        // not claim a load that never happened.
                                        let _ = view.cancel_overridden_navigation();
                                    }
                                }
                            })
                            .ok();
                    }
                    crate::view::ViewEvent::NavigationCommitted { url } => {
                        let _ = view.settle_replaced_history();
                        self.send_event(
                            "navigation.committed",
                            json!({"view": view.id, "url": url, "isReload": view.is_reloading()}),
                        );
                    }
                    crate::view::ViewEvent::Resource { name, mut fields } => {
                        fields["view"] = json!(view.id);
                        self.send_event(name, fields);
                    }
                    crate::view::ViewEvent::Console { level, text, url, line } => {
                        self.send_event(
                            "console.message",
                            json!({"view": view.id, "level": level, "text": text,
                                   "url": url, "line": line}),
                        );
                    }
                    crate::view::ViewEvent::Closed => {
                        if !view.closed.load(Ordering::SeqCst) {
                            self.send_event("window.closed", json!({"view": view.id}));
                        }
                    }
                    crate::view::ViewEvent::NavigationFinished {
                        url,
                        title,
                        can_go_back,
                        can_go_forward,
                    } => {
                        let replaced = view.settle_replaced_history();
                        let mut finished = json!({
                            "view": view.id, "url": url, "title": title,
                            "canGoBack": can_go_back && !replaced,
                            "canGoForward": can_go_forward && !replaced,
                        });
                        merge(&mut finished, view.layout_metrics(true).unwrap_or_default());
                        self.send_event("navigation.finished", finished);
                        // A page can autofocus a field while it loads; report it.
                        self.emit_focus_event(&view, true);
                        // The first paint of a loaded page is a new frame.
                        self.nudge_render(&view, "load");
                        if !url.is_empty() && url != "about:blank" {
                            let conn = Arc::clone(self);
                            let icon_view = Arc::clone(&view);
                            let page_url = url.clone();
                            std::thread::Builder::new()
                                .name(format!("wv-icon-{}", view.id))
                                .spawn(move || {
                                    if let Ok(info) = icon_view.collect_icons(&page_url) {
                                        if let Some(touch) = info["touchIcons"].as_array() {
                                            for item in touch {
                                                if let Some(u) = item["url"].as_str() {
                                                    if !u.is_empty() {
                                                        conn.send_event(
                                                            "page.touchIcon",
                                                            json!({
                                                                "view": icon_view.id,
                                                                "url": u,
                                                                "precomposed": item["precomposed"].as_bool().unwrap_or(false),
                                                            }),
                                                        );
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(b64) = info["iconB64"].as_str() {
                                            if !b64.is_empty() {
                                                conn.send_event(
                                                    "page.icon",
                                                    json!({
                                                        "view": icon_view.id,
                                                        "pageUrl": info["pageUrl"].as_str().unwrap_or(&page_url),
                                                        "url": info["iconUrl"].as_str().unwrap_or(""),
                                                        "dataB64": b64,
                                                    }),
                                                );
                                            }
                                        }
                                    }
                                })
                                .ok();
                        }
                    }
                    crate::view::ViewEvent::NavigationFailed { url, code, message } => {
                        self.send_event(
                            "navigation.failed",
                            json!({"view": view.id, "url": url, "code": code, "message": message}),
                        );
                    }
                    crate::view::ViewEvent::RouteChanged { url, title } => {
                        self.send_event(
                            "navigation.routeChanged",
                            json!({"view": view.id, "url": url, "title": title}),
                        );
                        // The new route can autofocus a field and paints anew.
                        self.emit_focus_event(&view, true);
                        self.nudge_render(&view, "load");
                    }
                    crate::view::ViewEvent::RenderInvalidated { reason } => {
                        // Coalesce: a scrolling page must not flood the socket.
                        if last_render_event.elapsed() >= Duration::from_millis(50) {
                            last_render_event = Instant::now();
                            self.send_event(
                                "render.invalidated",
                                json!({"view": view.id, "reason": reason}),
                            );
                        }
                    }
                    crate::view::ViewEvent::CookieLeaked { url } => {
                        eprintln!(
                            "acos-webview: WARNING: {}",
                            json!({
                                "warning": "cookie_leaked_in_websocket_handshake",
                                "view": view.id, "url": url
                            })
                        );
                        self.send_event(
                            "view.cookieLeaked",
                            json!({"view": view.id, "url": url}),
                        );
                    }
                    crate::view::ViewEvent::NewWindow {
                        target_id,
                        mut url,
                        is_dialog,
                        is_user_gesture,
                    } => {
                        if !view.is_popup_cancelled(&target_id) {
                            let session = self.session.lock().expect("session").clone();
                            if let Some(session) = session {
                                if let Some(known) =
                                    self.broker.popup_document_url(&session, &target_id)
                                {
                                    url = known;
                                }
                            }
                            self.send_event(
                                "newWindow",
                                json!({
                                    "view": view.id,
                                    "targetId": target_id,
                                    "url": url,
                                    "isDialog": is_dialog,
                                    "isUserGesture": is_user_gesture
                                }),
                            );
                        }
                    }
                    crate::view::ViewEvent::PopupEvicted { target_id } => {
                        let session = self.session.lock().expect("session").clone();
                        if let Some(session) = session {
                            self.broker.evict_popup(&session, &view, &target_id);
                        }
                    }
                    crate::view::ViewEvent::DownloadBegin {
                        url,
                        suggested_filename,
                    } => {
                        let disposition = if suggested_filename.is_empty() {
                            String::new()
                        } else {
                            format!("attachment; filename=\"{}\"", suggested_filename.replace('"', "\\\""))
                        };
                        self.send_event(
                            "download.start",
                            json!({
                                "view": view.id,
                                "url": url,
                                "userAgent": view.user_agent_string(),
                                "contentDisposition": disposition,
                                "mimeType": mime_from_filename(&suggested_filename),
                                "contentLength": -1
                            }),
                        );
                    }
                    crate::view::ViewEvent::FileChooser {
                        request_id,
                        mode,
                        accept,
                        capture,
                        title,
                        filename_hint,
                    } => {
                        self.send_event(
                            "fileChooser.open",
                            json!({
                                "view": view.id,
                                "requestId": request_id,
                                "mode": mode,
                                "accept": accept,
                                "capture": capture,
                                "title": title,
                                "filenameHint": filename_hint,
                            }),
                        );
                    }
                    crate::view::ViewEvent::AuthRequired {
                        request_id,
                        host,
                        realm,
                        scheme,
                        is_proxy,
                        first_attempt,
                    } => {
                        self.send_event(
                            "http.authRequired",
                            json!({
                                "view": view.id,
                                "requestId": request_id,
                                "host": host,
                                "realm": realm,
                                "scheme": scheme,
                                "isProxy": is_proxy,
                                "firstAttempt": first_attempt,
                            }),
                        );
                    }
                    crate::view::ViewEvent::SslError {
                        event_id,
                        error_type,
                        url,
                    } => {
                        let conn = Arc::clone(self);
                        let view_id = view.id;
                        std::thread::Builder::new()
                            .name(format!("wv-ssl-{view_id}"))
                            .spawn(move || {
                                let cert_b64 = crate::view::page::fetch_peer_certificate_der(&url)
                                    .map(|der| crate::view::base64_encode(&der));
                                conn.send_event(
                                    "ssl.error",
                                    json!({
                                        "view": view_id,
                                        "eventId": event_id,
                                        "errorType": error_type,
                                        "url": url,
                                        "certB64": cert_b64,
                                    }),
                                );
                            })
                            .ok();
                    }
                    crate::view::ViewEvent::RequestPaused {
                        request_id,
                        url,
                        method,
                        resource_type,
                        frame_id,
                        mut headers,
                        post_data,
                        is_asset,
                        is_redirect,
                        service_worker,
                    } => {
                        if service_worker {
                            if self.intercepts.fetch_add(1, Ordering::SeqCst) >= MAX_INTERCEPTS {
                                self.intercepts.fetch_sub(1, Ordering::SeqCst);
                                let _ =
                                    view.fail_request(&request_id, "ERR_INSUFFICIENT_RESOURCES");
                                continue;
                            }
                            let conn = Arc::clone(self);
                            let view = Arc::clone(&view);
                            std::thread::Builder::new()
                                .name("wv-sw-intercept".into())
                                .spawn(move || {
                                    conn.handle_service_worker_intercept(
                                        &view,
                                        request_id,
                                        url,
                                        method,
                                        resource_type,
                                        frame_id,
                                        headers,
                                        is_asset,
                                        is_redirect,
                                    );
                                    conn.intercepts.fetch_sub(1, Ordering::SeqCst);
                                })
                                .ok();
                            continue;
                        }
                        let mut main_request = None;
                        let mut method = method;
                        let mut post_data = post_data;
                        match view.answer_main_request(&url, &method, &resource_type, &frame_id) {
                            Some(MainAnswer::Document { mime, body }) => {
                                let _ = view.fulfill(
                                    &request_id, &body, 200, None, Some(&mime), json!({}),
                                );
                                continue;
                            }
                            Some(MainAnswer::Continue(request))
                                if !view.intercepts_all()
                                    && !view.blocks_network_loads()
                                    && !(view.intercepts_loopback()
                                        && is_local_loopback_url(&url)) =>
                            {
                                let _ = view.continue_main_request(&request_id, &headers, &request);
                                continue;
                            }
                            Some(MainAnswer::Continue(request)) => {
                                if let Some(obj) = headers.as_object_mut() {
                                    for (name, value) in &request.headers {
                                        obj.retain(|key, _| !key.eq_ignore_ascii_case(name));
                                        obj.insert(name.clone(), json!(value));
                                    }
                                }
                                if let Some(body) = &request.post {
                                    post_data = Some(String::from_utf8_lossy(body).into_owned());
                                    method = "POST".to_string();
                                }
                                main_request = Some(request);
                            }
                            None => {}
                        }
                        if view.mixed_content_blocked(&url, &resource_type, &frame_id) {
                            let _ = view.fail_request(&request_id, "ERR_BLOCKED_BY_CLIENT");
                            continue;
                        }
                        if !view.intercepts_all() && view.network_load_blocked(&url) {
                            let _ = view.fail_request(&request_id, "ERR_BLOCKED_BY_CLIENT");
                            continue;
                        }
                        let guest_scheme = url.starts_with("file://")
                            || url.starts_with("content://");
                        if guest_scheme
                            && view.file_request_denied(&url, &resource_type, &frame_id)
                        {
                            let _ = view.fail_request(&request_id, "ERR_ACCESS_DENIED");
                            continue;
                        }
                        let is_main_frame = view.is_main_frame_request(
                            &resource_type, &frame_id,
                        );
                        let initial_override = resource_type == "Document"
                            && is_main_frame
                            && view.take_initial_override(&url);
                        let override_candidate = resource_type == "Document"
                            && is_main_frame
                            && main_request.is_none()
                            && method != "POST"
                            && !view.is_reloading()
                            && (initial_override || !view.explicit_navigation_matches(&url));
                        let guest_intercept = guest_scheme
                            || view.intercepts_all()
                            || (view.intercepts_loopback() && is_local_loopback_url(&url));
                        if !guest_intercept && !override_candidate {
                            let _ = view.continue_request(&request_id, &headers);
                            continue;
                        }
                        if self.intercepts.fetch_add(1, Ordering::SeqCst) >= MAX_INTERCEPTS {
                            self.intercepts.fetch_sub(1, Ordering::SeqCst);
                            let _ = view.fail_request(&request_id, "ERR_INSUFFICIENT_RESOURCES");
                            continue;
                        }
                        let conn = Arc::clone(self);
                        let view = Arc::clone(&view);
                        std::thread::Builder::new()
                            .name("wv-intercept".into())
                            .spawn(move || {
                                conn.handle_intercept(
                                    &view,
                                    request_id,
                                    url,
                                    method,
                                    resource_type,
                                    frame_id,
                                    headers,
                                    post_data,
                                    is_asset,
                                    guest_scheme,
                                    is_redirect,
                                    main_request,
                                    override_candidate,
                                );
                                conn.intercepts.fetch_sub(1, Ordering::SeqCst);
                            })
                            .ok();
                    }
                }
            }
        }
    }

    /// Ask the guest for a new frame after an action that changed the page.
    /// `render.invalidated` is coalesced by the guest (`WIRE.md` §5.1), so this
    /// is a hint, never a per-pixel frame push.
    fn nudge_render(&self, view: &Arc<crate::view::View>, reason: &str) {
        self.send_event(
            "render.invalidated",
            json!({"view": view.id, "reason": reason}),
        );
    }

    /// v1.1: report the page's focused editable field to the guest. Sent after
    /// every action that can move focus (tap, IME text, `input.setFocus`), so
    /// `onCheckIsTextEditor` answers from engine truth instead of guessing.
    fn emit_focus_event(&self, view: &Arc<crate::view::View>, pumped: bool) {
        if let Ok(report) = view.focus_report(pumped) {
            let mut fields = json!({"view": view.id});
            if let (Some(dst), Some(src)) = (fields.as_object_mut(), report.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            self.send_event("view.focusChanged", fields);
        }
    }

    fn handle_cookie_op(
        &self,
        op: &str,
        req: &Value,
        session: &Arc<Session>,
    ) -> Result<Outcome> {
        use crate::wire::code;
        let browser = self.broker.browser()?;
        if browser.generation != session.generation {
            return Err(Error::proto(
                code::NO_VIEW,
                format!(
                    "cookie op {op} belongs to an engine generation that restarted; re-create the view"
                ),
            ));
        }
        if op == "cookie.setAccept" {
            let accept = req["accept"].as_bool().ok_or_else(|| {
                Error::proto(code::BAD_REQUEST, "cookie.setAccept needs accept")
            })?;
            self.broker.set_accept_cookies(&browser, session, accept)?;
            return Ok(Outcome::Value(json!({"accept": accept})));
        }
        let suffix = self.data_dir_suffix.lock().expect("data dir suffix").clone();
        let ctx = session.cookie_context_for(&browser, suffix.as_deref())?;
        match op {
            "cookie.get" => {
                let url = req["url"].as_str().ok_or_else(|| {
                    Error::proto(code::BAD_REQUEST, "cookie.get needs url")
                })?;
                let Some((_scheme, host, req_path)) = parse_cookie_url(url) else {
                    return Ok(Outcome::Value(json!({"value": Value::Null})));
                };
                let res = browser.cdp.call(
                    "Storage.getCookies",
                    json!({"browserContextId": ctx}),
                    None,
                    browser.call_timeout,
                )?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let mut parts = Vec::new();
                for cookie in res["cookies"].as_array().cloned().unwrap_or_default() {
                    if cookie_is_expired(&cookie, now) {
                        continue;
                    }
                    let domain = cookie["domain"].as_str().unwrap_or("");
                    if !cookie_domain_matches(&host, domain) {
                        continue;
                    }
                    let cpath = cookie["path"].as_str().unwrap_or("/");
                    if !cookie_path_matches(&req_path, cpath) {
                        continue;
                    }
                    if let (Some(name), Some(value)) =
                        (cookie["name"].as_str(), cookie["value"].as_str())
                    {
                        parts.push(format!("{name}={value}"));
                    }
                }
                let value = if parts.is_empty() {
                    Value::Null
                } else {
                    Value::String(parts.join("; "))
                };
                Ok(Outcome::Value(json!({"value": value})))
            }
            "cookie.set" => {
                let url = req["url"].as_str().ok_or_else(|| {
                    Error::proto(code::BAD_REQUEST, "cookie.set needs url")
                })?;
                let value = req["value"].as_str().ok_or_else(|| {
                    Error::proto(code::BAD_REQUEST, "cookie.set needs value")
                })?;
                let cookie = parse_set_cookie(url, value)?;
                browser.cdp.call(
                    "Storage.setCookies",
                    json!({"cookies": [cookie], "browserContextId": ctx}),
                    None,
                    browser.call_timeout,
                )?;
                Ok(Outcome::Value(json!({"ok": true})))
            }
            "cookie.removeAll" => {
                let res = browser.cdp.call(
                    "Storage.getCookies",
                    json!({"browserContextId": ctx}),
                    None,
                    browser.call_timeout,
                )?;
                let removed = res["cookies"]
                    .as_array()
                    .map(|cookies| cookies.len())
                    .unwrap_or(0);
                browser.cdp.call(
                    "Storage.clearCookies",
                    json!({"browserContextId": ctx}),
                    None,
                    browser.call_timeout,
                )?;
                Ok(Outcome::Value(json!({"ok": true, "removed": removed})))
            }
            "cookie.removeSession" | "cookie.removeExpired" => {
                let res = browser.cdp.call(
                    "Storage.getCookies",
                    json!({"browserContextId": ctx}),
                    None,
                    browser.call_timeout,
                )?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let cookies = res["cookies"].as_array().cloned().unwrap_or_default();
                let remove_session = op == "cookie.removeSession";
                let mut removed = 0usize;
                for cookie in cookies {
                    let session_cookie = cookie["session"].as_bool().unwrap_or(false)
                        || !cookie["expires"].as_f64().map(|e| e >= 0.0).unwrap_or(false);
                    let expired = cookie_is_expired(&cookie, now);
                    let matches = if remove_session { session_cookie } else { expired };
                    if !matches {
                        continue;
                    }
                    self.delete_cookie(&browser, session, &ctx, &cookie)?;
                    removed += 1;
                }
                Ok(Outcome::Value(json!({"ok": true, "removed": removed})))
            }
            "cookie.has" => {
                let res = browser.cdp.call(
                    "Storage.getCookies",
                    json!({"browserContextId": ctx}),
                    None,
                    browser.call_timeout,
                )?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let count = res["cookies"]
                    .as_array()
                    .map(|cookies| {
                        cookies
                            .iter()
                            .filter(|cookie| !cookie_is_expired(cookie, now))
                            .count()
                    })
                    .unwrap_or(0);
                Ok(Outcome::Value(json!({"has": count > 0})))
            }
            "cookie.flush" => Ok(Outcome::Value(json!({
                "persisted": false,
                "ephemeral": true
            }))),
            _ => Err(Error::proto(
                code::BAD_REQUEST,
                format!("unknown cookie op {op}"),
            )),
        }
    }

    fn delete_cookie(
        &self,
        browser: &Arc<crate::broker::Browser>,
        session: &Arc<Session>,
        ctx: &str,
        cookie: &Value,
    ) -> Result<()> {
        let existing_session = session
            .views
            .lock()
            .expect("views")
            .values()
            .find(|v| v.context_id == ctx)
            .map(|v| v.cdp_session.clone());
        let (cdp_session, temp_target) = match existing_session {
            Some(s) => (s, None),
            None => {
                let target = browser.cdp.call(
                    "Target.createTarget",
                    json!({"url": "about:blank", "browserContextId": ctx}),
                    None,
                    browser.call_timeout,
                )?;
                let target_id = target["targetId"]
                    .as_str()
                    .ok_or_else(|| {
                        Error::proto(crate::wire::code::INTERNAL, "deleteCookie: no targetId")
                    })?
                    .to_string();
                let attached = browser.cdp.call(
                    "Target.attachToTarget",
                    json!({"targetId": target_id, "flatten": true}),
                    None,
                    browser.call_timeout,
                )?;
                let sid = attached["sessionId"]
                    .as_str()
                    .ok_or_else(|| {
                        Error::proto(crate::wire::code::INTERNAL, "deleteCookie: no sessionId")
                    })?
                    .to_string();
                (sid, Some(target_id))
            }
        };
        let result = browser.cdp.call(
            "Network.deleteCookies",
            json!({
                "name": cookie["name"],
                "domain": cookie["domain"],
                "path": cookie["path"]
            }),
            Some(&cdp_session),
            browser.call_timeout,
        );
        if let Some(target_id) = temp_target {
            let _ = browser.cdp.call(
                "Target.closeTarget",
                json!({"targetId": target_id}),
                None,
                Duration::from_secs(5),
            );
        }
        result?;
        Ok(())
    }

    /// A request paused by `Fetch`: the guest serves `file:///android_asset` and
    /// `content://` (and `*` when interception is opted in), or lets it through.
    fn handle_intercept(
        &self,
        view: &Arc<crate::view::View>,
        request_id: String,
        url: String,
        method: String,
        resource_type: String,
        frame_id: String,
        headers: Value,
        post_data: Option<String>,
        is_asset: bool,
        guest_scheme: bool,
        is_redirect: bool,
        main_request: Option<MainRequest>,
        override_candidate: bool,
    ) {
        let is_main_frame = view.is_main_frame_request(&resource_type, &frame_id);
        let has_gesture = view.has_user_gesture();
        if override_candidate {
            let answer = self.host_request(
                "nav.shouldOverride",
                json!({
                    "view": view.id, "url": url, "isRedirect": is_redirect,
                    "isMainFrame": true, "gesture": has_gesture,
                }),
            );
            let (allow, answered) = match answer {
                Ok(v) => (v["allow"].as_bool().unwrap_or(true), true),
                Err(_) => (false, false),
            };
            if !allow {
                let _ = view.fail_request(&request_id, "ERR_ABORTED");
                if answered {
                    self.send_event(
                        "navigation.failed",
                        json!({"view": view.id, "url": url,
                               "code": crate::view::ERR_ABORTED,
                               "message": "cancelled by shouldOverrideUrlLoading"}),
                    );
                }
                return;
            }
            let guest_intercept = guest_scheme
                || view.intercepts_all()
                || (view.intercepts_loopback() && is_local_loopback_url(&url));
            if !guest_intercept {
                let _ = view.continue_request(&request_id, &headers);
                return;
            }
        }
        let mut params = json!({
            "view": view.id, "requestId": request_id, "url": url, "method": method,
            "headers": &headers, "resourceType": resource_type, "isAsset": is_asset,
            "frameId": frame_id, "isForMainFrame": is_main_frame,
            "hasGesture": has_gesture, "isRedirect": is_redirect,
        });
        if is_local_loopback_url(&url) {
            params["postData"] = json!(post_data.as_deref().unwrap_or(""));
        }
        let answer = self.host_request("req.intercept", params);
        let result = match answer {
            Ok(v) => v,
            Err(e) => {
                // No provider answer: fail the request loudly on the page.
                let _ = view.fail_request(&request_id, "ERR_TIMED_OUT");
                self.send_event(
                    "navigation.failed",
                    json!({"view": view.id, "url": url, "code": "INTERCEPT_FAILED",
                           "message": truncate(&e.to_string(), 500)}),
                );
                return;
            }
        };
        match result["action"].as_str().unwrap_or("continue") {
            "fulfill" => {
                if url.starts_with("file://")
                    && view.file_response_denied(
                        &url,
                        &resource_type,
                        &frame_id,
                        &result["headers"],
                    )
                {
                    let _ = view.fail_request(&request_id, "ERR_ACCESS_DENIED");
                    return;
                }
                let body = result["bodyB64"].as_str().unwrap_or("");
                let Some(bytes) = crate::view::base64_decode(body) else {
                    let _ = view.fail_request(&request_id, "ERR_INVALID_RESPONSE");
                    return;
                };
                let status = result["status"].as_u64().unwrap_or(200) as u16;
                let mime = result["mime"].as_str().filter(|m| !m.is_empty());
                let encoding = result["encoding"].as_str().filter(|e| !e.is_empty());
                let content_type = mime.map(|mime| match encoding {
                    Some(encoding) if !mime.to_ascii_lowercase().contains("charset=") => {
                        format!("{mime}; charset={encoding}")
                    }
                    _ => mime.to_string(),
                });
                let mut headers = result["headers"].clone();
                if view.blocks_third_party_cookies_for(&frame_id, &url, is_main_frame) {
                    if let Some(obj) = headers.as_object_mut() {
                        obj.retain(|k, _| !k.eq_ignore_ascii_case("set-cookie"));
                    }
                }
                let from_file = view.allow_file_access_from_file_urls() == Some(true);
                let universal = view.allow_universal_access_from_file_urls() == Some(true);
                let allowed_origin = if url.starts_with("file://") || url.starts_with("content://") {
                    from_file || universal
                } else {
                    true
                };
                if !allowed_origin {
                    if let Some(obj) = headers.as_object_mut() {
                        obj.retain(|k, v| {
                            !(k.eq_ignore_ascii_case("access-control-allow-origin")
                                && v.as_str() == Some("*"))
                        });
                    }
                } else if url.starts_with("file://") || url.starts_with("content://") {
                    let has_origin = headers.as_object().is_some_and(|obj| {
                        obj.iter().any(|(k, _)| {
                            k.eq_ignore_ascii_case("access-control-allow-origin")
                        })
                    });
                    if !has_origin {
                        if let Some(obj) = headers.as_object_mut() {
                            obj.insert(
                                "access-control-allow-origin".to_string(),
                                json!("*"),
                            );
                        }
                    }
                }
                let reason = result["reason"].as_str().filter(|r| !r.is_empty());
                let headers = headers;
                if is_main_frame
                    && url.starts_with("https://")
                    && view.always_allows_mixed_content()
                    && content_type
                        .as_deref()
                        .is_some_and(|mime| mime.to_ascii_lowercase().starts_with("text/html"))
                    && crate::view::page::names_http_resource(&bytes)
                {
                    let document = Arc::clone(view);
                    let data_b64 = crate::view::base64_encode(&bytes);
                    let mime = content_type
                        .clone()
                        .unwrap_or_else(|| "text/html".to_string());
                    let base = url.clone();
                    let _ = std::thread::Builder::new()
                        .name(format!("wv-mixed-{}", view.id))
                        .spawn(move || {
                            let _ = document.load_data(&data_b64, &mime, "base64", Some(&base));
                        });
                    return;
                }
                let _ = view.fulfill(
                    &request_id,
                    &bytes,
                    status,
                    reason,
                    content_type.as_deref(),
                    headers,
                );
            }
            "fail" => {
                let reason = result["reason"].as_str().unwrap_or("ERR_FAILED");
                if reason.starts_with("ERR_SSL_")
                    || reason.starts_with("net::ERR_SSL_")
                    || reason.starts_with("ERR_CERT_")
                {
                    let _ = view.fail_request(&request_id, "ERR_ABORTED");
                    self.send_event(
                        "navigation.failed",
                        json!({
                            "view": view.id,
                            "url": url,
                            "code": "NAVIGATION_FAILED",
                            "message": reason,
                        }),
                    );
                } else {
                    let _ = view.fail_request(&request_id, reason);
                }
            }
            _ => {
                if guest_scheme {
                    let _ = view.fail_request(&request_id, "ERR_ACCESS_DENIED");
                } else if view.network_load_blocked(&url) {
                    let _ = view.fail_request(&request_id, "ERR_BLOCKED_BY_CLIENT");
                } else if let Some(request) = &main_request {
                    let _ = view.continue_main_request(&request_id, &headers, request);
                } else {
                    let _ = view.continue_request(&request_id, &headers);
                }
            }
        }
    }
}

/// Ask the app's `ServiceWorkerClient` about a request of a service worker and
/// answer the paused engine request with its response.
impl Conn {
    fn handle_service_worker_intercept(
        &self,
        view: &Arc<crate::view::View>,
        request_id: String,
        url: String,
        method: String,
        resource_type: String,
        frame_id: String,
        headers: Value,
        is_asset: bool,
        is_redirect: bool,
    ) {
        let params = json!({
            "view": view.id, "requestId": request_id, "url": url, "method": method,
            "headers": &headers, "resourceType": resource_type, "isAsset": is_asset,
            "frameId": frame_id, "isForMainFrame": false,
            "hasGesture": false, "isRedirect": is_redirect,
            "serviceWorker": true,
        });
        let result = match self.host_request("req.intercept", params) {
            Ok(v) => v,
            Err(_) => {
                let _ = view.fail_request(&request_id, "ERR_FAILED");
                return;
            }
        };
        match result["action"].as_str().unwrap_or("continue") {
            "fulfill" => {
                let Some(bytes) =
                    crate::view::base64_decode(result["bodyB64"].as_str().unwrap_or(""))
                else {
                    let _ = view.fail_request(&request_id, "ERR_INVALID_RESPONSE");
                    return;
                };
                let status = result["status"].as_u64().unwrap_or(200) as u16;
                let mime = result["mime"].as_str().filter(|m| !m.is_empty());
                let encoding = result["encoding"].as_str().filter(|e| !e.is_empty());
                let content_type = mime.map(|mime| match encoding {
                    Some(encoding) if !mime.to_ascii_lowercase().contains("charset=") => {
                        format!("{mime}; charset={encoding}")
                    }
                    _ => mime.to_string(),
                });
                let reason = result["reason"].as_str().filter(|r| !r.is_empty());
                let _ = view.fulfill(
                    &request_id,
                    &bytes,
                    status,
                    reason,
                    content_type.as_deref(),
                    result["headers"].clone(),
                );
            }
            "fail" => {
                let reason = result["reason"].as_str().unwrap_or("ERR_FAILED");
                let _ = view.fail_request(&request_id, reason);
            }
            _ => {
                let _ = view.continue_request(&request_id, &headers);
            }
        }
    }
}

fn is_local_loopback_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

/// Add the fields of `more` to a JSON object.
fn merge(into: &mut Value, more: Value) {
    if let (Some(into), Value::Object(more)) = (into.as_object_mut(), more) {
        into.extend(more);
    }
}

fn cancelled_adoption(target: &str) -> Error {
    Error::proto(
        crate::wire::code::NO_VIEW,
        format!("window target {target} was closed during adoption"),
    )
}

fn classify_adoption_error(
    e: Error,
    target: &str,
    cancelled: bool,
    exists: Option<bool>,
) -> Error {
    if e.code() == crate::wire::code::BAD_REQUEST
        || e.code() == crate::wire::code::UNSUPPORTED
    {
        return e;
    }
    let lost = if e.is_target_loss() {
        match exists {
            Some(false) => true,
            Some(true) => false,
            None => cancelled,
        }
    } else {
        false
    };
    if cancelled || lost {
        cancelled_adoption(target)
    } else {
        e
    }
}

fn cookie_is_expired(cookie: &Value, now: f64) -> bool {
    cookie["expires"]
        .as_f64()
        .map(|expires| expires >= 0.0 && expires < now)
        .unwrap_or(false)
}

fn parse_cookie_url(url: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    let host = if host.starts_with('[') {
        match host.find(']') {
            Some(end) => host[..=end].to_ascii_lowercase(),
            None => host.to_ascii_lowercase(),
        }
    } else {
        host.split(':').next().unwrap_or(host).to_ascii_lowercase()
    };
    let path = path.split(['?', '#']).next().unwrap_or("/").to_string();
    if host.is_empty() {
        return None;
    }
    Some((scheme, host, path))
}

fn cookie_domain_matches(host: &str, domain: &str) -> bool {
    let host_norm = host.trim_start_matches('[').trim_end_matches(']');
    let d = domain
        .trim_start_matches('.')
        .trim_start_matches('[')
        .trim_end_matches(']');
    if d.is_empty() {
        return false;
    }
    if host_norm == d {
        return true;
    }
    domain.starts_with('.') && host_norm.ends_with(&format!(".{d}"))
}

fn cookie_path_matches(req_path: &str, cookie_path: &str) -> bool {
    if req_path == cookie_path {
        return true;
    }
    if !req_path.starts_with(cookie_path) {
        return false;
    }
    cookie_path.ends_with('/')
        || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/')
}

fn parse_http_month(name: &str) -> Option<i64> {
    match name.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

fn parse_http_time(time: &str) -> Option<(i64, i64, i64)> {
    let mut parts = time.split(':');
    let hour = parts.next()?.parse::<i64>().ok()?;
    let minute = parts.next()?.parse::<i64>().ok()?;
    let second = parts.next()?.parse::<i64>().ok()?;
    if parts.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }
    Some((hour, minute, second.min(59)))
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn unix_from_utc(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64) -> Option<i64> {
    if !(0..=9999).contains(&year) {
        return None;
    }
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some((days * 86400 + hour * 3600 + minute * 60 + second.min(59)).max(0))
}

fn parse_http_date(value: &str) -> Option<i64> {
    let text = value.trim();
    if let Some((_, rest)) = text.split_once(',') {
        let rest = rest.trim();
        if rest.contains('-') {
            let mut parts = rest.split_whitespace();
            let date = parts.next()?;
            let time = parts.next()?;
            let mut d = date.split('-');
            let day = d.next()?.parse::<i64>().ok()?;
            let month = parse_http_month(d.next()?)?;
            let raw_year = d.next()?.parse::<i64>().ok()?;
            if d.next().is_some() {
                return None;
            }
            let year = if raw_year < 100 {
                if raw_year >= 70 {
                    1900 + raw_year
                } else {
                    2000 + raw_year
                }
            } else {
                raw_year
            };
            let (hour, minute, second) = parse_http_time(time)?;
            return unix_from_utc(year, month, day, hour, minute, second);
        }
        let mut parts = rest.split_whitespace();
        let day = parts.next()?.parse::<i64>().ok()?;
        let month = parse_http_month(parts.next()?)?;
        let year = parts.next()?.parse::<i64>().ok()?;
        let (hour, minute, second) = parse_http_time(parts.next()?)?;
        return unix_from_utc(year, month, day, hour, minute, second);
    }
    let fields: Vec<&str> = text.split_whitespace().collect();
    if fields.len() >= 4 {
        if let (Ok(day), Some(month)) = (fields[0].parse::<i64>(), parse_http_month(fields[1])) {
            let year = fields[2].parse::<i64>().ok()?;
            let (hour, minute, second) = parse_http_time(fields[3])?;
            return unix_from_utc(year, month, day, hour, minute, second);
        }
    }
    let mut parts = text.split_whitespace();
    let _weekday = parts.next()?;
    let month = parse_http_month(parts.next()?)?;
    let day = parts.next()?.parse::<i64>().ok()?;
    let (hour, minute, second) = parse_http_time(parts.next()?)?;
    let year = parts.next()?.parse::<i64>().ok()?;
    unix_from_utc(year, month, day, hour, minute, second)
}

fn parse_cookie_expires(value: &str) -> Option<f64> {
    parse_http_date(value)
        .map(|seconds| seconds as f64)
        .or_else(|| value.trim().parse::<f64>().ok())
}

fn parse_set_cookie(url: &str, value: &str) -> Result<Value> {
    use crate::wire::code;
    let mut parts = value.split(';');
    let first = parts.next().unwrap_or("").trim();
    let Some((name, val)) = first.split_once('=') else {
        return Err(Error::proto(
            code::BAD_REQUEST,
            "cookie value must be name=value",
        ));
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::proto(code::BAD_REQUEST, "cookie name is empty"));
    }
    let request_path = parse_cookie_url(url)
        .map(|(_, _, path)| path)
        .unwrap_or_else(|| "/".to_string());
    let default_path = match request_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(index) => request_path[..index].to_string(),
    };
    let mut cookie = json!({
        "name": name,
        "value": val.trim(),
        "url": url,
        "path": default_path
    });
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let mut max_age: Option<f64> = None;
    let mut expires: Option<f64> = None;
    for part in parts {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (attr, v) = part.split_once('=').unwrap_or((part, ""));
        let attr = attr.trim().to_ascii_lowercase();
        let v = v.trim();
        match attr.as_str() {
            "path" if !v.is_empty() => {
                cookie["path"] = json!(v);
            }
            "domain" if !v.is_empty() => {
                let domain = v.trim().trim_start_matches('.').to_ascii_lowercase();
                if !domain.is_empty() {
                    cookie["domain"] = json!(format!(".{domain}"));
                }
            }
            "secure" => {
                cookie["secure"] = json!(true);
            }
            "httponly" => {
                cookie["httpOnly"] = json!(true);
            }
            "max-age" => {
                if let Ok(secs) = v.parse::<f64>() {
                    if secs.is_finite() {
                        max_age = Some(now + secs);
                    }
                }
            }
            "expires" => {
                if let Some(ts) = parse_cookie_expires(v) {
                    expires = Some(ts);
                }
            }
            "samesite" => {
                let s = match v.to_ascii_lowercase().as_str() {
                    "strict" => "Strict",
                    "lax" => "Lax",
                    "none" => "None",
                    _ => continue,
                };
                cookie["sameSite"] = json!(s);
            }
            _ => {}
        }
    }
    if let Some(ts) = max_age.or(expires) {
        cookie["expires"] = json!(ts.max(0.0));
    }
    Ok(cookie)
}

fn mime_from_filename(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let ext = lower.rsplit('.').next().unwrap_or("");
    match ext {
        "html" | "htm" => "text/html",
        "txt" => "text/plain",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

/// A dispatch result: a plain value, or a value plus the frame blob that must
/// follow it on the wire (the only two-frame response in the protocol).
enum Outcome {
    Value(Value),
    Frame(Value, Blob),
}

/// Convenience for tests and callers that want the base64 of an asset body.
pub fn asset_body_b64(bytes: &[u8]) -> String {
    base64_encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::BrokerConfig;
    use crate::engine::EngineCache;

    fn scratch(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!("acos-wv-srv-{}", std::process::id()));
        let dir = base.join(tag);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn http_dates_and_cookie_expires_parse() {
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2026 07:28:00 GMT"),
            Some(1_792_567_680)
        );
        assert_eq!(
            parse_http_date("Wednesday, 06-Nov-94 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("Sun Nov  6 08:49:37 1994"),
            Some(784_111_777)
        );
        assert_eq!(
            parse_http_date("1 Jan 1970 00:00:00 GMT"),
            Some(0)
        );
        assert_eq!(
            parse_http_date("27 Dec 2026 06:07:08 GMT"),
            parse_http_date("Sun, 27 Dec 2026 06:07:08 GMT")
        );
        assert_eq!(parse_http_date("not a date"), None);
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_http_date("Wed, 31 Dec 1969 23:59:59 GMT"), Some(0));
        assert_eq!(parse_http_date("Mon, 01 Jan 99999 00:00:00 GMT"), None);
        let expired = parse_set_cookie(
            "http://example.test/",
            "a=1; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        )
        .unwrap();
        assert_eq!(expired["expires"].as_f64(), Some(0.0));
        let explicit = parse_set_cookie(
            "http://www.foo.com/",
            "e=f; domain=www.foo.com",
        )
        .unwrap();
        assert_eq!(explicit["domain"], json!(".www.foo.com"));
        assert_eq!(explicit["path"], json!("/"));
        let nested = parse_set_cookie(
            "http://www.foo.com/cookie/death.html",
            "count=41",
        )
        .unwrap();
        assert_eq!(nested["path"], json!("/cookie"));

        let cookie =
            parse_set_cookie("http://example.test/", "sid=abc; Expires=Wed, 21 Oct 2026 07:28:00 GMT")
                .unwrap();
        assert_eq!(cookie["expires"], json!(1_792_567_680.0));
        let epoch =
            parse_set_cookie("http://example.test/", "sid=; Expires=Thu, 01 Jan 1970 00:00:00 GMT")
                .unwrap();
        assert_eq!(epoch["expires"], json!(0.0));

        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let both = parse_set_cookie(
            "http://example.test/",
            "sid=abc; Max-Age=3600; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        )
        .unwrap();
        let expires = both["expires"].as_f64().expect("expires");
        assert!(expires >= before + 3500.0, "Max-Age must win: {both}");
    }

    #[test]
    fn cookie_url_strips_ipv6_port_and_domains_match() {
        assert_eq!(
            parse_cookie_url("http://[::1]:8080/path?x=1"),
            Some(("http".to_string(), "[::1]".to_string(), "/path".to_string()))
        );
        assert_eq!(
            parse_cookie_url("https://user@[2001:DB8::1]/a"),
            Some(("https".to_string(), "[2001:db8::1]".to_string(), "/a".to_string()))
        );
        assert!(cookie_domain_matches("[::1]", "::1"));
        assert!(cookie_domain_matches("[::1]", "[::1]"));
        assert!(cookie_domain_matches("sub.example.test", ".example.test"));
        assert!(cookie_domain_matches("example.test", ".example.test"));
        assert!(!cookie_domain_matches("notexample.test", ".example.test"));
        assert!(!cookie_domain_matches("example.test", "sub.example.test"));
    }

    #[test]
    fn expired_cookies_are_not_counted() {
        assert!(cookie_is_expired(&json!({"expires": 10.0}), 20.0));
        assert!(!cookie_is_expired(&json!({"expires": 30.0}), 20.0));
        assert!(!cookie_is_expired(&json!({"expires": -1.0}), 20.0));
        assert!(!cookie_is_expired(&json!({}), 20.0));
    }

    #[test]
    fn read_line_returns_none_immediately_on_eof() {
        let (mut a, b) = UnixStream::pair().expect("pair");
        drop(b);
        let started = Instant::now();
        assert!(read_line(&mut a, Duration::from_secs(5)).is_none());
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "read_line spun on EOF instead of returning immediately"
        );
    }

    #[test]
    fn shared_server_survives_eof_probe_and_does_not_unlink_replacement_socket() {
        let dir = scratch("eof-and-ino");
        let socket = dir.join("broker.sock");
        let cfg = BrokerConfig::new(EngineCache::new(dir.join("cache")));
        let first = serve_shared(Broker::new(cfg.clone()), &socket, SharedConfig::default())
            .expect("bind first");

        // Simulate a probe connect+drop (as ServerHandle::stop / bind_socket used to do):
        // must not spin `wv-accept` or prevent a valid attach afterwards.
        drop(UnixStream::connect(&socket).expect("probe connect"));

        let mut probe = UnixStream::connect(&socket).expect("valid attach connect");
        probe
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        probe
            .write_all(&crate::gate::encode_attach("s1", "0.0.0+old.00000000"))
            .expect("write mismatch attach");
        probe.flush().expect("flush");
        let mut reply = String::new();
        std::io::BufReader::new(&probe)
            .read_line_compat(&mut reply)
            .ok();
        assert!(reply.contains("BUILD_MISMATCH"), "reply: {reply}");
        assert!(reply.contains("\"exiting\":true"), "reply: {reply}");
        drop(probe);

        // Wait for `first` accept/watch threads to finish quickly on BUILD_MISMATCH.
        let started = Instant::now();
        first.wait();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "exiting server took too long: {:?}",
            started.elapsed()
        );

        // Bind a replacement at the same path before dropping `first`.
        let second = serve_shared(Broker::new(cfg), &socket, SharedConfig::default())
            .expect("bind replacement after listener dropped");
        let second_ino = path_dev_ino(&socket);
        assert!(second_ino.is_some());

        // Dropping `first` must NOT delete `second`'s socket!
        drop(first);
        assert_eq!(
            path_dev_ino(&socket),
            second_ino,
            "old ServerHandle::drop must not unlink replacement socket"
        );
        assert!(
            UnixStream::connect(&socket).is_ok(),
            "replacement broker must still accept connections"
        );
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    trait ReadLineCompat {
        fn read_line_compat(&mut self, out: &mut String) -> std::io::Result<usize>;
    }
    impl<T: std::io::BufRead> ReadLineCompat for T {
        fn read_line_compat(&mut self, out: &mut String) -> std::io::Result<usize> {
            self.read_line(out)
        }
    }

    #[test]
    fn adoption_errors_classify_before_cleanup_and_keep_validation() {
        let bad = Error::proto(crate::wire::code::BAD_REQUEST, "bad interface");
        let classified = classify_adoption_error(bad, "t1", true, Some(false));
        assert_eq!(classified.code(), crate::wire::code::BAD_REQUEST);

        let unsupported = Error::proto(crate::wire::code::UNSUPPORTED, "bad setting");
        let classified = classify_adoption_error(unsupported, "t1", true, Some(false));
        assert_eq!(classified.code(), crate::wire::code::UNSUPPORTED);

        let loss = Error::Cdp(crate::cdp::CdpError::Remote {
            method: "Runtime.evaluate".to_string(),
            message: "Cannot find context with specified id".to_string(),
        });
        let classified = classify_adoption_error(loss, "t1", false, Some(true));
        assert_eq!(classified.code(), crate::wire::code::INTERNAL);

        let loss = Error::Cdp(crate::cdp::CdpError::Remote {
            method: "Runtime.evaluate".to_string(),
            message: "No target with given id".to_string(),
        });
        let classified = classify_adoption_error(loss, "t1", false, Some(false));
        assert_eq!(classified.code(), crate::wire::code::NO_VIEW);

        let other = Error::proto(crate::wire::code::INTERNAL, "engine refused");
        let classified = classify_adoption_error(other, "t1", true, None);
        assert_eq!(classified.code(), crate::wire::code::NO_VIEW);

        let other = Error::proto(crate::wire::code::INTERNAL, "engine refused");
        let classified = classify_adoption_error(other, "t1", false, None);
        assert_eq!(classified.code(), crate::wire::code::INTERNAL);
    }
}
