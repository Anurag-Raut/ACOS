mod common;

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

use common::{envelope_of, repo_root};
use serde_json::{json, Value};

fn server_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_raydo-mcp"))
}

fn prereqs_available() -> bool {
    let boot = raydo_test_support::have_fixture(".cache/boot/android-34/BOOTCLASSPATH");
    if raydo_test_support::require_prereq(boot, "record", "missing boot cache").is_none() {
        return false;
    }
    for rel in ["fixtures/build/apps/counter.apk"] {
        if raydo_test_support::require_prereq(
            raydo_test_support::have_fixture(rel),
            "record",
            &format!("missing fixture {rel}"),
        )
        .is_none()
        {
            return false;
        }
    }
    true
}

fn ffmpeg_in_path() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join("ffmpeg");
        std::fs::metadata(&candidate)
            .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
            .unwrap_or(false)
    })
}

struct ChildClient {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    artifacts: PathBuf,
}

impl ChildClient {
    fn spawn(extra_env: &[(String, OsString)]) -> ChildClient {
        let root = repo_root();
        let apk = common::require_fixture("fixtures/build/apps/counter.apk");
        let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let canonical_apk_dir = std::fs::canonicalize(&apk)
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| canonical_root.clone());
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let artifacts = root.join(".cache").join(format!(
            "record-mcp-artifacts-{}-{nonce}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&artifacts);
        let allowed = format!(
            "{}:{}:{}",
            root.display(),
            canonical_root.display(),
            canonical_apk_dir.display()
        );
        let mut command = Command::new(server_binary());
        command
            .env("RAYDO_BIN", common::raydo_bin())
            .env("RAYDO_ALLOWED_ROOTS", allowed)
            .env("RAYDO_ARTIFACTS_DIR", &artifacts)
            .env("RAYDO_MCP_QUIET", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (key, value) in extra_env {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn raydo-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        ChildClient {
            child,
            stdin: Some(stdin),
            stdout,
            artifacts,
        }
    }

    fn send(&mut self, value: &Value) {
        let line = serde_json::to_string(value).expect("serialize");
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{line}").expect("write");
        stdin.flush().expect("flush");
    }

    fn recv(&mut self) -> Value {
        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).expect("read");
        assert!(n > 0, "server closed stdout");
        serde_json::from_str(&line).expect("json response")
    }

    fn initialize(&mut self) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "record-test", "version": "0"},
            }
        }));
        let response = self.recv();
        assert_eq!(response["result"]["serverInfo"]["name"], "raydo-mcp");
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    }

    fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let value = self.recv();
            if value.get("id").and_then(Value::as_i64) == Some(id) {
                return value;
            }
        }
    }

    fn call(&mut self, id: i64, name: &str, args: Value) -> Value {
        let response = self.request(id, "tools/call", json!({"name": name, "arguments": args}));
        envelope_of(&response)
    }
}

impl Drop for ChildClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.artifacts);
    }
}

fn launch_counter(client: &mut ChildClient, session: &str) {
    let apk = common::fixture_path("fixtures/build/apps/counter.apk");
    let launch = client.call(
        10,
        "raydo_launch",
        json!({"apk": apk, "base": {"request_id": "r_launch", "session_id": session}}),
    );
    assert_eq!(
        launch["status"], "pass",
        "launch must reach first_frame: {launch}"
    );
    let observe = client.call(
        11,
        "raydo_observe_tree",
        json!({"base": {"request_id": "r_observe", "session_id": session}}),
    );
    assert_eq!(observe["status"], "pass", "observe_tree: {observe}");
}

fn read_manifest(path: &str) -> Value {
    let text = std::fs::read_to_string(path).expect("manifest readable");
    serde_json::from_str(&text).expect("manifest JSON")
}

#[test]
fn mcp_record_counter_mp4_manifest_and_apng() {
    if !prereqs_available() {
        return;
    }
    let has_ffmpeg = ffmpeg_in_path();
    let mut client = ChildClient::spawn(&[]);
    client.initialize();
    let tools = client.request(2, "tools/list", json!({}));
    let tools = tools["result"]["tools"].as_array().expect("tools");
    let record_tool = tools
        .iter()
        .find(|tool| tool["name"] == "raydo_record")
        .expect("raydo_record must be advertised");
    assert_eq!(record_tool["annotations"]["available"], true);
    let schema = record_tool["inputSchema"]["properties"]
        .as_object()
        .expect("schema properties");
    for name in [
        "action",
        "max_fps",
        "scale",
        "format",
        "max_duration_ms",
        "max_frames",
        "max_bytes",
        "session_id",
    ] {
        assert!(schema.contains_key(name), "raydo_record schema lacks {name}");
    }
    assert_eq!(schema["max_duration_ms"]["maximum"], 120000);
    assert_eq!(schema["max_frames"]["maximum"], 3600);
    assert_eq!(schema["max_bytes"]["maximum"], 268435456);

    let session = "s_record";
    launch_counter(&mut client, session);

    for (field, value) in [
        ("max_duration_ms", 120001),
        ("max_frames", 3601),
        ("max_bytes", 268435457),
    ] {
        let mut args = json!({
            "base": {"request_id": format!("r_over_{field}"), "session_id": session},
            "action": "start",
        });
        args[field] = json!(value);
        let over_cap = client.call(19, "raydo_record", args);
        assert_eq!(over_cap["ok"], false, "{field} over cap: {over_cap}");
        assert_eq!(over_cap["status"], "error", "{over_cap}");
        assert_eq!(over_cap["error"]["code"], "INVALID_ARGUMENT", "{over_cap}");
        assert!(
            over_cap["error"]["message"]
                .as_str()
                .unwrap_or("")
                .contains(field),
            "{over_cap}"
        );
    }

    let format = if has_ffmpeg { "mp4" } else { "frames" };
    let start = client.call(
        20,
        "raydo_record",
        json!({
            "base": {"request_id": "r_rec_start", "session_id": session},
            "action": "start",
            "max_fps": 10,
            "scale": 0.5,
            "format": format,
        }),
    );
    assert_eq!(start["status"], "pass", "record start: {start}");
    let recording_id = start["result"]["recording_id"]
        .as_str()
        .expect("recording_id")
        .to_string();
    assert_eq!(start["result"]["variable_frame_rate"], true);

    let second = client.call(
        21,
        "raydo_record",
        json!({
            "base": {"request_id": "r_rec_second", "session_id": session},
            "action": "start",
            "format": "frames",
        }),
    );
    assert_eq!(second["ok"], false, "second start must fail: {second}");
    assert_eq!(second["status"], "error", "second start: {second}");
    assert_eq!(second["error"]["code"], "INVALID_ARGUMENT");

    std::thread::sleep(Duration::from_millis(250));
    for tap in 0..3 {
        let response = client.call(
            30 + tap,
            "raydo_tap",
            json!({
                "base": {"request_id": format!("r_tap_{tap}"), "session_id": session},
                "id": "inc",
                "expect_change": true,
            }),
        );
        assert_eq!(response["status"], "pass", "tap {tap}: {response}");
        std::thread::sleep(Duration::from_millis(120));
    }
    std::thread::sleep(Duration::from_millis(250));

    let status = client.call(
        40,
        "raydo_record",
        json!({
            "base": {"request_id": "r_rec_status", "session_id": session},
            "action": "status",
        }),
    );
    assert_eq!(status["status"], "pass");
    assert_eq!(status["result"]["recording_id"], recording_id.as_str());
    assert_eq!(status["result"]["active"], true);
    assert!(status["result"]["frames"].as_u64().unwrap_or(0) > 0);

    let stop = client.call(
        41,
        "raydo_record",
        json!({
            "base": {"request_id": "r_rec_stop", "session_id": session},
            "action": "stop",
        }),
    );
    assert_eq!(stop["status"], "pass", "record stop: {stop}");
    let result = &stop["result"];
    let frames = result["frames"].as_u64().expect("frames");
    assert!(
        frames >= 4,
        "expected initial + 3 tapped states, got {frames} frames: {stop}"
    );
    assert!(
        result["dropped"].is_u64(),
        "dropped must be reported: {stop}"
    );
    assert!(result["duration_ms"].as_u64().unwrap_or(0) > 0);
    assert!(result["fps"].as_f64().is_some());
    assert_eq!(result["variable_frame_rate"], true);
    assert_eq!(result["stop_reason"], "stopped");
    let manifest_path = result["manifest_path"].as_str().expect("manifest_path");
    let frames_dir = result["frames_dir"].as_str().expect("frames_dir");
    let manifest = read_manifest(manifest_path);
    assert_eq!(manifest["frame_count"], frames);
    assert_eq!(manifest["variable_frame_rate"], true);
    let entries = manifest["frames"].as_array().expect("frames array");
    assert_eq!(entries.len() as u64, frames);
    let mut previous_seq = None;
    let mut previous_mono = None;
    let mut previous_wall = None;
    let mut distinct_images: BTreeSet<Vec<u8>> = BTreeSet::new();
    for entry in entries {
        let frame_seq = entry["frame_seq"].as_u64().expect("frame_seq");
        let monotonic = entry["monotonic_ms"].as_u64().expect("monotonic_ms");
        let wall = entry["wall_ms"].as_u64().expect("wall_ms");
        let width = entry["width"].as_u64().expect("width");
        let height = entry["height"].as_u64().expect("height");
        assert_eq!((width, height), (540, 1200));
        if let Some(previous) = previous_seq {
            assert!(frame_seq > previous, "frame_seq must strictly increase");
        }
        if let Some(previous) = previous_mono {
            assert!(monotonic >= previous, "monotonic_ms must be ordered");
        }
        if let Some(previous) = previous_wall {
            assert!(wall >= previous, "wall_ms must be ordered");
        }
        previous_seq = Some(frame_seq);
        previous_mono = Some(monotonic);
        previous_wall = Some(wall);
        let file = entry["file"].as_str().expect("frame file");
        let recording_dir = Path::new(frames_dir).parent().expect("recording dir");
        let bytes = std::fs::read(recording_dir.join(file)).expect("frame PNG");
        assert!(bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));
        distinct_images.insert(bytes);
    }
    assert!(
        distinct_images.len() >= 4,
        "expected at least one frame per visible state change, got {} distinct images",
        distinct_images.len()
    );
    let file_count = std::fs::read_dir(frames_dir)
        .expect("frames_dir")
        .filter_map(Result::ok)
        .count();
    assert_eq!(file_count as u64, frames);
    if has_ffmpeg {
        let mp4 = result["mp4_path"]
            .as_str()
            .expect("mp4_path when ffmpeg is present");
        let bytes = std::fs::read(mp4).expect("mp4 exists");
        assert!(bytes.len() > 1000, "mp4 has content: {} bytes", bytes.len());
        assert_eq!(&bytes[4..8], b"ftyp", "mp4 starts with an ftyp box");
    }

    let status_after = client.call(
        42,
        "raydo_record",
        json!({
            "base": {"request_id": "r_rec_status_after", "session_id": session},
            "action": "status",
        }),
    );
    assert_eq!(status_after["status"], "pass");
    assert_eq!(status_after["result"]["active"], false);

    let apng_start = client.call(
        50,
        "raydo_record",
        json!({
            "base": {"request_id": "r_apng_start", "session_id": session},
            "action": "start",
            "format": "apng",
            "max_fps": 10,
        }),
    );
    assert_eq!(apng_start["status"], "pass", "apng start: {apng_start}");
    std::thread::sleep(Duration::from_millis(150));
    let tap = client.call(
        51,
        "raydo_tap",
        json!({
            "base": {"request_id": "r_apng_tap", "session_id": session},
            "id": "inc",
            "expect_change": true,
        }),
    );
    assert_eq!(tap["status"], "pass");
    std::thread::sleep(Duration::from_millis(150));
    let apng_stop = client.call(
        52,
        "raydo_record",
        json!({
            "base": {"request_id": "r_apng_stop", "session_id": session},
            "action": "stop",
        }),
    );
    assert_eq!(apng_stop["status"], "pass", "apng stop: {apng_stop}");
    let apng = apng_stop["result"]["apng_path"]
        .as_str()
        .expect("apng_path");
    let apng_bytes = std::fs::read(apng).expect("apng exists");
    assert!(apng_bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));
    assert!(
        apng_bytes.windows(4).any(|window| window == b"acTL"),
        "APNG has acTL chunk"
    );
    assert!(
        apng_bytes.windows(4).any(|window| window == b"fcTL"),
        "APNG has fcTL chunk"
    );

    let limited_format = if has_ffmpeg { "mp4" } else { "frames" };
    let limited_start = client.call(
        55,
        "raydo_record",
        json!({
            "base": {"request_id": "r_limit_start", "session_id": session},
            "action": "start",
            "format": limited_format,
            "max_frames": 1,
        }),
    );
    assert_eq!(limited_start["status"], "pass", "{limited_start}");
    std::thread::sleep(Duration::from_millis(700));
    let limited_stop = client.call(
        56,
        "raydo_record",
        json!({
            "base": {"request_id": "r_limit_stop", "session_id": session},
            "action": "stop",
        }),
    );
    assert_eq!(limited_stop["status"], "pass", "{limited_stop}");
    assert_eq!(limited_stop["result"]["frames"], 1, "{limited_stop}");
    assert_eq!(
        limited_stop["result"]["stop_reason"], "max_frames",
        "{limited_stop}"
    );
    if has_ffmpeg {
        let mp4 = limited_stop["result"]["mp4_path"]
            .as_str()
            .expect("one-frame mp4_path");
        let bytes = std::fs::read(mp4).expect("one-frame mp4 exists");
        assert!(bytes.len() > 100, "one-frame mp4 has content");
        if let Ok(probe) = std::process::Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration",
                "-of",
                "default=nw=1:nk=1",
                mp4,
            ])
            .output()
        {
            if probe.status.success() {
                let duration: f64 = String::from_utf8_lossy(&probe.stdout)
                    .trim()
                    .parse()
                    .unwrap_or(0.0);
                assert!(duration > 0.0, "one-frame mp4 duration {duration}");
            }
        }
    }

    let destroy = client.call(
        60,
        "raydo_destroy",
        json!({"base": {"request_id": "r_destroy", "session_id": session}}),
    );
    assert_eq!(destroy["status"], "pass");
}

#[test]
fn mcp_record_destroy_during_mp4_encode_is_fast() {
    if !prereqs_available() {
        return;
    }
    let root = repo_root();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let fake_dir = root
        .join(".cache")
        .join(format!("record-fake-ffmpeg-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&fake_dir).expect("fake ffmpeg dir");
    let script = fake_dir.join("ffmpeg");
    std::fs::write(
        &script,
        r#"#!/bin/sh
printf '%s\n' "$$" > ffmpeg.pid
printf 'partial' > recording.mp4
: > started.flag
exec sleep 30
"#,
    )
    .expect("write fake ffmpeg");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake ffmpeg");
    let mut paths = vec![fake_dir.clone()];
    if let Some(original) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&original));
    }
    let path = std::env::join_paths(paths).expect("PATH");
    let mut client = ChildClient::spawn(&[("PATH".to_string(), path)]);
    client.initialize();
    let session = "s_destroy_encode";
    launch_counter(&mut client, session);
    let start = client.call(
        20,
        "raydo_record",
        json!({
            "base": {"request_id": "r_destroy_encode_start", "session_id": session},
            "action": "start",
            "format": "mp4",
            "max_frames": 1,
        }),
    );
    assert_eq!(start["status"], "pass", "{start}");
    let recording_dir = PathBuf::from(
        start["result"]["paths"]["dir"]
            .as_str()
            .expect("recording dir"),
    );
    let marker = recording_dir.join("started.flag");
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        marker.exists(),
        "fake ffmpeg did not start encoding in {}",
        recording_dir.display()
    );
    let started = std::time::Instant::now();
    let destroy = client.call(
        30,
        "raydo_destroy",
        json!({"base": {"request_id": "r_destroy_encode", "session_id": session}}),
    );
    let elapsed = started.elapsed();
    assert_eq!(destroy["status"], "pass", "{destroy}");
    assert!(
        elapsed < Duration::from_secs(3),
        "destroy during encode took {elapsed:?}"
    );
    assert!(
        !recording_dir.join("recording.mp4").exists(),
        "partial mp4 must be removed"
    );
    assert!(
        !recording_dir.join("concat.txt").exists(),
        "concat list must be removed"
    );
    let pid = std::fs::read_to_string(recording_dir.join("ffmpeg.pid"))
        .expect("ffmpeg pid file")
        .trim()
        .to_string();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while Path::new(&format!("/proc/{pid}")).exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "fake ffmpeg pid {pid} still alive"
    );
    drop(client);
    let _ = std::fs::remove_dir_all(&fake_dir);
}

fn path_without_ffmpeg(root: &Path) -> Option<OsString> {
    let path = std::env::var_os("PATH")?;
    let shadow = root
        .join(".cache")
        .join(format!("record-noffmpeg-bin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&shadow);
    let mut entries = Vec::new();
    let mut shadowed = false;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if dir.join("ffmpeg").exists() {
            if !shadowed {
                std::fs::create_dir_all(&shadow).ok()?;
                for entry in std::fs::read_dir(&dir).ok()?.flatten() {
                    if entry.file_name() == "ffmpeg" {
                        continue;
                    }
                    let target = shadow.join(entry.file_name());
                    if !target.exists() {
                        let _ = symlink(entry.path(), target);
                    }
                }
                shadowed = true;
            }
            entries.push(shadow.clone());
        } else {
            entries.push(dir);
        }
    }
    Some(std::env::join_paths(entries).ok()?)
}

#[test]
fn mcp_record_mp4_without_ffmpeg_is_refused() {
    if !prereqs_available() {
        return;
    }
    let root = repo_root();
    let Some(path) = path_without_ffmpeg(&root) else {
        return;
    };
    let mut client = ChildClient::spawn(&[("PATH".to_string(), path)]);
    client.initialize();
    let caps = client.call(1, "raydo_capabilities", json!({}));
    assert_eq!(caps["result"]["recording"]["available"], true);
    assert_eq!(caps["result"]["recording"]["mp4"]["available"], false);
    assert_eq!(
        caps["result"]["recording"]["formats"],
        json!(["frames", "apng"])
    );
    let session = "s_noffmpeg";
    launch_counter(&mut client, session);
    let refused = client.call(
        20,
        "raydo_record",
        json!({
            "base": {"request_id": "r_noffmpeg", "session_id": session},
            "action": "start",
            "format": "mp4",
        }),
    );
    assert_eq!(refused["status"], "unsupported", "{refused}");
    assert_eq!(refused["error"]["code"], "UNSUPPORTED_BACKEND");
    assert_eq!(refused["error"]["details"]["capability"], "ffmpeg");
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("ffmpeg"),
        "refusal must name ffmpeg: {refused}"
    );
    let start = client.call(
        21,
        "raydo_record",
        json!({
            "base": {"request_id": "r_frames_start", "session_id": session},
            "action": "start",
            "format": "frames",
        }),
    );
    assert_eq!(start["status"], "pass", "frames still work: {start}");
    let stop = client.call(
        22,
        "raydo_record",
        json!({
            "base": {"request_id": "r_frames_stop", "session_id": session},
            "action": "stop",
        }),
    );
    assert_eq!(stop["status"], "pass", "{stop}");
    let destroy = client.call(
        30,
        "raydo_destroy",
        json!({"base": {"request_id": "r_destroy", "session_id": session}}),
    );
    assert_eq!(destroy["status"], "pass");
    let shadow = root
        .join(".cache")
        .join(format!("record-noffmpeg-bin-{}", std::process::id()));
    drop(client);
    let _ = std::fs::remove_dir_all(shadow);
}
