//! Native tests for guest free-function dispatch in `shim/render_shim.c`.
//!
//! The test extracts the real dispatch section from `render_shim.c`, compiles
//! it with `tests/native/guest_free_test.c` using the host compiler, and runs
//! each case. Host executable pointers must call directly; guest pointers in
//! non-executable mappings must route through `GuestCall` with the exact
//! argument and buffer layout.

use std::path::PathBuf;
use std::process::Command;

const START: &str = "typedef void (*raydo_guest_call_add_arg64_fn)";
const END: &str = "(4) Camera Option A frame sink";

fn manifest() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn jni_include_dirs() -> Option<Vec<PathBuf>> {
    if std::env::var_os("GUEST_FREE_NO_JDK").is_some() {
        return None;
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(h) = std::env::var_os("JAVA_HOME") {
        roots.push(PathBuf::from(h));
    }
    if let Ok(entries) = std::fs::read_dir("/usr/lib/jvm") {
        for e in entries.flatten() {
            roots.push(e.path());
        }
    }
    for r in roots {
        let inc = r.join("include");
        if inc.join("jni.h").is_file() {
            return Some(vec![inc.clone(), inc.join("linux")]);
        }
    }
    None
}

fn build_harness(tag: &str) -> Option<PathBuf> {
    let inc = jni_include_dirs()?;
    let src_path = std::env::var_os("GUEST_FREE_SHIM_SOURCE")
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest().join("shim/render_shim.c"));
    let shim = std::fs::read_to_string(&src_path).expect("read render_shim.c");
    let start_marker = shim.find(START).expect("dispatch start anchor in render_shim.c");
    let start = shim[..start_marker]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let end_marker = shim.find(END).expect("camera banner in render_shim.c");
    let end = shim[..end_marker]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(end_marker);
    let slice = &shim[start..end];
    let dir = manifest()
        .join("../../.cache/guest-free-native")
        .join(format!("{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("guest_free_slice.inc"), slice).unwrap();
    let bin = dir.join("guest_free_test");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
    let mut cmd = Command::new(&cc);
    cmd.arg("-O1")
        .arg("-g")
        .arg("-pthread")
        .arg("-Wno-unused-parameter")
        .arg("-I")
        .arg(&dir)
        .arg("-I")
        .arg(manifest().join("tests/native"));
    for i in inc {
        cmd.arg("-I").arg(i);
    }
    cmd.arg("-o")
        .arg(&bin)
        .arg(manifest().join("tests/native/guest_free_test.c"))
        .arg("-ldl");
    let out = cmd.output().unwrap_or_else(|e| panic!("run {cc}: {e}"));
    assert!(
        out.status.success(),
        "harness build failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(bin)
}

fn run_case(case: &str) {
    let Some(bin) = raydo_test_support::require_some(
        build_harness(case),
        &format!("guest_free_native::{case}"),
        "no JDK include/jni.h under JAVA_HOME or /usr/lib/jvm",
    ) else {
        return;
    };
    let out = Command::new(&bin).arg(case).output().expect("run harness");
    let _ = std::fs::remove_dir_all(bin.parent().unwrap());
    assert!(
        out.status.success(),
        "case {case} failed (status {:?}):\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn host_executable_pointer_calls_directly() {
    run_case("host_pointer_calls_direct");
}

#[test]
fn guest_nonexec_pointer_routes_through_guest_call() {
    run_case("guest_pointer_routes_through_guest_call");
}
