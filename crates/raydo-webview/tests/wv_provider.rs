mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_webview::broker::{Broker, BrokerConfig};
use raydo_webview::cdp::CdpClient;
use raydo_webview::engine::EngineCache;
use raydo_webview::gate::{BrokerSource, Gate, GateConfig, SPAWN_WAIT};
use raydo_webview::sandbox::{engine_args, ProfileDir};
use raydo_webview::server::{serve_shared, ServerHandle, SharedConfig};
use common::WireGuest;
use serde_json::{json, Value};

fn engine_test_enabled() -> bool {
    std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1")
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("RAYDO_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("raydo-wvprov-{}", std::process::id())));
    let dir = base.join(format!("s{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn gate(dir: &std::path::Path, broker_socket: &std::path::Path, bin: &std::path::Path) -> Gate {
    Gate::start(GateConfig {
        session_dir: dir.join("s"),
        session_id: "wv-provider".to_string(),
        broker_socket: broker_socket.to_path_buf(),
        broker: BrokerSource::Binary(bin.to_path_buf()),
        engine_cache: std::env::var_os("RAYDO_WEBVIEW_CACHE").map(PathBuf::from),
        idle_shutdown: Some(Duration::from_secs(10)),
        log: Some(dir.join("broker.log")),
        spawn_wait: SPAWN_WAIT,
        unsupported_log: None,
    })
    .expect("start gate")
}

fn setup(tag: &str) -> (PathBuf, Gate, WireGuest) {
    let root = scratch(tag);
    let broker_socket = root.join("run").join("broker.sock");
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_raydo-webview"));
    let g = gate(&root, &broker_socket, &bin);
    let guest = WireGuest::connect(g.socket());
    guest.hello();
    guest
        .call(
            "view.create",
            json!({"view": 1, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("view.create");
    (root, g, guest)
}

fn teardown(root: PathBuf, guest: WireGuest, g: Gate) {
    guest.close();
    drop(g);
    let _ = std::fs::remove_dir_all(&root);
}

struct Shared {
    root: PathBuf,
    a: Arc<WireGuest>,
    b: Arc<WireGuest>,
    broker: Arc<Broker>,
    handle: Option<ServerHandle>,
}

impl Shared {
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
        let a = Arc::new(WireGuest::connect_attached(&socket, "w2-cache-a"));
        let b = Arc::new(WireGuest::connect_attached(&socket, "w2-cache-b"));
        a.hello();
        b.hello();
        for guest in [&a, &b] {
            guest
                .call(
                    "view.create",
                    json!({"view": 1, "width": 1080, "height": 2400, "density": 2.625}),
                )
                .expect("view.create");
        }
        Self {
            root,
            a,
            b,
            broker,
            handle: Some(handle),
        }
    }

    fn finish(mut self) {
        self.a.close();
        self.b.close();
        drop(self.handle.take());
        self.broker.shutdown();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn eval_view(guest: &WireGuest, view: i64, script: &str) -> String {
    let reply = guest
        .call(
            "view.evaluateJavascript",
            json!({"view": view, "script": script}),
        )
        .unwrap_or_else(|error| panic!("evaluate {script}: {error}"));
    let value = reply["valueJson"].as_str().unwrap_or_default().to_string();
    serde_json::from_str::<String>(&value).unwrap_or(value)
}

fn eval(guest: &WireGuest, script: &str) -> String {
    eval_view(guest, 1, script)
}

fn wait_for<F: FnMut() -> bool>(what: &str, timeout: Duration, mut f: F) {
    let deadline = Instant::now() + timeout;
    loop {
        if f() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_event_where<F: Fn(&Value) -> bool>(
    guest: &WireGuest,
    timeout: Duration,
    matches: F,
) -> Option<Value> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(found) = guest.events().into_iter().find(|event| matches(event)) {
            return Some(found);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_eval_contains(guest: &WireGuest, view: i64, script: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last = String::new();
    loop {
        last = eval_view(guest, view, script);
        if last.contains(needle) {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {needle:?} in {last:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A POST body can arrive after the headers.
fn read_whole_request(stream: &mut TcpStream, mut request: String) -> String {
    let wanted = request
        .lines()
        .find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse().ok())
        .unwrap_or(0usize);
    let mut buf = [0u8; 4096];
    while request.split_once("\r\n\r\n").is_none_or(|(_, body)| body.len() < wanted) {
        match stream.read(&mut buf) {
            Ok(n) if n > 0 => request.push_str(&String::from_utf8_lossy(&buf[..n])),
            _ => break,
        }
    }
    request
}


const TIMER_FACTS_PROBE_JS: &str = r#"
(() => {
  const out = {};
  const names = ['setTimeout', 'setInterval', 'clearTimeout', 'clearInterval', 'requestAnimationFrame', 'cancelAnimationFrame'];
  const structural = {};
  for (const name of names) {
    const fn = window[name];
    const desc = Object.getOwnPropertyDescriptor(window, name);
    structural[name] = {
      own: Object.prototype.hasOwnProperty.call(window, name),
      descriptor: desc ? { writable: desc.writable, enumerable: desc.enumerable, configurable: desc.configurable, accessor: !!(desc.get || desc.set) } : null,
      name: fn.name,
      length: fn.length,
      ownKeys: Object.getOwnPropertyNames(fn),
      text: fn.toString(),
      callText: Function.prototype.toString.call(fn),
    };
  }
  out.structural = structural;
  const sample = function sample(a, b) { return a + b; };
  const arrow = (x) => x + 1;
  class SampleClass {}
  const toStringDesc = Object.getOwnPropertyDescriptor(Function.prototype, 'toString');
  out.toStringFacts = {
    fn: sample.toString(),
    arrow: arrow.toString(),
    cls: SampleClass.toString(),
    toStringName: Function.prototype.toString.name,
    toStringLength: Function.prototype.toString.length,
    toStringText: Function.prototype.toString.toString(),
    toStringDesc: { writable: toStringDesc.writable, enumerable: toStringDesc.enumerable, configurable: toStringDesc.configurable },
  };
  out.enumerableRaydo = Object.keys(window).filter((k) => k === '__acosSetTimersPaused' || k === '__acosTimersPaused');
  out.hasPauseMarker = Object.prototype.hasOwnProperty.call(window, '__acosTimersPaused');
  out.pauseMarkerIn = '__acosTimersPaused' in window;
  const conversion = { valueOf: 0, toString: 0 };
  setTimeout(() => {}, { valueOf() { conversion.valueOf++; return 5; } });
  const stringHandlerId = setTimeout({ toString() { conversion.toString++; return 'window.__handlerStringRan = 1'; } }, 0);
  clearTimeout(stringHandlerId);
  out.conversion = { valueOf: conversion.valueOf, toString: conversion.toString };
  const clearResults = [];
  for (const value of [undefined, null, -1, 0, 999999, 'x', {}, [], NaN, 1.5]) {
    try { clearTimeout(value); clearResults.push('ok'); } catch (e) { clearResults.push('throw:' + e.name); }
  }
  out.clearResults = clearResults;
  const badThis = {};
  for (const [label, fn] of [
    ['setObjThis', () => setTimeout.call({}, () => {})],
    ['setNullThis', () => setTimeout.call(null, () => {})],
    ['setBorrowed', () => { const f = setTimeout; return f(() => {}); }],
    ['clearObjThis', () => clearTimeout.call({}, 1)],
    ['rafNullThis', () => requestAnimationFrame.call(null, () => {})],
    ['cancelObjThis', () => cancelAnimationFrame.call({}, 1)],
  ]) {
    try {
      const r = fn();
      badThis[label] = 'ok';
      if (typeof r === 'number') {
        clearTimeout(r);
        cancelAnimationFrame(r);
      }
    } catch (e) {
      badThis[label] = 'throw:' + e.name;
    }
  }
  out.badThis = badThis;
  window.__delayFired = {};
  const delays = [
    ['undef', undefined],
    ['nan', NaN],
    ['neg', -5],
    ['str', '10'],
    ['big', 2147483648],
    ['wrap', 4294967306],
    ['inf', Infinity],
    ['obj', { valueOf() { conversion.valueOf++; return 10; } }],
    ['null', null],
    ['bool', true],
  ];
  for (const [label, value] of delays) {
    setTimeout(() => { window.__delayFired[label] = true; }, value);
  }
  out.conversionAfterDelays = conversion.valueOf;
  const errors = [];
  window.onerror = (message) => { errors.push(String(message)); };
  setTimeout(() => { throw new Error('boom'); }, 0);
  setTimeout('window.__cspStringRan = 1;', 0);
  let strictThis = false;
  setTimeout(function () { 'use strict'; strictThis = this === window; }, 0);
  window.__nested = 0;
  setTimeout(() => setTimeout(() => { window.__nested = 1; }, 0), 0);
  let intervalCount = 0;
  const interval = setInterval(() => { intervalCount++; }, 5);
  setTimeout(() => {
    clearInterval(interval);
    const stopped = intervalCount;
    setTimeout(() => {
      out.intervalRan = stopped > 0;
      out.intervalStopped = intervalCount === stopped;
    }, 30);
  }, 40);
  window.__crossFrame = null;
  const frame = document.createElement('iframe');
  frame.srcdoc = '<script>setTimeout(function () { parent.__crossFrame = (this === parent) + ":" + (typeof setTimeout); }, 0);<\/script>';
  document.body.appendChild(frame);
  setTimeout(() => {
    out.delaysFired = window.__delayFired;
    out.strictThis = strictThis;
    out.nested = window.__nested;
    out.crossFrame = window.__crossFrame;
    out.hasBoom = errors.some((message) => message.indexOf('boom') >= 0);
    out.cspStringRan = !!window.__cspStringRan;
    out.handlerStringRan = !!window.__handlerStringRan;
    window.__acosFacts = out;
  }, 300);
})();
"#;

struct HttpServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    paths: Arc<Mutex<Vec<String>>>,
}

impl HttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("0.0.0.0:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let thread_paths = Arc::clone(&paths);
        let thread_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let request = String::from_utf8_lossy(&buf[..n]).to_string();
                        let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
                        thread_paths.lock().unwrap().push(path.clone());
                        if path == "/declared-icon.png" {
                            const PNG: &[u8] = &[
                                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82,
                                0, 0, 0, 16, 0, 0, 0, 16, 8, 6, 0, 0, 0, 31, 243, 255, 97,
                                0, 0, 0, 31, 73, 68, 65, 84, 120, 156, 99, 252, 207, 192, 240,
                                159, 1, 8, 192, 56, 170, 129, 225, 191, 17, 13, 12, 163, 97,
                                48, 12, 0, 0, 27, 205, 2, 255, 169, 141, 230, 15, 0, 0, 0, 0,
                                73, 69, 78, 68, 174, 66, 96, 130,
                            ];
                            let head = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                PNG.len()
                            );
                            let _ = stream.write_all(head.as_bytes());
                            let _ = stream.write_all(PNG);
                            continue;
                        }
                        if path.starts_with("/auth") {
                            let authorized = request.lines().any(|line| {
                                line.split_once(':')
                                    .is_some_and(|(k, v)| {
                                        k.eq_ignore_ascii_case("authorization")
                                            && v.trim() == "Basic YWRhOnNlY3JldA=="
                                    })
                            });
                            let resp = if path == "/auth-secret" && authorized {
                                let body = "<!doctype html><body>auth ok</body>";
                                format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                )
                            } else {
                                let body = "<!doctype html><body>auth 401</body>";
                                format!(
                                    "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"TestRealm\"\r\nContent-Type: text/html\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
                                    body.len(),
                                    body
                                )
                            };
                            let _ = stream.write_all(resp.as_bytes());
                            continue;
                        }
                        let (mime, body) = if path == "/echo" {
                            ("text/plain", read_whole_request(&mut stream, request))
                        } else if path.starts_with("/img.png") {
                            ("image/png", "img".to_string())
                        } else if path.starts_with("/s.js") {
                            ("application/javascript", "window.__ran = true;".to_string())
                        } else if path.starts_with("/mixed") {
                            let mut host = "0.0.0.0";
                            let mut nonce = "0";
                            if let Some(q) = path.split('?').nth(1) {
                                for pair in q.split('&') {
                                    if let Some(v) = pair.strip_prefix("host=") {
                                        host = v;
                                    }
                                    if let Some(v) = pair.strip_prefix("n=") {
                                        nonce = v;
                                    }
                                }
                            }
                            let html = format!(
                                "<!doctype html><html><body><h1 id=h>mixed page</h1><img id=img src='http://{host}:{port}/img.png?n={nonce}'><script src='http://{host}:{port}/s.js?n={nonce}'></script></body></html>"
                            );
                            ("text/html", html)
                        } else if path.starts_with("/cache-page") {
                            (
                                "text/html",
                                "<!doctype html><html><head><script src='/cache.js'></script></head><body><h1 id=c>cache page</h1></body></html>".to_string(),
                            )
                        } else if path == "/cache.js" {
                            (
                                "application/javascript",
                                "window.__cacheRan = true;".to_string(),
                            )
                        } else if path.starts_with("/timer-facts") {
                            (
                                "text/html",
                                format!(
                                    "<!doctype html><html><head><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'unsafe-inline'\"><title>Timer Facts</title></head><body><script>{}</script></body></html>",
                                    TIMER_FACTS_PROBE_JS
                                ),
                            )
                        } else if path.starts_with("/icon-declared") {
                            (
                                "text/html",
                                "<!doctype html><html><head><title>Declared Icons</title>\
                                 <link rel='icon' href='/declared-icon.png'>\
                                 <link rel='apple-touch-icon' href='/declared-touch.png'>\
                                 <link rel='apple-touch-icon-precomposed' href='/declared-pre.png'>\
                                 </head><body>declared icons</body></html>".to_string(),
                            )
                        } else if path == "/one" {
                            (
                                "text/html",
                                "<!doctype html><html><body><h1>page one</h1></body></html>".to_string(),
                            )
                        } else if path == "/two" {
                            (
                                "text/html",
                                "<!doctype html><html><body><h1>page two</h1></body></html>".to_string(),
                            )
                        } else if path.starts_with("/history-a") {
                            (
                                "text/html",
                                "<!doctype html><html><head><title>History A</title></head><body><h1>history a</h1></body></html>".to_string(),
                            )
                        } else if path == "/history-b" {
                            (
                                "text/html",
                                "<!doctype html><html><head><title>History B</title></head><body><h1>history b</h1></body></html>".to_string(),
                            )
                        } else if path == "/popup" {
                            (
                                "text/html",
                                "<!doctype html><html><body><h1>popup page</h1></body></html>".to_string(),
                            )
                        } else if path == "/cookies" {
                            (
                                "text/html",
                                "<!doctype html><html><body><h1 id=c>cookie page</h1><script>document.getElementById('c').textContent='js:'+document.cookie;</script></body></html>".to_string(),
                            )
                        } else {
                            (
                                "text/html",
                                "<!doctype html><html><body><h1>server page</h1></body></html>".to_string(),
                            )
                        };
                        let cache_headers = if path == "/cache.js" {
                            "Cache-Control: public, max-age=3600\r\nETag: \"cache-js-v1\"\r\n"
                        } else if path.starts_with("/cache-page") {
                            "Cache-Control: no-store\r\n"
                        } else {
                            ""
                        };
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\n{cache_headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            stop,
            paths,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn paths(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }

    fn clear_paths(&self) {
        self.paths.lock().unwrap().clear();
    }

    fn count_path(&self, path: &str) -> usize {
        self.paths().iter().filter(|p| *p == path).count()
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn local_non_loopback() -> Option<String> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:80").ok()?;
    let ip = sock.local_addr().ok()?.ip().to_string();
    if ip.is_empty() || ip == "0.0.0.0" || ip.starts_with("127.") {
        None
    } else {
        Some(ip)
    }
}

#[test]
fn history_state_and_navigation_follow_engine_history() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "history_state_and_navigation_follow_engine_history",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("history");
    let server = HttpServer::start();
    let history_state = |guest: &WireGuest| {
        guest
            .call("view.history", json!({"view": 1, "action": "state"}))
            .unwrap_or(json!(null))
    };
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/one")}))
        .expect("load one");
    wait_for("first page state", Duration::from_secs(5), || {
        let state = history_state(&guest);
        state["canGoBack"] == json!(false)
            && state["canGoForward"] == json!(false)
            && state["entries"].as_array().map(|a| a.len()) == Some(1)
    });
    let state = guest
        .call("view.history", json!({"view": 1, "action": "state"}))
        .expect("state");
    assert_eq!(
        state["entries"][0]["url"],
        json!(server.url("/one")),
        "{state}"
    );

    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/two")}))
        .expect("load two");
    wait_for("second page state", Duration::from_secs(5), || {
        let state = history_state(&guest);
        state["canGoBack"] == json!(true)
            && state["canGoForward"] == json!(false)
            && state["entries"].as_array().map(|a| a.len()) == Some(2)
    });

    guest
        .call("view.history", json!({"view": 1, "action": "back"}))
        .expect("back");
    wait_for("back state", Duration::from_secs(5), || {
        let state = history_state(&guest);
        state["canGoBack"] == json!(false)
            && state["canGoForward"] == json!(true)
            && state["index"] == json!(0)
    });
    wait_eval_contains(&guest, 1, "location.href", "/one");

    guest
        .call("view.history", json!({"view": 1, "action": "forward"}))
        .expect("forward");
    wait_for("forward state", Duration::from_secs(5), || {
        let state = history_state(&guest);
        state["canGoBack"] == json!(true)
            && state["canGoForward"] == json!(false)
            && state["index"] == json!(1)
    });
    wait_eval_contains(&guest, 1, "location.href", "/two");

    let state = guest
        .call("view.history", json!({"view": 1, "action": "state"}))
        .expect("state");
    assert_eq!(state["entries"].as_array().map(|a| a.len()), Some(2));
    let clear = guest
        .call("view.history", json!({"view": 1, "action": "clear"}))
        .expect("clear");
    assert_eq!(clear["entries"].as_array().map(|a| a.len()), Some(1), "{clear}");
    assert_eq!(clear["canGoBack"], json!(false), "{clear}");

    teardown(root, guest, g);
}

#[test]
fn popup_target_created_emits_new_window_and_adopts_or_closes() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "popup_target_created_emits_new_window_and_adopts_or_closes",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup");
    let server = HttpServer::start();
    let popup_url = server.url("/popup");
    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": true, "javascriptEnabled": true, "javaScriptCanOpenWindowsAutomatically": true}}),
        )
        .expect("settings");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": "<html><body>host</body></html>"}),
        )
        .expect("load host");
    let opened = eval(&guest, &format!("String(window.open('{popup_url}'))"));
    assert_eq!(opened, "[object Window]");
    let first = guest
        .wait_event("newWindow", Duration::from_secs(3))
        .expect("newWindow event");
    assert_eq!(first["view"], json!(1), "{first}");
    assert_eq!(first["url"], json!(popup_url), "{first}");
    let target = first["targetId"].as_str().expect("targetId").to_string();
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 900, "height": 420, "density": 2.625, "targetId": target}),
        )
        .expect("adopt target");
    wait_eval_contains(&guest, 2, "document.body ? document.body.textContent : ''", "popup page");

    eval(&guest, &format!("String(window.open('{popup_url}?2'))"));
    let deadline = Instant::now() + Duration::from_secs(3);
    let second = loop {
        if let Some(ev) = guest
            .events()
            .into_iter()
            .find(|e| e["event"] == json!("newWindow") && e["targetId"] != json!(target))
        {
            break ev;
        }
        if Instant::now() >= deadline {
            panic!("second newWindow event never arrived");
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let second_target = second["targetId"].as_str().expect("targetId").to_string();
    guest
        .call(
            "view.closeWindow",
            json!({"view": 1, "targetId": second_target}),
        )
        .expect("close window");
    let closed = guest
        .call(
            "view.create",
            json!({"view": 3, "width": 900, "height": 420, "density": 2.625, "targetId": second_target}),
        )
        .expect_err("closed target cannot be adopted");
    assert_eq!(closed["code"], "NO_VIEW", "{closed}");

    let click_html = format!(
        "<!doctype html><html><body style='margin:0'><button id=b style='position:fixed;left:0;top:0;width:300px;height:200px;font-size:32px' onclick=\"window.__w=window.open('{popup_url}');document.title=window.__w?'opened':'blocked'\">open</button></body></html>"
    );
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": click_html}),
        )
        .expect("load click opener");
    wait_for("popup click button ready", Duration::from_secs(5), || {
        eval(&guest, "!!document.getElementById('b')") == "true"
    });
    guest
        .call("input.tap", json!({"view": 1, "x": 200, "y": 150}))
        .expect("tap popup opener");
    let click_event = wait_event_where(&guest, Duration::from_secs(5), |event| {
        event["event"] == json!("newWindow")
            && event["view"] == json!(1)
            && event["url"] == json!(popup_url)
            && event["isUserGesture"] == json!(true)
            && event["targetId"]
                .as_str()
                .is_some_and(|id| id != target && id != second_target)
    })
    .expect("newWindow for real click");
    let click_target = click_event["targetId"]
        .as_str()
        .expect("click targetId")
        .to_string();
    guest
        .call(
            "view.create",
            json!({"view": 4, "width": 900, "height": 420, "density": 2.625, "targetId": click_target}),
        )
        .expect("adopt real-click popup");
    wait_eval_contains(&guest, 4, "document.body ? document.body.textContent : ''", "popup page");

    teardown(root, guest, g);
}

#[test]
fn support_multiple_windows_false_blocks_popups() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "support_multiple_windows_false_blocks_popups",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("windows-off");
    let server = HttpServer::start();
    let blocked_url = server.url("/one");
    let allowed_url = server.url("/popup");
    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": false, "javascriptEnabled": true}}),
        )
        .expect("settings");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let blocked_html = format!(
        "<!doctype html><html><body style='margin:0'><button id=b style='position:fixed;left:0;top:0;width:300px;height:200px' onclick=\"window.__b=window.open('{blocked_url}');document.title=window.__b?'opened':'blocked'\">blocked</button></body></html>"
    );
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": blocked_html}),
        )
        .expect("load blocked host");
    wait_for("blocked control ready", Duration::from_secs(5), || {
        eval(&guest, "!!document.getElementById('b')") == "true"
    });
    guest
        .call("input.tap", json!({"view": 1, "x": 200, "y": 150}))
        .expect("tap blocked opener");
    wait_eval_contains(&guest, 1, "document.title", "blocked");

    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 900, "height": 420, "density": 2.625}),
        )
        .expect("create allowed view");
    let reply = guest
        .call(
            "view.settings",
            json!({"view": 2, "settings": {"supportMultipleWindows": true, "javascriptEnabled": true}}),
        )
        .expect("enable allowed windows");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let allowed_html = format!(
        "<!doctype html><html><body style='margin:0'><button id=b style='position:fixed;left:0;top:0;width:300px;height:200px' onclick=\"window.__b=window.open('{allowed_url}');document.title=window.__b?'opened':'blocked'\">allowed</button></body></html>"
    );
    guest
        .call(
            "view.loadData",
            json!({"view": 2, "mime": "text/html", "encoding": "utf8", "data": allowed_html}),
        )
        .expect("load allowed host");
    wait_for("allowed control ready", Duration::from_secs(5), || {
        eval_view(&guest, 2, "!!document.getElementById('b')") == "true"
    });
    guest
        .call("input.tap", json!({"view": 2, "x": 200, "y": 150}))
        .expect("tap allowed opener");
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow for allowed real click");
    assert_eq!(event["view"], json!(2), "{event}");
    assert_eq!(event["url"], json!(allowed_url), "{event}");
    assert_eq!(event["isUserGesture"], json!(true), "{event}");

    for path in ["/two", "/history-b"] {
        let barrier_url = server.url(path);
        guest
            .call("view.loadUrl", json!({"view": 1, "url": barrier_url}))
            .expect("blocked view pump barrier load");
        wait_event_where(&guest, Duration::from_secs(5), |event| {
            event["event"] == json!("navigation.finished")
                && event["view"] == json!(1)
                && event["url"] == json!(barrier_url)
        })
        .expect("blocked view pump barrier");
    }
    let blocked_windows: Vec<_> = guest
        .events()
        .into_iter()
        .filter(|e| e["event"] == json!("newWindow") && e["view"] == json!(1))
        .collect();
    assert!(
        blocked_windows.is_empty(),
        "flag off must not emit newWindow: {blocked_windows:?}"
    );
    teardown(root, guest, g);
}

#[test]
fn download_listener_event_carries_url_ua_disposition_mime_and_length() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "download_listener_event_carries_url_ua_disposition_mime_and_length",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("download");
    let hello = guest.hello();
    let ua = hello["engine"]["userAgent"]
        .as_str()
        .expect("engine userAgent")
        .to_string();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": "<a id=d href='data:text/plain,hello%20dl' download='note.txt'>dl</a>"}),
        )
        .expect("load");
    eval(&guest, "document.getElementById('d').click(); 'clicked'");
    let event = guest
        .wait_event("download.start", Duration::from_secs(3))
        .expect("download.start event");
    assert_eq!(event["view"], json!(1), "{event}");
    assert_eq!(event["url"], json!("data:text/plain,hello%20dl"), "{event}");
    assert_eq!(event["userAgent"], json!(ua), "{event}");
    assert_eq!(
        event["contentDisposition"],
        json!("attachment; filename=\"note.txt\""),
        "{event}"
    );
    assert_eq!(event["mimeType"], json!("text/plain"), "{event}");
    assert_eq!(event["contentLength"], json!(-1), "{event}");
    teardown(root, guest, g);
}

#[test]
fn cookie_ops_round_trip_in_browser_context_and_flush_is_ephemeral() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "cookie_ops_round_trip_in_browser_context_and_flush_is_ephemeral",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("cookies");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings");
    guest
        .call(
            "cookie.set",
            json!({"url": "http://example.test/path", "value": "session=one; Path=/"}),
        )
        .expect("set session cookie");
    guest
        .call(
            "cookie.set",
            json!({"url": "http://example.test/path", "value": "persist=two; Max-Age=3600; Path=/"}),
        )
        .expect("set persistent cookie");
    assert_eq!(
        guest
            .call("cookie.get", json!({"url": "http://example.test/path"}))
            .expect("get"),
        json!({"value": "session=one; persist=two"})
    );
    assert_eq!(
        guest.call("cookie.has", json!({})).expect("has"),
        json!({"has": true})
    );
    let flush = guest.call("cookie.flush", json!({})).expect("flush");
    assert_eq!(flush, json!({"persisted": false, "ephemeral": true}));
    let removed = guest
        .call("cookie.removeSession", json!({}))
        .expect("remove session");
    assert_eq!(removed["removed"], json!(1), "{removed}");
    assert_eq!(
        guest
            .call("cookie.get", json!({"url": "http://example.test/path"}))
            .expect("get"),
        json!({"value": "persist=two"})
    );
    guest
        .call("cookie.removeAll", json!({}))
        .expect("remove all");
    assert_eq!(
        guest
            .call("cookie.get", json!({"url": "http://example.test/path"}))
            .expect("get"),
        json!({"value": Value::Null})
    );
    assert_eq!(
        guest.call("cookie.has", json!({})).expect("has"),
        json!({"has": false})
    );
    guest
        .call(
            "cookie.set",
            json!({"url": "http://127.0.0.1:1/", "value": "shared=yes; Path=/"}),
        )
        .expect("set loopback cookie");
    let bad = guest
        .call("cookie.set", json!({"url": "http://example.test/", "value": "noequals"}))
        .expect_err("bad cookie");
    assert_eq!(bad["code"], "BAD_REQUEST", "{bad}");
    guest
        .call("cookie.set", json!({"url": server.url("/cookies"), "value": "page=seen; Path=/"}))
        .expect("set page cookie");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/cookies")}))
        .expect("load cookie page");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('c').textContent",
        "page=seen",
    );
    teardown(root, guest, g);
}

#[test]
fn mixed_content_mode_blocks_insecure_subresources() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "mixed_content_mode_blocks_insecure_subresources",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let Some(lan) = local_non_loopback() else {
        return;
    };
    let (root, g, guest) = setup("mixed");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings");

    for (mode, n) in [(None, "default"), (Some(2), "mode2"), (Some(1), "mode1"), (Some(0), "mode0")] {
        if let Some(mode) = mode {
            let reply = guest
                .call(
                    "view.settings",
                    json!({"view": 1, "settings": {"mixedContentMode": mode}}),
                )
                .expect("set mixed content mode");
            assert_eq!(reply["applied"], json!(["mixedContentMode"]), "{reply}");
        }
        server.clear_paths();
        guest
            .call(
                "view.loadUrl",
                json!({"view": 1, "url": server.url(&format!("/mixed?host={lan}&n={n}"))}),
            )
            .expect("load loopback page");
        wait_for("page loaded", Duration::from_secs(5), || {
            eval(&guest, "location.href").contains(&format!("n={n}"))
        });
        wait_for("script ran", Duration::from_secs(5), || {
            eval(&guest, "String(window.__ran === true)") == "true"
        });
        let paths = server.paths();
        assert!(
            paths.iter().any(|p| p.starts_with(&format!("/img.png?n={n}"))),
            "loopback http parent must load image for {n}: {paths:?}"
        );
        assert!(
            paths.iter().any(|p| p.starts_with(&format!("/s.js?n={n}"))),
            "loopback http parent must load script for {n}: {paths:?}"
        );
    }

    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/one")}))
        .expect("top-level navigation to http must not be mixed-content blocked");
    wait_eval_contains(&guest, 1, "location.href", "/one");
    let fallback = guest
        .call("view.settings", json!({"view": 1, "settings": {"mixedContentMode": 3}}))
        .expect("settings accepts unknown mode as never allow");
    assert_eq!(fallback["applied"], json!(["mixedContentMode"]), "{fallback}");
    assert_eq!(fallback["rejected"], json!([]), "{fallback}");

    teardown(root, guest, g);
}

#[test]
fn mixed_content_blocks_insecure_subresources_of_https_document() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "mixed_content_blocks_insecure_subresources_of_https_document",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let Some(lan) = local_non_loopback() else {
        return;
    };
    let (root, g, guest) = setup("mixed-https");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings");
    for (mode, expect_img, expect_js, tag) in
        [(1, false, false, "m1"), (2, true, false, "m2"), (0, true, true, "m0")]
    {
        let reply = guest
            .call(
                "view.settings",
                json!({"view": 1, "settings": {"mixedContentMode": mode}}),
            )
            .expect("set mixed mode");
        assert_eq!(reply["applied"], json!(["mixedContentMode"]), "{reply}");
        server.clear_paths();
        let html = format!(
            "<!doctype html><html><body><h1>https doc</h1><img id=i src='http://{lan}:{}/img.png?n={tag}'><script src='http://{lan}:{}/s.js?n={tag}'></script></body></html>",
            server.addr.port(),
            server.addr.port()
        );
        guest
            .call(
                "view.loadData",
                json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": html, "baseUrl": "https://example.test/"}),
            )
            .expect("load https base document");
        std::thread::sleep(Duration::from_millis(400));
        let paths = server.paths();
        assert_eq!(
            paths.iter().any(|p| p.starts_with(&format!("/img.png?n={tag}"))),
            expect_img,
            "mode {mode} passive image: {paths:?}"
        );
        assert_eq!(
            paths.iter().any(|p| p.starts_with(&format!("/s.js?n={tag}"))),
            expect_js,
            "mode {mode} active script: {paths:?}"
        );
    }
    teardown(root, guest, g);
}

#[test]
fn closed_popup_does_not_hit_one_shot_url_before_same_view_load() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "closed_popup_does_not_hit_one_shot_url_before_same_view_load",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("one-shot");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": true, "javascriptEnabled": true, "javaScriptCanOpenWindowsAutomatically": true}}),
        )
        .expect("settings");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": "<html><body>opener</body></html>"}),
        )
        .expect("load opener");
    let url = server.url("/one");
    server.clear_paths();
    eval(&guest, &format!("String(window.open('{url}'))"));
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow event");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        server.paths().is_empty(),
        "paused popup must not request the URL: {:?}",
        server.paths()
    );
    guest
        .call("view.closeWindow", json!({"view": 1, "targetId": target}))
        .expect("close popup");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": url}))
        .expect("same-view load");
    wait_eval_contains(&guest, 1, "document.body ? document.body.textContent : ''", "page one");
    let hits = server.paths().iter().filter(|p| *p == "/one").count();
    assert_eq!(hits, 1, "one-shot URL must be requested exactly once: {:?}", server.paths());
    teardown(root, guest, g);
}

#[test]
fn provider_settings_surface_is_applied_and_typed() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "provider_settings_surface_is_applied_and_typed",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("settings");
    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": true, "mixedContentMode": 2, "acceptThirdPartyCookies": false}}),
        )
        .expect("settings");
    assert_eq!(
        reply["applied"],
        json!(["acceptThirdPartyCookies", "mixedContentMode", "supportMultipleWindows"]),
        "{reply}"
    );
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let bad = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": "yes"}}),
        )
        .expect_err("wrong type");
    assert_eq!(bad["code"], "BAD_REQUEST", "{bad}");
    let bad = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"acceptThirdPartyCookies": 1}}),
        )
        .expect_err("wrong type");
    assert_eq!(bad["code"], "BAD_REQUEST", "{bad}");
    teardown(root, guest, g);
}

#[test]
fn renderer_history_same_and_cross_document_wire_events() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "renderer_history_same_and_cross_document_wire_events",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("history-wire");
    let server = HttpServer::start();
    let a_url = server.url("/history-a");
    let b_url = server.url("/history-b");
    let pushed_url = server.url("/history-a/pushed");
    let replaced_url = server.url("/history-a/replaced");
    let hash_url = format!("{replaced_url}#section");
    let nav_events = |from: usize| -> Vec<Value> {
        guest
            .events()
            .into_iter()
            .skip(from)
            .filter(|ev| {
                ev["view"] == json!(1)
                    && ev["event"]
                        .as_str()
                        .is_some_and(|name| name.starts_with("navigation."))
            })
            .collect()
    };
    let wait_finished = |from: usize, url: &str, title: &str| {
        wait_for(
            &format!("finished {url} ({title})"),
            Duration::from_secs(5),
            || {
                guest.events().into_iter().skip(from).any(|ev| {
                    ev["event"] == json!("navigation.finished")
                        && ev["view"] == json!(1)
                        && ev["url"] == json!(url)
                        && ev["title"] == json!(title)
                })
            },
        );
    };
    let wait_route = |from: usize, url: &str| {
        wait_for(&format!("route {url}"), Duration::from_secs(5), || {
            guest.events().into_iter().skip(from).any(|ev| {
                ev["event"] == json!("navigation.routeChanged")
                    && ev["view"] == json!(1)
                    && ev["url"] == json!(url)
            })
        });
    };
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": a_url}))
        .expect("load history a");
    assert_eq!(reply["url"], json!(a_url), "{reply}");
    assert_eq!(reply["title"], json!("History A"), "{reply}");
    wait_finished(0, &a_url, "History A");

    let before_push = guest.events().len();
    eval(&guest, "history.pushState(null, '', '/history-a/pushed'); 'pushed'");
    wait_route(before_push, &pushed_url);
    let pushed = nav_events(before_push);
    assert_eq!(pushed.len(), 1, "a pushed path must not finish: {pushed:?}");
    assert_eq!(pushed[0]["title"], json!("History A"), "{pushed:?}");

    let before_replace = guest.events().len();
    eval(
        &guest,
        "history.replaceState(null, '', '/history-a/replaced'); 'replaced'",
    );
    wait_route(before_replace, &replaced_url);

    // The hash finish below is the ordering barrier for both routes: neither
    // may have finished before it.
    let before_hash = guest.events().len();
    eval(&guest, "location.hash = 'section'; 'hash'");
    wait_finished(before_hash, &hash_url, "History A");
    let replaced = nav_events(before_replace);
    assert_eq!(
        replaced
            .iter()
            .map(|ev| ev["event"].as_str().unwrap_or(""))
            .collect::<Vec<_>>(),
        ["navigation.routeChanged", "navigation.finished"],
        "a replaced path must not finish: {replaced:?}"
    );
    let hashed = nav_events(before_hash);
    let finished: Vec<Value> = hashed
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.finished"))
        .cloned()
        .collect();
    assert_eq!(finished.len(), 1, "{hashed:?}");
    assert_eq!(finished[0]["url"], json!(hash_url), "{finished:?}");
    assert_eq!(finished[0]["title"], json!("History A"), "{finished:?}");
    assert!(hashed
        .iter()
        .all(|ev| ev["event"] == json!("navigation.finished")));

    let before_back = guest.events().len();
    eval(&guest, "history.back(); 'back'");
    wait_finished(before_back, &replaced_url, "History A");
    let backed = nav_events(before_back);
    let finished: Vec<Value> = backed
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.finished"))
        .cloned()
        .collect();
    assert_eq!(finished.len(), 1, "{backed:?}");
    assert_eq!(finished[0]["url"], json!(replaced_url), "{finished:?}");
    assert!(backed
        .iter()
        .all(|ev| ev["event"] == json!("navigation.finished")));
    assert_eq!(eval(&guest, "location.href"), replaced_url);

    let before_load_b = guest.events().len();
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": b_url}))
        .expect("load history b");
    assert_eq!(reply["url"], json!(b_url), "{reply}");
    assert_eq!(reply["title"], json!("History B"), "{reply}");
    wait_finished(before_load_b, &b_url, "History B");
    let before_cross_back = guest.events().len();
    eval(&guest, "history.back(); 'back'");
    wait_finished(before_cross_back, &replaced_url, "History A");
    let cross_back = nav_events(before_cross_back);
    let committed: Vec<Value> = cross_back
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.committed"))
        .cloned()
        .collect();
    assert!(
        committed
            .iter()
            .any(|ev| ev["url"] == json!(replaced_url)),
        "{cross_back:?}"
    );
    let finished: Vec<Value> = cross_back
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.finished"))
        .cloned()
        .collect();
    assert_eq!(finished.len(), 1, "{cross_back:?}");
    assert_eq!(finished[0]["url"], json!(replaced_url), "{finished:?}");
    assert!(
        cross_back
            .iter()
            .all(|ev| ev["event"] != json!("navigation.failed")),
        "{cross_back:?}"
    );
    let before_cross_forward = guest.events().len();
    eval(&guest, "history.forward(); 'forward'");
    wait_finished(before_cross_forward, &b_url, "History B");
    let cross_forward = nav_events(before_cross_forward);
    let finished: Vec<Value> = cross_forward
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.finished"))
        .cloned()
        .collect();
    assert_eq!(finished.len(), 1, "{cross_forward:?}");
    assert_eq!(finished[0]["url"], json!(b_url), "{finished:?}");
    assert_eq!(finished[0]["title"], json!("History B"), "{finished:?}");
    assert!(
        cross_forward
            .iter()
            .all(|ev| ev["event"] != json!("navigation.failed")),
        "{cross_forward:?}"
    );
    assert_eq!(eval(&guest, "location.href"), b_url);
    teardown(root, guest, g);
}

fn require_w2_engine(test: &str) -> bool {
    raydo_test_support::require_prereq(
        engine_test_enabled(),
        test,
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_some()
}

fn load_cache_page(guest: &WireGuest, view: i64, server: &HttpServer, tag: &str) {
    guest
        .call(
            "view.loadUrl",
            json!({"view": view, "url": server.url(&format!("/cache-page?step={tag}"))}),
        )
        .unwrap_or_else(|e| panic!("load cache page {tag}: {e}"));
    wait_eval_contains(
        guest,
        view,
        "String(window.__cacheRan === true)",
        "true",
    );
}

#[test]
fn clear_cache_false_and_true_evict_http_cache_without_state_loss() {
    if !require_w2_engine("clear_cache_false_and_true_evict_http_cache_without_state_loss") {
        return;
    }
    let (root, g, guest) = setup("cc-flags");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true, "domStorageEnabled": true}}),
        )
        .expect("settings");
    load_cache_page(&guest, 1, &server, "cold");
    assert_eq!(server.count_path("/cache.js"), 1, "cold script fetch");
    load_cache_page(&guest, 1, &server, "warm");
    assert_eq!(
        server.count_path("/cache.js"),
        1,
        "second load must reuse the HTTP cache before clear"
    );

    eval(
        &guest,
        "document.cookie = 'raydo_cache=keep; path=/; max-age=3600'; \
         localStorage.setItem('raydo_cache_ls', 'keep_ls'); \
         window.__cacheToken = 'alive'; 'ok'",
    );
    let url_before = eval(&guest, "location.href");
    let history_before = eval(&guest, "String(history.length)");
    let events_before = guest.events().len();

    let cleared = guest
        .call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": false}),
        )
        .expect("view.clearCache false");
    assert_eq!(
        cleared,
        json!({"view": 1, "includeDiskFiles": false, "cleared": true})
    );
    std::thread::sleep(Duration::from_millis(150));
    let nav_events: Vec<Value> = guest
        .events()
        .into_iter()
        .skip(events_before)
        .filter(|event| {
            event["event"]
                .as_str()
                .is_some_and(|name| name.starts_with("navigation."))
        })
        .collect();
    assert!(
        nav_events.is_empty(),
        "clearCache must not navigate: {nav_events:?}"
    );
    assert_eq!(
        eval(&guest, "String(window.__cacheToken || null)"),
        "alive",
        "live document must survive clearCache"
    );
    assert_eq!(eval(&guest, "location.href"), url_before);
    assert_eq!(eval(&guest, "String(history.length)"), history_before);
    assert!(
        eval(&guest, "String(document.cookie)").contains("raydo_cache=keep"),
        "cookie must survive clearCache"
    );
    assert_eq!(
        eval(&guest, "String(localStorage.getItem('raydo_cache_ls'))"),
        "keep_ls",
        "localStorage must survive clearCache"
    );

    load_cache_page(&guest, 1, &server, "after-false");
    assert_eq!(
        server.count_path("/cache.js"),
        2,
        "clearCache(false) must evict the cached script"
    );
    load_cache_page(&guest, 1, &server, "after-false-warm");
    assert_eq!(
        server.count_path("/cache.js"),
        2,
        "warm load after clearCache(false) must hit again"
    );

    let cleared_true = guest
        .call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": true}),
        )
        .expect("view.clearCache true");
    assert_eq!(
        cleared_true,
        json!({"view": 1, "includeDiskFiles": true, "cleared": true})
    );
    load_cache_page(&guest, 1, &server, "after-true");
    assert_eq!(
        server.count_path("/cache.js"),
        3,
        "clearCache(true) must evict the cached script"
    );
    teardown(root, guest, g);
}

#[test]
fn clear_cache_invalid_responses_and_view_teardown() {
    if !require_w2_engine("clear_cache_invalid_responses_and_view_teardown") {
        return;
    }
    let (root, g, guest) = setup("cc-invalid");
    for bad in [
        json!({}),
        json!({"includeDiskFiles": "false"}),
        json!({"includeDiskFiles": 1}),
        json!({"includeDiskFiles": null}),
        json!({"includeDiskFiles": []}),
    ] {
        let mut params = bad;
        params["view"] = json!(1);
        let err = guest
            .call("view.clearCache", params)
            .expect_err("invalid includeDiskFiles must be rejected");
        assert_eq!(err["code"], json!("BAD_REQUEST"), "{err}");
    }
    let unknown = guest
        .call(
            "view.clearCache",
            json!({"view": 99, "includeDiskFiles": false}),
        )
        .expect_err("unknown view must fail");
    assert_eq!(unknown["code"], json!("NO_VIEW"), "{unknown}");

    guest
        .call("view.destroy", json!({"view": 1}))
        .expect("view.destroy");
    let destroyed = guest
        .call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": true}),
        )
        .expect_err("destroyed view must fail");
    assert_eq!(destroyed["code"], json!("NO_VIEW"), "{destroyed}");

    guest
        .call(
            "view.create",
            json!({"view": 1, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("view.create after teardown");
    let recreated = guest
        .call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": true}),
        )
        .expect("clearCache after view teardown and recreate");
    assert_eq!(
        recreated,
        json!({"view": 1, "includeDiskFiles": true, "cleared": true})
    );
    teardown(root, guest, g);
}

#[test]
fn clear_cache_cold_before_first_navigation_ordering() {
    if !require_w2_engine("clear_cache_cold_before_first_navigation_ordering") {
        return;
    }
    let (root, g, guest) = setup("cc-cold");
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("view.create view 2");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings view 1");
    guest
        .call(
            "view.settings",
            json!({"view": 2, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings view 2");

    // View 1 warms the Session's shared BrowserContext cache.
    load_cache_page(&guest, 1, &server, "view1-warmup");
    assert_eq!(server.count_path("/cache.js"), 1);

    // View 2 has never navigated; clearCache on it runs before its first load.
    assert_eq!(
        eval_view(&guest, 2, "location.href"),
        "about:blank",
        "view 2 must still be cold before its first navigation"
    );
    let events_before = guest.events().len();
    let cleared = guest
        .call(
            "view.clearCache",
            json!({"view": 2, "includeDiskFiles": true}),
        )
        .expect("cold view clearCache before first navigation");
    assert_eq!(
        cleared,
        json!({"view": 2, "includeDiskFiles": true, "cleared": true})
    );
    assert_eq!(
        eval_view(&guest, 2, "location.href"),
        "about:blank",
        "clearCache must not navigate the cold view"
    );
    let nav_events: Vec<Value> = guest
        .events()
        .into_iter()
        .skip(events_before)
        .filter(|event| event["event"] == json!("navigation.committed"))
        .collect();
    assert!(nav_events.is_empty(), "clearCache navigated: {nav_events:?}");

    // The first navigation of view 2 must see the clear: the shared context
    // cache was emptied before that load started, so the script refetches.
    load_cache_page(&guest, 2, &server, "view2-first-navigation");
    assert_eq!(
        server.count_path("/cache.js"),
        2,
        "first navigation after cold View 2 clear must fetch cold"
    );
    load_cache_page(&guest, 2, &server, "view2-warm");
    assert_eq!(
        server.count_path("/cache.js"),
        2,
        "view 2 next load must reuse the cache again"
    );
    teardown(root, guest, g);
}

#[test]
fn clear_cache_simultaneous_contexts_stay_isolated() {
    if !require_w2_engine("clear_cache_simultaneous_contexts_stay_isolated") {
        return;
    }
    let shared = Shared::start("cc-simul");
    let server = HttpServer::start();
    for guest in [&shared.a, &shared.b] {
        guest
            .call(
                "view.settings",
                json!({"view": 1, "settings": {"javascriptEnabled": true, "domStorageEnabled": true}}),
            )
            .expect("settings");
    }
    load_cache_page(&shared.a, 1, &server, "a-cold");
    assert_eq!(server.count_path("/cache.js"), 1);
    load_cache_page(&shared.a, 1, &server, "a-warm");
    assert_eq!(server.count_path("/cache.js"), 1);
    load_cache_page(&shared.b, 1, &server, "b-cold");
    assert_eq!(server.count_path("/cache.js"), 2);
    load_cache_page(&shared.b, 1, &server, "b-warm");
    assert_eq!(server.count_path("/cache.js"), 2);

    eval_view(
        &shared.a,
        1,
        "document.cookie = 'raydo_ctx=keep_a; path=/; max-age=3600'; \
         localStorage.setItem('raydo_ctx_ls', 'keep_a'); 'ok'",
    );

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let a = Arc::clone(&shared.a);
    let b = Arc::clone(&shared.b);
    let ba = Arc::clone(&barrier);
    let a_clear = std::thread::spawn(move || {
        ba.wait();
        a.call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": false}),
        )
    });
    let bb = Arc::clone(&barrier);
    let b_clear = std::thread::spawn(move || {
        bb.wait();
        b.call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": true}),
        )
    });
    assert_eq!(
        a_clear.join().expect("A clear thread").expect("A clear"),
        json!({"view": 1, "includeDiskFiles": false, "cleared": true})
    );
    assert_eq!(
        b_clear.join().expect("B clear thread").expect("B clear"),
        json!({"view": 1, "includeDiskFiles": true, "cleared": true})
    );
    assert_eq!(
        server.count_path("/cache.js"),
        2,
        "clearCache must not fetch or navigate"
    );
    assert_eq!(
        eval_view(
            &shared.a,
            1,
            "document.cookie + '|' + localStorage.getItem('raydo_ctx_ls') + '|' \
             + (window.__cacheRan === true ? 'alive' : 'lost')"
        ),
        "raydo_ctx=keep_a|keep_a|alive",
        "A state and live document must survive its clearCache"
    );

    load_cache_page(&shared.a, 1, &server, "a-after-both");
    assert_eq!(server.count_path("/cache.js"), 3);
    load_cache_page(&shared.a, 1, &server, "a-after-both-warm");
    assert_eq!(server.count_path("/cache.js"), 3);
    load_cache_page(&shared.b, 1, &server, "b-after-both");
    assert_eq!(server.count_path("/cache.js"), 4);
    load_cache_page(&shared.b, 1, &server, "b-after-both-warm");
    assert_eq!(server.count_path("/cache.js"), 4);

    // Simultaneous A clear and B warm navigation: B's context is untouched.
    let b_url = server.url("/cache-page?step=b-during-a-clear");
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let a = Arc::clone(&shared.a);
    let b = Arc::clone(&shared.b);
    let ba = Arc::clone(&barrier);
    let a_clear = std::thread::spawn(move || {
        ba.wait();
        a.call(
            "view.clearCache",
            json!({"view": 1, "includeDiskFiles": false}),
        )
    });
    let bb = Arc::clone(&barrier);
    let b_load = std::thread::spawn(move || {
        bb.wait();
        b.call("view.loadUrl", json!({"view": 1, "url": b_url}))
    });
    assert_eq!(
        a_clear.join().expect("A clear thread").expect("A clear"),
        json!({"view": 1, "includeDiskFiles": false, "cleared": true})
    );
    b_load
        .join()
        .expect("B load thread")
        .expect("B load during A clear");
    wait_eval_contains(
        &shared.b,
        1,
        "String(window.__cacheRan === true)",
        "true",
    );
    assert_eq!(
        server.count_path("/cache.js"),
        4,
        "B must stay warm during simultaneous A clear"
    );
    load_cache_page(&shared.a, 1, &server, "a-after-simultaneous-clear");
    assert_eq!(
        server.count_path("/cache.js"),
        5,
        "A must refetch cold after its clear"
    );

    for guest in [&shared.a, &shared.b] {
        guest
            .call("view.destroy", json!({"view": 1}))
            .expect("view.destroy");
        let err = guest
            .call(
                "view.clearCache",
                json!({"view": 1, "includeDiskFiles": false}),
            )
            .expect_err("clearCache after teardown must fail");
        assert_eq!(err["code"], json!("NO_VIEW"), "{err}");
    }
    shared.finish();
}

#[test]
fn page_requests_carry_the_headers_the_body_and_the_base_url_of_the_app() {
    if !require_w2_engine("page_requests_carry_the_headers_the_body_and_the_base_url_of_the_app") {
        return;
    }
    let (root, g, guest) = setup("loads");
    let server = HttpServer::start();
    let echo = server.url("/echo");
    let load = |params: Value| {
        guest.call("view.loadUrl", params).expect("load");
        eval(&guest, "document.body.innerText")
    };
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");

    for intercepted in [false, true] {
        guest
            .call("view.setInterceptAll", json!({"view": 1, "enabled": intercepted}))
            .expect("intercept");
        let plain = load(json!({"view": 1, "url": echo, "headers": {"X-App": "one"}}));
        assert!(plain.starts_with("GET /echo"), "{plain}");
        assert!(plain.contains("X-App: one"), "intercepted={intercepted}: {plain}");
        let posted = load(json!({"view": 1, "url": echo, "postB64": "YT0xJmI9Mg=="}));
        assert!(posted.starts_with("POST /echo"), "intercepted={intercepted}: {posted}");
        assert!(posted.ends_with("a=1&b=2"), "intercepted={intercepted}: {posted}");
        assert!(!posted.contains("X-App"), "headers of an older load: {posted}");
    }

    guest
        .call(
            "view.loadData",
            json!({
                "view": 1, "data": "<title>local</title><a href='next'>next</a>",
                "mime": "text/html", "encoding": "utf8",
                "baseUrl": "https://cards.example.invalid/deck/one",
            }),
        )
        .expect("loadData");
    assert_eq!(
        eval(&guest, "[location.origin, document.querySelector('a').href].join(' ')"),
        "https://cards.example.invalid https://cards.example.invalid/deck/next"
    );
    teardown(root, guest, g);
}

#[test]
fn blocked_network_loads_still_ask_the_app() {
    if !require_w2_engine("blocked_network_loads_still_ask_the_app") {
        return;
    }
    let (root, g, guest) = setup("blocked");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true, "blockNetworkLoads": true}}),
        )
        .expect("settings");
    guest
        .call("view.setInterceptAll", json!({"view": 1, "enabled": true}))
        .expect("intercept");
    guest.set_intercept_file(
        &server.url("/app.js"),
        json!({
            "action": "fulfill", "status": 200, "mime": "application/javascript",
            "bodyB64": "d2luZG93LmZyb21BcHAgPSB0cnVlOw==",
        }),
    );
    guest
        .call(
            "view.loadData",
            json!({
                "view": 1, "mime": "text/html", "encoding": "utf8",
                "baseUrl": server.url("/page"),
                "data": "<script src='app.js'></script><script src='s.js'></script>",
            }),
        )
        .expect("loadData");
    assert_eq!(
        eval(&guest, "[window.fromApp === true, window.__ran === true].join(' ')"),
        "true false"
    );
    assert_eq!(server.paths(), Vec::<String>::new(), "a blocked request left the engine");
    teardown(root, guest, g);
}

#[test]
fn an_open_dialog_keeps_the_view_usable_until_the_app_answers() {
    if !require_w2_engine("an_open_dialog_keeps_the_view_usable_until_the_app_answers") {
        return;
    }
    let (root, g, guest) = setup("dialog");
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");
    guest
        .call(
            "view.loadData",
            json!({
                "view": 1, "mime": "text/html", "encoding": "utf8",
                "data": "<script>setTimeout(() => { window.answer = confirm('Delete?'); }, 50)</script>",
            }),
        )
        .expect("loadData");
    guest.render(1);
    let dialog = guest
        .wait_event("js.dialog", Duration::from_secs(5))
        .expect("js.dialog");
    assert_eq!(dialog["kind"], json!("confirm"));
    assert_eq!(dialog["message"], json!("Delete?"));

    let started = Instant::now();
    guest.render(1);
    guest
        .call("input.setFocus", json!({"view": 1, "focused": false}))
        .expect("focus");
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());

    guest
        .call("view.answerDialog", json!({"view": 1, "accept": true}))
        .expect("answer");
    wait_eval_contains(&guest, 1, "String(window.answer)", "true");
    teardown(root, guest, g);
}

#[test]
fn file_chooser_supplies_selected_files_and_handles_cancel() {
    if !require_w2_engine("file_chooser_supplies_selected_files_and_handles_cancel") {
        return;
    }
    let (root, g, guest) = setup("file-chooser");
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");
    let html = r#"<!doctype html><body style='margin:0'>
<button id=b1 style='position:fixed;top:0;left:0;width:300px;height:120px' onclick='f1.click()'>Single</button>
<button id=b2 style='position:fixed;top:140px;left:0;width:300px;height:120px' onclick='f2.click()'>Multi</button>
<button id=b3 style='position:fixed;top:280px;left:0;width:300px;height:120px' onclick='f3.click()'>Cancel</button>
<input id=f1 type=file accept='text/plain, .json' capture title='Pick doc' style='display:none'>
<input id=f2 type=file multiple style='display:none'>
<input id=f3 type=file style='display:none'>
<script>
window.res = '';
async function dump(el, tag) {
  const parts = [];
  for (const f of el.files) {
    parts.push(f.name + '|' + f.type + '|' + (await f.text()));
  }
  window.res = tag + ':' + parts.join(';');
}
f1.addEventListener('change', () => dump(f1, 'single'));
f2.addEventListener('change', () => dump(f2, 'multi'));
f3.addEventListener('change', () => dump(f3, 'changed'));
f3.addEventListener('cancel', () => { window.res = 'cancelled:' + f3.files.length; });
</script></body>"#;
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": html}),
        )
        .expect("loadData");
    guest.render(1);

    guest
        .call("input.tap", json!({"view": 1, "x": 100.0, "y": 50.0}))
        .expect("tap single");
    let ev1 = guest
        .wait_event("fileChooser.open", Duration::from_secs(5))
        .expect("fileChooser.open single");
    assert_eq!(ev1["mode"], json!("single"), "{ev1}");
    assert_eq!(ev1["accept"], json!(["text/plain", ".json"]), "{ev1}");
    assert_eq!(ev1["capture"], json!(true), "{ev1}");
    assert_eq!(ev1["title"], json!("Pick doc"), "{ev1}");
    assert_eq!(ev1["filenameHint"], json!(null), "{ev1}");
    let req1 = ev1["requestId"].as_str().expect("requestId").to_string();
    let ans1 = guest
        .call(
            "view.answerFileChooser",
            json!({
                "view": 1,
                "requestId": req1,
                "files": [{"name": "note", "mime": "text/plain", "dataB64": "aGVsbG8gd29ybGQ="}],
            }),
        )
        .expect("answer single");
    assert_eq!(ans1["applied"], json!(true), "{ans1}");
    assert_eq!(ans1["count"], json!(1), "{ans1}");
    wait_eval_contains(&guest, 1, "window.res", "single:note|text/plain|hello world");

    let before_multi = guest.events().len();
    guest
        .call("input.tap", json!({"view": 1, "x": 100.0, "y": 450.0}))
        .expect("tap multi");
    wait_for("multi chooser", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_multi)
            .any(|ev| ev["event"] == json!("fileChooser.open"))
    });
    let ev2 = guest
        .events()
        .into_iter()
        .skip(before_multi)
        .find(|ev| ev["event"] == json!("fileChooser.open"))
        .expect("ev2");
    assert_eq!(ev2["mode"], json!("multiple"), "{ev2}");
    assert_eq!(ev2["accept"], json!([]), "{ev2}");
    assert_eq!(ev2["capture"], json!(false), "{ev2}");
    let req2 = ev2["requestId"].as_str().expect("requestId").to_string();
    let ans2 = guest
        .call(
            "view.answerFileChooser",
            json!({
                "view": 1,
                "requestId": req2,
                "files": [
                    {"name": "a.txt", "mime": "text/plain", "dataB64": "b25l"},
                    {"name": "b.json", "mime": "application/json", "dataB64": "eyJ4IjoxfQ=="},
                ],
            }),
        )
        .expect("answer multi");
    assert_eq!(ans2["count"], json!(2), "{ans2}");
    wait_eval_contains(
        &guest,
        1,
        "window.res",
        "multi:a.txt|text/plain|one;b.json|application/json|{\"x\":1}",
    );

    let before_cancel = guest.events().len();
    guest
        .call("input.tap", json!({"view": 1, "x": 100.0, "y": 850.0}))
        .expect("tap cancel");
    wait_for("cancel chooser", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_cancel)
            .any(|ev| ev["event"] == json!("fileChooser.open"))
    });
    let ev3 = guest
        .events()
        .into_iter()
        .skip(before_cancel)
        .find(|ev| ev["event"] == json!("fileChooser.open"))
        .expect("ev3");
    let req3 = ev3["requestId"].as_str().expect("requestId").to_string();
    let ans3 = guest
        .call(
            "view.answerFileChooser",
            json!({"view": 1, "requestId": req3, "files": []}),
        )
        .expect("answer cancel");
    assert_eq!(ans3["cancelled"], json!(true), "{ans3}");
    wait_eval_contains(&guest, 1, "window.res", "cancelled:0");

    let err = guest
        .call(
            "view.answerFileChooser",
            json!({"view": 1, "requestId": req3, "files": []}),
        )
        .expect_err("reused requestId must fail");
    assert_eq!(err["code"], json!("BAD_REQUEST"), "{err}");
    teardown(root, guest, g);
}

#[test]
fn geolocation_requests_deliver_fixes_watches_and_errors() {
    if !require_w2_engine("geolocation_requests_deliver_fixes_watches_and_errors") {
        return;
    }
    let (root, g, guest) = setup("geolocation");
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");
    let html = r#"<!doctype html><body><script>
window.log = [];
window.askOne = () => {
  navigator.geolocation.getCurrentPosition(
    p => window.log.push('pos:' + p.coords.latitude.toFixed(4) + ',' + p.coords.longitude.toFixed(4) + ':' + p.coords.accuracy),
    e => window.log.push('err:' + e.code + ':' + e.message)
  );
};
window.startWatch = () => {
  window.wid = navigator.geolocation.watchPosition(
    p => window.log.push('watch:' + p.coords.latitude.toFixed(4) + ',' + p.coords.longitude.toFixed(4)),
    e => window.log.push('werr:' + e.code)
  );
  return window.wid;
};
window.stopWatch = () => { navigator.geolocation.clearWatch(window.wid); };
</script></body>"#;
    guest
        .call(
            "view.loadData",
            json!({
                "view": 1, "mime": "text/html", "encoding": "utf8",
                "baseUrl": "https://geo.example.invalid/page",
                "data": html,
            }),
        )
        .expect("loadData");

    eval(&guest, "window.askOne(); 'asked'");
    let ev1 = guest
        .wait_event("geolocation.request", Duration::from_secs(5))
        .expect("geo req 1");
    assert_eq!(ev1["origin"], json!("https://geo.example.invalid"), "{ev1}");
    assert_eq!(ev1["secure"], json!(true), "{ev1}");
    assert_eq!(ev1["watch"], json!(false), "{ev1}");
    let id1 = ev1["requestId"].as_i64().expect("id1");
    guest
        .call(
            "view.answerGeolocation",
            json!({"view": 1, "requestId": id1, "ok": false, "code": 1, "message": "denied"}),
        )
        .expect("deny geo");
    wait_eval_contains(&guest, 1, "window.log.join('|')", "err:1:denied");

    let before_watch = guest.events().len();
    eval(&guest, "String(window.startWatch())");
    wait_for("watch request", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_watch)
            .any(|ev| ev["event"] == json!("geolocation.request"))
    });
    let ev2 = guest
        .events()
        .into_iter()
        .skip(before_watch)
        .find(|ev| ev["event"] == json!("geolocation.request"))
        .expect("ev2");
    assert_eq!(ev2["watch"], json!(true), "{ev2}");
    let id2 = ev2["requestId"].as_i64().expect("id2");
    guest
        .call(
            "view.answerGeolocation",
            json!({"view": 1, "requestId": id2, "ok": true, "keep": true, "latitude": 37.4220, "longitude": -122.0841, "accuracy": 4.0}),
        )
        .expect("fix 1");
    wait_eval_contains(&guest, 1, "window.log.join('|')", "watch:37.4220,-122.0841");
    guest
        .call(
            "view.answerGeolocation",
            json!({"view": 1, "requestId": id2, "ok": true, "keep": true, "latitude": 37.4230, "longitude": -122.0850, "accuracy": 3.0}),
        )
        .expect("fix 2");
    wait_eval_contains(&guest, 1, "window.log.join('|')", "watch:37.4230,-122.0850");

    let before_cancel = guest.events().len();
    eval(&guest, "window.stopWatch(); 'stopped'");
    wait_for("watch cancel", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_cancel)
            .any(|ev| ev["event"] == json!("geolocation.cancel") && ev["requestId"] == json!(id2))
    });
    teardown(root, guest, g);
}

#[test]
fn permission_request_get_user_media_distinguishes_deny_and_grant() {
    if !require_w2_engine("permission_request_get_user_media_distinguishes_deny_and_grant") {
        return;
    }
    let (root, g, guest) = setup("permissions");
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");
    let html = r#"<!doctype html><body><script>
window.out = [];
window.ask = (tag, constraints) => {
  navigator.mediaDevices.getUserMedia(constraints).then(
    () => window.out.push(tag + ':stream'),
    e => window.out.push(tag + ':' + e.name)
  );
};
</script></body>"#;
    guest
        .call(
            "view.loadData",
            json!({
                "view": 1, "mime": "text/html", "encoding": "utf8",
                "baseUrl": "https://perm.example.invalid/page",
                "data": html,
            }),
        )
        .expect("loadData");

    eval(&guest, "window.ask('deny', {audio: true, video: true}); 'asked'");
    let ev1 = guest
        .wait_event("permission.request", Duration::from_secs(5))
        .expect("perm req 1");
    assert_eq!(ev1["origin"], json!("https://perm.example.invalid"), "{ev1}");
    assert_eq!(
        ev1["resources"],
        json!([
            "android.webkit.resource.AUDIO_CAPTURE",
            "android.webkit.resource.VIDEO_CAPTURE",
        ]),
        "{ev1}"
    );
    let id1 = ev1["requestId"].as_i64().expect("id1");
    guest
        .call("view.answerPermission", json!({"view": 1, "requestId": id1, "granted": false}))
        .expect("deny perm");
    wait_eval_contains(&guest, 1, "window.out.join('|')", "deny:NotAllowedError");

    let before_grant = guest.events().len();
    eval(&guest, "window.ask('grant', {video: true}); 'asked'");
    wait_for("perm req 2", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_grant)
            .any(|ev| ev["event"] == json!("permission.request"))
    });
    let ev2 = guest
        .events()
        .into_iter()
        .skip(before_grant)
        .find(|ev| ev["event"] == json!("permission.request"))
        .expect("ev2");
    assert_eq!(
        ev2["resources"],
        json!(["android.webkit.resource.VIDEO_CAPTURE"]),
        "{ev2}"
    );
    let id2 = ev2["requestId"].as_i64().expect("id2");
    guest
        .call("view.answerPermission", json!({"view": 1, "requestId": id2, "granted": true}))
        .expect("grant perm");
    wait_eval_contains(&guest, 1, "window.out.join('|')", "grant:NotFoundError");
    teardown(root, guest, g);
}

#[test]
fn fullscreen_enter_exit_and_unsupported_rejection() {
    if !require_w2_engine("fullscreen_enter_exit_and_unsupported_rejection") {
        return;
    }
    let (root, g, guest) = setup("fullscreen");
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");
    let html = r#"<!doctype html><body style='margin:0'>
<div id=box style='width:300px;height:120px;background:#222;color:#fff'>
  <button id=go style='width:300px;height:120px' onclick="box.requestFullscreen().then(()=>{window.fs='entered'},e=>{window.fs='err:'+e.name})">Go Full</button>
</div>
<script>
window.fs = 'idle';
document.addEventListener('fullscreenchange', () => {
  window.fsState = document.fullscreenElement ? document.fullscreenElement.id : 'none';
});
</script></body>"#;
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": html}),
        )
        .expect("loadData");
    guest.render(1);

    guest
        .call("input.tap", json!({"view": 1, "x": 100.0, "y": 80.0}))
        .expect("tap go full");
    guest
        .wait_event("fullscreen.enter", Duration::from_secs(5))
        .expect("fullscreen.enter");
    guest.render(1);
    wait_eval_contains(&guest, 1, "window.fsState || ''", "box");

    let before_exit = guest.events().len();
    let reply = guest
        .call("view.exitFullscreen", json!({"view": 1}))
        .expect("exitFullscreen");
    assert_eq!(reply["exited"], json!(true), "{reply}");
    wait_for("fullscreen.exit", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_exit)
            .any(|ev| ev["event"] == json!("fullscreen.exit"))
    });
    guest.render(1);
    wait_eval_contains(&guest, 1, "window.fsState || ''", "none");

    guest
        .call("view.setFullscreenSupported", json!({"view": 1, "supported": false}))
        .expect("disable fullscreen");
    assert_eq!(eval(&guest, "String(document.fullscreenEnabled)"), "false");
    guest
        .call("input.tap", json!({"view": 1, "x": 100.0, "y": 80.0}))
        .expect("tap when unsupported");
    wait_eval_contains(&guest, 1, "window.fs", "err:TypeError");
    teardown(root, guest, g);
}

#[test]
fn http_auth_challenges_retry_proceed_and_cancel() {
    if !require_w2_engine("http_auth_challenges_retry_proceed_and_cancel") {
        return;
    }
    let (root, g, guest) = setup("http-auth");
    let guest = Arc::new(guest);
    let server = HttpServer::start();
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");
    guest
        .call("view.setHttpAuthEnabled", json!({"view": 1, "enabled": true}))
        .expect("enable http auth");

    let url = server.url("/auth-secret");
    let guest_nav = Arc::clone(&guest);
    let url_clone = url.clone();
    let loader = std::thread::spawn(move || {
        guest_nav.call("view.loadUrl", json!({"view": 1, "url": url_clone}))
    });

    let ev1 = guest
        .wait_event("http.authRequired", Duration::from_secs(5))
        .expect("auth challenge 1");
    assert_eq!(ev1["host"], json!("127.0.0.1"), "{ev1}");
    assert_eq!(ev1["realm"], json!("TestRealm"), "{ev1}");
    assert_eq!(ev1["firstAttempt"], json!(true), "{ev1}");
    let req1 = ev1["requestId"].as_str().expect("req1").to_string();
    let before_retry = guest.events().len();
    guest
        .call(
            "view.answerHttpAuth",
            json!({"view": 1, "requestId": req1, "action": "proceed", "username": "ada", "password": "wrong"}),
        )
        .expect("wrong creds");

    wait_for("auth challenge 2", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_retry)
            .any(|ev| ev["event"] == json!("http.authRequired"))
    });
    let ev2 = guest
        .events()
        .into_iter()
        .skip(before_retry)
        .find(|ev| ev["event"] == json!("http.authRequired"))
        .expect("ev2");
    assert_eq!(ev2["firstAttempt"], json!(false), "{ev2}");
    let req2 = ev2["requestId"].as_str().expect("req2").to_string();
    guest
        .call(
            "view.answerHttpAuth",
            json!({"view": 1, "requestId": req2, "action": "proceed", "username": "ada", "password": "secret"}),
        )
        .expect("right creds");
    loader.join().expect("loader").expect("load ok");
    assert_eq!(eval(&guest, "document.body.innerText"), "auth ok");

    let cancel_url = server.url("/auth-cancel");
    let before_cancel = guest.events().len();
    let guest_cancel = Arc::clone(&guest);
    let cancel_loader = std::thread::spawn(move || {
        guest_cancel.call("view.loadUrl", json!({"view": 1, "url": cancel_url}))
    });
    wait_for("cancel auth challenge", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_cancel)
            .any(|ev| ev["event"] == json!("http.authRequired"))
    });
    let ev3 = guest
        .events()
        .into_iter()
        .skip(before_cancel)
        .find(|ev| ev["event"] == json!("http.authRequired"))
        .expect("ev3");
    let req3 = ev3["requestId"].as_str().expect("req3").to_string();
    guest
        .call(
            "view.answerHttpAuth",
            json!({"view": 1, "requestId": req3, "action": "cancel"}),
        )
        .expect("cancel auth");
    cancel_loader.join().expect("cancel loader").expect("401 loaded");
    assert_eq!(eval(&guest, "document.body.innerText"), "auth 401");
    drop(guest);
    let _ = std::fs::remove_dir_all(&root);
    drop(g);
}

#[test]
fn ssl_error_reports_certificate_proceed_and_cancel() {
    if !require_w2_engine("ssl_error_reports_certificate_proceed_and_cancel") {
        return;
    }
    let (root, g, guest) = setup("ssl-error");
    let guest = Arc::new(guest);
    let key_path = root.join("key.pem");
    let cert_path = root.join("cert.pem");
    let gen = std::process::Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", key_path.to_str().unwrap(),
            "-out", cert_path.to_str().unwrap(),
            "-days", "1", "-subj", "/CN=engine-tls.invalid",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("openssl");
    assert!(gen.success(), "openssl failed");
    let script = r#"
const https = require('https');
const fs = require('fs');
const srv = https.createServer({
  key: fs.readFileSync(process.argv[1]),
  cert: fs.readFileSync(process.argv[2]),
}, (req, res) => {
  res.writeHead(200, { 'Content-Type': 'text/html', 'Cache-Control': 'no-store' });
  res.end('<!doctype html><body>tls-engine-ok</body>');
});
srv.listen(0, '127.0.0.1', () => {
  process.stdout.write(String(srv.address().port) + '\n');
});
"#;
    let mut tls_child = std::process::Command::new("node")
        .arg("-e")
        .arg(script)
        .arg(&key_path)
        .arg(&cert_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn local tls server");
    let mut stdout_reader = std::io::BufReader::new(tls_child.stdout.take().expect("stdout"));
    let mut port_line = String::new();
    std::io::BufRead::read_line(&mut stdout_reader, &mut port_line).expect("read tls port");
    let tls_port: u16 = port_line.trim().parse().expect("valid tls port");
    guest
        .call("view.settings", json!({"view": 1, "settings": {"javascriptEnabled": true}}))
        .expect("settings");
    guest
        .call("view.setSslErrorEnabled", json!({"view": 1, "enabled": true}))
        .expect("enable ssl errors");

    let cancel_url = format!("https://127.0.0.1:{tls_port}/cancel");
    let guest_cancel = Arc::clone(&guest);
    let cancel_url_clone = cancel_url.clone();
    let cancel_nav = std::thread::spawn(move || {
        guest_cancel.call("view.loadUrl", json!({"view": 1, "url": cancel_url_clone}))
    });
    let ev1 = guest
        .wait_event("ssl.error", Duration::from_secs(5))
        .expect("ssl.error 1");
    assert_eq!(ev1["errorType"], json!("ERR_CERT_AUTHORITY_INVALID"), "{ev1}");
    assert_eq!(ev1["url"], json!(cancel_url), "{ev1}");
    let cert_b64 = ev1["certB64"].as_str().expect("certB64 must be present");
    assert!(cert_b64.len() > 100, "certB64 too short: {cert_b64}");
    let id1 = ev1["eventId"].as_i64().expect("eventId 1");
    guest
        .call("view.answerSslError", json!({"view": 1, "eventId": id1, "action": "cancel"}))
        .expect("cancel ssl");
    let cancel_err = cancel_nav
        .join()
        .expect("cancel nav thread")
        .expect_err("cancelled TLS load must fail");
    assert!(
        cancel_err["code"] == json!("NAVIGATION_ABORTED")
            || cancel_err["code"] == json!("NAVIGATION_FAILED"),
        "{cancel_err}"
    );

    let ok_url = format!("https://127.0.0.1:{tls_port}/ok");
    let before_ok = guest.events().len();
    let guest_ok = Arc::clone(&guest);
    let ok_url_clone = ok_url.clone();
    let ok_nav = std::thread::spawn(move || {
        guest_ok.call("view.loadUrl", json!({"view": 1, "url": ok_url_clone}))
    });
    wait_for("ssl.error 2", Duration::from_secs(5), || {
        guest
            .events()
            .into_iter()
            .skip(before_ok)
            .any(|ev| ev["event"] == json!("ssl.error"))
    });
    let ev2 = guest
        .events()
        .into_iter()
        .skip(before_ok)
        .find(|ev| ev["event"] == json!("ssl.error"))
        .expect("ev2");
    assert_eq!(ev2["url"], json!(ok_url), "{ev2}");
    let id2 = ev2["eventId"].as_i64().expect("eventId 2");
    guest
        .call("view.answerSslError", json!({"view": 1, "eventId": id2, "action": "proceed"}))
        .expect("proceed ssl");
    ok_nav.join().expect("ok nav thread").expect("proceeded TLS load ok");
    assert_eq!(eval(&guest, "document.body.innerText"), "tls-engine-ok");

    let _ = tls_child.kill();
    let _ = tls_child.wait();
    drop(guest);
    let _ = std::fs::remove_dir_all(&root);
    drop(g);
}

#[test]
fn page_icons_emit_favicon_and_touch_icon_events() {
    if !require_w2_engine("page_icons_emit_favicon_and_touch_icon_events") {
        return;
    }
    let (root, g, guest) = setup("icons");
    let server = HttpServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings");
    let page = server.url("/icon-declared");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": page}))
        .expect("load declared icon page");
    wait_for("closed page touch icons", Duration::from_secs(5), || {
        let evs = guest.events();
        let has_regular = evs.iter().any(|ev| {
            ev["event"] == json!("page.touchIcon")
                && ev["url"] == json!(server.url("/declared-touch.png"))
                && ev["precomposed"] == json!(false)
        });
        let has_pre = evs.iter().any(|ev| {
            ev["event"] == json!("page.touchIcon")
                && ev["url"] == json!(server.url("/declared-pre.png"))
                && ev["precomposed"] == json!(true)
        });
        has_regular && has_pre
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !guest
            .events()
            .iter()
            .any(|ev| ev["event"] == json!("page.icon")),
        "a page with a declared icon must not emit page.icon before the icon database opens"
    );
    assert_eq!(
        server.count_path("/declared-icon.png"),
        0,
        "a declared icon must make no network request before the icon database opens"
    );
    assert_eq!(
        server.count_path("/declared-touch.png"),
        0,
        "touch icon links make no network request"
    );
    guest
        .call(
            "view.setIconDownloads",
            json!({"view": 1, "enabled": true}),
        )
        .expect("enable icon downloads");
    let opened_page = server.url("/icon-declared?open=1");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": opened_page}))
        .expect("load declared icon page after open");
    let icon = guest
        .wait_event("page.icon", Duration::from_secs(5))
        .expect("page.icon");
    assert!(
        icon["dataB64"].as_str().is_some_and(|s| s.len() > 20),
        "{icon}"
    );
    assert_eq!(icon["url"], json!(server.url("/declared-icon.png")));
    assert!(
        server.count_path("/declared-icon.png") >= 1,
        "an opened icon database downloads the declared icon"
    );
    wait_for("opened page touch icons", Duration::from_secs(5), || {
        let evs = guest.events();
        let touch_count = evs
            .iter()
            .filter(|ev| {
                ev["event"] == json!("page.touchIcon")
                    && ev["url"] == json!(server.url("/declared-touch.png"))
                    && ev["precomposed"] == json!(false)
            })
            .count();
        let pre_count = evs
            .iter()
            .filter(|ev| {
                ev["event"] == json!("page.touchIcon")
                    && ev["url"] == json!(server.url("/declared-pre.png"))
                    && ev["precomposed"] == json!(true)
            })
            .count();
        touch_count >= 2 && pre_count >= 2
    });
    teardown(root, guest, g);
}

#[test]
fn timers_pause_every_view_of_a_session_and_resume() {
    if !require_w2_engine("timers_pause_every_view_of_a_session_and_resume") {
        return;
    }
    let shared = Shared::start("timers");
    for guest in [&shared.a, &shared.b] {
        guest
            .call(
                "view.settings",
                json!({"view": 1, "settings": {"javascriptEnabled": true, "domStorageEnabled": true}}),
            )
            .expect("settings");
    }
    let load_page = |guest: &WireGuest, view: i64, tag: &str| {
        let html = format!(
            "<!doctype html><body><div id=out>timers {tag}</div><script>\
             window.tag='{tag}'; window.ticks=0; window.one=0;\
             setInterval(()=>{{window.ticks++;}}, 20);\
             setTimeout(()=>{{window.one=1;}}, 400);\
             </script></body>"
        );
        guest
            .call(
                "view.loadData",
                json!({
                    "view": view,
                    "mime": "text/html",
                    "encoding": "utf8",
                    "data": html,
                }),
            )
            .unwrap_or_else(|e| panic!("load timers page {tag}: {e}"));
        wait_eval_contains(guest, view, "String(window.tag || '')", tag);
    };
    load_page(&shared.a, 1, "a1");
    load_page(&shared.b, 1, "b1");
    wait_eval_contains(&shared.a, 1, "window.ticks > 0 ? 'yes' : 'no'", "yes");
    wait_eval_contains(&shared.b, 1, "window.ticks > 0 ? 'yes' : 'no'", "yes");
    assert_eq!(eval_view(&shared.a, 1, "String(window.one)"), "0");
    let b_mark: i64 = eval_view(&shared.b, 1, "String(window.ticks)")
        .parse()
        .expect("B ticks");
    let paused = shared
        .a
        .call("session.setTimersPaused", json!({"paused": true}))
        .expect("pause A timers");
    assert_eq!(paused, json!({"paused": true, "views": 1}));
    let a_mark: i64 = eval_view(&shared.a, 1, "String(window.ticks)")
        .parse()
        .expect("A ticks");
    std::thread::sleep(Duration::from_millis(300));
    let a_after: i64 = eval_view(&shared.a, 1, "String(window.ticks)")
        .parse()
        .expect("A ticks after pause");
    assert_eq!(a_after, a_mark, "A timers must stop while paused");
    assert_eq!(
        eval_view(&shared.a, 1, "String(window.one)"),
        "0",
        "A pending timeout must not fire while paused"
    );
    let b_after: i64 = eval_view(&shared.b, 1, "String(window.ticks)")
        .parse()
        .expect("B ticks after pause");
    assert!(
        b_after > b_mark,
        "another Session must keep its timers running while A is paused"
    );

    load_page(&shared.a, 1, "a2");
    shared
        .a
        .call(
            "view.create",
            json!({"view": 2, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("create A view 2");
    shared
        .a
        .call(
            "view.settings",
            json!({"view": 2, "settings": {"javascriptEnabled": true}}),
        )
        .expect("A view 2 settings");
    load_page(&shared.a, 2, "a3");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        eval_view(&shared.a, 1, "String(window.ticks) + ':' + String(window.one)"),
        "0:0",
        "a page loaded into an existing view while paused must stay paused"
    );
    assert_eq!(
        eval_view(&shared.a, 2, "String(window.ticks) + ':' + String(window.one)"),
        "0:0",
        "a new view created and loaded while paused must stay paused"
    );
    let again = shared
        .a
        .call("session.setTimersPaused", json!({"paused": true}))
        .expect("pause A timers again");
    assert_eq!(again, json!({"paused": true, "views": 2}));
    let resumed = shared
        .a
        .call("session.setTimersPaused", json!({"paused": false}))
        .expect("resume A timers");
    assert_eq!(resumed, json!({"paused": false, "views": 2}));
    wait_for("A view 1 timers resume", Duration::from_secs(2), || {
        eval_view(&shared.a, 1, "String(window.ticks)") != "0"
    });
    wait_for("A view 2 timers and timeout resume", Duration::from_secs(2), || {
        eval_view(&shared.a, 2, "String(window.ticks)") != "0"
            && eval_view(&shared.a, 2, "String(window.one)") == "1"
    });
    assert_eq!(eval_view(&shared.a, 2, "window.tag"), "a3");
    shared.finish();
}

#[test]
fn timers_shim_matches_plain_engine_and_stays_hidden() {
    if !require_w2_engine("timers_shim_matches_plain_engine_and_stays_hidden") {
        return;
    }
    let server = HttpServer::start();
    let (root, g, guest) = setup("timer-facts");
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings");
    guest
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": server.url("/timer-facts")}),
        )
        .expect("load timer facts");
    let mut raydo_facts: Option<Value> = None;
    wait_for("raydo timer facts", Duration::from_secs(10), || {
        let text = eval(
            &guest,
            "window.__acosFacts ? JSON.stringify(window.__acosFacts) : ''",
        );
        match serde_json::from_str::<Value>(&text) {
            Ok(value) if value.is_object() => {
                raydo_facts = Some(value);
                true
            }
            _ => false,
        }
    });
    let raydo_facts = raydo_facts.expect("raydo facts");
    let hidden = eval(
        &guest,
        "JSON.stringify({keys: Object.keys(window).filter((k) => k === '__acosSetTimersPaused' || k === '__acosTimersPaused'), marker: '__acosTimersPaused' in window, desc: (() => { const d = Object.getOwnPropertyDescriptor(window, '__acosSetTimersPaused'); return d ? {writable: d.writable, enumerable: d.enumerable, configurable: d.configurable} : null; })()})",
    );
    let hidden: Value = serde_json::from_str(&hidden).expect("hidden facts json");
    assert_eq!(hidden["keys"], json!([]), "{hidden}");
    assert_eq!(hidden["marker"], json!(false), "{hidden}");
    assert_eq!(
        hidden["desc"],
        json!({"writable": false, "enumerable": false, "configurable": false}),
        "{hidden}"
    );

    let cache = EngineCache::default_cache();
    let bin = cache.ensure().expect("engine install");
    let profile_root = scratch("timer-facts-bare").join("profiles");
    let profile = ProfileDir::create(&profile_root).expect("profile");
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(engine_args(profile.path()));
    let cdp = CdpClient::spawn(cmd).expect("spawn engine");
    let created = cdp
        .call(
            "Target.createTarget",
            json!({"url": "about:blank"}),
            None,
            Duration::from_secs(10),
        )
        .expect("create target");
    let target = created["targetId"].as_str().expect("target id").to_string();
    let attached = cdp
        .call(
            "Target.attachToTarget",
            json!({"targetId": target, "flatten": true}),
            None,
            Duration::from_secs(10),
        )
        .expect("attach target");
    let session = attached["sessionId"]
        .as_str()
        .expect("session id")
        .to_string();
    cdp.call(
        "Page.navigate",
        json!({"url": server.url("/timer-facts")}),
        Some(&session),
        Duration::from_secs(10),
    )
    .expect("navigate raw target");
    let mut raw_facts: Option<Value> = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let reply = cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": "window.__acosFacts ? JSON.stringify(window.__acosFacts) : ''",
                    "returnByValue": true,
                }),
                Some(&session),
                Duration::from_secs(10),
            )
            .expect("evaluate raw target");
        if let Some(text) = reply.pointer("/result/value").and_then(Value::as_str) {
            if let Ok(value) = serde_json::from_str::<Value>(text) {
                if value.is_object() {
                    raw_facts = Some(value);
                    break;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cdp.shutdown();
    let _ = std::fs::remove_dir_all(&profile_root);
    let raw_facts = raw_facts.expect("raw engine timer facts");
    assert_eq!(raydo_facts, raw_facts);
    assert_eq!(raydo_facts["hasPauseMarker"], json!(false));
    assert_eq!(raydo_facts["cspStringRan"], json!(false));
    assert_eq!(raydo_facts["handlerStringRan"], json!(false));
    assert_eq!(raydo_facts["delaysFired"]["wrap"], json!(true));
    assert_eq!(raydo_facts["delaysFired"]["obj"], json!(true));
    assert_eq!(raydo_facts["conversion"]["toString"], json!(1));
    assert_eq!(raydo_facts["strictThis"], json!(true));
    assert_eq!(raydo_facts["nested"], json!(1));
    assert_eq!(raydo_facts["intervalRan"], json!(true));
    assert_eq!(raydo_facts["intervalStopped"], json!(true));
    assert_eq!(raydo_facts["hasBoom"], json!(true));
    teardown(root, guest, g);
}
