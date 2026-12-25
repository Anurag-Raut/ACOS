mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use acos_webview::broker::{Broker, BrokerConfig};
use acos_webview::engine::EngineCache;
use acos_webview::gate::{BrokerSource, Gate, GateConfig, SPAWN_WAIT};
use acos_webview::server::{serve_shared, ServerHandle, SharedConfig};
use common::WireGuest;
use serde_json::{json, Value};

fn engine_test_enabled() -> bool {
    std::env::var("ACOS_WEBVIEW_TEST").as_deref() == Ok("1")
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("ACOS_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("acos-wvprov-{}", std::process::id())));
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
        engine_cache: std::env::var_os("ACOS_WEBVIEW_CACHE").map(PathBuf::from),
        idle_shutdown: Some(Duration::from_secs(10)),
        log: Some(dir.join("broker.log")),
        spawn_wait: SPAWN_WAIT,
    })
    .expect("start gate")
}

fn setup(tag: &str) -> (PathBuf, Gate, WireGuest) {
    let root = scratch(tag);
    let broker_socket = root.join("run").join("broker.sock");
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_acos-webview"));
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "history_state_and_navigation_follow_engine_history",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "popup_target_created_emits_new_window_and_adopts_or_closes",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
            json!({"view": 1, "settings": {"supportMultipleWindows": true, "javascriptEnabled": true}}),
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "support_multiple_windows_false_blocks_popups",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "download_listener_event_carries_url_ua_disposition_mime_and_length",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "cookie_ops_round_trip_in_browser_context_and_flush_is_ephemeral",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "mixed_content_mode_blocks_insecure_subresources",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    let bad = guest
        .call("view.settings", json!({"view": 1, "settings": {"mixedContentMode": 3}}))
        .expect("settings rejects 3");
    assert_eq!(bad["rejected"], json!(["mixedContentMode"]), "{bad}");

    teardown(root, guest, g);
}

#[test]
fn mixed_content_blocks_insecure_subresources_of_https_document() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "mixed_content_blocks_insecure_subresources_of_https_document",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    for (mode, expect_img, expect_js, tag) in [(1, false, false, "m1"), (2, true, false, "m2")] {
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "closed_popup_does_not_hit_one_shot_url_before_same_view_load",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
            json!({"view": 1, "settings": {"supportMultipleWindows": true, "javascriptEnabled": true}}),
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "provider_settings_surface_is_applied_and_typed",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "renderer_history_same_and_cross_document_wire_events",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    acos_test_support::require_prereq(
        engine_test_enabled(),
        test,
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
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
        "document.cookie = 'acos_cache=keep; path=/; max-age=3600'; \
         localStorage.setItem('acos_cache_ls', 'keep_ls'); \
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
        eval(&guest, "String(document.cookie)").contains("acos_cache=keep"),
        "cookie must survive clearCache"
    );
    assert_eq!(
        eval(&guest, "String(localStorage.getItem('acos_cache_ls'))"),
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
                json!({"view": 1, "settings": {"javascriptEnabled": true}}),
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
        "document.cookie = 'acos_ctx=keep_a; path=/; max-age=3600'; \
         localStorage.setItem('acos_ctx_ls', 'keep_a'); 'ok'",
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
            "document.cookie + '|' + localStorage.getItem('acos_ctx_ls') + '|' \
             + (window.__cacheRan === true ? 'alive' : 'lost')"
        ),
        "acos_ctx=keep_a|keep_a|alive",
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
