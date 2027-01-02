//! A minimal WIRE v1 guest for the WV5b tests: it speaks exactly what
//! `results/handoff/WVB/WIRE.md` specifies (framed JSON, `render` = JSON then
//! blob) and nothing more, so a gate/broker regression shows up as a wire
//! assertion rather than a helper's convenience.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use raydo_webview::wire::{read_frame, write_frame, Blob, Frame};
use serde_json::{json, Value};

pub struct WireGuest {
    writer: Arc<Mutex<UnixStream>>,
    pending: Arc<Mutex<HashMap<String, SyncSender<Value>>>>,
    blobs: Mutex<Receiver<Blob>>,
    /// `render` waiters, keyed by the request id the blob belongs to. Two pulls
    /// in flight on one connection are answered out of order (WIRE.md §2 allows
    /// it), so a blob is delivered to the request it names, never to "whoever
    /// reads the channel first".
    blob_waiters: Arc<Mutex<HashMap<String, SyncSender<Blob>>>>,
    /// Host→guest requests the broker sends (interception, JS calls) are
    /// answered "continue"/empty: these tests never ask the page for anything.
    seen: Arc<Mutex<Vec<(String, Value)>>>,
    events: Arc<Mutex<Vec<Value>>>,
    intercept_files: Arc<Mutex<HashMap<String, Value>>>,
    js_responder: Arc<Mutex<Option<Box<dyn Fn(&Value) -> Value + Send>>>>,
    override_responder: Arc<Mutex<Option<Box<dyn Fn(&str) -> bool + Send>>>>,
    fail_intercepts: Arc<AtomicBool>,
    ignore_js_calls: Arc<AtomicBool>,
    next: AtomicU32,
    pub closed: Arc<AtomicBool>,
}

impl WireGuest {
    /// Connect to a session socket. The reader thread lives until EOF.
    pub fn connect(path: &Path) -> Self {
        Self::connect_inner(path, None)
    }

    /// Connect to the host-wide shared socket and announce a session first
    /// (`WIRE.md` §0 / `gate::ATTACH_PROTO`): what a per-session gate does, so a
    /// test can put two sessions on one broker.
    pub fn connect_attached(path: &Path, session: &str) -> Self {
        Self::connect_inner(path, Some(session))
    }

    fn connect_inner(path: &Path, session: Option<&str>) -> Self {
        let stream =
            UnixStream::connect(path).unwrap_or_else(|e| panic!("connect {}: {e}", path.display()));
        if let Some(session) = session {
            // The production encoder, not a hand-written copy: the attach line's
            // bytes are WIRE.md §0.1 and the gate's own test pins them.
            let line = raydo_webview::gate::encode_attach(session, raydo_webview::build_id());
            let mut w = &stream;
            w.write_all(&line).expect("attach line");
            w.flush().expect("attach flush");
            // The daemon answers one line before the framed protocol starts.
            let mut answer = Vec::new();
            let mut byte = [0u8; 1];
            while answer.len() < 4096 {
                let mut r = &stream;
                r.read_exact(&mut byte).expect("attach answer");
                if byte[0] == b'\n' {
                    break;
                }
                answer.push(byte[0]);
            }
            let answer: Value = serde_json::from_slice(&answer).expect("attach answer json");
            assert_eq!(
                answer["ok"].as_bool(),
                Some(true),
                "the shared daemon refused the attach: {answer}"
            );
            // WVSCOPE: the daemon proves which build answers.
            assert_eq!(
                answer["build"].as_str(),
                Some(raydo_webview::build_id()),
                "the daemon must report this build: {answer}"
            );
        }
        stream
            .set_read_timeout(Some(Duration::from_secs(45)))
            .expect("read timeout");
        let read_half = stream.try_clone().expect("clone socket");
        let writer = Arc::new(Mutex::new(stream));
        let (blob_tx, blob_rx) = sync_channel::<Blob>(8);
        let blob_rx = Mutex::new(blob_rx);
        let pending = Arc::new(Mutex::new(HashMap::<String, SyncSender<Value>>::new()));
        let blob_waiters = Arc::new(Mutex::new(HashMap::<String, SyncSender<Blob>>::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::new(Mutex::new(Vec::new()));
        let intercept_files = Arc::new(Mutex::new(HashMap::new()));
        let js_responder: Arc<Mutex<Option<Box<dyn Fn(&Value) -> Value + Send>>>> =
            Arc::new(Mutex::new(None));
        let override_responder: Arc<Mutex<Option<Box<dyn Fn(&str) -> bool + Send>>>> =
            Arc::new(Mutex::new(None));
        let fail_intercepts = Arc::new(AtomicBool::new(false));
        let ignore_js_calls = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        {
            let pending = Arc::clone(&pending);
            let seen = Arc::clone(&seen);
            let events = Arc::clone(&events);
            let intercept_files = Arc::clone(&intercept_files);
            let js_responder = Arc::clone(&js_responder);
            let override_responder = Arc::clone(&override_responder);
            let fail_intercepts = Arc::clone(&fail_intercepts);
            let ignore_js_calls = Arc::clone(&ignore_js_calls);
            let closed = Arc::clone(&closed);
            let writer = Arc::clone(&writer);
            let blob_waiters = Arc::clone(&blob_waiters);
            std::thread::Builder::new()
                .name("wire-guest".into())
                .spawn(move || {
                    let mut reader = BufReader::new(read_half);
                    // WIRE.md §1: a BLOB follows the JSON response it belongs to,
                    // and the two are written back-to-back. Checking it here, on
                    // the thread that sees the stream, is the ordering assertion
                    // — with several `render`s in flight there is no per-caller
                    // "next blob".
                    let mut expect_blob_for: Option<String> = None;
                    loop {
                        match read_frame(&mut reader) {
                            Ok(Frame::Json(msg)) => {
                                let id = msg["id"].as_str().unwrap_or("").to_string();
                                if msg.get("op").is_some() && id.starts_with('h') {
                                    seen.lock().unwrap().push((id.clone(), msg.clone()));
                                    let op = msg["op"].as_str().unwrap_or("").to_string();
                                    // The provider answers host requests off its
                                    // reader thread, each on its own worker.
                                    if op == "req.intercept" || op == "nav.shouldOverride" {
                                        let writer = Arc::clone(&writer);
                                        let intercept_files = Arc::clone(&intercept_files);
                                        let fail_intercepts = Arc::clone(&fail_intercepts);
                                        let override_responder = Arc::clone(&override_responder);
                                        let id = id.clone();
                                        let msg = msg.clone();
                                        std::thread::spawn(move || {
                                            let answer = match op.as_str() {
                                                "req.intercept"
                                                    if fail_intercepts.load(Ordering::SeqCst) =>
                                                {
                                                    json!({"action": "fail", "reason": "net::ERR_ACCESS_DENIED"})
                                                }
                                                "req.intercept" => {
                                                    let url = msg["url"].as_str().unwrap_or("").to_string();
                                                    intercept_files
                                                        .lock()
                                                        .unwrap()
                                                        .get(&url)
                                                        .cloned()
                                                        .unwrap_or(json!({"action": "continue"}))
                                                }
                                                _ => {
                                                    let url = msg["url"].as_str().unwrap_or("");
                                                    let guard = override_responder.lock().unwrap();
                                                    let allow = guard.as_ref().is_none_or(|allow| allow(url));
                                                    json!({"allow": allow})
                                                }
                                            };
                                            let out = json!({"id": id, "ok": true, "result": answer});
                                            if let Ok(bytes) = raydo_webview::wire::encode_json(&out) {
                                                let mut w = writer.lock().unwrap();
                                                let _ = write_frame(&mut *w, &bytes);
                                            }
                                        });
                                        continue;
                                    }
                                    let answer = match op.as_str() {
                                        "js.call" if ignore_js_calls.load(Ordering::SeqCst) => {
                                            continue;
                                        }
                                        "js.call" => {
                                            let guard = js_responder.lock().unwrap();
                                            match guard.as_ref() {
                                                Some(respond) => respond(&msg),
                                                None => json!({"resultJson": "null"}),
                                            }
                                        }
                                        _ => json!({"resultJson": "null"}),
                                    };
                                    let out = json!({"id": id, "ok": true, "result": answer});
                                    if let Ok(bytes) = raydo_webview::wire::encode_json(&out) {
                                        let mut w = writer.lock().unwrap();
                                        let _ = write_frame(&mut *w, &bytes);
                                    }
                                    continue;
                                }
                                if id.is_empty() {
                                    events.lock().unwrap().push(msg.clone());
                                    continue; // event
                                }
                                expect_blob_for = Some(id.clone());
                                if let Some(tx) = pending.lock().unwrap().remove(&id) {
                                    let _ = tx.send(msg);
                                }
                            }
                            Ok(Frame::Blob(b)) => {
                                match expect_blob_for.take() {
                                    Some(id) => assert_eq!(
                                        id, b.id,
                                        "the blob must belong to the JSON before it (stream order)"
                                    ),
                                    None => panic!("a blob with no JSON response before it: {}", b.id),
                                }
                                match blob_waiters.lock().unwrap().remove(&b.id) {
                                    Some(tx) => {
                                        let _ = tx.send(b);
                                    }
                                    None => {
                                        let _ = blob_tx.try_send(b);
                                    }
                                }
                            }
                            Err(_) => {
                                closed.store(true, Ordering::SeqCst);
                                return;
                            }
                        }
                    }
                })
                .expect("reader thread");
        }
        Self {
            writer,
            pending,
            blobs: blob_rx,
            seen,
            events,
            intercept_files,
            js_responder,
            override_responder,
            fail_intercepts,
            ignore_js_calls,
            blob_waiters,
            next: AtomicU32::new(1),
            closed,
        }
    }

    fn send(&self, msg: &Value) -> std::io::Result<()> {
        let bytes = raydo_webview::wire::encode_json(msg).expect("encode");
        let mut w = self.writer.lock().unwrap();
        write_frame(&mut *w, &bytes)
    }

    fn pending_for(&self, id: &str) -> Receiver<Value> {
        let (tx, rx) = sync_channel(1);
        self.pending.lock().unwrap().insert(id.to_string(), tx);
        rx
    }

    /// One request → its `result`, or the `error` object (never a silent
    /// success).
    pub fn call(&self, op: &str, mut params: Value) -> Result<Value, Value> {
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        let id = format!("g{n}");
        params["id"] = json!(id);
        params["op"] = json!(op);
        let rx = self.pending_for(&id);
        self.send(&params).expect("send request");
        let answer = rx
            .recv_timeout(Duration::from_secs(45))
            .unwrap_or_else(|e| panic!("{op}: no answer ({e})"));
        if answer["ok"].as_bool().unwrap_or(false) {
            Ok(answer["result"].clone())
        } else {
            Err(answer["error"].clone())
        }
    }

    /// `hello` (WIRE.md §4.1).
    pub fn hello(&self) -> Value {
        self.call(
            "hello",
            json!({"proto": 2, "client": "raydo-webview-test/0"}),
        )
        .expect("hello")
    }

    /// `render` (JSON result, then the PNG blob, in that order).
    pub fn render(&self, view: i64) -> (Value, Blob) {
        let n = self.next.fetch_add(1, Ordering::SeqCst);
        let id = format!("g{n}");
        let rx = self.pending_for(&id);
        let (blob_tx, blob_rx) = sync_channel::<Blob>(1);
        self.blob_waiters
            .lock()
            .unwrap()
            .insert(id.clone(), blob_tx);
        self.send(&json!({"id": id, "op": "render", "view": view, "format": "png"}))
            .expect("send render");
        let answer = rx
            .recv_timeout(Duration::from_secs(45))
            .expect("render json");
        assert_eq!(
            answer["ok"].as_bool(),
            Some(true),
            "render failed: {}",
            answer["error"]
        );
        // This request's own blob, by id: two pulls in flight on one connection
        // are answered out of order and only the id says which is which. The
        // ordering check (JSON then its BLOB) is on the reader thread.
        let blob = blob_rx
            .recv_timeout(Duration::from_secs(45))
            .expect("render blob");
        assert_eq!(blob.id, id, "the blob must belong to this request");
        (answer["result"].clone(), blob)
    }

    /// Close the connection the way the provider does at session end: shut the
    /// socket down (both directions), so the peer sees EOF and the reader thread
    /// exits. A plain `drop` is not enough in a test: the reader thread's own
    /// dup of the fd keeps the socket end open.
    pub fn close(&self) {
        if let Ok(s) = self.writer.lock() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    pub fn seen(&self) -> Vec<(String, Value)> {
        self.seen.lock().unwrap().clone()
    }

    pub fn set_intercept_file(&self, url: &str, answer: Value) {
        self.intercept_files.lock().unwrap().insert(url.to_string(), answer);
    }

    pub fn set_js_responder<F>(&self, respond: F)
    where
        F: Fn(&Value) -> Value + Send + 'static,
    {
        *self.js_responder.lock().unwrap() = Some(Box::new(respond));
    }

    /// Answer `nav.shouldOverride`: `false` means the app overrides the URL.
    pub fn set_override_responder<F>(&self, allow: F)
    where
        F: Fn(&str) -> bool + Send + 'static,
    {
        *self.override_responder.lock().unwrap() = Some(Box::new(allow));
    }

    pub fn events(&self) -> Vec<Value> {
        self.events.lock().unwrap().clone()
    }

    pub fn wait_event(&self, name: &str, timeout: Duration) -> Option<Value> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(found) = self
                .events
                .lock()
                .unwrap()
                .iter()
                .find(|e| e["event"].as_str() == Some(name))
                .cloned()
            {
                return Some(found);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn set_fail_intercepts(&self, fail: bool) {
        self.fail_intercepts.store(fail, Ordering::SeqCst);
    }

    pub fn set_ignore_js_calls(&self, ignore: bool) {
        self.ignore_js_calls.store(ignore, Ordering::SeqCst);
    }
}

/// PNG magic: a frame that is not a PNG must never be reported as one.
pub fn assert_png(bytes: &[u8]) {
    assert!(
        bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        "expected a PNG frame, got {} bytes starting {:?}",
        bytes.len(),
        &bytes[..bytes.len().min(8)]
    );
}
