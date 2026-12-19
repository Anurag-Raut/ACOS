mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use acos_webview::gate::{BrokerSource, Gate, GateConfig};
use acos_webview::{serve_shared, Broker, BrokerConfig, EngineCache, SharedConfig};
use common::WireGuest;
use serde_json::{json, Value};

fn engine_test_enabled() -> bool {
    std::env::var("ACOS_WEBVIEW_TEST").as_deref() == Ok("1")
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("ACOS_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("acos-wvfixb-{}", std::process::id())));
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
        engine_cache: std::env::var_os("ACOS_WEBVIEW_CACHE").map(PathBuf::from),
        idle_shutdown: Some(Duration::from_secs(10)),
        log: Some(dir.join("broker.log")),
        spawn_wait: acos_webview::gate::SPAWN_WAIT,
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
    _handle: acos_webview::ServerHandle,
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "cookie_controls_are_isolated_per_session",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
            "bodyB64": acos_webview::server::asset_body_b64(body.as_bytes()),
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "file_iframe_img_load_and_script_reads_are_denied",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "file_fetch_shim_uses_native_xhr_and_keeps_request_body",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "file_popup_cannot_read_host_file_when_adopted_or_closed",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "close_window_refuses_another_sessions_popup_target",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "cookie_ops_after_engine_restart_return_no_view",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "popup_toggle_restores_window_open_and_visibility_reply_is_honest",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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

#[test]
fn about_blank_popup_adopts_without_the_fixed_wait() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "about_blank_popup_adopts_without_the_fixed_wait",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "hello_rejects_mismatched_session_and_does_not_rebind",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let root = scratch("session-bind");
    let broker_socket = root.join("run").join("broker.sock");
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_acos-webview"));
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "create_initial_url_routes_through_file_policy",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "adopted_popup_has_javascript_interfaces_before_first_inline_script",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "adopting_closed_popup_target_returns_no_view",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "loopback_http_page_is_not_mixed_content_blocked",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
fn adopted_popup_applies_child_settings_before_first_navigation() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "adopted_popup_applies_child_settings_before_first_navigation",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "javascript_bridge_replies_return_to_calling_frame",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
window.testBridge.ping('main').then(function(v){window.__main=v;},function(e){window.__main='err:'+e;});
</script>
<iframe srcdoc="<script>window.testBridge.ping('iframe').then(function(v){parent.postMessage({frame:v},'*');},function(e){parent.postMessage({frame:'err:'+e},'*');});</script>"></iframe>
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "closing_popup_during_document_wait_returns_no_view",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "explicit_load_after_create_wins_over_initial_url",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    let first_at = urls.iter().position(|url| url == first);
    let second_at = urls.iter().position(|url| url == second);
    assert!(
        first_at.is_some() && second_at.is_some() && first_at < second_at,
        "initial navigation must precede the explicit load: {urls:?}"
    );
    teardown(root, guest, g);
}

#[test]
fn initial_load_failure_reports_structured_error() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "initial_load_failure_reports_structured_error",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "closing_popup_during_adoption_with_no_cache_never_returns_internal",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let base = std::env::var_os("ACOS_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("acos-wvfixb-{}", std::process::id()))
        });
    let gate_file = base.join(format!(
        "b{}-popup-late-close-release-gate.txt",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).expect("create scratch base");
    std::fs::write(&gate_file, "").expect("init release gate");
    std::env::set_var("ACOS_WEBVIEW_TEST_RELEASE_GATE", &gate_file);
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
    std::env::remove_var("ACOS_WEBVIEW_TEST_RELEASE_GATE");
    let _ = std::fs::remove_file(&gate_file);
    assert!(saw_cancelled, "popup close during adoption must return NO_VIEW");
    teardown(root, guest, g);
}

#[test]
fn adoption_setup_validation_errors_keep_their_codes() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "adoption_setup_validation_errors_keep_their_codes",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
                "settings": {"cacheMode": 5}
            }),
        )
        .expect_err("rejected setting must fail");
    assert_eq!(err["code"], json!("UNSUPPORTED"), "{err}");
    teardown(root, guest, g);
}

#[test]
fn explicit_load_starts_promptly_behind_stalled_initial_page() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "explicit_load_starts_promptly_behind_stalled_initial_page",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test",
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
