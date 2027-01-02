//! `shim/window_replay.c` uses private libhwui code only for a build that its
//! table knows. The host C compiler builds `tests/native/window_replay_test.c`,
//! which includes the real source.

use std::path::{Path, PathBuf};
use std::process::Command;

fn jni_include_dir() -> Option<PathBuf> {
    let jvms = std::fs::read_dir("/usr/lib/jvm").into_iter().flatten().flatten();
    std::env::var_os("JAVA_HOME")
        .map(PathBuf::from)
        .into_iter()
        .chain(jvms.map(|jvm| jvm.path()))
        .map(|jvm| jvm.join("include"))
        .find(|include| include.join("jni.h").is_file())
}

#[test]
fn only_a_known_libhwui_build_is_accepted() {
    let Some(include) = raydo_test_support::require_some(
        jni_include_dir(),
        "window_replay_native::only_a_known_libhwui_build_is_accepted",
        "no JDK include/jni.h under JAVA_HOME or /usr/lib/jvm (install a JDK)",
    ) else {
        return;
    };
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let binary = Path::new(env!("CARGO_TARGET_TMPDIR")).join("window_replay_test");
    let build = Command::new(std::env::var("CC").unwrap_or_else(|_| "cc".to_string()))
        .args(["-O1", "-D_GNU_SOURCE", "-Wall", "-Werror", "-Wno-unused-parameter", "-o"])
        .arg(&binary)
        .arg("-I")
        .arg(&include)
        .arg("-I")
        .arg(include.join("linux"))
        .arg(manifest.join("tests/native/window_replay_test.c"))
        .arg("-ldl")
        .output()
        .expect("run the C compiler");
    assert!(build.status.success(), "{}", String::from_utf8_lossy(&build.stderr));
    let run = Command::new(&binary).output().expect("run the test program");
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
}
