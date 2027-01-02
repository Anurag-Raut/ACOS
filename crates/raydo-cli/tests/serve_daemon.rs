//! End-to-end test for the `raydo serve` session daemon (F-08).
//!
//! Starts the daemon through `raydo launch --keep` (which auto-starts `raydo
//! serve`), then drives the *same* live session from separate `raydo session …`
//! processes, and finally asserts the daemon exits on its idle timeout once the
//! last session is destroyed.
//!
//! The fixture is `native-hello` with `--native`: it is the app that "works
//! today" (it reaches `first_frame`), so `observe` reads a real frame and the
//! native confined-child path is exercised end to end. The test skips loudly if
//! the fixture APK or the boot-classpath cache is absent.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn raydo() -> &'static str {
    env!("CARGO_BIN_EXE_raydo")
}

fn fixture() -> Option<PathBuf> {
    let apk = repo_root().join("fixtures/build/apps/native-hello.apk");
    apk.is_file().then_some(apk)
}

fn boot_available() -> bool {
    repo_root()
        .join(".cache/boot/android-34/BOOTCLASSPATH")
        .is_file()
}

fn runtime_dir() -> PathBuf {
    std::env::temp_dir().join(format!("raydo-w91a-serve-{}", std::process::id()))
}

fn run(args: &[&str]) -> Output {
    let mut command = Command::new(raydo());
    command
        .current_dir(repo_root())
        .env("RAYDO_RUNTIME_DIR", runtime_dir())
        // The suite may export RAYDO_SESSION_SOCKET; it wins over the runtime
        // dir, so this test must not inherit it.
        .env_remove("RAYDO_SESSION_SOCKET")
        .env("RAYDO_SESSION_IDLE_SECS", "2")
        .env("RAYDO_MCP_QUIET", "1")
        .args(args);
    command.output().expect("run raydo")
}

fn parse_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or_else(|e| {
        panic!(
            "stdout should be valid JSON: {e}\n{}",
            String::from_utf8_lossy(bytes)
        )
    })
}

#[test]
fn daemon_holds_a_native_session_across_cli_invocations_and_idles_out() {
    if raydo_test_support::require_prereq(boot_available(), "daemon_holds_a_native_session_across_cli_invocations_and_idles_out", "no boot cache").is_none() {
        return;
    }
    let Some(apk) = raydo_test_support::require_some(fixture(), "daemon_holds_a_native_session_across_cli_invocations_and_idles_out", "native-hello.apk missing") else {
        return;
    };
    let dir = runtime_dir();
    let _ = std::fs::remove_dir_all(&dir);
    let socket = dir.join("session.sock");

    // 1. Launch through the daemon (`--keep` auto-starts `raydo serve`).
    let launch = run(&[
        "launch",
        apk.to_str().unwrap(),
        "--native",
        "--engine",
        "rust-vm",
        "--keep",
        "--json",
        "--timeout",
        "240",
    ]);
    let launch_json = parse_json(&launch.stdout);
    if launch_json["error"].is_object() && launch_json["error"]["code"] == "CONFINEMENT_UNAVAILABLE"
    {
        raydo_test_support::require_prereq(false, "daemon_holds_a_native_session_across_cli_invocations_and_idles_out", &format!("confinement unavailable on this host: {launch_json:#?}"));
        return;
    }
    let first_frame_ok = launch_json["result"]["stages"]
        .as_array()
        .and_then(|stages| stages.iter().find(|s| s["stage"] == "first_frame"))
        .map(|s| s["status"] == "ok")
        .unwrap_or(false);
    assert!(
        first_frame_ok,
        "native-hello must publish a frame through the daemon: {launch_json:#?}"
    );
    assert!(
        socket.exists(),
        "the daemon socket {} must exist after --keep",
        socket.display()
    );
    // The runtime dir is private.
    let mode = std::fs::metadata(&dir).unwrap().permissions();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(mode.mode() & 0o777, 0o700, "runtime dir must be 0700");

    // 2. A separate process lists the daemon's sessions.
    let list = run(&["session", "list", "--json"]);
    assert!(list.status.success(), "session list: {list:?}");
    let list_json = parse_json(&list.stdout);
    assert_eq!(list_json["status"], "pass", "{list_json:#?}");
    let sessions = list_json["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "one session expected: {list_json:#?}");
    assert_eq!(sessions[0]["session_id"], "s_cli");
    assert_eq!(sessions[0]["native"], true);
    assert_eq!(sessions[0]["launched"], true);

    // 3. A separate process observes the same live frame.
    let observe = run(&["session", "observe", "--json"]);
    let observe_json = parse_json(&observe.stdout);
    assert_eq!(observe_json["status"], "pass", "{observe_json:#?}");
    // The renderer keeps presenting while the session is live, so an absolute
    // `published_frames` is not stable. Pin the launch frame instead (the
    // ladder above requires `first_frame` to be ok) and assert a *delta* across
    // two samples: the counter must never go backwards and the first sample
    // must already carry the launch frame. Pre-hardening this test asserted a
    // bare `>= 1`, which could not distinguish the launch frame from leakage.
    let before = observe_json["result"]["published_frames"]
        .as_u64()
        .unwrap_or(0);
    assert!(
        before >= 1,
        "the daemon observe must see at least the launch frame: {observe_json:#?}"
    );
    let again = run(&["session", "observe", "--json"]);
    let again_json = parse_json(&again.stdout);
    assert_eq!(again_json["status"], "pass", "{again_json:#?}");
    let after = again_json["result"]["published_frames"]
        .as_u64()
        .unwrap_or(0);
    assert!(
        after >= before,
        "published_frames must be monotonic ({before} -> {after}): {again_json:#?}"
    );
    assert!(
        observe_json["result"]["frame"]["width"]
            .as_u64()
            .unwrap_or(0)
            > 0,
        "the daemon must serve the child's frame: {observe_json:#?}"
    );

    // 4. Reset, then destroy the session from separate processes.
    let reset = run(&["session", "reset", "--json"]);
    let reset_json = parse_json(&reset.stdout);
    assert_eq!(reset_json["status"], "pass", "{reset_json:#?}");
    assert_eq!(reset_json["result"]["state_reset"], true);

    let destroy = run(&["session", "destroy", "--json"]);
    let destroy_json = parse_json(&destroy.stdout);
    assert_eq!(destroy_json["status"], "pass", "{destroy_json:#?}");
    assert_eq!(destroy_json["result"]["destroyed"], true);

    // 5. With no sessions left, the daemon exits on its 2s idle timeout.
    let deadline = Instant::now() + Duration::from_secs(30);
    while socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        !socket.exists(),
        "daemon must exit on idle and remove {}",
        socket.display()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
