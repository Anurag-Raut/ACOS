mod common;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use acos_webview::gate::{BrokerSource, Gate, GateConfig};
use common::WireGuest;
use serde_json::{json, Value};

fn engine_test_enabled() -> bool {
    std::env::var("ACOS_WEBVIEW_TEST").as_deref() == Ok("1")
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("ACOS_VIEW_TEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("acos-wvset-{}", std::process::id())));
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

fn eval(guest: &WireGuest, script: &str) -> String {
    let reply = guest
        .call(
            "view.evaluateJavascript",
            json!({"view": 1, "script": script}),
        )
        .unwrap_or_else(|error| panic!("evaluate {script}: {error}"));
    let value = reply["valueJson"].as_str().unwrap_or_default().to_string();
    serde_json::from_str::<String>(&value).unwrap_or(value)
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
                        let _ = stream.read(&mut buf);
                        thread_hits.fetch_add(1, Ordering::SeqCst);
                        let body = if String::from_utf8_lossy(&buf).contains("GET /img.png ") {
                            "img"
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "block_network_loads_images_and_cache_mode_are_applied",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
        assert_eq!(reply["applied"], json!([]), "{reply}");
        assert_eq!(keys(&reply["rejected"]), vec!["cacheMode".to_string()], "{reply}");
    }
    let bad = guest.call(
        "view.settings",
        json!({"view": 1, "settings": {"blockNetworkLoads": "yes"}}),
    );
    assert!(bad.is_err(), "wrong type must be BAD_REQUEST");

    teardown(root, guest, g);
}

#[test]
fn block_network_image_and_loads_images_block_image_requests() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "block_network_image_and_loads_images_block_image_requests",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "text_zoom_scales_fonts_across_navigation_and_resets",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    assert_eq!(reply["applied"], json!([]), "{reply}");
    assert_eq!(keys(&reply["rejected"]), vec!["textZoom".to_string()], "{reply}");

    teardown(root, guest, g);
}

#[test]
fn font_families_apply_once_and_font_sizes_apply_repeatedly() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "font_families_apply_once_and_font_sizes_apply_repeatedly",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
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
    let html = "<!doctype html><html><head><meta charset='utf-8'></head><body><div id=a>Hi</div><pre id=b>Hi</pre><span id=c>acos width test</span><span id=d style=\"font-family:'DejaVu Sans Mono'\">acos width test</span><script>window.m=function(f){var c=document.createElement('canvas').getContext('2d');c.font='16px '+f;return c.measureText('acos width test').width;};</script></body></html>";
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
    let html2 = html.replace("acos width test", "acos width test 2");
    load_data(&guest, &html2);
    let diag = eval(&guest, "JSON.stringify({href:location.href,ready:document.readyState,root:!!document.documentElement,body:document.body?document.body.innerHTML:null})");
    let expr = format!("document.getElementById('a') ? getComputedStyle(document.getElementById('a')).fontSize : ('MISSING ' + {})", serde_json::to_string(&diag).unwrap());
    assert_eq!(eval(&guest, &expr), "18px");
    assert_eq!(eval(&guest, "getComputedStyle(document.getElementById('b')).fontSize"), "11px");

    teardown(root, guest, g);
}

#[test]
fn javascript_user_agent_override_and_unknown_settings() {
    if acos_test_support::require_prereq(
        engine_test_enabled(),
        "javascript_user_agent_override_and_unknown_settings",
        "set ACOS_WEBVIEW_TEST=1 to run this heavy Chromium test (the release gate runs it with the env set; see tools/verify/test-prereq-optouts.txt)",
    )
    .is_none()
    {
        return;
    }
    let (root, g, guest) = setup("misc");
    let reply = set_settings(
        &guest,
        json!({"userAgent": "AcosSettingsTest/1.0", "javascriptEnabled": true}),
    );
    assert_eq!(keys(&reply["applied"]).len(), 2, "{reply}");
    assert_eq!(reply["rejected"], json!([]), "{reply}");
    load_data(&guest, "<html><body><script>document.title='ran'</script></body></html>");
    assert_eq!(eval(&guest, "navigator.userAgent"), "AcosSettingsTest/1.0");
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
