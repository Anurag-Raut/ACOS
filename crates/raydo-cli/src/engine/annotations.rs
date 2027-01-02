//! Per-session host-side visual annotation store (`raydo_annotations`).
//!
//! Annotations live purely in the Session Controller (`raydo serve`) alongside
//! each held session — 0 ms boot overhead, 0 MiB guest RAM, 0% idle CPU, and
//! zero guest window-stack contamination.
//!
//! Each annotation snapshots its own screen context (`activity`, `package`,
//! `display`, `bounds`, `nodes`, `comment`, `kind`, `created_ms`, and optional
//! `screenshot_path`) so multi-screen annotation batches stay intact as the
//! user navigates across Activities.
//!
//! `add` takes an optional `request_id` idempotency key: repeating it returns
//! the annotation the first `add` stored instead of storing a second one.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use raydo_protocol::ErrorCode;
use raydo_verify::BackendError;
use serde::Serialize;
use serde_json::{json, Value};

/// Maximum annotations retained per session (bounded memory / DoS cap).
pub const MAX_ANNOTATIONS_PER_SESSION: usize = 64;

/// Maximum decoded PNG payload size accepted for an annotation screenshot (4 MiB).
pub const MAX_ANNOTATION_PNG_BYTES: usize = 4 * 1024 * 1024;

/// Maximum comment or resolution-note byte length.
pub const MAX_ANNOTATION_COMMENT_BYTES: usize = 8 * 1024;

/// Maximum matched UI node snapshots attached to one annotation.
pub const MAX_ANNOTATION_NODES: usize = 32;

/// Maximum UTF-8 byte length for any projected string field inside a node snapshot.
pub const MAX_ANNOTATION_NODE_STR_BYTES: usize = 512;

/// Maximum total serialized JSON size across all `nodes` in one annotation (64 KiB).
pub const MAX_ANNOTATION_NODES_BYTES: usize = 64 * 1024;

/// Maximum `request_id` byte length.
pub const MAX_ANNOTATION_REQUEST_ID_BYTES: usize = 128;

/// How many of the newest `add` request ids a session remembers after their
/// annotations are gone, so a late retry cannot bring one back.
pub const MAX_REMEMBERED_REQUEST_IDS: usize = 256;

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Display dimensions stored with an annotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct DisplaySize {
    pub w: u32,
    pub h: u32,
}

/// Session metadata defaults used when an `add` call omits screen context.
#[derive(Clone, Debug, Default)]
pub struct AnnotationDefaults {
    pub activity: Option<String>,
    pub package: Option<String>,
    pub display: Option<DisplaySize>,
}

/// One visual annotation pinned to a specific screen snapshot.
#[derive(Clone, Debug, Serialize)]
pub struct Annotation {
    pub id: u64,
    pub kind: String,
    pub status: String,
    pub comment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[i32; 4]>,
    pub nodes: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display: Option<DisplaySize>,
    pub created_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screenshot_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

/// Bounded per-session annotation queue.
#[derive(Debug)]
pub struct AnnotationStore {
    next_id: u64,
    items: Vec<Annotation>,
    /// `(request_id, annotation id)` of the newest keyed adds, oldest first.
    recent_requests: VecDeque<(String, u64)>,
}

impl Default for AnnotationStore {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnotationStore {
    /// Create an empty store (zero allocations until the first annotation).
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            items: Vec::new(),
            recent_requests: VecDeque::new(),
        }
    }

    /// Execute one `raydo_annotations` action (`list`, `add`, `resolve`, `delete`, `clear`).
    pub fn apply(
        &mut self,
        args: &Value,
        artifacts_dir: &Path,
        defaults: AnnotationDefaults,
    ) -> Result<Value, BackendError> {
        let action = match args.get("action") {
            None | Some(Value::Null) => "list",
            Some(Value::String(s)) => s.trim(),
            Some(_) => {
                return Err(invalid_arg("`action` must be a string"));
            }
        };

        match action {
            "list" => self.list(args),
            "add" => self.add(args, artifacts_dir, defaults),
            "resolve" => self.resolve(args),
            "delete" => self.delete(args, artifacts_dir),
            "clear" => self.clear(args, artifacts_dir),
            other => Err(invalid_arg(format!(
                "unknown raydo_annotations action `{other}` (expected list, add, resolve, delete, or clear)"
            ))),
        }
    }

    fn counts(&self) -> (usize, usize, usize) {
        let open = self.items.iter().filter(|a| a.status == "open").count();
        let total = self.items.len();
        (open, total - open, total)
    }

    fn list(&self, args: &Value) -> Result<Value, BackendError> {
        let status = parse_status_filter(args.get("status"), "open")?;
        let filtered: Vec<&Annotation> = self
            .items
            .iter()
            .filter(|a| status == "all" || a.status == status)
            .collect();
        let (open_count, resolved_count, total_count) = self.counts();
        Ok(json!({
            "action": "list",
            "status": status,
            "annotations": filtered,
            "count": filtered.len(),
            "open_count": open_count,
            "resolved_count": resolved_count,
            "total_count": total_count,
        }))
    }

    fn add(
        &mut self,
        args: &Value,
        artifacts_dir: &Path,
        defaults: AnnotationDefaults,
    ) -> Result<Value, BackendError> {
        // Before the capacity cap and the other arguments: a retry of a stored
        // add must be answered even when the store has filled up since.
        let request_id = parse_request_id(args.get("request_id"))?;
        if let Some(replay) = request_id.as_deref().and_then(|key| self.replay_add(key)) {
            return Ok(replay);
        }

        if self.items.len() >= MAX_ANNOTATIONS_PER_SESSION {
            return Err(invalid_arg(format!(
                "annotation limit reached ({MAX_ANNOTATIONS_PER_SESSION} max per session); resolve, delete, or clear existing annotations first"
            )));
        }

        let comment = parse_required_text(args.get("comment"), "comment")?;
        let kind = parse_kind(args.get("kind"))?;
        let bounds = parse_bounds(args.get("bounds"))?;
        let nodes = parse_nodes(args.get("nodes"))?;
        let activity = parse_opt_nonempty_string(args.get("activity"), "activity")?
            .or(defaults.activity);
        let package = parse_opt_nonempty_string(args.get("package"), "package")?
            .or(defaults.package);
        let display = parse_display(args.get("display"))?.or(defaults.display);

        let id = self.next_id;
        let screenshot_path = match args.get("image_png_base64") {
            None | Some(Value::Null) => None,
            Some(Value::String(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    let bytes = decode_png_base64(trimmed)?;
                    Some(write_annotation_png(artifacts_dir, id, &bytes)?)
                }
            }
            Some(_) => {
                return Err(invalid_arg("`image_png_base64` must be a base64 string"));
            }
        };

        self.next_id = self.next_id.saturating_add(1);
        let annotation = Annotation {
            id,
            kind: kind.to_string(),
            status: "open".to_string(),
            comment,
            bounds,
            nodes,
            activity,
            package,
            display,
            created_ms: crate::live_registry::now_ms(),
            resolved_ms: None,
            resolution_note: None,
            screenshot_path,
            request_id: request_id.clone(),
        };
        if let Some(key) = request_id {
            if self.recent_requests.len() >= MAX_REMEMBERED_REQUEST_IDS {
                self.recent_requests.pop_front();
            }
            self.recent_requests.push_back((key, id));
        }
        let value = serde_json::to_value(&annotation).unwrap_or(Value::Null);
        self.items.push(annotation);
        let (open_count, resolved_count, total_count) = self.counts();
        Ok(json!({
            "action": "add",
            "annotation": value,
            "open_count": open_count,
            "resolved_count": resolved_count,
            "total_count": total_count,
        }))
    }

    /// The reply for an `add` whose `request_id` already stored an annotation:
    /// that annotation as it is now, or `removed` with its id once it is gone.
    /// `None` when the key is new.
    fn replay_add(&self, key: &str) -> Option<Value> {
        let (open_count, resolved_count, total_count) = self.counts();
        let mut reply = json!({
            "action": "add",
            "deduplicated": true,
            "open_count": open_count,
            "resolved_count": resolved_count,
            "total_count": total_count,
        });
        if let Some(item) = self
            .items
            .iter()
            .find(|a| a.request_id.as_deref() == Some(key))
        {
            reply["annotation"] = serde_json::to_value(item).unwrap_or(Value::Null);
        } else {
            let (_, id) = self.recent_requests.iter().find(|(seen, _)| seen == key)?;
            reply["removed"] = json!(true);
            reply["id"] = json!(id);
        }
        Some(reply)
    }

    fn resolve(&mut self, args: &Value) -> Result<Value, BackendError> {
        let id = parse_id(args.get("id"))?;
        let note = match args.get("resolution_note") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                if trimmed.len() > MAX_ANNOTATION_COMMENT_BYTES {
                    return Err(invalid_arg(format!(
                        "`resolution_note` exceeds {MAX_ANNOTATION_COMMENT_BYTES} bytes"
                    )));
                }
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            }
            Some(_) => return Err(invalid_arg("`resolution_note` must be a string")),
        };

        let Some(item) = self.items.iter_mut().find(|a| a.id == id) else {
            return Err(invalid_arg(format!("annotation #{id} not found")));
        };
        item.status = "resolved".to_string();
        item.resolved_ms = Some(crate::live_registry::now_ms());
        if note.is_some() {
            item.resolution_note = note;
        }
        let value = serde_json::to_value(&*item).unwrap_or(Value::Null);
        let (open_count, resolved_count, total_count) = self.counts();
        Ok(json!({
            "action": "resolve",
            "annotation": value,
            "open_count": open_count,
            "resolved_count": resolved_count,
            "total_count": total_count,
        }))
    }

    fn delete(&mut self, args: &Value, artifacts_dir: &Path) -> Result<Value, BackendError> {
        let id = parse_id(args.get("id"))?;
        let Some(pos) = self.items.iter().position(|a| a.id == id) else {
            return Err(invalid_arg(format!("annotation #{id} not found")));
        };
        let removed = self.items.remove(pos);
        cleanup_annotation_png(artifacts_dir, removed.screenshot_path.as_deref());
        let (open_count, resolved_count, total_count) = self.counts();
        Ok(json!({
            "action": "delete",
            "deleted_id": id,
            "open_count": open_count,
            "resolved_count": resolved_count,
            "total_count": total_count,
        }))
    }

    fn clear(&mut self, args: &Value, artifacts_dir: &Path) -> Result<Value, BackendError> {
        let status = parse_status_filter(args.get("status"), "all")?;
        let mut cleared = 0usize;
        let mut kept = Vec::with_capacity(self.items.len());
        for item in self.items.drain(..) {
            if status == "all" || item.status == status {
                cleanup_annotation_png(artifacts_dir, item.screenshot_path.as_deref());
                cleared += 1;
            } else {
                kept.push(item);
            }
        }
        self.items = kept;
        let (open_count, resolved_count, total_count) = self.counts();
        Ok(json!({
            "action": "clear",
            "status": status,
            "cleared": cleared,
            "open_count": open_count,
            "resolved_count": resolved_count,
            "total_count": total_count,
        }))
    }
}

fn invalid_arg(detail: impl Into<String>) -> BackendError {
    BackendError::Failed {
        code: ErrorCode::InvalidArgument,
        detail: detail.into(),
    }
}

fn parse_status_filter(value: Option<&Value>, default: &'static str) -> Result<&'static str, BackendError> {
    match value {
        None | Some(Value::Null) => Ok(default),
        Some(Value::String(s)) => match s.trim() {
            "open" => Ok("open"),
            "resolved" => Ok("resolved"),
            "all" => Ok("all"),
            other => Err(invalid_arg(format!(
                "invalid `status` `{other}` (expected open, resolved, or all)"
            ))),
        },
        Some(_) => Err(invalid_arg("`status` must be a string")),
    }
}

fn parse_kind(value: Option<&Value>) -> Result<&'static str, BackendError> {
    match value {
        None | Some(Value::Null) => Ok("element"),
        Some(Value::String(s)) => match s.trim() {
            "element" => Ok("element"),
            "box" => Ok("box"),
            "freehand" => Ok("freehand"),
            other => Err(invalid_arg(format!(
                "invalid `kind` `{other}` (expected element, box, or freehand)"
            ))),
        },
        Some(_) => Err(invalid_arg("`kind` must be a string")),
    }
}

fn parse_id(value: Option<&Value>) -> Result<u64, BackendError> {
    match value.and_then(Value::as_u64) {
        Some(id) if id >= 1 => Ok(id),
        _ => Err(invalid_arg("`id` must be a positive integer")),
    }
}

fn parse_request_id(value: Option<&Value>) -> Result<Option<String>, BackendError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => {
            Err(invalid_arg("`request_id` must not be empty"))
        }
        Some(Value::String(s)) if s.len() > MAX_ANNOTATION_REQUEST_ID_BYTES => Err(invalid_arg(
            format!("`request_id` exceeds {MAX_ANNOTATION_REQUEST_ID_BYTES} bytes"),
        )),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(invalid_arg("`request_id` must be a string")),
    }
}

fn parse_required_text(value: Option<&Value>, field: &str) -> Result<String, BackendError> {
    let Some(raw) = value.and_then(Value::as_str) else {
        return Err(invalid_arg(format!("`{field}` is required and must be a string")));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_arg(format!("`{field}` must not be empty")));
    }
    if trimmed.len() > MAX_ANNOTATION_COMMENT_BYTES {
        return Err(invalid_arg(format!(
            "`{field}` exceeds {MAX_ANNOTATION_COMMENT_BYTES} bytes"
        )));
    }
    Ok(trimmed.to_string())
}

fn parse_opt_nonempty_string(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<String>, BackendError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.len() > 512 {
                Err(invalid_arg(format!("`{field}` exceeds 512 bytes")))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err(invalid_arg(format!("`{field}` must be a string"))),
    }
}

fn parse_bounds(value: Option<&Value>) -> Result<Option<[i32; 4]>, BackendError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            if items.len() != 4 {
                return Err(invalid_arg(
                    "`bounds` must be a 4-element array [left, top, right, bottom]",
                ));
            }
            let mut coords = [0i32; 4];
            for (idx, item) in items.iter().enumerate() {
                let Some(num) = item.as_f64() else {
                    return Err(invalid_arg("`bounds` entries must be finite numbers"));
                };
                if !num.is_finite() || num < f64::from(i32::MIN) || num > f64::from(i32::MAX) {
                    return Err(invalid_arg("`bounds` entries must be finite 32-bit integers"));
                }
                coords[idx] = num.round() as i32;
            }
            let left = coords[0].min(coords[2]);
            let right = coords[0].max(coords[2]);
            let top = coords[1].min(coords[3]);
            let bottom = coords[1].max(coords[3]);
            Ok(Some([left, top, right, bottom]))
        }
        Some(_) => Err(invalid_arg(
            "`bounds` must be a 4-element array [left, top, right, bottom]",
        )),
    }
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn project_node_snapshot(raw: &serde_json::Map<String, Value>) -> Result<Value, BackendError> {
    let mut out = serde_json::Map::new();
    const VALID_NODE_FIELDS: &[&str] = &[
        "class",
        "resource_id",
        "text",
        "content_desc",
        "package",
        "activity",
        "window",
        "clickable",
        "enabled",
        "scrollable",
        "bounds",
    ];
    if let Some(key) = raw
        .keys()
        .find(|key| !VALID_NODE_FIELDS.contains(&key.as_str()))
    {
        return Err(invalid_arg(format!(
            "unknown field `{key}` in annotation node; valid fields: {}",
            VALID_NODE_FIELDS
                .iter()
                .map(|field| format!("`{field}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    for key in [
        "class",
        "resource_id",
        "text",
        "content_desc",
        "package",
        "activity",
        "window",
    ] {
        if let Some(Value::String(s)) = raw.get(key) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                out.insert(
                    key.to_string(),
                    Value::String(truncate_utf8(trimmed, MAX_ANNOTATION_NODE_STR_BYTES).to_string()),
                );
            }
        }
    }
    for key in ["clickable", "enabled", "scrollable"] {
        if let Some(Value::Bool(flag)) = raw.get(key) {
            out.insert(key.to_string(), Value::Bool(*flag));
        }
    }
    if let Some(raw_bounds) = raw.get("bounds") {
        match raw_bounds {
            Value::Null => {}
            Value::Array(_) => {
                if let Some(b) = parse_bounds(Some(raw_bounds))? {
                    out.insert("bounds".to_string(), json!(b));
                }
            }
            Value::String(s) => {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    out.insert(
                        "bounds".to_string(),
                        Value::String(truncate_utf8(trimmed, 64).to_string()),
                    );
                }
            }
            _ => {
                return Err(invalid_arg(
                    "`nodes[*].bounds` must be a 4-element array or bounds string",
                ));
            }
        }
    }
    Ok(Value::Object(out))
}

fn parse_nodes(value: Option<&Value>) -> Result<Vec<Value>, BackendError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            if items.len() > MAX_ANNOTATION_NODES {
                return Err(invalid_arg(format!(
                    "`nodes` exceeds maximum of {MAX_ANNOTATION_NODES} items"
                )));
            }
            let mut projected = Vec::with_capacity(items.len());
            for item in items {
                let Some(map) = item.as_object() else {
                    return Err(invalid_arg("every entry in `nodes` must be an object"));
                };
                projected.push(project_node_snapshot(map)?);
            }
            let serialized_len = serde_json::to_vec(&projected)
                .map(|bytes| bytes.len())
                .unwrap_or(usize::MAX);
            if serialized_len > MAX_ANNOTATION_NODES_BYTES {
                return Err(invalid_arg(format!(
                    "`nodes` metadata ({serialized_len} bytes) exceeds maximum of {MAX_ANNOTATION_NODES_BYTES} bytes"
                )));
            }
            Ok(projected)
        }
        Some(_) => Err(invalid_arg("`nodes` must be an array of objects")),
    }
}

fn parse_display(value: Option<&Value>) -> Result<Option<DisplaySize>, BackendError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => {
            let w = map
                .get("w")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            let h = map
                .get("h")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            match (w, h) {
                (Some(w), Some(h)) => Ok(Some(DisplaySize { w, h })),
                _ => Err(invalid_arg(
                    "`display` must have positive integer `w` and `h`",
                )),
            }
        }
        Some(Value::Array(items)) if items.len() == 2 => {
            let w = items[0]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            let h = items[1]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .filter(|&v| v > 0);
            match (w, h) {
                (Some(w), Some(h)) => Ok(Some(DisplaySize { w, h })),
                _ => Err(invalid_arg("`display` must have positive integer [w, h]")),
            }
        }
        Some(_) => Err(invalid_arg(
            "`display` must be `{w, h}` with positive integers",
        )),
    }
}

/// Decode standard base64 (optionally prefixed with `data:image/png;base64,`),
/// enforcing [`MAX_ANNOTATION_PNG_BYTES`] and the 8-byte PNG signature.
pub fn decode_png_base64(raw: &str) -> Result<Vec<u8>, BackendError> {
    let encoded = raw
        .strip_prefix("data:image/png;base64,")
        .or_else(|| raw.strip_prefix("DATA:IMAGE/PNG;BASE64,"))
        .unwrap_or(raw);
    let bytes = decode_base64_bounded(encoded, MAX_ANNOTATION_PNG_BYTES)
        .map_err(invalid_arg)?;
    if bytes.len() < PNG_MAGIC.len() || &bytes[..PNG_MAGIC.len()] != PNG_MAGIC {
        return Err(invalid_arg(
            "`image_png_base64` is not a valid PNG (missing PNG signature)",
        ));
    }
    Ok(bytes)
}

fn decode_base64_bounded(input: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut quartet = [0u8; 4];
    let mut qlen = 0usize;
    let mut saw_pad = false;

    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if saw_pad && byte != b'=' {
            return Err("invalid base64 padding".to_string());
        }
        let val = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => {
                saw_pad = true;
                255
            }
            _ => return Err("invalid base64 character in `image_png_base64`".to_string()),
        };
        quartet[qlen] = val;
        qlen += 1;
        if qlen == 4 {
            emit_quartet(quartet, &mut out, max_bytes)?;
            qlen = 0;
        }
    }

    if qlen != 0 {
        return Err("truncated base64 payload in `image_png_base64`".to_string());
    }
    Ok(out)
}

fn emit_quartet(q: [u8; 4], out: &mut Vec<u8>, max_bytes: usize) -> Result<(), String> {
    if q[0] == 255 || q[1] == 255 {
        return Err("invalid base64 padding".to_string());
    }
    let produced = if q[2] == 255 {
        if q[3] != 255 {
            return Err("invalid base64 padding".to_string());
        }
        1
    } else if q[3] == 255 {
        2
    } else {
        3
    };
    if out.len().saturating_add(produced) > max_bytes {
        return Err(format!(
            "`image_png_base64` exceeds maximum decoded size ({max_bytes} bytes)"
        ));
    }
    out.push((q[0] << 2) | (q[1] >> 4));
    if produced >= 2 {
        out.push((q[1] << 4) | (q[2] >> 2));
    }
    if produced == 3 {
        out.push((q[2] << 6) | q[3]);
    }
    Ok(())
}

fn write_annotation_png(
    artifacts_dir: &Path,
    id: u64,
    bytes: &[u8],
) -> Result<String, BackendError> {
    let dir = artifacts_dir.join("annotations");
    std::fs::create_dir_all(&dir).map_err(|e| BackendError::Failed {
        code: ErrorCode::Internal,
        detail: format!("cannot create annotation artifact dir {}: {e}", dir.display()),
    })?;
    let path = dir.join(format!("{id}.png"));
    std::fs::write(&path, bytes).map_err(|e| BackendError::Failed {
        code: ErrorCode::Internal,
        detail: format!("cannot write annotation PNG {}: {e}", path.display()),
    })?;
    let abs = std::fs::canonicalize(&path).unwrap_or(path);
    Ok(abs.display().to_string())
}

fn cleanup_annotation_png(artifacts_dir: &Path, screenshot_path: Option<&str>) {
    let Some(path_str) = screenshot_path else {
        return;
    };
    let dir = artifacts_dir.join("annotations");
    let canonical_dir = std::fs::canonicalize(&dir).unwrap_or(dir);
    let candidate = PathBuf::from(path_str);
    let canonical_file = std::fs::canonicalize(&candidate).unwrap_or(candidate);
    if canonical_file.starts_with(&canonical_dir) {
        let _ = std::fs::remove_file(canonical_file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "raydo-ann-test-{tag}-{}-{}",
            std::process::id(),
            crate::live_registry::now_ms()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn lifecycle_and_png_write_and_multiscreen_batch() {
        let dir = temp_dir("life");
        let mut store = AnnotationStore::new();

        // Screen 1: add #1 with PNG
        let added1 = store
            .apply(
                &json!({
                    "action": "add",
                    "kind": "element",
                    "comment": "Sign-in button overlaps subtitle",
                    "bounds": [120, 400, 960, 520],
                    "nodes": [{"class": "android.widget.Button", "resource_id": "com.app:id/btn_login", "text": "Sign in"}],
                    "activity": "com.app/.LoginActivity",
                    "package": "com.app",
                    "display": {"w": 1080, "h": 2400},
                    "image_png_base64": TINY_PNG_B64,
                }),
                &dir,
                AnnotationDefaults::default(),
            )
            .expect("add 1");
        assert_eq!(added1["annotation"]["id"], 1);
        assert_eq!(added1["annotation"]["status"], "open");
        assert_eq!(added1["annotation"]["activity"], "com.app/.LoginActivity");
        let shot1 = added1["annotation"]["screenshot_path"]
            .as_str()
            .expect("screenshot_path")
            .to_string();
        assert!(Path::new(&shot1).is_absolute(), "must be absolute: {shot1}");
        assert!(Path::new(&shot1).exists(), "png file must exist on disk");
        let written = std::fs::read(&shot1).expect("read png");
        assert!(written.starts_with(PNG_MAGIC));

        // Screen 2: add #2 using session defaults
        let added2 = store
            .apply(
                &json!({
                    "action": "add",
                    "kind": "box",
                    "comment": "Card spacing is uneven",
                    "bounds": [500, 800, 40, 200],
                }),
                &dir,
                AnnotationDefaults {
                    activity: Some("com.app/.SettingsActivity".to_string()),
                    package: Some("com.app".to_string()),
                    display: Some(DisplaySize { w: 1080, h: 2400 }),
                },
            )
            .expect("add 2");
        assert_eq!(added2["annotation"]["id"], 2);
        // Bounds normalized [min, min, max, max]
        assert_eq!(added2["annotation"]["bounds"], json!([40, 200, 500, 800]));
        assert_eq!(
            added2["annotation"]["activity"],
            "com.app/.SettingsActivity"
        );

        // List open preserves both screens
        let listed = store
            .apply(&json!({}), &dir, AnnotationDefaults::default())
            .expect("list default");
        assert_eq!(listed["count"], 2);
        assert_eq!(listed["open_count"], 2);
        assert_eq!(
            listed["annotations"][0]["activity"],
            "com.app/.LoginActivity"
        );
        assert_eq!(
            listed["annotations"][1]["activity"],
            "com.app/.SettingsActivity"
        );

        // Resolve #1
        let resolved = store
            .apply(
                &json!({"action": "resolve", "id": 1, "resolution_note": "Fixed margin"}),
                &dir,
                AnnotationDefaults::default(),
            )
            .expect("resolve 1");
        assert_eq!(resolved["annotation"]["status"], "resolved");
        assert_eq!(resolved["annotation"]["resolution_note"], "Fixed margin");
        assert_eq!(resolved["open_count"], 1);
        assert_eq!(resolved["resolved_count"], 1);

        // Default list shows only open (#2)
        let open_only = store
            .apply(
                &json!({"action": "list"}),
                &dir,
                AnnotationDefaults::default(),
            )
            .expect("list open");
        assert_eq!(open_only["count"], 1);
        assert_eq!(open_only["annotations"][0]["id"], 2);

        // Delete #2
        let deleted = store
            .apply(
                &json!({"action": "delete", "id": 2}),
                &dir,
                AnnotationDefaults::default(),
            )
            .expect("delete 2");
        assert_eq!(deleted["deleted_id"], 2);
        assert_eq!(deleted["total_count"], 1);

        // Clear all removes #1 and its PNG
        let cleared = store
            .apply(
                &json!({"action": "clear"}),
                &dir,
                AnnotationDefaults::default(),
            )
            .expect("clear");
        assert_eq!(cleared["cleared"], 1);
        assert_eq!(cleared["total_count"], 0);
        assert!(!Path::new(&shot1).exists(), "deleted annotation png cleaned up");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_invalid_png_and_enforces_capacity_cap() {
        let dir = temp_dir("cap");
        let mut store = AnnotationStore::new();

        // Non-PNG bytes
        let err = store
            .apply(
                &json!({
                    "action": "add",
                    "comment": "bad image",
                    "image_png_base64": "aGVsbG8gd29ybGQ=",
                }),
                &dir,
                AnnotationDefaults::default(),
            )
            .unwrap_err();
        assert!(format!("{err:?}").contains("PNG signature"));

        // Capacity cap
        for i in 0..MAX_ANNOTATIONS_PER_SESSION {
            store
                .apply(
                    &json!({"action": "add", "comment": format!("item {i}")}),
                    &dir,
                    AnnotationDefaults::default(),
                )
                .expect("within cap");
        }
        let overflow = store
            .apply(
                &json!({"action": "add", "comment": "one too many"}),
                &dir,
                AnnotationDefaults::default(),
            )
            .unwrap_err();
        assert!(format!("{overflow:?}").contains("limit reached"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bounds_node_metadata_projection_and_aggregate_size_cap() {
        let dir = temp_dir("nodes-cap");
        let mut store = AnnotationStore::new();

        // Long UTF-8 string fields are truncated cleanly; unknown fields are rejected.
        let huge_text = "é".repeat(1000); // 2000 UTF-8 bytes
        let rejected = store
            .apply(
                &json!({
                    "action": "add",
                    "comment": "Check unknown node field",
                    "nodes": [{
                        "class": "android.widget.TextView",
                        "arbitrary_blob": "X",
                    }],
                }),
                &dir,
                AnnotationDefaults::default(),
            )
            .expect_err("unknown node field must be rejected");
        assert!(
            format!("{rejected:?}").contains("arbitrary_blob"),
            "{rejected:?}"
        );
        let added = store
            .apply(
                &json!({
                    "action": "add",
                    "comment": "Check truncation",
                    "nodes": [{
                        "class": "android.widget.TextView",
                        "resource_id": "com.app:id/title",
                        "text": huge_text,
                        "clickable": true,
                        "enabled": true,
                        "bounds": [10, 20, 300, 400],
                    }],
                }),
                &dir,
                AnnotationDefaults::default(),
            )
            .expect("projected node should succeed");
        let stored_node = &added["annotation"]["nodes"][0];
        assert_eq!(stored_node["clickable"], true);
        assert_eq!(stored_node["enabled"], true);
        assert_eq!(stored_node["bounds"], json!([10, 20, 300, 400]));
        let stored_text = stored_node["text"].as_str().expect("text");
        assert!(
            stored_text.len() <= MAX_ANNOTATION_NODE_STR_BYTES,
            "stored text len {} must be <= {}",
            stored_text.len(),
            MAX_ANNOTATION_NODE_STR_BYTES
        );
        assert!(!stored_text.is_empty());

        // Aggregate cap: 32 nodes each saturated across all 7 string fields (~115 KiB > 64 KiB) must be rejected.
        let saturated = "a".repeat(MAX_ANNOTATION_NODE_STR_BYTES);
        let oversized_nodes: Vec<Value> = (0..MAX_ANNOTATION_NODES)
            .map(|_| {
                json!({
                    "class": saturated,
                    "resource_id": saturated,
                    "text": saturated,
                    "content_desc": saturated,
                    "package": saturated,
                    "activity": saturated,
                    "window": saturated,
                    "bounds": [0, 0, 100, 100],
                    "clickable": true,
                })
            })
            .collect();
        let err = store
            .apply(
                &json!({
                    "action": "add",
                    "comment": "Should fail aggregate node byte cap",
                    "nodes": oversized_nodes,
                }),
                &dir,
                AnnotationDefaults::default(),
            )
            .unwrap_err();
        assert!(
            format!("{err:?}").contains("exceeds maximum of"),
            "expected aggregate node byte cap error, got: {err:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run(store: &mut AnnotationStore, dir: &Path, args: Value) -> Result<Value, BackendError> {
        store.apply(&args, dir, AnnotationDefaults::default())
    }

    #[test]
    fn repeated_request_id_returns_the_stored_annotation() {
        let dir = temp_dir("idem");
        let mut store = AnnotationStore::new();
        let first = run(
            &mut store,
            &dir,
            json!({"action": "add", "comment": "first", "request_id": "req-a"}),
        )
        .expect("add");
        assert_eq!(first["annotation"]["request_id"], "req-a");
        assert!(first.get("deduplicated").is_none());

        // The retry carries edited text and a screenshot: neither is stored.
        let retry = run(
            &mut store,
            &dir,
            json!({
                "action": "add",
                "comment": "edited",
                "request_id": "req-a",
                "image_png_base64": TINY_PNG_B64,
            }),
        )
        .expect("retry");
        assert_eq!(retry["deduplicated"], true);
        assert_eq!(retry["annotation"], first["annotation"]);
        assert_eq!(retry["total_count"], 1);
        assert!(!dir.join("annotations").exists(), "a replay writes no PNG");

        // The replay shows the item as it is now.
        run(&mut store, &dir, json!({"action": "resolve", "id": 1})).expect("resolve");
        let after_resolve = run(
            &mut store,
            &dir,
            json!({"action": "add", "comment": "first", "request_id": "req-a"}),
        )
        .expect("retry resolved");
        assert_eq!(after_resolve["annotation"]["status"], "resolved");
        assert_eq!(after_resolve["total_count"], 1);

        // A different key, and no key at all, always add.
        for args in [
            json!({"action": "add", "comment": "first", "request_id": "req-b"}),
            json!({"action": "add", "comment": "first"}),
            json!({"action": "add", "comment": "first", "request_id": null}),
        ] {
            let added = run(&mut store, &dir, args).expect("distinct add");
            assert!(added.get("deduplicated").is_none(), "{added}");
        }
        let listed = run(&mut store, &dir, json!({"status": "all"})).expect("list");
        assert_eq!(listed["count"], 4);
        assert_eq!(listed["annotations"][1]["request_id"], "req-b");
        assert!(listed["annotations"][2].get("request_id").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn late_retry_cannot_revive_a_removed_annotation() {
        let dir = temp_dir("idem-gone");
        let mut store = AnnotationStore::new();
        for (key, comment) in [("req-del", "one"), ("req-clr", "two")] {
            run(
                &mut store,
                &dir,
                json!({"action": "add", "comment": comment, "request_id": key}),
            )
            .expect("add");
        }
        run(&mut store, &dir, json!({"action": "delete", "id": 1})).expect("delete");
        run(&mut store, &dir, json!({"action": "clear"})).expect("clear");
        for (key, id) in [("req-del", 1), ("req-clr", 2)] {
            let replay = run(
                &mut store,
                &dir,
                json!({"action": "add", "comment": "again", "request_id": key}),
            )
            .expect("replay");
            assert_eq!(replay["deduplicated"], true);
            assert_eq!(replay["removed"], true);
            assert_eq!(replay["id"], id);
            assert!(replay.get("annotation").is_none());
            assert_eq!(replay["total_count"], 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn request_id_window_is_bounded_and_replays_ignore_the_capacity_cap() {
        let dir = temp_dir("idem-window");
        let mut store = AnnotationStore::new();
        let keyed = |n: usize| json!({"action": "add", "comment": "c", "request_id": format!("k{n}")});

        // A full store still answers the retry of an add it holds.
        for n in 0..MAX_ANNOTATIONS_PER_SESSION {
            run(&mut store, &dir, keyed(n)).expect("within cap");
        }
        assert_eq!(
            run(&mut store, &dir, keyed(0)).expect("replay at cap")["deduplicated"],
            true
        );
        assert!(run(&mut store, &dir, keyed(MAX_ANNOTATIONS_PER_SESSION)).is_err());

        // A rejected add leaves its key unused.
        run(&mut store, &dir, json!({"action": "clear"})).expect("clear");
        let added = run(&mut store, &dir, keyed(MAX_ANNOTATIONS_PER_SESSION)).expect("same key");
        assert!(added.get("deduplicated").is_none());

        // A live item is matched even after its key leaves the window.
        for n in 1000..1000 + MAX_REMEMBERED_REQUEST_IDS {
            let id = run(&mut store, &dir, keyed(n)).expect("add")["annotation"]["id"].clone();
            run(&mut store, &dir, json!({"action": "delete", "id": id})).expect("delete");
        }
        assert_eq!(store.recent_requests.len(), MAX_REMEMBERED_REQUEST_IDS);
        let live = run(&mut store, &dir, keyed(MAX_ANNOTATIONS_PER_SESSION)).expect("live replay");
        assert_eq!(live["deduplicated"], true);
        assert_eq!(live["annotation"]["id"], added["annotation"]["id"]);

        // A removed item whose key left the window is forgotten.
        let forgotten = run(&mut store, &dir, keyed(0)).expect("forgotten key");
        assert!(forgotten.get("deduplicated").is_none());
        let remembered = run(&mut store, &dir, keyed(1000 + MAX_REMEMBERED_REQUEST_IDS - 1))
            .expect("newest key");
        assert_eq!(remembered["removed"], true);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_malformed_request_ids() {
        let dir = temp_dir("idem-bad");
        let mut store = AnnotationStore::new();
        let long = "x".repeat(MAX_ANNOTATION_REQUEST_ID_BYTES + 1);
        for bad in [json!(""), json!("   "), json!(7), json!(long)] {
            let err = run(
                &mut store,
                &dir,
                json!({"action": "add", "comment": "c", "request_id": bad}),
            )
            .unwrap_err();
            assert!(format!("{err:?}").contains("request_id"), "{err:?}");
        }
        run(
            &mut store,
            &dir,
            json!({
                "action": "add",
                "comment": "c",
                "request_id": "x".repeat(MAX_ANNOTATION_REQUEST_ID_BYTES),
            }),
        )
        .expect("max length accepted");
        assert_eq!(store.items.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
