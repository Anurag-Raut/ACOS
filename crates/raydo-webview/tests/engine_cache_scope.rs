//! W0: Empirical probe of per-Session cache scope, persistence, and eviction
//! in the pinned `chrome-headless-shell` engine.
//!
//! Starts one private `Browser` (bwrap-sandboxed, matching the broker) with two
//! isolated `BrowserContexts` (Session A with pre-existing sibling views A1/A2
//! plus cross-site sibling A3, Session B with view B1), backed by a local
//! loopback HTTP server that counts every request per resource path and records
//! conditional headers.
//!
//! Never uses `Network.setCacheDisabled(true)` or `Page.reload(ignoreCache:true)`.
//!
//! Run:
//! ```text
//! RAYDO_WEBVIEW_TEST=1 tools/art-runtime/run-exclusive.sh --task v0100-wv -- \
//!   tools/guard/guarded.sh --mem 12G --time 1800 -- \
//!   cargo test --release -p raydo-webview --test engine_cache_scope -- --nocapture --test-threads=1
//! ```

mod common;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use raydo_webview::broker::{Broker, BrokerConfig, Browser, PopupState};
use raydo_webview::cdp::QueueItem;
use raydo_webview::engine::EngineCache;
use raydo_webview::server::{serve_shared, ServerHandle, SharedConfig};
use raydo_webview::{View, Viewport};
use common::{assert_png, WireGuest};
use serde_json::{json, Value};

const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const JS_MARKER: &str = "RAYDO_W0_MARKER_JS_918273";
const CSS_MARKER: &str = "RAYDO_W0_MARKER_CSS_918273";
const SVG_MARKER: &str = "RAYDO_W0_MARKER_SVG_918273";
const DATA_MARKER: &str = "RAYDO_W0_MARKER_DATA_918273";
const DOC_MARKER: &str = "RAYDO_W0_MARKER_DOC_918273";
const DISK_MARKER: &str = "RAYDO_W0_MARKER_DISK_32K_918273";
const CROSS_MARKER: &str = "RAYDO_W0_MARKER_CROSS_918273";
const W1_SLOW_MARKER: &str = "RAYDO_W1_SLOW_JS_918273";
const VIEW_WIDTH: u32 = 1080;
const VIEW_HEIGHT: u32 = 2400;
const VIEW_DENSITY: f64 = 2.625;
const RES_PATHS: [&str; 4] = [
    "/res/shared.js",
    "/res/shared.css",
    "/res/shared.svg",
    "/res/data.txt",
];

#[derive(Debug, Clone, Default)]
struct ServerState {
    counts: BTreeMap<String, usize>,
    conditional: BTreeMap<String, usize>,
    requests: Vec<ReqRecord>,
}

#[derive(Debug, Clone)]
struct ReqRecord {
    path: String,
    raw_target: String,
    referer: String,
    if_none_match: String,
    if_modified_since: String,
    cookie: String,
}

impl ServerState {
    fn count(&self, path: &str) -> usize {
        self.counts.get(path).copied().unwrap_or(0)
    }

    fn snapshot(&self) -> Value {
        let reqs: Vec<Value> = self
            .requests
            .iter()
            .map(|r| {
                json!({
                    "path": r.path,
                    "rawTarget": r.raw_target,
                    "referer": r.referer,
                    "ifNoneMatch": r.if_none_match,
                    "ifModifiedSince": r.if_modified_since,
                    "hasCookie": !r.cookie.is_empty(),
                })
            })
            .collect();
        json!({
            "counts": self.counts,
            "conditional": self.conditional,
            "totalRequests": self.requests.len(),
            "requests": reqs,
        })
    }
}

#[derive(Default)]
struct HoldState {
    hold: bool,
    waiting: bool,
    released: bool,
}

/// One-shot server-side hold for `/res/w1-slow.js`: the W1 serialization probe
/// starts a navigation whose subresource blocks here, then checks that
/// `view.clearCache` waits for that load to settle.
#[derive(Default)]
struct HoldGate {
    state: Mutex<HoldState>,
    cv: Condvar,
}

impl HoldGate {
    fn hold(&self) {
        let mut g = self.state.lock().expect("hold gate");
        g.hold = true;
        g.released = false;
        g.waiting = false;
    }

    fn release(&self) {
        let mut g = self.state.lock().expect("hold gate");
        g.hold = false;
        g.released = true;
        self.cv.notify_all();
    }

    fn wait_if_held(&self) {
        let mut g = self.state.lock().expect("hold gate");
        if !g.hold {
            return;
        }
        g.waiting = true;
        self.cv.notify_all();
        let deadline = Instant::now() + Duration::from_secs(30);
        while g.hold && !g.released && Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            let (next, _) = self
                .cv
                .wait_timeout(g, left.min(Duration::from_millis(100)))
                .expect("hold gate wait");
            g = next;
        }
        g.waiting = false;
    }

    fn wait_until_waiting(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut g = self.state.lock().expect("hold gate");
        while !g.waiting {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            let (next, _) = self
                .cv
                .wait_timeout(g, left)
                .expect("hold gate wait");
            g = next;
        }
        true
    }
}

struct TestServer {
    port: u16,
    state: Arc<Mutex<ServerState>>,
    gate: Arc<HoldGate>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        listener.set_nonblocking(true).expect("nonblocking");
        let state = Arc::new(Mutex::new(ServerState::default()));
        let gate = Arc::new(HoldGate::default());
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::clone(&state);
        let sg = Arc::clone(&gate);
        let sp = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !sp.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let st_conn = Arc::clone(&st);
                        let gate_conn = Arc::clone(&sg);
                        thread::spawn(move || handle_conn(stream, st_conn, gate_conn));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            port,
            state,
            gate,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn localhost_url(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }

    fn state(&self) -> ServerState {
        self.state.lock().expect("server state").clone()
    }

    fn hold_slow(&self) {
        self.gate.hold();
    }

    fn release_slow(&self) {
        self.gate.release();
    }

    fn wait_slow_waiting(&self, timeout: Duration) -> bool {
        self.gate.wait_until_waiting(timeout)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.gate.release();
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, state: Arc<Mutex<ServerState>>, gate: Arc<HoldGate>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));

    loop {
        let mut request_line = String::new();
        match reader.read_line(&mut request_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = request_line.trim_end_matches(&['\r', '\n'][..]);
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let _method = parts.next().unwrap_or("GET");
        let raw_target = parts.next().unwrap_or("/").to_string();
        let path = raw_target.split('?').next().unwrap_or("/").to_string();

        let mut referer = String::new();
        let mut if_none_match = String::new();
        let mut if_modified_since = String::new();
        let mut cookie = String::new();
        let mut host = String::new();
        let mut connection_close = false;
        loop {
            let mut h = String::new();
            match reader.read_line(&mut h) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let h = h.trim_end_matches(&['\r', '\n'][..]);
            if h.is_empty() {
                break;
            }
            if let Some((k, v)) = h.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                let val = v.trim().to_string();
                match kl.as_str() {
                    "host" => host = val,
                    "referer" => referer = val,
                    "if-none-match" => if_none_match = val,
                    "if-modified-since" => if_modified_since = val,
                    "cookie" => cookie = val,
                    "connection" if val.eq_ignore_ascii_case("close") => connection_close = true,
                    _ => {}
                }
            }
        }

        {
            let mut s = state.lock().expect("server state");
            *s.counts.entry(path.clone()).or_insert(0) += 1;
            if !if_none_match.is_empty() || !if_modified_since.is_empty() {
                *s.conditional.entry(path.clone()).or_insert(0) += 1;
            }
            s.requests.push(ReqRecord {
                path: path.clone(),
                raw_target: raw_target.clone(),
                referer,
                if_none_match,
                if_modified_since,
                cookie,
            });
        }

        let (content_type, cache_control, etag, body): (&str, &str, Option<&str>, Vec<u8>) =
            match path.as_str() {
                "/page" => {
                    let html = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>cache-probe</title>
<link rel="stylesheet" href="/res/shared.css">
<script src="/res/shared.js"></script>
</head>
<body>
<div id="out">loading</div>
<img id="im" src="/res/shared.svg" alt="probe">
<script>
window.__probeDone = false;
window.__probeResult = {};
(async () => {
  try {
    const r = await fetch('/res/data.txt');
    const txt = await r.text();
    const img = document.getElementById('im');
    if (!img.complete) {
      await new Promise((res) => { img.onload = res; img.onerror = res; });
    }
    const cs = getComputedStyle(document.body).getPropertyValue('--raydo-css').trim();
    window.__probeResult = {
      js: window.__jsMarker || null,
      css: cs || null,
      imgOk: img.complete && img.naturalWidth > 0,
      dataPrefix: txt.slice(0, 26),
      status: r.status,
      cookies: document.cookie,
      ls: localStorage.getItem('raydo_ls'),
    };
  } catch (e) {
    window.__probeResult = { error: String(e) };
  } finally {
    window.__probeDone = true;
  }
})();
</script>
</body>
</html>"#;
                    (
                        "text/html; charset=utf-8",
                        "no-store",
                        None,
                        html.as_bytes().to_vec(),
                    )
                }
                "/cross-page" => {
                    let html = format!(
                        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>cross-origin-probe</title>
<script src="/res/cross.js"></script>
</head>
<body>
<img id="cim" src="/res/cross.svg" alt="cross">
<script>
window.__probeDone = false;
(async () => {{
  const img = document.getElementById('cim');
  if (!img.complete) await new Promise(r => {{ img.onload = r; img.onerror = r; }});
  window.__probeResult = {{ host: location.host, crossJs: window.__crossMarker || null, imgOk: img.naturalWidth > 0 }};
  window.__probeDone = true;
}})();
</script>
</body>
</html>"#
                    );
                    let _ = &host;
                    (
                        "text/html; charset=utf-8",
                        "no-store",
                        None,
                        html.into_bytes(),
                    )
                }
                "/res/cross.js" => {
                    let mut js = format!("window.__crossMarker = \"{CROSS_MARKER}\";\n/* ");
                    js.push_str(&"X".repeat(2048));
                    js.push_str(" */\n");
                    (
                        "application/javascript",
                        "public, max-age=3600",
                        Some("\"cross-js-v1\""),
                        js.into_bytes(),
                    )
                }
                "/res/cross.svg" => {
                    let svg = format!(
                        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><!-- {CROSS_MARKER} {} --><rect width=\"16\" height=\"16\" fill=\"#0055aa\"/></svg>",
                        "X".repeat(1024)
                    );
                    (
                        "image/svg+xml",
                        "public, max-age=3600",
                        Some("\"cross-svg-v1\""),
                        svg.into_bytes(),
                    )
                }
                "/res/shared.js" => {
                    let mut js = format!("window.__jsMarker = \"{JS_MARKER}\";\n/* ");
                    js.push_str(&"J".repeat(4096));
                    js.push_str(" */\n");
                    (
                        "application/javascript",
                        "public, max-age=3600",
                        Some("\"js-v1\""),
                        js.into_bytes(),
                    )
                }
                "/res/shared.css" => {
                    let mut css = format!("/* {CSS_MARKER} ");
                    css.push_str(&"C".repeat(4096));
                    css.push_str(" */\nbody { --raydo-css: 42; }\n");
                    (
                        "text/css",
                        "public, max-age=3600",
                        Some("\"css-v1\""),
                        css.into_bytes(),
                    )
                }
                "/res/shared.svg" => {
                    let svg = format!(
                        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><!-- {SVG_MARKER} {} --><rect width=\"16\" height=\"16\" fill=\"#00aa55\"/></svg>",
                        "S".repeat(2048)
                    );
                    (
                        "image/svg+xml",
                        "public, max-age=3600",
                        Some("\"svg-v1\""),
                        svg.into_bytes(),
                    )
                }
                "/res/data.txt" => {
                    let body = format!("{DATA_MARKER}:{}", "D".repeat(4096));
                    (
                        "text/plain",
                        "public, max-age=3600",
                        Some("\"data-v1\""),
                        body.into_bytes(),
                    )
                }
                "/cached-doc" => {
                    let html = format!(
                        "<!doctype html><title>cached-doc</title><body>{DOC_MARKER} {}</body>",
                        "H".repeat(4096)
                    );
                    (
                        "text/html; charset=utf-8",
                        "public, max-age=3600",
                        Some("\"doc-v1\""),
                        html.into_bytes(),
                    )
                }
                "/res/disk-probe.bin" => {
                    let body = format!("{DISK_MARKER}:{}", "B".repeat(32 * 1024));
                    (
                        "application/octet-stream",
                        "public, max-age=3600",
                        Some("\"disk-v1\""),
                        body.into_bytes(),
                    )
                }
                "/hist-1" => (
                    "text/html; charset=utf-8",
                    "no-store",
                    None,
                    b"<!doctype html><title>hist-1</title><body>hist-1</body>".to_vec(),
                ),
                "/hist-2" => (
                    "text/html; charset=utf-8",
                    "no-store",
                    None,
                    b"<!doctype html><title>hist-2</title><body>hist-2</body>".to_vec(),
                ),
                "/w1-slow-page" => {
                    let html = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>w1-slow-page</title>
<script src="/res/w1-slow.js"></script>
</head>
<body><div id="slow">w1 slow page</div></body>
</html>"#;
                    (
                        "text/html; charset=utf-8",
                        "no-store",
                        None,
                        html.as_bytes().to_vec(),
                    )
                }
                "/res/w1-slow.js" => {
                    let mut js = format!("window.__w1SlowMarker = \"{W1_SLOW_MARKER}\";\n/* ");
                    js.push_str(&"W".repeat(2048));
                    js.push_str(" */\n");
                    (
                        "application/javascript",
                        "public, max-age=3600",
                        Some("\"w1-slow-v1\""),
                        js.into_bytes(),
                    )
                }
                "/favicon.ico" => ("image/x-icon", "no-store", None, Vec::new()),
                _ => ("text/plain", "no-store", None, b"not found".to_vec()),
            };

        let status = if path == "/favicon.ico" {
            "204 No Content"
        } else if matches!(
            path.as_str(),
            "/page"
                | "/cross-page"
                | "/res/cross.js"
                | "/res/cross.svg"
                | "/res/shared.js"
                | "/res/shared.css"
                | "/res/shared.svg"
                | "/res/data.txt"
                | "/cached-doc"
                | "/res/disk-probe.bin"
                | "/hist-1"
                | "/hist-2"
                | "/w1-slow-page"
                | "/res/w1-slow.js"
        ) {
            "200 OK"
        } else {
            "404 Not Found"
        };

        if path == "/res/w1-slow.js" {
            gate.wait_if_held();
        }

        let mut resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nCache-Control: {cache_control}\r\nAccess-Control-Allow-Origin: *\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(tag) = etag {
            resp.push_str(&format!("ETag: {tag}\r\n"));
        }
        if connection_close {
            resp.push_str("Connection: close\r\n");
        }
        resp.push_str("\r\n");
        if stream.write_all(resp.as_bytes()).is_err() {
            break;
        }
        if !body.is_empty() && stream.write_all(&body).is_err() {
            break;
        }
        let _ = stream.flush();
        if connection_close {
            break;
        }
    }
}

struct Target<'a> {
    browser: &'a Browser,
    target_id: String,
    session_id: String,
}

impl<'a> Target<'a> {
    fn create(browser: &'a Browser, context_id: Option<&str>) -> Self {
        let mut params = json!({"url": "about:blank"});
        if let Some(ctx) = context_id {
            params["browserContextId"] = json!(ctx);
        }
        let created = browser
            .cdp
            .call("Target.createTarget", params, None, CALL_TIMEOUT)
            .expect("Target.createTarget");
        let target_id = created["targetId"].as_str().expect("targetId").to_string();
        let attached = browser
            .cdp
            .call(
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
                None,
                CALL_TIMEOUT,
            )
            .expect("Target.attachToTarget");
        let session_id = attached["sessionId"]
            .as_str()
            .expect("sessionId")
            .to_string();
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Network.enable", json!({})),
        ] {
            browser
                .cdp
                .call(method, params, Some(&session_id), CALL_TIMEOUT)
                .unwrap_or_else(|e| panic!("{method}: {e}"));
        }
        Self {
            browser,
            target_id,
            session_id,
        }
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.browser
            .cdp
            .call(method, params, Some(&self.session_id), CALL_TIMEOUT)
            .unwrap_or_else(|e| panic!("{method} on {}: {e}", self.session_id))
    }

    fn eval(&self, expression: &str) -> Value {
        let r = self.call(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "awaitPromise": true,
                "returnByValue": true,
            }),
        );
        if let Some(exc) = r.get("exceptionDetails") {
            panic!("JS exception in `{expression}`: {exc}");
        }
        r.pointer("/result/value").cloned().unwrap_or(Value::Null)
    }

    fn drain_network_responses(&self) -> Vec<Value> {
        let q = self.browser.cdp.queue(&self.session_id);
        let mut out = Vec::new();
        for item in q.drain_items() {
            if let QueueItem::Event(ev) = item {
                if ev.get("method").and_then(Value::as_str) == Some("Network.responseReceived") {
                    if let Some(resp) = ev.pointer("/params/response") {
                        let url = resp["url"].as_str().unwrap_or("");
                        if url.contains("/res/") || url.contains("/cached-doc") {
                            out.push(json!({
                                "url": url,
                                "status": resp["status"],
                                "fromDiskCache": resp["fromDiskCache"],
                                "fromServiceWorker": resp["fromServiceWorker"],
                                "fromPrefetchCache": resp["fromPrefetchCache"],
                                "encodedDataLength": resp["encodedDataLength"],
                            }));
                        }
                    }
                }
            }
        }
        out
    }

    fn navigate_and_wait(&self, url: &str) -> Vec<Value> {
        let _ = self.drain_network_responses();
        self.call("Page.navigate", json!({"url": url}));
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let ready = self.eval("document.readyState === 'complete'");
            if ready.as_bool() == Some(true) {
                break;
            }
            if Instant::now() >= deadline {
                panic!("timeout waiting for readyState on {url}");
            }
            thread::sleep(Duration::from_millis(25));
        }
        thread::sleep(Duration::from_millis(50));
        self.drain_network_responses()
    }

    fn load_probe_page(&self, url: &str) -> (Value, Vec<Value>) {
        let _ = self.drain_network_responses();
        self.call("Page.navigate", json!({"url": url}));
        let deadline = Instant::now() + CALL_TIMEOUT;
        loop {
            let done = self.eval("window.__probeDone === true");
            if done.as_bool() == Some(true) {
                break;
            }
            if Instant::now() >= deadline {
                panic!("timeout waiting for __probeDone on {url}");
            }
            thread::sleep(Duration::from_millis(25));
        }
        let result = self.eval("window.__probeResult");
        thread::sleep(Duration::from_millis(50));
        let net = self.drain_network_responses();
        (result, net)
    }

    fn run_in_doc_probes(&self, server: &TestServer) -> Value {
        let s0 = server.state();
        let fetch_res = self.eval(
            "(async () => { const r = await fetch('/res/data.txt'); return { status: r.status, len: (await r.text()).length }; })()",
        );
        let s1 = server.state();
        let img_res = self.eval(
            "(async () => { const im = new Image(); im.src = '/res/shared.svg'; await new Promise(r => { im.onload = r; im.onerror = r; }); return im.naturalWidth; })()",
        );
        let s2 = server.state();
        let script_res = self.eval(
            "(async () => { const prev = window.__jsMarker; window.__jsMarker = 'reset'; const sc = document.createElement('script'); sc.src = '/res/shared.js'; const ok = await new Promise(r => { sc.onload = () => r(true); sc.onerror = () => r(false); document.head.appendChild(sc); }); return { ok, prev, after: window.__jsMarker || null }; })()",
        );
        let s3 = server.state();
        let css_res = self.eval(
            "(async () => { const l = document.createElement('link'); l.rel = 'stylesheet'; l.href = '/res/shared.css'; return await new Promise(r => { l.onload = () => r(true); l.onerror = () => r(false); document.head.appendChild(l); }); })()",
        );
        let s4 = server.state();
        json!({
            "fetch": {"result": fetch_res, "delta": delta(&s0, &s1, &["/res/data.txt"])},
            "img": {"naturalWidth": img_res, "delta": delta(&s1, &s2, &["/res/shared.svg"])},
            "script": {"result": script_res, "delta": delta(&s2, &s3, &["/res/shared.js"])},
            "css": {"ok": css_res, "delta": delta(&s3, &s4, &["/res/shared.css"])},
        })
    }

    fn close(self) {
        let _ = self.browser.cdp.call(
            "Target.closeTarget",
            json!({"targetId": self.target_id}),
            None,
            Duration::from_secs(5),
        );
    }
}

fn delta(before: &ServerState, after: &ServerState, paths: &[&str]) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for p in paths {
        out.insert(
            (*p).to_string(),
            after.count(p).saturating_sub(before.count(p)),
        );
    }
    out
}

fn scan_profile_dir(root: &Path, markers: &[&str]) -> Value {
    let mut file_count = 0usize;
    let mut total_bytes = 0u64;
    let mut cache_like_paths = Vec::new();
    let mut marker_hits: BTreeMap<String, Vec<String>> = BTreeMap::new();

    fn walk(
        dir: &Path,
        base: &Path,
        markers: &[&str],
        file_count: &mut usize,
        total_bytes: &mut u64,
        cache_like_paths: &mut Vec<String>,
        marker_hits: &mut BTreeMap<String, Vec<String>>,
    ) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .to_string();
            let lower = rel.to_ascii_lowercase();
            if lower.contains("cache") || lower.contains("http") || lower.contains("index") {
                if cache_like_paths.len() < 120 {
                    cache_like_paths.push(rel.clone());
                }
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                walk(
                    &p,
                    base,
                    markers,
                    file_count,
                    total_bytes,
                    cache_like_paths,
                    marker_hits,
                );
            } else if meta.is_file() {
                *file_count += 1;
                *total_bytes += meta.len();
                if meta.len() <= 16 * 1024 * 1024 {
                    if let Ok(bytes) = std::fs::read(&p) {
                        for m in markers {
                            let mb = m.as_bytes();
                            if bytes.windows(mb.len()).any(|w| w == mb) {
                                marker_hits
                                    .entry((*m).to_string())
                                    .or_default()
                                    .push(rel.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    walk(
        root,
        root,
        markers,
        &mut file_count,
        &mut total_bytes,
        &mut cache_like_paths,
        &mut marker_hits,
    );
    cache_like_paths.sort();
    json!({
        "root": root.display().to_string(),
        "fileCount": file_count,
        "totalBytes": total_bytes,
        "cacheLikePaths": cache_like_paths,
        "markerHits": marker_hits,
    })
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("RAYDO_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("raydo-w0-{}", std::process::id())));
    let dir = base.join(format!("w0-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn spawn_private_browser(root: &Path) -> Arc<Browser> {
    let cache = EngineCache::default_cache();
    let mut cfg = BrokerConfig::new(cache);
    cfg.run_root = root.join("run");
    cfg.sandbox = true;
    Browser::spawn(&cfg, 1).expect("spawn private browser")
}

fn write_evidence(name: &str, report: &Value) {
    if let Ok(out_path) = std::env::var("RAYDO_W0_REPORT_DIR") {
        let dir = PathBuf::from(out_path);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(name), serde_json::to_string_pretty(report).unwrap());
    }
}

#[test]
fn engine_cache_scope_and_eviction_probe() {
    if raydo_test_support::require_prereq(
        std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1"),
        "engine_cache_scope_and_eviction_probe",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }

    let root = scratch("contexts");
    let server = TestServer::start();
    let browser = spawn_private_browser(&root);
    let profile_path = browser.profile_dir.path().to_path_buf();

    let markers = [
        JS_MARKER,
        CSS_MARKER,
        SVG_MARKER,
        DATA_MARKER,
        DOC_MARKER,
        DISK_MARKER,
        CROSS_MARKER,
    ];
    let res_paths = [
        "/res/shared.js",
        "/res/shared.css",
        "/res/shared.svg",
        "/res/data.txt",
    ];
    let cross_paths = ["/res/cross.js", "/res/cross.svg"];

    let profile_initial = scan_profile_dir(&profile_path, &markers);

    // Two isolated BrowserContexts (Session A and Session B).
    let ctx_a = browser.create_context().expect("create ctx_a");
    let ctx_b = browser.create_context().expect("create ctx_b");
    assert_ne!(ctx_a, ctx_b);

    // Pre-existing sibling views A1/A2 (same-origin) and A3 (cross-site localhost)
    // in Session A, and B1 in Session B.
    let a1 = Target::create(&browser, Some(&ctx_a));
    let a2 = Target::create(&browser, Some(&ctx_a));
    let a3 = Target::create(&browser, Some(&ctx_a));
    let b1 = Target::create(&browser, Some(&ctx_b));

    let can_clear = a1.call("Network.canClearBrowserCache", json!({}));

    // Seed Session A and Session B cookies & history.
    a1.navigate_and_wait(&server.url("/hist-1"));
    a1.navigate_and_wait(&server.url("/hist-2"));
    browser
        .cdp
        .call(
            "Storage.setCookies",
            json!({
                "browserContextId": ctx_a,
                "cookies": [
                    {
                        "name": "raydo_persist",
                        "value": "a_persist_val",
                        "url": server.url("/"),
                        "expires": 2000000000.0
                    },
                    {
                        "name": "raydo_sess",
                        "value": "a_sess_val",
                        "url": server.url("/")
                    }
                ]
            }),
            None,
            CALL_TIMEOUT,
        )
        .expect("set ctx_a cookies");
    browser
        .cdp
        .call(
            "Storage.setCookies",
            json!({
                "browserContextId": ctx_b,
                "cookies": [
                    {
                        "name": "raydo_persist",
                        "value": "b_persist_val",
                        "url": server.url("/"),
                        "expires": 2000000000.0
                    }
                ]
            }),
            None,
            CALL_TIMEOUT,
        )
        .expect("set ctx_b cookies");

    // 1. Cold load in A1 and A3 (cross-site localhost in same Session A).
    let s0 = server.state();
    let (res_a1_cold, net_a1_cold) = a1.load_probe_page(&server.url("/page?v=a1-cold"));
    a1.eval("localStorage.setItem('raydo_ls', 'keep_a_ls'); window.__a1Token = 'a1-alive';");
    let _ = a1.navigate_and_wait(&server.url("/cached-doc"));
    let _ = a1.eval(
        "fetch('/res/disk-probe.bin').then(r => r.arrayBuffer()).then(b => b.byteLength)",
    );
    let (_res_a3_cold, _) = a3.load_probe_page(&server.localhost_url("/cross-page?v=a3-cold"));
    let s1 = server.state();
    let delta_a1_cold = delta(
        &s0,
        &s1,
        &[
            "/res/shared.js",
            "/res/shared.css",
            "/res/shared.svg",
            "/res/data.txt",
            "/cached-doc",
            "/res/disk-probe.bin",
            "/res/cross.js",
            "/res/cross.svg",
        ],
    );

    // 2. Warm hits on A1, A1 cached-doc, sibling A2, cross-site sibling A3.
    let (res_a1_warm, net_a1_warm) = a1.load_probe_page(&server.url("/page?v=a1-warm"));
    let s2 = server.state();
    let delta_a1_warm = delta(&s1, &s2, &res_paths);
    let _ = a1.navigate_and_wait(&server.url("/cached-doc"));
    let s2_doc = server.state();
    let delta_a1_doc_warm = delta(&s2, &s2_doc, &["/cached-doc"]);

    let (res_a2_warm, net_a2_warm) = a2.load_probe_page(&server.url("/page?v=a2-warm"));
    a2.eval("window.__a2DocToken = 'a2-alive';");
    let s3 = server.state();
    let delta_a2_warm = delta(&s2_doc, &s3, &res_paths);

    // Negative control: in-doc probes on A2 BEFORE clearBrowserCache MUST hit cache (0 server hits).
    let a2_indoc_before_clear = a2.run_in_doc_probes(&server);

    let s3_cross = server.state();
    let (_res_a3_warm, _) = a3.load_probe_page(&server.localhost_url("/cross-page?v=a3-warm"));
    let s3_cross_after = server.state();
    let delta_a3_warm = delta(&s3_cross, &s3_cross_after, &cross_paths);

    // 3. Cold + warm in Session B (must NOT reuse Session A's cache).
    let (res_b1_cold, net_b1_cold) = b1.load_probe_page(&server.url("/page?v=b1-cold"));
    b1.eval("localStorage.setItem('raydo_ls', 'keep_b_ls');");
    let s4 = server.state();
    let delta_b1_cold = delta(&s3_cross_after, &s4, &res_paths);

    let (res_b1_warm, net_b1_warm) = b1.load_probe_page(&server.url("/page?v=b1-warm"));
    let s5 = server.state();
    let delta_b1_warm = delta(&s4, &s5, &res_paths);

    // Verify BrowserContexts wrote ZERO cache entries to disk.
    thread::sleep(Duration::from_millis(500));
    let profile_after_warm_contexts = scan_profile_dir(&profile_path, &markers);

    let hist_before = a1.call("Page.getNavigationHistory", json!({}));
    let hist_entries_before = hist_before["entries"].as_array().cloned().unwrap_or_default();

    // 4. First eviction: test FULL NAVIGATION refetch on A1, sibling A2, cross-site A3, cached-doc, and Session B retention.
    let clear_reply_1 = a1.call("Network.clearBrowserCache", json!({}));
    thread::sleep(Duration::from_millis(200));

    let s6_0 = server.state();
    let (_res_a1_nav1, net_a1_nav1) = a1.load_probe_page(&server.url("/page?v=a1-after-clear-1"));
    let s6_1 = server.state();
    let delta_a1_nav_after_clear_1 = delta(&s6_0, &s6_1, &res_paths);

    let _ = a1.navigate_and_wait(&server.url("/cached-doc"));
    let s6_doc = server.state();
    let delta_a1_doc_after_clear_1 = delta(&s6_1, &s6_doc, &["/cached-doc"]);

    // Cross-site sibling A3 (separate origin / process) MUST refetch.
    let (_res_a3_after, _) = a3.load_probe_page(&server.localhost_url("/cross-page?v=a3-after-1"));
    let s6_a3 = server.state();
    let delta_a3_nav_after_clear_1 = delta(&s6_doc, &s6_a3, &cross_paths);

    // Session B MUST retain hits after Session A clearBrowserCache.
    let (_res_b1_after1, net_b1_after1) =
        b1.load_probe_page(&server.url("/page?v=b1-after-a-clear-1"));
    let s6_b1 = server.state();
    let delta_b1_nav_after_clear_1 = delta(&s6_a3, &s6_b1, &res_paths);

    // 5. Second eviction: test pre-existing live sibling A2 IN-DOCUMENT probes WITHOUT navigating away.
    // Re-warm A2 first via navigation so Blink MemoryCache is populated too.
    let (_res_a2_rewarm, _) = a2.load_probe_page(&server.url("/page?v=a2-rewarm"));
    a2.eval("window.__a2DocToken = 'a2-alive';");
    let _clear_reply_2 = a1.call("Network.clearBrowserCache", json!({}));
    thread::sleep(Duration::from_millis(200));

    let a2_token_before = a2.eval("window.__a2DocToken || null");
    let a2_indoc_after_clear = a2.run_in_doc_probes(&server);
    let a2_token_after = a2.eval("window.__a2DocToken || null");

    // 6. Third eviction: test pre-existing sibling A2 FULL NAVIGATION directly after clear (no prior re-warm).
    let _clear_reply_3 = a1.call("Network.clearBrowserCache", json!({}));
    thread::sleep(Duration::from_millis(200));
    let s7_0 = server.state();
    let (_res_a2_nav3, net_a2_nav3) = a2.load_probe_page(&server.url("/page?v=a2-after-clear-3"));
    let s7_1 = server.state();
    let delta_a2_nav_after_clear_3 = delta(&s7_0, &s7_1, &res_paths);
    let (_res_b1_after3, _) = b1.load_probe_page(&server.url("/page?v=b1-after-a-clear-3"));
    let s7_b1 = server.state();
    let delta_b1_nav_after_clear_3 = delta(&s7_1, &s7_b1, &res_paths);

    // 7. Preservation checks.
    let cookies_a_after = browser
        .cdp
        .call(
            "Storage.getCookies",
            json!({"browserContextId": ctx_a}),
            None,
            CALL_TIMEOUT,
        )
        .expect("get ctx_a cookies");
    let cookies_b_after = browser
        .cdp
        .call(
            "Storage.getCookies",
            json!({"browserContextId": ctx_b}),
            None,
            CALL_TIMEOUT,
        )
        .expect("get ctx_b cookies");
    let ls_a_after = a1.eval("localStorage.getItem('raydo_ls')");
    let ls_b_after = b1.eval("localStorage.getItem('raydo_ls')");
    let hist_after = a1.call("Page.getNavigationHistory", json!({}));
    let hist_entries_after = hist_after["entries"].as_array().cloned().unwrap_or_default();

    let prior_history_preserved = hist_entries_after.len() >= hist_entries_before.len()
        && hist_entries_before
            .iter()
            .zip(hist_entries_after.iter())
            .all(|(b, a)| b["url"] == a["url"] && b["title"] == a["title"]);

    let report = json!({
        "engine": browser.version,
        "canClearBrowserCache": can_clear,
        "clearBrowserCacheReply1": clear_reply_1,
        "profileInitial": profile_initial,
        "profileAfterWarmContexts": profile_after_warm_contexts,
        "warm": {
            "a1Cold": delta_a1_cold,
            "a1Warm": delta_a1_warm,
            "a1DocWarm": delta_a1_doc_warm,
            "a2Warm": delta_a2_warm,
            "a2InDocBeforeClear": a2_indoc_before_clear,
            "a3Warm": delta_a3_warm,
            "b1Cold": delta_b1_cold,
            "b1Warm": delta_b1_warm,
            "a1ColdResult": res_a1_cold,
            "a1WarmResult": res_a1_warm,
            "a2WarmResult": res_a2_warm,
            "b1ColdResult": res_b1_cold,
            "b1WarmResult": res_b1_warm,
            "netA1Cold": net_a1_cold,
            "netA1Warm": net_a1_warm,
            "netA2Warm": net_a2_warm,
            "netB1Cold": net_b1_cold,
            "netB1Warm": net_b1_warm,
        },
        "eviction1Nav": {
            "a1NavDelta": delta_a1_nav_after_clear_1,
            "a1NavNet": net_a1_nav1,
            "a1DocDelta": delta_a1_doc_after_clear_1,
            "a3CrossSiteNavDelta": delta_a3_nav_after_clear_1,
            "b1NavDelta": delta_b1_nav_after_clear_1,
            "b1NavNet": net_b1_after1,
        },
        "eviction2SiblingInDoc": {
            "a2TokenBefore": a2_token_before,
            "a2TokenAfter": a2_token_after,
            "a2InDocAfterClear": a2_indoc_after_clear,
        },
        "eviction3SiblingNav": {
            "a2NavDelta": delta_a2_nav_after_clear_3,
            "a2NavNet": net_a2_nav3,
            "b1NavDelta": delta_b1_nav_after_clear_3,
        },
        "preserved": {
            "cookiesA": cookies_a_after["cookies"],
            "cookiesB": cookies_b_after["cookies"],
            "localStorageA": ls_a_after,
            "localStorageB": ls_b_after,
            "historyLenBefore": hist_entries_before.len(),
            "historyLenAfter": hist_entries_after.len(),
            "priorHistoryPreserved": prior_history_preserved,
        },
        "serverFinal": s7_b1.snapshot(),
    });
    println!(
        "CACHE_SCOPE_CONTEXTS_JSON {}",
        serde_json::to_string_pretty(&report).unwrap()
    );
    write_evidence("contexts.json", &report);

    // 1. BrowserContexts are memory-only (no persistent HTTP disk cache markers).
    assert_eq!(
        profile_after_warm_contexts["markerHits"],
        json!({}),
        "BrowserContext unexpectedly wrote HTTP cache entries to disk: {profile_after_warm_contexts}"
    );

    // 2. Warm hits and cross-Session isolation before eviction.
    for p in res_paths {
        assert_eq!(delta_a1_cold[p], 1, "a1 cold must fetch {p}");
        assert_eq!(delta_a1_warm[p], 0, "a1 warm must hit cache for {p}");
        assert_eq!(delta_a2_warm[p], 0, "a2 sibling warm must hit ctx_a cache for {p}");
        assert_eq!(delta_b1_cold[p], 1, "b1 cold must NOT reuse ctx_a cache for {p}");
        assert_eq!(delta_b1_warm[p], 0, "b1 warm must hit ctx_b cache for {p}");
    }
    assert_eq!(delta_a1_cold["/cached-doc"], 1);
    assert_eq!(delta_a1_doc_warm["/cached-doc"], 0, "cached HTML doc must warm hit");
    for p in cross_paths {
        assert_eq!(delta_a1_cold[p], 1, "a3 cold must fetch {p}");
        assert_eq!(delta_a3_warm[p], 0, "a3 warm must hit cache for {p}");
    }
    // Negative control: before clearBrowserCache, in-doc probes on A2 must hit cache.
    assert_eq!(a2_indoc_before_clear["fetch"]["delta"]["/res/data.txt"], json!(0));
    assert_eq!(a2_indoc_before_clear["img"]["delta"]["/res/shared.svg"], json!(0));
    assert_eq!(a2_indoc_before_clear["script"]["delta"]["/res/shared.js"], json!(0));
    assert_eq!(a2_indoc_before_clear["css"]["delta"]["/res/shared.css"], json!(0));

    // 3. After clearBrowserCache on A1: A1, cached-doc, A3 (cross-site), and sibling A2 must refetch.
    assert_eq!(can_clear["result"], json!(true));
    for p in res_paths {
        assert_eq!(delta_a1_nav_after_clear_1[p], 1, "a1 nav must refetch {p}");
        assert_eq!(delta_a2_nav_after_clear_3[p], 1, "a2 sibling nav must refetch {p}");
    }
    assert_eq!(delta_a1_doc_after_clear_1["/cached-doc"], 1, "cached-doc must refetch");
    for p in cross_paths {
        assert_eq!(delta_a3_nav_after_clear_1[p], 1, "a3 cross-site sibling must refetch {p}");
    }
    assert_eq!(a2_indoc_after_clear["fetch"]["delta"]["/res/data.txt"], json!(1));
    assert_eq!(a2_indoc_after_clear["img"]["delta"]["/res/shared.svg"], json!(1));
    assert_eq!(a2_indoc_after_clear["script"]["delta"]["/res/shared.js"], json!(1));
    assert_eq!(a2_indoc_after_clear["css"]["delta"]["/res/shared.css"], json!(1));

    // 4. Session B must retain hits across every eviction on Session A.
    for p in res_paths {
        assert_eq!(
            delta_b1_nav_after_clear_1[p], 0,
            "ISOLATION FAILED (eviction 1): Session B lost cache hit for {p}"
        );
        assert_eq!(
            delta_b1_nav_after_clear_3[p], 0,
            "ISOLATION FAILED (eviction 3): Session B lost cache hit for {p}"
        );
    }

    // 5. Cookies, localStorage, prior history, and live sibling document preserved.
    let ca = cookies_a_after["cookies"].as_array().expect("cookies array");
    assert!(ca
        .iter()
        .any(|c| c["name"] == "raydo_persist" && c["value"] == "a_persist_val"));
    assert!(ca
        .iter()
        .any(|c| c["name"] == "raydo_sess" && c["value"] == "a_sess_val"));
    let cb = cookies_b_after["cookies"].as_array().expect("cookies array");
    assert!(cb
        .iter()
        .any(|c| c["name"] == "raydo_persist" && c["value"] == "b_persist_val"));
    assert_eq!(ls_a_after, json!("keep_a_ls"));
    assert_eq!(ls_b_after, json!("keep_b_ls"));
    assert_eq!(a2_token_before, json!("a2-alive"));
    assert_eq!(a2_token_after, json!("a2-alive"));
    assert!(prior_history_preserved, "prior history entries must be preserved");

    a1.close();
    a2.close();
    a3.close();
    b1.close();
    let _ = browser.dispose_context(&ctx_a);
    let _ = browser.dispose_context(&ctx_b);
    browser.cdp.shutdown();
    drop(browser);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn engine_default_context_disk_cache_probe() {
    if raydo_test_support::require_prereq(
        std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1"),
        "engine_default_context_disk_cache_probe",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }

    let root = scratch("default-disk");
    let server = TestServer::start();
    let browser = spawn_private_browser(&root);
    let profile_path = browser.profile_dir.path().to_path_buf();
    let markers = [
        JS_MARKER,
        CSS_MARKER,
        SVG_MARKER,
        DATA_MARKER,
        DOC_MARKER,
        DISK_MARKER,
    ];

    let before = scan_profile_dir(&profile_path, &markers);

    // Default (non-OTR) context: no browserContextId.
    let d1 = Target::create(&browser, None);
    let s0 = server.state();
    let (_res, net_cold) = d1.load_probe_page(&server.url("/page?v=default-cold"));
    let _ = d1.navigate_and_wait(&server.url("/cached-doc"));
    let _ = d1.eval(
        "fetch('/res/disk-probe.bin').then(r => r.arrayBuffer()).then(b => b.byteLength)",
    );
    let s1 = server.state();
    let (_res2, net_warm) = d1.load_probe_page(&server.url("/page?v=default-warm"));
    let s2 = server.state();

    thread::sleep(Duration::from_millis(1000));
    let after_load = scan_profile_dir(&profile_path, &markers);

    // Calling Network.clearBrowserCache on an isolated BrowserContext must NOT
    // clear the default context's disk cache entries.
    let ctx_other = browser.create_context().expect("create ctx_other");
    let o1 = Target::create(&browser, Some(&ctx_other));
    let other_clear_reply = o1.call("Network.clearBrowserCache", json!({}));
    thread::sleep(Duration::from_millis(500));
    let after_other_ctx_clear = scan_profile_dir(&profile_path, &markers);

    // Calling Network.clearBrowserCache on the default context clears its disk entries.
    let clear_reply = d1.call("Network.clearBrowserCache", json!({}));
    thread::sleep(Duration::from_millis(1000));
    let after_clear = scan_profile_dir(&profile_path, &markers);

    let report = json!({
        "engine": browser.version,
        "profileBefore": before,
        "profileAfterDefaultLoad": after_load,
        "otherContextClearReply": other_clear_reply,
        "profileAfterOtherContextClear": after_other_ctx_clear,
        "clearBrowserCacheReply": clear_reply,
        "profileAfterClear": after_clear,
        "deltaCold": delta(&s0, &s1, &["/res/shared.js", "/res/shared.css", "/res/shared.svg", "/res/data.txt", "/cached-doc", "/res/disk-probe.bin"]),
        "deltaWarm": delta(&s1, &s2, &["/res/shared.js", "/res/shared.css", "/res/shared.svg", "/res/data.txt"]),
        "netCold": net_cold,
        "netWarm": net_warm,
    });
    println!(
        "CACHE_SCOPE_DEFAULT_DISK_JSON {}",
        serde_json::to_string_pretty(&report).unwrap()
    );
    write_evidence("default_disk.json", &report);

    // Default context persists HTTP cache + JS code cache to disk.
    for m in markers {
        assert!(
            after_load["markerHits"].get(m).is_some(),
            "expected default context to persist {m} on disk: {after_load}"
        );
    }
    // Isolated BrowserContext clearBrowserCache must retain default context's disk entries.
    for m in markers {
        assert!(
            after_other_ctx_clear["markerHits"].get(m).is_some(),
            "ISOLATION FAILED: other BrowserContext clear wiped default disk entry for {m}"
        );
    }
    // Default context clearBrowserCache clears its disk entries.
    assert_eq!(after_clear["markerHits"], json!({}));

    o1.close();
    d1.close();
    let _ = browser.dispose_context(&ctx_other);
    browser.cdp.shutdown();
    drop(browser);
    let _ = std::fs::remove_dir_all(&root);
}

// --- W1: scoped `view.clearCache` wire behavior -----------------------------

struct W1Broker {
    root: PathBuf,
    socket: PathBuf,
    handle: ServerHandle,
    broker: Arc<Broker>,
}

impl W1Broker {
    fn start(tag: &str) -> Self {
        let root = scratch(tag);
        let cache = EngineCache::default_cache();
        let mut cfg = BrokerConfig::new(EngineCache::new(cache.root()));
        cfg.run_root = root.join("run");
        cfg.idle_shutdown = Duration::from_secs(120);
        let broker = Broker::new(cfg);
        let socket = root.join("run").join("webview.sock");
        let handle = serve_shared(
            Arc::clone(&broker),
            &socket,
            SharedConfig { idle_exit: None },
        )
        .expect("serve_shared");
        Self {
            root,
            socket,
            handle,
            broker,
        }
    }

    fn guest(&self, session: &str) -> WireGuest {
        let guest = WireGuest::connect_attached(&self.socket, session);
        guest.hello();
        guest
    }

    fn finish(self, guests: Vec<WireGuest>) {
        for g in &guests {
            g.close();
        }
        drop(guests);
        drop(self.handle);
        self.broker.shutdown();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn require_w1_engine(test: &str) -> bool {
    raydo_test_support::require_prereq(
        std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1"),
        test,
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_some()
}

fn create_w1_view(guest: &WireGuest, view: i64) {
    guest
        .call(
            "view.create",
            json!({
                "view": view,
                "width": VIEW_WIDTH,
                "height": VIEW_HEIGHT,
                "density": VIEW_DENSITY,
            }),
        )
        .unwrap_or_else(|e| panic!("view.create {view}: {e}"));
    guest
        .call(
            "view.settings",
            json!({"view": view, "settings": {"domStorageEnabled": true}}),
        )
        .unwrap_or_else(|e| panic!("view.settings {view}: {e}"));
}

fn wire_eval(guest: &WireGuest, view: i64, script: &str) -> Value {
    let reply = guest
        .call(
            "view.evaluateJavascript",
            json!({"view": view, "script": script}),
        )
        .unwrap_or_else(|e| panic!("evaluate `{script}` on view {view}: {e}"));
    let value_json = reply["valueJson"].as_str().unwrap_or("null");
    serde_json::from_str(value_json).unwrap_or(Value::Null)
}

fn wire_wait_probe_done(guest: &WireGuest, view: i64, what: &str) -> Value {
    let deadline = Instant::now() + CALL_TIMEOUT;
    loop {
        if wire_eval(guest, view, "window.__probeDone === true").as_bool() == Some(true) {
            return wire_eval(guest, view, "window.__probeResult");
        }
        if Instant::now() >= deadline {
            panic!("timeout waiting for __probeDone ({what}) on view {view}");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn wire_load_probe(guest: &WireGuest, view: i64, url: &str) -> Value {
    guest
        .call("view.loadUrl", json!({"view": view, "url": url}))
        .unwrap_or_else(|e| panic!("loadUrl {url} on view {view}: {e}"));
    wire_wait_probe_done(guest, view, url)
}

fn assert_probe_result(result: &Value, what: &str) {
    assert_eq!(result["js"], json!(JS_MARKER), "{what}: {result}");
    assert_eq!(result["imgOk"], json!(true), "{what}: {result}");
    assert_eq!(result["status"], json!(200), "{what}: {result}");
    assert!(
        result["dataPrefix"]
            .as_str()
            .unwrap_or("")
            .starts_with(DATA_MARKER),
        "{what}: dataPrefix {result}"
    );
    assert!(
        result["css"]
            .as_str()
            .map(|value| value.contains("42"))
            .unwrap_or(false),
        "{what}: css {result}"
    );
}

fn assert_res_delta(d: &BTreeMap<String, usize>, expected: usize, what: &str) {
    for path in RES_PATHS {
        let got = d.get(path).copied().unwrap_or(0);
        assert_eq!(
            got, expected,
            "{what}: {path} delta {got}, expected {expected} (all {d:?})"
        );
    }
}

fn history_urls(guest: &WireGuest, view: i64) -> Vec<String> {
    let state = guest
        .call("view.history", json!({"view": view, "action": "state"}))
        .unwrap_or_else(|e| panic!("view.history state on view {view}: {e}"));
    state["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry["url"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn direct_load_probe(view: &View, url: &str) {
    view.browser
        .cdp
        .call(
            "Page.navigate",
            json!({"url": url}),
            Some(&view.cdp_session),
            CALL_TIMEOUT,
        )
        .unwrap_or_else(|e| panic!("Page.navigate {url}: {e}"));
    let want = serde_json::to_string(url).expect("url json");
    let check = format!("location.href === {want} && window.__probeDone === true");
    let deadline = Instant::now() + CALL_TIMEOUT;
    loop {
        let ready = view
            .evaluate(&check, Duration::from_secs(5), false)
            .ok()
            .and_then(|reply| reply["valueJson"].as_str().map(str::to_string))
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .is_some_and(|value| value == json!(true));
        if ready {
            break;
        }
        if Instant::now() >= deadline {
            panic!("timeout waiting for probe page {url}");
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn view_clear_cache_scopes_to_session_and_preserves_state() {
    if !require_w1_engine("view_clear_cache_scopes_to_session_and_preserves_state") {
        return;
    }
    let env = W1Broker::start("w1-scope");
    let server = TestServer::start();
    let a = env.guest("w1-scope-a");
    let b = env.guest("w1-scope-b");
    create_w1_view(&a, 1);
    create_w1_view(&a, 2);
    create_w1_view(&b, 1);

    // Session A: cold page load, then warm (all four subresources cached).
    let s0 = server.state();
    let a1_cold = wire_load_probe(&a, 1, &server.url("/page?v=w1-a1-cold"));
    assert_probe_result(&a1_cold, "a1 cold");
    assert_res_delta(&delta(&s0, &server.state(), &RES_PATHS), 1, "a1 cold");
    wire_eval(
        &a,
        1,
        "document.cookie = 'raydo_w1=keep_a; path=/; max-age=3600'; \
         localStorage.setItem('raydo_ls', 'keep_a_ls'); 'ok'",
    );
    let s1 = server.state();
    let a1_warm = wire_load_probe(&a, 1, &server.url("/page?v=w1-a1-warm"));
    assert_probe_result(&a1_warm, "a1 warm");
    assert_res_delta(&delta(&s1, &server.state(), &RES_PATHS), 0, "a1 warm");

    // Sibling view 2 in Session A shares the Session's BrowserContext cache.
    let s2 = server.state();
    let a2_warm = wire_load_probe(&a, 2, &server.url("/page?v=w1-a2-warm"));
    assert_probe_result(&a2_warm, "a2 sibling warm");
    assert_res_delta(&delta(&s2, &server.state(), &RES_PATHS), 0, "a2 warm");
    wire_eval(&a, 2, "window.__w1Token = 'a2-alive'; 'ok'");

    // Session B is a separate BrowserContext: cold, then warm.
    let s3 = server.state();
    let b1_cold = wire_load_probe(&b, 1, &server.url("/page?v=w1-b1-cold"));
    assert_probe_result(&b1_cold, "b1 cold");
    assert_res_delta(&delta(&s3, &server.state(), &RES_PATHS), 1, "b1 cold");
    wire_eval(
        &b,
        1,
        "document.cookie = 'raydo_w1=keep_b; path=/; max-age=3600'; \
         localStorage.setItem('raydo_ls', 'keep_b_ls'); 'ok'",
    );
    let s4 = server.state();
    let b1_warm = wire_load_probe(&b, 1, &server.url("/page?v=w1-b1-warm"));
    assert_probe_result(&b1_warm, "b1 warm");
    assert_res_delta(&delta(&s4, &server.state(), &RES_PATHS), 0, "b1 warm");

    // Give Session A view 1 history entries and a live document token.
    a.call("view.loadUrl", json!({"view": 1, "url": server.url("/hist-1")}))
        .expect("A1 hist-1");
    a.call("view.loadUrl", json!({"view": 1, "url": server.url("/hist-2")}))
        .expect("A1 hist-2");
    wire_eval(&a, 1, "window.__w1Token = 'a1-alive'; 'ok'");
    let hist_before = history_urls(&a, 1);
    assert!(
        hist_before.len() >= 2 && hist_before.iter().any(|u| u.contains("/hist-1")),
        "A1 history should contain navigations: {hist_before:?}"
    );

    // A Session cannot clear another Session's view id through the wire.
    let foreign_err = b
        .call("view.clearCache", json!({"view": 2, "includeDiskFiles": false}))
        .expect_err("session B must not see session A's view 2");
    assert_eq!(foreign_err["code"], json!("NO_VIEW"), "{foreign_err}");

    // Missing or non-boolean includeDiskFiles is rejected as BAD_REQUEST.
    for bad in [
        json!({}),
        json!({"includeDiskFiles": "false"}),
        json!({"includeDiskFiles": 1}),
        json!({"includeDiskFiles": null}),
        json!({"includeDiskFiles": []}),
    ] {
        let mut params = bad;
        params["view"] = json!(1);
        let err = a
            .call("view.clearCache", params)
            .expect_err("invalid includeDiskFiles must fail");
        assert_eq!(err["code"], json!("BAD_REQUEST"), "{err}");
    }

    // Negative control: rejected requests must not evict the context cache.
    let s5 = server.state();
    let a2_still_warm = wire_load_probe(&a, 2, &server.url("/page?v=w1-a2-after-invalid"));
    assert_probe_result(&a2_still_warm, "a2 still warm");
    assert_res_delta(
        &delta(&s5, &server.state(), &RES_PATHS),
        0,
        "a2 warm after invalid/foreign clearCache",
    );
    wire_eval(&a, 2, "window.__w1Token = 'a2-alive'; 'ok'");

    // Clear Session A's cache from view 1.
    let cleared = a
        .call("view.clearCache", json!({"view": 1, "includeDiskFiles": false}))
        .expect("view.clearCache false");
    assert_eq!(
        cleared,
        json!({"view": 1, "includeDiskFiles": false, "cleared": true})
    );

    // State in the context and live documents is preserved.
    assert_eq!(
        wire_eval(&a, 1, "window.__w1Token || null"),
        json!("a1-alive"),
        "A1 live document must survive clearCache"
    );
    assert!(
        wire_eval(&a, 1, "document.cookie")
            .as_str()
            .unwrap_or("")
            .contains("raydo_w1=keep_a"),
        "A1 cookies must survive clearCache"
    );
    assert_eq!(
        wire_eval(&a, 1, "localStorage.getItem('raydo_ls')"),
        json!("keep_a_ls"),
        "A1 localStorage must survive clearCache"
    );
    assert_eq!(
        history_urls(&a, 1),
        hist_before,
        "A1 history entries must survive clearCache"
    );
    assert_eq!(
        wire_eval(&a, 2, "window.__w1Token || null"),
        json!("a2-alive"),
        "sibling live document must survive clearCache"
    );
    assert!(wire_eval(&b, 1, "document.cookie")
        .as_str()
        .unwrap_or("")
        .contains("raydo_w1=keep_b"));
    assert_eq!(
        wire_eval(&b, 1, "localStorage.getItem('raydo_ls')"),
        json!("keep_b_ls")
    );

    // Owned view refetches cold, then warms again.
    let s6 = server.state();
    let a1_after = wire_load_probe(&a, 1, &server.url("/page?v=w1-a1-after-clear"));
    assert_probe_result(&a1_after, "a1 after clear");
    assert_res_delta(&delta(&s6, &server.state(), &RES_PATHS), 1, "a1 cold after clear");
    let s7 = server.state();
    let a1_after_warm = wire_load_probe(&a, 1, &server.url("/page?v=w1-a1-after-clear-warm"));
    assert_probe_result(&a1_after_warm, "a1 after clear warm");
    assert_res_delta(
        &delta(&s7, &server.state(), &RES_PATHS),
        0,
        "a1 warm after cold reload",
    );

    // Clear again from view 1; sibling view 2 in the same Session context was
    // warmed before, so it must refetch cold after the clear.
    let cleared_again = a
        .call("view.clearCache", json!({"view": 1, "includeDiskFiles": false}))
        .expect("view.clearCache false again");
    assert_eq!(
        cleared_again,
        json!({"view": 1, "includeDiskFiles": false, "cleared": true})
    );
    let s8 = server.state();
    let a2_after = wire_load_probe(&a, 2, &server.url("/page?v=w1-a2-after-clear"));
    assert_probe_result(&a2_after, "a2 after clear");
    assert_res_delta(
        &delta(&s8, &server.state(), &RES_PATHS),
        1,
        "a2 sibling cold after clear",
    );

    // Session B stays warm across Session A's clears.
    let s9 = server.state();
    let b1_after = wire_load_probe(&b, 1, &server.url("/page?v=w1-b1-after-a-clear"));
    assert_probe_result(&b1_after, "b1 after A clear");
    assert_res_delta(
        &delta(&s9, &server.state(), &RES_PATHS),
        0,
        "b1 untouched Session stays warm after A clear",
    );

    // includeDiskFiles=true clears the same memory-only Session cache; issuing
    // it from sibling view 2 clears view 1 as well.
    let cleared_true = a
        .call("view.clearCache", json!({"view": 2, "includeDiskFiles": true}))
        .expect("view.clearCache true");
    assert_eq!(
        cleared_true,
        json!({"view": 2, "includeDiskFiles": true, "cleared": true})
    );
    let s10 = server.state();
    let a1_after_true = wire_load_probe(&a, 1, &server.url("/page?v=w1-a1-after-true"));
    assert_probe_result(&a1_after_true, "a1 after true clear");
    assert_res_delta(
        &delta(&s10, &server.state(), &RES_PATHS),
        1,
        "a1 cold after includeDiskFiles=true",
    );
    let s11 = server.state();
    let b1_after_true = wire_load_probe(&b, 1, &server.url("/page?v=w1-b1-after-a-true"));
    assert_probe_result(&b1_after_true, "b1 after A true clear");
    assert_res_delta(
        &delta(&s11, &server.state(), &RES_PATHS),
        0,
        "b1 stays warm after A true clear",
    );

    // Destroyed and unknown views are NO_VIEW.
    a.call("view.destroy", json!({"view": 2}))
        .expect("destroy A2");
    for id in [2, 99] {
        let err = a
            .call("view.clearCache", json!({"view": id, "includeDiskFiles": false}))
            .expect_err("destroyed/unknown view must fail");
        assert_eq!(err["code"], json!("NO_VIEW"), "{err}");
    }

    env.finish(vec![a, b]);
    drop(server);
}

#[test]
fn view_clear_cache_serializes_pending_load_and_keeps_other_session_warm_and_fair() {
    if !require_w1_engine(
        "view_clear_cache_serializes_pending_load_and_keeps_other_session_warm_and_fair",
    ) {
        return;
    }
    let env = W1Broker::start("w1-serial");
    let server = TestServer::start();
    let a = Arc::new(env.guest("w1-serial-a"));
    let b = Arc::new(env.guest("w1-serial-b"));
    create_w1_view(&a, 1);
    create_w1_view(&b, 1);

    // Warm both Sessions first.
    let s0 = server.state();
    let a_cold = wire_load_probe(&a, 1, &server.url("/page?v=w1-a-warm-cold"));
    assert_probe_result(&a_cold, "A cold warm-up");
    assert_res_delta(&delta(&s0, &server.state(), &RES_PATHS), 1, "A cold warm-up");
    let s1 = server.state();
    wire_load_probe(&a, 1, &server.url("/page?v=w1-a-warm"));
    assert_res_delta(&delta(&s1, &server.state(), &RES_PATHS), 0, "A warm");

    let s2 = server.state();
    let b_cold = wire_load_probe(&b, 1, &server.url("/page?v=w1-b-cold"));
    assert_probe_result(&b_cold, "B cold warm-up");
    assert_res_delta(&delta(&s2, &server.state(), &RES_PATHS), 1, "B cold warm-up");
    let s3 = server.state();
    wire_load_probe(&b, 1, &server.url("/page?v=w1-b-warm"));
    assert_res_delta(&delta(&s3, &server.state(), &RES_PATHS), 0, "B warm");

    // Start a navigation in Session A whose subresource is held by the server.
    server.hold_slow();
    let slow_url = server.url("/w1-slow-page");
    let a_slow = Arc::clone(&a);
    let slow_handle = thread::spawn(move || {
        a_slow.call("view.loadUrl", json!({"view": 1, "url": slow_url}))
    });
    assert!(
        server.wait_slow_waiting(Duration::from_secs(15)),
        "held slow subresource never reached the test server"
    );
    thread::sleep(Duration::from_millis(150));

    // Clear must wait for the pending load to settle.
    let (clear_tx, clear_rx) = mpsc::channel::<()>();
    let a_clear = Arc::clone(&a);
    let clear_handle = thread::spawn(move || {
        let result = a_clear.call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": false}),
        );
        let _ = clear_tx.send(());
        result
    });
    assert!(
        clear_rx.recv_timeout(Duration::from_millis(400)).is_err(),
        "view.clearCache completed while the pending load was held"
    );

    // A later navigation on the same view queues behind the clear.
    let (follow_tx, follow_rx) = mpsc::channel::<()>();
    let a_follow = Arc::clone(&a);
    let follow_url = server.url("/page?v=w1-a-after-clear");
    let follow_handle = thread::spawn(move || {
        let result = a_follow.call("view.loadUrl", json!({"view": 1, "url": follow_url}));
        let _ = follow_tx.send(());
        result
    });
    thread::sleep(Duration::from_millis(300));
    assert!(
        follow_rx.try_recv().is_err(),
        "follow-up navigation started while clearCache was still waiting"
    );

    // Untouched Session B stays warm and renders while Session A is blocked.
    let s_before_b = server.state();
    let b_during = wire_load_probe(&b, 1, &server.url("/page?v=w1-b-during-a-clear"));
    assert_probe_result(&b_during, "B during A clear");
    assert_res_delta(
        &delta(&s_before_b, &server.state(), &RES_PATHS),
        0,
        "B stays warm during overlapping A clear",
    );
    let t_render = Instant::now();
    let (meta, blob) = b.render(1);
    let render_ms = t_render.elapsed().as_millis();
    assert_png(&blob.data);
    assert!(
        meta["width"].as_u64().unwrap_or(0) > 0,
        "B render returned no frame size: {meta}"
    );
    assert!(
        render_ms < 10_000,
        "B render starved while A clear waited on a pending load: {render_ms} ms"
    );

    assert!(
        clear_rx.try_recv().is_err(),
        "view.clearCache completed before the held load was released"
    );
    assert!(
        follow_rx.try_recv().is_err(),
        "follow-up navigation completed before the held load was released"
    );

    let s_pre_release = server.state();
    server.release_slow();
    let slow_res = slow_handle.join().expect("slow load thread");
    assert!(slow_res.is_ok(), "pending slow load failed: {slow_res:?}");
    let clear_res = clear_handle.join().expect("clear thread");
    assert_eq!(
        clear_res.expect("clearCache result"),
        json!({"view": 1, "includeDiskFiles": false, "cleared": true})
    );
    clear_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("clear completion signal");
    let follow_res = follow_handle.join().expect("follow-up thread");
    assert!(follow_res.is_ok(), "follow-up load failed: {follow_res:?}");
    follow_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("follow-up completion signal");

    let follow_probe = wire_wait_probe_done(&a, 1, "follow-up after clear");
    assert_probe_result(&follow_probe, "follow-up after clear");
    // The follow-up load ran after the clear completed, so it fetched cold.
    assert_res_delta(
        &delta(&s_pre_release, &server.state(), &RES_PATHS),
        1,
        "follow-up load is cold after serialized clear",
    );

    let s_after_follow = server.state();
    let a_warm = wire_load_probe(&a, 1, &server.url("/page?v=w1-a-after-serial-warm"));
    assert_probe_result(&a_warm, "A warm after serialized clear");
    assert_res_delta(
        &delta(&s_after_follow, &server.state(), &RES_PATHS),
        0,
        "A warm after cold follow-up",
    );
    let s_b_after = server.state();
    let b_after = wire_load_probe(&b, 1, &server.url("/page?v=w1-b-after-a-serial"));
    assert_probe_result(&b_after, "B after A serialized clear");
    assert_res_delta(
        &delta(&s_b_after, &server.state(), &RES_PATHS),
        0,
        "B still warm after A serialized clear",
    );

    a.close();
    b.close();
    env.finish(vec![]);
    drop(server);
}

#[test]
fn view_clear_cache_rejects_foreign_targets_closed_context_and_engine_errors() {
    if !require_w1_engine(
        "view_clear_cache_rejects_foreign_targets_closed_context_and_engine_errors",
    ) {
        return;
    }
    let root = scratch("w1-neg");
    let http = TestServer::start();
    let cache = EngineCache::default_cache();
    let mut cfg = BrokerConfig::new(EngineCache::new(cache.root()));
    cfg.run_root = root.join("run");
    cfg.idle_shutdown = Duration::from_secs(120);
    let broker = Broker::new(cfg);
    let vp = Viewport::new(VIEW_WIDTH, VIEW_HEIGHT, VIEW_DENSITY).expect("viewport");

    let sa = broker.open_session("w1-neg-a").expect("open sa");
    let sb = broker.open_session("w1-neg-b").expect("open sb");
    let a1 = broker.create_view(&sa, 1, vp).expect("create a1");
    let _a2 = broker.create_view(&sa, 2, vp).expect("create a2");
    let b1 = broker.create_view(&sb, 1, vp).expect("create b1");

    // Warm both contexts directly through CDP (this direct broker test has no
    // server event pump).
    direct_load_probe(&a1, &http.url("/page?v=w1-neg-a-cold"));
    let warm_a = http.state();
    direct_load_probe(&a1, &http.url("/page?v=w1-neg-a-warm"));
    assert_res_delta(&delta(&warm_a, &http.state(), &RES_PATHS), 0, "direct A warm");
    direct_load_probe(&b1, &http.url("/page?v=w1-neg-b-cold"));
    let warm_b = http.state();
    direct_load_probe(&b1, &http.url("/page?v=w1-neg-b-warm"));
    assert_res_delta(&delta(&warm_b, &http.state(), &RES_PATHS), 0, "direct B warm");

    // 1. A view from another Session's BrowserContext inserted into Session A.
    let foreign_view = broker
        .create_view(&sb, 20, vp)
        .expect("create foreign view in Session B");
    let removed = sb.remove(20).expect("foreign view in B map");
    assert!(Arc::ptr_eq(&removed, &foreign_view));
    drop(removed);
    sa.insert(Arc::clone(&foreign_view))
        .expect("insert foreign view into A map");
    let err = broker
        .clear_cache(&sa, 20, false)
        .expect_err("foreign recorded-context view must be rejected");
    assert_eq!(err.code(), "NO_VIEW", "{err}");
    assert!(
        err.to_string()
            .contains("is not in this session's browser context"),
        "{err}"
    );
    let s1 = http.state();
    direct_load_probe(&a1, &http.url("/page?v=w1-neg-a-still-warm"));
    assert_res_delta(
        &delta(&s1, &http.state(), &RES_PATHS),
        0,
        "A cache preserved after foreign view rejection",
    );

    // 2. A live target created in Session B adopted into Session A: the recorded
    // context matches A, but the live target's browserContextId does not.
    let browser = broker.browser().expect("browser");
    let created = browser
        .cdp
        .call(
            "Target.createTarget",
            json!({"url": "about:blank", "browserContextId": sb.context_id}),
            None,
            CALL_TIMEOUT,
        )
        .expect("create target in Session B context");
    let foreign_target_id = created["targetId"]
        .as_str()
        .expect("Target.createTarget targetId")
        .to_string();
    sa.popups.lock().expect("popups").insert(
        foreign_target_id.clone(),
        PopupState {
            session: String::new(),
            opener: a1.target_id.clone(),
            url: "about:blank".to_string(),
            settings: None,
            preinitialized: false,
        },
    );
    let (adopted, deferred) = broker
        .create_view_from_target(&sa, 21, vp, &foreign_target_id)
        .expect("adopt foreign target");
    assert!(!deferred);
    assert_eq!(adopted.context_id, sa.context_id);
    assert_eq!(adopted.target_id, foreign_target_id);
    let err = broker
        .clear_cache(&sa, 21, false)
        .expect_err("foreign live target must be rejected");
    assert_eq!(err.code(), "NO_VIEW", "{err}");
    assert!(
        err.to_string()
            .contains("target is not in this session's browser context"),
        "{err}"
    );
    let s2 = http.state();
    direct_load_probe(&a1, &http.url("/page?v=w1-neg-a-still-warm-2"));
    assert_res_delta(
        &delta(&s2, &http.state(), &RES_PATHS),
        0,
        "A cache preserved after foreign target rejection",
    );
    let sb_state = http.state();
    direct_load_probe(&b1, &http.url("/page?v=w1-neg-b-still-warm"));
    assert_res_delta(
        &delta(&sb_state, &http.state(), &RES_PATHS),
        0,
        "B cache preserved after foreign target rejection",
    );

    // 3. Closed view.
    let closed_view = broker.create_view(&sa, 30, vp).expect("create closed view");
    closed_view.close();
    let err = broker
        .clear_cache(&sa, 30, false)
        .expect_err("closed view must be rejected");
    assert_eq!(err.code(), "NO_VIEW", "{err}");
    assert!(err.to_string().contains("closed"), "{err}");

    // 4. Destroyed and unknown views.
    let destroyed = broker
        .create_view(&sa, 31, vp)
        .expect("create destroyed view");
    broker.destroy_view(&sa, 31).expect("destroy view 31");
    drop(destroyed);
    for id in [31, 99] {
        let err = broker
            .clear_cache(&sa, id, false)
            .expect_err("destroyed/unknown view must be rejected");
        assert_eq!(err.code(), "NO_VIEW", "{err}");
    }

    // 5. Closed view/context through close_session, and a disposed BrowserContext
    // whose target is gone.
    broker.close_session("w1-neg-b");
    let err = broker
        .clear_cache(&sb, 1, false)
        .expect_err("closed Session view must be rejected");
    assert_eq!(err.code(), "NO_VIEW", "{err}");
    assert!(
        err.to_string().contains("closed") || err.to_string().contains("previous engine"),
        "{err}"
    );

    let sc = broker.open_session("w1-neg-c").expect("open sc");
    let c1 = broker.create_view(&sc, 1, vp).expect("create c1");
    let browser = broker.browser().expect("browser");
    browser
        .dispose_context(&sc.context_id)
        .expect("dispose Session C BrowserContext");
    let err = broker
        .clear_cache(&sc, 1, false)
        .expect_err("target in disposed context must be rejected");
    assert_eq!(err.code(), "NO_VIEW", "{err}");
    assert!(
        err.to_string().contains("target is gone")
            || err.to_string().to_ascii_lowercase().contains("no target"),
        "{err}"
    );

    // 6. Real engine rejection: the CDP call fails on a bogus session and is
    // propagated as an error, never a fabricated `cleared: true`.
    let mut engine_view = broker
        .create_view(&sa, 40, vp)
        .expect("create engine-rejection view");
    let removed = sa.remove(40).expect("view 40 in A map");
    drop(removed);
    {
        let inner = Arc::get_mut(&mut engine_view).expect("unique view for engine rejection");
        inner.cdp_session = "w1-bogus-cdp-session".to_string();
    }
    sa.insert(Arc::clone(&engine_view))
        .expect("reinsert view 40");
    drop(engine_view);
    let err = broker
        .clear_cache(&sa, 40, false)
        .expect_err("engine rejection must not succeed");
    assert_eq!(err.code(), "INTERNAL", "{err}");
    let text = err.to_string();
    assert!(
        text.to_ascii_lowercase()
            .contains("session with given id not found"),
        "{err}"
    );
    let s3 = http.state();
    direct_load_probe(&a1, &http.url("/page?v=w1-neg-a-after-engine-rejection"));
    assert_res_delta(
        &delta(&s3, &http.state(), &RES_PATHS),
        0,
        "A cache preserved after engine rejection",
    );

    drop(c1);
    let _ = broker.destroy_view(&sa, 20);
    let _ = broker.destroy_view(&sa, 21);
    let _ = broker.destroy_view(&sa, 40);
    let _ = broker.destroy_view(&sc, 1);
    broker.shutdown();
    drop(broker);
    drop(http);
    let _ = std::fs::remove_dir_all(&root);
}
