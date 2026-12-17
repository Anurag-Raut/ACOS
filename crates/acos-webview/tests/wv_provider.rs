mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use acos_webview::gate::{BrokerSource, Gate, GateConfig, SPAWN_WAIT};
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

struct HttpServer {
    addr: SocketAddr,
    port: u16,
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
                        let (mime, body) = if path.starts_with("/img.png") {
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
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
            port,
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
        .expect_err("clear is unsupported");
    assert_eq!(clear["code"], "UNSUPPORTED", "{clear}");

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
    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": false, "javascriptEnabled": true}}),
        )
        .expect("settings");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": "<html><body>host</body></html>"}),
        )
        .expect("load host");
    let opened = eval(&guest, &format!("String(window.open('{}'))", server.url("/popup")));
    assert_eq!(opened, "null");
    std::thread::sleep(Duration::from_millis(400));
    assert!(
        guest.events().iter().all(|e| e["event"] != json!("newWindow")),
        "flag off must not emit newWindow: {:?}",
        guest.events()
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

    server.clear_paths();
    guest
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": server.url(&format!("/mixed?host={lan}&n=default"))}),
        )
        .expect("load default");
    wait_for("default page loaded", Duration::from_secs(5), || {
        eval(&guest, "location.href").contains("/mixed")
    });
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(eval(&guest, "String(window.__ran === true)"), "false");
    assert!(
        server.paths().iter().all(|p| !p.starts_with("/img.png") && !p.starts_with("/s.js")),
        "default NEVER_ALLOW leaked mixed requests: {:?}",
        server.paths()
    );

    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"mixedContentMode": 2}}),
        )
        .expect("mode 2");
    assert_eq!(reply["applied"], json!(["mixedContentMode"]), "{reply}");
    server.clear_paths();
    guest
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": server.url(&format!("/mixed?host={lan}&n=mode2"))}),
        )
        .expect("load mode2");
    wait_for("mode2 page loaded", Duration::from_secs(5), || {
        eval(&guest, "location.href").contains("n=mode2")
    });
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(eval(&guest, "String(window.__ran === true)"), "false");
    let paths = server.paths();
    assert!(
        paths.iter().any(|p| p.starts_with("/img.png?n=mode2")),
        "compatibility mode should allow passive images: {paths:?}"
    );
    assert!(
        paths.iter().all(|p| !p.starts_with("/s.js")),
        "compatibility mode must block active scripts: {paths:?}"
    );

    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"mixedContentMode": 1}}),
        )
        .expect("mode 1");
    server.clear_paths();
    guest
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": server.url(&format!("/mixed?host={lan}&n=mode1"))}),
        )
        .expect("load mode1");
    wait_for("mode1 page loaded", Duration::from_secs(5), || {
        eval(&guest, "location.href").contains("n=mode1")
    });
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(eval(&guest, "String(window.__ran === true)"), "false");
    let paths = server.paths();
    assert!(
        paths.iter().all(|p| !p.starts_with("/img.png") && !p.starts_with("/s.js")),
        "NEVER_ALLOW leaked mixed requests: {paths:?}"
    );

    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"mixedContentMode": 0}}),
        )
        .expect("mode 0");
    assert_eq!(reply["applied"], json!(["mixedContentMode"]), "{reply}");
    server.clear_paths();
    guest
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": server.url(&format!("/mixed?host={lan}&n=mode0"))}),
        )
        .expect("load mode0");
    wait_for("mode0 page loaded", Duration::from_secs(5), || {
        eval(&guest, "location.href").contains("n=mode0")
    });
    wait_for("mode0 mixed resources allowed", Duration::from_secs(5), || {
        eval(&guest, "String(window.__ran === true)") == "true"
    });
    let paths = server.paths();
    assert!(
        paths.iter().any(|p| p.starts_with("/img.png"))
            && paths.iter().any(|p| p.starts_with("/s.js")),
        "ALWAYS_ALLOW blocked mixed requests: {paths:?}"
    );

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
