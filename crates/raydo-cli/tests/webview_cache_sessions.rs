//! W live: prove `WebView.clearCache(false/true)` in two simultaneous real ART
//! Sessions behind one private, shared WebView broker.
//!
//! This test is heavy and ignored by default. It boots two real ART guests
//! through `raydo serve`, starts one private `raydo-webview --shared` broker, and
//! orders the two Sessions through a counted HTTP server:
//!
//! * Both Sessions load a counted page cold, then warm, and meet at the `warm`
//!   gate. A Session cache holds four counted resources per Session after the
//!   cold load; warm loads hit no server resource.
//! * Role A calls `clearCache(false)`, reloads cold (count 2 per resource) and
//!   warm (still 2), then meets the `a-false-done` gate.
//! * Role B loads its `after-false-warm` page after A's false clear and refetch.
//!   B's server counts must stay 1 per resource, and its own cookie and
//!   localStorage value must survive.
//! * Role A calls `clearCache(true)`, reloads cold (count 3) and warm (still 3).
//! * Role B loads its `after-true-warm` page after A's true clear and refetch;
//!   its counts must stay 1, and its own cookie and localStorage must survive.
//!
//! Run under the exclusive ART lock and the host guard:
//!
//! ```text
//! tools/art-runtime/run-exclusive.sh --task v0100-w-live -- \
//!   tools/guard/guarded.sh --mem 12G --time 1800 -- \
//!   cargo test --release -p raydo-cli --test webview_cache_sessions -- \
//!     --ignored --nocapture --test-threads=1
//! ```

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const JS_MARKER: &str = "RAYDO_W0_MARKER_JS_918273";
const CSS_MARKER: &str = "RAYDO_W0_MARKER_CSS_918273";
const SVG_MARKER: &str = "RAYDO_W0_MARKER_SVG_918273";
const DATA_MARKER: &str = "RAYDO_W0_MARKER_DATA_918273";

const RESOURCE_PATHS: [&str; 4] = [
    "/res/shared.js",
    "/res/shared.css",
    "/res/shared.svg",
    "/res/data.txt",
];

const PAGE: &str = r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>cache-probe</title>
<link rel="stylesheet" href="/res/shared.css">
<script src="/res/shared.js"></script>
</head>
<body>
<h1>cache page</h1>
<img id="im" src="/res/shared.svg" alt="probe">
<script>
window.__dataReady = fetch('/res/data.txt')
  .then(function (r) { return r.text(); })
  .then(function (t) { window.__dataPrefix = t.slice(0, 26); return true; });
</script>
</body>
</html>"#;

struct Resource {
    mime: &'static str,
    cache: &'static str,
    etag: &'static str,
    body: String,
}

fn resource_for(path: &str) -> Option<Resource> {
    match path {
        "/res/shared.js" => Some(Resource {
            mime: "application/javascript",
            cache: "public, max-age=3600",
            etag: "\"js-v1\"",
            body: format!(
                "window.__jsMarker = \"{JS_MARKER}\";\n/* {} */\n",
                "J".repeat(4096)
            ),
        }),
        "/res/shared.css" => Some(Resource {
            mime: "text/css",
            cache: "public, max-age=3600",
            etag: "\"css-v1\"",
            body: format!(
                "/* {CSS_MARKER} {} */\nbody {{ --raydo-css: 42; }}\n",
                "C".repeat(4096)
            ),
        }),
        "/res/shared.svg" => Some(Resource {
            mime: "image/svg+xml",
            cache: "public, max-age=3600",
            etag: "\"svg-v1\"",
            body: format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\"><!-- {SVG_MARKER} {} --><rect width=\"16\" height=\"16\" fill=\"#00aa55\"/></svg>",
                "S".repeat(2048)
            ),
        }),
        "/res/data.txt" => Some(Resource {
            mime: "text/plain",
            cache: "public, max-age=3600",
            etag: "\"data-v1\"",
            body: format!("{DATA_MARKER}:{}", "D".repeat(4096)),
        }),
        _ => None,
    }
}

#[derive(Clone, Debug)]
struct Event {
    kind: String,
    role: String,
    detail: String,
}

impl Event {
    fn to_json(&self) -> Value {
        json!({"kind": self.kind, "role": self.role, "detail": self.detail})
    }
}

#[derive(Clone, Debug)]
struct Inner {
    counts_a: BTreeMap<String, u64>,
    counts_b: BTreeMap<String, u64>,
    events: Vec<Event>,
    conflicts: Vec<String>,
    unknown: Vec<String>,
    not_found: Vec<String>,
    cross_cookie_leaks: Vec<String>,
    gate_errors: Vec<String>,
    gate_arrivals: BTreeMap<(String, String), u32>,
    observed_cache_cookies: BTreeMap<String, String>,
    warm_roles: Vec<String>,
    warm_release: bool,
    b_wait_arrived: bool,
    b_wait_release: bool,
    a_false_done_arrived: bool,
    a_false_done_release: bool,
    b_false_done_arrived: bool,
    b_false_done_release: bool,
    a_true_done_arrived: bool,
    a_true_done_release: bool,
}

impl Inner {
    fn new() -> Inner {
        let mut counts_a = BTreeMap::new();
        let mut counts_b = BTreeMap::new();
        for path in RESOURCE_PATHS {
            counts_a.insert(path.to_string(), 0);
            counts_b.insert(path.to_string(), 0);
        }
        Inner {
            counts_a,
            counts_b,
            events: Vec::new(),
            conflicts: Vec::new(),
            unknown: Vec::new(),
            not_found: Vec::new(),
            cross_cookie_leaks: Vec::new(),
            gate_errors: Vec::new(),
            gate_arrivals: BTreeMap::new(),
            observed_cache_cookies: BTreeMap::new(),
            warm_roles: Vec::new(),
            warm_release: false,
            b_wait_arrived: false,
            b_wait_release: false,
            a_false_done_arrived: false,
            a_false_done_release: false,
            b_false_done_arrived: false,
            b_false_done_release: false,
            a_true_done_arrived: false,
            a_true_done_release: false,
        }
    }
}

struct Shared {
    inner: Mutex<Inner>,
    cv: Condvar,
    stop: AtomicBool,
}

struct PairServer {
    addr: SocketAddr,
    shared: Arc<Shared>,
    accept: Option<JoinHandle<()>>,
}

impl PairServer {
    fn start() -> PairServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test HTTP server");
        let addr = listener.local_addr().expect("test HTTP server address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking test HTTP listener");
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner::new()),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let accept_shared = Arc::clone(&shared);
        let accept = thread::spawn(move || {
            while !accept_shared.stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let shared = Arc::clone(&accept_shared);
                        thread::spawn(move || handle_connection(stream, shared));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        PairServer {
            addr,
            shared,
            accept: Some(accept),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    fn snapshot(&self) -> Inner {
        self.shared
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for PairServer {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.cv.notify_all();
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
}

fn handle_connection(mut stream: TcpStream, shared: Arc<Shared>) {
    let _ = stream.set_nodelay(true);
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    if request.method != "GET" && request.method != "HEAD" {
        respond(
            &mut stream,
            405,
            "Method Not Allowed",
            &[("Content-Type", "text/plain".to_string())],
            "method not allowed",
        );
        return;
    }
    handle_request(&mut stream, &shared, &request);
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if buffer.len() > 64 * 1024 {
            return None;
        }
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
    }
    let end = buffer.windows(4).position(|window| window == b"\r\n\r\n")?;
    let head = String::from_utf8_lossy(&buffer[..end]);
    let mut lines = head.split("\r\n");
    let first = lines.next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target, String::new()),
    };
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    Some(Request {
        method,
        path,
        query,
        headers,
    })
}

fn respond(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    headers: &[(&str, String)],
    body: &str,
) {
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.as_bytes().len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    out.push_str(body);
    let _ = stream.write_all(out.as_bytes());
    let _ = stream.flush();
}

fn text_headers() -> Vec<(&'static str, String)> {
    vec![
        ("Content-Type", "text/plain".to_string()),
        ("Cache-Control", "no-store".to_string()),
    ]
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((name, value)) = pair.split_once('=') {
            if name == key {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn cookie_token(headers: &[(String, String)], name: &str) -> Option<String> {
    for (key, value) in headers {
        if key != "cookie" {
            continue;
        }
        for piece in value.split(';') {
            let piece = piece.trim();
            if let Some((cookie_name, cookie_value)) = piece.split_once('=') {
                if cookie_name.trim() == name {
                    return Some(cookie_value.trim().to_string());
                }
            }
        }
    }
    None
}

fn cookie_role(headers: &[(String, String)]) -> Option<String> {
    match cookie_token(headers, "wv_pair_role").as_deref() {
        Some("role-A") => Some("A".to_string()),
        Some("role-B") => Some("B".to_string()),
        _ => None,
    }
}

fn referer_role(headers: &[(String, String)]) -> Option<String> {
    let referer = header_value(headers, "referer")?;
    let query = referer.split_once('?').map(|(_, query)| query)?;
    query_param(query, "role")
}

fn attribute_role(headers: &[(String, String)]) -> Result<Option<String>, String> {
    let cookie = cookie_role(headers);
    let referer = referer_role(headers);
    match (cookie, referer) {
        (Some(cookie), Some(referer)) if cookie != referer => Err(format!(
            "role conflict: wv_pair_role cookie={cookie} referer role={referer}"
        )),
        (Some(cookie), _) => Ok(Some(cookie)),
        (None, Some(referer)) => Ok(Some(referer)),
        (None, None) => Ok(None),
    }
}

/// Record an explicit-role header conflict or a cross-role cookie leak.
///
/// The explicit role comes from a query parameter or the attribution result;
/// an absent cookie/referer is allowed (the first cold page request has neither).
fn check_role_headers(
    inner: &mut Inner,
    role: &str,
    headers: &[(String, String)],
) -> Result<(), String> {
    if let Some(value) = cookie_token(headers, "wv_pair_role") {
        let expected = format!("role-{role}");
        if value != expected {
            let message = format!("role={role} saw wv_pair_role={value}");
            inner.cross_cookie_leaks.push(message.clone());
            return Err(message);
        }
    }
    if let Some(referer) = referer_role(headers) {
        if referer != role {
            let message = format!("role={role} saw referer role={referer}");
            inner.conflicts.push(message.clone());
            return Err(message);
        }
    }
    if let Some(value) = cookie_token(headers, "wv_cache_cookie") {
        let expected = format!("keep-{role}");
        if value != expected {
            let message = format!("role={role} saw wv_cache_cookie={value}");
            inner.cross_cookie_leaks.push(message.clone());
            return Err(message);
        }
        inner.observed_cache_cookies.insert(role.to_string(), value);
    }
    Ok(())
}

fn handle_request(stream: &mut TcpStream, shared: &Arc<Shared>, request: &Request) {
    match request.path.as_str() {
        "/favicon.ico" => {
            respond(stream, 204, "No Content", &[], "");
            return;
        }
        "/status" => {
            respond(
                stream,
                200,
                "OK",
                &[("Content-Type", "text/plain".to_string())],
                "packager-status:running",
            );
            return;
        }
        "/cache-page" => {
            handle_page(stream, shared, request);
            return;
        }
        "/__counts" => {
            handle_counts(stream, shared, request);
            return;
        }
        "/cache-gate" => {
            handle_gate(stream, shared, request);
            return;
        }
        _ => {}
    }
    if let Some(resource) = resource_for(&request.path) {
        handle_resource(stream, shared, request, resource);
        return;
    }
    {
        let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.not_found.push(request.path.clone());
    }
    respond(stream, 404, "Not Found", &text_headers(), "not found");
}

fn handle_page(stream: &mut TcpStream, shared: &Arc<Shared>, request: &Request) {
    let role = query_param(&request.query, "role");
    let step = query_param(&request.query, "step");
    let (Some(role), Some(step)) = (role, step) else {
        let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.unknown.push(format!(
            "page without role/step target={}?{}",
            request.path, request.query
        ));
        drop(inner);
        respond(
            stream,
            400,
            "Bad Request",
            &text_headers(),
            "bad page request",
        );
        return;
    };
    if role != "A" && role != "B" {
        let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .unknown
            .push(format!("page unknown role={role} step={step}"));
        drop(inner);
        respond(stream, 400, "Bad Request", &text_headers(), "bad role");
        return;
    }
    let error = {
        let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        match check_role_headers(&mut inner, &role, &request.headers) {
            Ok(()) => {
                inner.events.push(Event {
                    kind: "page".to_string(),
                    role: role.clone(),
                    detail: step,
                });
                None
            }
            Err(message) => Some(message),
        }
    };
    if let Some(message) = error {
        respond(stream, 400, "Bad Request", &text_headers(), &message);
        return;
    }
    let headers = vec![
        ("Content-Type", "text/html; charset=utf-8".to_string()),
        ("Cache-Control", "no-store".to_string()),
        (
            "Set-Cookie",
            format!("wv_pair_role=role-{role}; Path=/; Max-Age=3600"),
        ),
    ];
    respond(stream, 200, "OK", &headers, PAGE);
}

fn handle_counts(stream: &mut TcpStream, shared: &Arc<Shared>, request: &Request) {
    let attribution = attribute_role(&request.headers);
    let mut body = String::new();
    let mut error = None;
    match attribution {
        Ok(Some(role)) => {
            let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            match check_role_headers(&mut inner, &role, &request.headers) {
                Ok(()) => {
                    inner.events.push(Event {
                        kind: "counts".to_string(),
                        role: role.clone(),
                        detail: String::new(),
                    });
                    let counts = if role == "A" {
                        &inner.counts_a
                    } else {
                        &inner.counts_b
                    };
                    let mut object = serde_json::Map::new();
                    for path in RESOURCE_PATHS {
                        object.insert(
                            path.to_string(),
                            json!(counts.get(path).copied().unwrap_or(0)),
                        );
                    }
                    body = Value::Object(object).to_string();
                }
                Err(message) => error = Some(message),
            }
        }
        Ok(None) => {
            let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            let message = format!(
                "__counts role unresolved cookie={:?} referer={:?}",
                cookie_token(&request.headers, "wv_pair_role"),
                header_value(&request.headers, "referer")
            );
            inner.unknown.push(message.clone());
            error = Some(message);
        }
        Err(message) => {
            let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.conflicts.push(message.clone());
            error = Some(message);
        }
    }
    if let Some(message) = error {
        respond(stream, 400, "Bad Request", &text_headers(), &message);
        return;
    }
    let headers = vec![
        ("Content-Type", "application/json".to_string()),
        ("Cache-Control", "no-store".to_string()),
    ];
    respond(stream, 200, "OK", &headers, &body);
}

fn handle_resource(
    stream: &mut TcpStream,
    shared: &Arc<Shared>,
    request: &Request,
    resource: Resource,
) {
    let attribution = attribute_role(&request.headers);
    let mut error = None;
    match attribution {
        Ok(Some(role)) => {
            let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            match check_role_headers(&mut inner, &role, &request.headers) {
                Ok(()) => {
                    inner.events.push(Event {
                        kind: "resource".to_string(),
                        role: role.clone(),
                        detail: request.path.clone(),
                    });
                    let counts = if role == "A" {
                        &mut inner.counts_a
                    } else {
                        &mut inner.counts_b
                    };
                    *counts.entry(request.path.clone()).or_insert(0) += 1;
                }
                Err(message) => error = Some(message),
            }
        }
        Ok(None) => {
            let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            let message = format!(
                "resource {} role unresolved cookie={:?} referer={:?}",
                request.path,
                cookie_token(&request.headers, "wv_pair_role"),
                header_value(&request.headers, "referer")
            );
            inner.unknown.push(message.clone());
            error = Some(message);
        }
        Err(message) => {
            let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.conflicts.push(message.clone());
            error = Some(message);
        }
    }
    if let Some(message) = error {
        respond(stream, 400, "Bad Request", &text_headers(), &message);
        return;
    }
    let headers = vec![
        ("Content-Type", resource.mime.to_string()),
        ("Cache-Control", resource.cache.to_string()),
        ("ETag", resource.etag.to_string()),
        ("Access-Control-Allow-Origin", "*".to_string()),
    ];
    respond(stream, 200, "OK", &headers, &resource.body);
}

fn handle_gate(stream: &mut TcpStream, shared: &Arc<Shared>, request: &Request) {
    let role = query_param(&request.query, "role");
    let phase = query_param(&request.query, "phase");
    let (Some(role), Some(phase)) = (role, phase) else {
        let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.gate_errors.push(format!(
            "gate without role/phase target={}?{}",
            request.path, request.query
        ));
        drop(inner);
        respond(
            stream,
            400,
            "Bad Request",
            &text_headers(),
            "bad gate request",
        );
        return;
    };
    let role_phase_ok = matches!(
        (role.as_str(), phase.as_str()),
        ("A", "warm")
            | ("B", "warm")
            | ("B", "b-after-false-wait")
            | ("A", "a-false-done")
            | ("B", "b-false-done")
            | ("A", "a-true-done")
    );
    if !role_phase_ok {
        let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .gate_errors
            .push(format!("invalid gate role={role} phase={phase}"));
        drop(inner);
        respond(stream, 400, "Bad Request", &text_headers(), "bad gate pair");
        return;
    }

    let deadline = Instant::now() + Duration::from_secs(240);
    let (status, reason, body) = {
        let mut inner = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(message) = check_role_headers(&mut inner, &role, &request.headers) {
            (400u16, "Bad Request", message)
        } else {
            inner.events.push(Event {
                kind: "gate".to_string(),
                role: role.clone(),
                detail: phase.clone(),
            });
            let duplicate = {
                let arrival = inner
                    .gate_arrivals
                    .entry((role.clone(), phase.clone()))
                    .or_insert(0);
                *arrival += 1;
                *arrival > 1
            };
            if duplicate {
                inner
                    .gate_errors
                    .push(format!("duplicate gate role={role} phase={phase}"));
            }
            match (role.as_str(), phase.as_str()) {
                ("A", "warm") => {
                    if !inner.warm_roles.iter().any(|entry| entry == "A") {
                        inner.warm_roles.push("A".to_string());
                    }
                }
                ("B", "warm") => {
                    if !inner.warm_roles.iter().any(|entry| entry == "B") {
                        inner.warm_roles.push("B".to_string());
                    }
                }
                ("B", "b-after-false-wait") => inner.b_wait_arrived = true,
                ("A", "a-false-done") => inner.a_false_done_arrived = true,
                ("B", "b-false-done") => inner.b_false_done_arrived = true,
                ("A", "a-true-done") => inner.a_true_done_arrived = true,
                _ => {}
            }
            let warm_a = inner.warm_roles.iter().any(|entry| entry == "A");
            let warm_b = inner.warm_roles.iter().any(|entry| entry == "B");
            if warm_a && warm_b {
                inner.warm_release = true;
            }
            if inner.b_wait_arrived && inner.a_false_done_arrived {
                inner.b_wait_release = true;
            }
            if inner.b_false_done_arrived && inner.a_false_done_arrived {
                inner.a_false_done_release = true;
            }
            if inner.a_true_done_arrived && inner.b_false_done_arrived {
                inner.b_false_done_release = true;
            }
            if inner.a_true_done_arrived {
                inner.a_true_done_release = true;
            }
            shared.cv.notify_all();

            let mut timed_out = false;
            let mut stopped = false;
            loop {
                let released = match phase.as_str() {
                    "warm" => inner.warm_release,
                    "b-after-false-wait" => inner.b_wait_release,
                    "a-false-done" => inner.a_false_done_release,
                    "b-false-done" => inner.b_false_done_release,
                    "a-true-done" => inner.a_true_done_release,
                    _ => true,
                };
                if released {
                    break;
                }
                if shared.stop.load(Ordering::SeqCst) {
                    stopped = true;
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    timed_out = true;
                    break;
                }
                let wait = (deadline - now).min(Duration::from_millis(200));
                let (guard, _) = shared
                    .cv
                    .wait_timeout(inner, wait)
                    .unwrap_or_else(|e| e.into_inner());
                inner = guard;
            }
            if timed_out {
                inner
                    .gate_errors
                    .push(format!("gate timeout role={role} phase={phase}"));
                (500, "Internal Server Error", "gate timeout".to_string())
            } else if stopped {
                (503, "Service Unavailable", "server stopped".to_string())
            } else {
                inner.events.push(Event {
                    kind: "gate-release".to_string(),
                    role: role.clone(),
                    detail: phase.clone(),
                });
                (200, "OK", "ok".to_string())
            }
        }
    };
    respond(stream, status, reason, &text_headers(), &body);
}

fn repo_root() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("canonical repository root")
}

fn resolve_file(env_name: &str, fallback: PathBuf, label: &str) -> PathBuf {
    let path = std::env::var_os(env_name)
        .map(PathBuf::from)
        .unwrap_or(fallback);
    assert!(
        path.is_file(),
        "missing {label} prerequisite: {} ({}={} or build it first)",
        path.display(),
        env_name,
        path.display()
    );
    fs::canonicalize(&path).unwrap_or(path)
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

struct Scratch {
    root: PathBuf,
    xdg: PathBuf,
    runtime: PathBuf,
    cache: PathBuf,
    artifacts: PathBuf,
    logs: PathBuf,
}

impl Scratch {
    fn new() -> Scratch {
        let base = PathBuf::from("/tmp/opencode");
        fs::create_dir_all(&base).expect("create /tmp/opencode scratch base");
        let root = base.join(format!("raydo-wl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create test scratch root");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
            .expect("scratch root mode 0700");
        let xdg = root.join("xdg");
        let runtime = root.join("runtime");
        let cache = root.join("cache");
        let artifacts = root.join("artifacts");
        let logs = root.join("logs");
        for dir in [&xdg, &runtime, &cache, &artifacts, &logs] {
            fs::create_dir_all(dir).expect("create scratch subdirectory");
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
                .expect("scratch subdirectory mode 0700");
        }
        let wv = xdg.join("raydo-wv");
        fs::create_dir_all(&wv).expect("create private raydo-wv runtime dir");
        fs::set_permissions(&wv, fs::Permissions::from_mode(0o700)).expect("raydo-wv mode 0700");
        // The ART launcher creates its mandatory memory cgroup scope through
        // `systemd-run --user`, which finds the user manager at
        // `$XDG_RUNTIME_DIR/systemd/private`. Keep the private XDG tree for
        // sockets and expose only that socket so the launcher still works.
        if let Some(host_xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
            let host_private = PathBuf::from(host_xdg).join("systemd/private");
            if host_private.exists() {
                let systemd = xdg.join("systemd");
                fs::create_dir_all(&systemd).expect("create private systemd dir");
                fs::set_permissions(&systemd, fs::Permissions::from_mode(0o700))
                    .expect("systemd dir mode 0700");
                symlink(&host_private, systemd.join("private"))
                    .expect("expose user systemd private socket");
            }
        }
        Scratch {
            root,
            xdg,
            runtime,
            cache,
            artifacts,
            logs,
        }
    }

    fn keep(&self) -> bool {
        std::thread::panicking()
            || matches!(
                std::env::var("RAYDO_WL_KEEP").as_deref(),
                Ok("1") | Ok("true") | Ok("yes")
            )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.keep() {
            eprintln!(
                "webview_cache_sessions: scratch kept at {}",
                self.root.display()
            );
            return;
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Conn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

impl Conn {
    fn new(path: &Path) -> Conn {
        let stream = UnixStream::connect(path)
            .unwrap_or_else(|e| panic!("connect to serve socket {}: {e}", path.display()));
        stream
            .set_read_timeout(Some(Duration::from_secs(600)))
            .expect("serve read timeout");
        stream
            .set_write_timeout(Some(Duration::from_secs(30)))
            .expect("serve write timeout");
        Conn {
            writer: stream.try_clone().expect("clone serve socket"),
            reader: BufReader::new(stream),
            next: 0,
        }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.next += 1;
        let request = json!({"id": self.next, "tool": tool, "args": args});
        self.writer
            .write_all((request.to_string() + "\n").as_bytes())
            .unwrap_or_else(|e| panic!("write {tool}: {e}"));
        self.writer.flush().expect("flush serve request");
        let mut line = String::new();
        let read = self
            .reader
            .read_line(&mut line)
            .unwrap_or_else(|e| panic!("read {tool} reply: {e}"));
        assert!(
            read > 0,
            "serve closed connection while waiting for {tool} reply"
        );
        let value: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("{tool} reply is not JSON ({e}): {line}"));
        assert_eq!(value["id"], json!(self.next), "{tool} reply id mismatch");
        value["envelope"].clone()
    }
}

struct Daemon {
    child: Option<Child>,
    socket: PathBuf,
    log_path: PathBuf,
    finished: Option<ExitStatus>,
}

impl Daemon {
    fn start(scratch: &Scratch, raydo: &Path, env: &[(&str, String)]) -> Daemon {
        let socket = scratch.root.join("serve.sock");
        assert!(
            socket.as_os_str().as_encoded_bytes().len() <= 107,
            "serve socket path {} exceeds sun_path budget",
            socket.display()
        );
        let log_path = scratch.logs.join("serve.log");
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("open serve log");
        let log_err = log.try_clone().expect("clone serve log handle");
        let mut command = Command::new(raydo);
        command
            .arg("serve")
            .arg("--socket")
            .arg(&socket)
            .arg("--idle-timeout")
            .arg("900")
            .arg("--max-sessions")
            .arg("4")
            .arg("--owner-pid")
            .arg(std::process::id().to_string())
            .env_remove("RAYDO_SESSION_SOCKET")
            .env_remove("RAYDO_WEBVIEW_SOCKET_DIR")
            .env("RAYDO_RUNTIME_DIR", &scratch.runtime)
            .env("RAYDO_CACHE_DIR", &scratch.cache)
            .env("RAYDO_SERVE_ARTIFACTS", &scratch.artifacts)
            .env("XDG_RUNTIME_DIR", &scratch.xdg)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err));
        for (key, value) in env {
            command.env(key, value);
        }
        let child = command.spawn().expect("spawn raydo serve");
        let mut daemon = Daemon {
            child: Some(child),
            socket,
            log_path,
            finished: None,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if daemon.socket.exists() && UnixStream::connect(&daemon.socket).is_ok() {
                break;
            }
            if let Some(status) = daemon
                .child
                .as_mut()
                .expect("daemon child")
                .try_wait()
                .expect("poll raydo serve")
            {
                daemon.finished = Some(status);
                let log = fs::read_to_string(&daemon.log_path).unwrap_or_default();
                panic!("raydo serve exited before binding socket ({status}):\n{log}");
            }
            assert!(
                Instant::now() < deadline,
                "raydo serve socket {} never became connectable:\n{}",
                daemon.socket.display(),
                fs::read_to_string(&daemon.log_path).unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(25));
        }
        daemon
    }

    fn terminate(&mut self, timeout: Duration) -> (ExitStatus, bool) {
        let Some(child) = self.child.as_mut() else {
            return (self.finished.expect("daemon status"), false);
        };
        // SAFETY: `child` is our own spawned raydo serve process.
        let rc = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
        assert_eq!(rc, 0, "SIGTERM raydo serve pid {}", child.id());
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait().expect("wait raydo serve") {
                Some(status) => {
                    self.finished = Some(status);
                    self.child = None;
                    return (status, false);
                }
                None if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
                None => {
                    let _ = child.kill();
                    let status = child.wait().expect("reap raydo serve after kill");
                    self.finished = Some(status);
                    self.child = None;
                    return (status, true);
                }
            }
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let pid = child.id() as libc::pid_t;
            // SAFETY: `child` is our own spawned raydo serve process.
            unsafe {
                let _ = libc::kill(pid, libc::SIGTERM);
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        self.finished = Some(status);
                        break;
                    }
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    _ => {
                        let _ = child.kill();
                        let status = child.wait().ok();
                        self.finished = status;
                        break;
                    }
                }
            }
            self.child = None;
        }
    }
}

struct Broker {
    child: Option<Child>,
    pid: u32,
    log_path: PathBuf,
    finished: Option<ExitStatus>,
}

impl Broker {
    fn start(scratch: &Scratch, bin: &Path, socket: &Path, cache: &Path) -> Broker {
        assert!(
            socket.as_os_str().as_encoded_bytes().len() <= 107,
            "broker socket path {} exceeds sun_path budget",
            socket.display()
        );
        if let Some(parent) = socket.parent() {
            fs::create_dir_all(parent).expect("create broker socket parent");
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
                .expect("broker socket parent mode 0700");
        }
        let log_path = scratch.logs.join("broker.log");
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .expect("open broker log");
        let mut command = Command::new(bin);
        command
            .arg("--shared")
            .arg("--socket")
            .arg(socket)
            .arg("--cache")
            .arg(cache)
            .arg("--idle-shutdown-secs")
            .arg("5")
            .env_remove("RAYDO_WEBVIEW_GATE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        let child = command.spawn().expect("spawn private raydo-webview broker");
        let pid = child.id();
        let mut broker = Broker {
            child: Some(child),
            pid,
            log_path,
            finished: None,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let log_text = fs::read_to_string(&broker.log_path).unwrap_or_default();
            if socket.exists()
                && log_text
                    .lines()
                    .any(|line| line.contains("raydo-webview: shared broker on"))
            {
                break;
            }
            if let Some(status) = broker
                .child
                .as_mut()
                .expect("broker child")
                .try_wait()
                .expect("poll broker")
            {
                broker.finished = Some(status);
                panic!("raydo-webview exited before serving ({status}); log:\n{log_text}");
            }
            assert!(
                Instant::now() < deadline,
                "raydo-webview broker never reported readiness at {}; log:\n{log_text}",
                socket.display()
            );
            thread::sleep(Duration::from_millis(25));
        }
        broker
    }

    fn wait_exit(&mut self, timeout: Duration) -> Option<ExitStatus> {
        if let Some(status) = self.finished {
            return Some(status);
        }
        let child = self.child.as_mut()?;
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait().expect("poll broker") {
                Some(status) => {
                    self.finished = Some(status);
                    self.child = None;
                    return Some(status);
                }
                None if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                None => return None,
            }
        }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            self.finished = child.wait().ok();
            self.child = None;
        }
    }
}

fn count_processes_with_cmdline_fragment(fragment: &str) -> usize {
    let mut count = 0;
    let Ok(entries) = fs::read_dir("/proc") else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(bytes) = fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if bytes.is_empty() {
            continue;
        }
        let cmdline = String::from_utf8_lossy(&bytes);
        if cmdline.contains(fragment) {
            count += 1;
        }
    }
    count
}

fn fetch_logs(conn: &mut Conn, base: &Value, tag: &str) -> Vec<String> {
    let reply = conn.call("raydo_logs", json!({"base": base, "all": true, "tag": tag}));
    assert_eq!(
        reply["ok"],
        json!(true),
        "raydo_logs tag={tag} failed: {reply:#?}"
    );
    assert!(
        reply["result"]["crash"].is_null(),
        "guest crash while reading tag={tag}: {reply:#?}"
    );
    reply["result"]["logs"]
        .as_array()
        .unwrap_or_else(|| panic!("raydo_logs tag={tag} missing logs array: {reply:#?}"))
        .iter()
        .map(|entry| entry["message"].as_str().unwrap_or("").to_string())
        .collect()
}

fn guest_error_line(role: &str, guest: &[String]) -> Option<String> {
    for message in guest {
        if message.contains("pair error")
            || message.contains("WebView FAILED")
            || message.contains("FAILED:")
            || message.contains(" error=")
            || (message.starts_with("pair gate ") && !message.trim_end().ends_with(" ok"))
        {
            return Some(format!("role={role} guest log error: {message}"));
        }
    }
    None
}

fn provider_error_line(role: &str, provider: &[String]) -> Option<String> {
    for message in provider {
        if message.contains("view.clearCache failed")
            || message.contains("view.loadUrl failed")
            || message.contains("view.loadUrl aborted")
            || message.contains("invalid result")
        {
            return Some(format!("role={role} provider log error: {message}"));
        }
    }
    None
}

fn launch_session(
    conn: &mut Conn,
    session_id: &str,
    role: &str,
    probe_apk: &Path,
    provider_apk: &Path,
    base_url: &str,
) -> Value {
    let base = json!({
        "request_id": format!("wl-{role}-launch"),
        "session_id": session_id,
    });
    let reply = conn.call(
        "raydo_launch",
        json!({
            "base": base,
            "apk": probe_apk.display().to_string(),
            "services": [{"id": "webview", "profile": "real"}],
            "extras": {"arm": "cache-pair", "role": role, "base": base_url},
            "verbose": true,
        }),
    );
    assert_eq!(
        reply["ok"],
        json!(true),
        "raydo_launch {session_id} failed: {reply:#?}"
    );
    let result = &reply["result"];
    assert_eq!(result["engine"], json!("art"), "{reply:#?}");
    let modules = result["modules"]
        .as_array()
        .unwrap_or_else(|| panic!("launch {session_id} has no modules array: {reply:#?}"));
    let webview = modules
        .iter()
        .find(|module| module["id"] == json!("webview"))
        .unwrap_or_else(|| panic!("launch {session_id} has no webview module row: {reply:#?}"));
    assert_eq!(
        webview["profile"],
        json!("real"),
        "launch {session_id} webview profile: {webview:#?}"
    );
    assert_eq!(
        webview["state"],
        json!("attached"),
        "launch {session_id} webview state: {webview:#?}"
    );
    assert_eq!(
        webview["details"]["provider_apk"],
        json!(provider_apk.display().to_string()),
        "launch {session_id} did not install the fresh provider APK: {webview:#?}"
    );
    let artifacts = result["artifacts_dir"]
        .as_str()
        .unwrap_or_else(|| panic!("launch {session_id} missing artifacts_dir: {reply:#?}"));
    assert!(
        Path::new(artifacts).is_dir(),
        "launch {session_id} artifacts_dir is not a directory: {artifacts}"
    );
    result.clone()
}

fn status_guest_pid(conn: &mut Conn, base: &Value) -> u64 {
    let reply = conn.call("raydo_status", json!({"base": base}));
    assert_eq!(reply["ok"], json!(true), "raydo_status failed: {reply:#?}");
    reply["result"]["guest_pid"]
        .as_u64()
        .unwrap_or_else(|| panic!("raydo_status has no guest_pid: {reply:#?}"))
}

fn destroy_session(conn: &mut Conn, base: &Value) -> Value {
    let reply = conn.call("raydo_destroy", json!({"base": base}));
    assert_eq!(reply["ok"], json!(true), "raydo_destroy failed: {reply:#?}");
    assert_eq!(
        reply["result"]["teardown"]["survivors"],
        json!([]),
        "teardown left survivors: {reply:#?}"
    );
    assert_eq!(
        reply["result"]["teardown"]["verified"],
        json!(true),
        "teardown not verified: {reply:#?}"
    );
    reply["result"].clone()
}

fn parse_state_lines(messages: &[String], role: &str) -> Vec<Value> {
    let mut states = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if !message.starts_with("pair state#") {
            continue;
        }
        let mut tokens = message.split_whitespace();
        assert_eq!(tokens.next(), Some("pair"), "{message}");
        let number_token = tokens.next().expect("state number");
        let number: u32 = number_token
            .strip_prefix("state#")
            .unwrap_or_else(|| panic!("bad state number token {number_token} in {message}"))
            .parse()
            .unwrap_or_else(|_| panic!("bad state number in {message}"));
        let mut fields = BTreeMap::new();
        for token in tokens {
            if let Some((key, value)) = token.split_once('=') {
                assert!(
                    fields.insert(key.to_string(), value.to_string()).is_none(),
                    "duplicate state field {key} in {message}"
                );
            } else {
                panic!("state token without '=' ({token}) in {message}");
            }
        }
        assert_eq!(
            fields.get("role").map(String::as_str),
            Some(role),
            "{message}"
        );
        let step = fields
            .get("step")
            .cloned()
            .unwrap_or_else(|| panic!("state line missing step: {message}"));
        let history: u32 = fields
            .get("hist")
            .unwrap_or_else(|| panic!("state line missing hist: {message}"))
            .parse()
            .unwrap_or_else(|_| panic!("state hist is not a number: {message}"));
        assert!(history >= 1, "state hist must be positive: {message}");
        states.push(json!({
            "index": index,
            "number": number,
            "step": step,
            "fields": fields,
            "raw": message,
        }));
    }
    states
}

fn assert_state(
    state: &Value,
    role: &str,
    base_url: &str,
    number: u32,
    step: &str,
    expected_count: u32,
) {
    assert_eq!(state["number"], json!(number), "{state:#?}");
    assert_eq!(state["step"], json!(step), "{state:#?}");
    let fields = state["fields"].as_object().expect("state fields object");
    let get = |key: &str| -> &str {
        fields
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("state missing {key}: {state:#?}"))
    };
    assert_eq!(get("js"), JS_MARKER, "{state:#?}");
    assert_eq!(get("css"), "42", "{state:#?}");
    assert_eq!(get("img"), "true", "{state:#?}");
    assert_eq!(get("data"), DATA_MARKER, "{state:#?}");
    let expected_cookie = format!("keep-{role}");
    assert_eq!(get("cookie"), expected_cookie, "{state:#?}");
    assert_eq!(get("ls"), expected_cookie, "{state:#?}");
    for key in ["scriptCount", "cssCount", "imgCount", "dataCount"] {
        let count: u32 = get(key)
            .parse()
            .unwrap_or_else(|_| panic!("{key} is not a number: {state:#?}"));
        assert_eq!(count, expected_count, "{key}: {state:#?}");
    }
    let expected_href = format!("{base_url}/cache-page?role={role}&step={step}");
    assert_eq!(get("href"), expected_href, "{state:#?}");
}

fn exact_message_index(messages: &[String], expected: &str) -> usize {
    let matches: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.as_str() == expected)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly one WVProbe line `{expected}`; found {} in:\n{}",
        matches.len(),
        messages.join("\n")
    );
    matches[0]
}

fn assert_increasing(labels: &[(&str, usize)]) {
    for pair in labels.windows(2) {
        assert!(
            pair[0].1 < pair[1].1,
            "ordered milestone violated: {} (index {}) must precede {} (index {}) in {:?}",
            pair[0].0,
            pair[0].1,
            pair[1].0,
            pair[1].1,
            labels
        );
    }
}

#[test]
#[ignore = "boots two real ART guests and Chromium; run under tools/art-runtime/run-exclusive.sh + tools/guard/guarded.sh"]
fn webview_cache_clear_pair_sessions() {
    let root = repo_root();
    let raydo = PathBuf::from(env!("CARGO_BIN_EXE_raydo"));
    assert!(
        raydo.is_file(),
        "missing raydo binary under test: {}",
        raydo.display()
    );
    let target_dir = raydo
        .parent()
        .expect("raydo binary parent directory")
        .to_path_buf();
    let art = resolve_file(
        "RAYDO_ART_BIN",
        target_dir.join("raydo-art"),
        "raydo-art binary",
    );
    let broker_bin = resolve_file(
        "RAYDO_WEBVIEW_BIN",
        target_dir.join("raydo-webview"),
        "raydo-webview broker binary",
    );
    let probe_apk = resolve_file(
        "RAYDO_WEBVIEW_PROBE_APK",
        root.join("fixtures/build/apps/webview-probe.apk"),
        "webview-probe APK",
    );
    let provider_apk = resolve_file(
        "RAYDO_WEBVIEW_PROVIDER_APK",
        root.join("fixtures/build/apps/webview-provider.apk"),
        "webview-provider APK",
    );
    let webview_cache = std::env::var_os("RAYDO_WEBVIEW_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".cache/webview"));
    assert!(
        webview_cache.is_dir(),
        "missing shared WebView engine cache: {}",
        webview_cache.display()
    );
    let font_dir = std::env::var_os("RAYDO_FONT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".cache/boot/android-34/fonts"));
    assert!(
        font_dir.is_dir(),
        "missing Android font directory: {}",
        font_dir.display()
    );

    let scratch = Scratch::new();
    let server = PairServer::start();
    let base_url = server.base_url();
    let broker_socket = scratch.xdg.join("raydo-wv").join("broker.sock");
    let mut broker = Broker::start(&scratch, &broker_bin, &broker_socket, &webview_cache);

    let env = vec![
        ("RAYDO_ART_BIN", art.display().to_string()),
        ("RAYDO_WEBVIEW_BIN", broker_bin.display().to_string()),
        (
            "RAYDO_WEBVIEW_PROVIDER_APK",
            provider_apk.display().to_string(),
        ),
        ("RAYDO_WEBVIEW_CACHE", webview_cache.display().to_string()),
        (
            "RAYDO_WEBVIEW_BROKER_SOCKET",
            broker_socket.display().to_string(),
        ),
        ("RAYDO_WEBVIEW_GATE", "1".to_string()),
        ("RAYDO_WEBVIEW_SCOPE", "0".to_string()),
        ("RAYDO_FONT_DIR", font_dir.display().to_string()),
    ];
    let mut daemon = Daemon::start(&scratch, &raydo, &env);
    let mut conn = Conn::new(&daemon.socket);

    let base_a = json!({"request_id": "wl-A", "session_id": "wl_A"});
    let base_b = json!({"request_id": "wl-B", "session_id": "wl_B"});
    let launch_a = launch_session(&mut conn, "wl_A", "A", &probe_apk, &provider_apk, &base_url);
    let launch_b = launch_session(&mut conn, "wl_B", "B", &probe_apk, &provider_apk, &base_url);
    let artifacts_a = launch_a["artifacts_dir"].as_str().unwrap_or("").to_string();
    let artifacts_b = launch_b["artifacts_dir"].as_str().unwrap_or("").to_string();
    assert_ne!(
        artifacts_a, artifacts_b,
        "two Sessions must have distinct artifacts directories"
    );
    let pid_a = status_guest_pid(&mut conn, &base_a);
    let pid_b = status_guest_pid(&mut conn, &base_b);
    assert!(pid_a > 1 && pid_b > 1, "guest pids: {pid_a}, {pid_b}");
    assert_ne!(pid_a, pid_b, "two Sessions must have distinct guest pids");

    let broker_socket_str = broker_socket.display().to_string();
    let broker_processes = count_processes_with_cmdline_fragment(&broker_socket_str);
    assert_eq!(
        broker_processes,
        1,
        "expected one private broker process for {}, found {broker_processes}",
        broker_socket.display()
    );
    let live_wv_entries: Vec<String> = fs::read_dir(scratch.xdg.join("raydo-wv"))
        .expect("read raydo-wv runtime dir")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    let live_session_dirs = live_wv_entries
        .iter()
        .filter(|name| {
            fs::metadata(scratch.xdg.join("raydo-wv").join(name))
                .map(|meta| meta.is_dir())
                .unwrap_or(false)
        })
        .count();
    assert!(
        live_session_dirs >= 2,
        "expected one gate socket directory per Session under {}; saw {:?}",
        scratch.xdg.join("raydo-wv").display(),
        live_wv_entries
    );

    let deadline = Instant::now() + Duration::from_secs(360);
    let mut guest_a;
    let mut guest_b;
    let mut provider_a;
    let mut provider_b;
    loop {
        guest_a = fetch_logs(&mut conn, &base_a, "WVProbe");
        guest_b = fetch_logs(&mut conn, &base_b, "WVProbe");
        provider_a = fetch_logs(&mut conn, &base_a, "RAYDOWvProvider");
        provider_b = fetch_logs(&mut conn, &base_b, "RAYDOWvProvider");

        if let Some(error) = guest_error_line("A", &guest_a) {
            panic!(
                "pair run failed early: {error}\nA logs:\n{}\nB logs:\n{}\nserver events: {:?}",
                guest_a.join("\n"),
                guest_b.join("\n"),
                server.snapshot().events
            );
        }
        if let Some(error) = guest_error_line("B", &guest_b) {
            panic!(
                "pair run failed early: {error}\nA logs:\n{}\nB logs:\n{}\nserver events: {:?}",
                guest_a.join("\n"),
                guest_b.join("\n"),
                server.snapshot().events
            );
        }
        if let Some(error) = provider_error_line("A", &provider_a) {
            panic!(
                "pair run failed early: {error}\nA provider logs:\n{}",
                provider_a.join("\n")
            );
        }
        if let Some(error) = provider_error_line("B", &provider_b) {
            panic!(
                "pair run failed early: {error}\nB provider logs:\n{}",
                provider_b.join("\n")
            );
        }

        let done_a = guest_a.iter().any(|message| message == "pair done role=A");
        let done_b = guest_b.iter().any(|message| message == "pair done role=B");
        let provider_a_done = provider_a
            .iter()
            .filter(|message| message.as_str() == "view.loadUrl done view=1")
            .count()
            >= 6
            && provider_a
                .iter()
                .filter(|message| {
                    message.starts_with("view.clearCache done view=1 includeDiskFiles=")
                })
                .count()
                >= 2
            && provider_a
                .iter()
                .filter(|message| message.starts_with("view.clearCache timing view=1 "))
                .count()
                >= 2;
        let provider_b_done = provider_b
            .iter()
            .filter(|message| message.as_str() == "view.loadUrl done view=1")
            .count()
            >= 4
            && provider_b
                .iter()
                .all(|message| !message.contains("view.clearCache"));
        if done_a && done_b && provider_a_done && provider_b_done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pair did not finish within 360 s\nA guest:\n{}\nB guest:\n{}\nA provider:\n{}\nB provider:\n{}\nserver: {:?}",
            guest_a.join("\n"),
            guest_b.join("\n"),
            provider_a.join("\n"),
            provider_b.join("\n"),
            server.snapshot()
        );
        thread::sleep(Duration::from_millis(300));
    }

    // Guest assertions: state lines, counts, role state, exact clear calls, order.
    let states_a = parse_state_lines(&guest_a, "A");
    let states_b = parse_state_lines(&guest_b, "B");
    let expected_a = [
        (1u32, "cold", 1u32),
        (2, "warm", 1),
        (3, "after-false-cold", 2),
        (4, "after-false-warm", 2),
        (5, "after-true-cold", 3),
        (6, "after-true-warm", 3),
    ];
    let expected_b = [
        (1u32, "cold", 1u32),
        (2, "warm", 1),
        (3, "after-false-warm", 1),
        (4, "after-true-warm", 1),
    ];
    assert_eq!(
        states_a.len(),
        expected_a.len(),
        "role A state count:\n{}",
        guest_a.join("\n")
    );
    for (state, (number, step, count)) in states_a.iter().zip(expected_a) {
        assert_state(state, "A", &base_url, number, step, count);
    }
    assert_eq!(
        states_b.len(),
        expected_b.len(),
        "role B state count:\n{}",
        guest_b.join("\n")
    );
    for (state, (number, step, count)) in states_b.iter().zip(expected_b) {
        assert_state(state, "B", &base_url, number, step, count);
    }

    let start_a = unique_start_line(&guest_a, "A", &base_url);
    let start_b = unique_start_line(&guest_b, "B", &base_url);

    let a_expected_lines = vec![
        format!("pair finish#1 role=A step=cold url={base_url}/cache-page?role=A&step=cold"),
        "pair load next role=A step=warm".to_string(),
        format!("pair finish#2 role=A step=warm url={base_url}/cache-page?role=A&step=warm"),
        "pair gate role=A phase=warm ok".to_string(),
        "pair call clearCache(false)".to_string(),
        "pair load next role=A step=after-false-cold".to_string(),
        format!(
            "pair finish#3 role=A step=after-false-cold url={base_url}/cache-page?role=A&step=after-false-cold"
        ),
        "pair load next role=A step=after-false-warm".to_string(),
        format!(
            "pair finish#4 role=A step=after-false-warm url={base_url}/cache-page?role=A&step=after-false-warm"
        ),
        "pair gate role=A phase=a-false-done ok".to_string(),
        "pair call clearCache(true)".to_string(),
        "pair load next role=A step=after-true-cold".to_string(),
        format!(
            "pair finish#5 role=A step=after-true-cold url={base_url}/cache-page?role=A&step=after-true-cold"
        ),
        "pair load next role=A step=after-true-warm".to_string(),
        format!(
            "pair finish#6 role=A step=after-true-warm url={base_url}/cache-page?role=A&step=after-true-warm"
        ),
        "pair gate role=A phase=a-true-done ok".to_string(),
        "pair done role=A".to_string(),
    ];
    let a_line_indexes: BTreeMap<String, usize> = a_expected_lines
        .iter()
        .map(|line| (line.clone(), exact_message_index(&guest_a, line)))
        .collect();
    let state_index_a: Vec<usize> = states_a
        .iter()
        .map(|state| state["index"].as_u64().unwrap() as usize)
        .collect();
    assert_increasing(&[
        (
            "start A",
            guest_a.iter().position(|m| m == &start_a).unwrap(),
        ),
        ("finish#1", a_line_indexes[&a_expected_lines[0]]),
        ("state#1", state_index_a[0]),
        ("load next warm", a_line_indexes[&a_expected_lines[1]]),
        ("finish#2", a_line_indexes[&a_expected_lines[2]]),
        ("state#2", state_index_a[1]),
        ("gate warm", a_line_indexes[&a_expected_lines[3]]),
        (
            "call clearCache(false)",
            a_line_indexes[&a_expected_lines[4]],
        ),
        (
            "load next after-false-cold",
            a_line_indexes[&a_expected_lines[5]],
        ),
        ("finish#3", a_line_indexes[&a_expected_lines[6]]),
        ("state#3", state_index_a[2]),
        (
            "load next after-false-warm",
            a_line_indexes[&a_expected_lines[7]],
        ),
        ("finish#4", a_line_indexes[&a_expected_lines[8]]),
        ("state#4", state_index_a[3]),
        ("gate a-false-done", a_line_indexes[&a_expected_lines[9]]),
        (
            "call clearCache(true)",
            a_line_indexes[&a_expected_lines[10]],
        ),
        (
            "load next after-true-cold",
            a_line_indexes[&a_expected_lines[11]],
        ),
        ("finish#5", a_line_indexes[&a_expected_lines[12]]),
        ("state#5", state_index_a[4]),
        (
            "load next after-true-warm",
            a_line_indexes[&a_expected_lines[13]],
        ),
        ("finish#6", a_line_indexes[&a_expected_lines[14]]),
        ("state#6", state_index_a[5]),
        ("gate a-true-done", a_line_indexes[&a_expected_lines[15]]),
        ("done A", a_line_indexes[&a_expected_lines[16]]),
    ]);
    let a_pair_count = guest_a
        .iter()
        .filter(|message| message.starts_with("pair "))
        .count();
    assert_eq!(
        a_pair_count,
        1 + 6 + 6 + 5 + 3 + 2 + 1,
        "role A unexpected pair log lines:\n{}",
        guest_a.join("\n")
    );

    let b_expected_lines = vec![
        format!("pair finish#1 role=B step=cold url={base_url}/cache-page?role=B&step=cold"),
        "pair load next role=B step=warm".to_string(),
        format!("pair finish#2 role=B step=warm url={base_url}/cache-page?role=B&step=warm"),
        "pair gate role=B phase=warm ok".to_string(),
        "pair gate role=B phase=b-after-false-wait ok".to_string(),
        "pair load next role=B step=after-false-warm".to_string(),
        format!(
            "pair finish#3 role=B step=after-false-warm url={base_url}/cache-page?role=B&step=after-false-warm"
        ),
        "pair gate role=B phase=b-false-done ok".to_string(),
        "pair load next role=B step=after-true-warm".to_string(),
        format!(
            "pair finish#4 role=B step=after-true-warm url={base_url}/cache-page?role=B&step=after-true-warm"
        ),
        "pair done role=B".to_string(),
    ];
    let b_line_indexes: BTreeMap<String, usize> = b_expected_lines
        .iter()
        .map(|line| (line.clone(), exact_message_index(&guest_b, line)))
        .collect();
    let state_index_b: Vec<usize> = states_b
        .iter()
        .map(|state| state["index"].as_u64().unwrap() as usize)
        .collect();
    assert_increasing(&[
        (
            "start B",
            guest_b.iter().position(|m| m == &start_b).unwrap(),
        ),
        ("finish#1", b_line_indexes[&b_expected_lines[0]]),
        ("state#1", state_index_b[0]),
        ("load next warm", b_line_indexes[&b_expected_lines[1]]),
        ("finish#2", b_line_indexes[&b_expected_lines[2]]),
        ("state#2", state_index_b[1]),
        ("gate warm", b_line_indexes[&b_expected_lines[3]]),
        (
            "gate b-after-false-wait",
            b_line_indexes[&b_expected_lines[4]],
        ),
        (
            "load next after-false-warm",
            b_line_indexes[&b_expected_lines[5]],
        ),
        ("finish#3", b_line_indexes[&b_expected_lines[6]]),
        ("state#3", state_index_b[2]),
        ("gate b-false-done", b_line_indexes[&b_expected_lines[7]]),
        (
            "load next after-true-warm",
            b_line_indexes[&b_expected_lines[8]],
        ),
        ("finish#4", b_line_indexes[&b_expected_lines[9]]),
        ("state#4", state_index_b[3]),
        ("done B", b_line_indexes[&b_expected_lines[10]]),
    ]);
    let b_pair_count = guest_b
        .iter()
        .filter(|message| message.starts_with("pair "))
        .count();
    assert_eq!(
        b_pair_count,
        1 + 4 + 4 + 3 + 3 + 1,
        "role B unexpected pair log lines:\n{}",
        guest_b.join("\n")
    );
    assert!(
        guest_b
            .iter()
            .all(|message| !message.contains("clearCache")),
        "role B must not call clearCache:\n{}",
        guest_b.join("\n")
    );

    // Provider assertions: ordered completions and measured RPC clear latency.
    let completion = |messages: &[String]| -> Vec<String> {
        messages
            .iter()
            .filter(|message| {
                message.as_str() == "view.loadUrl done view=1"
                    || message.starts_with("view.clearCache done view=1 ")
                    || message.starts_with("view.clearCache timing view=1 ")
            })
            .cloned()
            .collect()
    };
    let provider_a_completion = completion(&provider_a);
    // The two timing lines sit right after their matching done lines. Verify the
    // exact interleaving directly instead of treating timing as an extra line.
    assert_eq!(
        provider_a_completion.len(),
        10,
        "role A provider completion lines unexpected:\n{}",
        provider_a.join("\n")
    );
    assert_eq!(provider_a_completion[0], "view.loadUrl done view=1");
    assert_eq!(provider_a_completion[1], "view.loadUrl done view=1");
    assert_eq!(
        provider_a_completion[2],
        "view.clearCache done view=1 includeDiskFiles=false"
    );
    let latency_false = parse_clear_latency(&provider_a_completion[3], false);
    assert_eq!(provider_a_completion[4], "view.loadUrl done view=1");
    assert_eq!(provider_a_completion[5], "view.loadUrl done view=1");
    assert_eq!(
        provider_a_completion[6],
        "view.clearCache done view=1 includeDiskFiles=true"
    );
    let latency_true = parse_clear_latency(&provider_a_completion[7], true);
    assert_eq!(provider_a_completion[8], "view.loadUrl done view=1");
    assert_eq!(provider_a_completion[9], "view.loadUrl done view=1");

    let provider_b_completion = completion(&provider_b);
    assert_eq!(
        provider_b_completion,
        vec!["view.loadUrl done view=1".to_string(); 4],
        "role B provider completions unexpected:\n{}",
        provider_b.join("\n")
    );
    assert!(
        provider_b
            .iter()
            .all(|message| !message.contains("view.clearCache")),
        "role B provider logs contain a clearCache line:\n{}",
        provider_b.join("\n")
    );

    // Server assertions: exact counts, page sequence and cross-Session ordering.
    let snapshot = server.snapshot();
    assert!(
        snapshot.conflicts.is_empty(),
        "server role conflicts: {:?}",
        snapshot.conflicts
    );
    assert!(
        snapshot.unknown.is_empty(),
        "server unattributed requests: {:?}",
        snapshot.unknown
    );
    assert!(
        snapshot.not_found.is_empty(),
        "server 404 requests: {:?}",
        snapshot.not_found
    );
    assert!(
        snapshot.cross_cookie_leaks.is_empty(),
        "cross-role cookie leaks: {:?}",
        snapshot.cross_cookie_leaks
    );
    assert!(
        snapshot.gate_errors.is_empty(),
        "server gate errors: {:?}",
        snapshot.gate_errors
    );
    for path in RESOURCE_PATHS {
        assert_eq!(
            snapshot.counts_a.get(path).copied().unwrap_or(0),
            3,
            "role A count for {path}"
        );
        assert_eq!(
            snapshot.counts_b.get(path).copied().unwrap_or(0),
            1,
            "role B count for {path}"
        );
    }
    assert_eq!(
        snapshot.observed_cache_cookies.get("A").map(String::as_str),
        Some("keep-A")
    );
    assert_eq!(
        snapshot.observed_cache_cookies.get("B").map(String::as_str),
        Some("keep-B")
    );

    let pages_a: Vec<String> = snapshot
        .events
        .iter()
        .filter(|event| event.kind == "page" && event.role == "A")
        .map(|event| event.detail.clone())
        .collect();
    let pages_b: Vec<String> = snapshot
        .events
        .iter()
        .filter(|event| event.kind == "page" && event.role == "B")
        .map(|event| event.detail.clone())
        .collect();
    assert_eq!(
        pages_a,
        vec![
            "cold",
            "warm",
            "after-false-cold",
            "after-false-warm",
            "after-true-cold",
            "after-true-warm"
        ],
        "role A server page sequence"
    );
    assert_eq!(
        pages_b,
        vec!["cold", "warm", "after-false-warm", "after-true-warm"],
        "role B server page sequence"
    );

    let idx = |kind: &str, role: &str, detail: &str| -> usize {
        event_index(&snapshot.events, kind, role, detail)
    };
    let a_warm_gate = idx("gate", "A", "warm");
    let b_warm_gate = idx("gate", "B", "warm");
    let a_false_done_gate = idx("gate", "A", "a-false-done");
    let b_false_done_gate = idx("gate", "B", "b-false-done");
    let a_true_done_gate = idx("gate", "A", "a-true-done");
    assert_increasing(&[
        ("page A cold", idx("page", "A", "cold")),
        ("page A warm", idx("page", "A", "warm")),
        ("gate A warm", a_warm_gate),
        (
            "page A after-false-cold",
            idx("page", "A", "after-false-cold"),
        ),
        (
            "page A after-false-warm",
            idx("page", "A", "after-false-warm"),
        ),
        ("gate A a-false-done", a_false_done_gate),
        (
            "page A after-true-cold",
            idx("page", "A", "after-true-cold"),
        ),
        (
            "page A after-true-warm",
            idx("page", "A", "after-true-warm"),
        ),
        ("gate A a-true-done", a_true_done_gate),
    ]);
    assert_increasing(&[
        ("page B cold", idx("page", "B", "cold")),
        ("page B warm", idx("page", "B", "warm")),
        ("gate B warm", b_warm_gate),
        (
            "gate B b-after-false-wait",
            idx("gate", "B", "b-after-false-wait"),
        ),
        (
            "page B after-false-warm",
            idx("page", "B", "after-false-warm"),
        ),
        ("gate B b-false-done", b_false_done_gate),
        (
            "page B after-true-warm",
            idx("page", "B", "after-true-warm"),
        ),
    ]);
    assert!(a_warm_gate < idx("page", "A", "after-false-cold"));
    assert!(b_warm_gate < idx("page", "A", "after-false-cold"));
    assert!(idx("page", "A", "after-false-warm") < a_false_done_gate);
    assert!(a_false_done_gate < idx("page", "B", "after-false-warm"));
    assert!(idx("page", "B", "after-false-warm") < b_false_done_gate);
    assert!(b_false_done_gate < idx("page", "A", "after-true-cold"));
    assert!(idx("page", "A", "after-true-warm") < a_true_done_gate);
    assert!(a_true_done_gate < idx("page", "B", "after-true-warm"));

    // Teardown: both Sessions clean, then the private broker exits on idle.
    let destroy_a = destroy_session(&mut conn, &base_a);
    let destroy_b = destroy_session(&mut conn, &base_b);
    let broker_wait_start = Instant::now();
    let broker_status = broker
        .wait_exit(Duration::from_secs(25))
        .unwrap_or_else(|| {
            panic!(
                "private broker pid {} did not exit after both Sessions were destroyed; log:\n{}",
                broker.pid,
                fs::read_to_string(&broker.log_path).unwrap_or_default()
            )
        });
    let broker_wait_ms = broker_wait_start.elapsed().as_millis() as u64;
    let broker_log = fs::read_to_string(&broker.log_path).unwrap_or_default();
    assert!(
        broker_status.success(),
        "broker exited with failure ({broker_status}); log:\n{broker_log}"
    );
    let broker_start_lines = broker_log
        .lines()
        .filter(|line| line.contains("raydo-webview: shared broker on"))
        .count();
    assert_eq!(
        broker_start_lines, 1,
        "expected one broker start line, got {broker_start_lines}:\n{broker_log}"
    );
    assert!(
        broker_log.contains(&format!("pid={}", broker.pid)),
        "broker start line must name pid {}:\n{broker_log}",
        broker.pid
    );
    for forbidden in [
        "BUILD_MISMATCH",
        "refused this build",
        "not this build",
        "build mismatch",
    ] {
        assert!(
            !broker_log.contains(forbidden),
            "broker log contains {forbidden}:\n{broker_log}"
        );
    }
    let leftover_broker_processes = count_processes_with_cmdline_fragment(&broker_socket_str);
    assert_eq!(
        leftover_broker_processes, 0,
        "broker process still alive after idle exit"
    );
    let wv_dir_entries: Vec<String> = fs::read_dir(scratch.xdg.join("raydo-wv"))
        .expect("read raydo-wv runtime dir after broker exit")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        wv_dir_entries
            .iter()
            .all(|name| !(name.starts_with("broker-") && name.ends_with(".sock"))),
        "build-private broker socket left behind: {:?}",
        wv_dir_entries
    );

    let (serve_status, serve_killed) = daemon.terminate(Duration::from_secs(20));
    assert!(
        !serve_killed,
        "raydo serve did not exit gracefully after SIGTERM"
    );
    assert!(
        serve_status.success(),
        "raydo serve exit status not success: {serve_status}"
    );
    let serve_log = fs::read_to_string(&daemon.log_path).unwrap_or_default();
    for forbidden in [
        "BUILD_MISMATCH",
        "refused this build",
        "not this build",
        "build mismatch",
    ] {
        assert!(
            !serve_log.contains(forbidden),
            "serve log contains {forbidden}:\n{serve_log}"
        );
    }

    let evidence = json!({
        "test": "webview_cache_clear_pair_sessions",
        "base_url": base_url,
        "prerequisites": {
            "raydo": {"path": raydo.display().to_string(), "size": file_size(&raydo)},
            "raydo_art": {"path": art.display().to_string(), "size": file_size(&art)},
            "raydo_webview": {"path": broker_bin.display().to_string(), "size": file_size(&broker_bin)},
            "webview_probe_apk": {"path": probe_apk.display().to_string(), "size": file_size(&probe_apk)},
            "webview_provider_apk": {"path": provider_apk.display().to_string(), "size": file_size(&provider_apk)},
            "webview_cache": webview_cache.display().to_string(),
            "font_dir": font_dir.display().to_string(),
        },
        "broker": {
            "pid": broker.pid,
            "socket": broker_socket.display().to_string(),
            "start_lines": broker_start_lines,
            "exit_status": broker_status.code(),
            "idle_exit_wait_ms": broker_wait_ms,
            "process_count_live": broker_processes,
            "process_count_after": leftover_broker_processes,
            "log": &broker_log,
        },
        "session_a": {
            "guest_pid": pid_a,
            "artifacts_dir": &artifacts_a,
            "launch": {
                "boot_ms": launch_a["boot_ms"].clone(),
                "boot_image": launch_a["boot_image"].clone(),
                "isolation": launch_a["isolation"].clone(),
                "providers": launch_a["modules"].clone(),
            },
            "states": &states_a,
            "guest_log": &guest_a,
            "provider_log": &provider_a,
            "provider_completion": &provider_a_completion,
            "clear_cache_latency_ms": {
                "includeDiskFiles_false": latency_false,
                "includeDiskFiles_true": latency_true,
            },
            "destroy_teardown": destroy_a["teardown"].clone(),
        },
        "session_b": {
            "guest_pid": pid_b,
            "artifacts_dir": &artifacts_b,
            "launch": {
                "boot_ms": launch_b["boot_ms"].clone(),
                "boot_image": launch_b["boot_image"].clone(),
                "isolation": launch_b["isolation"].clone(),
                "providers": launch_b["modules"].clone(),
            },
            "states": &states_b,
            "guest_log": &guest_b,
            "provider_log": &provider_b,
            "provider_completion": &provider_b_completion,
            "clear_cache_latency_ms": null,
            "destroy_teardown": destroy_b["teardown"].clone(),
        },
        "server": {
            "counts_a": &snapshot.counts_a,
            "counts_b": &snapshot.counts_b,
            "events": snapshot.events.iter().map(Event::to_json).collect::<Vec<_>>(),
            "conflicts": &snapshot.conflicts,
            "unknown": &snapshot.unknown,
            "not_found": &snapshot.not_found,
            "cross_cookie_leaks": &snapshot.cross_cookie_leaks,
            "gate_errors": &snapshot.gate_errors,
            "observed_cache_cookies": &snapshot.observed_cache_cookies,
            "live_wv_entries": &live_wv_entries,
            "wv_entries_after": &wv_dir_entries,
        },
        "serve": {
            "exit_status": serve_status.code(),
            "log": &serve_log,
        },
        "scratch_root": scratch.root.display().to_string(),
    });
    println!(
        "WEBVIEW_CACHE_SESSIONS_SUMMARY counts_a={} counts_b={} clear_false_latency_ms={} clear_true_latency_ms={} broker_pid={} guest_pid_a={} guest_pid_b={} broker_idle_exit_wait_ms={}",
        serde_json::to_string(&snapshot.counts_a).unwrap(),
        serde_json::to_string(&snapshot.counts_b).unwrap(),
        latency_false,
        latency_true,
        broker.pid,
        pid_a,
        pid_b,
        broker_wait_ms
    );
    if let Some(dir) = std::env::var_os("RAYDO_WL_EVIDENCE_DIR") {
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).expect("create evidence directory");
        fs::write(
            dir.join("evidence.json"),
            serde_json::to_string_pretty(&evidence).expect("serialize evidence"),
        )
        .expect("write evidence.json");
        fs::write(dir.join("broker.log"), &broker_log).expect("write broker.log");
        fs::write(dir.join("serve.log"), &serve_log).expect("write serve.log");
        fs::write(dir.join("guest-A.log"), guest_a.join("\n")).expect("write guest-A.log");
        fs::write(dir.join("guest-B.log"), guest_b.join("\n")).expect("write guest-B.log");
        fs::write(dir.join("provider-A.log"), provider_a.join("\n")).expect("write provider-A.log");
        fs::write(dir.join("provider-B.log"), provider_b.join("\n")).expect("write provider-B.log");
        let server_events = json!({
            "events": snapshot.events.iter().map(Event::to_json).collect::<Vec<_>>(),
            "counts_a": &snapshot.counts_a,
            "counts_b": &snapshot.counts_b,
        });
        fs::write(
            dir.join("server-events.json"),
            serde_json::to_string_pretty(&server_events).unwrap(),
        )
        .expect("write server-events.json");
    }
    println!(
        "WEBVIEW_CACHE_SESSIONS_EVIDENCE {}",
        serde_json::to_string(&evidence).expect("serialize evidence")
    );
}

fn unique_start_line(messages: &[String], role: &str, base_url: &str) -> String {
    let matches: Vec<&String> = messages
        .iter()
        .filter(|message| message.starts_with(&format!("pair start role={role} pid=")))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected one start line for role {role}; got {:?} in:\n{}",
        matches,
        messages.join("\n")
    );
    let line = matches[0].as_str();
    let prefix = format!("pair start role={role} pid=");
    let rest = line.strip_prefix(&prefix).expect("start line prefix");
    let (pid, base) = rest
        .split_once(" base=")
        .unwrap_or_else(|| panic!("malformed start line: {line}"));
    let parsed_pid: u64 = pid
        .parse()
        .unwrap_or_else(|_| panic!("start line pid is not numeric: {line}"));
    assert!(parsed_pid > 1, "start line pid must be positive: {line}");
    assert_eq!(base, base_url, "start line base mismatch: {line}");
    line.to_string()
}

fn parse_clear_latency(line: &str, include_disk_files: bool) -> u64 {
    let expected_prefix =
        format!("view.clearCache timing view=1 includeDiskFiles={include_disk_files} latency_ms=");
    let value = line
        .strip_prefix(&expected_prefix)
        .unwrap_or_else(|| panic!("unexpected clearCache timing line: {line}"));
    value
        .parse()
        .unwrap_or_else(|_| panic!("latency_ms is not numeric: {line}"))
}

fn event_index(events: &[Event], kind: &str, role: &str, detail: &str) -> usize {
    let matches: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.kind == kind && event.role == role && event.detail == detail)
        .map(|(index, _)| index)
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly one {kind} {role} {detail} event, found {} in {:?}",
        matches.len(),
        events
    );
    matches[0]
}
