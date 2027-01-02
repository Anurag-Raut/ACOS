//! Live JDWP proof for `raydo serve --adb` (W-JDWP).
//!
//! Starts `raydo serve --adb` on the private adb port 5153, installs the
//! debuggable `hello-views` fixture, and proves the stock debugger path:
//! `adb jdwp`, `track-jdwp`, `track-app`, `adb forward tcp:N jdwp:PID`, and
//! `jdb` setting a breakpoint, printing a variable, stepping, and resuming.
//! While stopped it also proves the request reports `STOPPED_BY_DEBUGGER`, and
//! the negative twin proves a non-debuggable build refuses JDWP and never loads
//! `libadbconnection`/`libjdwp`.

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

const ADB_PORT: &str = "5153";
const PACKAGE: &str = "dev.acos.fixtures.helloviews";
const ACTIVITY: &str = "dev.acos.fixtures.helloviews/.MainActivity";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn raydo() -> &'static str {
    env!("CARGO_BIN_EXE_raydo")
}

fn art_bin() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("RAYDO_ART_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    ["debug", "release"]
        .into_iter()
        .map(|profile| workspace().join(format!(".cache/target/{profile}/raydo-art")))
        .find(|path| path.is_file())
}

fn on_path(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
    })
}

fn adb(serial: &str, args: &[&str]) -> std::process::Output {
    Command::new("adb")
        .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
        .arg("-s")
        .arg(serial)
        .args(args)
        .output()
        .expect("run adb")
}

fn adb_text(serial: &str, args: &[&str]) -> String {
    let out = adb(serial, args);
    assert!(
        out.status.success(),
        "adb {args:?} failed: {}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind probe")
        .local_addr()
        .expect("probe addr")
        .port()
}

fn echo_round_trip(port: u16, line: &str) -> Option<String> {
    let mut client = TcpStream::connect(("127.0.0.1", port)).ok()?;
    client.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    client.write_all(format!("{line}\n").as_bytes()).ok()?;
    let mut reader = std::io::BufReader::new(client);
    let mut reply = String::new();
    reader.read_line(&mut reply).ok()?;
    Some(reply.trim().to_string())
}

fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    condition()
}

struct Serve {
    child: Child,
    serial: String,
    session_id: String,
    socket: PathBuf,
}

impl Drop for Serve {
    fn drop(&mut self) {
        unsafe {
            libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn short_socket_path() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let uid = Command::new("id")
                .arg("-u")
                .output()
                .ok()
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .map(|text| text.trim().to_string())
                .unwrap_or_else(|| "0".to_string());
            PathBuf::from(format!("/run/user/{uid}"))
        });
    let dir = runtime.join("raydo");
    let _ = std::fs::create_dir_all(&dir);
    dir.join(format!("w-jdwp-{}.sock", std::process::id()))
}

fn start_serve(dir: &Path, art: &Path) -> Serve {
    let socket = short_socket_path();
    let _ = std::fs::remove_file(&socket);
    let stderr_path = dir.join("serve.err");
    let stderr = std::fs::File::create(&stderr_path).expect("serve stderr file");
    let mut child = Command::new(raydo())
        .current_dir(workspace())
        .env("RAYDO_ART_BIN", art)
        .env("RAYDO_SESSION_SOCKET", &socket)
        .env("RAYDO_SESSION_IDLE_SECS", "60")
        .env("RAYDO_MCP_QUIET", "1")
        .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
        .args(["serve", "--adb", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("spawn raydo serve --adb");
    let stdout = child.stdout.take().expect("serve stdout");
    let mut reader = std::io::BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).expect("read serve banner");
    let banner: Value = serde_json::from_str(line.trim()).unwrap_or_else(|error| {
        let stderr = std::fs::read_to_string(dir.join("serve.err")).unwrap_or_default();
        panic!("serve banner is not JSON: {error}\nstdout: {line}\nstderr: {stderr}")
    });
    let device = &banner["adb_device"];
    assert_eq!(device["exposed"], true, "{banner}");
    let serial = device["serial"].as_str().expect("adb serial").to_string();
    let session_id = device["session_id"].as_str().expect("session id").to_string();
    let _ = Command::new("adb")
        .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
        .args(["start-server"])
        .output();
    assert!(
        wait_until(Duration::from_secs(10), || {
            let out = Command::new("adb")
                .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
                .args(["devices"])
                .output()
                .expect("adb devices");
            String::from_utf8_lossy(&out.stdout).contains(&serial)
        }),
        "adb server did not show device {serial}"
    );
    Serve { child, serial, session_id, socket }
}

fn read_accum(accum: &Arc<Mutex<String>>) -> String {
    accum.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn jdb_output(child: &mut Child) -> Arc<Mutex<String>> {
    let accum = Arc::new(Mutex::new(String::new()));
    for stream in [
        child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
        child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let accum = Arc::clone(&accum);
        std::thread::spawn(move || {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => accum
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_str(&String::from_utf8_lossy(&buf[..n])),
                }
            }
        });
    }
    accum
}

fn send_jdb(child: &mut Child, line: &str) {
    let stdin = child.stdin.as_mut().expect("jdb stdin");
    stdin.write_all(line.as_bytes()).expect("write jdb");
    stdin.write_all(b"\n").expect("write jdb newline");
    stdin.flush().expect("flush jdb");
}

fn wait_jdb(accum: &Arc<Mutex<String>>, needle: &str, timeout: Duration) -> bool {
    wait_until(timeout, || read_accum(accum).contains(needle))
}

fn finish_child(child: &mut Child, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if child.try_wait().expect("try_wait").is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn_tracker(serial: &str, service: &str) -> std::process::Output {
    let mut child = Command::new("adb")
        .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
        .args(["-s", serial, service])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn adb tracker");
    std::thread::sleep(Duration::from_millis(700));
    let _ = child.kill();
    child.wait_with_output().expect("collect tracker output")
}

fn build_release_apk(dir: &Path) -> Option<PathBuf> {
    let sdk = match std::env::var_os("ANDROID_HOME") {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(std::env::var_os("HOME")?).join("Android/Sdk"),
    };
    let bt = sdk.join("build-tools/35.0.0");
    let android_jar = sdk.join("platforms/android-34/android.jar");
    let keystore = workspace().join("fixtures/build/apps/debug.p12");
    let tools = ["aapt2", "d8", "zipalign", "apksigner"];
    if !android_jar.is_file()
        || !keystore.is_file()
        || !tools.iter().all(|tool| bt.join(tool).is_file())
    {
        return None;
    }
    let work = dir.join("release-build");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(work.join("gen")).ok()?;
    std::fs::create_dir_all(work.join("classes")).ok()?;
    std::fs::create_dir_all(work.join("dex")).ok()?;
    let manifest = std::fs::read_to_string(
        workspace().join("fixtures/apps/hello-views/AndroidManifest.xml"),
    )
    .ok()?
    .replace("android:debuggable=\"true\"", "android:debuggable=\"false\"");
    std::fs::write(work.join("AndroidManifest.xml"), manifest).ok()?;
    let run = |program: &Path, args: &[String]| -> bool {
        Command::new(program)
            .args(args)
            .current_dir(workspace())
            .status()
            .is_ok_and(|status| status.success())
    };
    let compiled = work.join("compiled.zip");
    if !run(
        &bt.join("aapt2"),
        &[
            "compile".into(),
            "--dir".into(),
            workspace().join("fixtures/apps/hello-views/res").display().to_string(),
            "-o".into(),
            compiled.display().to_string(),
        ],
    ) {
        return None;
    }
    let base = work.join("base.apk");
    if !run(
        &bt.join("aapt2"),
        &[
            "link".into(),
            "-o".into(),
            base.display().to_string(),
            "-I".into(),
            android_jar.display().to_string(),
            "--manifest".into(),
            work.join("AndroidManifest.xml").display().to_string(),
            "-R".into(),
            compiled.display().to_string(),
            "--java".into(),
            work.join("gen").display().to_string(),
            "--min-sdk-version".into(),
            "26".into(),
            "--target-sdk-version".into(),
            "34".into(),
            "--auto-add-overlay".into(),
        ],
    ) {
        return None;
    }
    let mut sources = Vec::new();
    for root in [workspace().join("fixtures/apps/hello-views/src"), work.join("gen")] {
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).ok()?.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("java") {
                    sources.push(path.display().to_string());
                }
            }
        }
    }
    let mut javac = vec![
        "--release".to_string(),
        "11".into(),
        "-encoding".into(),
        "UTF-8".into(),
        "-cp".into(),
        android_jar.display().to_string(),
        "-sourcepath".into(),
        workspace().join("crates/raydo-art/guest/java").display().to_string(),
        "-implicit:none".into(),
        "-d".into(),
        work.join("classes").display().to_string(),
    ];
    javac.extend(sources);
    if !run(Path::new("javac"), &javac) {
        return None;
    }
    let mut classes = Vec::new();
    let mut stack = vec![work.join("classes")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("class") {
                classes.push(path.display().to_string());
            }
        }
    }
    let mut d8 = vec![
        "--lib".to_string(),
        android_jar.display().to_string(),
        "--min-api".into(),
        "26".into(),
        "--output".into(),
        work.join("dex").display().to_string(),
    ];
    d8.extend(classes);
    if !run(&bt.join("d8"), &d8) {
        return None;
    }
    if !run(
        Path::new("python3"),
        &[
            workspace().join("tools/build/apk_append.py").display().to_string(),
            base.display().to_string(),
            work.join("dex/classes.dex").display().to_string(),
        ],
    ) {
        return None;
    }
    let aligned = work.join("aligned.apk");
    if !run(
        &bt.join("zipalign"),
        &[
            "-f".into(),
            "4".into(),
            base.display().to_string(),
            aligned.display().to_string(),
        ],
    ) {
        return None;
    }
    let out = dir.join("release-hello-views.apk");
    if !run(
        &bt.join("apksigner"),
        &[
            "sign".into(),
            "--ks".into(),
            keystore.display().to_string(),
            "--ks-pass".into(),
            "pass:android".into(),
            "--key-pass".into(),
            "pass:android".into(),
            "--ks-key-alias".into(),
            "androiddebugkey".into(),
            "--v1-signing-enabled".into(),
            "true".into(),
            "--v2-signing-enabled".into(),
            "true".into(),
            "--v3-signing-enabled".into(),
            "true".into(),
            "--out".into(),
            out.display().to_string(),
            aligned.display().to_string(),
        ],
    ) {
        return None;
    }
    out.is_file().then_some(out)
}

#[test]
fn jdb_breaks_prints_steps_resumes_and_release_build_is_refused() {
    let test = "jdb_breaks_prints_steps_resumes_and_release_build_is_refused";
    let apk = workspace().join("fixtures/build/apps/hello-views.apk");
    let Some(apk) = raydo_test_support::require_some(
        apk.is_file().then_some(apk),
        test,
        "fixtures/build/apps/hello-views.apk is missing (tools/build/build-apps.sh)",
    ) else {
        return;
    };
    let Some(art) = raydo_test_support::require_some(
        art_bin(),
        test,
        "raydo-art binary is missing (cargo build -p raydo-art or RAYDO_ART_BIN)",
    ) else {
        return;
    };
    let Some(()) = raydo_test_support::require_prereq(
        on_path("adb") && on_path("jdb"),
        test,
        "adb and jdb must be on PATH",
    ) else {
        return;
    };
    let Some(()) = raydo_test_support::require_prereq(
        workspace().join(".cache/boot/android-34/BOOTCLASSPATH").is_file(),
        test,
        "no boot cache (.cache/boot/android-34)",
    ) else {
        return;
    };

    let dir = workspace().join(format!(".cache/w-jdwp-tests/{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("test scratch dir");

    let serve = start_serve(&dir, &art);
    let serial = serve.serial.as_str();

    let install = adb(serial, &["install", "-r", apk.to_str().unwrap()]);
    assert!(
        install.status.success(),
        "install hello-views: {}\n{}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr)
    );
    let started = adb(serial, &["shell", "am", "start", "-W", "-n", ACTIVITY]);
    let started_text = String::from_utf8_lossy(&started.stdout);
    assert!(
        started.status.success()
            && started_text.contains("Complete")
            && started_text.contains("Status: ok")
            && started_text.contains("LaunchState: COLD")
            && started_text.contains("Activity: dev.acos.fixtures.helloviews/.MainActivity")
            && started_text.contains("TotalTime:"),
        "am start: {}\n{}",
        started_text,
        String::from_utf8_lossy(&started.stderr)
    );

    let pid = adb_text(serial, &["jdwp"]);
    assert!(!pid.is_empty(), "adb jdwp must list the debuggable guest");
    let pid = pid.lines().next().expect("one pid").to_string();
    assert!(pid.chars().all(|c| c.is_ascii_digit()), "pid line: {pid:?}");
    assert_eq!(adb_text(serial, &["shell", "pidof", PACKAGE]), pid);

    let track_jdwp = spawn_tracker(serial, "track-jdwp");
    let track_jdwp = String::from_utf8_lossy(&track_jdwp.stdout);
    let expected_prefix = format!("{:04x}", pid.len() + 1);
    assert!(
        track_jdwp.contains(&pid) && track_jdwp.starts_with(&expected_prefix),
        "track-jdwp must carry the 4-hex length-prefixed pid: {track_jdwp:?}"
    );
    let track_app = spawn_tracker(serial, "track-app");
    let track_app = String::from_utf8_lossy(&track_app.stdout);
    assert!(
        track_app.contains(&pid) && track_app.contains("debuggable: true"),
        "track-app must report the debuggable process: {track_app:?}"
    );

    let forward_port = 18700 + (pid.parse::<u32>().expect("pid number") % 200);
    let forward = format!("tcp:{forward_port}");
    let target = format!("jdwp:{pid}");
    let _ = adb(serial, &["forward", "--remove-all"]);
    let forwarded = adb(serial, &["forward", &forward, &target]);
    assert!(
        forwarded.status.success(),
        "adb forward: {}",
        String::from_utf8_lossy(&forwarded.stderr)
    );

    let mut jdb = Command::new("jdb")
        .args(["-attach", &format!("localhost:{forward_port}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jdb");
    let output = jdb_output(&mut jdb);
    assert!(
        wait_jdb(&output, "Initializing jdb", Duration::from_secs(10)),
        "jdb did not attach: {}",
        read_accum(&output)
    );
    send_jdb(&mut jdb, "stop in dev.acos.fixtures.helloviews.MainActivity$1.onClick");
    assert!(
        wait_jdb(&output, "Set breakpoint", Duration::from_secs(5)),
        "breakpoint not set: {}",
        read_accum(&output)
    );
    send_jdb(&mut jdb, "cont");
    std::thread::sleep(Duration::from_millis(300));
    let _ = adb(serial, &["shell", "input", "tap", "150", "550"]);
    assert!(
        wait_jdb(&output, "Breakpoint hit", Duration::from_secs(10)),
        "breakpoint not hit: {}",
        read_accum(&output)
    );

    let stopped = Command::new(raydo())
        .current_dir(workspace())
        .env("RAYDO_ART_BIN", &art)
        .env("RAYDO_SESSION_SOCKET", &serve.socket)
        .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
        .args([
            "session",
            "tap",
            "--session",
            &serve.session_id,
            "900",
            "1000",
            "--settle-timeout-ms",
            "1500",
            "--json",
        ])
        .output()
        .expect("run raydo session tap while stopped");
    let stopped_json: Value =
        serde_json::from_slice(&stopped.stdout).expect("stopped tap JSON");
    assert_eq!(
        stopped_json["error"]["code"], "STOPPED_BY_DEBUGGER",
        "{stopped_json:#}"
    );
    assert_eq!(stopped_json["status"], "blocked", "{stopped_json:#}");
    assert_eq!(
        stopped_json["error"]["details"]["stopped_by_debugger"], true,
        "{stopped_json:#}"
    );
    assert_eq!(
        stopped_json["error"]["message"],
        "a debugger is attached; the app did not answer; it may be stopped at a breakpoint",
        "{stopped_json:#}"
    );

    send_jdb(&mut jdb, "locals");
    std::thread::sleep(Duration::from_millis(400));
    send_jdb(&mut jdb, "print this$0.clicks");
    assert!(
        wait_jdb(&output, "this$0.clicks = 0", Duration::from_secs(5)),
        "variable print failed: {}",
        read_accum(&output)
    );
    send_jdb(&mut jdb, "next");
    assert!(
        wait_jdb(&output, "Step completed", Duration::from_secs(5)),
        "step failed: {}",
        read_accum(&output)
    );
    send_jdb(&mut jdb, "cont");
    std::thread::sleep(Duration::from_millis(500));
    // Negative twin: an attached debugger with a running app gives the normal
    // result, not STOPPED_BY_DEBUGGER.
    let running = Command::new(raydo())
        .current_dir(workspace())
        .env("RAYDO_ART_BIN", &art)
        .env("RAYDO_SESSION_SOCKET", &serve.socket)
        .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
        .args([
            "session",
            "observe",
            "--session",
            &serve.session_id,
            "--tree",
            "--settle-timeout-ms",
            "3000",
            "--json",
        ])
        .output()
        .expect("run raydo session observe while debugger attached and app running");
    let running_json: Value =
        serde_json::from_slice(&running.stdout).expect("running observe JSON");
    assert_eq!(running_json["status"], "pass", "{running_json:#}");
    assert_ne!(
        running_json["error"]["code"], "STOPPED_BY_DEBUGGER",
        "{running_json:#}"
    );
    send_jdb(&mut jdb, "quit");
    finish_child(&mut jdb, Duration::from_secs(5));
    let text = read_accum(&output);
    assert!(text.contains("Breakpoint hit"), "{text}");
    assert!(text.contains("this$0.clicks = 0"), "{text}");
    assert!(text.contains("Step completed"), "{text}");
    assert!(
        wait_until(Duration::from_secs(5), || {
            adb_text(serial, &["shell", "logcat", "-d", "-s", "RaydoFixture"])
                .contains("greet name=")
        }),
        "resumed onClick did not log: {}",
        adb_text(serial, &["shell", "logcat", "-d", "-s", "RaydoFixture"])
    );

    // `am start -D` on the running app: ActivityManager force-stops the app
    // for a debug start, and without `-W` the shell command returns at once
    // (the Studio order: read the result, then attach).
    let _ = adb(serial, &["shell", "logcat", "-c"]);
    let (tx, rx) = std::sync::mpsc::channel();
    let serial_owned = serial.to_string();
    std::thread::spawn(move || {
        let out = Command::new("adb")
            .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
            .args(["-s", &serial_owned, "shell", "am", "start", "-D", "-n", ACTIVITY])
            .output()
            .expect("run am start -D");
        let _ = tx.send(out);
    });
    let waited = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("am start -D without -W must return immediately");
    assert!(
        waited.status.success()
            && String::from_utf8_lossy(&waited.stdout).contains("Starting: Intent"),
        "am start -D without -W must print Starting and exit 0: {}{}",
        String::from_utf8_lossy(&waited.stdout),
        String::from_utf8_lossy(&waited.stderr)
    );
    assert!(
        wait_until(Duration::from_secs(15), || {
            let list = adb_text(serial, &["jdwp"]);
            list.lines().any(|p| !p.is_empty() && p != pid)
        }),
        "am start -D must expose the new waiting guest to adb jdwp: {}",
        adb_text(serial, &["jdwp"])
    );
    let list = adb_text(serial, &["jdwp"]);
    assert!(
        !list.lines().any(|p| p == pid),
        "am start -D must force-stop the running guest first: {list}"
    );
    let wait_pid = list.lines().next().expect("pid").to_string();
    assert_ne!(wait_pid, pid, "am start -D starts a fresh guest");
    let _ = adb(serial, &["forward", "--remove-all"]);
    let forwarded = adb(
        serial,
        &["forward", &format!("tcp:{forward_port}"), &format!("jdwp:{wait_pid}")],
    );
    assert!(forwarded.status.success(), "forward waiting guest");
    let attach = Command::new("jdb")
        .args(["-attach", &format!("localhost:{forward_port}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jdb for -D guest");
    let mut attach = attach;
    {
        let stdin = attach.stdin.as_mut().expect("jdb stdin");
        let _ = stdin.write_all(b"version\nquit\n");
    }
    let attach_out = attach.wait_with_output().expect("jdb -D output");
    assert!(
        String::from_utf8_lossy(&attach_out.stdout).contains("Java Debug Wire Protocol"),
        "jdb must attach to the -D guest: {}{}",
        String::from_utf8_lossy(&attach_out.stdout),
        String::from_utf8_lossy(&attach_out.stderr)
    );
    assert!(
        wait_until(Duration::from_secs(5), || {
            adb_text(serial, &["shell", "logcat", "-d", "-s", "RaydoFixture"])
                .contains("onCreate")
        }),
        "the -D guest must run onCreate after the debugger attaches"
    );

    // Negative twin: a non-debuggable build is refused and loads no JDWP code.
    let release = build_release_apk(&dir);
    let Some(release) = raydo_test_support::require_some(
        release,
        test,
        "Android SDK build-tools 35.0.0 and debug.p12 are needed to build the release twin",
    ) else {
        return;
    };
    let _ = adb(serial, &["shell", "am", "force-stop", PACKAGE]);
    let _ = adb(serial, &["uninstall", PACKAGE]);
    let install = adb(serial, &["install", "-r", release.to_str().unwrap()]);
    assert!(
        install.status.success(),
        "install release hello-views: {}\n{}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr)
    );
    let started = adb(serial, &["shell", "am", "start", "-W", "-n", ACTIVITY]);
    assert!(
        started.status.success() && String::from_utf8_lossy(&started.stdout).contains("Complete"),
        "am start release: {}\n{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    assert!(
        adb_text(serial, &["jdwp"]).is_empty(),
        "release build must not appear in adb jdwp"
    );
    let release_pid = adb_text(serial, &["shell", "pidof", PACKAGE]);
    assert!(!release_pid.is_empty(), "release guest must run");
    let maps = std::fs::read_to_string(format!("/proc/{release_pid}/maps")).unwrap_or_default();
    assert!(
        !maps.contains("libadbconnection") && !maps.contains("libjdwp"),
        "release build must not load JDWP libraries"
    );
    let _ = adb(serial, &["forward", "--remove-all"]);
    let release_port = forward_port + 1;
    let _ = adb(
        serial,
        &["forward", &format!("tcp:{release_port}"), &format!("jdwp:{release_pid}")],
    );
    let mut refused = Command::new("jdb")
        .args(["-attach", &format!("localhost:{release_port}")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jdb on release");
    {
        let stdin = refused.stdin.as_mut().expect("jdb stdin");
        let _ = stdin.write_all(b"version\nquit\n");
    }
    let refused_out = refused.wait_with_output().expect("jdb release output");
    let refused_text = format!(
        "{}{}",
        String::from_utf8_lossy(&refused_out.stdout),
        String::from_utf8_lossy(&refused_out.stderr)
    );
    assert!(
        !refused_text.contains("Java Debug Wire Protocol"),
        "release build must not answer JDWP: {refused_text}"
    );
    assert!(
        refused_text.contains("handshake failed") || !refused_out.status.success(),
        "release build attach must fail: {refused_text}"
    );

    // `am start` without `-W`: a later launch failure stays visible in logcat
    // and the next guest command gives the honest launch error.
    let broken = workspace().join("fixtures/build/apps/broken-crash.apk");
    let Some(broken) = raydo_test_support::require_some(
        broken.is_file().then_some(broken),
        test,
        "fixtures/build/apps/broken-crash.apk is missing (tools/build/build-negative-apps.sh)",
    ) else {
        return;
    };
    let _ = adb(serial, &["shell", "am", "force-stop", PACKAGE]);
    let _ = adb(serial, &["uninstall", PACKAGE]);
    let install = adb(serial, &["install", "-r", broken.to_str().unwrap()]);
    assert!(
        install.status.success(),
        "install broken-crash: {}\n{}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr)
    );
    let _ = adb(serial, &["shell", "logcat", "-c"]);
    let (tx, rx) = std::sync::mpsc::channel();
    let serial_owned = serial.to_string();
    std::thread::spawn(move || {
        let out = Command::new("adb")
            .env("ANDROID_ADB_SERVER_PORT", ADB_PORT)
            .args(["-s", &serial_owned, "shell", "am", "start", "-n", ACTIVITY])
            .output()
            .expect("run am start without -W");
        let _ = tx.send(out);
    });
    let started = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("am start without -W must return immediately");
    assert!(
        started.status.success()
            && String::from_utf8_lossy(&started.stdout).contains("Starting: Intent"),
        "am start without -W: {}{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    assert!(
        wait_until(Duration::from_secs(15), || {
            let log = adb_text(serial, &["shell", "logcat", "-d"]);
            log.contains("RAYDO_TEST_CRASH_BOOM") || log.contains("IllegalStateException")
        }),
        "logcat must show the failed background launch: {}",
        adb_text(serial, &["shell", "logcat", "-d"])
    );
    assert!(
        wait_until(Duration::from_secs(10), || {
            let out = adb(serial, &["shell", "pidof", PACKAGE]);
            !out.status.success()
                && String::from_utf8_lossy(&out.stderr).contains("Error: Activity not started")
        }),
        "the next command must give the honest launch error: {}",
        String::from_utf8_lossy(&adb(serial, &["shell", "pidof", PACKAGE]).stderr)
    );
    let log = adb_text(serial, &["shell", "logcat", "-d"]);
    assert!(
        log.contains("RAYDO_TEST_CRASH_BOOM") || log.contains("IllegalStateException"),
        "logcat must stay readable after the failure: {log}"
    );

    // `adb forward tcp:N tcp:M`: a Host connection reaches the guest's
    // ServerSocket inside the Session, and adb's --list/--remove/--remove-all
    // control the Host listener.
    let echo_apk = workspace().join("fixtures/build/apps/net-echo-server.apk");
    let Some(echo_apk) = raydo_test_support::require_some(
        echo_apk.is_file().then_some(echo_apk),
        test,
        "fixtures/build/apps/net-echo-server.apk is missing (tools/build/build-apps.sh)",
    ) else {
        return;
    };
    let install = adb(serial, &["install", "-r", echo_apk.to_str().unwrap()]);
    assert!(
        install.status.success(),
        "install net-echo-server: {}\n{}",
        String::from_utf8_lossy(&install.stdout),
        String::from_utf8_lossy(&install.stderr)
    );
    let started = adb(
        serial,
        &["shell", "am", "start", "-W", "-n", "dev.acos.fixtures.netechoserver/.MainActivity"],
    );
    assert!(
        started.status.success()
            && String::from_utf8_lossy(&started.stdout).contains("Complete"),
        "am start net-echo-server: {}\n{}",
        String::from_utf8_lossy(&started.stdout),
        String::from_utf8_lossy(&started.stderr)
    );
    let host_port = free_port();
    let spec = format!("tcp:{host_port}");
    let target = "tcp:19090";
    let forwarded = adb(serial, &["forward", &spec, target]);
    assert!(
        forwarded.status.success(),
        "adb forward: {}{}",
        String::from_utf8_lossy(&forwarded.stdout),
        String::from_utf8_lossy(&forwarded.stderr)
    );
    let listed = adb_text(serial, &["forward", "--list"]);
    assert!(listed.contains(&format!("{spec} {target}")), "forward --list: {listed}");
    assert!(
        wait_until(Duration::from_secs(30), || {
            echo_round_trip(host_port, "ping").as_deref() == Some("echo:ping")
        }),
        "forwarded port did not reach the guest ServerSocket: {:?}",
        echo_round_trip(host_port, "ping")
    );
    let removed = adb(serial, &["forward", "--remove", &spec]);
    assert!(
        removed.status.success(),
        "forward --remove: {}{}",
        String::from_utf8_lossy(&removed.stdout),
        String::from_utf8_lossy(&removed.stderr)
    );
    assert!(!adb_text(serial, &["forward", "--list"]).contains(&spec));
    assert!(
        TcpStream::connect(("127.0.0.1", host_port)).is_err(),
        "a removed forward must not listen on the Host"
    );
    let forwarded = adb(serial, &["forward", &spec, target]);
    assert!(forwarded.status.success(), "re-add forward");
    let removed = adb(serial, &["forward", "--remove-all"]);
    assert!(removed.status.success(), "forward --remove-all");
    assert!(adb_text(serial, &["forward", "--list"]).is_empty());

    // A forwarded port with no guest listener closes instead of reaching a
    // Host service: the device side only dials the guest's loopback.
    let closed_port = free_port();
    let forwarded = adb(serial, &["forward", &format!("tcp:{closed_port}"), "tcp:19091"]);
    assert!(forwarded.status.success(), "forward closed guest port");
    assert!(
        wait_until(Duration::from_secs(5), || {
            match TcpStream::connect(("127.0.0.1", closed_port)) {
                Ok(mut client) => {
                    let _ = client.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 128];
                    match client.read(&mut buf) {
                        Ok(0) | Err(_) => true,
                        Ok(n) => {
                            let text = String::from_utf8_lossy(&buf[..n]);
                            !text.contains("echo:")
                        }
                    }
                }
                Err(_) => false,
            }
        }),
        "a closed guest port must not reach a Host service"
    );
    let _ = adb(serial, &["forward", "--remove-all"]);
}
