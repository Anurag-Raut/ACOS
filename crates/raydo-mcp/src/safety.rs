//! Path and argument safety.
//!
//! Every path argument is resolved and checked against an allow-list of roots
//! before it reaches the backend. `..` components are rejected outright,
//! symlinks are resolved, and an existing file must live under a root. For
//! output paths that do not exist yet, the nearest existing ancestor is checked.

use std::path::{Component, Path, PathBuf};

use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError,
};
use serde_json::{json, Value};

/// Maximum accepted length of a single string argument.
pub const DEFAULT_MAX_ARG_CHARS: usize = 8 * 1024;

/// MCP tool arguments that name a filesystem path (FB5).
///
/// The MCP server's cwd is the **client's** cwd only by accident: an agent that
/// writes `out/counter` means *its own* directory, and the server resolves it
/// against wherever it was started. A relative path is therefore refused with
/// the absolute path the server would have used, so the agent can decide.
pub const PATH_ARG_FIELDS: &[&str] = &["apk", "test_apk", "scenario", "artifacts", "host_path", "from_file"];

/// The first relative path argument in `args`: `(field, raw, resolved)`.
#[must_use]
pub fn relative_path_arg(args: &Value) -> Option<(String, String, PathBuf)> {
    for field in PATH_ARG_FIELDS {
        if let Some(found) = relative_path_field(args.get(*field), field) {
            return Some(found);
        }
    }
    if let Some(items) = args.get("splits").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            if let Some(found) = relative_path_field(Some(item), &format!("splits[{index}]")) {
                return Some(found);
            }
        }
    }
    if let Some(items) = args.get("app_files").and_then(Value::as_array) {
        for (index, item) in items.iter().enumerate() {
            if let Some(found) = relative_path_field(
                item.get("host_path"),
                &format!("app_files[{index}].host_path"),
            ) {
                return Some(found);
            }
        }
    }
    None
}

fn relative_path_field(
    value: Option<&Value>,
    label: &str,
) -> Option<(String, String, PathBuf)> {
    let raw = value.and_then(Value::as_str)?;
    if raw.trim().is_empty() || Path::new(raw).is_absolute() {
        return None;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let resolved = cwd.join(raw);
    Some((label.to_string(), raw.to_string(), resolved))
}

/// `INVALID_ARGUMENT` for a relative path argument, with the resolved absolute
/// path in `details` and a hint that names the real cause (FB5).
#[must_use]
pub fn relative_path_envelope(
    request_id: &str,
    args: &Value,
    fidelity: Fidelity,
) -> Option<Envelope> {
    let (field, raw, resolved) = relative_path_arg(args)?;
    let cwd = std::env::current_dir()
        .map(|dir| dir.display().to_string())
        .unwrap_or_else(|_| "?".to_string());
    Some(
        Envelope::failure(
            request_id,
            ProtocolBackend::RaydoNative,
            fidelity,
            ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!(
                    "invalid argument `{field}`: `{raw}` is relative; it would resolve to \
                     `{}` (the MCP server's cwd is `{cwd}`), not to a path in your shell",
                    resolved.display()
                ),
            )
            .with_details(json!({
                "field": field,
                "reason": "relative_path",
                "argument": raw,
                "resolved_path": resolved.display().to_string(),
                "server_cwd": cwd,
            }))
            .with_hint(
                "pass an absolute path (`std::env::current_dir().join(..)` on your side); the \
                 MCP server's working directory is not your shell's",
            ),
            Metrics::wall_ms(0),
        )
        .with_session_id(
            args.pointer("/base/session_id")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ),
    )
}

pub fn allowed_roots_hint(roots: &[PathBuf]) -> String {
    if roots.is_empty() {
        return "No allowed roots are configured; set RAYDO_ALLOWED_ROOTS to a directory containing the file and retry.".to_string();
    }
    let names = roots
        .iter()
        .map(|root| root.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "Use a path inside the allowed roots ({names}). Absolute paths outside them, `..` and symlink escapes are rejected."
    )
}

/// Validate one path argument against `roots` and return its canonical form.
///
/// `roots` must already be canonical.
pub fn validate_path(raw: &str, roots: &[PathBuf]) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("path must not be empty".to_string());
    }
    if raw.contains('\0') {
        return Err("path must not contain NUL".to_string());
    }
    let path = Path::new(raw);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("path `{raw}` contains a `..` component"));
    }

    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot resolve the working directory: {e}"))?
            .join(path)
    };

    let canonical =
        canonicalize_lenient(&absolute).map_err(|e| format!("cannot resolve path `{raw}`: {e}"))?;

    if roots.is_empty() {
        return Err("no allowed roots are configured".to_string());
    }
    if !roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(format!(
            "path `{raw}` resolves outside the allowed roots ({})",
            roots
                .iter()
                .map(|r| r.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(canonical)
}

pub const MAX_TEXT_FILE_BYTES: u64 = 256 * 1024;

pub fn read_text_file(raw: &str, roots: &[PathBuf]) -> Result<String, String> {
    use std::io::Read;

    let path = validate_path(raw, roots)?;
    let file = std::fs::File::open(&path)
        .map_err(|e| format!("cannot open text file `{}`: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot stat text file `{}`: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "text file `{}` is not a regular file",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_TEXT_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("cannot read text file `{}`: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_TEXT_FILE_BYTES {
        return Err(format!(
            "text file `{}` is larger than the {MAX_TEXT_FILE_BYTES}-byte limit",
            path.display()
        ));
    }
    if bytes.ends_with(b"\n") {
        bytes.pop();
        if bytes.ends_with(b"\r") {
            bytes.pop();
        }
    }
    String::from_utf8(bytes)
        .map_err(|_| format!("text file `{}` is not valid UTF-8", path.display()))
}

/// Canonicalize a path, falling back to canonicalizing its nearest existing
/// ancestor and re-appending the missing tail. This lets not-yet-created output
/// directories be validated without permitting escapes.
fn canonicalize_lenient(path: &Path) -> std::io::Result<PathBuf> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Ok(canonical);
    }
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no existing ancestor for {}", path.display()),
            ));
        };
        if let Some(name) = current.file_name() {
            missing.push(name.to_os_string());
        }
        if let Ok(canonical) = std::fs::canonicalize(&parent) {
            let mut result = canonical;
            for name in missing.iter().rev() {
                result.push(name);
            }
            return Ok(result);
        }
        current = parent;
    }
}

/// Recursively check that no string argument exceeds `max_chars`, and that the
/// argument tree is not absurdly deep/wide.
pub fn check_arg_limits(value: &serde_json::Value, max_chars: usize) -> Result<(), String> {
    check_arg_limits_at(value, max_chars, 0, &mut 0)
}

fn check_arg_limits_at(
    value: &serde_json::Value,
    max_chars: usize,
    depth: usize,
    nodes: &mut usize,
) -> Result<(), String> {
    if depth > 32 {
        return Err("arguments are nested too deeply".to_string());
    }
    *nodes += 1;
    if *nodes > 100_000 {
        return Err("arguments contain too many values".to_string());
    }
    match value {
        serde_json::Value::String(s) => {
            if s.chars().count() > max_chars {
                return Err(format!("a string argument exceeds {max_chars} characters"));
            }
            Ok(())
        }
        serde_json::Value::Array(items) => {
            if items.len() > 100_000 {
                return Err("an argument array is too large".to_string());
            }
            for item in items {
                check_arg_limits_at(item, max_chars, depth + 1, nodes)?;
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                if key.chars().count() > max_chars {
                    return Err(format!("an object key exceeds {max_chars} characters"));
                }
                check_arg_limits_at(item, max_chars, depth + 1, nodes)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_parent_dir_and_outside_paths() {
        let root = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        assert!(validate_path("../etc/passwd", std::slice::from_ref(&root)).is_err());
        assert!(validate_path("/etc/passwd", std::slice::from_ref(&root)).is_err());
        assert!(validate_path("", std::slice::from_ref(&root)).is_err());
    }

    #[test]
    fn accepts_paths_under_a_root() {
        let root = std::fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let ok = validate_path("Cargo.toml", std::slice::from_ref(&root)).unwrap();
        assert!(ok.starts_with(&root));
        // A not-yet-existing file under the root is accepted.
        let future = validate_path("does/not/exist/yet.json", std::slice::from_ref(&root)).unwrap();
        assert!(future.starts_with(&root));
    }

    #[test]
    fn read_text_file_reads_only_inside_the_allowed_roots() {
        let dir = std::env::temp_dir().join(format!("raydo-secret-file-{}", std::process::id()));
        let root = dir.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("secret.txt");
        std::fs::write(&file, "hunter2\n").unwrap();
        let roots = vec![std::fs::canonicalize(&root).unwrap()];
        assert_eq!(
            read_text_file(&file.display().to_string(), &roots).unwrap(),
            "hunter2"
        );
        let crlf = root.join("crlf.txt");
        std::fs::write(&crlf, "hunter2\r\n").unwrap();
        assert_eq!(
            read_text_file(&crlf.display().to_string(), &roots).unwrap(),
            "hunter2"
        );
        let two = root.join("two-newlines.txt");
        std::fs::write(&two, "hunter2\n\n").unwrap();
        assert_eq!(
            read_text_file(&two.display().to_string(), &roots).unwrap(),
            "hunter2\n"
        );
        assert!(read_text_file("/etc/hostname", &roots).is_err());
        assert!(read_text_file(&dir.join("missing.txt").display().to_string(), &roots).is_err());
        std::fs::write(root.join("binary.txt"), [0xff, 0xfe]).unwrap();
        assert!(read_text_file(&root.join("binary.txt").display().to_string(), &roots).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn arg_limits_apply_recursively() {
        let ok = serde_json::json!({"a": ["b", "c"]});
        assert!(check_arg_limits(&ok, 8).is_ok());
        let long = serde_json::json!({"a": "0123456789"});
        assert!(check_arg_limits(&long, 8).is_err());
    }

    #[test]
    fn allowed_roots_hint_names_every_root() {
        let roots = vec![PathBuf::from("/tmp/raydo-root-a"), PathBuf::from("/tmp/raydo-root-b")];
        let hint = allowed_roots_hint(&roots);
        assert!(hint.contains("/tmp/raydo-root-a"), "{hint}");
        assert!(hint.contains("/tmp/raydo-root-b"), "{hint}");
    }
}
