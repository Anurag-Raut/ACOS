//! `CookieManager.setAcceptCookie(false)` against the pinned engine: what a real
//! HTTP server receives is the proof, never the broker's own answer.

mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_webview::{serve_shared, Broker, BrokerConfig, EngineCache, ServerHandle, SharedConfig};
use common::WireGuest;
use serde_json::{json, Value};

const PREREQ: &str = "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)";

fn engine_test_enabled(name: &str) -> bool {
    let enabled = std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1");
    raydo_test_support::require_prereq(enabled, name, PREREQ).is_some()
}

struct Hit {
    path: String,
    cookie: Option<String>,
    body: String,
}

/// Records the `Cookie` header of every request and answers each one with a
/// `Set-Cookie`. `localhost` and `127.0.0.1` reach the same server as two sites.
struct CookieServer {
    addr: SocketAddr,
    hits: Arc<Mutex<Vec<Hit>>>,
    stop: Arc<AtomicBool>,
}

fn page_for(path: &str) -> (&'static str, &'static str, &'static str) {
    const HTML: &str = "text/html";
    const JS: &str = "text/javascript";
    match path {
        "/redirect" => (HTML, "Location: /landing\r\n", ""),
        "/frame" => (HTML, "", "<script>fetch('/frame-fetch').then(() => parent.postMessage('frame:' + document.cookie, '*'))</script>"),
        "/worker.js" => (JS, "", "importScripts('/worker-import.js'); fetch('/worker-fetch-1').then(() => fetch('/worker-fetch-2')).then(() => postMessage('done'))"),
        "/worker-ws.js" => (JS, "", "const w = new WebSocket('ws://' + location.host + '/worker-ws'); w.onopen = w.onerror = () => postMessage('settled')"),
        "/worker-ws-pair.js" => (JS, "", "const w = new WebSocket('ws://' + location.host + '/worker-ws-cookie'); w.onopen = w.onerror = () => { const w2 = new WebSocket('ws://' + location.host + '/worker-ws2'); w2.onopen = w2.onerror = () => postMessage('settled'); };"),
        "/worker-late-ws.js" => (JS, "", "onmessage = () => { const w = new WebSocket('ws://' + location.host + '/worker-ws'); w.onopen = w.onerror = () => postMessage('settled') }; postMessage('up')"),
        "/worker-nested.js" => (JS, "", "try { new Worker('/nested.js'); postMessage('started') } catch (e) { postMessage(e.name) }"),
        "/worker-import.js" | "/nested.js" | "/shared.js" | "/sw.js" => (JS, "", ""),
        "/rules-header" => (HTML, "Speculation-Rules: \"/rules.json\"\r\n", "<h1>rules</h1>"),
        "/rules.json" => ("application/speculationrules+json", "", r#"{"prefetch":[{"source":"list","urls":["/spec-header"],"eagerness":"immediate"}]}"#),
        "/rules-inline" => (HTML, "", r#"<h1>rules</h1><script type="speculationrules">{"prefetch":[{"source":"list","urls":["/spec-inline"],"eagerness":"immediate"}]}</script>"#),
        path if path.ends_with(".png") => ("image/png", "", "x"),
        _ => (HTML, "", "<h1>page</h1>"),
    }
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut msg = data.to_vec();
    let bit_len = (msg.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = t;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn serve_one(mut stream: TcpStream, hits: &Mutex<Vec<Hit>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let (head, body) = loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            return;
        }
        raw.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&raw).to_string();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = header(head, "content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        if body.len() >= length {
            break (head.to_string(), body.to_string());
        }
    };
    let target = head.split_whitespace().nth(1).unwrap_or("/").to_string();
    let path = target.split('?').next().unwrap_or("/").to_string();
    hits.lock().expect("hits").push(Hit {
        path: path.clone(),
        cookie: header(&head, "cookie"),
        body,
    });
    if path == "/worker-ws-cookie" {
        let key = header(&head, "sec-websocket-key").unwrap_or_default();
        let mut accept_input = key.into_bytes();
        accept_input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        let accept = raydo_webview::view::base64_encode(&sha1(&accept_input));
        let _ = stream.write_all(
            format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\nSet-Cookie: srvworkerws=1; Path=/\r\n\r\n"
            )
            .as_bytes(),
        );
        std::thread::sleep(Duration::from_millis(300));
        return;
    }
    let (mime, extra, content) = page_for(&path);
    let status = match path.as_str() {
        "/redirect" => "302 Found",
        "/ws" | "/worker-ws" | "/worker-ws2" => "400 Bad Request",
        _ => "200 OK",
    };
    let name = path.replace(|c: char| !c.is_ascii_alphanumeric(), "");
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nCache-Control: no-store\r\n\
             Set-Cookie: srv{name}=1; Path=/\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{content}",
            content.len()
        )
        .as_bytes(),
    );
}

fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim().to_string())
    })
}

impl CookieServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind http");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (thread_hits, thread_stop) = (Arc::clone(&hits), Arc::clone(&stop));
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if thread_stop.load(Ordering::SeqCst) {
                    return;
                }
                let hits = Arc::clone(&thread_hits);
                std::thread::spawn(move || serve_one(stream, &hits));
            }
        });
        Self { addr, hits, stop }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn take(&self) -> Vec<Hit> {
        std::mem::take(&mut *self.hits.lock().expect("hits"))
    }

    fn wait_for(&self, path: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.hits.lock().expect("hits").iter().any(|h| h.path == path) {
            assert!(Instant::now() < deadline, "the server never saw {path}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for CookieServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

/// Every expected path arrived, and nothing carried a cookie. The engine writes
/// the override as an empty `Cookie:` header, which names no cookie.
fn assert_no_cookies(hits: &[Hit], expected: &[&str]) {
    for path in expected {
        assert!(
            hits.iter().any(|h| h.path == *path),
            "the server never saw {path}: {:?}",
            hits.iter().map(|h| &h.path).collect::<Vec<_>>()
        );
    }
    for hit in hits {
        assert!(
            hit.cookie.as_deref().unwrap_or("").is_empty(),
            "{} carried a cookie: {:?}",
            hit.path,
            hit.cookie
        );
    }
}

struct Host {
    root: PathBuf,
    broker: Arc<Broker>,
    handle: Option<ServerHandle>,
    socket: PathBuf,
}

impl Host {
    fn start(tag: &str) -> Self {
        let base = std::env::var_os("RAYDO_VIEW_TEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("raydo-ck-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("scratch");
        let mut cfg = BrokerConfig::new(EngineCache::default_cache());
        cfg.run_root = root.join("run");
        cfg.idle_shutdown = Duration::from_secs(120);
        let broker = Broker::new(cfg);
        let socket = root.join("run").join("wv.sock");
        let handle = serve_shared(
            Arc::clone(&broker),
            &socket,
            SharedConfig { idle_exit: None },
        )
        .expect("serve_shared");
        Self {
            root,
            broker,
            handle: Some(handle),
            socket,
        }
    }

    fn session(&self, id: &str) -> WireGuest {
        let guest = WireGuest::connect_attached(&self.socket, id);
        guest.hello();
        create_view(&guest, 1);
        guest
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        drop(self.handle.take());
        self.broker.shutdown();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn create_view(guest: &WireGuest, view: i64) {
    guest
        .call(
            "view.create",
            json!({"view": view, "width": 900, "height": 420, "density": 2.625}),
        )
        .expect("view.create");
}

fn load(guest: &WireGuest, view: i64, url: &str) {
    guest
        .call("view.loadUrl", json!({"view": view, "url": url}))
        .unwrap_or_else(|e| panic!("load {url}: {e}"));
}

fn eval(guest: &WireGuest, view: i64, script: &str) -> String {
    let reply = guest
        .call(
            "view.evaluateJavascript",
            json!({"view": view, "script": script}),
        )
        .unwrap_or_else(|e| panic!("evaluate {script}: {e}"));
    let value = reply["valueJson"].as_str().unwrap_or_default().to_string();
    serde_json::from_str::<String>(&value).unwrap_or(value)
}

fn accept_cookies(guest: &WireGuest, accept: bool) -> Result<Value, Value> {
    guest.call("cookie.setAccept", json!({"accept": accept}))
}

fn set_cookie(guest: &WireGuest, url: &str, value: &str) {
    guest
        .call("cookie.set", json!({"url": url, "value": value}))
        .expect("cookie.set");
}

fn get_cookie(guest: &WireGuest, url: &str) -> Value {
    guest
        .call("cookie.get", json!({"url": url}))
        .expect("cookie.get")["value"]
        .clone()
}

const OPEN_WS: &str = "new Promise(r => { const w = new WebSocket('ws://' + location.host + '/ws'); w.onopen = () => r('open'); w.onerror = () => r('error'); })";

fn worker_message(script: &str) -> String {
    format!("new Promise(r => {{ const w = new Worker('{script}'); w.onmessage = e => r(e.data); w.onerror = e => r('error ' + e.message); }})")
}

#[test]
fn cookies_off_strips_every_request_and_on_restores_them() {
    if !engine_test_enabled("cookies_off_strips_every_request_and_on_restores_them") {
        return;
    }
    let host = Host::start("strip");
    let guest = host.session("strip");
    let server = CookieServer::start();
    let page = server.url("/page");
    set_cookie(&guest, &page, "keep=1; Path=/; Max-Age=3600");
    load(&guest, 1, &page);
    let hits = server.take();
    assert_eq!(hits[0].cookie.as_deref(), Some("keep=1"), "positive control");
    set_cookie(&guest, &page, "srvpage=; Path=/; Max-Age=0");

    accept_cookies(&guest, false).expect("setAcceptCookie(false)");
    assert_eq!(
        eval(&guest, 1, "document.cookie = 'live=1'; document.cookie"),
        "",
        "the document that was already open"
    );
    set_cookie(&guest, &page, "app=2; Path=/");
    assert_eq!(
        get_cookie(&guest, &page),
        json!("keep=1; app=2"),
        "the app's own CookieManager calls still work"
    );

    load(&guest, 1, &server.url("/redirect"));
    assert_eq!(
        eval(&guest, 1, "document.cookie = 'js=1'; document.cookie + '|' + navigator.cookieEnabled"),
        "|false"
    );
    let frame = format!(
        "new Promise(r => {{ onmessage = e => r(e.data); const f = document.createElement('iframe'); f.src = 'http://localhost:{}/frame'; document.body.append(f); }})",
        server.addr.port()
    );
    assert_eq!(eval(&guest, 1, &frame), "frame:");
    assert_eq!(
        eval(
            &guest,
            1,
            "(async () => { \
               await fetch('/fetch', {credentials: 'include'}); \
               await fetch('/post', {method: 'POST', body: 'payload', credentials: 'include'}); \
               await new Promise(r => { const x = new XMLHttpRequest(); x.open('GET', '/xhr'); x.onloadend = r; x.send(); }); \
               await new Promise(r => { const i = new Image(); i.onload = i.onerror = r; i.src = '/image.png'; }); \
               await new Promise(r => { const e = new EventSource('/events'); e.onerror = () => { e.close(); r(); }; }); \
               navigator.sendBeacon('/beacon', 'b'); \
               return document.cookie; })()"
        ),
        ""
    );
    assert_eq!(eval(&guest, 1, &worker_message("/worker.js")), "done");
    server.wait_for("/beacon");
    load(&guest, 1, &server.url("/landing"));
    let hits = server.take();
    assert_no_cookies(
        &hits,
        &[
            "/redirect", "/landing", "/frame", "/frame-fetch", "/fetch", "/post", "/xhr",
            "/image.png", "/events", "/beacon", "/worker.js", "/worker-import.js",
            "/worker-fetch-1", "/worker-fetch-2",
        ],
    );
    let post = hits.iter().find(|h| h.path == "/post").expect("post");
    assert_eq!(post.body, "payload", "the header override keeps the request body");
    assert_eq!(get_cookie(&guest, &page), json!("keep=1; app=2"));
    let removed = guest
        .call("cookie.removeSession", json!({}))
        .expect("removeSession");
    assert_eq!(removed["removed"], json!(1), "only app=2 is a session cookie");

    accept_cookies(&guest, true).expect("setAcceptCookie(true)");
    assert_eq!(
        eval(&guest, 1, "document.cookie + '|' + navigator.cookieEnabled"),
        "keep=1|true",
        "the open document, without a reload"
    );
    load(&guest, 1, &page);
    assert_eq!(server.take()[0].cookie.as_deref(), Some("keep=1"));
    assert_eq!(
        eval(&guest, 1, "document.cookie = 'js=2'; document.cookie"),
        "keep=1; srvpage=1; js=2"
    );
}

#[test]
fn cookies_off_refuses_what_the_engine_cannot_strip() {
    if !engine_test_enabled("cookies_off_refuses_what_the_engine_cannot_strip") {
        return;
    }
    let host = Host::start("refuse");
    let guest = host.session("refuse");
    let server = CookieServer::start();
    let page = server.url("/page");
    set_cookie(&guest, &page, "keep=1; Path=/");
    load(&guest, 1, &page);
    let early = "new Promise(r => { window.early = new Worker('/worker-late-ws.js'); early.onmessage = () => r('up'); })";
    assert_eq!(eval(&guest, 1, early), "up");
    server.take();
    accept_cookies(&guest, false).expect("setAcceptCookie(false)");
    let late = "new Promise(r => { early.onmessage = e => r(e.data); early.postMessage(1); })";
    assert_eq!(eval(&guest, 1, late), "settled", "a worker that was already running");
    assert_no_cookies(&server.take(), &[]);
    load(&guest, 1, &page);
    server.take();

    assert_eq!(eval(&guest, 1, OPEN_WS), "error", "the test server answers 400");
    assert_eq!(eval(&guest, 1, &worker_message("/worker-ws.js")), "settled");
    assert_eq!(
        eval(&guest, 1, &worker_message("/worker-nested.js")),
        "NotSupportedError"
    );
    let shared = "(() => { try { new SharedWorker('/shared.js'); return 'started'; } catch (e) { return e.message; } })()";
    assert!(eval(&guest, 1, shared).starts_with("Raydo UNSUPPORTED: a shared worker"));
    let service = "navigator.serviceWorker.register('/sw.js').then(() => 'registered', e => e.message)";
    assert_eq!(eval(&guest, 1, service), "registered");
    let store = "(async () => JSON.stringify([await cookieStore.getAll(), await cookieStore.get('keep'), await cookieStore.set('a', 'b').catch(e => e.name)]))()";
    assert_eq!(eval(&guest, 1, store), r#"[[],null,"UnknownError"]"#);
    for path in ["/rules-inline", "/rules-header"] {
        load(&guest, 1, &server.url(path));
        std::thread::sleep(Duration::from_millis(500));
    }
    let hits = server.take();
    assert_no_cookies(&hits, &["/ws", "/worker-ws", "/worker-ws.js", "/worker-nested.js", "/sw.js", "/rules-inline", "/rules-header"]);
    for path in [
        "/nested.js", "/shared.js", "/rules.json", "/spec-inline", "/spec-header",
    ] {
        assert!(!hits.iter().any(|h| h.path == path), "{path} must not be requested");
    }
    assert!(
        hits.iter().any(|h| h.path == "/sw.js" && h.cookie.is_none()),
        "the service worker script is fetched without cookies"
    );

    eval(&guest, 1, "self.__acosCookiesOn(); 1");
    assert_eq!(eval(&guest, 1, OPEN_WS), "error", "the test server answers 400 after the page override is undone");
    assert_no_cookies(&server.take(), &["/ws"]);
    let shared = "new Promise(r => { const w = new SharedWorker('/shared.js'); w.onerror = () => r('error'); setTimeout(() => r('running'), 1500); })";
    assert_eq!(eval(&guest, 1, shared), "error");
    assert_no_cookies(&server.take(), &[]);

    accept_cookies(&guest, true).expect("setAcceptCookie(true)");
    load(&guest, 1, &page);
    assert_eq!(eval(&guest, 1, OPEN_WS), "error", "the test server answers 400");
    assert_eq!(eval(&guest, 1, &worker_message("/worker-nested.js")), "started");
    let hits = server.take();
    let ws = hits.iter().find(|h| h.path == "/ws").expect("handshake after restore");
    assert!(ws.cookie.as_deref().unwrap_or("").contains("keep=1"), "{:?}", ws.cookie);
}

#[test]
fn cookies_off_covers_new_views_and_popups_but_not_another_session() {
    if !engine_test_enabled("cookies_off_covers_new_views_and_popups_but_not_another_session") {
        return;
    }
    let host = Host::start("scope");
    let a = host.session("scope-a");
    let b = host.session("scope-b");
    let (server_a, server_b) = (CookieServer::start(), CookieServer::start());
    set_cookie(&a, &server_a.url("/"), "who=a; Path=/");
    set_cookie(&b, &server_b.url("/"), "who=b; Path=/");
    accept_cookies(&a, false).expect("a off");

    create_view(&a, 2);
    load(&a, 2, &server_a.url("/one"));
    load(&a, 2, &server_a.url("/two"));
    a.call(
        "view.settings",
        json!({"view": 1, "settings": {"supportMultipleWindows": true,
               "javaScriptCanOpenWindowsAutomatically": true}}),
    )
    .expect("windows on");
    load(&a, 1, &server_a.url("/opener"));
    eval(&a, 1, "window.open('/popup'); 1");
    let event = a
        .wait_event("newWindow", Duration::from_secs(5))
        .expect("newWindow");
    a.call(
        "view.create",
        json!({"view": 3, "width": 900, "height": 420, "density": 2.625,
               "targetId": event["targetId"]}),
    )
    .expect("adopt popup");
    server_a.wait_for("/popup");
    let deadline = Instant::now() + Duration::from_secs(5);
    while eval(&a, 3, "document.body ? document.body.textContent : ''") != "page" {
        assert!(Instant::now() < deadline, "the popup never loaded");
        std::thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(eval(&a, 3, "document.cookie = 'p=1'; document.cookie"), "");
    assert_eq!(eval(&a, 3, OPEN_WS), "error", "the test server answers 400");
    let blank = "(() => { const w = window.open('about:blank'); w.document.cookie = 'blank=1'; return w.document.cookie; })()";
    assert_eq!(eval(&a, 1, blank), "", "the opener writes into a blank popup");
    let hits = server_a.take();
    assert_no_cookies(&hits, &["/one", "/two", "/opener", "/popup", "/ws"]);

    load(&b, 1, &server_b.url("/one"));
    load(&b, 1, &server_b.url("/two"));
    assert_eq!(eval(&b, 1, "document.cookie"), "who=b; srvone=1; srvtwo=1");
    let cookies: Vec<_> = server_b.take().into_iter().map(|h| h.cookie).collect();
    assert_eq!(
        cookies,
        [Some("who=b".to_string()), Some("who=b; srvone=1".to_string())]
    );
    assert_eq!(get_cookie(&a, &server_a.url("/")), json!("who=a"));
    accept_cookies(&a, true).expect("a on");
    load(&a, 3, &server_a.url("/again"));
    assert_eq!(server_a.take()[0].cookie.as_deref(), Some("who=a"));
}

#[test]
fn cookies_off_is_refused_after_a_service_worker_and_survives_a_restart() {
    if !engine_test_enabled("cookies_off_is_refused_after_a_service_worker_and_survives_a_restart") {
        return;
    }
    let host = Host::start("worker");
    let server = CookieServer::start();
    let page = server.url("/page");
    let a = host.session("worker-a");
    set_cookie(&a, &page, "keep=1; Path=/");
    load(&a, 1, &page);
    let ready = "navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready).then(() => 'ready')";
    assert_eq!(eval(&a, 1, ready), "ready");
    let err = accept_cookies(&a, false).expect_err("a running service worker keeps its cookies");
    assert_eq!(err["code"], json!("UNSUPPORTED"), "{err}");
    server.take();
    load(&a, 1, &page);
    let hits = server.take();
    let cookie = hits.iter().find(|h| h.path == "/page").and_then(|h| h.cookie.clone());
    assert!(cookie.unwrap_or_default().contains("keep=1"), "a refusal changes nothing");

    let b = host.session("worker-b");
    let bad = b
        .call("cookie.setAccept", json!({"accept": "no"}))
        .expect_err("accept must be a boolean");
    assert_eq!(bad["code"], json!("BAD_REQUEST"), "{bad}");
    accept_cookies(&b, false).expect("b off");
    host.broker.restart_now().expect("restart engine");
    let _ = b
        .wait_event("engine.restarted", Duration::from_secs(5))
        .expect("engine.restarted event after restart_now");
    b.hello();
    create_view(&b, 1);
    load(&b, 1, &page);
    load(&b, 1, &page);
    assert_no_cookies(&server.take(), &["/page"]);
    accept_cookies(&b, true).expect("b on");
}


#[test]
fn cookies_off_warns_when_a_worker_websocket_handshake_carries_a_cookie() {
    if !engine_test_enabled("cookies_off_warns_when_a_worker_websocket_handshake_carries_a_cookie") {
        return;
    }
    let host = Host::start("leak");
    let guest = host.session("leak");
    let server = CookieServer::start();
    accept_cookies(&guest, false).expect("setAcceptCookie(false)");
    load(&guest, 1, &server.url("/page"));
    server.take();
    assert_eq!(eval(&guest, 1, &worker_message("/worker-ws-pair.js")), "settled");
    let event = guest
        .wait_event("view.cookieLeaked", Duration::from_secs(5))
        .expect("view.cookieLeaked");
    assert_eq!(event["view"], json!(1), "{event}");
    let url = event["url"].as_str().expect("url");
    assert!(url.contains(&server.addr.port().to_string()), "{event}");
    let hits = server.take();
    let ws = hits.iter().find(|h| h.path == "/worker-ws2").expect("second worker handshake");
    assert!(
        ws.cookie.as_deref().unwrap_or("").contains("srvworkerws=1"),
        "the leak proof must be the server's own Cookie header: {:?}",
        ws.cookie
    );
    let first = hits.iter().find(|h| h.path == "/worker-ws-cookie").expect("first handshake");
    assert!(
        first.cookie.as_deref().unwrap_or("").is_empty(),
        "the first handshake must not carry a cookie: {:?}",
        first.cookie
    );
}
