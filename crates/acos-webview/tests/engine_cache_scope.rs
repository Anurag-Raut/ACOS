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
//! ACOS_WEBVIEW_TEST=1 tools/art-runtime/run-exclusive.sh --task v0100-wv -- \
//!   tools/guard/guarded.sh --mem 12G --time 1800 -- \
//!   cargo test --release -p acos-webview --test engine_cache_scope -- --nocapture --test-threads=1
//! ```

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use acos_webview::broker::{BrokerConfig, Browser};
use acos_webview::cdp::QueueItem;
use acos_webview::engine::EngineCache;
use serde_json::{json, Value};

const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const JS_MARKER: &str = "ACOS_W0_MARKER_JS_918273";
const CSS_MARKER: &str = "ACOS_W0_MARKER_CSS_918273";
const SVG_MARKER: &str = "ACOS_W0_MARKER_SVG_918273";
const DATA_MARKER: &str = "ACOS_W0_MARKER_DATA_918273";
const DOC_MARKER: &str = "ACOS_W0_MARKER_DOC_918273";
const DISK_MARKER: &str = "ACOS_W0_MARKER_DISK_32K_918273";
const CROSS_MARKER: &str = "ACOS_W0_MARKER_CROSS_918273";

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

struct TestServer {
    port: u16,
    state: Arc<Mutex<ServerState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();
        listener.set_nonblocking(true).expect("nonblocking");
        let state = Arc::new(Mutex::new(ServerState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::clone(&state);
        let sp = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !sp.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let st_conn = Arc::clone(&st);
                        thread::spawn(move || handle_conn(stream, st_conn));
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
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_conn(mut stream: TcpStream, state: Arc<Mutex<ServerState>>) {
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
    const cs = getComputedStyle(document.body).getPropertyValue('--acos-css').trim();
    window.__probeResult = {
      js: window.__jsMarker || null,
      css: cs || null,
      imgOk: img.complete && img.naturalWidth > 0,
      dataPrefix: txt.slice(0, 26),
      status: r.status,
      cookies: document.cookie,
      ls: localStorage.getItem('acos_ls'),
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
                    css.push_str(" */\nbody { --acos-css: 42; }\n");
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
        ) {
            "200 OK"
        } else {
            "404 Not Found"
        };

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
    let base = std::env::var_os("ACOS_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("acos-w0-{}", std::process::id())));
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
    if let Ok(out_path) = std::env::var("ACOS_W0_REPORT_DIR") {
        let dir = PathBuf::from(out_path);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(name), serde_json::to_string_pretty(report).unwrap());
    }
}

#[test]
fn engine_cache_scope_and_eviction_probe() {
    if acos_test_support::require_prereq(
        std::env::var("ACOS_WEBVIEW_TEST").as_deref() == Ok("1"),
        "engine_cache_scope_and_eviction_probe",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
                        "name": "acos_persist",
                        "value": "a_persist_val",
                        "url": server.url("/"),
                        "expires": 2000000000.0
                    },
                    {
                        "name": "acos_sess",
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
                        "name": "acos_persist",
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
    a1.eval("localStorage.setItem('acos_ls', 'keep_a_ls'); window.__a1Token = 'a1-alive';");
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
    b1.eval("localStorage.setItem('acos_ls', 'keep_b_ls');");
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
    let ls_a_after = a1.eval("localStorage.getItem('acos_ls')");
    let ls_b_after = b1.eval("localStorage.getItem('acos_ls')");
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
        .any(|c| c["name"] == "acos_persist" && c["value"] == "a_persist_val"));
    assert!(ca
        .iter()
        .any(|c| c["name"] == "acos_sess" && c["value"] == "a_sess_val"));
    let cb = cookies_b_after["cookies"].as_array().expect("cookies array");
    assert!(cb
        .iter()
        .any(|c| c["name"] == "acos_persist" && c["value"] == "b_persist_val"));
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
    if acos_test_support::require_prereq(
        std::env::var("ACOS_WEBVIEW_TEST").as_deref() == Ok("1"),
        "engine_default_context_disk_cache_probe",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
