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

fn raydo_bin() -> &'static str {
    env!("CARGO_BIN_EXE_raydo")
}

fn scratch(tag: &str) -> PathBuf {
    let dir = repo_root()
        .join(".cache")
        .join(format!("modal-forward-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("runtime")).unwrap();
    std::fs::create_dir_all(dir.join("cache")).unwrap();
    std::fs::create_dir_all(dir.join("viewreg")).unwrap();
    dir
}

struct Daemon {
    child: Child,
    socket: PathBuf,
    dir: PathBuf,
    _sockets: ShortSocketDir,
}

impl Daemon {
    fn start(tag: &str) -> Self {
        let dir = scratch(tag);
        let sockets = ShortSocketDir::new(tag);
        let socket = sockets.socket("serve.sock");
        let mut cmd = Command::new(raydo_bin());
        cmd.arg("serve")
            .arg("--socket")
            .arg(&socket)
            .arg("--idle-timeout")
            .arg("180")
            .env("RAYDO_RUNTIME_DIR", dir.join("runtime"))
            .env("RAYDO_CACHE_DIR", dir.join("cache"))
            .env("RAYDO_VIEW_REGISTRY_DIR", dir.join("viewreg"))
            .env_remove("RAYDO_SESSION_SOCKET")
            .stdout(Stdio::null())
            .stderr(Stdio::from(
                std::fs::File::create(dir.join("serve.err")).unwrap(),
            ));
        let art_bin = std::env::var_os("RAYDO_ART_BIN")
            .map(PathBuf::from)
            .or_else(|| {
                let sibling = Path::new(raydo_bin()).with_file_name("raydo-art");
                sibling.is_file().then_some(sibling)
            })
            .unwrap_or_else(|| {
                panic!(
                    "raydo-art not found: build it with `cargo build -p raydo-art --bin raydo-art` \
                     next to raydo, or set RAYDO_ART_BIN"
                )
            });
        cmd.env("RAYDO_ART_BIN", art_bin);
        let child = cmd.spawn().expect("spawn raydo serve");
        let deadline = Instant::now() + Duration::from_secs(20);
        while !socket.exists() {
            assert!(
                Instant::now() < deadline,
                "serve socket {} never appeared",
                socket.display()
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        Self {
            child,
            socket,
            dir,
            _sockets: sockets,
        }
    }

    fn connect(&self) -> Conn {
        Conn::new(&self.socket)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Conn {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next: u64,
}

impl Conn {
    fn new(path: &Path) -> Self {
        let stream = UnixStream::connect(path).expect("connect to serve socket");
        stream
            .set_read_timeout(Some(Duration::from_secs(240)))
            .unwrap();
        Self {
            writer: stream.try_clone().unwrap(),
            reader: BufReader::new(stream),
            next: 0,
        }
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.next += 1;
        let req = json!({ "id": self.next, "tool": tool, "args": args });
        self.writer
            .write_all((req.to_string() + "\n").as_bytes())
            .unwrap();
        self.writer.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        let resp: Value = serde_json::from_str(&line).expect("response JSON");
        assert_eq!(resp["id"], json!(self.next));
        resp["envelope"].clone()
    }
}

#[test]
#[ignore = "boots a real ART guest; run under run-exclusive.sh + guarded.sh"]
fn forwarded_dialog_children_appear_once_under_dialog_window() {
    let apk = repo_root()
        .join("fixtures/build/apps/modal-forward.apk")
        .canonicalize()
        .expect("modal-forward.apk fixture");
    let daemon = Daemon::start("modal-forward");
    let mut conn = daemon.connect();
    let b = json!({"request_id": "modal-forward", "session_id": "s_modal_forward"});

    let launch = conn.call(
        "raydo_launch",
        json!({
            "base": b,
            "apk": apk,
            "animations": "off",
            "settle": "content",
        }),
    );
    assert_eq!(launch["ok"], json!(true), "launch failed: {launch:#?}");
    let initial = conn.call(
        "raydo_observe_tree",
        json!({"base": b, "settle": "content", "max_nodes": 2000}),
    );
    let initial_nodes = initial
        .pointer("/result/tree/nodes")
        .and_then(Value::as_array)
        .expect("initial tree nodes");
    assert!(
        initial_nodes
            .iter()
            .any(|n| n["text"] == json!("Wrapped label") && n["window"] == json!("main")),
        "same-window wrapper child missing: {initial:#?}"
    );

    let opened = conn.call(
        "raydo_tap",
        json!({"base": b, "id": "show", "settle": "content"}),
    );
    assert_eq!(opened["ok"], json!(true), "open failed: {opened:#?}");

    let deadline = Instant::now() + Duration::from_secs(15);
    let tree = loop {
        let tree = conn.call(
            "raydo_observe_tree",
            json!({"base": b, "settle": "content", "max_nodes": 2000}),
        );
        if tree["ok"] == json!(true)
            && tree
                .pointer("/result/tree/nodes")
                .and_then(Value::as_array)
                .is_some_and(|nodes| nodes.iter().any(|n| n["text"] == json!("Close")))
        {
            break tree;
        }
        assert!(
            Instant::now() < deadline,
            "dialog Close node never appeared: {tree:#?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };

    let nodes = tree
        .pointer("/result/tree/nodes")
        .and_then(Value::as_array)
        .expect("tree nodes");
    let closes: Vec<&Value> = nodes
        .iter()
        .filter(|n| n["text"] == json!("Close"))
        .collect();
    assert_eq!(
        closes.len(),
        1,
        "expected exactly one Close node in the probed tree: {tree:#?}"
    );
    let close_window = closes[0]["window"].as_str().expect("Close window label");
    assert_ne!(
        close_window, "main",
        "Close must not be under main: {tree:#?}"
    );
    let main_dialog: Vec<&Value> = nodes
        .iter()
        .filter(|n| {
            n["window"] == json!("main")
                && (n["text"] == json!("Close") || n["text"] == json!("Modal body"))
        })
        .collect();
    assert!(
        main_dialog.is_empty(),
        "dialog nodes must not appear under main: {main_dialog:#?}\n{tree:#?}"
    );
    let body: Vec<&Value> = nodes
        .iter()
        .filter(|n| n["text"] == json!("Modal body"))
        .collect();
    assert_eq!(body.len(), 1, "expected one Modal body node: {tree:#?}");
    assert_eq!(body[0]["window"], json!(close_window));

    let tapped = conn.call(
        "raydo_tap",
        json!({"base": b, "text": "Close", "settle": "content"}),
    );
    assert_eq!(tapped["ok"], json!(true), "tap failed: {tapped:#?}");
    assert_eq!(tapped["result"]["target"]["node"]["text"], json!("Close"));
    assert_eq!(
        tapped["result"]["target"]["node"]["window"],
        json!(close_window)
    );

    let after = conn.call(
        "raydo_observe_tree",
        json!({"base": b, "settle": "content", "max_nodes": 2000}),
    );
    let after_nodes = after
        .pointer("/result/tree/nodes")
        .and_then(Value::as_array)
        .expect("after nodes");
    assert!(
        after_nodes.iter().any(|n| n["text"] == json!("Closed")),
        "the modal button must update the app status: {after:#?}"
    );

    let destroy = conn.call("raydo_destroy", json!({"base": b}));
    assert_eq!(destroy["ok"], json!(true), "{destroy:#?}");
}
