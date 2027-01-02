//! Boot image `VarHandle` code must survive a concurrent GC mark.
//!
//! Stock x86_64 `dex2oat64` breaks the read barrier return jump in the boot image
//! code of `AtomicLongArray` and `AtomicIntegerArray` (see `src/oat_repair.rs`).
//! The guest program keeps many of these arrays gray while it uses them, so a
//! boot image without the repair crashes in each run.

use std::path::{Path, PathBuf};
use std::process::Command;

fn d8() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("D8") {
        return Some(PathBuf::from(path));
    }
    let sdk = std::env::var_os("ANDROID_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join("Android/Sdk")))?;
    let mut tools: Vec<PathBuf> = std::fs::read_dir(sdk.join("build-tools"))
        .ok()?
        .flatten()
        .map(|entry| entry.path().join("d8"))
        .filter(|path| path.is_file())
        .collect();
    tools.sort();
    tools.pop()
}

fn run(command: &mut Command) -> String {
    let output = command.output().expect("spawn the command");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{command:?} failed\n{text}");
    text
}

#[test]
fn atomic_arrays_survive_a_concurrent_mark() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo = crate_dir.join("../..").canonicalize().unwrap();
    if raydo_test_support::require_art(&repo, "varhandle gc test").is_none() {
        return;
    }
    let d8 = d8();
    if raydo_test_support::require_prereq(
        d8.is_some(),
        "varhandle gc test",
        "no d8 (Android build-tools) on this Host",
    )
    .is_none()
    {
        return;
    }
    let scratch = raydo_test_support::short_scratch_root(
        "RAYDO_VARHANDLE_TEST_DIR",
        &[repo.join(".cache/vh-tests")],
        "raydo-varhandle-tests",
    )
    .join(std::process::id().to_string());
    let classes = scratch.join("classes");
    let image = scratch.join("img");
    std::fs::create_dir_all(&classes).unwrap();
    run(Command::new("javac")
        .args(["--release", "11", "-d"])
        .arg(&classes)
        .arg(crate_dir.join("tests/java/VarHandleGc.java")));
    run(Command::new(d8.unwrap())
        .args(["--min-api", "34", "--output"])
        .arg(&scratch)
        .arg(classes.join("VarHandleGc.class")));

    let art = |sub: &str| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_raydo-art"));
        command.arg(sub).arg("--data").arg(scratch.join("data"));
        command
    };
    run(art("build-image").arg("--out").arg(&image));
    for _ in 0..5 {
        let text = run(art("run")
            .arg("--image")
            .arg(&image)
            .arg("--dex")
            .arg(scratch.join("classes.dex"))
            .args(["--class", "VarHandleGc"]));
        assert!(text.lines().any(|line| line == "ok"), "{text}");
    }
    let _ = std::fs::remove_dir_all(&scratch);
}
