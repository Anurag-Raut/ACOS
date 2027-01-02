use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

fn repo_root() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.to_path_buf())
}

#[test]
fn crash_button_scenario_fails_fast_in_wait_for_with_the_exception() {
    let root = repo_root();
    let Some(_) = raydo_test_support::require_art(&root, "crash_button_scenario_fails_fast_in_wait_for_with_the_exception") else {
        return;
    };
    let apk = root.join("fixtures/build/apps/crash-button.apk");
    if raydo_test_support::require_prereq(
        apk.is_file(),
        "crash_button_scenario_fails_fast_in_wait_for_with_the_exception",
        &format!(
            "missing {}; run `RAYDO_APP_ONLY=crash-button tools/build/build-apps.sh`",
            apk.display()
        ),
    )
    .is_none()
    {
        return;
    }
    let art = PathBuf::from(env!("CARGO_BIN_EXE_raydo"))
        .parent()
        .expect("raydo binary parent")
        .join("raydo-art");
    if raydo_test_support::require_prereq(
        art.is_file(),
        "crash_button_scenario_fails_fast_in_wait_for_with_the_exception",
        &format!("missing {}; build raydo-art first", art.display()),
    )
    .is_none()
    {
        return;
    }
    let dir = root
        .join(".cache")
        .join(format!("crash-button-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let artifacts = dir.join("artifacts");
    let output = Command::new(env!("CARGO_BIN_EXE_raydo"))
        .env("RAYDO_NO_DAEMON", "1")
        .env("RAYDO_ART_BIN", &art)
        .env("RAYDO_RUNTIME_DIR", dir.join("runtime"))
        .env_remove("RAYDO_SESSION_SOCKET")
        .env("RAYDO_CACHE_DIR", dir.join("cache"))
        .args([
            "verify",
            "--scenario",
            root.join("scenarios/crash-button.yaml").to_str().unwrap(),
            "--apk",
            apk.to_str().unwrap(),
            "--engine",
            "art",
            "--artifacts",
            artifacts.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run raydo verify");
    assert!(
        output.status.code() == Some(1),
        "crash scenario must exit non-zero: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::fs::read_to_string(artifacts.join("verdict.json")).unwrap_or_else(|error| {
        panic!(
            "verdict.json must exist: {error}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    let verdict: Value = serde_json::from_str(&text).expect("verdict.json is JSON");
    assert_eq!(verdict["verdict"], "crash", "{verdict:#}");
    let failure = &verdict["failure"];
    assert_eq!(failure["code"], "APP_CRASHED", "{verdict:#}");
    assert_eq!(failure["step_index"], 3, "{verdict:#}");
    assert_eq!(failure["error"]["class"], "app_crash", "{verdict:#}");
    let message = failure["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("IllegalStateException"), "{message}");
    assert!(message.contains("RAYDO_TEST_CRASH_BOOM"), "{message}");
    let crash = &failure["error"]["details"]["crash"];
    assert_eq!(crash["exception"], "java.lang.IllegalStateException");
    assert!(
        crash["stack"]
            .as_array()
            .is_some_and(|stack| !stack.is_empty()),
        "{crash:#}"
    );
    let steps = verdict["steps"].as_array().expect("steps");
    let failing = &steps[3];
    assert_eq!(failing["step"], "wait_for", "{failing:#}");
    assert_eq!(failing["status"], "crash", "{failing:#}");
    assert_eq!(failing["error"]["code"], "APP_CRASHED", "{failing:#}");
    let wall_ms = verdict["resources"]["wall_ms"].as_u64().unwrap_or(u64::MAX);
    assert!(wall_ms < 10_000, "crash wait_for must fail fast, took {wall_ms} ms");
    let wait_ms = failing["duration_ms"].as_u64().unwrap_or(u64::MAX);
    assert!(wait_ms < 5_000, "crash wait_for step took {wait_ms} ms");
    let _ = std::fs::remove_dir_all(&dir);
}
