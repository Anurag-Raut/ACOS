mod common;

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use raydo_webview::gate::{BrokerSource, Gate, GateConfig};
use raydo_webview::{serve_shared, Broker, BrokerConfig, EngineCache, SharedConfig};
use common::WireGuest;
use serde_json::{json, Value};

fn engine_test_enabled() -> bool {
    std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1")
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("RAYDO_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("raydo-wvfixb-{}", std::process::id())));
    let dir = base.join(format!("b{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn gate(dir: &Path, broker_socket: &Path, bin: &Path) -> Gate {
    Gate::start(GateConfig {
        session_dir: dir.join("s"),
        session_id: "wv-fixb".to_string(),
        broker_socket: broker_socket.to_path_buf(),
        broker: BrokerSource::Binary(bin.to_path_buf()),
        engine_cache: std::env::var_os("RAYDO_WEBVIEW_CACHE").map(PathBuf::from),
        idle_shutdown: Some(Duration::from_secs(10)),
        log: Some(dir.join("broker.log")),
        spawn_wait: raydo_webview::gate::SPAWN_WAIT,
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

fn wait_eval_contains(guest: &WireGuest, view: i64, script: &str, needle: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let last = eval_view(guest, view, script);
        if last.contains(needle) {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {needle:?} in {last:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_log_contains(path: &Path, needle: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if text.contains(needle) {
                return;
            }
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for log {needle:?} in {}", path.display());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_new_window_after(guest: &WireGuest, seen: usize, timeout: Duration) -> Value {
    let deadline = Instant::now() + timeout;
    loop {
        let events: Vec<Value> = guest
            .events()
            .into_iter()
            .filter(|event| event["event"] == json!("newWindow"))
            .collect();
        if events.len() > seen {
            return events[seen].clone();
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for newWindow #{seen}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

struct ProbeServer {
    addr: SocketAddr,
    port: u16,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

impl ProbeServer {
    fn start() -> Self {
        let listener = TcpListener::bind("0.0.0.0:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let port = addr.port();
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let thread_stop = Arc::clone(&stop);
        let thread_seen = Arc::clone(&seen);
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 8192];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let request = String::from_utf8_lossy(&buf[..n]).to_string();
                        let first = request.lines().next().unwrap_or("");
                        let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
                        let mut cookie = String::new();
                        for line in request.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("cookie") {
                                    cookie = v.trim().to_string();
                                }
                            }
                        }
                        thread_seen
                            .lock()
                            .unwrap()
                            .push((path.clone(), cookie));
                        let (mime, body) = if path.starts_with("/parent") {
                            let tag = path
                                .split("tag=")
                                .nth(1)
                                .unwrap_or("x")
                                .to_string();
                            let html = format!(
                                "<!doctype html><html><body><img src='http://127.0.0.1:{port}/probe?tag={tag}'></body></html>"
                            );
                            ("text/html", html)
                        } else if path.starts_with("/mixed") {
                            let host = path
                                .split('?')
                                .nth(1)
                                .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("host=")))
                                .unwrap_or("127.0.0.1");
                            let tag = path
                                .split('?')
                                .nth(1)
                                .and_then(|q| q.split('&').find_map(|p| p.strip_prefix("tag=")))
                                .unwrap_or("x");
                            let html = format!(
                                "<!doctype html><html><body><img src='http://{host}:{port}/probe?tag={tag}img'><script src='http://{host}:{port}/s.js?tag={tag}s'></script></body></html>"
                            );
                            ("text/html", html)
                        } else if path.starts_with("/s.js") {
                            ("application/javascript", "window.__ran = true;".to_string())
                        } else if path.starts_with("/probe") {
                            ("image/png", "png".to_string())
                        } else {
                            ("text/html", "<!doctype html><html><body>ok</body></html>".to_string())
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
            seen,
        }
    }

    fn wait_probe(&self, tag: &str, timeout: Duration) -> String {
        let needle = format!("/probe?tag={tag}");
        let deadline = Instant::now() + timeout;
        loop {
            let found = self
                .seen
                .lock()
                .unwrap()
                .iter()
                .find(|(path, _)| path == &needle)
                .map(|(_, cookie)| cookie.clone());
            if let Some(cookie) = found {
                return cookie;
            }
            if Instant::now() >= deadline {
                panic!("no probe {needle}: {:?}", self.seen.lock().unwrap());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn paths(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }

}

fn local_non_loopback() -> Option<String> {
    use std::net::UdpSocket;
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:80").ok()?;
    let ip = sock.local_addr().ok()?.ip().to_string();
    if ip.is_empty() || ip == "0.0.0.0" || ip.starts_with("127.") {
        None
    } else {
        Some(ip)
    }
}

impl Drop for ProbeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

struct Shared {
    _root: PathBuf,
    a: WireGuest,
    b: WireGuest,
    broker: Arc<Broker>,
    _handle: raydo_webview::ServerHandle,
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
        let a = WireGuest::connect_attached(&socket, "fixb-a");
        let b = WireGuest::connect_attached(&socket, "fixb-b");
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
            _root: root,
            a,
            b,
            broker,
            _handle: handle,
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        self.a.close();
        self.b.close();
    }
}

#[test]
fn cookie_controls_are_isolated_per_session() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "cookie_controls_are_isolated_per_session",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let shared = Shared::start("cookie-controls");
    let server = ProbeServer::start();
    for guest in [&shared.a, &shared.b] {
        guest
            .call(
                "cookie.set",
                json!({
                    "url": format!("http://127.0.0.1:{}/", server.port),
                    "value": "tp=1; Path=/; SameSite=None; Secure"
                }),
            )
            .expect("set cookie");
    }
    shared
        .a
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"acceptThirdPartyCookies": true}}),
        )
        .expect("a accept true");
    shared
        .b
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"acceptThirdPartyCookies": false}}),
        )
        .expect("b accept false");
    shared
        .a
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": format!("http://127.0.0.2:{}/parent?tag=a1", server.port)}),
        )
        .expect("a load");
    shared
        .b
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": format!("http://127.0.0.2:{}/parent?tag=b1", server.port)}),
        )
        .expect("b load");
    assert_eq!(
        server.wait_probe("a1", Duration::from_secs(5)),
        "tp=1",
        "session a must accept third-party cookies"
    );
    assert!(
        server.wait_probe("b1", Duration::from_secs(5)).is_empty(),
        "session b must reject third-party cookies"
    );

    shared
        .b
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"acceptThirdPartyCookies": true}}),
        )
        .expect("b accept true");
    shared
        .a
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"acceptThirdPartyCookies": false}}),
        )
        .expect("a accept false");
    shared
        .a
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": format!("http://127.0.0.2:{}/parent?tag=a2", server.port)}),
        )
        .expect("a load 2");
    shared
        .b
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": format!("http://127.0.0.2:{}/parent?tag=b2", server.port)}),
        )
        .expect("b load 2");
    assert!(
        server.wait_probe("a2", Duration::from_secs(5)).is_empty(),
        "session a must reject third-party cookies after false"
    );
    assert_eq!(
        server.wait_probe("b2", Duration::from_secs(5)),
        "tp=1",
        "session b must accept third-party cookies after true"
    );
}

fn fulfill_file(guest: &WireGuest, url: &str, mime: &str, body: &str, headers: Value) {
    guest.set_intercept_file(
        url,
        json!({
            "action": "fulfill",
            "status": 200,
            "mime": mime,
            "headers": headers,
            "bodyB64": raydo_webview::server::asset_body_b64(body.as_bytes()),
        }),
    );
}

fn intercept_urls(guest: &WireGuest) -> Vec<String> {
    guest
        .seen()
        .iter()
        .filter(|(_, msg)| msg["op"] == json!("req.intercept"))
        .filter_map(|(_, msg)| msg["url"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn file_iframe_img_load_and_script_reads_are_denied() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "file_iframe_img_load_and_script_reads_are_denied",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("file-isolation");
    let page = "file:///data/user/0/app/files/page.html";
    let secret = "file:///data/user/0/app/files/secret.html";
    let img = "file:///data/user/0/app/files/pixel.png";
    let script = "file:///data/user/0/app/files/app.js";
    let denied_main = "file:///data/user/0/app/files/denied.html";
    let res = "file:///android_res/raw/x.html";
    fulfill_file(
        &guest,
        page,
        "text/html",
        &format!(
            "<!doctype html><html><body><h1 id=h>file page</h1><iframe id=f src='{secret}' onload=\"window.__fl='loaded'\"></iframe><img id=i src='{img}'><script src='{script}'></script><script>window.__f='pending';fetch('{img}').then(r=>r.text()).then(t=>window.__f='ok:'+t).catch(e=>window.__f='err');window.__x='pending';var x=new XMLHttpRequest();x.open('GET','{img}');x.onload=function(){{window.__x='ok:'+x.responseText}};x.onerror=function(){{window.__x='err'}};x.send();</script></body></html>"
        ),
        json!({}),
    );
    fulfill_file(&guest, secret, "text/html", "<p>secret</p>", json!({}));
    fulfill_file(
        &guest,
        img,
        "image/png",
        "not-a-png",
        json!({"access-control-allow-origin": "*"}),
    );
    fulfill_file(&guest, script, "application/javascript", "window.__ran = true;", json!({}));
    fulfill_file(&guest, denied_main, "text/html", "<p>denied</p>", json!({}));
    fulfill_file(&guest, res, "text/html", "<p>res</p>", json!({}));
    let allowed = "file:///data/user/0/app/files/other.txt";
    fulfill_file(
        &guest,
        allowed,
        "text/plain",
        "allowed data",
        json!({"access-control-allow-origin": "*"}),
    );

    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "allowFileAccess": true,
                "allowFileAccessFromFileURLs": false,
                "javascriptEnabled": true
            }}),
        )
        .expect("allow file settings");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": page}))
        .expect("load file page");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('h') ? document.getElementById('h').textContent : ''",
        "file page",
    );
    wait_eval_contains(&guest, 1, "String(window.__ran === true)", "true");
    wait_eval_contains(&guest, 1, "String(window.__f)", "err");
    wait_eval_contains(&guest, 1, "String(window.__x)", "err");
    wait_eval_contains(&guest, 1, "String(window.__fl)", "loaded");
    wait_eval_contains(
        &guest,
        1,
        "String((function(){var f=document.getElementById('f');return f&&f.contentWindow?String(f.contentDocument===null):'missing'})())",
        "true",
    );
    let seen = intercept_urls(&guest);
    assert!(seen.contains(&page.to_string()), "{seen:?}");
    assert!(seen.contains(&script.to_string()), "{seen:?}");
    assert!(seen.contains(&secret.to_string()), "file iframe must load: {seen:?}");
    assert!(seen.contains(&img.to_string()), "file image must load: {seen:?}");

    let reply = guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "allowFileAccess": false,
                "allowFileAccessFromFileURLs": true
            }}),
        )
        .expect("deny file access");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let err = guest
        .call("view.loadUrl", json!({"view": 1, "url": denied_main}))
        .expect_err("allowFileAccess=false must deny main file document");
    assert_eq!(err["code"], json!("NAVIGATION_FAILED"), "{err}");
    assert!(err.to_string().contains("ERR_ACCESS_DENIED"), "{err}");
    assert!(!intercept_urls(&guest).contains(&denied_main.to_string()));

    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "allowFileAccess": true,
                "allowFileAccessFromFileURLs": true
            }}),
        )
        .expect("allow file access again");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": page}))
        .expect("reload allowed file page");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('h') ? document.getElementById('h').textContent : ''",
        "file page",
    );
    let _ = eval_view(
        &guest,
        1,
        &format!(
            "window.__f2='pending';window.__x2='pending';fetch('{allowed}').then(r=>r.text()).then(t=>window.__f2='ok:'+t).catch(e=>window.__f2='err');var x2=new XMLHttpRequest();x2.open('GET','{allowed}');x2.onload=function(){{window.__x2='ok:'+x2.responseText}};x2.onerror=function(){{window.__x2='err'}};x2.send();'started'"
        ),
    );
    wait_eval_contains(&guest, 1, "String(window.__f2)", "ok:allowed data");
    wait_eval_contains(&guest, 1, "String(window.__x2)", "ok:allowed data");
    let err = guest
        .call("view.loadUrl", json!({"view": 1, "url": "file:///etc/hosts"}))
        .expect_err("continue for file:// must fail closed");
    assert_eq!(err["code"], json!("NAVIGATION_FAILED"), "{err}");
    assert!(err.to_string().contains("ERR_ACCESS_DENIED"), "{err}");
    assert!(intercept_urls(&guest).contains(&"file:///etc/hosts".to_string()));

    let err = guest
        .call("view.loadUrl", json!({"view": 1, "url": res}))
        .expect_err("android_res is not served");
    assert_eq!(err["code"], json!("NAVIGATION_FAILED"), "{err}");
    assert!(err.to_string().contains("ERR_ACCESS_DENIED"), "{err}");
    assert!(!intercept_urls(&guest).contains(&res.to_string()));

    teardown(root, guest, g);
}

#[test]
fn file_fetch_shim_uses_native_xhr_and_keeps_request_body() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "file_fetch_shim_uses_native_xhr_and_keeps_request_body",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("file-shim");
    let page = "file:///data/user/0/app/files/shim.html";
    let data = "file:///data/user/0/app/files/shim.txt";
    fulfill_file(
        &guest,
        page,
        "text/html",
        "<!doctype html><html><body><div id=r>pending</div><script>window.__res='pending';var seen=null;var os=XMLHttpRequest.prototype.send;XMLHttpRequest.prototype.send=function(b){seen=b;return os.call(this,b);};window.XMLHttpRequest=function(){throw new Error('wrapped');};window.__keys=Object.keys(window).indexOf('__acos_file_fetch');fetch(new Request('shim.txt',{method:'POST',body:'payload'})).then(function(r){return r.text();}).then(function(t){var n=seen&&typeof seen==='object'?(seen.byteLength!==undefined?seen.byteLength:seen.length):(seen?seen.length:-1);window.__res='ok:'+t+':len='+n+':keys='+window.__keys;}).catch(function(e){window.__res='err:'+e;});</script></body></html>",
        json!({}),
    );
    fulfill_file(
        &guest,
        data,
        "text/plain",
        "allowed data",
        json!({}),
    );
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "allowFileAccess": true,
                "allowFileAccessFromFileURLs": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("allow file settings");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": page}))
        .expect("load shim page");
    wait_eval_contains(&guest, 1, "String(window.__res)", "ok:allowed data:len=7:keys=-1");
    teardown(root, guest, g);
}

#[test]
fn file_popup_cannot_read_host_file_when_adopted_or_closed() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "file_popup_cannot_read_host_file_when_adopted_or_closed",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("file-popup");
    let opener = "file:///data/user/0/app/files/popup-opener.html";
    fulfill_file(
        &guest,
        opener,
        "text/html",
        "<!doctype html><html><body><h1 id=h>popup opener</h1></body></html>",
        json!({}),
    );
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "allowFileAccess": true,
                "allowFileAccessFromFileURLs": false,
                "javascriptEnabled": true
            }}),
        )
        .expect("settings");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": opener}))
        .expect("load opener");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('h') ? document.getElementById('h').textContent : ''",
        "popup opener",
    );
    eval_view(&guest, 1, "String(window.open('file:///etc/hosts'))");
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow for file popup");
    assert_eq!(
        event["url"],
        json!("file:///etc/hosts"),
        "newWindow must carry the paused Document URL before adoption: {event}"
    );
    let target = event["targetId"].as_str().expect("targetId").to_string();
    let seen_before = intercept_urls(&guest);
    assert!(
        !seen_before.contains(&"file:///etc/hosts".to_string()),
        "paused popup must not load before adoption: {seen_before:?}"
    );
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 900, "height": 420, "density": 2.625, "targetId": target}),
        )
        .expect("adopt popup target");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let body = eval_view(&guest, 2, "document.body ? document.body.textContent : ''");
        assert!(
            !body.contains("localhost") && !body.contains("127.0.0.1"),
            "popup leaked host /etc/hosts: {body:?}"
        );
        if intercept_urls(&guest).contains(&"file:///etc/hosts".to_string()) || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        intercept_urls(&guest).contains(&"file:///etc/hosts".to_string()),
        "adopted file popup request must be intercepted, not read from the host: {:?}",
        intercept_urls(&guest)
    );
    let body = eval_view(&guest, 2, "document.body ? document.body.textContent : ''");
    assert!(
        !body.contains("localhost") && !body.contains("127.0.0.1"),
        "popup leaked host /etc/hosts: {body:?}"
    );

    eval_view(&guest, 1, "String(window.open('file:///etc/hostname'))");
    let deadline = Instant::now() + Duration::from_secs(5);
    let second = loop {
        if let Some(ev) = guest.events().into_iter().find(|e| {
            e["event"] == json!("newWindow") && e["targetId"].as_str() != Some(target.as_str())
        }) {
            break ev;
        }
        assert!(Instant::now() < deadline, "newWindow for closed file popup");
        std::thread::sleep(Duration::from_millis(25));
    };
    let second_target = second["targetId"].as_str().expect("targetId").to_string();
    guest
        .call("view.closeWindow", json!({"view": 1, "targetId": second_target}))
        .expect("close file popup");
    std::thread::sleep(Duration::from_millis(250));
    assert!(
        !intercept_urls(&guest).contains(&"file:///etc/hostname".to_string()),
        "closed paused popup must never load: {:?}",
        intercept_urls(&guest)
    );
    teardown(root, guest, g);
}

#[test]
fn close_window_refuses_another_sessions_popup_target() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "close_window_refuses_another_sessions_popup_target",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let shared = Shared::start("close-window");
    let server = ProbeServer::start();
    shared
        .a
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("windows on");
    shared
        .a
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body>host</body></html>"}),
        )
        .expect("load host");
    let opened = eval_view(
        &shared.a,
        1,
        &format!("String(window.open('http://127.0.0.1:{}/popup'))", server.port),
    );
    assert_eq!(opened, "[object Window]");
    let event = shared
        .a
        .wait_event("newWindow", Duration::from_secs(3))
        .expect("newWindow event");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    let err = shared
        .b
        .call(
            "view.closeWindow",
            json!({"view": 1, "targetId": target}),
        )
        .expect_err("another session must not close the popup");
    assert_eq!(err["code"], json!("NO_VIEW"), "{err}");
    shared
        .a
        .call(
            "view.create",
            json!({"view": 2, "width": 900, "height": 420, "density": 2.625, "targetId": target}),
        )
        .expect("owner session can still adopt the target");
    wait_eval_contains(
        &shared.a,
        2,
        "document.body ? document.body.textContent : ''",
        "ok",
    );
}

#[test]
fn cookie_ops_after_engine_restart_return_no_view() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "cookie_ops_after_engine_restart_return_no_view",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let shared = Shared::start("cookie-restart");
    shared
        .a
        .call(
            "cookie.set",
            json!({"url": "http://example.test/", "value": "a=1; Path=/"}),
        )
        .expect("set cookie");
    let gen = shared.broker.restart_now().expect("restart engine");
    assert!(gen >= 2, "generation {gen}");
    let err = shared
        .a
        .call("cookie.has", json!({}))
        .expect_err("stale session cookie op must be refused");
    assert_eq!(err["code"], json!("NO_VIEW"), "{err}");
}

#[test]
fn popup_toggle_restores_window_open_and_visibility_reply_is_honest() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "popup_toggle_restores_window_open_and_visibility_reply_is_honest",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-restore");
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": false,
                "javascriptEnabled": true
            }}),
        )
        .expect("windows off");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body>host</body></html>"}),
        )
        .expect("load host");
    assert_eq!(
        eval_view(&guest, 1, "String(window.open('about:blank'))"),
        "null",
        "windows-off must block window.open"
    );
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": true}}),
        )
        .expect("windows on");
    assert_eq!(
        eval_view(&guest, 1, "String(window.open('about:blank'))"),
        "[object Window]",
        "toggling on must restore window.open on the current document"
    );
    if let Some(event) = guest.wait_event("newWindow", Duration::from_secs(2)) {
        if let Some(target) = event["targetId"].as_str() {
            let _ = guest.call(
                "view.closeWindow",
                json!({"view": 1, "targetId": target}),
            );
        }
    }
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"supportMultipleWindows": false}}),
        )
        .expect("windows off again");
    assert_eq!(
        eval_view(&guest, 1, "String(window.open('about:blank'))"),
        "null"
    );
    let reply = guest
        .call(
            "view.setVisibility",
            json!({"view": 1, "visible": false, "windowVisible": true}),
        )
        .expect("setVisibility");
    assert_eq!(reply["engineApplied"], json!(false), "{reply}");
    assert_eq!(reply["engineVisibility"], json!("unchanged"), "{reply}");
    assert!(reply.get("visible").is_none(), "{reply}");
    assert_eq!(eval_view(&guest, 1, "document.visibilityState"), "visible");
    teardown(root, guest, g);
}

/// `setJavaScriptCanOpenWindowsAutomatically`: off answers `null`
/// to a page that opens a window without a user gesture, on offers the popup.
#[test]
fn popup_without_gesture_follows_the_automatic_windows_setting() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "popup_without_gesture_follows_the_automatic_windows_setting",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-auto");
    let set = |settings: Value| {
        let reply = guest
            .call("view.settings", json!({"view": 1, "settings": settings}))
            .expect("settings");
        assert_eq!(reply["rejected"], json!([]), "{reply}");
    };
    set(json!({
        "supportMultipleWindows": true,
        "javaScriptCanOpenWindowsAutomatically": false,
        "javascriptEnabled": true
    }));
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body>host</body></html>"}),
        )
        .expect("load host");
    eval_view(
        &guest,
        1,
        "setTimeout(() => { window.__w = window.open('about:blank'); }, 0); 'ok'",
    );
    wait_eval_contains(&guest, 1, "String(window.__w)", "null");
    assert!(events_for(&guest, 1, "newWindow").is_empty());

    set(json!({"javaScriptCanOpenWindowsAutomatically": true}));
    eval_view(
        &guest,
        1,
        "setTimeout(() => { window.__w = window.open('about:blank'); }, 0); 'ok'",
    );
    let event = wait_new_window_after(&guest, 0, Duration::from_secs(5));
    assert_eq!(event["isUserGesture"], json!(false), "{event}");
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 900, "height": 420, "density": 2.625,
                   "targetId": event["targetId"]}),
        )
        .expect("adopt automatic popup");
    teardown(root, guest, g);
}

#[test]
fn about_blank_popup_adopts_without_the_fixed_wait() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "about_blank_popup_adopts_without_the_fixed_wait",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-about-blank");
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("windows on");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body>host</body></html>"}),
        )
        .expect("load host");
    assert_eq!(
        eval_view(&guest, 1, "String(window.open('about:blank'))"),
        "[object Window]"
    );
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow for about:blank popup");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    let started = Instant::now();
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 900, "height": 420, "density": 2.625, "targetId": target}),
        )
        .expect("adopt about:blank popup");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(500),
        "about:blank adoption waited {elapsed:?}"
    );
    teardown(root, guest, g);
}

#[test]
fn hello_rejects_mismatched_session_and_does_not_rebind() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "hello_rejects_mismatched_session_and_does_not_rebind",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let root = scratch("session-bind");
    let broker_socket = root.join("run").join("broker.sock");
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_raydo-webview"));
    let g = gate(&root, &broker_socket, &bin);
    let guest = WireGuest::connect(g.socket());
    let bad = guest
        .call(
            "hello",
            json!({"proto": 2, "client": "test/1", "session": "other-session"}),
        )
        .expect_err("mismatched session must be rejected");
    assert_eq!(bad["code"], json!("BAD_REQUEST"), "{bad}");
    let ok = guest
        .call("hello", json!({"proto": 2, "client": "test/1"}))
        .expect("normal hello");
    assert_eq!(ok["session"], json!("wv-fixb"), "{ok}");
    guest
        .call(
            "view.create",
            json!({"view": 1, "width": 900, "height": 420, "density": 2.625}),
        )
        .expect("view.create");
    let rebind = guest
        .call(
            "hello",
            json!({"proto": 2, "client": "test/1", "session": "other-session"}),
        )
        .expect_err("later hello must not rebind");
    assert_eq!(rebind["code"], json!("BAD_REQUEST"), "{rebind}");
    let again = guest
        .call("hello", json!({"proto": 2, "client": "test/1"}))
        .expect("repeat hello");
    assert_eq!(again["session"], json!("wv-fixb"), "{again}");
    assert!(guest
        .call(
            "view.evaluateJavascript",
            json!({"view": 1, "script": "1+1"})
        )
        .is_ok());
    teardown(root, guest, g);
}

#[test]
fn create_initial_url_routes_through_file_policy() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "create_initial_url_routes_through_file_policy",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("create-url");
    guest.set_fail_intercepts(true);
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "url": "file:///etc/hosts",
                "javascriptEnabled": true,
                "settings": {
                    "allowFileAccess": true,
                    "allowFileAccessFromFileURLs": true
                }
            }),
        )
        .expect("view.create with initial file url");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !intercept_urls(&guest).contains(&"file:///etc/hosts".to_string()) {
        assert!(
            Instant::now() < deadline,
            "initial URL bypassed interception: {:?}",
            intercept_urls(&guest)
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    std::thread::sleep(Duration::from_millis(150));
    let denied_body = eval_view(&guest, 2, "document.body ? document.body.textContent : ''");
    assert!(
        !denied_body.contains("localhost") && !denied_body.contains("127.0.0.1"),
        "initial file URL leaked host content: {denied_body:?}"
    );

    guest.set_fail_intercepts(false);
    let initial = "file:///data/user/0/app/files/initial.html";
    fulfill_file(
        &guest,
        initial,
        "text/html",
        "<!doctype html><html><body><h1 id=h>initial page</h1></body></html>",
        json!({}),
    );
    guest
        .call(
            "view.create",
            json!({
                "view": 3,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "url": initial,
                "javascriptEnabled": true,
                "settings": {
                    "allowFileAccess": true,
                    "allowFileAccessFromFileURLs": true
                }
            }),
        )
        .expect("view.create with fulfilled initial url");
    wait_eval_contains(
        &guest,
        3,
        "document.getElementById('h') ? document.getElementById('h').textContent : ''",
        "initial page",
    );
    assert!(
        intercept_urls(&guest).contains(&initial.to_string()),
        "fulfilled initial URL was not intercepted: {:?}",
        intercept_urls(&guest)
    );
    teardown(root, guest, g);
}

#[test]
fn adopted_popup_has_javascript_interfaces_before_first_inline_script() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "adopted_popup_has_javascript_interfaces_before_first_inline_script",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-jsi");
    let opener_url = "file:///data/user/0/app/files/popup-opener-inline.html";
    let popup_url = "file:///data/user/0/app/files/popup-inline.html";
    fulfill_file(
        &guest,
        opener_url,
        "text/html",
        "<!doctype html><html><body><p id=o>opener</p></body></html>",
        json!({}),
    );
    fulfill_file(
        &guest,
        popup_url,
        "text/html",
        "<!doctype html><html><body><h1 id=h>popup inline</h1><script>window.__bt=typeof window.childBridge;window.__pt=window.childBridge?typeof window.childBridge.ping:'missing';document.title='inline-ran';</script></body></html>",
        json!({}),
    );
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "allowFileAccess": true,
                "allowFileAccessFromFileURLs": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("opener settings");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": opener_url}))
        .expect("load opener");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('o') ? document.getElementById('o').textContent : ''",
        "opener",
    );
    eval_view(
        &guest,
        1,
        &format!("String(window.open('{popup_url}'))"),
    );
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow for popup");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "targetId": target,
                "javascriptEnabled": true,
                "settings": {
                    "allowFileAccess": true,
                    "allowFileAccessFromFileURLs": true
                },
                "javascriptInterfaces": {
                    "childBridge": ["ping"]
                }
            }),
        )
        .expect("adopt popup with javascript interface");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let state = eval_view(
            &guest,
            2,
            "(function(){return String(document.title)+'|'+String(window.__bt)+':'+String(window.__pt);})()",
        );
        if state == "inline-ran|object:function" {
            break;
        }
        if Instant::now() >= deadline {
            let body = eval_view(&guest, 2, "document.body ? document.body.textContent : ''");
            panic!("popup inline page did not load: state={state:?} body={body:?}");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        eval_view(&guest, 2, "String(window.__bt)+':'+String(window.__pt)"),
        "object:function"
    );
    assert!(
        intercept_urls(&guest).contains(&popup_url.to_string()),
        "popup first load must be intercepted: {:?}",
        intercept_urls(&guest)
    );
    teardown(root, guest, g);
}

#[test]
fn adopting_closed_popup_target_returns_no_view() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "adopting_closed_popup_target_returns_no_view",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-closed");
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("windows on");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body><p id=o>opener</p></body></html>"}),
        )
        .expect("load host");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('o') ? document.getElementById('o').textContent : ''",
        "opener",
    );
    eval_view(&guest, 1, "String(window.__w = window.open('about:blank'))");
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow for popup");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    guest
        .call("view.closeWindow", json!({"view": 1, "targetId": target}))
        .expect("close popup");
    let err = guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "targetId": target
            }),
        )
        .expect_err("closed popup must not adopt");
    assert_eq!(err["code"], json!("NO_VIEW"), "{err}");
    teardown(root, guest, g);
}

#[test]
fn loopback_http_page_is_not_mixed_content_blocked() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "loopback_http_page_is_not_mixed_content_blocked",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let Some(lan) = local_non_loopback() else {
        return;
    };
    let (root, g, guest) = setup("mixed-loopback");
    let server = ProbeServer::start();
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"javascriptEnabled": true}}),
        )
        .expect("settings");
    guest
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": format!(
                "http://127.0.0.1:{}/mixed?host={lan}&tag=loop",
                server.port
            )}),
        )
        .expect("load loopback page");
    wait_eval_contains(&guest, 1, "location.href", "/mixed");
    wait_eval_contains(&guest, 1, "String(window.__ran === true)", "true");
    let paths = server.paths();
    assert!(
        paths.iter().any(|p| p.starts_with("/probe?tag=loopimg")),
        "loopback page image should load: {paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.starts_with("/s.js?tag=loops")),
        "loopback page script should load: {paths:?}"
    );
    teardown(root, guest, g);
}


#[test]
fn provider_loopback_intercepts_are_opt_in_and_fulfilled_by_guest() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "provider_loopback_intercepts_are_opt_in_and_fulfilled_by_guest",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("loopback-flag");
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 1080, "height": 2400, "density": 2.625,
                   "loopbackIntercepts": true}),
        )
        .expect("view 2 create");
    let url = "http://127.0.0.1:9/guest-loopback";
    let body = b"<!doctype html><html><body><h1 id=x>guest loopback page</h1></body></html>";
    guest.set_intercept_file(
        url,
        json!({
            "action": "fulfill",
            "status": 200,
            "mime": "text/html",
            "bodyB64": raydo_webview::view::base64_encode(body),
        }),
    );
    guest
        .call("view.loadUrl", json!({"view": 2, "url": url}))
        .expect("load guest loopback");
    assert_eq!(
        eval_view(&guest, 2, "document.getElementById('x').textContent"),
        "guest loopback page"
    );
    let seen = guest.seen();
    let intercept = seen
        .iter()
        .find(|(_, msg)| {
            msg["op"] == json!("req.intercept")
                && msg["view"] == json!(2)
                && msg["url"] == json!(url)
        })
        .expect("guest loopback request must reach req.intercept");
    assert_eq!(intercept.1["postData"], json!(""), "{}", intercept.1);

    let plain = guest
        .call("view.loadUrl", json!({"view": 1, "url": url}))
        .expect_err("a view without loopbackIntercepts must not use req.intercept");
    assert_eq!(plain["code"], json!("NAVIGATION_FAILED"), "{plain}");
    assert!(
        seen.iter().all(|(_, msg)| !(msg["op"] == json!("req.intercept")
            && msg["view"] == json!(1)
            && msg["url"] == json!(url))),
        "view 1 must not intercept loopback: {:?}",
        guest.seen()
    );
    teardown(root, guest, g);
}

#[test]
fn adopted_popup_applies_child_settings_before_first_navigation() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "adopted_popup_applies_child_settings_before_first_navigation",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-settings");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind popup server");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().expect("addr").port();
    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let thread_stop = Arc::clone(&stop);
    let thread_seen = Arc::clone(&seen);
    std::thread::spawn(move || {
        while !thread_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                let text = String::from_utf8_lossy(&raw);
                                if let Some(split) = text.find("\r\n\r\n") {
                                    let headers = &text[..split];
                                    let len = headers
                                        .lines()
                                        .find_map(|line| {
                                            let (k, v) = line.split_once(':')?;
                                            if k.eq_ignore_ascii_case("content-length") {
                                                v.trim().parse::<usize>().ok()
                                            } else {
                                                None
                                            }
                                        })
                                        .unwrap_or(0);
                                    if raw.len() >= split + 4 + len {
                                        break;
                                    }
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                if raw.is_empty()
                                    || String::from_utf8_lossy(&raw).contains("\r\n\r\n")
                                {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    let request = String::from_utf8_lossy(&raw).to_string();
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_string();
                    thread_seen.lock().unwrap().push(request);
                    let body = if path == "/opener" {
                        format!(
                            "<!doctype html><html><body><a id=link href='http://127.0.0.1:{port}/popup'>open</a></body></html>"
                        )
                    } else if path == "/popup" {
                        "<!doctype html><html><head><title>popup-title</title></head><body><h1 id=h>popup page</h1><script>document.title='ran'</script></body></html>".to_string()
                    } else {
                        "<!doctype html><html><body>other</body></html>".to_string()
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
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
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("opener settings");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": format!("http://127.0.0.1:{port}/opener")}))
        .expect("load opener");
    wait_eval_contains(&guest, 1, "document.getElementById('link') ? document.getElementById('link').textContent : ''", "open");
    eval_view(
        &guest,
        1,
        &format!("String(window.open('http://127.0.0.1:{port}/popup'))"),
    );
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow for popup");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "targetId": target,
                "userAgent": "ChildUA/1.0",
                "javascriptEnabled": false,
                "settings": {"loadsImagesAutomatically": false}
            }),
        )
        .expect("adopt popup with child settings");
    wait_eval_contains(&guest, 2, "document.getElementById('h') ? document.getElementById('h').textContent : ''", "popup page");
    assert_eq!(eval_view(&guest, 2, "document.title"), "popup-title");
    let deadline = Instant::now() + Duration::from_secs(5);
    let popup_request = loop {
        let found = seen
            .lock()
            .unwrap()
            .iter()
            .find(|raw| raw.starts_with("GET /popup"))
            .cloned();
        if found.is_some() || Instant::now() >= deadline {
            break found;
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let popup_request = popup_request.unwrap_or_else(|| {
        panic!("no GET /popup request: {:?}", seen.lock().unwrap());
    });
    assert!(
        popup_request
            .to_ascii_lowercase()
            .contains("user-agent: childua/1.0"),
        "child UA must apply before first popup navigation: {popup_request}"
    );
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(("127.0.0.1", port));
    teardown(root, guest, g);
}

#[test]
fn javascript_bridge_replies_return_to_calling_frame() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "javascript_bridge_replies_return_to_calling_frame",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("jsi-frames");
    guest.set_js_responder(|msg| {
        let args = msg["argsJson"].as_str().unwrap_or("");
        let value = if args.contains("iframe") {
            "\"iframe-ok\""
        } else if args.contains("main") {
            "\"main-ok\""
        } else {
            "\"other\""
        };
        json!({"resultJson": value})
    });
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "javascriptEnabled": true,
                "javascriptInterfaces": {"testBridge": ["ping"]}
            }),
        )
        .expect("view.create with interface");
    let html = r#"<!doctype html><html><body>
<script>
window.__main='pending';
window.__frame='pending';
window.addEventListener('message',function(e){if(e.data&&e.data.frame){window.__frame=e.data.frame;}});
window.__main=window.testBridge.ping('main');
</script>
<iframe srcdoc="<script>parent.postMessage({frame:window.testBridge.ping('iframe')},'*');</script>"></iframe>
</body></html>"#;
    guest
        .call(
            "view.loadData",
            json!({"view": 2, "mime": "text/html", "encoding": "utf8", "data": html}),
        )
        .expect("load page with iframe");
    wait_eval_contains(
        &guest,
        2,
        "String(window.__main)+'|'+String(window.__frame)",
        "main-ok|iframe-ok",
    );
    let calls = guest
        .seen()
        .iter()
        .filter(|(_, msg)| msg["op"] == json!("js.call"))
        .count();
    assert_eq!(calls, 2, "both frames must call the bridge");
    teardown(root, guest, g);
}

#[test]
fn closing_popup_during_document_wait_returns_no_view() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "closing_popup_during_document_wait_returns_no_view",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-wait-close");
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("windows on");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body><p id=o>opener</p></body></html>"}),
        )
        .expect("load host");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('o') ? document.getElementById('o').textContent : ''",
        "opener",
    );
    eval_view(
        &guest,
        1,
        "String(window.__w = window.open('data:text/html,<p>wait</p>'))",
    );
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow for popup");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    let log = root.join("broker.log");
    let result = std::thread::scope(|scope| {
        let adopt = scope.spawn(|| {
            guest.call(
                "view.create",
                json!({
                    "view": 2,
                    "width": 900,
                    "height": 420,
                    "density": 2.625,
                    "targetId": target
                }),
            )
        });
        wait_log_contains(
            &log,
            &format!("adoption waiting target={target}"),
            Duration::from_secs(5),
        );
        let started = Instant::now();
        let closed = eval_view(
            &guest,
            1,
            "(function(){try{window.__w.close();return String(window.__w.closed);}catch(e){return 'err:'+e;}})()",
        );
        assert_eq!(closed, "true", "popup proxy must report closed");
        let outcome = adopt.join().expect("adoption thread");
        (outcome, started.elapsed())
    });
    let (result, elapsed) = result;
    let err = result.expect_err("closed popup must not adopt");
    assert_eq!(err["code"], json!("NO_VIEW"), "{err}");
    assert!(
        elapsed < Duration::from_millis(400),
        "cancellation must cut the Document wait short: {elapsed:?}"
    );
    teardown(root, guest, g);
}

#[test]
fn explicit_load_after_create_wins_over_initial_url() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "explicit_load_after_create_wins_over_initial_url",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("nav-order");
    let first = "file:///data/user/0/app/files/first.html";
    let second = "file:///data/user/0/app/files/second.html";
    fulfill_file(
        &guest,
        first,
        "text/html",
        "<!doctype html><html><body><h1 id=h>first page</h1></body></html>",
        json!({}),
    );
    fulfill_file(
        &guest,
        second,
        "text/html",
        "<!doctype html><html><body><h1 id=h>second page</h1></body></html>",
        json!({}),
    );
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "url": first,
                "javascriptEnabled": true,
                "settings": {
                    "allowFileAccess": true,
                    "allowFileAccessFromFileURLs": true
                }
            }),
        )
        .expect("view.create with initial url");
    guest
        .call("view.loadUrl", json!({"view": 2, "url": second}))
        .expect("explicit load");
    wait_eval_contains(
        &guest,
        2,
        "document.getElementById('h') ? document.getElementById('h').textContent : ''",
        "second page",
    );
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        eval_view(
            &guest,
            2,
            "document.getElementById('h') ? document.getElementById('h').textContent : ''"
        ),
        "second page"
    );
    let urls = intercept_urls(&guest);
    // The broker sends each intercept from its own thread, so their arrival
    // order proves nothing. The page above proves which load won.
    assert!(
        urls.iter().any(|url| url == first) && urls.iter().any(|url| url == second),
        "both loads must reach the guest: {urls:?}"
    );
    teardown(root, guest, g);
}

#[test]
fn initial_load_failure_reports_structured_error() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "initial_load_failure_reports_structured_error",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("nav-fail");
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "url": "http://[",
                "javascriptEnabled": true
            }),
        )
        .expect("view.create with malformed initial url");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut failure = None;
    while Instant::now() < deadline {
        if let Some(event) = guest.events().into_iter().find(|event| {
            event["event"] == json!("navigation.failed") && event["view"] == json!(2)
        }) {
            failure = Some(event);
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let event = failure.expect("initial load failure must emit navigation.failed");
    assert!(
        event["code"].as_str().is_some_and(|c| !c.is_empty()),
        "failure event needs a structured code: {event}"
    );
    teardown(root, guest, g);
}


#[test]
fn closing_popup_during_adoption_with_no_cache_never_returns_internal() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "closing_popup_during_adoption_with_no_cache_never_returns_internal",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let base = std::env::var_os("RAYDO_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("raydo-wvfixb-{}", std::process::id()))
        });
    let gate_file = base.join(format!(
        "b{}-popup-late-close-release-gate.txt",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).expect("create scratch base");
    std::fs::write(&gate_file, "").expect("init release gate");
    std::env::set_var("RAYDO_WEBVIEW_TEST_RELEASE_GATE", &gate_file);
    let (root, g, guest) = setup("popup-late-close");
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("windows on");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body><p id=o>opener</p></body></html>"}),
        )
        .expect("load host");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('o') ? document.getElementById('o').textContent : ''",
        "opener",
    );
    let log = root.join("broker.log");
    let mut saw_cancelled = false;
    for iteration in 0..6usize {
        let seen = guest
            .events()
            .into_iter()
            .filter(|event| event["event"] == json!("newWindow"))
            .count();
        eval_view(
            &guest,
            1,
            "String(window.__w = window.open('about:blank'))",
        );
        let event = wait_new_window_after(&guest, seen, Duration::from_secs(5));
        let target = event["targetId"].as_str().expect("targetId").to_string();
        std::fs::write(&gate_file, format!("{target}\n")).expect("write release gate");
        let outcome = std::thread::scope(|scope| {
            let adopt = scope.spawn(|| {
                guest.call(
                    "view.create",
                    json!({
                        "view": 2,
                        "width": 900,
                        "height": 420,
                        "density": 2.625,
                        "targetId": target,
                        "settings": {"cacheMode": 2}
                    }),
                )
            });
            wait_log_contains(
                &log,
                &format!("adoption release target={target}"),
                Duration::from_secs(5),
            );
            if iteration % 2 == 1 {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = eval_view(
                &guest,
                1,
                "(function(){try{window.__w.close();}catch(e){}return 'closed';})()",
            );
            std::thread::sleep(Duration::from_millis(50));
            std::fs::write(&gate_file, "").expect("clear release gate");
            adopt.join().expect("adoption thread")
        });
        match outcome {
            Ok(_) => {
                let _ = guest.call("view.destroy", json!({"view": 2}));
            }
            Err(err) => {
                assert_eq!(err["code"], json!("NO_VIEW"), "{err}");
                saw_cancelled = true;
            }
        }
    }
    std::env::remove_var("RAYDO_WEBVIEW_TEST_RELEASE_GATE");
    let _ = std::fs::remove_file(&gate_file);
    assert!(saw_cancelled, "popup close during adoption must return NO_VIEW");
    teardown(root, guest, g);
}

#[test]
fn adoption_setup_validation_errors_keep_their_codes() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "adoption_setup_validation_errors_keep_their_codes",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("popup-validation");
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("windows on");
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8",
                   "data": "<!doctype html><html><body><p id=o>opener</p></body></html>"}),
        )
        .expect("load host");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('o') ? document.getElementById('o').textContent : ''",
        "opener",
    );
    let seen = guest
        .events()
        .into_iter()
        .filter(|event| event["event"] == json!("newWindow"))
        .count();
    eval_view(
        &guest,
        1,
        "String(window.__w = window.open('about:blank'))",
    );
    let event = wait_new_window_after(&guest, seen, Duration::from_secs(5));
    let target = event["targetId"].as_str().expect("targetId").to_string();
    let err = guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "targetId": target,
                "javascriptInterfaces": {"bad": "not-an-array"}
            }),
        )
        .expect_err("malformed interfaces must fail");
    assert_eq!(err["code"], json!("BAD_REQUEST"), "{err}");
    let seen = guest
        .events()
        .into_iter()
        .filter(|event| event["event"] == json!("newWindow"))
        .count();
    eval_view(
        &guest,
        1,
        "String(window.__w = window.open('about:blank'))",
    );
    let event = wait_new_window_after(&guest, seen, Duration::from_secs(5));
    let target = event["targetId"].as_str().expect("targetId").to_string();
    let err = guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "targetId": target,
                "settings": {"unknownSetting": true}
            }),
        )
        .expect_err("rejected setting must fail");
    assert_eq!(err["code"], json!("UNSUPPORTED"), "{err}");
    teardown(root, guest, g);
}

#[test]
fn explicit_load_starts_promptly_behind_stalled_initial_page() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "explicit_load_starts_promptly_behind_stalled_initial_page",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("nav-stall");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stalled server");
    let port = listener.local_addr().expect("addr").port();
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = accepted_tx.send(());
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let _ = stop_rx.recv();
        }
    });
    let initial_url = format!("http://127.0.0.1:{port}/slow");
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "url": initial_url,
                "javascriptEnabled": true
            }),
        )
        .expect("create with stalled initial url");
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("initial navigation must reach the stalled server");
    let second = "file:///data/user/0/app/files/second.html";
    fulfill_file(
        &guest,
        second,
        "text/html",
        "<!doctype html><html><body><h1 id=h>second page</h1></body></html>",
        json!({}),
    );
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            let result = guest.call("view.loadUrl", json!({"view": 2, "url": second}));
            let _ = tx.send(result);
        });
        rx.recv_timeout(Duration::from_secs(4)).ok()
    });
    let elapsed = started.elapsed();
    let _ = stop_tx.send(());
    let _ = server.join();
    let result = result.unwrap_or_else(|| panic!("explicit load was blocked: {elapsed:?}"));
    result.expect("explicit load");
    assert!(
        elapsed < Duration::from_secs(4),
        "explicit load waited behind the stalled page: {elapsed:?}"
    );
    wait_eval_contains(
        &guest,
        2,
        "document.getElementById('h') ? document.getElementById('h').textContent : ''",
        "second page",
    );
    std::thread::sleep(Duration::from_millis(200));
    let failures: Vec<Value> = guest
        .events()
        .into_iter()
        .filter(|event| {
            event["event"] == json!("navigation.failed") && event["url"] == json!(initial_url)
        })
        .collect();
    assert!(
        failures.is_empty(),
        "superseded initial load must not report navigation.failed: {failures:?}"
    );
    teardown(root, guest, g);
}

enum HttpAction {
    Respond { mime: &'static str, body: String },
    HoldThenRespond { mime: &'static str, body: String },
    PartialThenHold { mime: &'static str, prefix: String },
    /// A literal status line plus headers, with no body.
    Head(&'static str),
}

fn html(body: impl Into<String>) -> HttpAction {
    HttpAction::Respond {
        mime: "text/html",
        body: body.into(),
    }
}

fn hold_html(body: impl Into<String>) -> HttpAction {
    HttpAction::HoldThenRespond {
        mime: "text/html",
        body: body.into(),
    }
}

fn write_response(stream: &mut TcpStream, mime: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn wait_gate(
    gates: &Arc<(Mutex<HashSet<String>>, Condvar)>,
    stop: &Arc<AtomicBool>,
    key: &str,
) -> bool {
    let (lock, cv) = &**gates;
    let mut released = lock.lock().unwrap();
    while !released.contains(key) {
        if stop.load(Ordering::SeqCst) {
            return false;
        }
        let (next, _) = cv.wait_timeout(released, Duration::from_millis(50)).unwrap();
        released = next;
    }
    true
}

struct NavServer {
    addr: SocketAddr,
    port: u16,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<String>>>,
    gates: Arc<(Mutex<HashSet<String>>, Condvar)>,
}

impl NavServer {
    fn start<F>(handler: F) -> Self
    where
        F: Fn(&str, usize) -> HttpAction + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind nav server");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let port = addr.port();
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let counts = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let gates = Arc::new((Mutex::new(HashSet::<String>::new()), Condvar::new()));
        let handler = Arc::new(handler);
        let thread_stop = Arc::clone(&stop);
        let thread_seen = Arc::clone(&seen);
        let thread_counts = Arc::clone(&counts);
        let thread_gates = Arc::clone(&gates);
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let stop = Arc::clone(&thread_stop);
                        let seen = Arc::clone(&thread_seen);
                        let counts = Arc::clone(&thread_counts);
                        let gates = Arc::clone(&thread_gates);
                        let handler = Arc::clone(&handler);
                        std::thread::spawn(move || {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                            let mut buf = [0u8; 8192];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            if n == 0 {
                                return;
                            }
                            let request = String::from_utf8_lossy(&buf[..n]).to_string();
                            let path = request
                                .lines()
                                .next()
                                .and_then(|line| line.split_whitespace().nth(1))
                                .unwrap_or("/")
                                .to_string();
                            seen.lock().unwrap().push(path.clone());
                            let count = {
                                let mut counts = counts.lock().unwrap();
                                let entry = counts.entry(path.clone()).or_insert(0);
                                *entry += 1;
                                *entry
                            };
                            match handler(&path, count) {
                                HttpAction::Respond { mime, body } => {
                                    write_response(&mut stream, mime, &body);
                                }
                                HttpAction::HoldThenRespond { mime, body } => {
                                    if wait_gate(&gates, &stop, &path) {
                                        write_response(&mut stream, mime, &body);
                                    }
                                }
                                HttpAction::Head(head) => {
                                    let _ = stream.write_all(
                                        format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n")
                                            .as_bytes(),
                                    );
                                }
                                HttpAction::PartialThenHold { mime, prefix } => {
                                    let head = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n{prefix}"
                                    );
                                    let _ = stream.write_all(head.as_bytes());
                                    let _ = stream.flush();
                                    let _ = wait_gate(&gates, &stop, &path);
                                }
                            }
                        });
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
            seen,
            gates,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn wait_seen(&self, path: &str, count: usize, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            let hits = self
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|seen| seen.as_str() == path)
                .count();
            if hits >= count {
                return;
            }
            if Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {count} request(s) to {path}; saw {:?}",
                    self.seen.lock().unwrap()
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn release(&self, path: &str) {
        let (lock, cv) = &*self.gates;
        lock.lock().unwrap().insert(path.to_string());
        cv.notify_all();
    }
}

impl Drop for NavServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.gates.1.notify_all();
        let _ = TcpStream::connect(self.addr);
    }
}

fn wait_until<F: FnMut() -> bool>(what: &str, timeout: Duration, mut ready: F) {
    let deadline = Instant::now() + timeout;
    loop {
        if ready() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn events_for(guest: &WireGuest, view: i64, event: &str) -> Vec<Value> {
    guest
        .events()
        .into_iter()
        .filter(|ev| ev["event"] == json!(event) && ev["view"] == json!(view))
        .collect()
}

fn nav_events(guest: &WireGuest, view: i64, from: usize) -> Vec<Value> {
    guest
        .events()
        .into_iter()
        .skip(from)
        .filter(|ev| {
            ev["view"] == json!(view)
                && ev["event"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("navigation."))
        })
        .collect()
}

fn wait_finished(
    guest: &WireGuest,
    view: i64,
    url: &str,
    title: &str,
    timeout: Duration,
) {
    wait_until(&format!("finished {url} ({title})"), timeout, || {
        events_for(guest, view, "navigation.finished")
            .iter()
            .any(|ev| ev["url"] == json!(url) && ev["title"] == json!(title))
    });
}

fn page(title: &str, body: &str) -> String {
    format!("<!doctype html><html><head><title>{title}</title></head><body>{body}</body></html>")
}

#[test]
fn initial_replacement_wire_result_and_events() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "initial_replacement_wire_result_and_events",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("irep");
    let server = NavServer::start(|path, _| match path {
        "/hold/a" => hold_html(page("A page", "<h1 id=h>A page</h1>")),
        "/b" => html(page("B page", "<h1 id=h>B page</h1>")),
        "/c" => html(page("C page", "<h1 id=h>C page</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    let a_url = server.url("/hold/a");
    let b_url = server.url("/b");
    let c_url = server.url("/c");
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "url": a_url,
                "javascriptEnabled": true
            }),
        )
        .expect("view.create with initial url");
    server.wait_seen("/hold/a", 1, Duration::from_secs(5));
    let reply = guest
        .call("view.loadUrl", json!({"view": 2, "url": b_url}))
        .expect("replacement load");
    assert_eq!(reply["url"], json!(b_url), "{reply}");
    assert_eq!(reply["title"], json!("B page"), "{reply}");
    wait_finished(&guest, 2, &b_url, "B page", Duration::from_secs(5));
    server.release("/hold/a");
    let reply = guest
        .call("view.loadUrl", json!({"view": 2, "url": c_url}))
        .expect("barrier load");
    assert_eq!(reply["url"], json!(c_url), "{reply}");
    assert_eq!(reply["title"], json!("C page"), "{reply}");
    wait_finished(&guest, 2, &c_url, "C page", Duration::from_secs(5));
    let finished = events_for(&guest, 2, "navigation.finished");
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(b_url), json!(c_url)], "{finished:?}");
    assert!(finished
        .iter()
        .all(|ev| ev["url"] != json!(a_url) && ev["title"] != json!("A page")));
    assert!(
        events_for(&guest, 2, "navigation.failed").is_empty(),
        "{:?}",
        guest.events()
    );
    let all = nav_events(&guest, 2, 0);
    let b_commit = all
        .iter()
        .position(|ev| ev["event"] == json!("navigation.committed") && ev["url"] == json!(b_url))
        .expect("B commit");
    let b_finish = all
        .iter()
        .position(|ev| ev["event"] == json!("navigation.finished") && ev["url"] == json!(b_url))
        .expect("B finish");
    assert!(b_commit < b_finish, "{all:?}");
    teardown(root, guest, g);
}

#[test]
fn deferred_popup_replacement_wire_result_and_events() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "deferred_popup_replacement_wire_result_and_events",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("prep");
    let server = NavServer::start(|path, _| match path {
        "/hold/popup-a" => hold_html(page("Popup A", "<p>popup a</p>")),
        "/popup-b" => html(page("Popup B", "<h1 id=h>Popup B</h1>")),
        "/popup-c" => html(page("Popup C", "<h1 id=h>Popup C</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    guest
        .call(
            "view.settings",
            json!({"view": 1, "settings": {
                "supportMultipleWindows": true,
                "javascriptEnabled": true
            }}),
        )
        .expect("opener settings");
    guest
        .call(
            "view.loadData",
            json!({
                "view": 1,
                "mime": "text/html",
                "encoding": "utf8",
                "data": page("Opener", "<p id=o>opener</p>")
            }),
        )
        .expect("load opener");
    wait_eval_contains(
        &guest,
        1,
        "document.getElementById('o') ? document.getElementById('o').textContent : ''",
        "opener",
    );
    let a_url = server.url("/hold/popup-a");
    let b_url = server.url("/popup-b");
    let c_url = server.url("/popup-c");
    assert_eq!(
        eval_view(&guest, 1, &format!("String(window.open('{a_url}'))")),
        "[object Window]"
    );
    let event = guest
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow event");
    assert_eq!(event["url"], json!(a_url), "{event}");
    let target = event["targetId"].as_str().expect("targetId").to_string();
    guest
        .call(
            "view.create",
            json!({
                "view": 2,
                "width": 900,
                "height": 420,
                "density": 2.625,
                "targetId": target,
                "javascriptEnabled": true
            }),
        )
        .expect("adopt popup");
    server.wait_seen("/hold/popup-a", 1, Duration::from_secs(5));
    let reply = guest
        .call("view.loadUrl", json!({"view": 2, "url": b_url}))
        .expect("popup replacement");
    assert_eq!(reply["url"], json!(b_url), "{reply}");
    assert_eq!(reply["title"], json!("Popup B"), "{reply}");
    wait_finished(&guest, 2, &b_url, "Popup B", Duration::from_secs(5));
    server.release("/hold/popup-a");
    let reply = guest
        .call("view.loadUrl", json!({"view": 2, "url": c_url}))
        .expect("popup barrier load");
    assert_eq!(reply["url"], json!(c_url), "{reply}");
    assert_eq!(reply["title"], json!("Popup C"), "{reply}");
    wait_finished(&guest, 2, &c_url, "Popup C", Duration::from_secs(5));
    let finished = events_for(&guest, 2, "navigation.finished");
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(b_url), json!(c_url)], "{finished:?}");
    assert!(finished.iter().all(|ev| ev["url"] != json!(a_url)));
    assert!(
        events_for(&guest, 2, "navigation.failed").is_empty(),
        "{:?}",
        guest.events()
    );
    teardown(root, guest, g);
}

#[test]
fn stalled_interception_replacement_is_quiet() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "stalled_interception_replacement_is_quiet",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("sint");
    let server = NavServer::start(|path, _| match path {
        "/hold/intercepted" => hold_html(page("Intercepted A", "<p>a</p>")),
        "/winner" => html(page("Winner", "<h1 id=h>Winner</h1>")),
        "/after" => html(page("After", "<h1 id=h>After</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    guest
        .call("view.setInterceptAll", json!({"view": 1, "enabled": true}))
        .expect("intercept all");
    let a_url = server.url("/hold/intercepted");
    let winner_url = server.url("/winner");
    let after_url = server.url("/after");
    let (tx, rx) = std::sync::mpsc::channel();
    let outcome = std::thread::scope(|scope| {
        let tx = tx.clone();
        let a_call = {
            let guest = &guest;
            let a_url = a_url.clone();
            scope.spawn(move || {
                let result = guest.call("view.loadUrl", json!({"view": 1, "url": a_url}));
                let _ = tx.send(result);
            })
        };
        server.wait_seen("/hold/intercepted", 1, Duration::from_secs(5));
        wait_until("intercepted request", Duration::from_secs(5), || {
            intercept_urls(&guest).contains(&a_url)
        });
        let winner = guest.call("view.loadUrl", json!({"view": 1, "url": winner_url}));
        let loser = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(error) => {
                server.release("/hold/intercepted");
                let _ = a_call.join();
                panic!("superseded caller must wake while old request is held: {error}");
            }
        };
        server.release("/hold/intercepted");
        let _ = a_call.join();
        (winner, loser)
    });
    let (winner, loser) = outcome;
    let winner = winner.expect("winner load");
    assert_eq!(winner["url"], json!(winner_url), "{winner}");
    assert_eq!(winner["title"], json!("Winner"), "{winner}");
    wait_finished(&guest, 1, &winner_url, "Winner", Duration::from_secs(5));
    let loser = loser.expect_err("superseded caller must not succeed with another tuple");
    assert_eq!(loser["code"], json!("NAVIGATION_ABORTED"), "{loser}");
    assert!(
        !loser.to_string().contains("Winner"),
        "loser must not see winner tuple: {loser}"
    );
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": after_url}))
        .expect("barrier load");
    assert_eq!(reply["url"], json!(after_url), "{reply}");
    assert_eq!(reply["title"], json!("After"), "{reply}");
    wait_finished(&guest, 1, &after_url, "After", Duration::from_secs(5));
    let finished = events_for(&guest, 1, "navigation.finished");
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(winner_url), json!(after_url)], "{finished:?}");
    assert!(
        events_for(&guest, 1, "navigation.failed").is_empty(),
        "{:?}",
        guest.events()
    );
    teardown(root, guest, g);
}

#[test]
fn equal_url_overlap_isolates_callers() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "equal_url_overlap_isolates_callers",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("eurl");
    let server = NavServer::start(|path, count| {
        if path == "/same" && count == 1 {
            hold_html(page("Loser", "<h1 id=h>Loser</h1>"))
        } else if path == "/same" {
            html(page("Winner", "<h1 id=h>Winner</h1>"))
        } else {
            html(page("After", "<h1 id=h>After</h1>"))
        }
    });
    let same_url = server.url("/same");
    let after_url = server.url("/after");
    let (tx, rx) = std::sync::mpsc::channel();
    let (winner, loser) = std::thread::scope(|scope| {
        let tx = tx.clone();
        let first = {
            let guest = &guest;
            let same_url = same_url.clone();
            scope.spawn(move || {
                let result = guest.call("view.loadUrl", json!({"view": 1, "url": same_url}));
                let _ = tx.send(result);
            })
        };
        server.wait_seen("/same", 1, Duration::from_secs(5));
        let winner = guest.call("view.loadUrl", json!({"view": 1, "url": same_url}));
        let loser = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(error) => {
                server.release("/same");
                let _ = first.join();
                panic!("superseded same-url caller must wake without old reply: {error}");
            }
        };
        server.release("/same");
        let _ = first.join();
        (winner, loser)
    });
    let winner = winner.expect("second same-url load");
    assert_eq!(winner["url"], json!(same_url), "{winner}");
    assert_eq!(winner["title"], json!("Winner"), "{winner}");
    wait_finished(&guest, 1, &same_url, "Winner", Duration::from_secs(5));
    let loser = loser.expect_err("first caller must not receive the winner tuple");
    assert_eq!(loser["code"], json!("NAVIGATION_ABORTED"), "{loser}");
    assert!(!loser.to_string().contains("Winner"), "{loser}");
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": after_url}))
        .expect("barrier load");
    assert_eq!(reply["url"], json!(after_url), "{reply}");
    assert_eq!(reply["title"], json!("After"), "{reply}");
    wait_finished(&guest, 1, &after_url, "After", Duration::from_secs(5));
    let finished = events_for(&guest, 1, "navigation.finished");
    let pairs: Vec<(Value, Value)> = finished
        .iter()
        .map(|ev| (ev["url"].clone(), ev["title"].clone()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            (json!(same_url), json!("Winner")),
            (json!(after_url), json!("After")),
        ],
        "{finished:?}"
    );
    assert!(
        events_for(&guest, 1, "navigation.failed").is_empty(),
        "{:?}",
        guest.events()
    );
    assert_eq!(
        eval_view(&guest, 1, "document.getElementById('h') ? document.getElementById('h').textContent : ''"),
        "After"
    );
    teardown(root, guest, g);
}

#[test]
fn late_superseded_load_failure_is_ignored() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "late_superseded_load_failure_is_ignored",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("lfail");
    let server = NavServer::start(|path, _| match path {
        "/partial/a" => HttpAction::PartialThenHold {
            mime: "text/html",
            prefix: "<!doctype html><html><head><title>A page</title></head><body><p id=a>A".to_string(),
        },
        "/b" => html(page("B page", "<h1 id=h>B page</h1>")),
        "/c" => html(page("C page", "<h1 id=h>C page</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    let a_url = server.url("/partial/a");
    let b_url = server.url("/b");
    let c_url = server.url("/c");
    let (tx, rx) = std::sync::mpsc::channel();
    let (b_result, a_result) = std::thread::scope(|scope| {
        let tx = tx.clone();
        let a_call = {
            let guest = &guest;
            let a_url = a_url.clone();
            scope.spawn(move || {
                let result = guest.call("view.loadUrl", json!({"view": 1, "url": a_url}));
                let _ = tx.send(result);
            })
        };
        server.wait_seen("/partial/a", 1, Duration::from_secs(5));
        wait_until("A commit", Duration::from_secs(5), || {
            events_for(&guest, 1, "navigation.committed")
                .iter()
                .any(|ev| ev["url"] == json!(a_url))
        });
        let b_result = guest.call("view.loadUrl", json!({"view": 1, "url": b_url}));
        let a_result = match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(error) => {
                server.release("/partial/a");
                let _ = a_call.join();
                panic!("superseded committed waiter must wake promptly: {error}");
            }
        };
        server.release("/partial/a");
        let _ = a_call.join();
        (b_result, a_result)
    });
    let b_result = b_result.expect("replacement load");
    assert_eq!(b_result["url"], json!(b_url), "{b_result}");
    assert_eq!(b_result["title"], json!("B page"), "{b_result}");
    wait_finished(&guest, 1, &b_url, "B page", Duration::from_secs(5));
    let a_result = a_result.expect_err("superseded committed load must abort quietly");
    assert_eq!(a_result["code"], json!("NAVIGATION_ABORTED"), "{a_result}");
    assert!(!a_result.to_string().contains("B page"), "{a_result}");
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": c_url}))
        .expect("barrier load");
    assert_eq!(reply["url"], json!(c_url), "{reply}");
    assert_eq!(reply["title"], json!("C page"), "{reply}");
    wait_finished(&guest, 1, &c_url, "C page", Duration::from_secs(5));
    let finished = events_for(&guest, 1, "navigation.finished");
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(b_url), json!(c_url)], "{finished:?}");
    assert!(
        events_for(&guest, 1, "navigation.failed").is_empty(),
        "{:?}",
        guest.events()
    );
    teardown(root, guest, g);
}

#[test]
fn malformed_current_load_reports_failure_and_keeps_document() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "malformed_current_load_reports_failure_and_keeps_document",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("mload");
    let server = NavServer::start(|path, _| match path {
        "/good" => html(page("Good page", "<h1 id=h>Good page</h1>")),
        "/after" => html(page("After page", "<h1 id=h>After page</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    let good_url = server.url("/good");
    let after_url = server.url("/after");
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": good_url}))
        .expect("good load");
    assert_eq!(reply["url"], json!(good_url), "{reply}");
    assert_eq!(reply["title"], json!("Good page"), "{reply}");
    wait_finished(&guest, 1, &good_url, "Good page", Duration::from_secs(5));
    let baseline = guest.events().len();
    let error = guest
        .call("view.loadUrl", json!({"view": 1, "url": "http://["}))
        .expect_err("malformed url must fail");
    assert_eq!(error["code"], json!("NAVIGATION_FAILED"), "{error}");
    assert!(
        error["message"].as_str().is_some_and(|message| !message.is_empty()),
        "{error}"
    );
    assert_eq!(eval_view(&guest, 1, "document.title"), "Good page");
    assert_eq!(eval_view(&guest, 1, "location.href"), good_url);
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": after_url}))
        .expect("after malformed load");
    assert_eq!(reply["url"], json!(after_url), "{reply}");
    assert_eq!(reply["title"], json!("After page"), "{reply}");
    wait_finished(&guest, 1, &after_url, "After page", Duration::from_secs(5));
    let events = nav_events(&guest, 1, baseline);
    let bad: Vec<Value> = events
        .iter()
        .filter(|ev| {
            ev["event"] != json!("navigation.finished")
                || ev["url"] != json!(after_url)
        })
        .filter(|ev| {
            let url = ev["url"].as_str().unwrap_or("");
            url.contains("http://[") || url.contains("chrome-error")
                || ev["event"] == json!("navigation.failed")
        })
        .cloned()
        .collect();
    assert!(bad.is_empty(), "malformed load leaked events: {bad:?}");
    let finished = events_for(&guest, 1, "navigation.finished");
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(good_url), json!(after_url)], "{finished:?}");
    assert!(
        events_for(&guest, 1, "navigation.failed").is_empty(),
        "{:?}",
        guest.events()
    );
    teardown(root, guest, g);
}

#[test]
fn fragment_navigation_wire_result_and_finish() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "fragment_navigation_wire_result_and_finish",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("frag");
    let server = NavServer::start(|path, _| match path {
        "/frag/page" => html(page("Fragment Page", "<h1 id=h>fragment page</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    let base_url = server.url("/frag/page");
    let fragment_url = format!("{base_url}#section");
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": base_url}))
        .expect("base load");
    assert_eq!(reply["url"], json!(base_url), "{reply}");
    assert_eq!(reply["title"], json!("Fragment Page"), "{reply}");
    wait_finished(&guest, 1, &base_url, "Fragment Page", Duration::from_secs(5));
    let baseline = guest.events().len();
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": fragment_url}))
        .expect("fragment load");
    assert_eq!(reply["url"], json!(fragment_url), "{reply}");
    assert_eq!(reply["title"], json!("Fragment Page"), "{reply}");
    wait_finished(
        &guest,
        1,
        &fragment_url,
        "Fragment Page",
        Duration::from_secs(5),
    );
    let events = nav_events(&guest, 1, baseline);
    let commits: Vec<Value> = events
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.committed"))
        .cloned()
        .collect();
    assert!(commits.is_empty(), "fragment must not commit: {commits:?}");
    let finished: Vec<Value> = events
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.finished"))
        .cloned()
        .collect();
    assert_eq!(finished.len(), 1, "{events:?}");
    assert_eq!(finished[0]["url"], json!(fragment_url), "{finished:?}");
    assert_eq!(finished[0]["title"], json!("Fragment Page"), "{finished:?}");
    assert!(
        events.iter().all(|ev| ev["event"] != json!("navigation.failed")),
        "{events:?}"
    );
    assert_eq!(eval_view(&guest, 1, "location.href"), fragment_url);
    assert_eq!(eval_view(&guest, 1, "document.title"), "Fragment Page");
    teardown(root, guest, g);
}

#[test]
fn spa_boot_navigation_keeps_live_route_and_title() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "spa_boot_navigation_keeps_live_route_and_title",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("spa");
    let server = NavServer::start(|path, _| match path {
        "/spa/a" => html(page("Page A", "<h1 id=h>Page A</h1>")),
        "/spa/b" => html(
            "<title>Old B</title>\
             <h1 id=h>SPA B</h1>\
             <script>history.replaceState(null, '', '/spa/home'); document.title = 'SPA B';</script>",
        ),
        _ => html(page("Other", "<p>other</p>")),
    });
    let first_url = server.url("/spa/a");
    let second_url = server.url("/spa/b");
    let live_url = server.url("/spa/home");
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": first_url}))
        .expect("first load");
    assert_eq!(reply["url"], json!(first_url), "{reply}");
    assert_eq!(reply["title"], json!("Page A"), "{reply}");
    wait_finished(&guest, 1, &first_url, "Page A", Duration::from_secs(5));
    let baseline = guest.events().len();
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": second_url}))
        .expect("spa boot load");
    assert_eq!(reply["url"], json!(live_url), "{reply}");
    assert_eq!(reply["title"], json!("SPA B"), "{reply}");
    wait_finished(&guest, 1, &live_url, "SPA B", Duration::from_secs(5));
    let events = nav_events(&guest, 1, baseline);
    let finished: Vec<Value> = events
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.finished"))
        .cloned()
        .collect();
    assert_eq!(finished.len(), 1, "{events:?}");
    assert_eq!(finished[0]["url"], json!(live_url), "{finished:?}");
    assert_eq!(finished[0]["title"], json!("SPA B"), "{finished:?}");
    assert!(finished
        .iter()
        .all(|ev| ev["title"] != json!("Page A") && ev["title"] != json!("Old B")));
    assert!(events.iter().all(|ev| {
        ev["event"] != json!("navigation.failed")
            && !(ev["event"] == json!("navigation.finished")
                && ev["url"] == json!(second_url))
    }));
    assert_eq!(eval_view(&guest, 1, "location.href"), live_url);
    assert_eq!(eval_view(&guest, 1, "document.title"), "SPA B");
    assert_eq!(
        eval_view(
            &guest,
            1,
            "document.getElementById('h') ? document.getElementById('h').textContent : ''"
        ),
        "SPA B"
    );
    teardown(root, guest, g);
}

#[test]
fn data_base_override_drives_wire_urls() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "data_base_override_drives_wire_urls",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("dbase");
    let server = NavServer::start(|path, _| match path {
        "/plain" => html(page("Plain", "<h1 id=h>Plain</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    let data = page("Base Page", "<h1 id=h>Base Page</h1>");
    let base_a = server.url("/base-a/index.html");
    let base_b = server.url("/base-b/index.html");
    let plain_url = server.url("/plain");
    let baseline = guest.events().len();
    let reply = guest
        .call(
            "view.loadData",
            json!({
                "view": 1,
                "mime": "text/html",
                "encoding": "utf8",
                "data": data,
                "baseUrl": base_a
            }),
        )
        .expect("loadData base A");
    assert_eq!(reply["url"], json!(base_a), "{reply}");
    wait_finished(&guest, 1, &base_a, "Base Page", Duration::from_secs(5));
    let reply = guest
        .call(
            "view.loadData",
            json!({
                "view": 1,
                "mime": "text/html",
                "encoding": "utf8",
                "data": data,
                "baseUrl": base_b
            }),
        )
        .expect("loadData base B");
    assert_eq!(reply["url"], json!(base_b), "{reply}");
    wait_finished(&guest, 1, &base_b, "Base Page", Duration::from_secs(5));
    let events = nav_events(&guest, 1, baseline);
    let commits: Vec<Value> = events
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.committed"))
        .map(|ev| ev["url"].clone())
        .collect();
    assert_eq!(commits, vec![json!(base_a), json!(base_b)], "{events:?}");
    let finished: Vec<Value> = events
        .iter()
        .filter(|ev| ev["event"] == json!("navigation.finished"))
        .cloned()
        .collect();
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(base_a), json!(base_b)], "{finished:?}");
    assert!(finished
        .iter()
        .all(|ev| ev["title"] == json!("Base Page")
            && !ev["url"].as_str().unwrap_or("").starts_with("data:")));
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": plain_url}))
        .expect("plain load after data bases");
    assert_eq!(reply["url"], json!(plain_url), "{reply}");
    assert_eq!(reply["title"], json!("Plain"), "{reply}");
    wait_finished(&guest, 1, &plain_url, "Plain", Duration::from_secs(5));
    assert_eq!(eval_view(&guest, 1, "location.href"), plain_url);
    teardown(root, guest, g);
}

#[test]
fn blocked_port_load_emits_no_finish_and_recovers() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "blocked_port_load_emits_no_finish_and_recovers",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("bport");
    let server = NavServer::start(|path, _| match path {
        "/ok" => html(page("Ok page", "<h1 id=h>Ok page</h1>")),
        _ => html(page("Other", "<p>other</p>")),
    });
    let bad_url = "http://127.0.0.1:6000/".to_string();
    let error = guest
        .call("view.loadUrl", json!({"view": 1, "url": bad_url}))
        .expect_err("blocked port must fail");
    assert_eq!(error["code"], json!("NAVIGATION_FAILED"), "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("ERR_UNSAFE_PORT")),
        "{error}"
    );
    let ok_url = server.url("/ok");
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": ok_url}))
        .expect("recovery load");
    assert_eq!(reply["url"], json!(ok_url), "{reply}");
    assert_eq!(reply["title"], json!("Ok page"), "{reply}");
    wait_finished(&guest, 1, &ok_url, "Ok page", Duration::from_secs(5));
    let events = nav_events(&guest, 1, 0);
    let finished = events_for(&guest, 1, "navigation.finished");
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(ok_url)], "{finished:?}");
    let leaked: Vec<Value> = events
        .iter()
        .filter(|ev| {
            ev["url"]
                .as_str()
                .is_some_and(|url| url.contains("6000") || url.contains("chrome-error"))
        })
        .cloned()
        .collect();
    assert!(leaked.is_empty(), "error page leaked events: {leaked:?}");
    assert!(
        events_for(&guest, 1, "navigation.failed").is_empty(),
        "explicit load must use the command error: {:?}",
        guest.events()
    );
    assert_eq!(eval_view(&guest, 1, "location.href"), ok_url);
    assert_eq!(eval_view(&guest, 1, "document.title"), "Ok page");
    teardown(root, guest, g);
}

#[test]
fn child_frame_failure_does_not_fail_main_navigation() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "child_frame_failure_does_not_fail_main_navigation",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("cfail");
    let closed = TcpListener::bind("127.0.0.1:0").expect("bind closed port");
    let closed_port = closed.local_addr().expect("closed addr").port();
    drop(closed);
    let child_url = format!("http://127.0.0.1:{closed_port}/");
    let server = NavServer::start(move |path, _| match path {
        "/child" => html(page(
            "Parent page",
            &format!("<h1 id=h>Parent page</h1><iframe src='{child_url}'></iframe>"),
        )),
        _ => html(page("Other", "<p>other</p>")),
    });
    let url = server.url("/child");
    let reply = guest
        .call("view.loadUrl", json!({"view": 1, "url": url}))
        .expect("main load with failing child frame");
    assert_eq!(reply["url"], json!(url), "{reply}");
    assert_eq!(reply["title"], json!("Parent page"), "{reply}");
    wait_finished(&guest, 1, &url, "Parent page", Duration::from_secs(5));
    let events = nav_events(&guest, 1, 0);
    let finished = events_for(&guest, 1, "navigation.finished");
    let urls: Vec<Value> = finished.iter().map(|ev| ev["url"].clone()).collect();
    assert_eq!(urls, vec![json!(url)], "{finished:?}");
    assert!(
        events.iter().all(|ev| ev["event"] != json!("navigation.failed")),
        "child frame failure must not fail the main frame: {events:?}"
    );
    assert_eq!(eval_view(&guest, 1, "document.title"), "Parent page");
    teardown(root, guest, g);
}

const LINK_PAGE: &str = "<a id=empty href='/empty'>204</a>\
    <a id=file href='/file'>file</a>\
    <a id=denied href='/hold/denied'>denied</a>\
    <a id=frag href='#clicked'>frag</a>";

fn link_server() -> NavServer {
    NavServer::start(|path, _| match path {
        "/empty" => HttpAction::Head("204 No Content"),
        "/file" => HttpAction::Head(
            "200 OK\r\nContent-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=a.bin\r\nContent-Length: 0",
        ),
        // Held, so the app's answer always precedes the commit.
        "/hold/denied" => hold_html(page("Denied", "<p>denied</p>")),
        "/hold/slow" => hold_html(page("Slow", "<p>slow</p>")),
        "/partial/stalled" => html(page(
            "Stalled",
            "<h1 id=h>stalled</h1><a id=frag href='#clicked'>frag</a><img src='/hold/img'>",
        )),
        "/hold/img" => hold_html(""),
        "/own" => html(page("Own", "<h1 id=h>own</h1>")),
        _ => html(page("Links", LINK_PAGE)),
    })
}

/// Every `(event, url)` navigation event of view 1 since `from`.
fn nav_pairs(guest: &WireGuest, from: usize) -> Vec<(String, String)> {
    nav_events(guest, 1, from)
        .iter()
        .map(|ev| {
            let name = ev["event"].as_str().unwrap_or("");
            let code = if name == "navigation.failed" {
                format!(" {}", ev["code"].as_str().unwrap_or(""))
            } else {
                String::new()
            };
            (
                format!("{}{code}", name.trim_start_matches("navigation.")),
                ev["url"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect()
}

fn pair(event: &str, url: &str) -> (String, String) {
    (event.to_string(), url.to_string())
}

fn load_within(guest: &WireGuest, url: &str, limit: Duration) -> Result<Value, Value> {
    let started = Instant::now();
    let result = guest.call("view.loadUrl", json!({"view": 1, "url": url}));
    assert!(
        started.elapsed() < limit,
        "{url} stalled for {:?}",
        started.elapsed()
    );
    result
}

fn click(guest: &WireGuest, id: &str) {
    eval_view(guest, 1, &format!("document.getElementById('{id}').click(); 'ok'"));
}

/// F3/F4/F7: a cross-document start that never commits leaves the old document
/// usable. The next fragment load completes at once and in-page fragments still
/// finish.
#[test]
fn uncommitted_navigation_keeps_document_for_fragments() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "uncommitted_navigation_keeps_document_for_fragments",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("nocommit");
    let server = link_server();
    let fast = Duration::from_secs(5);
    let base = server.url("/page");
    let denied = server.url("/hold/denied");
    let deny_url = denied.clone();
    let (denied_tx, denied_rx) = std::sync::mpsc::channel();
    guest.set_override_responder(move |url| {
        if url == deny_url {
            let _ = denied_tx.send(());
            false
        } else {
            true
        }
    });
    load_within(&guest, &base, fast).expect("base load");
    wait_finished(&guest, 1, &base, "Links", fast);
    let frag_url = format!("{base}#clicked");
    for (case, aborted) in [("empty", vec![]), ("file", vec![]), ("denied", vec![])] {
        let from = guest.events().len();
        click(&guest, case);
        if case == "denied" {
            denied_rx.recv_timeout(fast).expect("denied link asked");
        } else {
            server.wait_seen(&format!("/{case}"), 1, fast);
        }
        if case == "file" {
            wait_until("download", fast, || {
                guest.events().iter().skip(from).any(|ev| ev["event"] == json!("download.start"))
            });
        }
        let target = format!("{base}#after-{case}");
        let reply = load_within(&guest, &target, fast)
            .unwrap_or_else(|e| panic!("fragment after {case}: {e}"));
        assert_eq!(reply["url"], json!(target), "{reply}");
        click(&guest, "frag");
        wait_until("in-page fragment", fast, || {
            nav_pairs(&guest, from).contains(&pair("finished", &frag_url))
        });
        let mut expected = aborted;
        expected.push(pair("finished", &target));
        expected.push(pair("finished", &frag_url));
        assert_eq!(nav_pairs(&guest, from), expected, "{case}");
    }

    // The same responses to an explicit load: 204 finishes once, a download is
    // silent, and both leave the document in place.
    let empty = server.url("/empty");
    for (path, mut expected) in [("/empty", vec![pair("failed ERR_ABORTED", &empty)]), ("/file", vec![])] {
        let from = guest.events().len();
        let error = load_within(&guest, &server.url(path), fast).expect_err("must not commit");
        assert_eq!(error["code"], json!("NAVIGATION_ABORTED"), "{error}");
        click(&guest, "frag");
        expected.push(pair("finished", &frag_url));
        wait_until("in-page fragment", fast, || {
            nav_pairs(&guest, from).contains(&pair("finished", &frag_url))
        });
        assert_eq!(nav_pairs(&guest, from), expected, "{path}");
    }
    teardown(root, guest, g);
}

/// Android never asks `shouldOverrideUrlLoading` about a POST form or a reload,
/// so an app that overrides every link does not cancel them.
#[test]
fn post_forms_and_reloads_skip_should_override() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "post_forms_and_reloads_skip_should_override",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("postreload");
    let server = NavServer::start(|path, _| match path {
        "/login" => html(page("Logged in", "<p>welcome</p>")),
        _ => html(page(
            "Form",
            "<form method=post action='/login'><input name=u value=ada><button id=send>go</button></form>\
             <a id=link href='/linked'>link</a>",
        )),
    });
    let fast = Duration::from_secs(5);
    let asked = Arc::new(Mutex::new(Vec::<String>::new()));
    let record = Arc::clone(&asked);
    guest.set_override_responder(move |url| {
        record.lock().unwrap().push(url.to_string());
        false
    });
    let base = server.url("/form");
    load_within(&guest, &base, fast).expect("form page");
    wait_finished(&guest, 1, &base, "Form", fast);
    guest.call("view.reload", json!({"view": 1})).expect("reload");
    server.wait_seen("/form", 2, fast);
    eval_view(&guest, 1, "location.reload(); 'ok'");
    server.wait_seen("/form", 3, fast);
    wait_until("reloaded form", fast, || {
        eval_view(&guest, 1, "String(!!document.getElementById('send'))") == "true"
    });
    click(&guest, "send");
    wait_until("login page", fast, || eval_view(&guest, 1, "document.title") == "Logged in");
    assert_eq!(*asked.lock().unwrap(), Vec::<String>::new());

    load_within(&guest, &base, fast).expect("form page again");
    click(&guest, "link");
    wait_until("link asked", fast, || !asked.lock().unwrap().is_empty());
    assert_eq!(*asked.lock().unwrap(), vec![server.url("/linked")]);
    teardown(root, guest, g);
}

/// F1/F4/F5: fragment loads complete by the engine's own normalized URL, and
/// in-page fragments keep finishing after them while path routes never do.
#[test]
fn fragment_urls_normalize_and_later_fragments_finish() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "fragment_urls_normalize_and_later_fragments_finish",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("fragnorm");
    let server = link_server();
    let fast = Duration::from_secs(5);
    let base = server.url("/");
    let origin = server.url("");
    let from = guest.events().len();
    load_within(&guest, &base, fast).expect("base load");
    let mut expected = vec![pair("committed", &base), pair("finished", &base)];
    for (requested, normalized) in [
        (format!("{base}#a"), format!("{base}#a")),
        (format!("{base}#my note"), format!("{base}#my%20note")),
        (format!("{origin}#root"), format!("{base}#root")),
        (
            origin.replace("http://", "HTTP://") + "/./#\u{e9}",
            format!("{base}#%C3%A9"),
        ),
    ] {
        let reply = load_within(&guest, &requested, fast)
            .unwrap_or_else(|e| panic!("fragment {requested}: {e}"));
        assert_eq!(reply["url"], json!(normalized), "{reply}");
        expected.push(pair("finished", &normalized));
    }
    let clicked = format!("{base}#clicked");
    click(&guest, "frag");
    expected.push(pair("finished", &clicked));
    let route = server.url("/route");
    eval_view(&guest, 1, "history.pushState(null, '', '/route'); 'ok'");
    expected.push(pair("routeChanged", &route));
    let hash = format!("{route}#h");
    eval_view(&guest, 1, "history.pushState(null, '', '#h'); 'ok'");
    expected.push(pair("finished", &hash));
    wait_until("last fragment", fast, || {
        nav_pairs(&guest, from).contains(&pair("finished", &hash))
    });
    assert_eq!(nav_pairs(&guest, from), expected);
    teardown(root, guest, g);
}

/// F7: `stopLoading()` finishes the load once, before or after its commit.
#[test]
fn stop_loading_finishes_once_before_and_after_commit() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "stop_loading_finishes_once_before_and_after_commit",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("stopnav");
    let server = link_server();
    let fast = Duration::from_secs(5);
    let base = server.url("/page");
    load_within(&guest, &base, fast).expect("base load");
    wait_finished(&guest, 1, &base, "Links", fast);
    let stop_after = |url: &str, held: &str| {
        std::thread::scope(|scope| {
            let load = scope.spawn(|| load_within(&guest, url, Duration::from_secs(10)));
            server.wait_seen(held, 1, fast);
            guest.call("view.stop", json!({"view": 1})).expect("stop");
            load.join().expect("load thread")
        })
    };

    let slow = server.url("/hold/slow");
    let from = guest.events().len();
    let error = stop_after(&slow, "/hold/slow").expect_err("stopped before commit");
    assert_eq!(error["code"], json!("NAVIGATION_ABORTED"), "{error}");
    let frag = format!("{base}#kept");
    load_within(&guest, &frag, fast).expect("fragment after stop");
    // The finish event follows the reply on the wire.
    wait_finished(&guest, 1, &frag, "Links", fast);
    assert_eq!(
        nav_pairs(&guest, from),
        [pair("failed ERR_ABORTED", &slow), pair("finished", &frag)]
    );

    let stalled = server.url("/partial/stalled");
    let from = guest.events().len();
    let reply = stop_after(&stalled, "/hold/img").expect("stopped after commit");
    assert_eq!(reply["url"], json!(stalled), "{reply}");
    assert_eq!(reply["title"], json!("Stalled"), "{reply}");
    let clicked = format!("{stalled}#clicked");
    click(&guest, "frag");
    wait_until("fragment after stop", fast, || {
        nav_pairs(&guest, from).contains(&pair("finished", &clicked))
    });
    assert_eq!(
        nav_pairs(&guest, from),
        [
            pair("committed", &stalled),
            pair("finished", &stalled),
            pair("finished", &clicked),
        ]
    );
    teardown(root, guest, g);
}

/// `view.loadUrl(url); return true;`: cancelling the overridden link must not
/// stop the load the app started in its place.
#[test]
fn overridden_link_keeps_the_apps_own_load() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "overridden_link_keeps_the_apps_own_load",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("ownload");
    let server = link_server();
    let fast = Duration::from_secs(5);
    let base = server.url("/page");
    let denied = server.url("/hold/denied");
    let slow = server.url("/hold/slow");
    load_within(&guest, &base, fast).expect("base load");
    let (asked_tx, asked_rx) = std::sync::mpsc::channel();
    let (answer_tx, answer_rx) = std::sync::mpsc::channel::<()>();
    guest.set_override_responder(move |_| {
        let _ = asked_tx.send(());
        let _ = answer_rx.recv_timeout(Duration::from_secs(10));
        false
    });
    let from = guest.events().len();
    // Deferred: the responder blocks the guest's reader thread, so the script's
    // own reply must be back before the link is followed.
    eval_view(
        &guest,
        1,
        "setTimeout(() => document.getElementById('denied').click(), 50); 'ok'",
    );
    asked_rx.recv_timeout(fast).expect("shouldOverride asked");
    let reply = std::thread::scope(|scope| {
        let load = scope.spawn(|| load_within(&guest, &slow, Duration::from_secs(10)));
        server.wait_seen("/hold/slow", 1, fast);
        answer_tx.send(()).expect("answer");
        server.release("/hold/slow");
        load.join().expect("load thread")
    })
    .expect("the app's own load must survive");
    assert_eq!(reply["url"], json!(slow), "{reply}");
    assert_eq!(eval_view(&guest, 1, "document.title"), "Slow");
    assert!(
        !nav_pairs(&guest, from).contains(&pair("finished", &denied)),
        "overridden link must not finish: {:?}",
        nav_pairs(&guest, from)
    );
    teardown(root, guest, g);
}

/// Destroying a view while the engine still owes it replies must not hold the
/// engine-wide frame gate: every other view on the Host pulls through it.
#[test]
fn destroying_a_busy_view_frees_the_frame_gate() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "destroying_a_busy_view_frees_the_frame_gate",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("busygate");
    let server = NavServer::start(|path, _| match path {
        "/busy" => html(page(
            "Busy",
            "<script>const end = Date.now() + 8000; while (Date.now() < end) {}</script>",
        )),
        _ => html(page("Ok", "<p>ok</p>")),
    });
    let fast = Duration::from_secs(5);
    load_within(&guest, &server.url("/ok"), fast).expect("load view 1");
    guest.render(1);
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 900, "height": 420, "density": 2.625}),
        )
        .expect("view 2");
    std::thread::scope(|scope| {
        let url = server.url("/busy");
        let load = scope.spawn({
            let guest = &guest;
            move || guest.call("view.loadUrl", json!({"view": 2, "url": url}))
        });
        wait_until("busy commit", fast, || {
            !events_for(&guest, 2, "navigation.committed").is_empty()
        });
        // The new document's viewport and frame both wait for the busy page.
        let frame = scope.spawn(|| guest.call("render", json!({"view": 2, "format": "png"})));
        std::thread::sleep(Duration::from_millis(300));
        guest
            .call("view.destroy", json!({"view": 2}))
            .expect("destroy");
        let started = Instant::now();
        guest.render(1);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "view 1 waited {:?} behind a destroyed view",
            started.elapsed()
        );
        load.join().expect("load thread").expect_err("destroyed load");
        frame.join().expect("frame thread").expect_err("destroyed frame");
    });
    teardown(root, guest, g);
}

#[test]
fn visibility_toggles_keep_order_and_last_state_reaches_engine() {
    use std::process::Command;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source = root.join(
        "fixtures/apps/webview-provider/src/com/android/webview/chromium/VisibilityDispatcher.java",
    );
    let dir = scratch("visibility-dispatcher");
    let classes = dir.join("classes");
    std::fs::create_dir_all(&classes).expect("classes dir");
    let driver = dir.join("VisibilityDispatcherDriver.java");
    std::fs::write(
        &driver,
        r#"package com.android.webview.chromium;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

public final class VisibilityDispatcherDriver {
    static void check(boolean ok, String what) {
        if (!ok) throw new AssertionError(what);
    }

    public static void main(String[] args) throws Exception {
        final List<String> seen = Collections.synchronizedList(new ArrayList<String>());
        final CountDownLatch done = new CountDownLatch(101);
        VisibilityDispatcher dispatcher = new VisibilityDispatcher((visible, windowVisible) -> {
            try {
                Thread.sleep(1);
            } catch (InterruptedException ignored) {
            }
            seen.add(visible + "," + windowVisible);
            done.countDown();
        });
        dispatcher.update(true, true);
        for (int i = 0; i < 100; i++) {
            dispatcher.update((i % 2) != 0, true);
        }
        dispatcher.update(false, true);
        check(done.await(5, TimeUnit.SECONDS), "missing toggles: " + seen.size());
        Thread.sleep(50);
        check(seen.size() == 101, "send count: " + seen.size());
        for (int i = 0; i < 100; i++) {
            String expected = ((i % 2) != 0) + ",true";
            check(expected.equals(seen.get(i)),
                    "order broke at " + i + ": " + seen.get(i) + " expected " + expected);
        }
        check("false,true".equals(seen.get(100)), "last engine state: " + seen.get(100));
        dispatcher.update(false, true);
        Thread.sleep(50);
        check(seen.size() == 101, "unchanged state was resent");

        dispatcher.reset();
        dispatcher.update(true, true);
        dispatcher.update(false, true);
        Thread.sleep(50);
        check(seen.size() == 102 && "false,true".equals(seen.get(101)),
                "reset state not cleared: " + seen.size());

        dispatcher.close();
        dispatcher.update(true, true);
        dispatcher.update(false, true);
        Thread.sleep(50);
        check(seen.size() == 102, "closed dispatcher sent: " + seen.size());
        System.out.println("ok");
    }
}
"#,
    )
    .expect("write driver");
    let javac = std::env::var("JAVAC").unwrap_or_else(|_| "javac".into());
    let compile = Command::new(javac)
        .args(["-encoding", "UTF-8", "-d"])
        .arg(&classes)
        .arg(&source)
        .arg(&driver)
        .output()
        .expect("run javac");
    assert!(
        compile.status.success(),
        "javac failed:\n{}{}",
        String::from_utf8_lossy(&compile.stdout),
        String::from_utf8_lossy(&compile.stderr)
    );
    let java = std::env::var("JAVA").unwrap_or_else(|_| "java".into());
    let run = Command::new(java)
        .arg("-cp")
        .arg(&classes)
        .arg("com.android.webview.chromium.VisibilityDispatcherDriver")
        .output()
        .expect("run java");
    assert!(
        run.status.success(),
        "VisibilityDispatcherDriver failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "ok\n");
    let _ = std::fs::remove_dir_all(&dir);
}
