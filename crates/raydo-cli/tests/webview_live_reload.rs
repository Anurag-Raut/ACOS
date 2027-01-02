//! Live reload of a web page in a WebView through a tiny host HTTP+WebSocket
//! dev server, plus the host-port isolation negative.
//!
//! This test is heavy and ignored by default. It boots a real ART guest and
//! Chromium, starts a small in-process HTTP+WebSocket server on 127.0.0.1, and
//! opens its port through `raydo-netd hostport`. The page loads through the
//! guest network namespace, receives a CSS and a JS update over the WebSocket
//! without reloading, and reports the final state. The negative run closes the
//! host port and proves the page cannot load.
//!
//! ```text
//! tools/guard/guarded.sh --mem 10G --time 600 -- \
//!   cargo test -p raydo-cli --test webview_live_reload -- --ignored --nocapture --test-threads=1
//! ```

mod common;

use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

const INITIAL_CSS: &str = "#css-box { background-color: rgb(30, 30, 220); }\n";
const UPDATED_CSS: &str = "#css-box { background-color: rgb(30, 200, 30); }\n";
const INITIAL_JS: &str = "document.getElementById(\"js-box\").textContent = \"JS version 0\";\n";
const UPDATED_JS: &str = "document.getElementById(\"js-box\").textContent = \"JS version 1\";\n";

const PAGE: &str = r#"<!doctype html>
<html><head><meta charset="utf-8"><title>Live Reload Probe</title>
<link rel="stylesheet" href="/style.css">
<style id="live-css"></style>
</head><body>
<h1 id="heading">Live Reload Probe</h1>
<div id="css-box">CSS box</div>
<div id="js-box">JS pending</div>
<div id="live-state">starting</div>
<script src="/app.js"></script>
<script>
window.__bootCount = Number(sessionStorage.getItem('liveBoot') || '0') + 1;
sessionStorage.setItem('liveBoot', String(window.__bootCount));
window.__cssVersion = 0;
window.__jsVersion = 0;
function liveReport(s) {
  document.getElementById('live-state').textContent = s;
  if (window.acosLive) acosLive.report(s);
}
function liveApplyCss(css) {
  document.getElementById('live-css').textContent = css;
}
function liveApplyJs(code) {
  (new Function(code))();
}
var liveWs = new WebSocket('ws://' + location.host + '/ws');
liveWs.onopen = function () {
  liveReport('boot css=0 js=0 boot=' + window.__bootCount);
  liveWs.send('ready');
};
liveWs.onmessage = function (ev) {
  var m = JSON.parse(ev.data);
  if (m.type === 'css') {
    liveApplyCss(m.css);
    window.__cssVersion = m.version;
    liveWs.send('applied css=' + m.version);
  } else if (m.type === 'js') {
    window.__jsVersion = m.version;
    liveApplyJs(m.code);
    liveWs.send('applied js=' + m.version);
  }
  var bg = getComputedStyle(document.getElementById('css-box')).backgroundColor;
  var txt = document.getElementById('js-box').textContent;
  liveReport('state css=' + window.__cssVersion + ' js=' + window.__jsVersion + ' boot=' + window.__bootCount + ' text=' + txt + ' bg=' + bg);
};
liveWs.onerror = function () { liveReport('ws-error boot=' + window.__bootCount); };
</script>
</body></html>"#;

#[derive(Default)]
struct LiveState {
    page_requests: u32,
    ws_connections: u32,
    css_sent: bool,
    js_sent: bool,
    done: bool,
}

struct LiveServer {
    port: u16,
    state: Arc<Mutex<LiveState>>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl LiveServer {
    fn start() -> LiveServer {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind live server");
        listener.set_nonblocking(true).expect("nonblocking listener");
        let port = listener.local_addr().expect("local addr").port();
        let state = Arc::new(Mutex::new(LiveState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let accept_state = Arc::clone(&state);
        let accept_stop = Arc::clone(&stop);
        let accept = thread::spawn(move || {
            while !accept_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let state = Arc::clone(&accept_state);
                        let stop = Arc::clone(&accept_stop);
                        thread::spawn(move || handle_connection(stream, state, stop));
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        LiveServer {
            port,
            state,
            stop,
            accept: Some(accept),
        }
    }

    fn page_requests(&self) -> u32 {
        self.state.lock().expect("live state").page_requests
    }

    fn ws_connections(&self) -> u32 {
        self.state.lock().expect("live state").ws_connections
    }

    fn done(&self) -> bool {
        self.state.lock().expect("live state").done
    }
}

impl Drop for LiveServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
    }
}

fn read_headers(stream: &mut TcpStream) -> Option<String> {
    let mut bytes = Vec::new();
    let mut byte = [0u8; 1];
    while bytes.len() < 65536 {
        match stream.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => {
                bytes.push(byte[0]);
                if bytes.ends_with(b"\r\n\r\n") {
                    return String::from_utf8(bytes).ok();
                }
            }
            Err(_) => return None,
        }
    }
    None
}

fn header_value(headers: &str, name: &str) -> Option<String> {
    for line in headers.lines().skip(1) {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim().eq_ignore_ascii_case(name) {
            return Some(value.trim().to_string());
        }
    }
    None
}

fn respond_http(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn ws_accept_key(key: &str) -> String {
    let mut input = key.trim().as_bytes().to_vec();
    input.extend_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    raydo_webview::view::base64_encode(&raydo_dex::hash::sha1(&input))
}

fn write_ws_text(stream: &mut TcpStream, text: &str) -> std::io::Result<()> {
    let payload = text.as_bytes();
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x81);
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() < 65536 {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    stream.write_all(&frame)?;
    stream.flush()
}

fn read_ws_text(stream: &mut TcpStream) -> Option<String> {
    loop {
        let mut head = [0u8; 2];
        stream.read_exact(&mut head).ok()?;
        let opcode = head[0] & 0x0f;
        let masked = head[1] & 0x80 != 0;
        let mut length = (head[1] & 0x7f) as u64;
        if length == 126 {
            let mut bytes = [0u8; 2];
            stream.read_exact(&mut bytes).ok()?;
            length = u64::from(u16::from_be_bytes(bytes));
        } else if length == 127 {
            let mut bytes = [0u8; 8];
            stream.read_exact(&mut bytes).ok()?;
            length = u64::from_be_bytes(bytes);
        }
        if length > 65536 {
            return None;
        }
        let mut mask = [0u8; 4];
        if masked {
            stream.read_exact(&mut mask).ok()?;
        }
        let mut payload = vec![0u8; length as usize];
        stream.read_exact(&mut payload).ok()?;
        if masked {
            for (index, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[index % 4];
            }
        }
        match opcode {
            0x1 => return String::from_utf8(payload).ok(),
            0x8 => return None,
            _ => continue,
        }
    }
}

fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<LiveState>>, stop: Arc<AtomicBool>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let Some(headers) = read_headers(&mut stream) else {
        return;
    };
    let request_line = headers.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if method != "GET" {
        respond_http(&mut stream, "405 Method Not Allowed", "text/plain", "method not allowed");
        return;
    }
    if path == "/ws" {
        let Some(key) = header_value(&headers, "sec-websocket-key") else {
            respond_http(&mut stream, "400 Bad Request", "text/plain", "missing key");
            return;
        };
        let upgrade = header_value(&headers, "upgrade").unwrap_or_default();
        if !upgrade.eq_ignore_ascii_case("websocket") {
            respond_http(&mut stream, "400 Bad Request", "text/plain", "not websocket");
            return;
        }
        let response = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            ws_accept_key(&key)
        );
        if stream.write_all(response.as_bytes()).is_err() || stream.flush().is_err() {
            return;
        }
        state.lock().expect("live state").ws_connections += 1;
        while !stop.load(Ordering::SeqCst) {
            let Some(message) = read_ws_text(&mut stream) else {
                break;
            };
            if message == "ready" {
                let send_css = {
                    let mut guard = state.lock().expect("live state");
                    if guard.css_sent {
                        false
                    } else {
                        guard.css_sent = true;
                        true
                    }
                };
                if send_css {
                    let payload = serde_json::json!({"type": "css", "version": 1, "css": UPDATED_CSS});
                    if write_ws_text(&mut stream, &payload.to_string()).is_err() {
                        break;
                    }
                }
            } else if message == "applied css=1" {
                let send_js = {
                    let mut guard = state.lock().expect("live state");
                    if guard.js_sent {
                        false
                    } else {
                        guard.js_sent = true;
                        true
                    }
                };
                if send_js {
                    let payload = serde_json::json!({"type": "js", "version": 1, "code": UPDATED_JS});
                    if write_ws_text(&mut stream, &payload.to_string()).is_err() {
                        break;
                    }
                }
            } else if message == "applied js=1" {
                state.lock().expect("live state").done = true;
            }
        }
        return;
    }
    match path {
        "/" => {
            state.lock().expect("live state").page_requests += 1;
            respond_http(&mut stream, "200 OK", "text/html; charset=utf-8", PAGE);
        }
        "/style.css" => {
            respond_http(&mut stream, "200 OK", "text/css; charset=utf-8", INITIAL_CSS);
        }
        "/app.js" => {
            respond_http(
                &mut stream,
                "200 OK",
                "application/javascript; charset=utf-8",
                INITIAL_JS,
            );
        }
        _ => {
            respond_http(&mut stream, "404 Not Found", "text/plain", "not found");
        }
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn resolve_file(env_name: &str, fallback: PathBuf, label: &str) -> PathBuf {
    let path = std::env::var_os(env_name)
        .map(PathBuf::from)
        .unwrap_or(fallback);
    assert!(path.is_file(), "missing {label}: {}", path.display());
    path
}

struct NetdGuard {
    client: Option<raydo_netd::client::Client>,
}

impl NetdGuard {
    fn start() -> NetdGuard {
        NetdGuard {
            client: Some(
                raydo_netd::client::Client::ensure_up().expect("start raydo-netd supervisor"),
            ),
        }
    }

    fn client(&mut self) -> &mut raydo_netd::client::Client {
        self.client.as_mut().expect("netd client")
    }
}

impl Drop for NetdGuard {
    fn drop(&mut self) {
        if let Some(mut client) = self.client.take() {
            let _ = client.shutdown();
        }
    }
}

struct Broker {
    child: Option<Child>,
}

impl Broker {
    fn start(bin: &Path, socket: &Path, cache: &Path, log_path: &Path) -> Broker {
        let log = fs::File::create(log_path).expect("create broker log");
        let child = Command::new(bin)
            .arg("--shared")
            .arg("--socket")
            .arg(socket)
            .arg("--cache")
            .arg(cache)
            .arg("--idle-shutdown-secs")
            .arg("120")
            .env_remove("RAYDO_WEBVIEW_GATE")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .spawn()
            .expect("spawn raydo-webview broker");
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let text = fs::read_to_string(log_path).unwrap_or_default();
            if socket.exists() && text.contains("raydo-webview: shared broker on") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "raydo-webview broker never reported readiness; log:\n{text}"
            );
            thread::sleep(Duration::from_millis(25));
        }
        Broker { child: Some(child) }
    }
}

impl Drop for Broker {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
            self.child = None;
        }
    }
}

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let root = repo_root()
            .join(".cache")
            .join(format!("{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create scratch");
        Scratch { root }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Setup {
    raydo: PathBuf,
    probe_apk: PathBuf,
    env: Vec<(String, String)>,
    netd: NetdGuard,
    _broker: Broker,
    _sockets: common::ShortSocketDir,
    _netd_state: common::ShortSocketDir,
    scratch: Scratch,
}

impl Setup {
    fn new(tag: &str) -> Setup {
        let root = repo_root();
        let raydo = PathBuf::from(env!("CARGO_BIN_EXE_raydo"));
        let target_dir = raydo.parent().expect("raydo parent").to_path_buf();
        let art = resolve_file("RAYDO_ART_BIN", target_dir.join("raydo-art"), "raydo-art binary");
        let broker_bin = resolve_file(
            "RAYDO_WEBVIEW_BIN",
            target_dir.join("raydo-webview"),
            "raydo-webview broker binary",
        );
        let netd_bin = resolve_file(
            "RAYDO_NETD_BIN",
            target_dir.join("raydo-netd"),
            "raydo-netd binary",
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
        let scratch = Scratch::new(tag);
        let sockets = common::ShortSocketDir::new("wvlive");
        let netd_state = common::ShortSocketDir::new("wvnetd");
        let runtime = sockets.dir().to_path_buf();
        let session_socket = sockets.socket("session.sock");
        let broker_socket = sockets.socket("broker.sock");
        let broker = Broker::start(
            &broker_bin,
            &broker_socket,
            &webview_cache,
            &scratch.root.join("broker.log"),
        );
        std::env::set_var("RAYDO_NETD_STATE", netd_state.dir());
        std::env::set_var("RAYDO_NETD_BIN", &netd_bin);
        let netd = NetdGuard::start();
        let env = vec![
            ("RAYDO_ART_BIN".to_string(), art.display().to_string()),
            (
                "RAYDO_WEBVIEW_BIN".to_string(),
                broker_bin.display().to_string(),
            ),
            (
                "RAYDO_WEBVIEW_PROVIDER_APK".to_string(),
                provider_apk.display().to_string(),
            ),
            (
                "RAYDO_WEBVIEW_CACHE".to_string(),
                webview_cache.display().to_string(),
            ),
            (
                "RAYDO_WEBVIEW_BROKER_SOCKET".to_string(),
                broker_socket.display().to_string(),
            ),
            ("RAYDO_WEBVIEW_GATE".to_string(), "1".to_string()),
            ("RAYDO_WEBVIEW_SCOPE".to_string(), "0".to_string()),
            ("RAYDO_FONT_DIR".to_string(), font_dir.display().to_string()),
            (
                "RAYDO_RUNTIME_DIR".to_string(),
                runtime.display().to_string(),
            ),
            (
                "RAYDO_CACHE_DIR".to_string(),
                scratch.root.join("cache").display().to_string(),
            ),
            (
                "RAYDO_SESSION_SOCKET".to_string(),
                session_socket.display().to_string(),
            ),
            (
                "RAYDO_NETD_STATE".to_string(),
                netd_state.dir().display().to_string(),
            ),
            ("RAYDO_NETD_BIN".to_string(), netd_bin.display().to_string()),
            ("RAYDO_NO_DAEMON".to_string(), "1".to_string()),
        ];
        Setup {
            raydo,
            probe_apk,
            env,
            netd,
            _broker: broker,
            _sockets: sockets,
            _netd_state: netd_state,
            scratch,
        }
    }

    fn verify(&self, name: &str, network: &str, steps: &str) -> Value {
        let scenario_path = self.scratch.root.join(format!("{name}.yaml"));
        fs::write(
            &scenario_path,
            scenario_yaml(name, &self.probe_apk, network, steps),
        )
        .expect("write scenario");
        let artifacts = self.scratch.root.join(format!("{name}-artifacts"));
        run_verify(
            &self.raydo,
            &scenario_path,
            &self.probe_apk,
            &artifacts,
            &self.env,
        )
    }
}

struct HostCounter {
    port: u16,
    connections: Arc<Mutex<u32>>,
    stop: Arc<AtomicBool>,
    accept: Option<JoinHandle<()>>,
}

impl HostCounter {
    fn start() -> HostCounter {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind host counter");
        let port = listener.local_addr().expect("host counter addr").port();
        listener
            .set_nonblocking(true)
            .expect("nonblocking host counter");
        let connections = Arc::new(Mutex::new(0u32));
        let stop = Arc::new(AtomicBool::new(false));
        let accept_connections = Arc::clone(&connections);
        let accept_stop = Arc::clone(&stop);
        let accept = thread::spawn(move || {
            while !accept_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        *accept_connections.lock().expect("host counter") += 1;
                        drop(stream);
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        HostCounter {
            port,
            connections,
            stop,
            accept: Some(accept),
        }
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn connections(&self) -> u32 {
        *self.connections.lock().expect("host counter")
    }
}

impl Drop for HostCounter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.accept.take() {
            let _ = handle.join();
        }
    }
}

fn scenario_yaml(name: &str, apk: &Path, network: &str, steps: &str) -> String {
    format!(
        r#"version: 1
name: {name}
app: {apk}
engine: art
fallback: report-and-escalate
api_level: 34
isolation: process
services:
  - id: network
    profile: {network}
  - id: webview
    profile: real
display:
  mode: offscreen
  width: 1080
  height: 2400
  density_dpi: 420
capabilities:
  - lifecycle
  - ui.offscreen
  - ui.text
expectation: pass
budgets:
  memory_mib: 768
  wall_ms: 180000
steps:
{steps}"#,
        apk = apk.display(),
    )
}

fn run_verify(
    raydo: &Path,
    scenario: &Path,
    apk: &Path,
    artifacts: &Path,
    env: &[(String, String)],
) -> Value {
    let output = std::process::Command::new(raydo)
        .env_remove("RAYDO_SESSION_SOCKET")
        .env_remove("RAYDO_HOME")
        .env_remove("RAYDO_ART_ZYGOTE")
        .envs(env.iter().map(|(key, value)| (key.as_str(), value.as_str())))
        .args([
            "verify",
            "--scenario",
            scenario.to_str().expect("scenario path"),
            "--apk",
            apk.to_str().expect("apk path"),
            "--engine",
            "art",
            "--artifacts",
            artifacts.to_str().expect("artifacts path"),
            "--json",
        ])
        .output()
        .expect("run raydo verify");
    let verdict_path = artifacts.join("verdict.json");
    let verdict_text = fs::read_to_string(&verdict_path).unwrap_or_else(|error| {
        panic!(
            "verdict.json missing ({error})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let verdict: Value = serde_json::from_str(&verdict_text).expect("verdict JSON");
    assert_eq!(
        verdict["verdict"],
        Value::String("pass".into()),
        "scenario failed:\n{}",
        serde_json::to_string_pretty(&verdict).unwrap_or_default()
    );
    verdict
}

fn guest_ws_steps(port: u16, tag: &str) -> String {
    format!(
        r#"  - launch:
      activity: dev.acos.fixtures.webview/.MainActivity
      extras: {{arm: guest-ws, port: {port}, tag: "{tag}"}}
      clear_state: true
  - assert_text:
      selector: {{id: status}}
      text: {{contains: "loop server listening port={port} tag={tag}"}}
      timeout_ms: 20000
  - assert_text:
      selector: {{id: status}}
      text: {{contains: "live report ws open tag={tag}"}}
      timeout_ms: 20000
  - assert_text:
      selector: {{id: status}}
      text: {{contains: "live report ws message hello:{tag}"}}
      timeout_ms: 20000
  - assert_no_crash: {{}}
"#
    )
}

#[test]
#[ignore = "boots a real ART guest and Chromium; run under tools/guard/guarded.sh"]
fn webview_live_reload_and_hostport_isolation() {
    let mut setup = Setup::new("webview-live-reload");
    for profile in ["real", "off"] {
        let server = LiveServer::start();
        let port = server.port;
        setup
            .netd
            .client()
            .host_port(port, true, None)
            .expect("open host port");
        let positive_steps = format!(
            r#"  - launch:
      activity: dev.acos.fixtures.webview/.MainActivity
      extras: {{arm: live-reload, url: "http://127.0.0.1:{port}/"}}
      clear_state: true
  - assert_text:
      selector: {{id: status}}
      text: {{contains: "live report boot css=0 js=0 boot=1"}}
      timeout_ms: 20000
  - assert_text:
      selector: {{id: status}}
      text: {{contains: "live report state css=1 js=1 boot=1 text=JS version 1 bg=rgb(30, 200, 30)"}}
      timeout_ms: 20000
  - assert_text:
      selector: {{id: status}}
      text: {{contains: "live finished url=http://127.0.0.1:{port}/"}}
      timeout_ms: 20000
  - assert_no_crash: {{}}
"#
        );
        setup.verify(&format!("positive-{profile}"), profile, &positive_steps);
        assert_eq!(server.page_requests(), 1, "{profile}: page must load once");
        assert_eq!(server.ws_connections(), 1, "{profile}: one WebSocket connection");
        assert!(server.done(), "{profile}: CSS and JS updates must be applied");

        setup
            .netd
            .client()
            .host_port(port, false, None)
            .expect("close host port");
        let negative_steps = format!(
            r#"  - launch:
      activity: dev.acos.fixtures.webview/.MainActivity
      extras: {{arm: live-reload, url: "http://127.0.0.1:{port}/"}}
      clear_state: true
  - assert_text:
      selector: {{id: status}}
      text: {{contains: "live error url=http://127.0.0.1:{port}/ code=-6 message=net::ERR_CONNECTION_REFUSED"}}
      timeout_ms: 20000
  - assert_not_visible:
      selector: {{text: {{exact: "Live Reload Probe"}}}}
      timeout_ms: 5000
  - assert_no_crash: {{}}
"#
        );
        setup.verify(&format!("negative-{profile}"), profile, &negative_steps);
        assert_eq!(
            server.page_requests(),
            1,
            "{profile}: closed host port must not load the page"
        );
        assert_eq!(
            server.ws_connections(),
            1,
            "{profile}: closed host port must not open a WebSocket"
        );
    }
}

#[test]
#[ignore = "boots a real ART guest and Chromium; run under tools/guard/guarded.sh"]
fn page_loopback_talks_to_guest_not_host() {
    let setup = Setup::new("webview-loopback");
    for profile in ["off", "real"] {
        let host = HostCounter::start();
        let port = host.port();
        let steps = guest_ws_steps(port, "alpha");
        setup.verify(&format!("guest-{profile}"), profile, &steps);
        assert_eq!(
            host.connections(),
            0,
            "{profile}: page loopback must not reach the Host server"
        );
    }
}

#[test]
#[ignore = "boots two real ART guests and Chromium; run under tools/guard/guarded.sh"]
fn concurrent_sessions_reach_own_guest_loopback() {
    let setup = Setup::new("webview-loopback-pair");
    let host = HostCounter::start();
    let port = host.port();
    let dir_a = common::ShortSocketDir::new("wvpair-a");
    let dir_b = common::ShortSocketDir::new("wvpair-b");
    let mut env_a = setup.env.clone();
    let mut env_b = setup.env.clone();
    for (env, dir, tag) in [(&mut env_a, &dir_a, "a"), (&mut env_b, &dir_b, "b")] {
        let set = |env: &mut Vec<(String, String)>, key: &str, value: String| {
            if let Some(entry) = env.iter_mut().find(|(k, _)| k == key) {
                entry.1 = value;
            } else {
                env.push((key.to_string(), value));
            }
        };
        set(
            env,
            "RAYDO_SESSION_SOCKET",
            dir.socket("session.sock").display().to_string(),
        );
        set(env, "RAYDO_RUNTIME_DIR", dir.dir().display().to_string());
        set(
            env,
            "RAYDO_CACHE_DIR",
            setup.scratch.root.join(format!("pair-{tag}")).join("cache").display().to_string(),
        );
    }
    let alpha_scenario = setup.scratch.root.join("pair-alpha.yaml");
    let beta_scenario = setup.scratch.root.join("pair-beta.yaml");
    fs::write(
        &alpha_scenario,
        scenario_yaml(
            "pair-alpha",
            &setup.probe_apk,
            "off",
            &guest_ws_steps(port, "alpha"),
        ),
    )
    .expect("write alpha scenario");
    fs::write(
        &beta_scenario,
        scenario_yaml(
            "pair-beta",
            &setup.probe_apk,
            "real",
            &guest_ws_steps(port, "beta"),
        ),
    )
    .expect("write beta scenario");
    let raydo_a = setup.raydo.clone();
    let raydo_b = setup.raydo.clone();
    let apk_a = setup.probe_apk.clone();
    let apk_b = setup.probe_apk.clone();
    let artifacts_a = setup.scratch.root.join("pair-alpha-artifacts");
    let artifacts_b = setup.scratch.root.join("pair-beta-artifacts");
    let handle_a = thread::spawn(move || {
        run_verify(&raydo_a, &alpha_scenario, &apk_a, &artifacts_a, &env_a)
    });
    let handle_b = thread::spawn(move || {
        run_verify(&raydo_b, &beta_scenario, &apk_b, &artifacts_b, &env_b)
    });
    handle_a.join().expect("alpha session");
    handle_b.join().expect("beta session");
    assert_eq!(
        host.connections(),
        0,
        "concurrent page loopback must not reach the Host server"
    );
}

#[test]
#[ignore = "boots a real ART guest and Chromium; run under tools/guard/guarded.sh"]
fn page_dns_follows_session_offline_fault() {
    let setup = Setup::new("webview-dns-offline");
    let steps = r#"  - launch:
      activity: dev.acos.fixtures.webview/.MainActivity
      extras: {arm: live-reload, url: "http://example.com/", defer: true}
      clear_state: true
  - assert_text:
      selector: {id: status}
      text: {contains: "L laid out"}
      timeout_ms: 20000
  - service_ctl:
      module: network
      op: offline
  - tap:
      selector: {id: go}
  - assert_text:
      selector: {id: status}
      text: {contains: "live error url=http://example.com/ code=-2 message=net::ERR_NAME_NOT_RESOLVED"}
      timeout_ms: 20000
  - assert_no_crash: {}
"#;
    setup.verify("offline", "real", steps);
}
