//! Shared Java-test harness for `raydo-runtime` integration tests.
//!
//! Compiles `tests/java/<name>.java` (with the signature-only `@hide` stubs)
//! into a DEX and runs it on the real Android 14 core library + framework DEX.
//! The SDK/`javac`/`d8` toolchain is only used to *build* the test case; it is
//! never on the execution path. When the toolchain or boot-classpath cache is
//! absent the tests skip loudly.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

static COMPILE_LOCK: Mutex<()> = Mutex::new(());
static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

use raydo_dex::DexFile;
use raydo_runtime::Runtime;
use raydo_vm::{CoreLib, VmError, VmOptions};

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

pub struct Tools {
    pub javac: PathBuf,
    pub d8: PathBuf,
    pub android_jar: PathBuf,
}

pub fn tools() -> Option<Tools> {
    let javac = which("javac")?;
    let sdk = std::env::var("ANDROID_HOME")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::env::var("ANDROID_SDK_ROOT")
                .ok()
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| format!("{}/Android/Sdk", std::env::var("HOME").unwrap_or_default()));
    let preferred_d8 = PathBuf::from(format!("{sdk}/build-tools/35.0.0/d8"));
    let d8 = if preferred_d8.is_file() {
        preferred_d8
    } else {
        let mut candidates: Vec<PathBuf> = std::fs::read_dir(format!("{sdk}/build-tools"))
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path().join("d8"))
            .filter(|p| p.is_file())
            .collect();
        candidates.sort();
        candidates.pop().or_else(|| which("d8"))?
    };
    let android_jar = PathBuf::from(format!("{sdk}/platforms/android-34/android.jar"));
    if !android_jar.is_file() {
        return None;
    }
    Some(Tools {
        javac,
        d8,
        android_jar,
    })
}

fn collect_java(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_java(&path, out);
        } else if path.extension().map(|x| x == "java").unwrap_or(false) {
            out.push(path);
        }
    }
}

fn collect_class_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_class_files(&path, out);
        } else if path.extension().map(|x| x == "class").unwrap_or(false) {
            out.push(path);
        }
    }
}

/// True when `artifact` exists and is at least as new as every dependency.
fn is_fresh(artifact: &Path, deps: &[PathBuf]) -> bool {
    let Ok(a) = std::fs::metadata(artifact) else {
        return false;
    };
    if a.len() == 0 {
        return false;
    }
    let Ok(at) = a.modified() else { return false };
    deps.iter().all(|d| {
        std::fs::metadata(d)
            .and_then(|m| m.modified())
            .map(|dt| dt <= at)
            .unwrap_or(false)
    })
}

/// Build the signature-only `@hide` stub jar once per test process.
fn stub_jar(tools: &Tools) -> Option<PathBuf> {
    let _guard = COMPILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = repo_root();
    let out = root.join("target/tmp/raydo-runtime/stubs");
    let jar = out.join("hidden-stubs.jar");
    let mut sources = Vec::new();
    collect_java(
        &root.join("crates/raydo-runtime/tests/java/stubs"),
        &mut sources,
    );
    sources.sort();
    if is_fresh(&jar, &sources) {
        return Some(jar);
    }
    if sources.is_empty() {
        return None;
    }
    let staging = out.join(format!(
        "tmp-{}-{}",
        std::process::id(),
        STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let stubs = staging.join("classes");
    let tmp_jar = staging.join("hidden-stubs.jar");
    std::fs::create_dir_all(&stubs).ok()?;
    let ok = Command::new(&tools.javac)
        .args(["--release", "11", "-encoding", "UTF-8", "-cp"])
        .arg(&tools.android_jar)
        .arg("-d")
        .arg(&stubs)
        .args(&sources)
        .status()
        .ok()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        let _ = std::fs::remove_dir_all(&staging);
        return None;
    }
    let ok = Command::new("jar")
        .arg("cf")
        .arg(&tmp_jar)
        .args(["-C"])
        .arg(&stubs)
        .arg(".")
        .status()
        .ok()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok || !tmp_jar.is_file() {
        let _ = std::fs::remove_dir_all(&staging);
        return None;
    }
    let renamed = std::fs::rename(&tmp_jar, &jar).is_ok();
    let _ = std::fs::remove_dir_all(&staging);
    if !renamed {
        return None;
    }
    Some(jar)
}

/// Compile `tests/java/<name>.java` into one DEX. The real framework classes
/// (and the `@hide` stubs) are `--lib`s for d8 only, never bundled.
pub fn compile_case(names: &[&str]) -> Option<PathBuf> {
    let tools = tools()?;
    let stubs = stub_jar(&tools)?;
    let _guard = COMPILE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = repo_root();
    let out = root.join("target/tmp/raydo-runtime").join(names.join("-"));
    let dex = out.join("classes.dex");
    let sources: Vec<PathBuf> = names
        .iter()
        .map(|n| {
            root.join("crates/raydo-runtime/tests/java")
                .join(format!("{n}.java"))
        })
        .collect();
    let mut deps = sources.clone();
    deps.push(stubs.clone());
    if is_fresh(&dex, &deps) {
        return Some(dex);
    }
    let staging = out.join(format!(
        "tmp-{}-{}",
        std::process::id(),
        STAGING_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let classes = staging.join("classes");
    let tmp_dex = staging.join("classes.dex");
    std::fs::create_dir_all(&classes).ok()?;
    let ok = Command::new(&tools.javac)
        .args(["--release", "11", "-encoding", "UTF-8", "-cp"])
        .arg(format!(
            "{}:{}",
            stubs.display(),
            tools.android_jar.display()
        ))
        .arg("-d")
        .arg(&classes)
        .args(&sources)
        .status()
        .ok()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        let _ = std::fs::remove_dir_all(&staging);
        return None;
    }
    let mut class_files: Vec<PathBuf> = Vec::new();
    collect_class_files(&classes, &mut class_files);
    class_files.sort();
    if class_files.is_empty() {
        let _ = std::fs::remove_dir_all(&staging);
        return None;
    }
    let ok = Command::new(&tools.d8)
        .arg("--lib")
        .arg(&tools.android_jar)
        .arg("--lib")
        .arg(&stubs)
        .args(["--min-api", "26", "--output"])
        .arg(&staging)
        .args(&class_files)
        .status()
        .ok()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok || !tmp_dex.is_file() {
        let _ = std::fs::remove_dir_all(&staging);
        return None;
    }
    let renamed = std::fs::rename(&tmp_dex, &dex).is_ok();
    let _ = std::fs::remove_dir_all(&staging);
    if !renamed {
        return None;
    }
    Some(dex)
}

pub fn new_runtime() -> Option<Runtime> {
    match Runtime::standard_with(VmOptions {
        corelib: CoreLib::Real,
        ..VmOptions::default()
    }) {
        Ok(rt) => Some(rt),
        Err(VmError::BootClasspathMissing(msg)) => {
            eprintln!("SKIP real-corelib runtime test: {msg}");
            None
        }
        Err(e) => panic!("Runtime::standard_with failed: {e}"),
    }
}

pub fn run_case(dex: &Path, main: &str) -> (Runtime, raydo_vm::RunOutcome) {
    run_case_args(dex, main, &[])
}

/// Like [`run_case`] but passes `args` to the Java `main(String[])`.
pub fn run_case_args(dex: &Path, main: &str, args: &[String]) -> (Runtime, raydo_vm::RunOutcome) {
    let mut rt = new_runtime().expect("runtime");
    rt.vm_mut()
        .add_dex(DexFile::parse(std::fs::read(dex).unwrap()).unwrap());
    let outcome = rt.run(main, args);
    (rt, outcome)
}

/// Assert a clean run and return stdout.
pub fn run_ok(dex: &Path, main: &str, label: &str) -> Option<String> {
    let (_rt, outcome) = run_case(dex, main);
    if outcome.vm_error.is_some() || outcome.exit_code != 0 {
        panic!(
            "{label} failed: vm_error={:?}\nstdout:\n{}\nstderr:\n{}",
            outcome.vm_error, outcome.stdout, outcome.stderr
        );
    }
    Some(outcome.stdout)
}
