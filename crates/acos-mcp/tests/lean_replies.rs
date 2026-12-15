mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use common::{envelope_of, is_error};
use serde_json::{json, Value};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn counter_apk() -> PathBuf {
    std::fs::canonicalize(common::require_fixture("fixtures/build/apps/counter.apk"))
        .unwrap_or_else(|_| common::require_fixture("fixtures/build/apps/counter.apk"))
}

fn refapp_apk() -> Option<PathBuf> {
    std::env::var_os("ACOS_REFAPP_APK")
        .map(PathBuf::from)
        .or_else(|| {
            Some(repo_root().join(".cache/refapp/refapp-dev-current-x86_64-release.apk"))
        })
        .and_then(|path| std::fs::canonicalize(&path).ok())
        .filter(|path| path.is_file())
}

struct ChildClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl ChildClient {
    fn spawn() -> ChildClient {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let artifacts = repo_root()
            .join(".cache/lean-replies-test")
            .join(format!("{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&artifacts).expect("create artifacts dir");
        let mut child = Command::new(env!("CARGO_BIN_EXE_acos-mcp"))
            .env("ACOS_BIN", common::acos_bin())
            .env("ACOS_ALLOWED_ROOTS", "/home/user")
            .env("ACOS_ARTIFACTS_DIR", &artifacts)
            .env("ACOS_MCP_QUIET", "1")
            .env_remove("ACOS_RUNTIME_DIR")
            .env_remove("ACOS_SESSION_SOCKET")
            .env_remove("ACOS_SESSION_DAEMON")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn acos-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        ChildClient {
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
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .expect("serialize");
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{line}").expect("write");
        stdin.flush().expect("flush");
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).expect("read");
            assert!(read > 0, "server closed stdout");
            let value: Value = serde_json::from_str(&line).expect("json response");
            if value.get("id").and_then(Value::as_i64) == Some(id) {
                return value;
            }
        }
    }

    fn init(&mut self) {
        self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "lean-replies", "version": "1"},
            }),
        );
        let stdin = self.stdin.as_mut().expect("stdin");
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .expect("initialized");
        stdin.flush().expect("flush");
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name": tool, "arguments": args}))
    }

    fn text_bytes(response: &Value) -> usize {
        response
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .map_or(0, str::len)
    }

    fn envelope(response: &Value) -> Value {
        envelope_of(response)
    }
}

impl Drop for ChildClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

fn tap_label(nodes: &[Value], wanted: &str) -> Option<Value> {
    for node in nodes {
        for field in ["text", "content_desc"] {
            if node.get(field).and_then(Value::as_str) == Some(wanted) {
                let mut selector = serde_json::Map::new();
                selector.insert(field.to_string(), json!(wanted));
                return Some(Value::Object(selector));
            }
        }
    }
    None
}

fn refapp_nodes(client: &mut ChildClient, session: &str) -> Vec<Value> {
    let mut nodes = Vec::new();
    let mut cursor = 0u64;
    loop {
        let response = client.call(
            "acos_observe_tree",
            json!({"session_id": session, "settle": "content", "cursor": cursor}),
        );
        let envelope = ChildClient::envelope(&response);
        let tree = &envelope["result"]["tree"];
        if let Some(page) = tree.get("nodes").and_then(Value::as_array) {
            nodes.extend(page.iter().cloned());
        }
        match tree.get("next_cursor").and_then(Value::as_u64) {
            Some(next) => cursor = next,
            None => return nodes,
        }
    }
}

#[test]
fn refapp_inspect_keeps_its_summary_and_full_result_path() {
    let Some(apk) = acos_test_support::require_some(
        refapp_apk(),
        "refapp_inspect_keeps_its_summary_and_full_result_path",
        "no RefApp x86_64 release APK (set ACOS_REFAPP_APK)",
    ) else {
        return;
    };
    let mut client = ChildClient::spawn();
    client.init();
    let response = client.call(
        "acos_inspect",
        json!({"apk": apk.display().to_string(), "base": {"request_id": "lean-inspect"}}),
    );
    assert!(!is_error(&response), "{response}");
    let envelope = ChildClient::envelope(&response);
    assert_eq!(envelope["status"], json!("pass"), "{envelope}");
    assert!(
        ChildClient::text_bytes(&response) < 4096,
        "capped inspect reply is {} bytes",
        ChildClient::text_bytes(&response)
    );
    let result = &envelope["result"];
    assert_eq!(result["reply_capped"], json!(true));
    assert!(result["package"].as_str().is_some());
    assert!(result["version"].as_str().is_some());
    assert!(result["activities_count"].as_u64().is_some());
    assert!(result["launcher_activity"].as_str().is_some());
    assert!(result["native_abis"].is_array());
    assert!(result["min_sdk"].as_u64().is_some());
    assert!(result["target_sdk"].as_u64().is_some());
    assert!(result["apk_size_bytes"].as_u64().is_some());
    let path = result["full_result_path"].as_str().expect("full_result_path");
    let full: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read full inspect result"))
            .expect("full inspect JSON");
    assert!(full["components"].is_object());
}

#[test]
#[ignore = "boots a real ART guest; run under tools/guard/guarded.sh + run-exclusive.sh"]
fn counter_replies_are_lean_and_the_opt_ins_restore_the_verbose_shape() {
    let apk = counter_apk();
    let mut client = ChildClient::spawn();
    client.init();
    let launch = client.call(
        "acos_launch",
        json!({
            "apk": apk.display().to_string(),
            "base": {"session_id": "lean-counter"},
            "settle": "fast",
        }),
    );
    let envelope = ChildClient::envelope(&launch);
    assert_eq!(envelope["status"], json!("pass"), "{envelope}");
    assert!(
        ChildClient::text_bytes(&launch) < 4096,
        "counter launch reply is {} bytes",
        ChildClient::text_bytes(&launch)
    );
    assert!(
        envelope["metrics"]["wall_ms"].as_u64().unwrap_or(0) > 0,
        "launch wall_ms must be measured: {envelope}"
    );
    assert!(envelope["result"]["modules"].is_array());
    assert!(envelope["result"]["modules_off"].is_number());
    assert!(envelope["result"]["modules_note"].is_string());

    let observe = client.call("acos_observe", json!({"session_id": "lean-counter"}));
    assert_eq!(ChildClient::envelope(&observe)["status"], json!("pass"));
    assert!(
        ChildClient::text_bytes(&observe) < 4096,
        "counter observe reply is {} bytes",
        ChildClient::text_bytes(&observe)
    );

    let tree = client.call("acos_observe_tree", json!({"session_id": "lean-counter"}));
    assert_eq!(ChildClient::envelope(&tree)["status"], json!("pass"));
    assert!(
        ChildClient::text_bytes(&tree) < 8192,
        "counter observe_tree reply is {} bytes",
        ChildClient::text_bytes(&tree)
    );
    assert_eq!(
        ChildClient::envelope(&tree)["result"]["tree"]["compact"],
        json!(true)
    );

    let tap = client.call("acos_tap", json!({"session_id": "lean-counter", "id": "inc"}));
    let tap_envelope = ChildClient::envelope(&tap);
    assert_eq!(tap_envelope["status"], json!("pass"), "{tap_envelope}");
    assert!(
        ChildClient::text_bytes(&tap) < 6144,
        "counter tap reply is {} bytes",
        ChildClient::text_bytes(&tap)
    );
    assert_eq!(tap_envelope["result"]["changes"]["screen_replaced"], json!(false));
    assert_eq!(tap_envelope["result"]["changes"]["counts"]["changed"], json!(1));

    let full = client.call(
        "acos_tap",
        json!({"session_id": "lean-counter", "id": "inc", "diff": "full"}),
    );
    let full_envelope = ChildClient::envelope(&full);
    assert!(
        full_envelope["result"]["changes"]["changed"].is_array(),
        "diff:\"full\" must return the complete lists: {full_envelope}"
    );
    assert!(
        full_envelope["result"]["changes"]["truncated"].is_boolean(),
        "diff:\"full\" carries the true-list truncation flag: {full_envelope}"
    );

    let off = client.call(
        "acos_tap",
        json!({"session_id": "lean-counter", "id": "inc", "diff": false}),
    );
    assert!(
        ChildClient::envelope(&off)["result"]
            .get("changes")
            .is_none(),
        "diff:false must omit changes"
    );

    let verbose = client.call(
        "acos_tap",
        json!({
            "session_id": "lean-counter",
            "id": "inc",
            "verbose": true,
            "diff": "full",
        }),
    );
    let verbose_envelope = ChildClient::envelope(&verbose);
    assert!(
        verbose_envelope["result"]["target"]["hit"]["node"]["visible_bounds"].is_string(),
        "verbose:true must keep the full target node: {verbose_envelope}"
    );
    assert!(
        verbose_envelope["result"]["settle"]["meaning"].is_string(),
        "verbose:true must keep the full settle block: {verbose_envelope}"
    );

    let bad = client.call(
        "acos_tap",
        json!({"session_id": "lean-counter", "id": "inc", "verbose": "yes"}),
    );
    assert!(is_error(&bad), "{bad}");
    assert_eq!(
        ChildClient::envelope(&bad)["error"]["code"],
        json!("INVALID_ARGUMENT")
    );

    let bad_diff = client.call(
        "acos_tap",
        json!({"session_id": "lean-counter", "id": "inc", "diff": "everything"}),
    );
    assert!(is_error(&bad_diff), "{bad_diff}");
    assert_eq!(
        ChildClient::envelope(&bad_diff)["error"]["code"],
        json!("INVALID_ARGUMENT")
    );

    let no_frame = client.call(
        "acos_observe",
        json!({"session_id": "lean-counter", "include_frame": false}),
    );
    let no_frame_envelope = ChildClient::envelope(&no_frame);
    assert!(
        no_frame_envelope["result"].get("frame").is_none(),
        "include_frame:false must omit frame: {no_frame_envelope}"
    );
    assert!(no_frame_envelope["result"].get("last_frame_seq").is_none());
    let with_frame = client.call("acos_observe", json!({"session_id": "lean-counter"}));
    assert!(ChildClient::envelope(&with_frame)["result"]["frame"].is_object());

    client.call("acos_destroy", json!({"session_id": "lean-counter"}));
}

#[test]
#[ignore = "boots a real ART guest; run under tools/guard/guarded.sh + run-exclusive.sh"]
fn refapp_settings_launch_observe_and_tap_replies_stay_below_the_budgets() {
    let Some(apk) = acos_test_support::require_some(
        refapp_apk(),
        "refapp_settings_launch_observe_and_tap_replies_stay_below_the_budgets",
        "no RefApp x86_64 release APK (set ACOS_REFAPP_APK)",
    ) else {
        return;
    };
    let mut client = ChildClient::spawn();
    client.init();
    let launch = client.call(
        "acos_launch",
        json!({
            "apk": apk.display().to_string(),
            "base": {"session_id": "lean-refapp"},
            "label": "lean-refapp",
            "settle": "content",
            "services": [{"id": "webview", "profile": "real"}],
            "animations": "off",
        }),
    );
    let envelope = ChildClient::envelope(&launch);
    assert_eq!(envelope["status"], json!("pass"), "{envelope}");
    assert!(
        ChildClient::text_bytes(&launch) < 8192,
        "RefApp launch reply is {} bytes",
        ChildClient::text_bytes(&launch)
    );

    for target in [
        "Set up RefApp",
        "Skip lookup mode setup",
        "Skip Anki setup",
        "Skip WaniKani setup and finish",
        "Settings",
    ] {
        let nodes = refapp_nodes(&mut client, "lean-refapp");
        let Some(selector) = tap_label(&nodes, target) else {
            panic!(
                "RefApp flow target {target:?} missing; screen labels: {:?}",
                nodes
                    .iter()
                    .map(|node| node
                        .get("text")
                        .or_else(|| node.get("content_desc"))
                        .and_then(Value::as_str)
                        .unwrap_or(""))
                    .collect::<Vec<_>>()
            );
        };
        let mut args = selector;
        args["session_id"] = json!("lean-refapp");
        args["settle"] = json!("content");
        let tap = client.call("acos_tap", args);
        let tap_envelope = ChildClient::envelope(&tap);
        assert_eq!(tap_envelope["status"], json!("pass"), "{tap_envelope}");
        assert!(
            ChildClient::text_bytes(&tap) < 6144,
            "tap {target:?} reply is {} bytes",
            ChildClient::text_bytes(&tap)
        );
        assert_eq!(
            tap_envelope["result"]["changes"]["screen_replaced"],
            json!(true),
            "tap {target:?} is a screen transition: {tap_envelope}"
        );
    }

    let tree = client.call(
        "acos_observe_tree",
        json!({"session_id": "lean-refapp", "settle": "content"}),
    );
    let tree_envelope = ChildClient::envelope(&tree);
    assert_eq!(tree_envelope["status"], json!("pass"), "{tree_envelope}");
    assert!(
        ChildClient::text_bytes(&tree) < 20 * 1024,
        "RefApp Settings observe_tree reply is {} bytes",
        ChildClient::text_bytes(&tree)
    );

    let observe = client.call("acos_observe", json!({"session_id": "lean-refapp"}));
    assert_eq!(ChildClient::envelope(&observe)["status"], json!("pass"));
    assert!(
        ChildClient::text_bytes(&observe) < 4096,
        "RefApp Settings observe reply is {} bytes",
        ChildClient::text_bytes(&observe)
    );

    let nodes = refapp_nodes(&mut client, "lean-refapp");
    let selector = tap_label(&nodes, "Appearance").expect("Appearance row");
    let mut args = selector;
    args["session_id"] = json!("lean-refapp");
    args["settle"] = json!("content");
    let tap = client.call("acos_tap", args);
    let tap_envelope = ChildClient::envelope(&tap);
    assert_eq!(tap_envelope["status"], json!("pass"), "{tap_envelope}");
    assert!(
        ChildClient::text_bytes(&tap) < 6144,
        "Settings -> Appearance tap reply is {} bytes",
        ChildClient::text_bytes(&tap)
    );
    assert_eq!(
        tap_envelope["result"]["changes"]["screen_replaced"],
        json!(true)
    );

    client.call("acos_destroy", json!({"session_id": "lean-refapp"}));
}
