//! Failure classification for the real-ART route (W46).
//!
//! Two rules from the advisor's taxonomy (§10) are enforced here:
//!
//! 1. Every `raydo-art` launch/reply code and every fact in a session's own
//!    `session-exit.json` maps to one protocol [`ErrorCode`] with an explicit
//!    class, retryability and hint. `INTERNAL` is reserved for genuine harness
//!    defects (and for an art code that has not been registered yet, with a
//!    hint naming it).
//! 2. A write failure on the host scratch filesystem is `HOST_DISK_FULL`
//!    (retryable), never a panic with an empty stderr and never `INTERNAL`.
//!
//! The mapping is a literal table, not a heuristic: a new art code must be
//! added here (and to `raydo_protocol::ErrorCode`) or it shows up as a named
//! unmapped-code harness failure.

use std::io;
use std::path::{Path, PathBuf};

use raydo_protocol::{ErrorCode, ProtocolError};
use serde_json::{json, Value};

/// The session's own exit record (written by `raydo-art` next to its frames).
pub const SESSION_EXIT_FILE: &str = "session-exit.json";

/// Every `raydo-art` launch/reply code this CLI knows, and its protocol code.
///
/// The art codes come from `crates/raydo-art/src/{launch,launcher}.rs`; the
/// mapping is grouped by what the code actually means, not by spelling.
pub fn map_art_code(code: &str) -> ErrorCode {
    match code {
        // Host conditions: retryable, never app behaviour.
        "HOST_DISK_FULL" => ErrorCode::HostDiskFull,
        "HOST_PANIC" => ErrorCode::HostPanic,
        "HOST_MEMORY_LIMIT" => ErrorCode::HostMemoryLimit,
        // Isolation layers the host could not provide (fail closed).
        "SECCOMP_UNAVAILABLE" => ErrorCode::SeccompUnavailable,
        "LANDLOCK_UNAVAILABLE" => ErrorCode::LandlockUnavailable,
        "MEMORY_CGROUP_UNAVAILABLE" => ErrorCode::ConfinementUnavailable,
        // The guest process ended (or was killed) before the stage completed.
        "GUEST_EXITED"
        | "GUEST_EXIT"
        | "GUEST_EXIT_AFTER_RESUME"
        | "GUEST_KILLED_BY_SIGNAL"
        | "NONZERO_EXIT" => ErrorCode::GuestExited,
        // Deadlines and missing fresh evidence (including input published to
        // the guest channel whose ack later failed, so callers treat its guest
        // effect as ambiguous and issue a compensating release).
        "TIMEOUT"
        | "NO_ACTIVITY_RESUMED"
        | "INPUT_PUBLISHED_ACK_FAILED"
        | "JOB_START_TIMEOUT"
        | "JOB_STOP_TIMEOUT" => ErrorCode::Timeout,
        "NO_LIVE_FRAME" | "NO_FRESH_FRAME" | "POST_RESUME_NOT_READY" => ErrorCode::NoFreshFrame,
        // Guest-visible crashes (ART's own fatal reports).
        "ART_CRASH" | "ART_FATAL_CHECK" | "ART_FATAL_LOG" => ErrorCode::AppCrashed,
        "UNSUPPORTED_SYSCALL" => ErrorCode::SeccompUnavailable,
        // Capability refusals from the guest/session.
        "UNSUPPORTED_ANDROID_API" | "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE" => {
            ErrorCode::UnsupportedAndroidApi
        }
        // ABIGATE: the launcher's package-level ABI gate. It refuses *before*
        // any guest exists, so this is not a guest death (`GUEST_EXITED`) and
        // never a pass; `details.apk_abis`/`host_abi`/`libs_sample` say why.
        "UNSUPPORTED_ABI" => ErrorCode::UnsupportedAbi,
        "INSTALL_FAILED_MISSING_SPLIT" => ErrorCode::InstallFailedMissingSplit,
        "APK_SPLIT_INVALID" => ErrorCode::ApkSplitInvalid,
        "APK_SPLIT_MISMATCH" => ErrorCode::ApkSplitMismatch,
        "APK_SPLIT_SIGNER_MISMATCH" => ErrorCode::ApkSplitSignerMismatch,
        "APK_ARCHIVE_LIMIT" => ErrorCode::ApkArchiveLimit,
        "APK_ARCHIVE_UNSAFE" => ErrorCode::ApkArchiveUnsafe,
        "APK_SPLIT_AMBIGUOUS" => ErrorCode::ApkSplitAmbiguous,
        "SYSTEM_APK_MISSING" => ErrorCode::SystemApkMissing,
        "WEBVIEW_ENGINE_UNAVAILABLE" => ErrorCode::WebViewEngineUnavailable,
        "UNSUPPORTED_CONFIGURATION" => ErrorCode::UnsupportedConfiguration,
        "NO_TEXT" => ErrorCode::NoText,
        "INPUT_UNAVAILABLE" => ErrorCode::UnsupportedBackend,
        "INPUT_NOT_HANDLED" => ErrorCode::InputNotHandled,
        "RESOURCE_LIMIT" => ErrorCode::ResourceLimit,
        // Bad request shape (caller bug), or a URL/intent no installed
        // activity handles.
        "BAD_REQUEST" | "START_NOT_FOUND" | "INVALID_APK" | "PACKAGE_MISMATCH"
        | "SIGNATURE_MISMATCH" => ErrorCode::InvalidArgument,
        // A captured request whose result can no longer reach its requester, or
        // that already has an acknowledged one.
        "PICKER_REQUESTER_GONE" | "PICKER_ALREADY_ANSWERED" => ErrorCode::InvalidArgument,
        // ADR-0029 item 4: a module operation the session refuses (attach of an
        // `at-launch` module, unknown profile, unmet `requires`). The message
        // names the refused module and the allowed alternative; the caller
        // asked for something the session cannot do, so it is INVALID_ARGUMENT.
        "SERVICE_MODULE_REJECTED" => ErrorCode::InvalidArgument,
        "GUEST_TIME_FAILED" | "GUEST_CONFIG_FAILED" => ErrorCode::InvalidArgument,
        "CONSTRAINT_UNSATISFIED" => ErrorCode::AssertionFailed,
        // A tombstoned name: the interface exists but its module is off.
        "SERVICE_MODULE_UNAVAILABLE" | "HOME_UNAVAILABLE" => ErrorCode::UnsupportedAndroidApi,
        // Genuine harness/protocol defects: the session could not form or
        // deliver the binder transaction, or reported an explicit INTERNAL.
        "NO_BIND_REQUEST" | "BIND_NOT_DELIVERED" | "NO_APPLICATION" | "STARTUP_FAILED"
        | "COMMAND_FAILED" | "INTERNAL" => ErrorCode::Internal,
        // Unknown: the caller turns this into a named harness gap.
        _ => ErrorCode::Internal,
    }
}

/// Whether `code` is in the explicit table (an unregistered code is a harness
/// gap and must name itself in the hint).
pub fn is_known_art_code(code: &str) -> bool {
    !matches!(
        code,
        "" | "UNKNOWN" | "COMMAND_FAILED" | "STARTUP_FAILED" | "INTERNAL"
    ) && map_art_code(code) != ErrorCode::Internal
        || matches!(
            code,
            "NO_BIND_REQUEST"
                | "BIND_NOT_DELIVERED"
                | "NO_APPLICATION"
                | "STARTUP_FAILED"
                | "COMMAND_FAILED"
                | "INTERNAL"
        )
}

/// Path of the session exit record inside an artifacts directory.
pub fn session_exit_path(artifacts: &Path) -> PathBuf {
    artifacts.join("art-frames").join(SESSION_EXIT_FILE)
}

fn confined_parent(path: &Path) -> io::Result<(std::fs::File, std::ffi::CString)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::FromRawFd;

    let (Some(parent), Some(leaf)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} names no file", path.display()),
        ));
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let root = match parent.parent() {
        Some(root) if !root.as_os_str().is_empty() => root,
        _ => Path::new("."),
    };
    let root_real = std::fs::canonicalize(root)?;
    let parent_meta = std::fs::symlink_metadata(parent)?;
    let open_parent = if parent_meta.file_type().is_symlink() {
        let resolved = std::fs::canonicalize(parent)?;
        if !resolved.starts_with(&root_real) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} is a symlink resolving outside the session root {}",
                    parent.display(),
                    root_real.display()
                ),
            ));
        }
        resolved
    } else {
        parent.to_path_buf()
    };
    let c_parent = CString::new(open_parent.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let c_leaf = CString::new(leaf.as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error.to_string()))?;
    let dir_fd = unsafe {
        libc::open(
            c_parent.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let dir = unsafe { std::fs::File::from_raw_fd(dir_fd) };
    let meta = dir.metadata()?;
    let uid = unsafe { libc::geteuid() };
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o002 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a directory owned by uid {uid} and closed to other users",
                open_parent.display()
            ),
        ));
    }
    Ok((dir, c_leaf))
}

pub fn read_confined_file(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read as _;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let (dir, c_leaf) = confined_parent(path)?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_leaf.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn read_confined_string(path: &Path) -> io::Result<String> {
    let bytes = read_confined_file(path)?;
    String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}

pub fn write_confined_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let (dir, c_leaf) = confined_parent(path)?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_leaf.as_ptr(),
            libc::O_WRONLY
                | libc::O_CREAT
                | libc::O_TRUNC
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    file.write_all(bytes)
}

/// Name of the Google Play services probe record the session controller writes
/// next to `session-exit.json` when the app probed GMS (S3).
pub const GMS_PROBED_FILE: &str = "gms-probed.json";

/// Read `<artifacts>/art-frames/gms-probed.json`: the Google Play services
/// probes Raydo answered "absent". `None` when the app never probed (the common
/// case), so a normal verdict carries nothing extra.
pub fn read_gms_probed(artifacts: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(artifacts.join("art-frames").join(GMS_PROBED_FILE)).ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

/// Read `<artifacts>/art-frames/session-exit.json`, if the session wrote one.
pub fn read_session_exit(artifacts: &Path) -> Option<Value> {
    let path = session_exit_path(artifacts);
    let text = read_confined_string(&path).ok()?;
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Some(value),
        Err(_) => Some(json!({
            "unreadable": true,
            "path": path.display().to_string(),
        })),
    }
}

/// Facts from a session-exit record, trimmed to what a verdict needs.
fn session_exit_facts(doc: &Value, artifacts: &Path) -> Value {
    json!({
        "path": session_exit_path(artifacts).display().to_string(),
        "code": doc.get("code").cloned().unwrap_or(Value::Null),
        "retryable": doc.get("retryable").cloned().unwrap_or(Value::Null),
        "outcome": doc.get("outcome").cloned().unwrap_or(Value::Null),
        "stage": doc.get("stage").cloned().unwrap_or(Value::Null),
        "guest_exit": doc.get("guest_exit").cloned().unwrap_or(Value::Null),
        "guest_signal": doc.get("guest_signal").cloned().unwrap_or(Value::Null),
        "guest_crash": doc.get("guest_crash").cloned().unwrap_or(Value::Null),
        "guest_crash_detail": doc.get("guest_crash_detail").cloned().unwrap_or(Value::Null),
        "error_logs": doc.get("error_logs").cloned().unwrap_or(Value::Null),
        "logd_tail": doc.get("logd_tail").cloned().unwrap_or(Value::Null),
        "stderr_tail": doc.get("stderr_tail").cloned().unwrap_or(Value::Null),
        "unsupported_apis": doc.get("unsupported_apis").cloned().unwrap_or(Value::Null),
        // R3: a guest killed by a signal carries the fault address, si_code, the
        // faulting thread and the runtime's native backtrace (mapped library +
        // offset). Absent when the guest produced no crash record.
        "native_crash": doc.get("native_crash").cloned().unwrap_or(Value::Null),
        "native_crash_path": doc.get("native_crash_path").cloned().unwrap_or(Value::Null),
        "cgroup": doc.get("cgroup").cloned().unwrap_or(Value::Null),
        "disk_free_bytes": doc.get("disk_free_bytes").cloned().unwrap_or(Value::Null),
        // ABIGATE: `{apk_abis, host_abi, libs_sample}` when the launcher refused
        // the APK's ABI before starting a guest. `Null` on every other exit.
        "abi": doc.get("abi").cloned().unwrap_or(Value::Null),
        "panic": doc.get("panic").cloned().unwrap_or(Value::Null),
    })
}

/// The same facts for a caller outside this module (a launch that died before
/// its first frame keeps them next to the session's other evidence).
pub fn session_exit_facts_for(doc: &Value, artifacts: &Path) -> Value {
    session_exit_facts(doc, artifacts)
}

/// Wall clock in epoch milliseconds, for an evidence record's own timestamp.
pub fn host_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// G3f1: classify a launch that died **before its first frame**.
///
/// The pre-fix evidence (E13.8) was a bare `GUEST_EXITED` with exit 1 and no
/// record: facts with no name are not diagnosable. This names the class from the
/// session's own exit record (the launcher writes it while tearing down) and,
/// when there is none, from the child's exit status — never from a guess:
///
/// * `guest-signal-crash` — SEGV/ABRT/ILL/FPE/BUS; a native-crash record should
///   exist (`crash_record` says whether it does).
/// * `guest-signal` — any other terminating signal.
/// * `guest-exited-before-first-frame` — the app process ended with an exit
///   code before it had a first frame (the class the pre-fix run hit).
/// * `guest-exited-zero` — exit 0 with no frame: the app ended itself.
/// * `unclassified-guest-death` — no record and no exit status: the only honest
///   answer, and it says so instead of guessing.
/// * `no-death` — the launch failed before its first frame for another reason.
pub fn prelaunch_exit_facts(
    exit_doc: Option<&Value>,
    child_code: Option<i32>,
    child_signal: Option<i32>,
) -> Value {
    let doc_signal = exit_doc
        .and_then(|doc| doc.get("guest_signal"))
        .and_then(Value::as_i64)
        .map(|value| value as i32);
    let doc_code = exit_doc
        .and_then(|doc| doc.get("guest_exit"))
        .and_then(Value::as_i64)
        .map(|value| value as i32);
    let signal = doc_signal.or(child_signal);
    let code = doc_code.or(child_code);
    let crash_record = exit_doc
        .map(|doc| !doc.get("native_crash").map(Value::is_null).unwrap_or(true))
        .unwrap_or(false);
    let logd_tail_last = exit_doc
        .and_then(|doc| doc.get("logd_tail"))
        .and_then(Value::as_array)
        .and_then(|lines| lines.last())
        .and_then(Value::as_str)
        .map(str::to_string);
    let (class, reason) = match (signal, code) {
        (Some(signal), _) if matches!(signal, 11 | 6 | 4 | 8 | 7) => (
            "guest-signal-crash",
            format!(
                "the guest was killed by signal {signal} before its first frame{}",
                if crash_record {
                    " (a native-crash record was kept)"
                } else {
                    " (no native-crash record was produced)"
                }
            ),
        ),
        (Some(signal), _) => (
            "guest-signal",
            format!("the guest was killed by signal {signal} before its first frame"),
        ),
        (None, Some(0)) => (
            "guest-exited-zero",
            "the guest process exited 0 before its first frame (the app ended itself)".to_string(),
        ),
        (None, Some(code)) => (
            "guest-exited-before-first-frame",
            format!(
                "the guest process exited {code} before its first frame with no crash record{}",
                if logd_tail_last.is_some() {
                    " (logd tail kept)"
                } else {
                    " (no logd tail: the launcher wrote no exit record)"
                }
            ),
        ),
        (None, None) if exit_doc.is_none() => (
            "unclassified-guest-death",
            "the guest died before its first frame and neither a session-exit record nor an \
             exit status was available"
                .to_string(),
        ),
        (None, None) => (
            "no-death",
            "the launch failed before its first frame, but the guest did not die".to_string(),
        ),
    };
    json!({
        "class": class,
        "reason": reason,
        "guest_exit": code,
        "guest_signal": signal,
        "crash_record": crash_record,
        "stage": exit_doc
            .and_then(|doc| doc.get("stage"))
            .cloned()
            .unwrap_or(Value::Null),
        "record": if exit_doc.is_some() { "session-exit.json" } else { "child exit status" },
        "logd_tail_last": logd_tail_last,
    })
}

fn signal_name(signal: i64) -> &'static str {
    match signal {
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        7 => "SIGBUS",
        8 => "SIGFPE",
        9 => "SIGKILL",
        11 => "SIGSEGV",
        31 => "SIGSYS",
        _ => "signal",
    }
}

fn crash_signal_code(signal: i64) -> Option<ErrorCode> {
    match signal {
        31 => Some(ErrorCode::SeccompUnavailable),
        11 | 6 | 5 | 4 | 8 | 7 => Some(ErrorCode::AppCrashed),
        _ => None,
    }
}

fn nonempty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn guest_crash_record(detail: &Value) -> Option<Value> {
    let code = nonempty_str(detail, "code").unwrap_or("");
    let exception = nonempty_str(detail, "exception");
    let message = nonempty_str(detail, "message");
    let stack = string_list(detail.get("stack"));
    let known_code = matches!(code, "LOOPER_THREW" | "ART_CRASH" | "GUEST_ERROR");
    if !known_code && exception.is_none() && message.is_none() && stack.is_empty() {
        return None;
    }
    let causes = detail.get("causes").cloned().unwrap_or_else(|| json!([]));
    let mut record = json!({
        "code": code,
        "exception": exception.unwrap_or(code),
        "message": message.unwrap_or(""),
        "stack": stack,
        "fatal": true,
        "causes": causes,
    });
    if let Some(root) = detail
        .get("causes")
        .and_then(Value::as_array)
        .and_then(|causes| causes.last())
    {
        record["root_cause"] = json!({
            "class": root.get("class").cloned().unwrap_or(Value::Null),
            "message": root.get("message").cloned().unwrap_or(Value::Null),
            "stack": root.get("stack").cloned().unwrap_or_else(|| json!([])),
        });
    }
    Some(record)
}

fn native_crash_record(native: &Value) -> Option<Value> {
    if !native.is_object() {
        return None;
    }
    let signal = native.get("signal").and_then(Value::as_i64);
    let signal_name = nonempty_str(native, "signal_name")
        .map(str::to_string)
        .or_else(|| signal.map(|value| signal_name(value).to_string()));
    let summary = nonempty_str(native, "summary")
        .map(str::to_string)
        .unwrap_or_else(|| match (&signal_name, signal) {
            (Some(name), Some(value)) => format!("native crash {name} ({value})"),
            (Some(name), None) => format!("native crash {name}"),
            (None, Some(value)) => format!("native crash signal {value}"),
            (None, None) => "native crash".to_string(),
        });
    let frames: Vec<String> = native
        .get("frames")
        .and_then(Value::as_array)
        .map(|frames| {
            frames
                .iter()
                .filter_map(|frame| {
                    let map = nonempty_str(frame, "map").unwrap_or("");
                    let symbol = nonempty_str(frame, "symbol").unwrap_or("");
                    let offset = nonempty_str(frame, "offset").unwrap_or("");
                    let pc = nonempty_str(frame, "pc").unwrap_or("");
                    if !map.is_empty() && !symbol.is_empty() {
                        Some(format!("{map} ({symbol})"))
                    } else if !map.is_empty() && !offset.is_empty() {
                        Some(format!("{map} at {offset}"))
                    } else if !map.is_empty() {
                        Some(map.to_string())
                    } else if !pc.is_empty() {
                        Some(format!("pc {pc}"))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    Some(json!({
        "code": "NATIVE_SIGNAL",
        "exception": signal_name.unwrap_or_else(|| "native-signal".to_string()),
        "message": summary,
        "stack": frames,
        "fatal": true,
        "native_crash": native.clone(),
    }))
}

fn guest_signal_record(signal: i64, facts: &Value) -> Value {
    json!({
        "code": "GUEST_SIGNAL",
        "exception": signal_name(signal),
        "message": format!("killed by signal {signal} ({})", signal_name(signal)),
        "stack": [],
        "fatal": true,
        "signal": signal,
        "session_exit": facts,
    })
}

pub fn crash_record(facts: &Value) -> Option<Value> {
    if facts.get("guest_signal").and_then(Value::as_i64) == Some(31) {
        return None;
    }
    if let Some(detail) = facts.get("guest_crash_detail").filter(|value| value.is_object()) {
        if let Some(record) = guest_crash_record(detail) {
            return Some(record);
        }
    }
    if let Some(native) = facts.get("native_crash").filter(|value| value.is_object()) {
        if let Some(record) = native_crash_record(native) {
            return Some(record);
        }
    }
    if let Some(signal) = facts.get("guest_signal").and_then(Value::as_i64) {
        if crash_signal_code(signal) == Some(ErrorCode::AppCrashed) {
            return Some(guest_signal_record(signal, facts));
        }
    }
    None
}

fn crash_headline_of(record: &Value) -> Option<String> {
    let exception = record
        .get("exception")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let message = record
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if !exception.is_empty() && !message.is_empty() && !message.starts_with(exception) {
        Some(format!("{exception}: {message}"))
    } else if !message.is_empty() {
        Some(message.to_string())
    } else if !exception.is_empty() {
        Some(exception.to_string())
    } else {
        None
    }
}

pub fn crash_headline(facts: &Value) -> Option<String> {
    crash_headline_of(&crash_record(facts)?)
}

pub fn crash_summary(facts: &Value) -> Option<String> {
    let record = crash_record(facts)?;
    let headline = crash_headline_of(&record)?;
    let stack: Vec<String> = string_list(record.get("stack")).into_iter().take(3).collect();
    if stack.is_empty() {
        Some(headline)
    } else {
        Some(format!("{headline}; at {}", stack.join("; at ")))
    }
}

fn strip_nested_stack_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for key in ["stack", "frames", "backtrace"] {
                map.remove(key);
            }
            for child in map.values_mut() {
                strip_nested_stack_fields(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_nested_stack_fields(item);
            }
        }
        _ => {}
    }
}

pub fn redact_crash_stack_text(text: &str) -> String {
    const MARKER: &str = "RAYDOLAUNCH {";
    let Some(start) = text.find(MARKER) else {
        return text.to_string();
    };
    let payload = &text[start + "RAYDOLAUNCH ".len()..];
    match serde_json::from_str::<Value>(payload.trim()) {
        Ok(mut value) => {
            strip_nested_stack_fields(&mut value);
            format!(
                "{}RAYDOLAUNCH {}",
                &text[..start],
                serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string())
            )
        }
        Err(_) => format!(
            "{}RAYDOLAUNCH [crash record kept in session-exit.json]",
            &text[..start]
        ),
    }
}

fn sanitize_crash_text_value(value: &mut Value) {
    match value {
        Value::String(text) => {
            if text.contains("RAYDOLAUNCH {") {
                let trailing = if text.ends_with('\n') { "\n" } else { "" };
                let redacted = text
                    .lines()
                    .map(redact_crash_stack_text)
                    .collect::<Vec<_>>()
                    .join("\n");
                *text = format!("{redacted}{trailing}");
            }
        }
        Value::Array(items) => {
            for item in items {
                sanitize_crash_text_value(item);
            }
        }
        _ => {}
    }
}

pub fn crash_record_for_details(facts: &Value) -> Option<Value> {
    let mut record = crash_record(facts)?;
    if let Some(object) = record.as_object_mut() {
        let mut root_stack: Option<Value> = None;
        if let Some(causes) = object.get_mut("causes").and_then(Value::as_array_mut) {
            for cause in causes {
                let Some(cause) = cause.as_object_mut() else {
                    continue;
                };
                if let Some(stack) = cause.remove("stack") {
                    if stack.as_array().is_some_and(|frames| !frames.is_empty()) {
                        root_stack = Some(stack);
                    }
                }
            }
        }
        if let Some(stack) = root_stack {
            object.insert("stack".to_string(), stack);
        }
        if let Some(root) = object.get_mut("root_cause").and_then(Value::as_object_mut) {
            root.remove("stack");
        }
        if let Some(native) = object.get_mut("native_crash").and_then(Value::as_object_mut) {
            native.remove("frames");
            native.remove("backtrace");
        }
    }
    Some(record)
}

pub fn strip_duplicate_crash_stacks(facts: &mut Value) {
    let Some(object) = facts.as_object_mut() else {
        return;
    };
    if let Some(value) = object.get_mut("guest_crash") {
        sanitize_crash_text_value(value);
    }
    if let Some(detail) = object.get_mut("guest_crash_detail") {
        strip_nested_stack_fields(detail);
    }
    if let Some(native) = object.get_mut("native_crash") {
        strip_nested_stack_fields(native);
    }
    if let Some(value) = object.get_mut("stderr_tail") {
        sanitize_crash_text_value(value);
    }
}

fn classify_facts_by_process(doc: &Value) -> Option<ErrorCode> {
    if let Some(signal) = doc.get("guest_signal").and_then(Value::as_i64) {
        return Some(crash_signal_code(signal).unwrap_or(ErrorCode::GuestExited));
    }
    if doc.get("guest_exit").map(|v| !v.is_null()).unwrap_or(false) {
        return Some(ErrorCode::GuestExited);
    }
    None
}

fn classify_crash_facts(doc: &Value) -> Option<ErrorCode> {
    if doc.get("guest_signal").and_then(Value::as_i64) == Some(31) {
        return Some(ErrorCode::SeccompUnavailable);
    }
    if let Some(detail) = doc.get("guest_crash_detail").filter(|value| value.is_object()) {
        let code = nonempty_str(detail, "code").unwrap_or("");
        let has_crash = matches!(code, "LOOPER_THREW" | "ART_CRASH" | "GUEST_ERROR")
            || nonempty_str(detail, "exception").is_some()
            || !string_list(detail.get("stack")).is_empty();
        if has_crash {
            return Some(ErrorCode::AppCrashed);
        }
    }
    if let Some(signal) = doc.get("guest_signal").and_then(Value::as_i64) {
        if let Some(code) = crash_signal_code(signal) {
            return Some(code);
        }
    }
    if let Some(native) = doc.get("native_crash").filter(|value| value.is_object()) {
        let signal = native.get("signal").and_then(Value::as_i64);
        match signal {
            Some(31) => return Some(ErrorCode::SeccompUnavailable),
            Some(9) | Some(15) => {}
            _ => return Some(ErrorCode::AppCrashed),
        }
    }
    None
}

pub fn classify_session_exit(artifacts: &Path) -> Option<(ErrorCode, Value)> {
    let doc = read_session_exit(artifacts)?;
    let facts = session_exit_facts(&doc, artifacts);
    let outcome = doc.get("outcome").and_then(Value::as_str).unwrap_or("");
    let raw_code = doc.get("code").and_then(Value::as_str);
    if let Some(code) = classify_crash_facts(&doc) {
        return Some((code, facts));
    }
    if raw_code.is_none() {
        if outcome == "ok" && doc.get("guest_exit").and_then(Value::as_i64) == Some(0) {
            return None;
        }
        let code = classify_facts_by_process(&doc).unwrap_or(ErrorCode::GuestExited);
        return Some((code, facts));
    }
    let code = match raw_code.map(map_art_code) {
        Some(ErrorCode::Internal) | None => {
            classify_facts_by_process(&doc).unwrap_or(ErrorCode::Internal)
        }
        Some(code) => code,
    };
    if code == ErrorCode::Internal && outcome == "ok" {
        return None;
    }
    Some((code, facts))
}

/// The error `raydo-art` printed before it stopped, when it names a known code
/// (`raydo-art: MEMORY_CGROUP_UNAVAILABLE: ...`): the code, its art name and the text.
pub fn launcher_refusal(stderr: &str) -> Option<(ErrorCode, &str, &str)> {
    stderr.lines().rev().find_map(|line| {
        let (code, message) = line.strip_prefix("raydo-art: ")?.split_once(": ")?;
        is_known_art_code(code).then(|| (map_art_code(code), code, message))
    })
}

/// Classify a lost session from the harness child's own exit status, for the
/// case where the launcher was killed before it could write
/// `session-exit.json` (W53, applied in W55).
///
/// Same evidence model as [`classify_facts_by_process`]: the terminating signal
/// or exit code is the process evidence. A child that died carries a real
/// cause, so this never returns `INTERNAL` for `status.signal().is_some()`.
/// `GuestExited` is the code that is documented to carry "the guest exit code,
/// terminating signal and stage"; a dedicated `HOST_SIGNAL` code would be its
/// better long-term home.
pub fn classify_child_exit(status: std::process::ExitStatus) -> Option<(ErrorCode, Value)> {
    use std::os::unix::process::ExitStatusExt;
    let facts = json!({
        "source": "raydo-art child exit status (no session-exit.json)",
        "guest_exit": status.code(),
        "guest_signal": status.signal(),
    });
    if status.signal().is_some() || status.code().is_some() {
        return Some((ErrorCode::GuestExited, facts));
    }
    None
}

/// Build the protocol error for one art reply / launch code, attaching every
/// session-exit fact the session left behind.
pub fn art_error(code: &str, message: &str, artifacts: &Path) -> ProtocolError {
    art_error_with_reply(code, message, artifacts, None)
}

pub fn art_error_with_reply(
    code: &str,
    message: &str,
    artifacts: &Path,
    reply: Option<&Value>,
) -> ProtocolError {
    let known = is_known_art_code(code);
    let base_mapped = map_art_code(code);
    let reply_doc = reply.and_then(|reply| {
        let has_evidence = reply
            .get("guest_exit")
            .is_some_and(|value| !value.is_null())
            || reply
                .get("guest_signal")
                .is_some_and(|value| !value.is_null())
            || reply
                .get("guest_crash_detail")
                .is_some_and(Value::is_object)
            || reply.get("native_crash").is_some_and(Value::is_object)
            || nonempty_str(reply, "guest_crash").is_some();
        if !has_evidence {
            return None;
        }
        let mut doc = serde_json::Map::new();
        let outcome = reply
            .get("outcome")
            .and_then(Value::as_str)
            .or_else(|| {
                reply
                    .get("guest_crash_detail")
                    .and_then(|detail| detail.get("outcome"))
                    .and_then(Value::as_str)
            });
        doc.insert(
            "outcome".to_string(),
            outcome.map(|s| json!(s)).unwrap_or(Value::Null),
        );
        for key in [
            "code",
            "guest_exit",
            "guest_signal",
            "guest_crash",
            "guest_crash_detail",
            "native_crash",
        ] {
            if let Some(value) = reply.get(key).filter(|value| !value.is_null()) {
                doc.insert(key.to_string(), value.clone());
            }
        }
        Some(Value::Object(doc))
    });
    let session_exit_doc = read_session_exit(artifacts).or(reply_doc);
    let session_exit_facts_value = session_exit_doc
        .as_ref()
        .map(|doc| session_exit_facts(doc, artifacts));
    let crash = session_exit_facts_value
        .as_ref()
        .and_then(crash_record_for_details);
    let mapped = if matches!(base_mapped, ErrorCode::GuestExited | ErrorCode::Internal) {
        session_exit_doc
            .as_ref()
            .and_then(classify_crash_facts)
            .unwrap_or(base_mapped)
    } else {
        base_mapped
    };
    let mut text = if matches!(code, "NO_LIVE_FRAME" | "POST_RESUME_NOT_READY") {
        // Keep the engine's established marker so an agent still sees that no
        // live frame existed, while the code is the honest NO_FRESH_FRAME.
        format!("LIVE_FRAME_UNAVAILABLE: raydo-art: {}: {message}", mapped.as_str())
    } else {
        format!("raydo-art: {}: {message}", mapped.as_str())
    };
    if mapped == ErrorCode::AppCrashed {
        if let Some(headline) = session_exit_facts_value.as_ref().and_then(crash_headline) {
            if !text.contains(&headline) {
                text = format!("{text}: {headline}");
            }
        }
    }
    let mut error = ProtocolError::new(mapped, text);
    // A situation-specific hint beats the generic taxonomy hint when the message
    // names the exact blocker. The one that bites agents hardest: an app that
    // calls `startActivity` with an ACTION/CATEGORY-only Intent (Settings, a
    // browser, a share sheet, `Intent.ACTION_VIEW`) wants a *different app* from
    // the guest, and the guest only ever contains the APK under test.
    if mapped == ErrorCode::InvalidArgument && code == "SERVICE_MODULE_REJECTED" {
        error = error.with_hint(
            "This service-module operation is refused, never silently ignored: an `at-launch`              module (e.g. `core`) can only be attached at launch, and only `hot` modules change              on a live session. Read the message for the module and the launch call              (`raydo_launch {services: [...]}` / `--service id:profile`).",
        );
    }
    if code == "HOME_UNAVAILABLE" {
        error = error.with_hint(
            "No HOME activity is installed in this session. Attach the guest launcher with `services: [{\"id\":\"system.launcher\",\"profile\":\"real\"}]` (CLI `--service system.launcher:real`), or do not press HOME: without it the app stays foreground and there is no home screen to switch to.",
        );
    }
    if mapped == ErrorCode::UnsupportedAbi {
        let missing = reply
            .and_then(|reply| reply.get("arm64_missing"))
            .and_then(Value::as_str)
            .or_else(|| {
                session_exit_doc
                    .as_ref()
                    .and_then(|doc| doc.get("abi"))
                    .and_then(|abi| abi.get("arm64_missing"))
                    .and_then(Value::as_str)
            });
        if let Some(missing) = missing {
            error = error.with_hint(format!(
                "arm64-v8a translation is unavailable: the runtime sysroot is missing {missing}. Use an SDK image whose sysroot contains the stock ARM translation bridge, or use an APK that ships x86_64 native libraries."
            ));
        }
    }
    if mapped == ErrorCode::UnsupportedAndroidApi && message.contains("no explicit component") {
        error = error.with_hint(
            "The app started an activity through an IMPLICIT intent (action/category/data, no              component), and no other apps exist in this guest: there is no Settings, browser,              share sheet, file picker or dialer to resolve it against. Such screens are              untestable here, and that is a capability gap, not an app bug. Do not stub the              Activity: assert up to the intent instead — prove the app issued it (`assert_log` on              the app's own log line, or `assert_state` on the control that triggered it) and              report the screen beyond it as unsupported.",
        );
    }
    if !known {
        error = error.with_hint(format!(
            "raydo-art reported `{code}`, which is not in the registered taxonomy. \
             Register it in raydo_protocol::ErrorCode and raydo-cli/src/failure.rs; \
             until then this is a named harness gap, not app behaviour."
        ));
    }
    let mut details = json!({"art_code": code});
    if let Some(doc) = session_exit_doc.as_ref() {
        let mut facts = session_exit_facts_value.clone().unwrap_or(Value::Null);
        strip_duplicate_crash_stacks(&mut facts);
        details["session_exit"] = facts;
        attach_abi_facts(&mut details, doc);
        attach_system_apk_facts(&mut details, doc);
    } else {
        details["session_exit"] = Value::Null;
    }
    if let Some(reply) = reply {
        if let Some(object) = details.as_object_mut() {
            for key in ["module", "package", "missing_apk", "staging"] {
                if let Some(value) = reply.get(key).filter(|value| !value.is_null()) {
                    object
                        .entry(key.to_string())
                        .or_insert_with(|| value.clone());
                }
            }
        }
    }
    let reply_unsupported = reply.and_then(|reply| {
        let mut items = Vec::new();
        if let Some(marker) = reply.get("unsupported").filter(|value| value.is_object()) {
            items.push(marker.clone());
        }
        if let Some(list) = reply.get("unsupported_apis").and_then(Value::as_array) {
            for item in list {
                if !items.contains(item) {
                    items.push(item.clone());
                }
            }
        }
        (!items.is_empty()).then_some(Value::Array(items))
    });
    if let Some(unsupported) = reply_unsupported {
        if details["session_exit"].is_null() {
            details["session_exit"] = json!({"unsupported_apis": unsupported});
        } else if let Some(object) = details["session_exit"].as_object_mut() {
            let mut existing = object
                .get("unsupported_apis")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if let Some(items) = unsupported.as_array() {
                for item in items {
                    if !existing.contains(item) {
                        existing.push(item.clone());
                    }
                }
            }
            object.insert("unsupported_apis".to_string(), Value::Array(existing));
        }
    }
    if let Some(crash) = crash {
        details["crash"] = crash;
    }
    details["session_exit_path"] = json!(session_exit_path(artifacts).display().to_string());
    error.with_details(details)
}

/// ABIGATE: lift the ABI gate's inventory to the top of `details`.
///
/// `apk_abis`, `host_abi` and `libs_sample` are the *whole* evidence of an
/// `UNSUPPORTED_ABI` refusal — the documented fields an agent reads — so they
/// must not be buried one level down inside `details.session_exit`.
fn attach_abi_facts(details: &mut Value, doc: &Value) {
    let Some(abi) = doc.get("abi").and_then(Value::as_object) else {
        return;
    };
    let Some(object) = details.as_object_mut() else {
        return;
    };
    for (key, value) in abi {
        object.insert(key.clone(), value.clone());
    }
}

fn attach_system_apk_facts(details: &mut Value, doc: &Value) {
    let Some(apk) = doc.get("system_apk").and_then(Value::as_object) else {
        return;
    };
    let Some(object) = details.as_object_mut() else {
        return;
    };
    for (key, value) in apk {
        object.insert(key.clone(), value.clone());
    }
}

/// Is this I/O error a full host filesystem (ENOSPC/EDQUOT)?
pub fn is_disk_full(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(28) | Some(122))
}

/// Test seam for the ENOSPC path: `RAYDO_FAULT_INJECT_WRITE=ENOSPC` plus
/// `RAYDO_FAULT_INJECT_ALLOW=1`. Without the second variable an injected fault
/// is ignored, so a stale environment cannot change a real verdict.
pub fn fault_inject_disk_full() -> bool {
    matches!(
        std::env::var("RAYDO_FAULT_INJECT_WRITE").as_deref(),
        Ok("ENOSPC") | Ok("ENOSPC_ANNOTATE")
    ) && std::env::var("RAYDO_FAULT_INJECT_ALLOW").as_deref() == Ok("1")
}

/// Write one artifact, honouring the ENOSPC test seam.
pub fn write_artifact(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fault_inject_disk_full() {
        return Err(io::Error::from_raw_os_error(28));
    }
    std::fs::write(path, bytes)
}

/// The protocol error for a failed artifact write. ENOSPC/EDQUOT is a
/// retryable host condition; any other write failure is a harness/artifact
/// failure and names the path.
pub fn write_failure(error: &io::Error, path: &Path) -> ProtocolError {
    let path_text = path.display().to_string();
    if is_disk_full(error) {
        ProtocolError::new(
            ErrorCode::HostDiskFull,
            format!("cannot write {path_text}: {error}"),
        )
        .with_details(json!({"path": path_text, "os_error": error.raw_os_error()}))
    } else {
        ProtocolError::new(
            ErrorCode::ArtifactsInvalid,
            format!("cannot write {path_text}: {error}"),
        )
        .with_hint(
            "The artifacts path could not be written but the host disk is not full. \
             Check permissions and that --artifacts is inside the workspace.",
        )
        .with_details(json!({"path": path_text, "os_error": error.raw_os_error()}))
    }
}

/// The compact session-exit facts stored in a verdict / engine report.
pub fn session_exit_summary(doc: &Value, artifacts: &Path) -> Value {
    session_exit_facts(doc, artifacts)
}

/// Attach a session's exit record to an existing protocol error.
///
/// If the error is still `INTERNAL` and the record names a concrete cause, the
/// error is re-classified: `INTERNAL` is never kept when a specific cause is
/// known. Called on the paths where the CLI builds the envelope itself (start
/// refusal), so the facts reach a caller even when no step ran.
pub fn attach_session_exit(error: &mut ProtocolError, artifacts: &Path) {
    let Some(doc) = read_session_exit(artifacts) else {
        let mut details = error.details.clone().unwrap_or_else(|| json!({}));
        if let Some(object) = details.as_object_mut() {
            object.insert("session_exit".to_string(), Value::Null);
            object.insert(
                "session_exit_path".to_string(),
                json!(session_exit_path(artifacts).display().to_string()),
            );
        }
        error.details = Some(details);
        return;
    };
    let mut facts = session_exit_facts(&doc, artifacts);
    let crash = crash_record_for_details(&facts);
    if error.code == ErrorCode::Internal {
        if let Some((code, _)) = classify_session_exit(artifacts) {
            let mut message = error.message.clone();
            if code == ErrorCode::AppCrashed {
                if let Some(headline) = crash_headline(&facts) {
                    if !message.contains(&headline) {
                        message = format!("{}: {headline}", message.trim_end_matches([':', ' ']));
                    }
                }
            }
            *error = ProtocolError::new(code, message);
        }
    }
    strip_duplicate_crash_stacks(&mut facts);
    let mut details = error.details.clone().unwrap_or_else(|| json!({}));
    if let Some(object) = details.as_object_mut() {
        if let Some(crash) = crash {
            object.insert("crash".to_string(), crash);
        }
        object.insert("session_exit".to_string(), facts);
        object.insert(
            "session_exit_path".to_string(),
            json!(session_exit_path(artifacts).display().to_string()),
        );
    }
    attach_abi_facts(&mut details, &doc);
    error.details = Some(details);
}

/// Install the CLI panic hook: a harness panic must leave a structured
/// `HOST_PANIC` envelope on stderr, never exit 101 with empty stderr.
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let panic = info.to_string();
        let error = ProtocolError::new(
            ErrorCode::HostPanic,
            format!("the raydo harness panicked: {panic}"),
        )
        .with_details(json!({
            "session_exit": {
                "outcome": "crash",
                "code": "HOST_PANIC",
                "retryable": false,
                "panic": panic,
                "stage": Value::Null,
            }
        }));
        let envelope = json!({
            "request_id": format!("req_panic_{}", std::process::id()),
            "ok": false,
            "status": "error",
            "backend": "raydo-native",
            "fidelity": "native-runtime",
            "capabilities_used": [],
            "error": error,
            "metrics": {"wall_ms": 0},
        });
        eprintln!("raydo: HOST_PANIC: {info}");
        eprintln!(
            "{}",
            serde_json::to_string(&envelope)
                .unwrap_or_else(|_| "{\"error\":\"HOST_PANIC\"}".into())
        );
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FB6 (6): an implicit-intent `startActivity` gets its own hint, because the
    /// generic taxonomy hint ("avoid the API / mark unsupported") does not tell an
    /// agent *why* the screen is unreachable or what to assert instead.
    #[test]
    fn implicit_intent_start_activity_has_a_dedicated_hint() {
        let dir = std::env::temp_dir().join(format!("raydo-failure-fb6-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let error = art_error(
            "UNSUPPORTED_ANDROID_API",
            "the app called android.app.IActivityTaskManager.startActivity and the launcher has \
             no multi-Activity path (the request has no explicit component and Raydo has no \
             package-manager Intent resolution; no Activity was fabricated)",
            &dir,
        );
        assert_eq!(error.code, ErrorCode::UnsupportedAndroidApi);
        assert!(
            error.hint.contains("no other apps"),
            "the dedicated hint must say no other apps exist in the guest: {}",
            error.hint
        );
        assert!(error.hint.contains("assert up to the intent"));
        // A different UNSUPPORTED_ANDROID_API (a real API gap) keeps the generic
        // hint: the special case must not swallow every unsupported API.
        let generic = art_error(
            "UNSUPPORTED_ANDROID_API",
            "android.view.SurfaceControl.Transaction#setDropInputMode is not implemented",
            &dir,
        );
        assert!(!generic.hint.contains("no other apps"), "{}", generic.hint);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crash_failure_keeps_one_stack_copy_and_the_session_exit_path() {
        let dir = std::env::temp_dir().join(format!("raydo-crash-stack-{}", std::process::id()));
        let frames = dir.join("art-frames");
        std::fs::create_dir_all(&frames).unwrap();
        let frame = "dev.raydo.fixture.MainActivity.crash(MainActivity.java:42)";
        let guest_crash = format!(
            "RAYDOLAUNCH {{\"outcome\":\"crash\",\"code\":\"LOOPER_THREW\",\
             \"exception\":\"java.lang.IllegalStateException\",\"message\":\"boom\",\
             \"stack\":[\"{frame}\",\"android.os.Looper.loop(Looper.java:294)\"],\
             \"causes\":[{{\"class\":\"java.lang.IllegalStateException\",\"stack\":[\"{frame}\"]}}]}}"
        );
        let doc = json!({
            "outcome": "crash",
            "code": "GUEST_EXIT_AFTER_RESUME",
            "stage": "teardown-evidence",
            "guest_exit": 1,
            "guest_signal": null,
            "guest_crash": guest_crash,
            "guest_crash_detail": {
                "outcome": "crash",
                "code": "LOOPER_THREW",
                "exception": "java.lang.IllegalStateException",
                "message": "boom",
                "stack": [frame, "android.os.Looper.loop(Looper.java:294)"],
                "causes": [
                    {"class": "java.lang.IllegalStateException", "message": "boom", "stack": [frame]},
                    {"class": "java.lang.IllegalStateException", "message": "boom", "stack": [frame]}
                ]
            },
            "stderr_tail": [
                "raydo-art: guest: RAYDOLAUNCH MARK ready",
                format!("raydo-art: guest: {guest_crash}")
            ]
        });
        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
        let error = art_error("GUEST_EXIT_AFTER_RESUME", "exited", &dir);
        let details = error.details.as_ref().expect("details");
        let text = serde_json::to_string(details).unwrap();
        assert_eq!(text.matches(frame).count(), 1, "{text}");
        assert_eq!(
            details["session_exit_path"],
            json!(session_exit_path(&dir).display().to_string())
        );
        assert_eq!(details["crash"]["stack"][0], json!(frame));
        assert!(details["session_exit"]["guest_crash_detail"]
            .get("stack")
            .is_none(), "{details}");
        assert!(details["crash"]["causes"][0].get("stack").is_none(), "{details}");
        assert!(details["crash"]["root_cause"].get("stack").is_none(), "{details}");
        assert!(details["session_exit"]["guest_crash_detail"]["causes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|cause| cause.get("stack").is_none()), "{details}");
        let raw = std::fs::read_to_string(session_exit_path(&dir)).unwrap();
        assert!(raw.contains("MainActivity.java:42"), "{raw}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsupported_api_crash_fills_session_exit_unsupported_apis() {
        let dir = std::env::temp_dir().join(format!("raydo-failure-unsupported-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let reply = json!({
            "ok": false,
            "cmd": "key",
            "code": "UNSUPPORTED_ANDROID_API",
            "error": "the app called an unimplemented API",
            "unsupported": {
                "code": "UNSUPPORTED_ANDROID_API",
                "call": "android.view.Fake#refuse",
                "detail": "not implemented"
            }
        });
        let error = art_error_with_reply(
            "UNSUPPORTED_ANDROID_API",
            "the app called an unimplemented API",
            &dir,
            Some(&reply),
        );
        assert_eq!(error.code, ErrorCode::UnsupportedAndroidApi);
        let details = error.details.as_ref().expect("details");
        assert_eq!(
            details["session_exit"]["unsupported_apis"][0]["call"],
            json!("android.view.Fake#refuse"),
            "{details}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn home_unavailable_hint_names_the_launcher_module() {
        let dir = std::env::temp_dir().join(format!("raydo-failure-home-{}", std::process::id()));
        let error = art_error(
            "HOME_UNAVAILABLE",
            "no installed package handles action MAIN",
            &dir,
        );
        assert_eq!(error.code, ErrorCode::UnsupportedAndroidApi);
        assert!(error.hint.contains("system.launcher:real"), "{}", error.hint);
    }

    #[test]
    fn every_art_code_maps_explicitly_and_host_codes_are_retryable() {
        for (code, expected) in [
            ("HOST_DISK_FULL", ErrorCode::HostDiskFull),
            ("HOST_PANIC", ErrorCode::HostPanic),
            ("HOST_MEMORY_LIMIT", ErrorCode::HostMemoryLimit),
            ("SECCOMP_UNAVAILABLE", ErrorCode::SeccompUnavailable),
            ("GUEST_EXITED", ErrorCode::GuestExited),
            ("GUEST_KILLED_BY_SIGNAL", ErrorCode::GuestExited),
            ("NO_LIVE_FRAME", ErrorCode::NoFreshFrame),
            ("POST_RESUME_NOT_READY", ErrorCode::NoFreshFrame),
            ("TIMEOUT", ErrorCode::Timeout),
            ("NO_FRESH_FRAME", ErrorCode::NoFreshFrame),
            ("ART_FATAL_CHECK", ErrorCode::AppCrashed),
            ("BAD_REQUEST", ErrorCode::InvalidArgument),
            ("GUEST_TIME_FAILED", ErrorCode::InvalidArgument),
            ("GUEST_CONFIG_FAILED", ErrorCode::InvalidArgument),
            ("INPUT_NOT_HANDLED", ErrorCode::InputNotHandled),
            ("START_NOT_FOUND", ErrorCode::InvalidArgument),
            ("PICKER_REQUESTER_GONE", ErrorCode::InvalidArgument),
            ("PICKER_ALREADY_ANSWERED", ErrorCode::InvalidArgument),
            ("HOME_UNAVAILABLE", ErrorCode::UnsupportedAndroidApi),
            ("JOB_START_TIMEOUT", ErrorCode::Timeout),
            ("JOB_STOP_TIMEOUT", ErrorCode::Timeout),
            ("CONSTRAINT_UNSATISFIED", ErrorCode::AssertionFailed),
            (
                "UNSUPPORTED_ACTIVITY_NOT_RESIZABLE",
                ErrorCode::UnsupportedAndroidApi,
            ),
            // ABIGATE: the launcher's pre-guest ABI gate is its own code, not a
            // guest death.
            ("UNSUPPORTED_ABI", ErrorCode::UnsupportedAbi),
            ("SYSTEM_APK_MISSING", ErrorCode::SystemApkMissing),
            ("WEBVIEW_ENGINE_UNAVAILABLE", ErrorCode::WebViewEngineUnavailable),
            ("UNSUPPORTED_CONFIGURATION", ErrorCode::UnsupportedConfiguration),
        ] {
            assert_eq!(map_art_code(code), expected, "{code}");
            assert!(is_known_art_code(code), "{code} must be registered");
        }
        assert!(ErrorCode::HostDiskFull.retryable());
        assert!(ErrorCode::WebViewEngineUnavailable.retryable());
        assert!(!ErrorCode::HostPanic.retryable());
        assert!(!ErrorCode::GuestExited.retryable());
        assert!(!is_known_art_code("SOMETHING_NEW"));
    }

    /// The art reply `NO_FRESH_FRAME` is the plain frame-missing failure: an
    /// infrastructure timeout class, retryable, with the wait-and-retry hint.
    /// Only the engine's own record that an input removed the app's last window
    /// turns it into the non-retryable task-finished failure.
    #[test]
    fn a_plain_missing_frame_stays_a_retryable_infra_timeout() {
        let dir = std::env::temp_dir().join(format!("raydo-nff-plain-{}", std::process::id()));
        for code in ["NO_FRESH_FRAME", "NO_LIVE_FRAME", "POST_RESUME_NOT_READY"] {
            let error = art_error(code, "C1 has stored no buffer yet", &dir);
            assert_eq!(error.code, ErrorCode::NoFreshFrame, "{code}");
            assert_eq!(error.class, raydo_protocol::error::ErrorClass::InfraTimeout);
            assert!(error.retryable, "{code}");
            assert_ne!(error.hint, raydo_protocol::NO_FRAME_TASK_FINISHED_HINT);
            assert!(error
                .details
                .as_ref()
                .is_some_and(|details| details.get(raydo_protocol::TASK_FINISHED_DETAIL).is_none()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_launcher_that_refuses_to_start_names_its_own_reason() {
        let stderr = "raydo-art: guards rss_max=2048MiB\n\
                      raydo-art: MEMORY_CGROUP_UNAVAILABLE: systemd-run cannot create a scope: bus\n";
        assert_eq!(
            launcher_refusal(stderr),
            Some((
                ErrorCode::ConfinementUnavailable,
                "MEMORY_CGROUP_UNAVAILABLE",
                "systemd-run cannot create a scope: bus"
            ))
        );
        assert_eq!(launcher_refusal("raydo-art: tool failed: aapt2\n"), None);
    }

    /// ABIGATE: an ABI refusal before the guest keeps its inventory where the
    /// documented contract puts it (`details.apk_abis`, `details.host_abi`,
    /// `details.libs_sample`), maps to `UNSUPPORTED_ABI` rather than
    /// `GUEST_EXITED`/`INTERNAL`, and is not retryable.
    #[test]
    fn the_abi_gate_refusal_carries_its_inventory_and_is_not_a_guest_death() {
        let dir = std::env::temp_dir().join(format!("raydo-abigate-{}", std::process::id()));
        let frames = dir.join("art-frames");
        std::fs::create_dir_all(&frames).unwrap();
        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"unsupported","code":"UNSUPPORTED_ABI","stage":"native-libs",
                "guest_exit":null,"guest_signal":null,
                "abi":{"apk_abis":["arm64-v8a"],"host_abi":"x86_64",
                       "libs_sample":["lib/arm64-v8a/libfoo.so"]}}"#,
        )
        .unwrap();

        let error = art_error("UNSUPPORTED_ABI", "no x86_64 libs", &dir);
        assert_eq!(error.code, ErrorCode::UnsupportedAbi);
        assert!(!error.retryable, "an ABI mismatch is not transient");
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["apk_abis"], json!(["arm64-v8a"]));
        assert_eq!(details["host_abi"], json!("x86_64"));
        assert_eq!(details["libs_sample"], json!(["lib/arm64-v8a/libfoo.so"]));
        assert_eq!(details["art_code"], json!("UNSUPPORTED_ABI"));
        assert_eq!(details["session_exit"]["stage"], json!("native-libs"));

        // The session's own record classifies the same way, so no path can fall
        // back to `INTERNAL` for it.
        let (code, facts) = classify_session_exit(&dir).expect("a failure record");
        assert_eq!(code, ErrorCode::UnsupportedAbi);
        assert_eq!(facts["abi"]["host_abi"], json!("x86_64"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn child_exit_status_is_classified_never_internal() {
        use std::os::unix::process::ExitStatusExt;
        // A launcher SIGKILLed (memcg OOM, watchdog, parent kill path) has a
        // signal and no exit code; that is the W53 case.
        let killed = std::process::ExitStatus::from_raw(9); // SIGKILL
        let (code, facts) = classify_child_exit(killed).expect("a signalled child is classified");
        assert_eq!(code, ErrorCode::GuestExited);
        assert_eq!(facts["guest_signal"], serde_json::json!(9));
        assert_eq!(facts["guest_exit"], serde_json::Value::Null);
        // A child that exited with a code is classified too.
        let exited = std::process::ExitStatus::from_raw(1 << 8);
        let (code, facts) = classify_child_exit(exited).expect("an exited child is classified");
        assert_eq!(code, ErrorCode::GuestExited);
        assert_eq!(facts["guest_exit"], serde_json::json!(1));
    }

    #[test]
    fn session_exit_signal_facts_classify_the_cause() {
        let dir = std::env::temp_dir().join(format!("raydo-w46-classify-{}", std::process::id()));
        let frames = dir.join("art-frames");
        std::fs::create_dir_all(&frames).unwrap();
        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"crash","code":null,"stage":"guest-exec","guest_exit":null,"guest_signal":31}"#,
        )
        .unwrap();
        let (code, facts) = classify_session_exit(&dir).expect("a failure record");
        assert_eq!(code, ErrorCode::SeccompUnavailable);
        assert_eq!(facts["stage"], "guest-exec");
        assert_eq!(facts["guest_signal"], 31);

        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"ok","code":null,"guest_exit":0}"#,
        )
        .unwrap();
        assert!(
            classify_session_exit(&dir).is_none(),
            "a clean end is not a failure"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// G3f1: a launch that died before its first frame is *named*, not left as a
    /// bare exit code. Each class comes from the record, never from a guess.
    #[test]
    fn prelaunch_exit_classes_are_named_from_the_record() {
        // The pre-fix shape: exit 1, no crash record, a logd tail kept.
        let doc = serde_json::json!({
            "outcome": "crash", "code": "GUEST_EXITED", "stage": "teardown-evidence",
            "guest_exit": 1, "guest_signal": null, "native_crash": null,
            "logd_tail": ["I/ActivityManager: start", "E/AndroidRuntime: FATAL EXCEPTION: main"],
        });
        let facts = prelaunch_exit_facts(Some(&doc), None, None);
        assert_eq!(facts["class"], "guest-exited-before-first-frame");
        assert_eq!(facts["guest_exit"], 1);
        assert_eq!(facts["crash_record"], false);
        assert_eq!(facts["record"], "session-exit.json");
        assert!(
            facts["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("logd tail kept"),
            "{facts}"
        );
        assert!(facts["logd_tail_last"]
            .as_str()
            .unwrap_or_default()
            .contains("FATAL EXCEPTION"));

        // A signal death with a crash record is its own class.
        let doc = serde_json::json!({
            "outcome": "crash", "code": "GUEST_KILLED_BY_SIGNAL",
            "guest_signal": 11, "guest_exit": null,
            "native_crash": {"fault_addr": "0x1"},
        });
        let facts = prelaunch_exit_facts(Some(&doc), None, None);
        assert_eq!(facts["class"], "guest-signal-crash");
        assert_eq!(facts["crash_record"], true);

        // No record at all: the child's own status still classifies it.
        let facts = prelaunch_exit_facts(None, Some(1), None);
        assert_eq!(facts["class"], "guest-exited-before-first-frame");
        assert_eq!(facts["record"], "child exit status");

        // Nothing at all is said to be unclassified, never guessed.
        let facts = prelaunch_exit_facts(None, None, None);
        assert_eq!(facts["class"], "unclassified-guest-death");

        // An exit 0 before the first frame is the app ending itself.
        let doc = serde_json::json!({"outcome": "ok", "guest_exit": 0});
        assert_eq!(
            prelaunch_exit_facts(Some(&doc), None, None)["class"],
            "guest-exited-zero"
        );
    }

    #[test]
    fn looper_crash_after_resume_is_app_crashed_with_the_exception() {
        let dir = std::env::temp_dir().join(format!("raydo-crash-looper-{}", std::process::id()));
        let frames = dir.join("art-frames");
        std::fs::create_dir_all(&frames).unwrap();
        let doc = json!({
            "outcome": "crash",
            "code": "GUEST_EXIT_AFTER_RESUME",
            "stage": "teardown-evidence",
            "guest_exit": 1,
            "guest_signal": null,
            "guest_crash_detail": {
                "outcome": "crash",
                "code": "LOOPER_THREW",
                "activity_resumed": true,
                "exception": "java.lang.RuntimeException",
                "message": "java.lang.RuntimeException: V1_TEST_CRASH_BOOM",
                "stack": [
                    "dev.raydo.v1crash.MainActivity.lambda$onCreate$0(MainActivity.java:20)",
                    "android.os.Handler.handleCallback(Handler.java:958)",
                    "android.os.Looper.loop(Looper.java:294)"
                ],
                "causes": []
            }
        });
        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
        let (code, facts) = classify_session_exit(&dir).expect("a crash record");
        assert_eq!(code, ErrorCode::AppCrashed);
        assert_eq!(
            facts["guest_crash_detail"]["code"],
            json!("LOOPER_THREW")
        );
        let summary = crash_summary(&facts).expect("a crash summary");
        assert!(summary.contains("java.lang.RuntimeException"), "{summary}");
        assert!(summary.contains("V1_TEST_CRASH_BOOM"), "{summary}");
        assert!(summary.contains("MainActivity.lambda$onCreate$0"), "{summary}");
        assert!(summary.contains("Handler.handleCallback"), "{summary}");
        let record = crash_record(&facts).expect("a crash record object");
        assert_eq!(record["exception"], json!("java.lang.RuntimeException"));
        assert_eq!(record["fatal"], json!(true));
        assert_eq!(record["stack"].as_array().map(Vec::len), Some(3));

        let error = art_error("GUEST_EXIT_AFTER_RESUME", "exited", &dir);
        assert_eq!(error.code, ErrorCode::AppCrashed);
        assert_eq!(error.class, raydo_protocol::error::ErrorClass::AppCrash);
        assert!(error.message.contains("V1_TEST_CRASH_BOOM"), "{}", error.message);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["crash"]["exception"], json!("java.lang.RuntimeException"));
        assert_eq!(details["session_exit"]["code"], json!("GUEST_EXIT_AFTER_RESUME"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_signal_crash_maps_to_app_crashed_not_guest_exited() {
        let dir = std::env::temp_dir().join(format!("raydo-crash-native-{}", std::process::id()));
        let frames = dir.join("art-frames");
        std::fs::create_dir_all(&frames).unwrap();
        let doc = json!({
            "outcome": "crash",
            "code": "GUEST_KILLED_BY_SIGNAL",
            "stage": "teardown-evidence",
            "guest_exit": null,
            "guest_signal": 11,
            "guest_crash_detail": null,
            "native_crash": {
                "signal": 11,
                "signal_name": "SIGSEGV",
                "fault_addr": "0x0",
                "thread": {"tid": 7, "name": "main"},
                "summary": "SIGSEGV (11) fault_addr=0x0 in thread 7 \"main\": /data/app-lib/x86_64/libfoo.so (foo+0x10)",
                "frames": [
                    {"index": 0, "pc": "0000000000001000", "map": "/data/app-lib/x86_64/libfoo.so", "symbol": "foo+0x10", "offset": null},
                    {"index": 1, "pc": "0000000000002000", "map": "/data/app-lib/x86_64/libbar.so", "symbol": "bar+0x20", "offset": null}
                ]
            }
        });
        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            serde_json::to_vec(&doc).unwrap(),
        )
        .unwrap();
        let (code, facts) = classify_session_exit(&dir).expect("a crash record");
        assert_eq!(code, ErrorCode::AppCrashed);
        let summary = crash_summary(&facts).expect("a crash summary");
        assert!(summary.contains("SIGSEGV"), "{summary}");
        assert!(summary.contains("libfoo.so"), "{summary}");
        assert!(summary.contains("libbar.so"), "{summary}");
        let record = crash_record(&facts).expect("a crash record object");
        assert_eq!(record["exception"], json!("SIGSEGV"));
        assert_eq!(record["native_crash"]["signal"], json!(11));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_or_unexplained_exits_still_fall_back_to_guest_exited() {
        let dir = std::env::temp_dir().join(format!("raydo-crash-fallback-{}", std::process::id()));
        let frames = dir.join("art-frames");
        std::fs::create_dir_all(&frames).unwrap();
        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"crash","code":"GUEST_EXIT_AFTER_RESUME","guest_exit":1,"guest_signal":null,"guest_crash_detail":null,"native_crash":null}"#,
        )
        .unwrap();
        let (code, facts) = classify_session_exit(&dir).expect("a failure record");
        assert_eq!(code, ErrorCode::GuestExited);
        assert!(crash_record(&facts).is_none());

        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"crash","code":"GUEST_KILLED_BY_SIGNAL","guest_exit":null,"guest_signal":9}"#,
        )
        .unwrap();
        let (code, _) = classify_session_exit(&dir).expect("a signal record");
        assert_eq!(code, ErrorCode::GuestExited);

        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"crash","code":"GUEST_KILLED_BY_SIGNAL","guest_exit":null,"guest_signal":31}"#,
        )
        .unwrap();
        let (code, _) = classify_session_exit(&dir).expect("a seccomp record");
        assert_eq!(code, ErrorCode::SeccompUnavailable);

        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"crash","code":"GUEST_KILLED_BY_SIGNAL","guest_exit":null,"guest_signal":5}"#,
        )
        .unwrap();
        let (code, facts) = classify_session_exit(&dir).expect("a SIGTRAP record");
        assert_eq!(code, ErrorCode::AppCrashed);
        assert!(crash_summary(&facts)
            .unwrap_or_default()
            .contains("SIGTRAP"));

        std::fs::write(
            frames.join(SESSION_EXIT_FILE),
            r#"{"outcome":"crash","code":"GUEST_EXIT_AFTER_RESUME","guest_exit":1,"guest_crash_detail":{"outcome":"crash","code":"ART_CRASH","exception":"art_aborter","message":"art_aborter: Check failed: foo","stack":["art::Runtime::Abort"]}}"#,
        )
        .unwrap();
        let (code, facts) = classify_session_exit(&dir).expect("an ART crash");
        assert_eq!(code, ErrorCode::AppCrashed);
        assert!(crash_summary(&facts)
            .unwrap_or_default()
            .contains("Check failed"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn art_error_always_exposes_session_exit_for_its_hint() {
        let dir = std::env::temp_dir().join(format!("raydo-error-hint-{}", std::process::id()));
        let error = art_error("GUEST_EXITED", "gone", &dir);
        let details = error.details.as_ref().expect("details");
        assert!(details.get("session_exit").is_some());
        assert!(details["session_exit"].is_null());
    }

    #[test]
    fn unsupported_abi_hint_names_the_missing_translator_component() {
        let dir = std::env::temp_dir().join(format!("raydo-error-arm64-{}", std::process::id()));
        let reply = json!({
            "ok": false,
            "code": "UNSUPPORTED_ABI",
            "outcome": "unsupported",
            "arm64_missing": "system/lib64/libndk_translation.so"
        });
        let error = art_error_with_reply("UNSUPPORTED_ABI", "no arm64", &dir, Some(&reply));
        assert_eq!(error.code, ErrorCode::UnsupportedAbi);
        let hint = &error.hint;
        assert!(hint.contains("system/lib64/libndk_translation.so"), "{hint}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_terminal_replies_do_not_fabricate_session_exit_facts() {
        let dir = std::env::temp_dir().join(format!("raydo-reply-facts-{}", std::process::id()));
        let bad = json!({"ok": false, "code": "BAD_REQUEST", "error": "bad"});
        let error = art_error_with_reply("BAD_REQUEST", "bad", &dir, Some(&bad));
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        let details = error.details.as_ref().expect("details");
        assert!(details["session_exit"].is_null(), "{details}");
        assert!(details.get("crash").is_none(), "{details}");

        let clean = json!({"ok": true, "code": "GUEST_EXITED"});
        let error = art_error_with_reply("GUEST_EXITED", "gone", &dir, Some(&clean));
        let details = error.details.as_ref().expect("details");
        assert!(details["session_exit"].is_null(), "{details}");

        let terminal = json!({"ok": false, "code": "GUEST_EXITED", "guest_exit": 1});
        let error = art_error_with_reply("GUEST_EXITED", "gone", &dir, Some(&terminal));
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["session_exit"]["guest_exit"], json!(1));
        assert!(details["session_exit"]["outcome"].is_null(), "{details}");
        assert!(error.message.starts_with("raydo-art: GUEST_EXITED:"), "{}", error.message);

        let crash_reply = json!({
            "ok": false,
            "code": "GUEST_EXITED",
            "guest_exit": 1,
            "guest_crash_detail": {
                "outcome": "crash",
                "code": "LOOPER_THREW",
                "exception": "java.lang.IllegalStateException",
                "message": "boom",
                "stack": ["a.B.c(B.java:1)"]
            }
        });
        let error = art_error_with_reply("GUEST_EXITED", "gone", &dir, Some(&crash_reply));
        assert_eq!(error.code, ErrorCode::AppCrashed);
        assert!(error.message.starts_with("raydo-art: APP_CRASHED:"), "{}", error.message);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["art_code"], json!("GUEST_EXITED"));
        assert!(error.message.contains("boom"), "{}", error.message);
    }
}
