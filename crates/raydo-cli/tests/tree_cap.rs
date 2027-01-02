use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

mod common;

use common::ShortSocketDir;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = repo_root().join(".cache").join(format!("tree-cap-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("runtime")).unwrap();
    std::fs::create_dir_all(dir.join("cache")).unwrap();
    std::fs::canonicalize(&dir).unwrap_or(dir)
}

struct Daemon {
    child: Child,
    socket: PathBuf,
    dir: PathBuf,
    sockets: ShortSocketDir,
}

impl Daemon {
    fn start(tag: &str) -> Daemon {
        let dir = scratch(tag);
        let sockets = ShortSocketDir::new(tag);
        let socket = sockets.socket("serve.sock");
        let child = Command::new(env!("CARGO_BIN_EXE_raydo"))
            .arg("serve")
            .arg("--socket")
            .arg(&socket)
            .arg("--idle-timeout")
            .arg("120")
            .env("RAYDO_RUNTIME_DIR", dir.join("runtime"))
            .env_remove("RAYDO_SESSION_SOCKET")
            .env("RAYDO_CACHE_DIR", dir.join("cache"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn raydo serve");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "serve socket never appeared");
            std::thread::sleep(Duration::from_millis(25));
        }
        Daemon {
            child,
            socket,
            dir,
            sockets,
        }
    }

    fn connect(&self) -> Conn {
        let stream = UnixStream::connect(&self.socket).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(240)))
            .unwrap();
        Conn {
            writer: stream.try_clone().unwrap(),
            reader: BufReader::new(stream),
            next: 0,
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = &self.sockets;
    }
}

struct Conn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

impl Conn {
    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.next += 1;
        let request = json!({"id": self.next, "tool": tool, "args": args});
        self.writer
            .write_all((request.to_string() + "\n").as_bytes())
            .unwrap();
        self.writer.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        let value: Value = serde_json::from_str(&line).expect("response is JSON");
        assert_eq!(value["id"], json!(self.next));
        value["envelope"].clone()
    }
}

fn node_count(nodes: &Value) -> usize {
    nodes
        .as_array()
        .map(|nodes| {
            nodes
                .iter()
                .map(|node| 1 + node_count(node.get("children").unwrap_or(&Value::Null)))
                .sum()
        })
        .unwrap_or(0)
}

#[test]
#[ignore = "boots a real ART guest; run under tools/guard/guarded.sh + run-exclusive.sh"]
fn tree_cap_max_nodes_returns_visible_text_nodes_and_preserves_full_tree() {
    let apk = repo_root().join("fixtures/build/apps/tree-cap.apk");
    if !apk.is_file() {
        raydo_test_support::require_prereq(
            false,
            "tree_cap_max_nodes_returns_visible_text_nodes_and_preserves_full_tree",
            "tree-cap.apk missing (build with RAYDO_APP_ONLY=tree-cap tools/build/build-apps.sh)",
        );
        return;
    }
    let daemon = Daemon::start("tree-cap");
    let mut conn = daemon.connect();
    let base = json!({"request_id": "tree-cap", "session_id": "s_tree_cap"});
    let launch = conn.call(
        "raydo_launch",
        json!({"base": base, "apk": apk.canonicalize().unwrap()}),
    );
    assert_eq!(launch["ok"], json!(true), "{launch:#?}");

    let one = conn.call(
        "raydo_observe_tree",
        json!({"base": base, "settle": "content", "max_nodes": 1}),
    );
    assert_eq!(one["ok"], json!(true), "{one:#?}");
    assert_eq!(one["result"]["node_count"], json!(1), "{one:#?}");
    assert_eq!(one["result"]["truncated"], json!(true));
    assert_eq!(one["result"]["tree_complete"], json!(false));
    assert_eq!(one["result"]["tree_truncated_by"], json!("max_nodes"));
    assert_eq!(
        one["result"]["tree"]["nodes"][0]["text"],
        json!("First visible"),
        "{one:#?}"
    );
    assert_eq!(one["result"]["tree"]["complete"], json!(false));
    assert_eq!(one["result"]["tree"]["truncated_by"], json!("max_nodes"));
    assert_eq!(one["result"]["tree"]["guest_truncated"], json!(false));
    assert_eq!(one["result"]["tree"]["max_nodes_truncated"], json!(true));
    let texts: Vec<&str> = one["result"]["tree"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str())
        .collect();
    assert_eq!(texts, vec!["First visible"]);
    assert!(!texts.contains(&"Second visible"));

    let combined = conn.call(
        "raydo_observe",
        json!({"base": base, "tree": true, "text": true, "settle": "content", "max_nodes": 1}),
    );
    assert_eq!(combined["ok"], json!(true), "{combined:#?}");
    assert_eq!(combined["result"]["node_count"], json!(1));
    assert_eq!(combined["result"]["tree_complete"], json!(false));
    assert_eq!(combined["result"]["tree_truncated_by"], json!("max_nodes"));
    assert_eq!(combined["result"]["text_node_count"], json!(1));
    assert_eq!(combined["result"]["text_next_cursor"], Value::Null);
    let text = combined["result"]["text"].as_str().unwrap();
    assert!(text.contains("First visible"), "{text}");
    assert!(!text.contains("Second visible"), "{text}");

    let two = conn.call(
        "raydo_observe_tree",
        json!({"base": base, "settle": "content", "max_nodes": 2}),
    );
    let texts: Vec<&str> = two["result"]["tree"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str())
        .collect();
    assert_eq!(texts, vec!["First visible", "Second visible"]);
    assert_eq!(two["result"]["tree_complete"], json!(false));

    let all = conn.call(
        "raydo_observe_tree",
        json!({"base": base, "settle": "content", "max_nodes": 2000}),
    );
    assert_eq!(all["result"]["tree_complete"], json!(true));
    assert_eq!(all["result"]["tree_truncated_by"], Value::Null);
    assert_eq!(all["result"]["truncated"], json!(false));
    let all_texts: Vec<&str> = all["result"]["tree"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|node| node["text"].as_str())
        .collect();
    assert_eq!(&all_texts[..3], &["First visible", "Second visible", "Third visible"]);
    let full_count = all["result"]["node_count"].as_u64().unwrap();
    assert!(full_count >= 3, "{all:#?}");

    let exact = conn.call(
        "raydo_observe_tree",
        json!({"base": base, "settle": "content", "max_nodes": full_count}),
    );
    assert_eq!(exact["result"]["node_count"], json!(full_count));
    assert_eq!(exact["result"]["tree_complete"], json!(true));
    assert_eq!(exact["result"]["tree_truncated_by"], Value::Null);
    assert_eq!(exact["result"]["truncated"], json!(false));

    let path = exact["result"]["tree_path"]
        .as_str()
        .expect("tree_path");
    let written: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(written["truncated"], json!(false));
    assert!(
        node_count(&written["nodes"]) > 100,
        "full tree artifact keeps the non-text views: {}",
        node_count(&written["nodes"])
    );

    let asserted = conn.call(
        "raydo_assert",
        json!({"base": base, "id": "second", "expect": "Second visible", "mode": "exact"}),
    );
    assert_eq!(asserted["ok"], json!(true), "{asserted:#?}");

    let destroy = conn.call("raydo_destroy", json!({"base": base}));
    assert_eq!(destroy["ok"], json!(true), "{destroy:#?}");
}
