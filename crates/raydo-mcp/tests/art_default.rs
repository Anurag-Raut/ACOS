//! Default engine: MCP session tools run on real ART, via the server's own
//! private `raydo serve --engine art` daemon.
//!
//! These tests drive the real `raydo-mcp` binary over stdio with a **fake**
//! `raydo` (a small Python script) so they prove the wiring without an ART guest:
//!
//! * `RAYDO_BIN` points at the fake, so the fake is what the server spawns;
//! * the fake records its argv, its socket and every forwarded call, and answers
//!   each with an ART-labelled envelope;
//! * the runtime dir is pinned to a scratch directory with
//!   `XDG_RUNTIME_DIR`, so the private socket path is asserted exactly.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// A scratch directory under the worktree's `.cache` (never `/tmp`).
fn scratch(name: &str) -> PathBuf {
    let dir = common::repo_root()
        .join(".cache/rel3a-tests")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Write the fake `raydo`: a `serve` daemon plus a pass-through for other verbs.
fn fake_raydo(dir: &Path) -> PathBuf {
    let path = dir.join("raydo");
    let script = r#"#!/usr/bin/env python3
import json, os, socket, sys

log_path = os.environ.get("RAYDO_FAKE_LOG", "")

def log(obj):
    if log_path:
        with open(log_path, "a") as fh:
            fh.write(json.dumps(obj) + "\n")

argv = sys.argv[1:]
log({"kind": "argv", "argv": argv, "pid": os.getpid()})
if not argv or argv[0] != "serve":
    if argv and argv[0] == "--help":
        # The capability probe parses the clap `Commands:` listing.
        print("Usage: raydo <COMMAND>\n\nCommands:\n  verify   run an APK + scenario\n  inspect  static APK analysis")
        sys.exit(0)
    if argv and argv[0] == "--version":
        print("raydo 0.2.0")
        sys.exit(0)
    print(json.dumps({
        "request_id": "req_fake", "ok": True, "status": "pass",
        "backend": "raydo-native", "fidelity": "art-reference",
        "metrics": {"wall_ms": 0}, "result": {"fake": True},
    }))
    sys.exit(0)

socket_path = argv[argv.index("--socket") + 1]
engine = argv[argv.index("--engine") + 1] if "--engine" in argv else "none"
with open(os.environ["RAYDO_FAKE_PID_FILE"], "w") as fh:
    fh.write(str(os.getpid()))

launched = set()
srv = socket.socket(socket.AF_UNIX)
srv.bind(socket_path)
srv.listen(8)
while True:
    conn, _ = srv.accept()
    stream = conn.makefile("rwb")
    for line in stream:
        line = line.strip()
        if not line:
            continue
        request = json.loads(line)
        args = request.get("args") or {}
        session_id = (args.get("base") or {}).get("session_id")
        log({"kind": "call", "tool": request.get("tool"),
             "session_id": session_id, "engine": engine,
             "args": args, "socket": socket_path})
        if request.get("tool") == "hello":
            # REL3D: the daemon identity handshake. This fake *is* a daemon of
            # the caller's build, so it reports the caller's own identity (the
            # one it was sent), with its own pid and this daemon's engine. A
            # fake that answered no identity would be refused as another
            # build's daemon, which is the rule under test elsewhere
            # (crates/raydo-cli/tests/rel3d_daemon_identity.rs).
            identity = dict(args.get("client") or {})
            identity["pid"] = os.getpid()
            identity["engine"] = engine
            identity["auto_started"] = True
            envelope = {
                "request_id": "req_fake_hello", "ok": True, "status": "pass",
                "backend": "raydo-native", "fidelity": "art-reference",
                "session_id": session_id, "metrics": {"wall_ms": 0},
                "result": {"identity": identity, "engine": engine, "sessions": 0},
            }
            stream.write((json.dumps({"id": request["id"], "envelope": envelope}) + "\n").encode())
            stream.flush()
            continue
        if request.get("tool") == "session_list":
            launched.add("s_cli")
            envelope = {
                "request_id": "req_fake_list", "ok": True, "status": "pass",
                "backend": "raydo-native", "fidelity": "art-reference",
                "session_id": session_id, "metrics": {"wall_ms": 0},
                "result": {"sessions": [{"session_id": "s_cli"}]},
            }
            stream.write((json.dumps({"id": request["id"], "envelope": envelope}) + "\n").encode())
            stream.flush()
            continue
        if request.get("tool") == "raydo_launch" and session_id:
            launched.add(session_id)
        if request.get("tool") == "raydo_net" and session_id not in launched:
            envelope = {
                "request_id": "req_fake_not_found", "ok": False, "status": "error",
                "backend": "raydo-native", "fidelity": "art-reference",
                "session_id": session_id, "metrics": {"wall_ms": 0},
                "error": {"code": "SESSION_NOT_FOUND", "class": "harness",
                          "message": "no live session", "retryable": False},
            }
            stream.write((json.dumps({"id": request["id"], "envelope": envelope}) + "\n").encode())
            stream.flush()
            continue
        # REL3E: an input reply's `handled` is the guest window's own
        # `finishInputEvent(handled)` bit, relayed verbatim by the daemon.
        envelope = {
            "request_id": "req_fake", "ok": True, "status": "pass",
            "backend": "raydo-native", "fidelity": "art-reference",
            "session_id": session_id, "metrics": {"wall_ms": 0},
            "result": {"fake_session": session_id, "engine": engine,
                       "handled": True,
                       "settle": {"mode": "strict", "settled": True,
                                  "bound": "window-gone", "task_finished": True}},
        }
        stream.write((json.dumps({"id": request["id"], "envelope": envelope}) + "\n").encode())
        stream.flush()
"#;
    std::fs::write(&path, script).expect("write fake raydo");
    common::ensure_executable(&path);
    path
}

fn log_lines(path: &Path) -> Vec<Value> {
    match std::fs::read_to_string(path) {
        Ok(text) => text
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl Server {
    fn spawn(env: &[(&str, &Path)]) -> Server {
        let mut command = Command::new(env!("CARGO_BIN_EXE_raydo-mcp"));
        command.env("RAYDO_MCP_QUIET", "1");
        command.env_remove("RAYDO_SESSION_DAEMON");
        command.env_remove("RAYDO_MCP_ENGINE");
        // The private socket path must fit `sun_path` (108 bytes with the NUL)
        // and this test pins it to the short `XDG_RUNTIME_DIR` it made, so an
        // inherited `RAYDO_RUNTIME_DIR` (a deep worktree scratch path in this
        // repo's harness) must not override it: the caller's directory length
        // is not this test's business.
        command.env_remove("RAYDO_RUNTIME_DIR");
        for (key, value) in env {
            command.env(key, value);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn raydo-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Server {
            child,
            stdin: Some(stdin),
            stdout,
            next_id: 0,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        let line = serde_json::to_string(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params
        }))
        .expect("serialize");
        {
            let stdin = self.stdin.as_mut().expect("stdin open");
            writeln!(stdin, "{line}").expect("write");
            stdin.flush().expect("flush");
        }
        loop {
            let mut response = String::new();
            let n = self.stdout.read_line(&mut response).expect("read");
            assert!(n > 0, "server closed stdout");
            let value: Value = serde_json::from_str(&response).expect("json");
            if value.get("id").and_then(Value::as_i64) == Some(id) {
                return value;
            }
        }
    }

    fn initialize(&mut self) {
        self.request(
            "initialize",
            json!({"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "rel3a-test", "version": "0"}}),
        );
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": args}));
        assert!(
            response.get("error").is_none(),
            "`{name}` returned a JSON-RPC error: {response}"
        );
        let text = response
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("`{name}` has no text content: {response}"));
        serde_json::from_str(text).unwrap_or_else(|e| panic!("`{name}` envelope: {e}: {text}"))
    }

    /// Close stdin (the MCP client exiting) and wait for the server.
    fn close(mut self) -> std::process::ExitStatus {
        drop(self.stdin.take());
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "raydo-mcp did not exit on stdin EOF"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// A short runtime dir for the private socket (`sun_path` is 108 bytes, so the
/// worktree scratch path is far too deep). `XDG_RUNTIME_DIR` is normally
/// `/run/user/<uid>`; fall back to the temp dir on hosts without one.
fn short_runtime(name: &str) -> PathBuf {
    let uid = unsafe { libc::geteuid() };
    for base in [
        PathBuf::from(format!("/run/user/{uid}")),
        std::env::temp_dir(),
    ] {
        if base.is_dir() {
            let dir = base.join(format!("raydo-rel3a-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            if std::fs::create_dir_all(&dir).is_ok() {
                return dir;
            }
        }
    }
    panic!("no short runtime directory available");
}

fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
    let dir = scratch(name);
    let runtime = short_runtime(name);
    std::fs::create_dir_all(runtime.join("raydo")).expect("runtime");
    let fake = fake_raydo(&dir);
    let log = dir.join("fake.log");
    let pid_file = dir.join("daemon.pid");
    let apk = dir.join("app.apk");
    std::fs::write(&apk, b"not really an apk").expect("apk");
    (dir, runtime, fake, log, pid_file)
}

#[test]
fn default_session_tools_use_the_private_art_daemon() {
    let (dir, runtime, fake, log, pid_file) = setup("default-art");
    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();

    // No engine argument, no daemon env: the default is ART.
    let envelope = server.tool(
        "raydo_launch",
        json!({"apk": dir.join("app.apk").display().to_string()}),
    );
    assert_eq!(envelope["status"], "pass", "{envelope}");
    assert_eq!(envelope["fidelity"], "art-reference", "{envelope}");
    assert_eq!(
        envelope["result"]["engine"], "art",
        "the reply must come from the ART daemon: {envelope}"
    );

    let lines = log_lines(&log);
    let argv = lines
        .iter()
        .find(|line| line["kind"] == "argv" && line["argv"][0] == "serve")
        .unwrap_or_else(|| panic!("no `serve` was spawned: {lines:?}"));
    let argv: Vec<String> = argv["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(argv.contains(&"art".to_string()), "argv: {argv:?}");
    let engine_index = argv.iter().position(|a| a == "--engine").expect("--engine");
    assert_eq!(argv[engine_index + 1], "art", "argv: {argv:?}");
    let socket_index = argv.iter().position(|a| a == "--socket").expect("--socket");
    let socket = PathBuf::from(&argv[socket_index + 1]);
    assert!(
        socket.ends_with("session.sock"),
        "socket: {}",
        socket.display()
    );
    assert!(
        socket.starts_with(runtime.join("raydo")),
        "socket {} must be under the private runtime dir",
        socket.display()
    );
    let name = socket
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        name.starts_with(&format!("mcp-{}-", server.child.id())),
        "private dir `{name}` must be per server pid"
    );
    assert!(
        socket.as_os_str().len() <= 100,
        "socket path too long for sun_path: {}",
        socket.display()
    );

    let status = server.close();
    assert!(status.success(), "raydo-mcp exited with {status}");
}

/// ROT8/REL3E: MCP `raydo_key {"code": "back"}` is the scenario `back` path.
///
/// The MCP server forwards the key to its private `raydo serve --engine art`
/// daemon, which maps `"back"` to key code 4 (`crates/raydo-cli/src/session.rs`
/// and `action_key_code` below) — the same `key` command a scenario `back`
/// step sends, and therefore the same `IActivityClientController
/// .onBackPressed` path. The reply's `handled` bit is relayed, not invented.
#[test]
fn raydo_key_back_goes_to_the_art_daemon_and_reports_handled() {
    let (dir, runtime, fake, log, pid_file) = setup("back");
    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();

    let launch = server.tool(
        "raydo_launch",
        json!({"apk": dir.join("app.apk").display().to_string()}),
    );
    assert_eq!(launch["status"], "pass", "{launch}");
    let session = launch["result"]["session_id"]
        .as_str()
        .or_else(|| launch["session_id"].as_str())
        .unwrap_or("s_default")
        .to_string();

    let key = server.tool(
        "raydo_key",
        json!({"code": "back", "base": {"request_id": "req_back", "session_id": session}}),
    );
    assert_eq!(key["status"], "pass", "{key}");
    assert_eq!(
        key["result"]["handled"],
        json!(true),
        "the daemon's handled bit must survive the MCP boundary: {key}"
    );
    assert_eq!(
        key["result"]["settle"]["task_finished"],
        json!(true),
        "the window-gone settle is relayed: {key}"
    );

    let calls = log_lines(&log);
    let key_call = calls
        .iter()
        .find(|line| line["kind"] == "call" && line["tool"] == "raydo_key")
        .unwrap_or_else(|| panic!("no raydo_key reached the daemon: {calls:?}"));
    assert_eq!(key_call["args"]["code"], "back", "{key_call}");
    assert_eq!(
        key_call["engine"], "art",
        "the key must reach the ART daemon"
    );
    let _ = server.close();
}

#[test]
fn settle_modes_and_long_press_reach_the_art_daemon() {
    let (dir, runtime, fake, log, pid_file) = setup("settle-input");
    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();
    let base = json!({"request_id": "req_settle_input", "session_id": "s_settle"});
    let launch = server.tool(
        "raydo_launch",
        json!({"base": base, "apk": dir.join("app.apk").display().to_string()}),
    );
    assert_eq!(launch["status"], "pass", "{launch}");

    let text = server.tool(
        "raydo_text",
        json!({"base": base, "text": "x", "settle": "content", "settle_timeout_ms": 2500}),
    );
    assert_eq!(text["status"], "pass", "{text}");

    let swipe = server.tool(
        "raydo_swipe",
        json!({"base": base, "direction": "up", "settle": "fast"}),
    );
    assert_eq!(swipe["status"], "pass", "{swipe}");

    let key = server.tool(
        "raydo_key",
        json!({"base": base, "code": "back", "settle": "content"}),
    );
    assert_eq!(key["status"], "pass", "{key}");

    let press = server.tool(
        "raydo_action",
        json!({
            "session_id": "s_settle",
            "action": {"kind": "long_press", "x": 100, "y": 120, "duration_ms": 700},
            "settle": "content",
            "settle_timeout_ms": 2500,
            "diff": false,
            "expect_change": false
        }),
    );
    assert_eq!(press["status"], "pass", "{press}");

    let list = server.request("tools/list", json!({}));
    let action_schema = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "raydo_action")
        .expect("raydo_action in tools/list")["inputSchema"]
        .clone();
    for field in ["settle", "settle_timeout_ms", "diff", "expect_change", "session_id"] {
        assert!(
            action_schema["properties"].get(field).is_some(),
            "raydo_action schema must publish `{field}`: {action_schema}"
        );
    }

    let calls = log_lines(&log);
    let call = |tool: &str| {
        calls
            .iter()
            .find(|line| line["kind"] == "call" && line["tool"] == tool)
            .unwrap_or_else(|| panic!("no {tool} call reached the daemon: {calls:?}"))
    };
    let text_call = call("raydo_text");
    assert_eq!(text_call["args"]["settle"], "content", "{text_call}");
    assert_eq!(text_call["args"]["settle_timeout_ms"], 2500, "{text_call}");
    assert_eq!(call("raydo_swipe")["args"]["settle"], "fast");
    assert_eq!(call("raydo_key")["args"]["settle"], "content");
    let press_call = call("raydo_action");
    assert_eq!(press_call["args"]["action"]["kind"], "long_press");
    assert_eq!(press_call["args"]["action"]["duration_ms"], 700);
    assert_eq!(press_call["args"]["settle"], "content");
    assert_eq!(press_call["args"]["settle_timeout_ms"], 2500);
    assert_eq!(press_call["args"]["diff"], false);
    assert_eq!(press_call["args"]["expect_change"], false);
    assert_eq!(press_call["session_id"], "s_settle");
    let _ = server.close();
}

#[test]
fn tap_bounds_index_text_clear_and_from_file_reach_the_art_daemon() {
    let (dir, runtime, fake, log, pid_file) = setup("cli-parity");
    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();
    let base = json!({"request_id": "req_cli_parity", "session_id": "s_parity"});
    let launch = server.tool(
        "raydo_launch",
        json!({"base": base, "apk": dir.join("app.apk").display().to_string()}),
    );
    assert_eq!(launch["status"], "pass", "{launch}");

    let tap = server.tool(
        "raydo_tap",
        json!({
            "base": base,
            "text": "Continue",
            "index": 1,
            "bounds": "[0,60][100,120]"
        }),
    );
    assert_eq!(tap["status"], "pass", "{tap}");

    let bounds_only = server.tool(
        "raydo_tap",
        json!({"base": base, "bounds": "[0,60][100,120]"}),
    );
    assert_eq!(bounds_only["status"], "pass", "{bounds_only}");

    let clear = server.tool("raydo_text", json!({"base": base, "clear": true}));
    assert_eq!(clear["status"], "pass", "{clear}");

    let secret = dir.join("secret.txt");
    std::fs::write(&secret, "hunter2").unwrap();
    let from_file = server.tool(
        "raydo_text",
        json!({"base": base, "from_file": secret.display().to_string()}),
    );
    assert_eq!(from_file["status"], "pass", "{from_file}");
    assert!(
        !from_file.to_string().contains("hunter2"),
        "the reply must not echo the secret: {from_file}"
    );

    let calls = log_lines(&log);
    let tap_calls: Vec<&Value> = calls
        .iter()
        .filter(|line| line["kind"] == "call" && line["tool"] == "raydo_tap")
        .collect();
    assert_eq!(tap_calls.len(), 2, "{calls:?}");
    assert_eq!(tap_calls[0]["args"]["index"], 1, "{}", tap_calls[0]);
    assert_eq!(
        tap_calls[0]["args"]["bounds"],
        "[0,60][100,120]",
        "{}",
        tap_calls[0]
    );
    assert_eq!(
        tap_calls[1]["args"]["bounds"],
        "[0,60][100,120]",
        "{}",
        tap_calls[1]
    );
    assert!(tap_calls[1]["args"].get("text").is_none(), "{}", tap_calls[1]);
    let text_calls: Vec<&Value> = calls
        .iter()
        .filter(|line| line["kind"] == "call" && line["tool"] == "raydo_text")
        .collect();
    assert_eq!(text_calls.len(), 2, "{calls:?}");
    assert_eq!(text_calls[0]["args"]["clear"], true, "{}", text_calls[0]);
    assert_eq!(
        text_calls[1]["args"]["from_file"],
        secret.display().to_string(),
        "{}",
        text_calls[1]
    );
    let _ = server.close();
}

#[test]
fn raydo_net_addresses_a_cli_session_through_the_shared_daemon() {
    let (dir, runtime, fake, log, pid_file) = setup("shared-net");
    let shared_socket = runtime.join("session.sock");
    let shared_pid = dir.join("shared.pid");
    let mut shared = Command::new(&fake)
        .args([
            "serve",
            "--socket",
            shared_socket.to_str().unwrap(),
            "--engine",
            "art",
        ])
        .env("RAYDO_FAKE_LOG", &log)
        .env("RAYDO_FAKE_PID_FILE", &shared_pid)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shared fake daemon");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shared_socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(shared_socket.exists(), "shared daemon socket never appeared");

    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_SESSION_SOCKET", &shared_socket),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();
    let net = server.tool(
        "raydo_net",
        json!({"base": {"request_id": "req_shared_net", "session_id": "s_cli"}, "action": "status"}),
    );
    assert_eq!(net["status"], "pass", "{net}");
    let calls = log_lines(&log);
    let net_call = calls
        .iter()
        .find(|line| {
            line["kind"] == "call"
                && line["tool"] == "raydo_net"
                && line["socket"] == shared_socket.display().to_string()
        })
        .unwrap_or_else(|| panic!("raydo_net did not reach the shared daemon: {calls:?}"));
    assert_eq!(net_call["args"]["base"]["session_id"], "s_cli", "{net_call}");
    let _ = server.close();
    let _ = shared.kill();
    let _ = shared.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn raydo_net_prefers_the_private_daemon_before_the_shared_one() {
    let (dir, runtime, fake, private_log, pid_file) = setup("private-net-first");
    let shared_socket = runtime.join("session.sock");
    let shared_log = dir.join("shared.log");
    let shared_pid = dir.join("shared.pid");
    let mut shared = Command::new(&fake)
        .args([
            "serve",
            "--socket",
            shared_socket.to_str().unwrap(),
            "--engine",
            "art",
        ])
        .env("RAYDO_FAKE_LOG", &shared_log)
        .env("RAYDO_FAKE_PID_FILE", &shared_pid)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn shared fake daemon");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !shared_socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(shared_socket.exists(), "shared daemon socket never appeared");

    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_SESSION_SOCKET", &shared_socket),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &private_log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();
    let base = json!({"request_id": "req_private_net", "session_id": "s_cli"});
    let launch = server.tool(
        "raydo_launch",
        json!({"base": base, "apk": dir.join("app.apk").display().to_string()}),
    );
    assert_eq!(launch["status"], "pass", "{launch}");
    let net = server.tool(
        "raydo_net",
        json!({"base": base, "action": "status"}),
    );
    assert_eq!(net["status"], "pass", "{net}");
    let private_calls = log_lines(&private_log);
    assert!(
        private_calls.iter().any(|line| {
            line["kind"] == "call" && line["tool"] == "raydo_net"
        }),
        "raydo_net must try the private daemon first: {private_calls:?}"
    );
    let shared_calls = log_lines(&shared_log);
    assert!(
        !shared_calls.iter().any(|line| {
            line["kind"] == "call" && line["tool"] == "raydo_net"
        }),
        "the shared daemon must not answer when the private daemon has the session: {shared_calls:?}"
    );
    let _ = server.close();
    let _ = shared.kill();
    let _ = shared.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn default_session_ids_are_unique_per_server() {
    let mut ids = Vec::new();
    for name in ["unique-a", "unique-b"] {
        let (dir, runtime, fake, log, pid_file) = setup(name);
        let mut server = Server::spawn(&[
            ("RAYDO_BIN", &fake),
            ("XDG_RUNTIME_DIR", &runtime),
            ("RAYDO_ALLOWED_ROOTS", &dir),
            ("RAYDO_FAKE_LOG", &log),
            ("RAYDO_FAKE_PID_FILE", &pid_file),
        ]);
        server.initialize();
        let envelope = server.tool(
            "raydo_status",
            json!({"base": {"request_id": "req_default_id"}}),
        );
        let id = envelope["session_id"]
            .as_str()
            .unwrap_or_else(|| panic!("no session id: {envelope}"))
            .to_string();
        // SERVELEAK3: the default id is this server instance's own —
        // `mcp-<pid>-<random>` (SERVELEAK2/F3 folded into REL3a's per-process
        // id). The pid names the owning process; the random suffix keeps two
        // servers apart even inside one pid namespace. Assert both halves rather
        // than the old exact `mcp-<pid>`, and keep the cross-server uniqueness
        // check below.
        let suffix = id
            .strip_prefix(&format!("mcp-{}-{}", server.child.id(), ""))
            .unwrap_or_else(|| panic!("default id {id} does not name this server: {envelope}"))
            .to_string();
        assert!(
            !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_hexdigit()),
            "default id {id} must carry a per-instance random suffix: {envelope}"
        );
        ids.push(id);
        server.close();
    }
    assert_ne!(ids[0], ids[1], "two servers shared a default session id");
}

#[test]
fn verify_schema_advertises_engine_and_defaults_to_art() {
    let (dir, runtime, fake, log, pid_file) = setup("verify-engine");
    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();
    let list = server.request("tools/list", json!({}));
    let verify = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "raydo_verify")
        .expect("raydo_verify in tools/list");
    let engine = &verify["inputSchema"]["properties"]["engine"];
    assert_eq!(engine["default"], "art", "engine schema: {engine}");
    // schemars emits a named enum as a `$ref` plus a definition; resolve it so
    // the assertion is about the advertised values, not the schema shape.
    let reference = engine
        .get("$ref")
        .and_then(Value::as_str)
        .or_else(|| engine.pointer("/allOf/0/$ref").and_then(Value::as_str));
    let resolved = match reference {
        Some(reference) => {
            let name = reference.rsplit('/').next().expect("definition name");
            &verify["inputSchema"]["definitions"][name]
        }
        None => engine,
    };
    // schemars renders a unit-variant enum as `oneOf: [{enum:[..]}, ..]`.
    let mut variants: Vec<&str> = Vec::new();
    if let Some(values) = resolved["enum"].as_array() {
        variants.extend(values.iter().filter_map(Value::as_str));
    }
    for variant in resolved["oneOf"].as_array().into_iter().flatten() {
        variants.extend(
            variant["enum"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        );
    }
    assert!(
        !variants.is_empty(),
        "engine schema has no enum: {resolved}"
    );
    assert!(variants.contains(&"art"), "{variants:?}");
    assert!(variants.contains(&"rust-vm"), "{variants:?}");

    // No engine argument: the CLI is told `--engine art`, never its own
    // frozen-Rust-VM default.
    let envelope = server.tool(
        "raydo_verify",
        json!({
            "scenario": dir.join("s.yaml").display().to_string(),
            "artifacts": dir.join("artifacts").display().to_string(),
        }),
    );
    assert_eq!(envelope["fidelity"], "art-reference", "{envelope}");
    let lines = log_lines(&log);
    let verify_argv = lines
        .iter()
        .find(|line| line["kind"] == "argv" && line["argv"][0] == "verify")
        .unwrap_or_else(|| panic!("no `verify` ran: {lines:?}"));
    let argv: Vec<&str> = verify_argv["argv"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let index = argv
        .iter()
        .position(|a| *a == "--engine")
        .expect("--engine");
    assert_eq!(argv[index + 1], "art", "argv: {argv:?}");
    server.close();
}

#[test]
fn private_daemon_is_reaped_when_the_server_exits() {
    let (dir, runtime, fake, log, pid_file) = setup("reap");
    let mut server = Server::spawn(&[
        ("RAYDO_BIN", &fake),
        ("XDG_RUNTIME_DIR", &runtime),
        ("RAYDO_ALLOWED_ROOTS", &dir),
        ("RAYDO_FAKE_LOG", &log),
        ("RAYDO_FAKE_PID_FILE", &pid_file),
    ]);
    server.initialize();
    let envelope = server.tool("raydo_status", json!({"base": {"request_id": "req_reap"}}));
    assert_eq!(envelope["status"], "pass", "{envelope}");
    let daemon_pid: u32 = std::fs::read_to_string(&pid_file)
        .expect("daemon pid file")
        .trim()
        .parse()
        .expect("pid");
    assert!(pid_alive(daemon_pid), "daemon {daemon_pid} not running");
    let socket = log_lines(&log)
        .iter()
        .find_map(|line| line["socket"].as_str().map(PathBuf::from))
        .expect("socket path");

    let status = server.close();
    assert!(status.success(), "raydo-mcp exited with {status}");

    let deadline = Instant::now() + Duration::from_secs(20);
    while pid_alive(daemon_pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !pid_alive(daemon_pid),
        "private daemon {daemon_pid} outlived the MCP server"
    );
    assert!(
        !socket.exists(),
        "private socket {} was left behind",
        socket.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
