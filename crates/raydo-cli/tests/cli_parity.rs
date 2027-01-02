use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

mod common;

use common::ShortSocketDir;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn raydo() -> &'static str {
    env!("CARGO_BIN_EXE_raydo")
}

fn scratch(name: &str) -> PathBuf {
    let dir = repo_root()
        .join(".cache")
        .join(format!("cli-parity-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct FakeDaemon {
    socket: PathBuf,
    calls: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    _sockets: ShortSocketDir,
}

impl FakeDaemon {
    fn start(tag: &str) -> FakeDaemon {
        let sockets = ShortSocketDir::new(tag);
        let socket = sockets.socket("session.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake daemon");
        listener.set_nonblocking(true).unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let calls_for_thread = Arc::clone(&calls);
        let stop_for_thread = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            while !stop_for_thread.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => handle(stream, &calls_for_thread),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        FakeDaemon {
            socket,
            calls,
            stop,
            thread: Some(thread),
            _sockets: sockets,
        }
    }

    fn calls(&self) -> Vec<Value> {
        self.calls.lock().unwrap().clone()
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle(stream: UnixStream, calls: &Arc<Mutex<Vec<Value>>>) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            return;
        };
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let tool = request.get("tool").and_then(Value::as_str).unwrap_or("");
        let args = request.get("args").cloned().unwrap_or_else(|| json!({}));
        let envelope = if tool == "hello" {
            let mut identity = raydo_mcp::identity::Identity::local().clone();
            identity.pid = std::process::id();
            identity.engine = Some("art".to_string());
            identity.auto_started = true;
            json!({
                "request_id": "req_hello",
                "ok": true,
                "status": "pass",
                "backend": "raydo-native",
                "fidelity": "art-reference",
                "metrics": {"wall_ms": 0},
                "result": {"identity": identity, "engine": "art", "sessions": 0},
            })
        } else {
            calls.lock().unwrap().push(json!({
                "tool": tool,
                "args": args,
            }));
            json!({
                "request_id": "req_fake",
                "ok": true,
                "status": "pass",
                "backend": "raydo-native",
                "fidelity": "art-reference",
                "session_id": args.pointer("/base/session_id").cloned().unwrap_or(Value::Null),
                "metrics": {"wall_ms": 0},
                "result": {"fake": true},
            })
        };
        let response = json!({"id": id, "envelope": envelope});
        if writeln!(writer, "{response}").is_err() {
            return;
        }
        let _ = writer.flush();
    }
}

fn run(socket: &Path, runtime: &Path, args: &[&str]) -> Output {
    Command::new(raydo())
        .args(args)
        .env("RAYDO_SESSION_SOCKET", socket)
        .env("RAYDO_RUNTIME_DIR", runtime)
        .env("RAYDO_NO_DAEMON", "0")
        .env("RAYDO_MCP_QUIET", "1")
        .output()
        .expect("run raydo")
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn call(calls: &[Value], tool: &str) -> Value {
    calls
        .iter()
        .find(|call| call["tool"] == tool)
        .cloned()
        .unwrap_or_else(|| panic!("no {tool} call reached the daemon: {calls:?}"))
}

#[test]
fn launch_keep_reports_the_daemon_pid_and_socket() {
    let dir = scratch("keep-metadata");
    let daemon = FakeDaemon::start("keep-metadata");
    let apk = dir.join("missing.apk");
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "launch",
            apk.to_str().unwrap(),
            "--keep",
            "--engine",
            "art",
            "--json",
        ],
    );
    let reply = json(&output);
    assert_eq!(reply["status"], "pass", "{reply}");
    assert_eq!(reply["result"]["kept"], true, "{reply}");
    assert_eq!(
        reply["result"]["socket"],
        daemon.socket.display().to_string(),
        "{reply}"
    );
    assert!(reply["result"]["daemon_pid"].as_u64().is_some(), "{reply}");
}

#[test]
fn session_tap_forwards_index_and_bounds() {
    let dir = scratch("tap");
    let daemon = FakeDaemon::start("tap");
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "session",
            "tap",
            "--session",
            "s_test",
            "--text",
            "Continue",
            "--index",
            "1",
            "--bounds",
            "[0,60][100,120]",
            "--json",
        ],
    );
    assert_eq!(json(&output)["status"], "pass");
    let tap = call(&daemon.calls(), "raydo_tap");
    assert_eq!(tap["args"]["index"], 1, "{tap}");
    assert_eq!(tap["args"]["bounds"], "[0,60][100,120]", "{tap}");
    assert_eq!(tap["args"]["base"]["session_id"], "s_test", "{tap}");
}

#[test]
fn session_tap_forwards_bounds_without_any_other_selector() {
    let dir = scratch("tap-bounds-only");
    let daemon = FakeDaemon::start("tap-bounds-only");
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "session",
            "tap",
            "--session",
            "s_test",
            "--bounds",
            "[0,60][100,120]",
            "--json",
        ],
    );
    assert_eq!(json(&output)["status"], "pass");
    let tap = call(&daemon.calls(), "raydo_tap");
    assert_eq!(tap["args"]["bounds"], "[0,60][100,120]", "{tap}");
    assert!(tap["args"]["text"].is_null(), "{tap}");
    assert!(tap["args"]["id"].is_null(), "{tap}");
}

#[test]
fn session_scroll_forwards_the_swipe_gesture_and_settle() {
    let dir = scratch("scroll");
    let daemon = FakeDaemon::start("scroll");
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "session",
            "scroll",
            "--session",
            "s_test",
            "--direction",
            "up",
            "--distance",
            "420",
            "--settle",
            "content",
            "--settle-timeout-ms",
            "2500",
            "--json",
        ],
    );
    assert_eq!(json(&output)["status"], "pass");
    let swipe = call(&daemon.calls(), "raydo_swipe");
    assert_eq!(swipe["args"]["direction"], "up", "{swipe}");
    assert_eq!(swipe["args"]["distance"], 420, "{swipe}");
    assert_eq!(swipe["args"]["settle"], "content", "{swipe}");
    assert_eq!(swipe["args"]["settle_timeout_ms"], 2500, "{swipe}");
}

#[test]
fn session_key_sends_numeric_codes_as_integers() {
    let dir = scratch("key");
    let daemon = FakeDaemon::start("key");
    let output = run(
        &daemon.socket,
        &dir,
        &["session", "key", "67", "--session", "s_test", "--json"],
    );
    assert_eq!(json(&output)["status"], "pass");
    let key = call(&daemon.calls(), "raydo_key");
    assert_eq!(key["args"]["code"], 67, "{key}");
    assert!(key["args"]["code"].is_i64(), "{key}");

    let _ = run(
        &daemon.socket,
        &dir,
        &["session", "key", "back", "--session", "s_test", "--json"],
    );
    let calls = daemon.calls();
    let key = calls
        .iter()
        .filter(|call| call["tool"] == "raydo_key")
        .next_back()
        .expect("a second key call");
    assert_eq!(key["args"]["code"], "back", "{key}");
}

#[test]
fn session_text_forwards_clear_and_from_file_without_echoing_the_secret() {
    let dir = scratch("text");
    let daemon = FakeDaemon::start("text");
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "session",
            "text",
            "--session",
            "s_test",
            "--clear",
            "--json",
        ],
    );
    assert_eq!(json(&output)["status"], "pass");
    let text = call(&daemon.calls(), "raydo_text");
    assert_eq!(text["args"]["clear"], true, "{text}");
    assert!(text["args"].get("text").is_none(), "{text}");

    let secret = dir.join("secret.txt");
    std::fs::write(&secret, "hunter2").unwrap();
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "session",
            "text",
            "--session",
            "s_test",
            "--from-file",
            secret.to_str().unwrap(),
            "--json",
        ],
    );
    let reply = json(&output);
    assert_eq!(reply["status"], "pass");
    assert!(
        !reply.to_string().contains("hunter2"),
        "the CLI reply must not echo the secret: {reply}"
    );
    let calls = daemon.calls();
    let text = calls
        .iter()
        .filter(|call| call["tool"] == "raydo_text")
        .next_back()
        .expect("the from_file text call");
    assert_eq!(text["args"]["from_file"], secret.to_str().unwrap());
    assert_eq!(text["args"]["mask"], true, "{text}");
    assert!(
        !text["args"].as_object().unwrap().contains_key("text"),
        "{text}"
    );
}

#[test]
fn session_text_from_file_resolves_a_relative_path_against_the_callers_cwd() {
    let dir = scratch("text-relative");
    let daemon = FakeDaemon::start("text-relative");
    let secret = dir.join("secret.txt");
    std::fs::write(&secret, "hunter2").unwrap();
    let runtime = dir.join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    let output = Command::new(raydo())
        .current_dir(&dir)
        .args([
            "session",
            "text",
            "--session",
            "s_test",
            "--from-file",
            "secret.txt",
            "--json",
        ])
        .env("RAYDO_SESSION_SOCKET", &daemon.socket)
        .env("RAYDO_RUNTIME_DIR", &runtime)
        .env("RAYDO_NO_DAEMON", "0")
        .env("RAYDO_MCP_QUIET", "1")
        .output()
        .expect("run raydo");
    assert_eq!(json(&output)["status"], "pass");
    let calls = daemon.calls();
    let text = call(&calls, "raydo_text");
    assert_eq!(
        text["args"]["from_file"],
        std::fs::canonicalize(&secret).unwrap().display().to_string(),
        "{text}"
    );
}

#[test]
fn session_net_forwards_the_matching_net_action() {
    let dir = scratch("net");
    let daemon = FakeDaemon::start("net");
    for action in ["status", "offline", "online"] {
        let output = run(
            &daemon.socket,
            &dir,
            &["session", "net", action, "--session", "s_test", "--json"],
        );
        assert_eq!(json(&output)["status"], "pass", "{action}");
    }
    let calls = daemon.calls();
    let actions: Vec<&str> = calls
        .iter()
        .filter(|call| call["tool"] == "raydo_net")
        .filter_map(|call| call["args"]["action"].as_str())
        .collect();
    assert_eq!(actions, vec!["status", "offline", "online"]);
    for call in calls.iter().filter(|call| call["tool"] == "raydo_net") {
        assert_eq!(call["args"]["base"]["session_id"], "s_test", "{call}");
    }
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "session",
            "net",
            "speed",
            "--session",
            "s_test",
            "--preset",
            "edge",
            "--json",
        ],
    );
    assert_eq!(json(&output)["status"], "pass", "speed preset");
    let output = run(
        &daemon.socket,
        &dir,
        &[
            "session",
            "net",
            "speed",
            "--session",
            "s_test",
            "--down-kbps",
            "512",
            "--up-kbps",
            "256",
            "--json",
        ],
    );
    assert_eq!(json(&output)["status"], "pass", "speed kbps");
    let calls = daemon.calls();
    let speed: Vec<&serde_json::Value> = calls
        .iter()
        .filter(|call| call["tool"] == "raydo_net" && call["args"]["action"] == "speed")
        .collect();
    assert_eq!(speed.len(), 2, "{speed:?}");
    assert_eq!(speed[0]["args"]["preset"], "edge", "{}", speed[0]);
    assert_eq!(speed[1]["args"]["down_kbps"], 512, "{}", speed[1]);
    assert_eq!(speed[1]["args"]["up_kbps"], 256, "{}", speed[1]);
}

#[test]
fn observe_with_no_daemon_names_the_socket_and_daemon_not_running() {
    let dir = scratch("observe-no-daemon");
    let missing_socket = dir.join("session.sock");
    let output = Command::new(raydo())
        .args(["observe", "--session", "s_cli", "--tree", "--json"])
        .env("RAYDO_SESSION_SOCKET", &missing_socket)
        .env("RAYDO_RUNTIME_DIR", &dir)
        .env_remove("RAYDO_NO_DAEMON")
        .env("RAYDO_MCP_QUIET", "1")
        .output()
        .expect("run raydo observe");
    let reply = json(&output);
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error"]["code"], "SESSION_NOT_FOUND", "{reply}");
    assert_eq!(
        reply["error"]["details"]["reason"], "daemon_not_running",
        "{reply}"
    );
    assert_eq!(
        reply["error"]["details"]["socket"],
        missing_socket.display().to_string(),
        "{reply}"
    );
}

fn daemon_pid_for_socket(socket: &Path) -> Option<u32> {
    let needle = socket.display().to_string();
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|value| value.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let text = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if text.contains(" serve ") && text.contains(&needle) {
            return Some(pid);
        }
    }
    None
}

#[test]
fn launch_keep_daemon_survives_the_callers_process_group() {
    let dir = scratch("keep-detach");
    let runtime = dir.join("runtime");
    std::fs::create_dir_all(&runtime).unwrap();
    let sockets = ShortSocketDir::new("keep-detach");
    let socket = sockets.socket("session.sock");
    let apk = dir.join("missing.apk");
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(format!(
            "'{}' launch '{}' --keep --engine art --json; sleep 60",
            raydo(),
            apk.display()
        ))
        .env("RAYDO_RUNTIME_DIR", &runtime)
        .env("RAYDO_SESSION_SOCKET", &socket)
        .env("RAYDO_SESSION_IDLE_SECS", "30")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().expect("spawn launch wrapper");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        socket.exists(),
        "daemon socket {} never appeared",
        socket.display()
    );
    let daemon = daemon_pid_for_socket(&socket).expect("daemon pid");
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        Path::new(&format!("/proc/{daemon}")).exists(),
        "daemon {daemon} died with the caller's process group"
    );
    let group = std::fs::read_to_string(format!("/proc/{daemon}/stat"))
        .ok()
        .and_then(|stat| {
            let rest = stat.rsplit_once(')')?.1.trim().to_string();
            rest.split_whitespace()
                .nth(2)
                .and_then(|v| v.parse::<i32>().ok())
        });
    assert_eq!(
        group,
        Some(daemon as i32),
        "the daemon must lead its own process group"
    );
    unsafe {
        libc::kill(daemon as i32, libc::SIGTERM);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn collect_file_names(dir: &Path, names: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_file_names(&path, names);
        } else if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
            names.push(name.to_string());
        }
    }
}

fn scan_for_secret(dir: &Path, secret: &str, hits: &mut Vec<PathBuf>) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut scanned = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scanned += scan_for_secret(&path, secret, hits);
        } else if let Ok(bytes) = std::fs::read(&path) {
            scanned += 1;
            if bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
            {
                hits.push(path);
            }
        }
    }
    scanned
}

#[test]
#[ignore = "boots a real ART guest; run under tools/art-runtime/run-exclusive.sh + tools/guard/guarded.sh"]
fn from_file_secret_never_lands_in_real_art_session_artifacts() {
    let dir = std::fs::canonicalize(scratch("secret-art")).unwrap();
    let runtime = dir.join("runtime");
    let artifacts = dir.join("artifacts");
    std::fs::create_dir_all(&runtime).unwrap();
    std::fs::create_dir_all(&artifacts).unwrap();
    let sockets = ShortSocketDir::new("secret-art");
    let socket = sockets.socket("session.sock");
    let apk = repo_root().join("fixtures/build/apps/a11y-names-probe.apk");
    if raydo_test_support::require_prereq(
        apk.is_file(),
        "from_file_secret_never_lands_in_real_art_session_artifacts",
        &format!("{} is missing", apk.display()),
    )
    .is_none()
    {
        return;
    }
    let plain_secret = "PLAIN-SECRET-4f8c2d91";
    let password_secret = "PASSWORD-SECRET-b7a10e63";
    let plain_file = dir.join("plain.txt");
    let password_file = dir.join("password.txt");
    std::fs::write(&plain_file, plain_secret).unwrap();
    std::fs::write(&password_file, password_secret).unwrap();
    let env = [
        ("RAYDO_RUNTIME_DIR", runtime.as_os_str()),
        ("RAYDO_SESSION_SOCKET", socket.as_os_str()),
        ("RAYDO_SERVE_ARTIFACTS", artifacts.as_os_str()),
        ("RAYDO_ALLOWED_ROOTS", dir.as_os_str()),
        ("RAYDO_SESSION_IDLE_SECS", std::ffi::OsStr::new("5")),
    ];
    let run_art = |args: &[&str]| {
        let mut command = Command::new(raydo());
        command.args(args).env("RAYDO_MCP_QUIET", "1");
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().expect("run raydo")
    };
    let launch = run_art(&[
        "launch",
        apk.to_str().unwrap(),
        "--keep",
        "--engine",
        "art",
        "--json",
        "--timeout",
        "240",
    ]);
    let launch_reply = serde_json::from_slice::<Value>(&launch.stdout).expect("launch JSON");
    if raydo_test_support::require_prereq(
        launch_reply["status"] == "pass",
        "from_file_secret_never_lands_in_real_art_session_artifacts",
        &format!("real ART launch did not pass: {launch_reply}"),
    )
    .is_none()
    {
        return;
    }
    assert_eq!(launch_reply["result"]["kept"], true, "{launch_reply}");
    let plain = run_art(&["session", "tap", "--id", "search", "--json"]);
    assert_eq!(serde_json::from_slice::<Value>(&plain.stdout).unwrap()["status"], "pass");
    let plain = run_art(&[
        "session",
        "text",
        "--from-file",
        plain_file.to_str().unwrap(),
        "--json",
    ]);
    let plain_reply: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert_eq!(plain_reply["status"], "pass", "{plain_reply}");
    let password = run_art(&["session", "tap", "--id", "token", "--json"]);
    let password_tap: Value = serde_json::from_slice(&password.stdout).unwrap();
    assert_eq!(password_tap["status"], "pass", "{password_tap}");
    let password = run_art(&[
        "session",
        "text",
        "--from-file",
        password_file.to_str().unwrap(),
        "--json",
    ]);
    let password_reply: Value = serde_json::from_slice(&password.stdout).unwrap();
    assert_eq!(password_reply["status"], "pass", "{password_reply}");
    let logs = run_art(&["session", "logs", "--min-priority", "V", "--json"]);
    let logs_reply: Value = serde_json::from_slice(&logs.stdout).unwrap();
    assert_eq!(logs_reply["status"], "pass", "{logs_reply}");
    let destroy = run_art(&["session", "destroy", "--json"]);
    assert_eq!(serde_json::from_slice::<Value>(&destroy.stdout).unwrap()["status"], "pass");

    let mut names = Vec::new();
    collect_file_names(&artifacts, &mut names);
    assert!(
        names.iter().any(|name| name == "live-session.json"),
        "no live-session.json artifact was written: {names:?}"
    );
    assert!(
        names.iter().any(|name| name == "logcat.txt"),
        "no logcat.txt artifact was written: {names:?}"
    );
    let mut hits = Vec::new();
    let scanned = scan_for_secret(&artifacts, plain_secret, &mut hits)
        + scan_for_secret(&artifacts, password_secret, &mut hits);
    assert!(scanned > 0, "no session artifacts were written");
    assert!(
        hits.is_empty(),
        "a from_file secret leaked into session artifacts: {hits:?}"
    );
    if let Some(pid) = daemon_pid_for_socket(&socket) {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn serve_detach_prints_pid_and_socket_and_leaves_a_live_daemon() {
    let dir = scratch("serve-detach");
    let runtime = dir.join("runtime");
    let sockets = ShortSocketDir::new("serve-detach");
    let detached_socket = sockets.socket("session.sock");
    let output = Command::new(raydo())
        .args([
            "serve",
            "--detach",
            "--json",
            "--idle-timeout",
            "30",
            "--socket",
            detached_socket.to_str().unwrap(),
        ])
        .env("RAYDO_RUNTIME_DIR", &runtime)
        .env_remove("RAYDO_SESSION_SOCKET")
        .env("RAYDO_MCP_QUIET", "1")
        .output()
        .expect("run raydo serve --detach");
    assert!(output.status.success(), "{output:?}");
    let banner = json(&output);
    let pid = banner["pid"].as_u64().expect("pid") as u32;
    let socket = PathBuf::from(banner["socket"].as_str().expect("socket"));
    assert!(
        Path::new(&format!("/proc/{pid}")).exists(),
        "daemon {pid} is not alive"
    );
    assert_eq!(
        daemon_pid_for_socket(&socket),
        Some(pid),
        "the answering daemon must be the detached child"
    );
    assert!(socket.exists(), "socket {} is missing", socket.display());
    let log = PathBuf::from(banner["log"].as_str().expect("log"));
    assert!(log.exists(), "log {} is missing", log.display());
    let listed = Command::new(raydo())
        .args(["session", "list", "--json"])
        .env("RAYDO_RUNTIME_DIR", &runtime)
        .env("RAYDO_SESSION_SOCKET", &detached_socket)
        .env("RAYDO_MCP_QUIET", "1")
        .output()
        .expect("session list against the detached daemon");
    assert!(listed.status.success(), "{listed:?}");
    assert_eq!(json(&listed)["status"], "pass");
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
