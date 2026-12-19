use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

mod common;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn walk<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
    out.push(node);
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        for child in children {
            walk(child, out);
        }
    }
}

fn tree_nodes(value: &Value) -> Vec<&Value> {
    let mut out = Vec::new();
    if let Some(nodes) = value.get("nodes").and_then(Value::as_array) {
        for node in nodes {
            walk(node, &mut out);
        }
    }
    out
}

#[test]
#[ignore = "boots a real ART guest and Chromium; run under tools/art-runtime/run-exclusive.sh + tools/guard/guarded.sh"]
fn webview_page_nodes_carry_virtual_and_native_views_do_not() {
    let scenario = repo_root().join("scenarios/webview-probe.yaml");
    let apk = repo_root().join("fixtures/build/apps/webview-probe.apk");
    let provider = repo_root().join("fixtures/build/apps/webview-provider.apk");
    if !scenario.is_file() || !apk.is_file() || !provider.is_file() {
        eprintln!(
            "SKIP: missing {}/{}/{}",
            scenario.display(),
            apk.display(),
            provider.display()
        );
        return;
    }
    let dir = repo_root()
        .join(".cache")
        .join(format!("webview-virtual-tree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("runtime")).unwrap();
    std::fs::create_dir_all(dir.join("cache")).unwrap();
    let artifacts = dir.join("artifacts");
    let sockets = common::ShortSocketDir::new("wv-virtual");
    let art = std::env::var_os("ACOS_ART_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join(".cache/target/debug/acos-art"));
    let out = Command::new(env!("CARGO_BIN_EXE_acos"))
        .current_dir(repo_root())
        .arg("verify")
        .arg(&scenario)
        .arg("--engine")
        .arg("art")
        .arg("--artifacts")
        .arg(&artifacts)
        .arg("--keep-artifacts")
        .arg("all")
        .arg("--json")
        .env("ACOS_RUNTIME_DIR", dir.join("runtime"))
        .env("ACOS_CACHE_DIR", dir.join("cache"))
        .env("ACOS_SESSION_SOCKET", sockets.socket("session.sock"))
        .env("ACOS_ART_BIN", &art)
        .output()
        .expect("run acos verify");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let envelope: Value = serde_json::from_str(stdout.trim())
        .ok()
        .or_else(|| {
            stdout
                .lines()
                .find(|line| line.trim_start().starts_with('{'))
                .and_then(|line| serde_json::from_str(line).ok())
        })
        .unwrap_or_else(|| {
            panic!(
                "no envelope for webview-probe (status {:?})\nstdout:\n{stdout}\nstderr:\n{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            )
        });
    assert_eq!(envelope["status"], Value::String("pass".into()), "{envelope}");
    let mut page_nodes = 0usize;
    let mut native_nodes = 0usize;
    let mut non_webview_nodes = 0usize;
    let mut webview_hosts = 0usize;
    let tree_dir = artifacts.join("tree");
    for entry in std::fs::read_dir(&tree_dir).expect("tree artifacts") {
        let path = entry.expect("tree entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("read tree");
        let value: Value = serde_json::from_slice(&bytes).expect("parse tree");
        for node in tree_nodes(&value) {
            let text = node.get("text").and_then(Value::as_str).unwrap_or("");
            let class = node.get("class").and_then(Value::as_str).unwrap_or("");
            if class.ends_with("ProbeWebView") {
                assert_eq!(node.get("webview"), Some(&Value::Bool(true)), "{path:?}");
                webview_hosts += 1;
            }
            if text == "acos asset page" {
                assert_eq!(node.get("virtual"), Some(&Value::Bool(true)), "{path:?}");
                assert!(node.get("webview").is_none(), "{path:?}");
                page_nodes += 1;
            }
            if text.contains("WebView created:") {
                assert!(node.get("virtual").is_none(), "{path:?}");
                assert!(node.get("webview").is_none(), "{path:?}");
                native_nodes += 1;
            }
            if text == "non-WebView provider node" {
                assert!(node.get("virtual").is_none(), "{path:?}");
                assert!(node.get("webview").is_none(), "{path:?}");
                non_webview_nodes += 1;
            }
        }
    }
    assert!(webview_hosts > 0, "no WebView host node in webview trees");
    assert!(page_nodes > 0, "no page text node in webview trees");
    assert!(native_nodes > 0, "no native status node in webview trees");
    assert!(
        non_webview_nodes > 0,
        "no non-WebView provider node in webview trees"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
