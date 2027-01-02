mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_webview::gate::{BrokerSource, Gate, GateConfig};
use raydo_webview::NetworkPolicy;
use common::WireGuest;
use serde_json::{json, Value};

fn engine_test_enabled() -> bool {
    std::env::var("RAYDO_WEBVIEW_TEST").as_deref() == Ok("1")
}

fn scratch(tag: &str) -> PathBuf {
    let base = std::env::var_os("RAYDO_VIEW_TEST_DIR").map(PathBuf::from).unwrap_or_else(|| {
        std::env::temp_dir().join(format!("raydo-wvnet-{}", std::process::id()))
    });
    let dir = base.join(format!("n{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn gate(root: &Path, session: &str, broker_socket: &Path, log: &Path) -> Gate {
    Gate::start(GateConfig {
        session_dir: root.join(session),
        session_id: session.to_string(),
        broker_socket: broker_socket.to_path_buf(),
        broker: BrokerSource::Binary(PathBuf::from(env!("CARGO_BIN_EXE_raydo-webview"))),
        engine_cache: std::env::var_os("RAYDO_WEBVIEW_CACHE").map(PathBuf::from),
        idle_shutdown: Some(Duration::from_secs(10)),
        log: Some(root.join(format!("{session}-broker.log"))),
        spawn_wait: raydo_webview::gate::SPAWN_WAIT,
        unsupported_log: Some(log.to_path_buf()),
    })
    .expect("start gate")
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
    let deadline = Instant::now() + Duration::from_secs(10);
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

fn records(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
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

struct FakeNetd {
    socket: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FakeNetd {
    fn start(dir: &Path, ports: Vec<u16>) -> Self {
        let socket = dir.join("netd.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).expect("bind fake netd");
        listener.set_nonblocking(true).expect("nonblocking fake netd");
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut line = String::new();
                        let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                        let reply = json!({
                            "ok": true,
                            "status": {"host_ports": ports},
                        });
                        let mut bytes = reply.to_string().into_bytes();
                        bytes.push(b'\n');
                        let _ = stream.write_all(&bytes);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            socket,
            stop,
            handle: Some(handle),
        }
    }

    fn socket(&self) -> PathBuf {
        self.socket.clone()
    }
}

impl Drop for FakeNetd {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct HttpServer {
    port: u16,
    stop: Arc<AtomicBool>,
    paths: Arc<Mutex<Vec<String>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl HttpServer {
    fn start(body_for: impl Fn(&str, u16) -> String + Send + 'static) -> Self {
        let listener = TcpListener::bind("0.0.0.0:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("addr").port();
        let stop = Arc::new(AtomicBool::new(false));
        let paths = Arc::new(Mutex::new(Vec::new()));
        let thread_stop = Arc::clone(&stop);
        let thread_paths = Arc::clone(&paths);
        let handle = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
                        let mut buf = [0u8; 8192];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let request = String::from_utf8_lossy(&buf[..n]).to_string();
                        let path = request
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .to_string();
                        thread_paths.lock().unwrap().push(path.clone());
                        let body = body_for(&path, port);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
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
            port,
            stop,
            paths,
            handle: Some(handle),
        }
    }

    fn paths(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }
}

impl Drop for HttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn off_blocks_page_http_and_websocket_with_error_event_and_record() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "off_blocks_page_http_and_websocket_with_error_event_and_record",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let Some(ip) = local_non_loopback() else {
        println!(
            "SKIP off_blocks_page_http_and_websocket_with_error_event_and_record: no non-loopback address"
        );
        return;
    };
    let root = scratch("off");
    let log = root.join("unsupported.jsonl");
    let broker_socket = root.join("run").join("broker.sock");
    let g = gate(&root, "net-off", &broker_socket, &log);
    let target_ip = ip.clone();
    let page_ip = ip.clone();
    let server = HttpServer::start(move |path, port| {
        if path == "/page" {
            format!(
                "<!doctype html><title>net-page</title><body><script>\n\
                 window.__net = {{http: 'pending', ws: 'pending'}};\n\
                 fetch('http://{page_ip}:{port}/blocked').then(function() {{ window.__net.http = 'ok'; }}, function() {{ window.__net.http = 'error'; }});\n\
                 var ws = new WebSocket('ws://{page_ip}:{port}/ws');\n\
                 ws.onopen = function() {{ window.__net.ws = 'open'; }};\n\
                 ws.onerror = function() {{ window.__net.ws = 'error'; }};\n\
                 </script></body>"
            )
        } else {
            "<!doctype html><title>other</title>".to_string()
        }
    });
    let netd = FakeNetd::start(&root, vec![server.port]);
    g.set_network(Some(NetworkPolicy {
        netd_socket: Some(netd.socket()),
        ..NetworkPolicy::off()
    }));
    let guest = WireGuest::connect(g.socket());
    guest.hello();
    guest
        .call(
            "view.create",
            json!({"view": 1, "width": 1080, "height": 2400, "density": 2.625}),
        )
        .expect("view.create");
    guest
        .call(
            "view.loadUrl",
            json!({"view": 1, "url": format!("http://127.0.0.1:{}/page", server.port)}),
        )
        .expect("load page");
    wait_eval_contains(&guest, 1, "document.title", "net-page");
    wait_eval_contains(&guest, 1, "JSON.stringify(window.__net)", "\"http\":\"error\"");
    wait_eval_contains(&guest, 1, "JSON.stringify(window.__net)", "\"ws\":\"error\"");
    let paths = server.paths();
    assert!(
        paths.iter().any(|p| p == "/page"),
        "allowed loopback page must load: {paths:?}"
    );
    assert!(
        !paths.iter().any(|p| p == "/blocked" || p == "/ws"),
        "blocked requests must not reach the server: {paths:?}"
    );
    wait_for("network block records", Duration::from_secs(5), || {
        records(&log)
            .iter()
            .filter(|row| row["reason"] == json!("off") && row["host"] == json!(target_ip))
            .count()
            >= 2
    });
    let rows = records(&log);
    assert!(rows.iter().all(|row| row["kind"] == json!("webview_network_block")));
    assert!(rows
        .iter()
        .any(|row| row["reason"] == json!("off") && row["port"] == json!(server.port)));
    guest.close();
    drop(g);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn two_sessions_keep_network_rules_apart_on_one_engine() {
    if raydo_test_support::require_prereq(
        engine_test_enabled(),
        "two_sessions_keep_network_rules_apart_on_one_engine",
        "set RAYDO_WEBVIEW_TEST=1 to run this heavy Chromium test",
    )
    .is_none()
    {
        return;
    }
    let root = scratch("two-sessions");
    let broker_socket = root.join("run").join("broker.sock");
    let log_a = root.join("a.jsonl");
    let log_b = root.join("b.jsonl");
    let gate_a = gate(&root, "net-a", &broker_socket, &log_a);
    let gate_b = gate(&root, "net-b", &broker_socket, &log_b);
    let server = HttpServer::start(|path, _port| {
        format!(
            "<!doctype html><title>net-page</title><body><h1>{}</h1></body>",
            path
        )
    });
    let netd = FakeNetd::start(&root, vec![server.port]);
    gate_a.set_network(Some(NetworkPolicy {
        netd_socket: Some(netd.socket()),
        ..NetworkPolicy::off()
    }));
    gate_b.set_network(Some(NetworkPolicy {
        mode: raydo_webview::NetworkMode::Off,
        block: vec!["localhost".to_string()],
        netd_socket: Some(netd.socket()),
        ..NetworkPolicy::off()
    }));
    let a = WireGuest::connect(gate_a.socket());
    a.hello();
    a.call(
        "view.create",
        json!({"view": 1, "width": 1080, "height": 2400, "density": 2.625}),
    )
    .expect("view.create a");
    a.call(
        "view.loadUrl",
        json!({"view": 1, "url": format!("http://localhost:{}/allowed", server.port)}),
    )
    .expect("load allowed");
    wait_eval_contains(&a, 1, "document.title", "net-page");
    let b = WireGuest::connect(gate_b.socket());
    b.hello();
    b.call(
        "view.create",
        json!({"view": 1, "width": 1080, "height": 2400, "density": 2.625}),
    )
    .expect("view.create b");
    let _ = b.call(
        "view.loadUrl",
        json!({"view": 1, "url": format!("http://localhost:{}/denied", server.port)}),
    );
    wait_for("denied session block record", Duration::from_secs(10), || {
        records(&log_b)
            .iter()
            .any(|row| row["reason"] == json!("block_list") && row["host"] == json!("localhost"))
    });
    assert_ne!(
        eval_view(&b, 1, "document.title"),
        "\"net-page\"",
        "blocked session must not load the page"
    );
    wait_eval_contains(&a, 1, "document.title", "net-page");
    let paths = server.paths();
    assert!(paths.iter().any(|p| p == "/allowed"), "{paths:?}");
    assert!(!paths.iter().any(|p| p == "/denied"), "{paths:?}");
    assert!(records(&log_a).is_empty(), "{:?}", records(&log_a));
    assert_eq!(
        gate_b.stats().broker_spawns,
        0,
        "second session must share the first session's engine"
    );
    a.close();
    b.close();
    drop(gate_a);
    drop(gate_b);
    drop(server);
    let _ = std::fs::remove_dir_all(&root);
}
