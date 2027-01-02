mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use raydo_webview::gate::{BrokerSource, Gate, GateConfig};
use raydo_webview::{
    serve_shared, Broker, BrokerConfig, EngineCache, SharedConfig,
};
use common::WireGuest;
use serde_json::{json, Value};

fn engine_test_enabled() -> bool {
    std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1")
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("RAYDO_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("raydo-wvset-{}", std::process::id())));
    let dir = base.join(format!("s{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn gate(dir: &Path, broker_socket: &Path, bin: &Path) -> Gate {
    Gate::start(GateConfig {
        session_dir: dir.join("s"),
        session_id: "wv-settings".to_string(),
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

fn eval(guest: &WireGuest, script: &str) -> String {
    eval_view(guest, 1, script)
}

fn load_data(guest: &WireGuest, html: &str) {
    guest
        .call(
            "view.loadData",
            json!({"view": 1, "mime": "text/html", "encoding": "utf8", "data": html}),
        )
        .unwrap_or_else(|error| panic!("view.loadData: {error}"));
}

fn set_settings(guest: &WireGuest, settings: Value) -> Value {
    guest
        .call("view.settings", json!({"view": 1, "settings": settings}))
        .expect("view.settings")
}

fn keys(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

struct HttpServer {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl HttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind http");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("addr");
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_hits = Arc::clone(&hits);
        let thread_stop = Arc::clone(&stop);
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        thread_hits.fetch_add(1, Ordering::SeqCst);
                        let request = String::from_utf8_lossy(&buf[..n]).to_string();
                        let path = request
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/");
                        let body = if path.starts_with("/img.png") {
                            "img"
                        } else if path.starts_with("/storage-frame") {
                            "<!doctype html><html><head><meta charset='utf-8'></head><body>frame</body></html>"
                        } else if path.starts_with("/storage") {
                            "<!doctype html><html><head><meta charset='utf-8'></head><body><iframe id=f src='/storage-frame'></iframe></body></html>"
                        } else {
                            "<!doctype html><html><head><meta charset='utf-8'></head><body><h1 id=h>cached page</h1></body></html>"
                        };
                        let mime = if body == "img" { "image/png" } else { "text/html" };
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nCache-Control: max-age=3600\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes());
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self { addr, hits, stop }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
    }
}

fn wait_hits(server: &HttpServer, at_least: usize, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while server.hits() < at_least && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        server.hits() >= at_least,
        "expected at least {at_least} requests, got {}",
        server.hits()
    );
}

#[test]
fn block_network_loads_images_and_cache_mode_are_applied() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "block_network_loads_images_and_cache_mode_are_applied",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("network");
    let server = HttpServer::start();

    let reply = set_settings(
        &guest,
        json!({
            "loadsImagesAutomatically": false,
            "blockNetworkImage": true,
            "blockNetworkLoads": true,
            "cacheMode": 2
        }),
    );
    assert_eq!(keys(&reply["applied"]).len(), 4, "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");

    let _ = guest.call("view.loadUrl", json!({"view": 1, "url": server.url("/page")}));
    assert_eq!(server.hits(), 0, "no request may reach the network while blocked");

    let reply = set_settings(
        &guest,
        json!({
            "loadsImagesAutomatically": true,
            "blockNetworkImage": false,
            "blockNetworkLoads": false
        }),
    );
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/page")}))
        .expect("unblocked http navigation");
    wait_hits(&server, 1, Duration::from_secs(2));
    let after_page = server.hits();

    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/page")}))
        .expect("second uncached navigation");
    wait_hits(&server, after_page + 1, Duration::from_secs(2));

    set_settings(&guest, json!({"cacheMode": -1}));
    let before_cached = server.hits();
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/page")}))
        .expect("cached navigation 1");
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/page")}))
        .expect("cached navigation 2");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        server.hits(),
        before_cached,
        "LOAD_DEFAULT should reuse the max-age cache after NO_CACHE is cleared"
    );

    for mode in [1, 3] {
        let reply = set_settings(&guest, json!({"cacheMode": mode}));
        assert_eq!(reply["applied"], json!(["cacheMode"]), "{reply}");
        assert_eq!(reply["rejected"], json!([]), "{reply}");
    }
    for bad_mode in [json!(null), json!("2"), json!(1.5), json!(true)] {
        let error = guest
            .call(
                "view.settings",
                json!({"view": 1, "settings": {"cacheMode": bad_mode}}),
            )
            .expect_err("cacheMode must require an integer");
        assert_eq!(error["code"], "BAD_REQUEST", "{bad_mode}: {error}");
    }
    let bad = guest.call(
        "view.settings",
        json!({"view": 1, "settings": {"blockNetworkLoads": "yes"}}),
    );
    assert!(bad.is_err(), "wrong type must be BAD_REQUEST");

    teardown(root, guest, g);
}

#[test]
fn file_url_interception_covers_plain_and_localhost_urls() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "file_url_interception_covers_plain_and_localhost_urls",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("fileurl");
    guest.set_fail_intercepts(true);
    for url in ["file:///etc/hosts", "file://localhost/etc/hosts"] {
        let result = guest.call("view.loadUrl", json!({"view": 1, "url": url}));
        assert!(result.is_err(), "{url} must fail: {result:?}");
        assert_eq!(
            result.expect_err("load error")["code"],
            "NAVIGATION_FAILED",
            "{url}"
        );
    }
    let seen: Vec<String> = guest
        .seen()
        .iter()
        .filter(|(_, msg)| msg["op"] == "req.intercept")
        .filter_map(|(_, msg)| msg["url"].as_str().map(str::to_string))
        .collect();
    for url in ["file:///etc/hosts", "file://localhost/etc/hosts"] {
        assert!(
            seen.iter().any(|seen_url| seen_url == url),
            "expected req.intercept for {url}, saw {seen:?}"
        );
    }
    teardown(root, guest, g);
}

#[test]
fn dom_storage_disabled_is_per_view_and_reversible() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "dom_storage_disabled_is_per_view_and_reversible",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("domstorage");
    let server = HttpServer::start();
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/storage")}))
        .expect("load default storage page");
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        eval(&guest, "window.localStorage === null && window.sessionStorage === null"),
        "true",
        "WebSettings DOM storage defaults to false"
    );
    let reply = set_settings(&guest, json!({"domStorageEnabled": false}));
    assert_eq!(reply["applied"], json!(["domStorageEnabled"]), "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let bad = guest.call(
        "view.settings",
        json!({"view": 1, "settings": {"domStorageEnabled": "no"}}),
    );
    assert_eq!(bad.expect_err("bad type")["code"], "BAD_REQUEST");

    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/storage")}))
        .expect("load storage page");
    let report = eval(
        &guest,
        "JSON.stringify({ls: window.localStorage === null, ss: window.sessionStorage === null, del: (()=>{try{return delete window.localStorage}catch(e){return true}})(), after: window.localStorage === null, f: (()=>{const w=document.getElementById('f').contentWindow; let d=false; try{d=delete w.localStorage}catch(e){} return {ls:w.localStorage===null, ss:w.sessionStorage===null, del:d, after:w.localStorage===null};})()})",
    );
    let report: Value = serde_json::from_str(&report).expect("storage report");
    assert_eq!(report["ls"], json!(true), "{report}");
    assert_eq!(report["ss"], json!(true), "{report}");
    assert_eq!(report["del"], json!(false), "{report}");
    assert_eq!(report["after"], json!(true), "{report}");
    assert_eq!(report["f"]["ls"], json!(true), "{report}");
    assert_eq!(report["f"]["ss"], json!(true), "{report}");
    assert_eq!(report["f"]["del"], json!(false), "{report}");
    assert_eq!(report["f"]["after"], json!(true), "{report}");

    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("view 2 create");
    guest
        .call(
            "view.settings",
            json!({"view": 2, "settings": {"domStorageEnabled": true}}),
        )
        .expect("view 2 dom storage");
    guest
        .call("view.loadUrl", json!({"view": 2, "url": server.url("/storage")}))
        .expect("view 2 load");
    assert_eq!(
        eval_view(
            &guest,
            2,
            "(()=>{try{localStorage.setItem('k','v');return localStorage.getItem('k')}catch(e){return 'ERR:'+e.name}})()"
        ),
        "v"
    );
    assert_eq!(
        eval(&guest, "window.localStorage === null && window.sessionStorage === null"),
        "true"
    );

    set_settings(&guest, json!({"domStorageEnabled": true}));
    assert_eq!(
        eval(&guest, "window.localStorage === null"),
        "true",
        "re-enabling takes effect on the next navigation"
    );
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/storage2")}))
        .expect("load after re-enable");
    assert_eq!(
        eval(
            &guest,
            "(()=>{try{localStorage.setItem('k','v');return localStorage.getItem('k')}catch(e){return 'ERR:'+e.name}})()"
        ),
        "v"
    );
    teardown(root, guest, g);
}

#[test]
fn block_network_loads_is_isolated_per_session() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "block_network_loads_is_isolated_per_session",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let root = scratch("netiso");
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
    let a = WireGuest::connect_attached(&socket, "iso-a");
    let b = WireGuest::connect_attached(&socket, "iso-b");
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
    let server_a = HttpServer::start();
    let server_b = HttpServer::start();
    let reply = a
        .call(
            "view.settings",
            json!({"view": 1, "settings": {"blockNetworkLoads": true}}),
        )
        .expect("block a");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let _ = a.call(
        "view.loadUrl",
        json!({"view": 1, "url": server_a.url("/page")}),
    );
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(server_a.hits(), 0, "session a blocked");
    b.call(
        "view.loadUrl",
        json!({"view": 1, "url": server_b.url("/page")}),
    )
    .expect("session b loads");
    wait_hits(&server_b, 1, Duration::from_secs(2));
    assert_eq!(server_b.hits(), 1, "session b not blocked");
    a.call(
        "view.settings",
        json!({"view": 1, "settings": {"blockNetworkLoads": false}}),
    )
    .expect("unblock a");
    a.call(
        "view.loadUrl",
        json!({"view": 1, "url": server_a.url("/page")}),
    )
    .expect("session a loads after unblock");
    wait_hits(&server_a, 1, Duration::from_secs(2));
    a.close();
    b.close();
    drop(handle);
    drop(broker);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn block_network_image_and_loads_images_block_image_requests() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "block_network_image_and_loads_images_block_image_requests",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("images");
    let server = HttpServer::start();
    let img = server.url("/img.png");

    set_settings(&guest, json!({"blockNetworkImage": true}));
    load_data(
        &guest,
        &format!("<html><body><img src=\"{img}\"></body></html>"),
    );
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(server.hits(), 0, "blockNetworkImage=true must block the image");

    set_settings(&guest, json!({"blockNetworkImage": false, "loadsImagesAutomatically": false}));
    load_data(
        &guest,
        &format!("<html><body><img src=\"{img}?a\"></body></html>"),
    );
    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(server.hits(), 0, "loadsImagesAutomatically=false must block the image");

    set_settings(&guest, json!({"loadsImagesAutomatically": true}));
    load_data(
        &guest,
        &format!("<html><body><img src=\"{img}?b\"></body></html>"),
    );
    wait_hits(&server, 1, Duration::from_secs(3));

    teardown(root, guest, g);
}

#[test]
fn text_zoom_scales_fonts_across_navigation_and_resets() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "text_zoom_scales_fonts_across_navigation_and_resets",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("zoom");
    let html = "<!doctype html><html><head><meta charset='utf-8'></head><body><div id=a style='font-size:16px'>Hi</div></body></html>";

    let reply = set_settings(&guest, json!({"textZoom": 120}));
    assert_eq!(reply["applied"], json!(["textZoom"]), "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    load_data(&guest, html);
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(eval(&guest, &expr), "19.2px");

    load_data(&guest, html);
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(
        eval(&guest, &expr),
        "19.2px",
        "the zoom script must apply to documents loaded after it was set"
    );

    set_settings(&guest, json!({"textZoom": 100}));
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(eval(&guest, &expr), "16px");
    load_data(&guest, html);
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(eval(&guest, &expr), "16px");

    let reply = set_settings(&guest, json!({"textZoom": 0}));
    assert_eq!(reply["applied"], json!(["textZoom"]), "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(eval(&guest, &expr), "16px");

    teardown(root, guest, g);
}

#[test]
fn font_families_apply_once_and_font_sizes_apply_repeatedly() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "font_families_apply_once_and_font_sizes_apply_repeatedly",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("fonts");
    let reply = set_settings(
        &guest,
        json!({
            "standardFontFamily": "DejaVu Sans Mono",
            "fixedFontFamily": "DejaVu Sans Mono",
            "sansSerifFontFamily": "DejaVu Sans Mono",
            "serifFontFamily": "DejaVu Sans Mono",
            "cursiveFontFamily": "DejaVu Sans Mono",
            "fantasyFontFamily": "DejaVu Sans Mono",
            "defaultFontSize": 24,
            "defaultFixedFontSize": 13
        }),
    );
    assert_eq!(keys(&reply["applied"]).len(), 8, "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    let html = "<!doctype html><html><head><meta charset='utf-8'></head><body><div id=a>Hi</div><pre id=b>Hi</pre><span id=c>raydo width test</span><span id=d style=\"font-family:'DejaVu Sans Mono'\">raydo width test</span><script>window.m=function(f){var c=document.createElement('canvas').getContext('2d');c.font='16px '+f;return c.measureText('raydo width test').width;};</script></body></html>";
    load_data(&guest, html);
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(eval(&guest, &expr), "24px");
    assert_eq!(eval(&guest, "getComputedStyle(document.getElementById('b')).fontSize"), "13px");
    let widths = eval(
        &guest,
        "JSON.stringify(['serif','sans-serif','monospace','cursive','fantasy'].map(function(f){return m(f)}).concat([m('DejaVu Sans Mono'), m('DejaVu Serif')]))",
    );
    let widths: Vec<f64> = serde_json::from_str(&widths).expect("widths");
    for generic in &widths[..5] {
        assert!((generic - widths[5]).abs() < 0.5, "generic family did not map to the set family: {widths:?}");
    }
    assert!((widths[5] - widths[6]).abs() > 1.0, "mono and serif should measure differently: {widths:?}");
    let std_span: f64 = eval(&guest, "document.getElementById('c').getBoundingClientRect().width")
        .parse()
        .unwrap();
    let mono_span: f64 = eval(&guest, "m('DejaVu Sans Mono') * 24 / 16")
        .parse()
        .unwrap();
    assert!(
        (std_span - mono_span).abs() < 1.0,
        "standard family should match DejaVu Sans Mono: {std_span} vs {mono_span}"
    );

    let reply = set_settings(&guest, json!({"serifFontFamily": "DejaVu Serif"}));
    assert_eq!(reply["applied"], json!([]), "{reply}");
    assert_eq!(keys(&reply["rejected"]), vec!["serifFontFamily".to_string()], "{reply}");
    let reply = set_settings(&guest, json!({"serifFontFamily": "DejaVu Sans Mono"}));
    assert_eq!(reply["applied"], json!(["serifFontFamily"]), "{reply}");

    let reply = set_settings(&guest, json!({"defaultFontSize": 18, "defaultFixedFontSize": 11}));
    assert_eq!(keys(&reply["applied"]).len(), 2, "{reply}");
    let html2 = html.replace("raydo width test", "raydo width test 2");
    load_data(&guest, &html2);
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(eval(&guest, &expr), "18px");
    assert_eq!(eval(&guest, "getComputedStyle(document.getElementById('b')).fontSize"), "11px");

    teardown(root, guest, g);
}

#[test]
fn javascript_user_agent_override_and_unknown_settings() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "javascript_user_agent_override_and_unknown_settings",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("misc");
    let reply = set_settings(
        &guest,
        json!({"userAgent": "RaydoSettingsTest/1.0", "javascriptEnabled": true}),
    );
    assert_eq!(keys(&reply["applied"]).len(), 2, "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    load_data(&guest, "<html><body><script>document.title='ran'</script></body></html>");
    assert_eq!(eval(&guest, "navigator.userAgent"), "RaydoSettingsTest/1.0");
    assert_eq!(eval(&guest, "document.title"), "ran");

    set_settings(&guest, json!({"javascriptEnabled": false}));
    load_data(&guest, "<html><body><script>document.title='ran2'</script></body></html>");
    let title = eval(&guest, "document.title");
    assert_ne!(title, "ran2", "javascriptEnabled=false must stop page scripts");

    let reply = set_settings(&guest, json!({"mystery": true}));
    assert_eq!(reply["applied"], json!([]), "{reply}");
    assert_eq!(keys(&reply["rejected"]), vec!["mystery".to_string()], "{reply}");

    teardown(root, guest, g);
}

#[test]
fn zoom_pair_is_validated_by_final_state_regardless_of_key_order() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "zoom_pair_is_validated_by_final_state_regardless_of_key_order",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("zoom-pair");
    let reply = set_settings(
        &guest,
        json!({"builtInZoomControls": true, "displayZoomControls": false}),
    );
    assert_eq!(keys(&reply["applied"]).len(), 2, "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");

    let reply = set_settings(
        &guest,
        json!({"builtInZoomControls": false, "displayZoomControls": true}),
    );
    assert_eq!(keys(&reply["applied"]).len(), 2, "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");

    let reply = set_settings(
        &guest,
        json!({"builtInZoomControls": true, "displayZoomControls": true}),
    );
    assert_eq!(keys(&reply["applied"]).len(), 2, "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");

    teardown(root, guest, g);
}

#[test]
fn default_text_encoding_applies_only_when_page_and_header_omit_charset() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "default_text_encoding_applies_only_when_page_and_header_omit_charset",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("enc");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let handle = std::thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        while !stop_srv.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (ctype, body): (&str, &[u8]) = match path.as_str() {
                        "/utf8" => ("text/html", b"<!doctype html><html><body><div id=t>caf\xc3\xa9</div></body></html>"),
                        "/cp1252" => ("text/html", b"<!doctype html><html><body><div id=t>caf\xe9</div></body></html>"),
                        "/meta" => ("text/html", b"<!doctype html><html><head><meta charset='windows-1252'></head><body><div id=t>caf\xe9</div></body></html>"),
                        "/header" => ("text/html; charset=windows-1252", b"<!doctype html><html><body><div id=t>caf\xe9</div></body></html>"),
                        _ => ("text/plain", b"caf\xe9"),
                    };
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    set_settings(&guest, json!({"javascriptEnabled": true}));
    for (path, encoding, want_cs) in [
        ("/utf8", "UTF-8", "UTF-8"),
        ("/cp1252", "windows-1252", "windows-1252"),
        ("/meta", "UTF-8", "windows-1252"),
        ("/header", "UTF-8", "windows-1252"),
        ("/plain", "windows-1252", "windows-1252"),
    ] {
        set_settings(&guest, json!({"defaultTextEncodingName": encoding}));
        guest
            .call("view.loadUrl", json!({"view": 1, "url": format!("http://{addr}{path}")}))
            .expect("load");
        std::thread::sleep(Duration::from_millis(120));
        let got = eval(
            &guest,
            "JSON.stringify({cs:document.characterSet,t:document.getElementById('t')?document.getElementById('t').textContent:document.body.textContent})",
        );
        let parsed: Value = serde_json::from_str(&got).expect("json");
        assert_eq!(parsed["cs"], json!(want_cs), "{path} {got}");
        assert_eq!(parsed["t"], json!("caf\u{e9}"), "{path} {got}");
    }
    stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect(addr);
    let _ = handle.join();
    teardown(root, guest, g);
}

#[test]
fn cache_only_serves_cached_and_blocks_uncached_network() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "cache_only_serves_cached_and_blocks_uncached_network",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("cache-only");
    let server = HttpServer::start();
    set_settings(&guest, json!({"cacheMode": -1}));
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/cacheable")}))
        .expect("prime");
    std::thread::sleep(Duration::from_millis(150));
    let before = server.hits();
    assert_eq!(before, 1);

    set_settings(&guest, json!({"cacheMode": 3}));
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/cacheable")}))
        .expect("cached hit");
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(server.hits(), 1);

    let miss = guest.call("view.loadUrl", json!({"view": 1, "url": server.url("/uncached")}));
    assert!(miss.is_err(), "LOAD_CACHE_ONLY must fail uncached URL: {miss:?}");
    assert_eq!(server.hits(), 1);

    set_settings(&guest, json!({"cacheMode": -1}));
    guest
        .call("view.loadUrl", json!({"view": 1, "url": server.url("/uncached")}))
        .expect("online restored");
    assert!(server.hits() >= 2);
    teardown(root, guest, g);
}

#[test]
fn media_autoplay_without_gesture_is_isolated_per_view() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "media_autoplay_without_gesture_is_isolated_per_view",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("autoplay");
    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("view 2");
    set_settings(
        &guest,
        json!({"javascriptEnabled": true, "mediaPlaybackRequiresUserGesture": false}),
    );
    guest
        .call(
            "view.settings",
            json!({"view": 2, "settings": {"javascriptEnabled": true, "mediaPlaybackRequiresUserGesture": true}}),
        )
        .expect("view 2 settings");
    let html = "<!doctype html><html><body>ok</body></html>";
    load_data(&guest, html);
    guest
        .call(
            "view.loadData",
            json!({"view": 2, "mime": "text/html", "encoding": "utf8", "data": html}),
        )
        .expect("view 2 load");
    std::thread::sleep(Duration::from_millis(150));

    let v1 = eval(
        &guest,
        "JSON.stringify({a:(new AudioContext()).state,u:navigator.userActivation.hasBeenActive})",
    );
    assert_eq!(v1, r#"{"a":"running","u":true}"#);

    let v2 = guest
        .call(
            "view.evaluateJavascript",
            json!({"view": 2, "script": "JSON.stringify({a:(new AudioContext()).state,u:navigator.userActivation.hasBeenActive})"}),
        )
        .expect("eval v2")["valueJson"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let v2: String = serde_json::from_str(&v2).unwrap_or(v2);
    assert_eq!(v2, r#"{"a":"suspended","u":false}"#);

    teardown(root, guest, g);
}

#[test]
fn universal_file_access_cors_applies_only_to_the_view_that_enabled_it() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "universal_file_access_cors_applies_only_to_the_view_that_enabled_it",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("universal-cors");
    let server = HttpServer::start();
    let api_url = server.url("/cacheable");
    let page_html = format!(
        "<!doctype html><html><body><script>window.__r='pending';fetch({:?}).then(r=>r.text()).then(t=>window.__r='ok:'+t.length).catch(e=>window.__r='err:'+e.name);</script></body></html>",
        api_url
    );
    let page_b64 = raydo_webview::view::base64_encode(page_html.as_bytes());
    guest.set_intercept_file(
        "file:///data/index.html",
        json!({"action": "fulfill", "status": 200, "mime": "text/html", "headers": {}, "bodyB64": page_b64}),
    );

    guest
        .call(
            "view.create",
            json!({"view": 2, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("view 2");
    set_settings(
        &guest,
        json!({"javascriptEnabled": true, "allowFileAccess": true, "allowUniversalAccessFromFileURLs": true}),
    );
    guest
        .call(
            "view.settings",
            json!({"view": 2, "settings": {"javascriptEnabled": true, "allowFileAccess": true, "allowUniversalAccessFromFileURLs": false}}),
        )
        .expect("view 2 settings");

    guest
        .call("view.loadUrl", json!({"view": 1, "url": "file:///data/index.html"}))
        .expect("v1 load");
    guest
        .call("view.loadUrl", json!({"view": 2, "url": "file:///data/index.html"}))
        .expect("v2 load");
    std::thread::sleep(Duration::from_millis(300));

    let r1 = eval(&guest, "String(window.__r)");
    assert!(r1.starts_with("ok:"), "view 1 with universal access must succeed: {r1}");

    let r2 = guest
        .call("view.evaluateJavascript", json!({"view": 2, "script": "String(window.__r)"}))
        .expect("eval v2")["valueJson"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let r2: String = serde_json::from_str(&r2).unwrap_or(r2);
    assert!(r2.starts_with("err:"), "view 2 without universal access must fail CORS: {r2}");

    teardown(root, guest, g);
}

#[test]
fn view_limitation_records_once_per_view_and_method_in_unsupported_jsonl() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "view_limitation_records_once_per_view_and_method_in_unsupported_jsonl",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let root = scratch("limitation-log");
    let log_path = root.join("unsupported.jsonl");
    let broker_socket = root.join("run").join("broker.sock");
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_raydo-webview"));
    let g = Gate::start(GateConfig {
        session_dir: root.join("s"),
        session_id: "limitation-log".to_string(),
        broker_socket,
        broker: BrokerSource::Binary(bin),
        engine_cache: None,
        idle_shutdown: Some(Duration::from_secs(10)),
        log: Some(root.join("broker.log")),
        spawn_wait: raydo_webview::gate::SPAWN_WAIT,
        unsupported_log: Some(log_path.clone()),
    })
    .expect("start gate");
    let guest = WireGuest::connect(g.socket());
    guest.hello();
    guest
        .call(
            "view.create",
            json!({"view": 1, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("create");
    let first = guest
        .call(
            "view.limitation",
            json!({"view": 1, "method": "WebSettings.setMinimumFontSize", "message": "not enforced"}),
        )
        .expect("first limitation");
    assert_eq!(first["recorded"], json!(true), "{first}");
    let dup = guest
        .call(
            "view.limitation",
            json!({"view": 1, "method": "WebSettings.setMinimumFontSize", "message": "not enforced"}),
        )
        .expect("dup limitation");
    assert_eq!(dup["recorded"], json!(false), "{dup}");

    let content = std::fs::read_to_string(&log_path).expect("read unsupported.jsonl");
    let lines: Vec<Value> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid json line"))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["method"], json!("WebSettings.setMinimumFontSize"));
    assert_eq!(lines[0]["kind"], json!("webview_limitation"));
    teardown(root, guest, g);
}
