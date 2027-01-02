//! DevTools protocol client over `--remote-debugging-pipe`.
//!
//! Chromium reads commands on fd 3 and writes replies on fd 4 of its own
//! process; both are NUL-terminated UTF-8 JSON. There is no TCP listener, no
//! port and no WebSocket — the guest cannot reach DevTools even in principle
//! (ADR-0031 item 1).
//!
//! Threading model: one reader thread per engine drains fd 4 and either resolves
//! a pending request by id or pushes an event onto the queue of the flattened
//! CDP session that produced it. Every call is blocking with a timeout, so a
//! wedged page surfaces as `Timeout` instead of a hang.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A DevTools-level failure: the transport died, the browser said no, or the
/// reply did not arrive in time.
#[derive(Debug, thiserror::Error)]
pub enum CdpError {
    #[error("devtools pipe is closed (engine exited)")]
    PipeClosed,
    #[error("devtools: {method}: {message}")]
    Remote { method: String, message: String },
    #[error("devtools timeout after {0:?}: {1}")]
    Timeout(Duration, String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// An ordered item in a per-target CDP stream: either a protocol event or the
/// reply/fence of a navigation command kept in the same wire order.
pub enum QueueItem {
    Event(Value),
    Fence(OrderedFence),
    Ordered(OrderedReply),
}

/// Marks the dispatch point of an ordered navigation command in the stream,
/// after every event already queued when the command was sent.
pub struct OrderedFence {
    pub id: u64,
    pub command: String,
}

/// A navigation command reply queued at the reader and delivered in order by
/// the pump.
pub struct OrderedReply {
    pub id: u64,
    pub command: String,
    pub outcome: Result<Value, CdpError>,
    tx: Option<SyncSender<Result<Value, CdpError>>>,
}

impl OrderedReply {
    pub fn deliver(self) {
        let OrderedReply { outcome, tx, .. } = self;
        if let Some(tx) = tx {
            let _ = tx.send(outcome);
        }
    }

    /// Take a reply for the pump, which owns settlement through `NavState`.
    pub fn take_outcome(self) -> Result<Value, CdpError> {
        self.outcome
    }
}

/// Per-CDP-session event queue (flattened sessions get their own queue;
/// browser-level events go to the `""` queue).
#[derive(Default)]
pub struct EventQueue {
    inner: Mutex<VecDeque<QueueItem>>,
    cv: Condvar,
}

impl EventQueue {
    pub fn push(&self, event: Value) {
        self.inner
            .lock()
            .expect("event queue")
            .push_back(QueueItem::Event(event));
        self.cv.notify_all();
    }

    pub(crate) fn push_fence(&self, fence: OrderedFence) {
        self.inner
            .lock()
            .expect("event queue")
            .push_back(QueueItem::Fence(fence));
        self.cv.notify_all();
    }

    pub(crate) fn push_ordered(&self, reply: OrderedReply) {
        self.inner
            .lock()
            .expect("event queue")
            .push_back(QueueItem::Ordered(reply));
        self.cv.notify_all();
    }

    fn remove_fence(&self, id: u64) {
        let mut guard = self.inner.lock().expect("event queue");
        guard.retain(|item| !matches!(item, QueueItem::Fence(fence) if fence.id == id));
    }

    pub fn pop_item(&self, timeout: Duration) -> Option<QueueItem> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inner.lock().expect("event queue");
        loop {
            if let Some(item) = guard.pop_front() {
                return Some(item);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (next, _) = self.cv.wait_timeout(guard, left).expect("event queue wait");
            guard = next;
        }
    }

    /// Whether an event that matches `pred` waits in the queue.
    pub fn holds(&self, pred: impl Fn(&Value) -> bool) -> bool {
        self.inner.lock().expect("event queue").iter().any(|item| match item {
            QueueItem::Event(event) => pred(event),
            _ => false,
        })
    }

    pub fn drain_items(&self) -> Vec<QueueItem> {
        let mut guard = self.inner.lock().expect("event queue");
        guard.drain(..).collect()
    }

    /// Block until an event matching `pred` arrives or `timeout` elapses. Events
    /// that do not match are kept (the caller may match them later).
    pub fn wait_for(&self, pred: impl Fn(&Value) -> bool, timeout: Duration) -> Option<Value> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inner.lock().expect("event queue");
        loop {
            if let Some(pos) = guard.iter().position(|item| match item {
                QueueItem::Event(event) => pred(event),
                _ => false,
            }) {
                if let Some(QueueItem::Event(event)) = guard.remove(pos) {
                    return Some(event);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            let (next, _) = self.cv.wait_timeout(guard, left).expect("event queue wait");
            guard = next;
        }
    }

    pub fn peek(&self, pred: impl Fn(&Value) -> bool) -> Option<Value> {
        let guard = self.inner.lock().expect("event queue");
        guard.iter().find_map(|item| match item {
            QueueItem::Event(event) if pred(event) => Some(event.clone()),
            _ => None,
        })
    }

    pub fn drain_matching(&self, pred: impl Fn(&Value) -> bool) -> Vec<Value> {
        let mut guard = self.inner.lock().expect("event queue");
        let mut out = Vec::new();
        let mut i = 0;
        while i < guard.len() {
            let matches = matches!(&guard[i], QueueItem::Event(event) if pred(event));
            if matches {
                if let Some(QueueItem::Event(event)) = guard.remove(i) {
                    out.push(event);
                }
            } else {
                i += 1;
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.inner.lock().expect("event queue").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

enum Pending {
    Direct {
        session: String,
        tx: SyncSender<Result<Value, CdpError>>,
    },
    Ordered {
        command: String,
        session: String,
        tx: SyncSender<Result<Value, CdpError>>,
    },
}

/// A request already on the wire whose reply has not been read yet.
pub struct PendingReply {
    pub id: u64,
    rx: Receiver<Result<Value, CdpError>>,
    pending: Arc<Mutex<HashMap<u64, Pending>>>,
}

/// A navigation request whose reply travels through the session's ordered CDP
/// queue instead of resolving out of band.
pub struct PendingOrderedReply {
    pub id: u64,
    pub command: String,
    rx: Receiver<Result<Value, CdpError>>,
    pending: Arc<Mutex<HashMap<u64, Pending>>>,
}

impl Drop for PendingOrderedReply {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&self.id);
        }
    }
}

impl PendingOrderedReply {
    pub fn wait_shared(&self, timeout: Duration) -> Result<Value, CdpError> {
        match self.rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                Err(CdpError::Timeout(timeout, format!("request {}", self.id)))
            }
            Err(RecvTimeoutError::Disconnected) => Err(CdpError::PipeClosed),
        }
    }

    pub fn try_wait(&self) -> Option<Result<Value, CdpError>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(CdpError::PipeClosed)),
        }
    }

    pub fn wait(self, timeout: Duration) -> Result<Value, CdpError> {
        match self.rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&self.id);
                }
                Err(CdpError::Timeout(timeout, format!("request {}", self.id)))
            }
            Err(RecvTimeoutError::Disconnected) => Err(CdpError::PipeClosed),
        }
    }
}

impl Drop for PendingReply {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&self.id);
        }
    }
}

impl PendingReply {
    /// Wait for the reply **without consuming it**, so a caller that has to make
    /// progress first (produce the compositor frame the engine acks input on)
    /// can wait again after that. `Err(Timeout)` leaves the request pending.
    pub fn wait_shared(&self, timeout: Duration) -> Result<Value, CdpError> {
        match self.rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                Err(CdpError::Timeout(timeout, format!("request {}", self.id)))
            }
            Err(RecvTimeoutError::Disconnected) => Err(CdpError::PipeClosed),
        }
    }

    pub fn try_wait(&self) -> Option<Result<Value, CdpError>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(CdpError::PipeClosed)),
        }
    }

    pub fn wait(self, timeout: Duration) -> Result<Value, CdpError> {
        match self.rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                Err(CdpError::Timeout(timeout, format!("request {}", self.id)))
            }
            Err(RecvTimeoutError::Disconnected) => Err(CdpError::PipeClosed),
        }
    }
}

/// One CDP connection (one engine process).
pub struct CdpClient {
    child: Mutex<Child>,
    stdin: Mutex<std::fs::File>,
    pending: Arc<Mutex<HashMap<u64, Pending>>>,
    queues: Arc<Mutex<HashMap<String, Arc<EventQueue>>>>,
    next_id: AtomicU64,
    dead: Arc<AtomicBool>,
    /// Command line minus the program, for verdicts and diagnostics.
    pub argv: Vec<String>,
    /// Last 32 KiB of the engine's stderr, for launch failures.
    pub stderr_tail: Arc<Mutex<VecDeque<String>>>,
    pid: u32,
}

impl CdpClient {
    /// Spawn `cmd` (already carrying the `--remote-debugging-pipe` flag and the
    /// sandbox wrapper) and take over fds 3/4.
    ///
    /// The `unsafe` here is descriptor plumbing between fork and exec, the same
    /// pattern `raydo-art` uses for its guest: two pipes, `dup2` onto 3 and 4,
    /// nothing else. It is not a sandbox entry point — the sandbox is bwrap's
    /// argv (see [`crate::sandbox`]).
    pub fn spawn(cmd: Command) -> Result<Arc<Self>, CdpError> {
        // WVKILL: `fork` happens on the thread that calls this, and the child's
        // parent-death signal (`PR_SET_PDEATHSIG`, which `bwrap --die-with-parent`
        // sets on itself) is tied to that *thread*, not to the process: the
        // kernel sends it when the creating thread exits. Called from a
        // session's connection thread, that SIGKILLed the shared engine the
        // moment the session ended. Every engine is therefore forked by one
        // thread that lives as long as the process does, so the signal still
        // fires when the broker *process* dies (the intent of
        // `--die-with-parent`) and never when a session does.
        spawner::run(move || Self::spawn_here(cmd))
    }

    fn spawn_here(mut cmd: Command) -> Result<Arc<Self>, CdpError> {
        // A: parent -> engine (fd 3). B: engine -> parent (fd 4).
        let (child_read, parent_write_raw) = pipe()?;
        // SAFETY: `parent_write_raw` came from `pipe()` and is owned here.
        let parent_write = unsafe { std::fs::File::from_raw_fd(parent_write_raw) };
        let (parent_read_raw, child_write) = pipe()?;
        // SAFETY: `parent_read_raw` came from `pipe()` and is owned here.
        let parent_read = unsafe { std::fs::File::from_raw_fd(parent_read_raw) };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // SAFETY: `pre_exec` runs in the forked child before `exec`. The two
        // calls are `dup2` on descriptors this function created, and on failure
        // the error is reported to the parent through `Command`.
        unsafe {
            cmd.pre_exec(move || {
                for (from, to) in [(child_read, 3), (child_write, 4)] {
                    // `dup2(x, x)` is a no-op and would keep O_CLOEXEC, which
                    // closes the descriptor at exec — the engine then exits with
                    // "Remote debugging pipe file descriptors are not open".
                    if from != to && libc::dup2(from, to) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::fcntl(to, libc::F_SETFD, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let argv: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let mut child = cmd.spawn()?;
        // The child's ends are closed in the parent so EOF on fd 4 means the
        // engine is gone (leaving the write end open in the parent would keep
        // the reader thread from ever seeing EOF).
        // SAFETY: both descriptors were created by `pipe()` above and are owned
        // by the parent until now.
        unsafe {
            libc::close(child_read);
            libc::close(child_write);
        }
        let pid = child.id();

        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = Arc::clone(&stderr_tail);
            std::thread::Builder::new()
                .name("wv-engine-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines() {
                        let Ok(line) = line else { break };
                        let mut tail = tail.lock().expect("stderr tail");
                        tail.push_back(line);
                        while tail.len() > 200 {
                            tail.pop_front();
                        }
                    }
                })
                .ok();
        }

        let client = Arc::new(Self {
            child: Mutex::new(child),
            stdin: Mutex::new(parent_write),
            pending: Arc::new(Mutex::new(HashMap::new())),
            queues: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            dead: Arc::new(AtomicBool::new(false)),
            argv,
            stderr_tail,
            pid,
        });

        let reader = Arc::clone(&client);
        std::thread::Builder::new()
            .name("wv-engine-reader".into())
            .spawn(move || reader.read_loop(parent_read))
            .map_err(CdpError::Io)?;

        Ok(client)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }

    /// The event queue for one flattened CDP session (`""` = browser level).
    pub fn queue(&self, session: &str) -> Arc<EventQueue> {
        let mut queues = self.queues.lock().expect("queues");
        Arc::clone(queues.entry(session.to_string()).or_default())
    }

    /// Give the JavaScript bridge events of one session their own queue.
    pub fn open_lane(&self, session: &str) -> Arc<EventQueue> {
        self.queue(&lane_key(session))
    }

    /// Send a request and keep the reply for later. Used where the reply can
    /// only arrive after the caller produces a compositor frame (touch input
    /// under `--enable-begin-frame-control`).
    pub fn send(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<PendingReply, CdpError> {
        if self.is_dead() {
            return Err(CdpError::PipeClosed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = sync_channel(1);
        self.pending
            .lock()
            .expect("pending")
            .insert(
                id,
                Pending::Direct {
                    session: session.unwrap_or("").to_string(),
                    tx,
                },
            );
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_string());
        }
        let mut line = serde_json::to_vec(&msg)
            .map_err(|e| CdpError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        line.push(0);
        {
            let mut stdin = self.stdin.lock().expect("stdin");
            if let Err(e) = stdin.write_all(&line).and_then(|()| stdin.flush()) {
                self.pending.lock().expect("pending").remove(&id);
                self.dead.store(true, Ordering::SeqCst);
                return Err(CdpError::Io(e));
            }
        }
        Ok(PendingReply {
            id,
            rx,
            pending: Arc::clone(&self.pending),
        })
    }

    /// Reserve a command id before the caller registers its navigation waiter.
    pub fn reserve_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Send a navigation command whose reply is ordered with protocol events
    /// in the session queue. A fence is queued before the command is written so
    /// events already queued stay before it.
    pub fn send_ordered(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<PendingOrderedReply, CdpError> {
        if self.is_dead() {
            return Err(CdpError::PipeClosed);
        }
        let id = self.reserve_id();
        self.send_ordered_with_id(id, method, params, session)
    }

    /// Send an ordered navigation command with an id reserved before waiter
    /// registration, so a fast reply cannot arrive before the caller owns it.
    pub fn send_ordered_with_id(
        &self,
        id: u64,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<PendingOrderedReply, CdpError> {
        if self.is_dead() {
            return Err(CdpError::PipeClosed);
        }
        let reply = register_ordered(&self.pending, &self.queues, id, method, session);
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_string());
        }
        let mut line = match serde_json::to_vec(&msg) {
            Ok(line) => line,
            Err(e) => {
                self.cancel_ordered(id, session);
                return Err(CdpError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    e,
                )));
            }
        };
        line.push(0);
        {
            let mut stdin = self.stdin.lock().expect("stdin");
            if let Err(e) = stdin.write_all(&line).and_then(|()| stdin.flush()) {
                self.cancel_ordered(id, session);
                self.dead.store(true, Ordering::SeqCst);
                return Err(CdpError::Io(e));
            }
        }
        Ok(reply)
    }

    fn cancel_ordered(&self, id: u64, session: Option<&str>) {
        self.pending.lock().expect("pending").remove(&id);
        let queue = self.queue(session.unwrap_or(""));
        queue.remove_fence(id);
    }

    /// Blocking request/response with a timeout.
    pub fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        if self.is_dead() {
            return Err(CdpError::PipeClosed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = sync_channel(1);
        self.pending
            .lock()
            .expect("pending")
            .insert(
                id,
                Pending::Direct {
                    session: session.unwrap_or("").to_string(),
                    tx,
                },
            );
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(s) = session {
            msg["sessionId"] = Value::String(s.to_string());
        }
        let mut line = serde_json::to_vec(&msg)
            .map_err(|e| CdpError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        line.push(0);
        {
            let mut stdin = self.stdin.lock().expect("stdin");
            if let Err(e) = stdin.write_all(&line).and_then(|()| stdin.flush()) {
                self.pending.lock().expect("pending").remove(&id);
                self.dead.store(true, Ordering::SeqCst);
                return Err(CdpError::Io(e));
            }
        }
        match rx.recv_timeout(timeout) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(e)) => Err(e),
            Err(RecvTimeoutError::Timeout) => {
                self.pending.lock().expect("pending").remove(&id);
                Err(CdpError::Timeout(timeout, method.to_string()))
            }
            Err(RecvTimeoutError::Disconnected) => Err(CdpError::PipeClosed),
        }
    }

    fn read_loop(self: Arc<Self>, read_end: std::fs::File) {
        let mut reader = BufReader::new(read_end);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(0, &mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => break,
            }
            if buf.last() == Some(&0) {
                buf.pop();
            }
            if buf.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_slice::<Value>(&buf) else {
                continue;
            };
            if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                route_reply(&self.pending, &self.queues, id, msg);
                continue;
            }
            if msg.get("method").and_then(Value::as_str) == Some("Target.detachedFromTarget") {
                if let Some(gone) = msg.pointer("/params/sessionId").and_then(Value::as_str) {
                    fail_session(&self.pending, gone);
                }
            }
            if msg.get("method").is_some() {
                let session = msg
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                self.route_event(&session, msg);
            }
        }
        self.dead.store(true, Ordering::SeqCst);
        disconnect(&self.pending, &self.queues);
    }

    /// Bridge calls and dialogs go to the lane of their session, once it is open.
    /// Script contexts go to both queues, so the lane knows the context of each
    /// message.
    fn route_event(&self, session: &str, msg: Value) {
        let method = msg["method"].as_str().unwrap_or("");
        let bridge = matches!(method, "Runtime.bindingCalled" | "Page.javascriptDialogOpening");
        if bridge || method.starts_with("Runtime.executionContext") {
            let lane = self.queues.lock().expect("queues").get(&lane_key(session)).cloned();
            if let Some(lane) = lane {
                if bridge {
                    lane.push(msg);
                    return;
                }
                lane.push(msg.clone());
            }
        }
        self.queue(session).push(msg);
    }

    /// Stop the engine: the pipe's EOF ends the reader thread.
    pub fn shutdown(&self) {
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.dead.store(true, Ordering::SeqCst);
    }

    pub fn exited(&self) -> bool {
        if self.is_dead() {
            return true;
        }
        match self.child.lock() {
            Ok(mut child) => matches!(child.try_wait(), Ok(Some(_)) | Err(_)),
            Err(_) => true,
        }
    }

    /// How the engine process ended, when it has (`exit status 1 (signal 11)`),
    /// for the broker's restart line: a browser that died on a `CHECK` and one
    /// that was stopped look the same from `exited()`.
    pub fn exit_status(&self) -> Option<String> {
        let mut child = self.child.lock().ok()?;
        match child.try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            Ok(None) => None,
            Err(e) => Some(format!("unknown ({e})")),
        }
    }

    pub fn stderr_tail(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|t| t.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    }
}

fn lane_key(session: &str) -> String {
    format!("{session}/bridge")
}

fn register_ordered(
    pending: &Arc<Mutex<HashMap<u64, Pending>>>,
    queues: &Arc<Mutex<HashMap<String, Arc<EventQueue>>>>,
    id: u64,
    command: &str,
    session: Option<&str>,
) -> PendingOrderedReply {
    let session_key = session.unwrap_or("").to_string();
    let queue = {
        let mut guard = queues.lock().expect("queues");
        Arc::clone(guard.entry(session_key.clone()).or_default())
    };
    let (tx, rx) = sync_channel(1);
    pending.lock().expect("pending").insert(
        id,
        Pending::Ordered {
            command: command.to_string(),
            session: session_key,
            tx,
        },
    );
    queue.push_fence(OrderedFence {
        id,
        command: command.to_string(),
    });
    PendingOrderedReply {
        id,
        command: command.to_string(),
        rx,
        pending: Arc::clone(pending),
    }
}

fn reply_outcome(msg: &Value, command: Option<&str>) -> Result<Value, CdpError> {
    match msg.get("error") {
        Some(err) => Err(CdpError::Remote {
            method: command
                .map(str::to_string)
                .unwrap_or_else(|| {
                    err.get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("error")
                        .to_string()
                }),
            message: err.to_string(),
        }),
        None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
    }
}

fn route_reply(
    pending: &Arc<Mutex<HashMap<u64, Pending>>>,
    queues: &Arc<Mutex<HashMap<String, Arc<EventQueue>>>>,
    id: u64,
    msg: Value,
) {
    let entry = pending.lock().expect("pending").remove(&id);
    let Some(entry) = entry else {
        return;
    };
    match entry {
        Pending::Direct { tx, .. } => {
            let _ = tx.send(reply_outcome(&msg, None));
        }
        Pending::Ordered {
            command,
            session,
            tx,
        } => {
            let outcome = reply_outcome(&msg, Some(&command));
            let queue = {
                let mut guard = queues.lock().expect("queues");
                Arc::clone(guard.entry(session).or_default())
            };
            queue.push_ordered(OrderedReply {
                id,
                command,
                outcome,
                tx: Some(tx),
            });
        }
    }
}

/// Fail every request still waiting on a detached session. The engine never
/// answers them, so a waiter would otherwise sit out its whole timeout, and one
/// that holds the engine-wide frame gate would stall every view on the Host.
fn fail_session(pending: &Arc<Mutex<HashMap<u64, Pending>>>, gone: &str) {
    let mut guard = pending.lock().expect("pending");
    let ids: Vec<u64> = guard
        .iter()
        .filter(|(_, entry)| match entry {
            Pending::Direct { session, .. } | Pending::Ordered { session, .. } => session == gone,
        })
        .map(|(id, _)| *id)
        .collect();
    for id in ids {
        if let Some(Pending::Direct { tx, .. } | Pending::Ordered { tx, .. }) = guard.remove(&id) {
            let _ = tx.send(Err(CdpError::Remote {
                method: "Target.detachedFromTarget".to_string(),
                message: "session closed: its target detached".to_string(),
            }));
        }
    }
}

fn disconnect(
    pending: &Arc<Mutex<HashMap<u64, Pending>>>,
    queues: &Arc<Mutex<HashMap<String, Arc<EventQueue>>>>,
) {
    let drained: Vec<Pending> = pending
        .lock()
        .expect("pending")
        .drain()
        .map(|(_, entry)| entry)
        .collect();
    for entry in drained {
        match entry {
            Pending::Direct { tx, .. } => {
                let _ = tx.send(Err(CdpError::PipeClosed));
            }
            Pending::Ordered { tx, .. } => {
                let _ = tx.send(Err(CdpError::PipeClosed));
            }
        }
    }
    let queues: Vec<Arc<EventQueue>> = queues
        .lock()
        .expect("queues")
        .values()
        .cloned()
        .collect();
    for queue in queues {
        queue.push(json!({"method": "__pipe_closed__"}));
    }
}

impl Drop for CdpClient {
    fn drop(&mut self) {
        if let Ok(child) = self.child.get_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// A pipe as raw `(read end, write end)`; callers decide ownership.
fn pipe() -> Result<(RawFd, RawFd), CdpError> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` is a two-element out parameter. O_CLOEXEC keeps both ends
    // out of every later `exec`, including the engine's own renderer children;
    // `dup2` in `pre_exec` clears it on fds 3/4 for the engine itself.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) };
    if rc != 0 {
        return Err(CdpError::Io(std::io::Error::last_os_error()));
    }
    Ok((fds[0], fds[1]))
}

/// The one thread that forks engines (see [`CdpClient::spawn`]).
mod spawner {
    use std::sync::mpsc::{channel, Sender};
    use std::sync::{Mutex, OnceLock};

    type Job = Box<dyn FnOnce() + Send>;

    fn sender() -> &'static Mutex<Sender<Job>> {
        static TX: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
        TX.get_or_init(|| {
            let (tx, rx) = channel::<Job>();
            // Never exits while the process lives: the receiver loop ends only
            // when every sender is dropped, and the sender is a `static`.
            std::thread::Builder::new()
                .name("wv-engine-spawner".into())
                .spawn(move || {
                    for job in rx {
                        job();
                    }
                })
                .expect("the engine spawner thread");
            Mutex::new(tx)
        })
    }

    /// Run `f` on the spawner thread and return its result.
    pub fn run<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (done_tx, done_rx) = channel();
        let job: Job = Box::new(move || {
            let _ = done_tx.send(f());
        });
        sender()
            .lock()
            .expect("spawner")
            .send(job)
            .expect("the engine spawner thread is gone");
        done_rx.recv().expect("the engine spawner dropped a spawn")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type PendingMap = Arc<Mutex<HashMap<u64, Pending>>>;
    type QueueMap = Arc<Mutex<HashMap<String, Arc<EventQueue>>>>;

    fn pending_reply(id: u64) -> (PendingReply, PendingMap) {
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = sync_channel(1);
        pending
            .lock()
            .expect("pending")
            .insert(
                id,
                Pending::Direct {
                    session: "sess".to_string(),
                    tx,
                },
            );
        (
            PendingReply {
                id,
                rx,
                pending: Arc::clone(&pending),
            },
            pending,
        )
    }

    fn ordered_maps() -> (PendingMap, QueueMap, Arc<EventQueue>) {
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let queues: QueueMap = Arc::new(Mutex::new(HashMap::new()));
        let queue = {
            let mut guard = queues.lock().expect("queues");
            Arc::clone(guard.entry("sess".to_string()).or_default())
        };
        (pending, queues, queue)
    }

    fn ordered_setup(id: u64) -> (PendingOrderedReply, PendingMap, QueueMap, Arc<EventQueue>) {
        let (pending, queues, queue) = ordered_maps();
        let reply = register_ordered(&pending, &queues, id, "Page.navigate", Some("sess"));
        (reply, pending, queues, queue)
    }

    fn reply_message(id: u64, value: Value) -> Value {
        json!({"id": id, "sessionId": "sess", "result": {"loaderId": value}})
    }

    #[test]
    fn timed_out_pending_reply_unregisters_its_sender() {
        let (reply, pending) = pending_reply(9);
        let err = reply.wait(Duration::from_millis(10)).expect_err("timeout");
        assert!(matches!(err, CdpError::Timeout(..)));
        assert!(!pending.lock().expect("pending").contains_key(&9));
    }

    #[test]
    fn shared_poll_timeout_keeps_sender_until_drop() {
        let (reply, pending) = pending_reply(10);
        assert!(matches!(
            reply.wait_shared(Duration::from_millis(10)),
            Err(CdpError::Timeout(..))
        ));
        assert!(pending.lock().expect("pending").contains_key(&10));
        drop(reply);
        assert!(!pending.lock().expect("pending").contains_key(&10));
    }

    #[test]
    fn ordered_delivery_keeps_enqueue_order() {
        let (pending, queues, queue) = ordered_maps();
        queue.push(json!({"method": "pre"}));
        let reply = register_ordered(&pending, &queues, 1, "Page.navigate", Some("sess"));
        queue.push(json!({"method": "between"}));
        route_reply(&pending, &queues, 1, reply_message(1, json!("L1")));
        queue.push(json!({"method": "after"}));
        let items = queue.drain_items();
        let kinds: Vec<String> = items
            .into_iter()
            .map(|item| match item {
                QueueItem::Event(event) => format!("event:{}", event["method"].as_str().unwrap()),
                QueueItem::Fence(fence) => format!("fence:{}:{}", fence.id, fence.command),
                QueueItem::Ordered(reply) => {
                    assert_eq!(reply.id, 1);
                    assert_eq!(reply.command, "Page.navigate");
                    assert_eq!(reply.outcome.as_ref().unwrap()["loaderId"], "L1");
                    format!("reply:{}:{}", reply.id, reply.command)
                }
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "event:pre",
                "fence:1:Page.navigate",
                "event:between",
                "reply:1:Page.navigate",
                "event:after",
            ]
        );
        drop(reply);
    }

    #[test]
    fn delayed_reader_keeps_old_events_before_the_fence() {
        let (pending, queues, queue) = ordered_maps();
        queue.push(json!({"method": "old"}));
        let reply = register_ordered(&pending, &queues, 2, "Page.navigate", Some("sess"));
        route_reply(&pending, &queues, 2, reply_message(2, json!("L2")));
        queue.push(json!({"method": "new"}));
        let items = queue.drain_items();
        let kinds: Vec<String> = items
            .into_iter()
            .map(|item| match item {
                QueueItem::Event(event) => format!("event:{}", event["method"].as_str().unwrap()),
                QueueItem::Fence(fence) => format!("fence:{}", fence.id),
                QueueItem::Ordered(reply) => format!("reply:{}", reply.id),
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["event:old", "fence:2", "reply:2", "event:new"]
        );
        drop(reply);
    }

    #[test]
    fn ordered_reply_before_pump_waits_for_queue_consumption() {
        let (reply, pending, queues, queue) = ordered_setup(3);
        route_reply(&pending, &queues, 3, reply_message(3, json!("L3")));
        assert!(!pending.lock().expect("pending").contains_key(&3));
        assert!(matches!(
            reply.wait_shared(Duration::from_millis(10)),
            Err(CdpError::Timeout(..))
        ));
        let items = queue.drain_items();
        let ordered = items
            .into_iter()
            .find_map(|item| match item {
                QueueItem::Ordered(reply) => Some(reply),
                _ => None,
            })
            .expect("ordered reply queued");
        ordered.deliver();
        let value = reply.try_wait().expect("delivered").expect("ok");
        assert_eq!(value["loaderId"], "L3");
    }

    #[test]
    fn stale_ordered_reply_after_drop_is_ignored() {
        let (reply, pending, queues, queue) = ordered_setup(4);
        drop(reply);
        route_reply(&pending, &queues, 4, reply_message(4, json!("L4")));
        let items = queue.drain_items();
        assert!(items
            .iter()
            .any(|item| matches!(item, QueueItem::Fence(fence) if fence.id == 4)));
        assert!(!items
            .iter()
            .any(|item| matches!(item, QueueItem::Ordered(_))));
    }

    #[test]
    fn ordered_timeout_unregisters_pending_reply() {
        let (reply, pending, queues, queue) = ordered_setup(5);
        let err = reply.wait(Duration::from_millis(10)).expect_err("timeout");
        assert!(matches!(err, CdpError::Timeout(..)));
        assert!(!pending.lock().expect("pending").contains_key(&5));
        route_reply(&pending, &queues, 5, reply_message(5, json!("L5")));
        let items = queue.drain_items();
        assert!(!items
            .iter()
            .any(|item| matches!(item, QueueItem::Ordered(_))));
    }

    #[test]
    fn detached_session_fails_only_its_own_waiters() {
        let (reply, pending, _queues, _queue) = ordered_setup(6);
        fail_session(&pending, "other");
        assert!(reply.try_wait().is_none());
        fail_session(&pending, "sess");
        assert!(matches!(
            reply.try_wait(),
            Some(Err(CdpError::Remote { message, .. })) if message.contains("session closed")
        ));
        assert!(pending.lock().expect("pending").is_empty());
    }

    #[test]
    fn disconnect_wakes_ordered_waiter_immediately_without_pump() {
        let (reply, pending, queues, queue) = ordered_setup(6);
        let start = Instant::now();
        disconnect(&pending, &queues);
        let err = reply
            .wait(Duration::from_secs(1))
            .expect_err("disconnect must wake the ordered waiter");
        assert!(matches!(err, CdpError::PipeClosed));
        assert!(start.elapsed() < Duration::from_millis(500));
        let items = queue.drain_items();
        assert!(items
            .iter()
            .any(|item| matches!(item, QueueItem::Event(event) if event["method"] == "__pipe_closed__")));
        assert!(!items
            .iter()
            .any(|item| matches!(item, QueueItem::Ordered(_))));
    }
}
