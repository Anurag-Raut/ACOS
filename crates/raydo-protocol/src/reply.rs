//! Agent-sized replies: one rule for the CLI's `--json` output and every MCP tool.
//!
//! Root cause C: a live UI tree is 12–111 KB. Inlining it costs an agent the
//! whole context window for one observation, and the old head/tail string bound
//! kept the *first* and *last* bytes of a flat text rendering — exactly the
//! parts of a screen that are not the content. This module replaces that with
//! one deterministic rule:
//!
//! * the **default** view is compact: every visible `text`/`content_desc` node,
//!   in document (reading) order, with bounds, clickable flag and ids;
//! * a compact list bigger than one page is **paged** with `cursor` /
//!   `next_cursor`, never cut in the middle;
//! * the **full** tree is always written to `tree/<frame_seq>.json` and the
//!   reply names its `tree_path`;
//! * a hard cap ([`MAX_REPLY_BYTES`]) applies to the serialized reply. Callers
//!   ask for the full tree explicitly; if it still does not fit, the compact
//!   view is returned with the path and a note, because a silent oversized
//!   reply is the failure this module exists to prevent.
//!
//! The rule is deliberately format-agnostic: ART result trees are objects with a
//! nested `nodes` array, Flutter semantics trees are a flat array, and an RN
//! tree may be any object with `children`. A tree node is treated as visible
//! unless it says `visible:false`.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Map, Value};

/// Bytes a diagnostic string keeps from each end when the reply has to fit.
///
/// The emergency path below bounds the *content* of a reply (one long string, a
/// repeated block of text) before it ever considers dropping the reply's
/// *structure*. 2 KiB is roughly a first screen of stack traces plus the marker
/// that says what was cut.
const CAP_STRING_BYTES: usize = 2 * 1024;

/// Floor for [`CAP_STRING_BYTES`]: below this a string stops being a diagnosis.
const CAP_STRING_FLOOR: usize = 256;

/// Hard ceiling for one serialized agent reply, in bytes.
///
/// The previous bounded-reply code in `raydo-mcp` already kept one string under
/// 4 KB, but a tree is made of many small strings, so its cap never applied to
/// the reply as a whole. 20 KiB is below the 24 KiB ceiling that the F11
/// bounded-reply test asserts and leaves room for the envelope around the
/// compact screen (the compact view of a normal phone screen is ~1–3 KB).
pub const MAX_REPLY_BYTES: usize = 20 * 1024;

/// Default number of compact nodes per page.
pub const DEFAULT_PAGE_SIZE: usize = 40;

/// Path components the reply module owns.
pub const TREE_DIR: &str = "tree";

/// What the caller asked for when shaping a tree-bearing reply.
#[derive(Debug, Clone, Default)]
pub struct TreeShapeOptions {
    /// Zero-based compact-node cursor (ignored for a full tree).
    pub cursor: usize,
    /// Compact nodes per page; [`DEFAULT_PAGE_SIZE`] when zero.
    pub page_size: usize,
    /// Keep the full tree inline when it fits [`MAX_REPLY_BYTES`].
    pub full: bool,
    /// Directory that receives the full tree file.
    pub artifacts_dir: Option<PathBuf>,
    /// Session id, used to build a stable per-session directory when the caller
    /// did not choose one.
    pub session: Option<String>,
    /// Maximum visible compact nodes returned before paging.
    pub max_nodes: Option<usize>,
    /// Include nodes covered by a later-drawn opaque sibling subtree.
    pub include_occluded: bool,
    /// Optional case-insensitive substring filter on text, content_desc, resource_id, or id.
    pub query: Option<String>,
    /// Keep only interactive/clickable controls.
    pub clickable_only: bool,
    /// Omit `bounds` from compact nodes when true.
    pub omit_bounds: bool,
}

impl TreeShapeOptions {
    /// The page size that applies.
    #[must_use]
    pub fn page(&self) -> usize {
        if self.page_size == 0 {
            DEFAULT_PAGE_SIZE
        } else {
            self.page_size
        }
    }
}

/// The result of shaping one tree.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapedTree {
    /// The value that belongs in the reply's `tree` slot.
    pub view: Value,
    /// Number of visible text/content-desc nodes in the capped compact list.
    pub total: usize,
    /// Number of nodes in this compact page (or in the full tree).
    pub returned: usize,
    /// Cursor for the next compact page, when one exists.
    pub next_cursor: Option<usize>,
    /// Absolute path of the full tree on disk, when one was written.
    pub tree_path: Option<String>,
    /// True when neither the guest tree nor `max_nodes` omitted any nodes.
    pub complete: bool,
    /// Why the tree is incomplete: `guest`, `max_nodes`, or none.
    pub truncated_by: Option<&'static str>,
    /// True when the guest probe itself truncated the tree.
    pub guest_truncated: bool,
    /// True when `max_nodes` omitted visible compact nodes.
    pub max_nodes_truncated: bool,
}

struct CompactShape {
    view: Value,
    total: usize,
    returned: usize,
    next_cursor: Option<usize>,
    completeness: TreeCompleteness,
}

struct TreeCompleteness {
    complete: bool,
    truncated_by: Option<&'static str>,
    guest_truncated: bool,
    max_nodes_truncated: bool,
}

const COMPACT_METADATA_KEYS: &[&str] = &[
    "windows",
    "text_available",
    "node_budget",
    "window_count",
    "max_nodes",
    "package",
    "frame",
    "occluded_hidden",
];

fn render_compact_view(
    template: &Value,
    page: Vec<Value>,
    cursor: usize,
    out_of_range: bool,
    next_cursor: Option<usize>,
    total: usize,
    uncapped_total: usize,
    completeness: &TreeCompleteness,
    max_nodes: Option<usize>,
    tree_path: Option<&str>,
) -> Value {
    match template {
        Value::Array(_) => Value::Array(page),
        Value::Object(map) => {
            let mut compact = Map::new();
            for key in COMPACT_METADATA_KEYS {
                if let Some(value) = map.get(*key) {
                    compact.insert((*key).to_string(), value.clone());
                }
            }
            compact.insert("compact".into(), Value::Bool(true));
            compact.insert("node_count".into(), json!(total));
            compact.insert("returned".into(), json!(page.len()));
            compact.insert("complete".into(), Value::Bool(completeness.complete));
            compact.insert("truncated".into(), Value::Bool(!completeness.complete));
            compact.insert(
                "truncated_by".into(),
                completeness
                    .truncated_by
                    .map_or(Value::Null, |reason| json!(reason)),
            );
            compact.insert(
                "guest_truncated".into(),
                Value::Bool(completeness.guest_truncated),
            );
            compact.insert(
                "max_nodes_truncated".into(),
                Value::Bool(completeness.max_nodes_truncated),
            );
            if let Some(max) = max_nodes {
                compact.insert("max_nodes".into(), json!(max));
            }
            compact.insert("cursor".into(), json!(cursor));
            if out_of_range {
                compact.insert("cursor_out_of_range".into(), Value::Bool(true));
            } else {
                compact.insert(
                    "next_cursor".into(),
                    next_cursor.map_or(Value::Null, |next| json!(next)),
                );
            }
            compact.insert("nodes".into(), Value::Array(page));
            let note = if out_of_range {
                let base_note = if total == 0 {
                    format!("cursor {cursor} is out of range (0 compact nodes available)")
                } else {
                    format!(
                        "cursor {cursor} is out of range ({total} compact nodes available; valid cursor: 0..{total})"
                    )
                };
                match tree_path {
                    Some(path) => format!("{base_note}; full tree: {path}"),
                    None => base_note,
                }
            } else {
                let base_note = match tree_path {
                    Some(path) => format!(
                        "compact view: visible text/content_desc and interactive nodes in reading order; full tree: {path}"
                    ),
                    None => "compact view: visible text/content_desc and interactive nodes in reading order".into(),
                };
                match completeness.truncated_by {
                    Some("max_nodes") => format!(
                        "{base_note}; truncated by max_nodes ({total} of {uncapped_total} visible compact nodes returned)"
                    ),
                    Some("guest") => format!("{base_note}; guest tree was truncated"),
                    _ => base_note,
                }
            };
            compact.insert("note".into(), Value::String(note));
            Value::Object(compact)
        }
        other => other.clone(),
    }
}

fn compact_role(class: &str, clickable: bool) -> &'static str {
    let leaf = class.rsplit('.').next().unwrap_or(class);
    match leaf {
        "EditText" | "AppCompatEditText" | "AutoCompleteTextView" | "TextInputEditText" => "input",
        "CheckBox" | "AppCompatCheckBox" | "CheckedTextView" => "checkbox",
        "Switch" | "SwitchCompat" | "SwitchMaterial" | "ToggleButton" => "switch",
        "RadioButton" | "AppCompatRadioButton" => "radio",
        "TabView" => "tab",
        "Button" | "AppCompatButton" | "MaterialButton" | "ImageButton" | "AppCompatImageButton"
        | "FloatingActionButton" => "button",
        "ImageView" | "AppCompatImageView" => if clickable { "button" } else { "image" },
        "RecyclerView" | "ListView" | "ScrollView" | "NestedScrollView" => "list",
        "TextView" | "AppCompatTextView" | "MaterialTextView" => {
            if clickable { "button" } else { "text" }
        }
        _ => if clickable { "button" } else { "view" },
    }
}

fn filter_compact_nodes(
    mut nodes: Vec<Value>,
    query: Option<&str>,
    clickable_only: bool,
    omit_bounds: bool,
) -> Vec<Value> {
    let query_lower = query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let projected = query_lower.is_some() || clickable_only || omit_bounds;
    if !projected {
        return nodes;
    }
    nodes.retain(|node| {
        let Some(map) = node.as_object() else {
            return false;
        };
        if clickable_only
            && !map
                .get("clickable")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return false;
        }
        if let Some(needle) = &query_lower {
            let matches = ["text", "content_desc", "resource_id", "id"]
                .iter()
                .any(|field| {
                    map.get(*field)
                        .and_then(Value::as_str)
                        .is_some_and(|val| val.to_ascii_lowercase().contains(needle))
                });
            if !matches {
                return false;
            }
        }
        true
    });
    for node in &mut nodes {
        if let Some(map) = node.as_object_mut() {
            let class = map.get("class").and_then(Value::as_str).unwrap_or("");
            let clickable = map
                .get("clickable")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            map.insert("role".into(), json!(compact_role(class, clickable)));
            if omit_bounds {
                map.remove("bounds");
            }
        }
    }
    nodes
}

fn shape_compact_page(
    tree: &Value,
    cursor: usize,
    page_size: usize,
    requested_max: Option<usize>,
    guest_truncated: bool,
    tree_path: Option<&str>,
    include_occluded: bool,
    query: Option<&str>,
    clickable_only: bool,
    omit_bounds: bool,
) -> CompactShape {
    let all_nodes = filter_compact_nodes(
        compact_nodes_with(tree, include_occluded),
        query,
        clickable_only,
        omit_bounds,
    );
    let uncapped_total = all_nodes.len();
    let requested_max = requested_max.map(|max| max.max(1));
    let max_nodes_truncated = requested_max.is_some_and(|max| uncapped_total > max);
    let total = requested_max.map_or(uncapped_total, |max| uncapped_total.min(max));
    let nodes = &all_nodes[..total];
    let complete = !guest_truncated && !max_nodes_truncated;
    let truncated_by = if guest_truncated {
        Some("guest")
    } else if max_nodes_truncated {
        Some("max_nodes")
    } else {
        None
    };
    let completeness = TreeCompleteness {
        complete,
        truncated_by,
        guest_truncated,
        max_nodes_truncated,
    };
    let out_of_range = (total > 0 && cursor >= total) || (total == 0 && cursor > 0);
    let start = cursor.min(total);
    let end = start.saturating_add(page_size).min(total);
    let page: Vec<Value> = nodes[start..end].to_vec();
    let next_cursor = (end < total).then_some(end);
    let view = render_compact_view(
        tree,
        page,
        if out_of_range { cursor } else { start },
        out_of_range,
        next_cursor,
        total,
        uncapped_total,
        &completeness,
        requested_max,
        tree_path,
    );
    CompactShape {
        view,
        total,
        returned: end - start,
        next_cursor,
        completeness,
    }
}

fn sync_tree_text(result: &mut Map<String, Value>) {
    if !result.contains_key("text") {
        return;
    }
    let summary = match result.get("tree") {
        Some(Value::Array(nodes)) => {
            let total = result
                .get("tree_node_count")
                .and_then(Value::as_u64)
                .unwrap_or(nodes.len() as u64) as usize;
            let next = result
                .get("tree_next_cursor")
                .and_then(Value::as_u64)
                .map(|value| value as usize);
            Some((compact_page_text(nodes), total, next))
        }
        Some(Value::Object(map))
            if map.get("compact").and_then(Value::as_bool) == Some(true) =>
        {
            let nodes = map
                .get("nodes")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let total = map
                .get("node_count")
                .and_then(Value::as_u64)
                .unwrap_or(nodes.len() as u64) as usize;
            let next = map
                .get("next_cursor")
                .and_then(Value::as_u64)
                .map(|value| value as usize);
            Some((compact_page_text(nodes), total, next))
        }
        _ => None,
    };
    let Some((text, total, next_cursor)) = summary else {
        return;
    };
    result.insert("text".into(), Value::String(text));
    result.insert("text_node_count".into(), json!(total));
    result.insert(
        "text_next_cursor".into(),
        next_cursor.map_or(Value::Null, |cursor| json!(cursor)),
    );
}

/// Compact tree nodes in document (pre-order) order.
///
/// Only visible nodes whose `text` or `content_desc` is non-empty are returned:
/// a structural wrapper carries no answer to "what is on screen". Each node
/// keeps its tree `id` and Android `resource_id`, bounds, class, clickable and
/// window/package fields, its text and content description, and the input state
/// (`focused`, `password`) an agent needs to type into it.
#[must_use]
pub fn compact_nodes(tree: &Value) -> Vec<Value> {
    compact_nodes_with(tree, false)
}

/// Compact nodes with control over occluded-node inclusion.
#[must_use]
pub fn compact_nodes_with(tree: &Value, include_occluded: bool) -> Vec<Value> {
    let mut absorbed = HashSet::new();
    let mut merged = HashMap::new();
    let mut out = Vec::new();
    match tree {
        Value::Array(nodes) => {
            plan_compact_labels(nodes, include_occluded, &mut absorbed, &mut merged);
            walk_compact_nodes(
                nodes,
                include_occluded,
                &absorbed,
                &merged,
                &mut out,
            );
        }
        Value::Object(map) => {
            if let Some(Value::Array(nodes)) = map.get("nodes") {
                plan_compact_labels(nodes, include_occluded, &mut absorbed, &mut merged);
                walk_compact_nodes(
                    nodes,
                    include_occluded,
                    &absorbed,
                    &merged,
                    &mut out,
                );
            } else {
                let nodes = std::slice::from_ref(tree);
                plan_compact_labels(nodes, include_occluded, &mut absorbed, &mut merged);
                walk_compact_nodes(
                    nodes,
                    include_occluded,
                    &absorbed,
                    &merged,
                    &mut out,
                );
            }
        }
        _ => {}
    }
    out
}

fn compact_visible(map: &Map<String, Value>, include_occluded: bool) -> bool {
    let visible = map.get("visible").and_then(Value::as_bool).unwrap_or(true);
    let occluded = map
        .get("occluded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    visible && (!occluded || include_occluded)
}

fn compact_interactive(map: &Map<String, Value>) -> bool {
    ["clickable", "long_clickable", "scrollable"]
        .iter()
        .any(|key| map.get(*key).and_then(Value::as_bool).unwrap_or(false))
}

fn compact_label_host(map: &Map<String, Value>) -> bool {
    ["clickable", "long_clickable"]
        .iter()
        .any(|key| map.get(*key).and_then(Value::as_bool).unwrap_or(false))
}

fn compact_label(map: &Map<String, Value>) -> Option<(&'static str, String)> {
    let text = string_field(map, "text");
    if !text.is_empty() {
        return Some(("text", text));
    }
    let desc = map
        .get("content_desc")
        .or_else(|| map.get("content_description"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !desc.is_empty() {
        return Some(("content_desc", desc.to_string()));
    }
    None
}

fn compact_bounds(map: &Map<String, Value>) -> Option<crate::ui::Bounds> {
    map.get("bounds")
        .and_then(Value::as_str)
        .and_then(|value| value.parse().ok())
}

fn compact_bounds_contain(outer: crate::ui::Bounds, inner: crate::ui::Bounds) -> bool {
    outer.is_valid()
        && inner.is_valid()
        && outer.left() <= inner.left()
        && outer.top() <= inner.top()
        && outer.right() >= inner.right()
        && outer.bottom() >= inner.bottom()
}

fn compact_area(bounds: crate::ui::Bounds) -> i128 {
    let width = i128::from(bounds.width_i64().max(0));
    let height = i128::from(bounds.height_i64().max(0));
    width * height
}

fn first_descendant_label(
    children: &[Value],
    include_occluded: bool,
    outer: crate::ui::Bounds,
) -> Option<(*const Value, &'static str, String)> {
    for child in children {
        let Some(map) = child.as_object() else {
            continue;
        };
        if !compact_visible(map, include_occluded) {
            continue;
        }
        let Some(bounds) = compact_bounds(map) else {
            continue;
        };
        if !compact_bounds_contain(outer, bounds) {
            continue;
        }
        let interactive = compact_interactive(map);
        if !interactive {
            if let Some((field, label)) = compact_label(map) {
                return Some((child as *const Value, field, label));
            }
        } else {
            continue;
        }
        if let Some(Value::Array(kids)) = map.get("children") {
            if let Some(found) = first_descendant_label(kids, include_occluded, bounds) {
                return Some(found);
            }
        }
    }
    None
}

fn plan_compact_labels(
    nodes: &[Value],
    include_occluded: bool,
    absorbed: &mut HashSet<*const Value>,
    merged: &mut HashMap<*const Value, (&'static str, String)>,
) {
    let infos: Vec<(*const Value, &Map<String, Value>, bool)> = nodes
        .iter()
        .filter_map(|node| {
            let map = node.as_object()?;
            Some((
                node as *const Value,
                map,
                compact_visible(map, include_occluded),
            ))
        })
        .collect();
    for (index, (ptr, map, visible)) in infos.iter().enumerate() {
        if !*visible || !compact_label_host(map) || compact_label(map).is_some() {
            continue;
        }
        let Some(a_bounds) = compact_bounds(map) else {
            continue;
        };
        if let Some(Value::Array(children)) = map.get("children") {
            if let Some((source, field, label)) =
                first_descendant_label(children, include_occluded, a_bounds)
            {
                absorbed.insert(source);
                merged.insert(*ptr, (field, label));
                continue;
            }
        }
        let a_area = compact_area(a_bounds);
        let mut selected = None;
        for (other_ptr, other_map, other_visible) in infos.iter() {
            if !*other_visible || *other_ptr == *ptr || compact_interactive(other_map) {
                continue;
            }
            let Some((field, label)) = compact_label(other_map) else {
                continue;
            };
            let Some(b_bounds) = compact_bounds(other_map) else {
                continue;
            };
            if !compact_bounds_contain(a_bounds, b_bounds) {
                continue;
            }
            let owned_elsewhere = infos.iter().enumerate().any(
                |(other_index, (c_ptr, c_map, c_visible))| {
                    if !*c_visible || *c_ptr == *ptr || !compact_label_host(c_map) {
                        return false;
                    }
                    if !compact_bounds(c_map)
                        .is_some_and(|c_bounds| compact_bounds_contain(c_bounds, b_bounds))
                    {
                        return false;
                    }
                    let c_area = compact_bounds(c_map)
                        .map(compact_area)
                        .unwrap_or(i128::MAX);
                    c_area < a_area || (c_area == a_area && other_index < index)
                },
            );
            if owned_elsewhere {
                continue;
            }
            selected = Some((*other_ptr, field, label));
            break;
        }
        if let Some((source, field, label)) = selected {
            absorbed.insert(source);
            merged.insert(*ptr, (field, label));
        }
    }
    for (_, map, _) in &infos {
        if let Some(Value::Array(children)) = map.get("children") {
            plan_compact_labels(children, include_occluded, absorbed, merged);
        }
    }
}

fn walk_compact_nodes(
    nodes: &[Value],
    include_occluded: bool,
    absorbed: &HashSet<*const Value>,
    merged: &HashMap<*const Value, (&'static str, String)>,
    out: &mut Vec<Value>,
) {
    for node in nodes {
        walk_compact(node, include_occluded, absorbed, merged, out);
    }
}

fn walk_compact(
    node: &Value,
    include_occluded: bool,
    absorbed: &HashSet<*const Value>,
    merged: &HashMap<*const Value, (&'static str, String)>,
    out: &mut Vec<Value>,
) {
    let Some(map) = node.as_object() else {
        return;
    };
    let visible = map.get("visible").and_then(Value::as_bool).unwrap_or(true);
    let occluded = map
        .get("occluded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut text = string_field(map, "text");
    let mut content_desc = map
        .get("content_desc")
        .or_else(|| map.get("content_description"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let interactive = compact_interactive(map);
    let absorbed_row = absorbed.contains(&(node as *const Value));
    if text.is_empty() && content_desc.is_empty() {
        if let Some((field, label)) = merged.get(&(node as *const Value)) {
            if *field == "text" {
                text = label.clone();
            } else {
                content_desc = label.clone();
            }
        }
    }
    if visible
        && (!occluded || include_occluded)
        && !absorbed_row
        && (!text.is_empty() || !content_desc.is_empty() || interactive)
    {
        let mut compact = Map::new();
        compact.insert("id".into(), node_id(map));
        compact.insert(
            "resource_id".into(),
            map.get("resource_id")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        );
        compact.insert(
            "class".into(),
            map.get("class")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        );
        compact.insert("text".into(), Value::String(text));
        compact.insert("content_desc".into(), Value::String(content_desc));
        compact.insert(
            "bounds".into(),
            map.get("bounds")
                .cloned()
                .unwrap_or_else(|| Value::String(String::new())),
        );
        compact.insert(
            "clickable".into(),
            Value::Bool(
                map.get("clickable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
        );
        if occluded {
            compact.insert("occluded".into(), Value::Bool(true));
        }
        for key in [
            "visible",
            "window",
            "package",
            "enabled",
            "focused",
            "password",
            "scrollable",
            "long_clickable",
            "checked",
            "selected",
            "virtual",
            "webview",
        ] {
            if let Some(value) = map.get(key) {
                compact.insert(key.to_string(), value.clone());
            }
        }
        out.push(Value::Object(compact));
    }
    if let Some(Value::Array(children)) = map.get("children") {
        walk_compact_nodes(children, include_occluded, absorbed, merged, out);
    }
}

fn string_field(map: &Map<String, Value>, key: &str) -> String {
    map.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn node_id(map: &Map<String, Value>) -> Value {
    map.get("id")
        .cloned()
        .or_else(|| map.get("resource_id").cloned())
        .unwrap_or_else(|| Value::String(String::new()))
}

/// Render already-compacted nodes in the `observe --text` line format.
#[must_use]
pub fn compact_page_text(nodes: &[Value]) -> String {
    let mut text = String::new();
    for node in nodes {
        let class = node.get("class").and_then(Value::as_str).unwrap_or("");
        let resource_id = node
            .get("resource_id")
            .and_then(Value::as_str)
            .unwrap_or("");
        let text_value = node.get("text").and_then(Value::as_str).unwrap_or("");
        let content_desc = node
            .get("content_desc")
            .and_then(Value::as_str)
            .unwrap_or("");
        let bounds = node.get("bounds").and_then(Value::as_str).unwrap_or("");
        let clickable = node
            .get("clickable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !class.is_empty() {
            text.push_str(class);
        }
        if !resource_id.is_empty() {
            text.push('#');
            text.push_str(resource_id);
        }
        if !text_value.is_empty() {
            text.push_str(&format!(" {text_value:?}"));
        } else if !content_desc.is_empty() {
            text.push_str(&format!(" desc={content_desc:?}"));
        }
        if !bounds.is_empty() {
            text.push(' ');
            text.push_str(bounds);
        }
        if clickable {
            text.push_str(" clickable");
        }
        text.push('\n');
    }
    text
}

/// Render one compact page as plain text, in reading order.
///
/// The line format is the agent-facing one used by `observe --text`:
/// `class#resource_id "text" bounds clickable`. An empty text/content
/// description can never be the reason a line exists, so the first page is a
/// ~1–3 KB answer instead of a head/tail fragment of a 30 KB dump.
#[must_use]
pub fn compact_text(
    tree: &Value,
    cursor: usize,
    page_size: usize,
) -> (String, usize, Option<usize>) {
    let nodes = compact_nodes(tree);
    let total = nodes.len();
    let page = if page_size == 0 {
        DEFAULT_PAGE_SIZE
    } else {
        page_size
    };
    let start = cursor.min(total);
    let end = start.saturating_add(page).min(total);
    let text = compact_page_text(&nodes[start..end]);
    let next_cursor = (end < total).then_some(end);
    (text, total, next_cursor)
}

/// Shape one full tree into either a compact page or the full value.
///
/// `tree` is the untruncated value; `opts.page()` is the compact page size.
/// The full tree is written to `opts.artifacts_dir/tree/<seq>.json` when a
/// directory is given, and the returned `tree_path` is absolute so an agent in
/// another repository can read it.
#[must_use]
pub fn shape_tree(tree: &Value, sequence: Option<u64>, opts: &TreeShapeOptions) -> ShapedTree {
    shape_tree_with_disk(tree, tree, sequence, opts)
}

/// Shape one tree for an inline reply while writing `disk_tree` to
/// `opts.artifacts_dir/tree/<seq>.json`.
///
/// Separating `inline_tree` from `disk_tree` lets callers bound the inline
/// view (for example with `max_nodes`) while preserving the complete,
/// untruncated tree on disk at `tree_path`.
#[must_use]
pub fn shape_tree_with_disk(
    inline_tree: &Value,
    disk_tree: &Value,
    sequence: Option<u64>,
    opts: &TreeShapeOptions,
) -> ShapedTree {
    let guest_truncated = inline_tree
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tree_path = opts.artifacts_dir.as_ref().and_then(|dir| {
        let seq = sequence.unwrap_or(0);
        write_full_tree(dir, seq, disk_tree)
            .ok()
            .map(|path| path.display().to_string())
    });
    if opts.full && opts.cursor == 0 {
        let uncapped_total = compact_nodes_with(inline_tree, opts.include_occluded).len();
        let full_truncated_by = if guest_truncated { Some("guest") } else { None };
        let mut full_view = inline_tree.clone();
        if let Some(map) = full_view.as_object_mut() {
            map.insert("complete".into(), Value::Bool(!guest_truncated));
            map.insert(
                "truncated_by".into(),
                full_truncated_by.map_or(Value::Null, |reason| json!(reason)),
            );
            map.insert("guest_truncated".into(), Value::Bool(guest_truncated));
            map.insert("max_nodes_truncated".into(), Value::Bool(false));
        }
        return ShapedTree {
            view: full_view,
            total: uncapped_total,
            returned: uncapped_total,
            next_cursor: None,
            tree_path,
            complete: !guest_truncated,
            truncated_by: full_truncated_by,
            guest_truncated,
            max_nodes_truncated: false,
        };
    }
    let page = shape_compact_page(
        inline_tree,
        opts.cursor,
        opts.page(),
        opts.max_nodes,
        guest_truncated,
        tree_path.as_deref(),
        opts.include_occluded,
        opts.query.as_deref(),
        opts.clickable_only,
        opts.omit_bounds,
    );
    ShapedTree {
        view: page.view,
        total: page.total,
        returned: page.returned,
        next_cursor: page.next_cursor,
        tree_path,
        complete: page.completeness.complete,
        truncated_by: page.completeness.truncated_by,
        guest_truncated: page.completeness.guest_truncated,
        max_nodes_truncated: page.completeness.max_nodes_truncated,
    }
}

/// One process-wide cache of the full-tree artifacts already on disk.
///
/// A live screen is observed far more often than it changes: the same tree is
/// written by a reset and by every observation that follows it, each under a new
/// frame sequence. Serializing and writing that unchanged tree again used to be
/// on the reply path of *every* tree-bearing verb, and the dirty writes landed
/// in the next fast tap's settle window (PERF3: M8 form fast +3.6 ms, while the
/// tap reply itself never carried a tree). Reusing an existing file for
/// byte-identical content keeps the artifact the reply names without touching
/// the filesystem again.
#[derive(Default)]
struct TreeFileCache {
    /// `(artifacts dir, content hash)` -> the artifact already holding it.
    by_content: HashMap<(PathBuf, u64), PathBuf>,
    /// `(artifacts dir, frame seq)` -> the content hash written there, so a
    /// different tree for a reused sequence never overwrites a named artifact.
    by_seq: HashMap<(PathBuf, u64), u64>,
    /// The canonical `tree/` directory per artifacts dir, resolved once.
    canonical_dirs: HashMap<PathBuf, PathBuf>,
}

fn tree_file_cache() -> &'static Mutex<TreeFileCache> {
    static CACHE: OnceLock<Mutex<TreeFileCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(TreeFileCache::default()))
}

fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Write the full tree as pretty JSON under `dir/tree/<seq>.json`.
///
/// Byte-identical content already written for this artifacts directory is not
/// written again: the existing absolute path is returned, so the reply still
/// names a complete tree file and every frame keeps its evidence. A different
/// tree for a sequence that was already used gets its own `tree/<seq>-<hash>.json`
/// name instead of replacing a file an earlier reply named.
///
/// # Errors
/// The directory or file could not be written.
pub fn write_full_tree(dir: &Path, sequence: u64, tree: &Value) -> io::Result<PathBuf> {
    let bytes = serde_json::to_vec_pretty(tree)?;
    let hash = content_hash(&bytes);
    let key_content = (dir.to_path_buf(), hash);
    let key_seq = (dir.to_path_buf(), sequence);

    // Fast path: this exact tree is already an artifact for this directory.
    {
        let cache = tree_file_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(path) = cache.by_content.get(&key_content) {
            if path.is_file() {
                return Ok(path.clone());
            }
        }
    }

    let tree_dir = dir.join(TREE_DIR);
    std::fs::create_dir_all(&tree_dir)?;
    let canonical_dir = {
        let mut cache = tree_file_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache
            .canonical_dirs
            .entry(dir.to_path_buf())
            .or_insert_with(|| std::fs::canonicalize(&tree_dir).unwrap_or_else(|_| tree_dir.clone()))
            .clone()
    };
    let reused_sequence = {
        let cache = tree_file_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache
            .by_seq
            .get(&key_seq)
            .is_some_and(|previous| *previous != hash)
    };
    let file_name = if reused_sequence {
        format!("{sequence}-{hash:016x}.json")
    } else {
        format!("{sequence}.json")
    };
    let path = canonical_dir.join(file_name);

    // Write beside the target and rename, so a reader never sees a partial
    // artifact and a failed write cannot truncate one already named.
    static TMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = canonical_dir.join(format!(
        ".tree-{sequence}-{}-{}.tmp",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if let Err(error) = std::fs::write(&tmp, &bytes) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }

    let mut cache = tree_file_cache().lock().unwrap_or_else(|e| e.into_inner());
    if cache.by_content.len() > 4096 {
        cache.by_content.clear();
        cache.by_seq.clear();
        cache.canonical_dirs.clear();
    }
    cache.by_content.insert(key_content, path.clone());
    cache.by_seq.insert(key_seq, hash);
    Ok(path)
}

/// Replace `value["result"]["tree"]` with its compact form and name the file.
///
/// `sequence` names the full-tree artifact; when absent it is read from
/// `result.frame.frame_seq`, `result.frame_seq`, or `tree.frame.frame_seq`.
/// Returns `true` when a tree was present.
pub fn shape_result_tree(
    value: &mut Value,
    sequence: Option<u64>,
    opts: &TreeShapeOptions,
) -> bool {
    let Some(tree) = value.pointer("/result/tree").cloned() else {
        return false;
    };
    // The daemon (or an earlier layer) already shaped this tree; do not compact
    // a compact page again (that would turn page N into page 0 of page N).
    let already_shaped = value
        .pointer("/result/tree_shaped")
        .and_then(Value::as_bool)
        == Some(true)
        || value
            .pointer("/result/tree/compact")
            .and_then(Value::as_bool)
            == Some(true);
    if already_shaped {
        if let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) {
            result.insert("tree_shaped".into(), Value::Bool(true));
        }
        return false;
    }
    let seq = sequence
        .or_else(|| {
            value
                .pointer("/result/frame/frame_seq")
                .and_then(Value::as_u64)
        })
        .or_else(|| value.pointer("/result/frame_seq").and_then(Value::as_u64))
        .or_else(|| {
            value
                .pointer("/result/tree/frame/frame_seq")
                .and_then(Value::as_u64)
        });
    let shaped = shape_tree(&tree, seq, opts);
    let full_inline = opts.full && opts.cursor == 0;
    if let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) {
        result.insert("tree".into(), shaped.view);
        result.insert("tree_shaped".into(), Value::Bool(true));
        result.insert("tree_compact".into(), Value::Bool(!full_inline));
        result.insert("tree_cursor".into(), json!(opts.cursor));
        result.insert("truncated".into(), json!(!shaped.complete));
        result.insert("tree_truncated".into(), json!(!shaped.complete));
        result.insert("tree_complete".into(), json!(shaped.complete));
        result.insert(
            "tree_truncated_by".into(),
            shaped
                .truncated_by
                .map_or(Value::Null, |reason| json!(reason)),
        );
        result.insert("tree_guest_truncated".into(), json!(shaped.guest_truncated));
        result.insert(
            "tree_max_nodes_truncated".into(),
            json!(shaped.max_nodes_truncated),
        );
        result.insert("tree_node_count".into(), json!(shaped.total));
        if result.contains_key("node_count") {
            result.insert("node_count".into(), json!(shaped.total));
        }
        result.insert("tree_returned".into(), json!(shaped.returned));
        result.insert(
            "tree_next_cursor".into(),
            shaped
                .next_cursor
                .map_or(Value::Null, |cursor| json!(cursor)),
        );
        if let Some(path) = shaped.tree_path {
            result.insert("tree_path".into(), Value::String(path));
        }
        if let Some(max_nodes) = opts.max_nodes.map(|max| max.max(1)) {
            result.insert("max_nodes".into(), json!(max_nodes));
            result.insert("tree_max_nodes".into(), json!(max_nodes));
        }
        sync_tree_text(result);
    }
    true
}

/// Strip internal reply-shaping markers before a reply leaves the host.
pub fn strip_internal_reply_markers(value: &mut Value) {
    if let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) {
        result.remove("tree_shaped");
        result.remove("tree_compact");
        result.remove("tree_cursor");
    }
}

/// Shrink a reply's compact tree page until its text rendering fits `max_text_bytes`.
#[must_use]
pub fn shrink_tree_page_for_text_cap(value: &mut Value, max_text_bytes: usize) -> usize {
    if max_text_bytes == 0 {
        return 0;
    }
    let mut shrunk = 0;
    loop {
        let text_len = value
            .pointer("/result/text")
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or(0);
        if text_len <= max_text_bytes {
            break;
        }
        let Some(nodes) = tree_page_len(value) else {
            break;
        };
        if nodes <= 1 {
            break;
        }
        shrink_tree_page(value, nodes / 2);
        shrunk += 1;
    }
    shrunk
}

/// Truncate reply arrays until the serialized value fits `max_bytes`.
///
/// This is the last line of defence, not the normal shaping path. It prefers
/// the tree's compact page and the log list, because those are the two unbounded
/// arrays a session reply carries. If even the reduced value does not fit, the
/// result is replaced by a small, honest pointer object: a reply never silently
/// exceeds the cap, and the full evidence stays on disk.
///
/// Returns the number of bytes by which the value was reduced (0 when it already
/// fit).
pub fn enforce_cap(value: &mut Value, max_bytes: usize) -> usize {
    enforce_cap_measured(value, max_bytes, serialized_len)
}

/// [`enforce_cap`] measured on the CLI's pretty-printed output.
///
/// The CLI prints with `to_string_pretty`; the same value is larger on the wire
/// than its compact JSON form, so a reply that fits the cap compactly can still
/// overflow the terminal/client. This variant measures what is printed.
pub fn enforce_cap_pretty(value: &mut Value, max_bytes: usize) -> usize {
    enforce_cap_measured(value, max_bytes, serialized_pretty_len)
}

fn enforce_cap_measured(
    value: &mut Value,
    max_bytes: usize,
    measure: fn(&Value) -> usize,
) -> usize {
    let before = measure(value);
    if before <= max_bytes {
        return 0;
    }
    convert_full_tree_for_cap(value);
    if measure(value) <= max_bytes {
        return before - measure(value);
    }
    // 1. Trees: keep halving the compact page (and keep the path).
    loop {
        let Some(nodes) = tree_page_len(value) else {
            break;
        };
        if nodes <= 1 {
            break;
        }
        shrink_tree_page(value, nodes / 2);
        if measure(value) <= max_bytes {
            return before - measure(value);
        }
    }
    // 2. Append-only lists (`logs`, launch `events`): keep the newest half, say
    //    so, and name the full file when there is one. These are the unbounded
    //    arrays a reply carries; truncating them keeps the *diagnosis* (the
    //    launch ladder, the verdict) inline, which is what a caller reads first.
    //    `raydo launch` on a blocked APK used to exceed the cap on its `events`
    //    alone, so the whole ladder was replaced by a pointer and the reply could
    //    not say which rung blocked.
    for key in ["logs", "events"] {
        loop {
            let Some(count) = value
                .pointer(&format!("/result/{key}"))
                .and_then(Value::as_array)
                .map(|nodes| nodes.len())
            else {
                break;
            };
            if count <= 1 {
                break;
            }
            let keep = count / 2;
            if let Some(list) = value
                .pointer_mut(&format!("/result/{key}"))
                .and_then(Value::as_array_mut)
            {
                // Newest half: both lists are append-ordered, so the tail is
                // the part that explains the failure.
                list.drain(..count - keep);
            }
            if let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) {
                result.insert(format!("{key}_truncated"), Value::Bool(true));
                result.insert(format!("{key}_returned"), json!(keep));
            }
            if measure(value) <= max_bytes {
                return before - measure(value);
            }
        }
    }
    // 2b. A launch ladder: the answer is `stage`/`status`/`blocker.code` plus the
    //     first line of `blocker.message`. That message can be tens of KB (the VM
    //     appends its API dump) and the same blocker is repeated on every later
    //     rung, so a blocked `raydo launch --json` measured 88 KB - 71 KB of it
    //     rung text. REL3C's cap then replaced the *whole* result with a pointer
    //     object that carried no ladder at all, so the reply could not say which
    //     rung blocked. Keep the ladder, bound the repeated text, say so.
    if value
        .pointer("/result/stages")
        .and_then(Value::as_array)
        .is_some_and(|stages| !stages.is_empty())
    {
        const LADDER_MESSAGE_MAX: usize = 1024;
        let mut bounded = false;
        if let Some(stages) = value
            .pointer_mut("/result/stages")
            .and_then(Value::as_array_mut)
        {
            for stage in stages.iter_mut() {
                let Some(blocker) = stage.get_mut("blocker").and_then(Value::as_object_mut) else {
                    continue;
                };
                let Some(Value::String(message)) = blocker.get("message") else {
                    continue;
                };
                if message.len() <= LADDER_MESSAGE_MAX {
                    continue;
                }
                let bytes = message.len();
                let first_line = message.lines().next().unwrap_or("").to_string();
                // The repeated bulk is dropped, not silently: the marker says
                // how many bytes were there, that they are not repeated, and
                // where the whole text lives.
                let bounded_message = format!(
                    "{first_line}\n… [Raydo: this blocker is {bytes} bytes; only the first line \
                     is kept here and the remaining {} bytes are not repeated — the full text \
                     is in the run's artifacts] …",
                    bytes.saturating_sub(first_line.len()),
                );
                blocker.insert("message".into(), Value::String(bounded_message));
                blocker.insert("message_bytes".into(), json!(bytes));
                blocker.insert("message_truncated".into(), Value::Bool(true));
                bounded = true;
            }
        }
        if bounded {
            // The rung `details` are the same map the envelope's own
            // `error.details` carries (`launch::blocker_details`), so dropping
            // them from every rung loses nothing and keeps the ladder inline.
            let mut details_dropped = false;
            if let Some(stages) = value
                .pointer_mut("/result/stages")
                .and_then(Value::as_array_mut)
            {
                for stage in stages.iter_mut() {
                    let Some(blocker) = stage.get_mut("blocker").and_then(Value::as_object_mut) else {
                        continue;
                    };
                    if blocker.remove("details").is_some() {
                        details_dropped = true;
                    }
                }
            }
            if let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) {
                result.insert("stage_messages_truncated".into(), Value::Bool(true));
                if details_dropped {
                    result.insert("stage_details_dropped".into(), Value::Bool(true));
                }
            }
        }
    }
    // 3. Content before structure: a reply that overflows because of *what it
    //    says* (a stack dump in `error.message`, an assertion detail repeated on
    //    every step) must not lose *which rungs it reports*. Bound every long
    //    string (head + tail + marker) and replace a repeated block by a
    //    back-reference, halving the budget while the reply still does not fit.
    //    `reached_stage`, the rung names/statuses and the error code an agent
    //    acts on survive; only the prose shrinks.
    //    Keeping the ladder is not cosmetic: an agent retries on `reached_stage`
    //    and reads `blocker.code`, and 41566095 (REL3C) replaced the whole
    //    result here, so a blocked launch answered `result: {reply_capped}` with
    //    no rungs at all (crates/raydo-cli/tests/native_launch.rs).
    let mut string_cap = CAP_STRING_BYTES;
    loop {
        bound_long_strings(value, string_cap);
        if measure(value) <= max_bytes {
            return before - measure(value);
        }
        if string_cap <= CAP_STRING_FLOOR {
            break;
        }
        string_cap /= 2;
    }
    // 3b. A capabilities answer: `commands[]` is the answer an agent acts on
    //     (what this build can do), while `modules[]` is the ADR-0029 catalog
    //     with its own query paths (`raydo_services {"op": "list"}`, `raydo_help
    //     topic: "limits"`). The catalog is the bulk — dropping it (naming the
    //     pointer) keeps every command row, which step 4 would otherwise replace
    //     wholesale with `reply_capped`.
    if value.pointer("/result/commands").is_some()
        && value
            .pointer_mut("/result")
            .and_then(Value::as_object_mut)
            .is_some_and(|result| {
                let had = result.remove("modules");
                if let Some(modules) = had {
                    result.insert("modules_omitted".into(), Value::Bool(true));
                    result.insert(
                        "modules_note".into(),
                        Value::String(
                            "the module catalog was omitted to keep this reply under the cap; \
                             ask `raydo_services {\"op\": \"list\"}` or `raydo_help {\"topic\": \
                             \"limits\"}` for the same rows"
                                .to_string(),
                        ),
                    );
                    if let Some(count) = modules.as_array().map(Vec::len) {
                        result.insert("modules_total".into(), json!(count));
                    }
                    true
                } else {
                    false
                }
            })
        && measure(value) <= max_bytes
    {
        return before - measure(value);
    }
    // 4. Anything else: keep the envelope, the diagnosis and the pointer to the
    //    artifacts, and drop only the *bulk*. A silent cut is worse than an
    //    honest "read it from here", but a pointer that says nothing about the
    //    outcome is worse still: an agent that asked "did this pass, and if not
    //    where" must not have to open a file to find out.
    if let Some(result) = value.get_mut("result") {
        *result = capped_result_pointer(result, max_bytes, measure);
    }
    before - measure(value)
}

/// Bound every string longer than `cap` in `value`, and replace a repeat of an
/// already-bounded string with a one-line back-reference.
///
/// The whole point is that the value keeps its shape: callers walk
/// `result.stages[i].status` and `result.reached_stage` after the cap runs.
fn bound_long_strings(value: &mut Value, cap: usize) {
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    bound_in_place(value, "result", cap, &mut seen);
}

fn bound_in_place(
    value: &mut Value,
    path: &str,
    cap: usize,
    seen: &mut std::collections::HashMap<String, String>,
) {
    match value {
        Value::String(text) => {
            if text.len() <= cap {
                return;
            }
            let original = text.to_string();
            let bytes = original.len();
            if let Some(first) = seen.get(&original) {
                // The same block of text twice costs an agent twice and says
                // nothing new; the first copy carries the whole text. The head
                // line travels with the back-reference, because that line is the
                // message an agent greps for (`... re-run with --native`), not
                // the stack dump behind it.
                let head = original.lines().next().unwrap_or_default();
                let head = &head[..floor_char_boundary(head, 512)];
                *text = format!(
                    "… [Raydo: identical to {first} ({bytes} bytes), not repeated; it begins: \
                     {head}] …"
                );
                return;
            }
            seen.insert(original.clone(), path.to_string());
            *text = bound_string_head_tail(&original, cap, path);
        }
        Value::Array(items) => {
            for (index, item) in items.iter_mut().enumerate() {
                bound_in_place(item, &format!("{path}[{index}]"), cap, seen);
            }
        }
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                // Paths the cap does not shorten: they are the pointer to the
                // full evidence, and a cut path is useless.
                if matches!(
                    key.as_str(),
                    "tree_path" | "verdict_path" | "artifacts_dir" | "log_path"
                ) {
                    continue;
                }
                bound_in_place(item, &format!("{path}.{key}"), cap, seen);
            }
        }
        _ => {}
    }
}

/// Keep the head and the line-aligned tail of `text`, with an honest marker.
///
/// Head first (the message, the exception class, the first frames), tail last
/// (the deepest `caused by:`, the last frames): the two parts a reader uses.
fn bound_string_head_tail(text: &str, cap: usize, path: &str) -> String {
    let bytes = text.len();
    let head = floor_char_boundary(text, cap * 2 / 3);
    let tail_start = ceil_char_boundary(text, bytes - cap / 3).min(bytes);
    let (head, tail_start) = if tail_start <= head {
        (floor_char_boundary(text, cap / 2), ceil_char_boundary(text, bytes - cap / 2))
    } else {
        (head, tail_start)
    };
    if tail_start <= head || tail_start > bytes {
        return format!(
            "… [Raydo: {path} bounded for size — {bytes} bytes; read the run's artifacts] …"
        );
    }
    format!(
        "{}… [Raydo: {path} bounded for size — {bytes} bytes total, keeping the first {head} and \
         the last {} bytes; the full text is in the run's artifacts] …{}",
        &text[..head],
        bytes - tail_start,
        &text[tail_start..],
    )
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn ceil_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index
}

/// The scalar summary an `inspect` result keeps when its detail lists are
/// dropped by the reply cap.
///
/// Returns `None` for every other result shape. The keys are exactly the facts
/// an agent needs before opening the full JSON: which APK, which package and
/// version, how many activities and which launcher, the ABIs, the SDK range and
/// the file size.
#[must_use]
pub fn inspect_summary(result: &Value) -> Option<Map<String, Value>> {
    if result.get("apk_size_bytes").is_none() || result.get("components").is_none() {
        return None;
    }
    let mut summary = Map::new();
    for key in [
        "apk_path",
        "package",
        "version_name",
        "version_code",
        "min_sdk",
        "target_sdk",
        "apk_size_bytes",
        "launcher_activity",
        "native_abis",
    ] {
        if let Some(value) = result.get(key) {
            summary.insert(key.to_string(), value.clone());
        }
    }
    if let Some(version) = result.get("version_name") {
        summary.insert("version".to_string(), version.clone());
    }
    if let Some(components) = result.get("components").and_then(Value::as_object) {
        let counts: Map<String, Value> = ["activities", "services", "receivers", "providers"]
            .into_iter()
            .map(|kind| {
                let count = components
                    .get(kind)
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                (kind.to_string(), json!(count))
            })
            .collect();
        if let Some(activities) = counts.get("activities") {
            summary.insert("activities_count".to_string(), activities.clone());
        }
        summary.insert("component_counts".to_string(), Value::Object(counts));
    }
    Some(summary)
}

/// The `result` object that replaces an oversized one: the artifact pointers
/// plus a bounded *diagnosis* (outcome, failing step, provenance).
///
/// REL3C shipped paths only, so a capped `verify --json` answered "reply_capped"
/// and nothing about the run. The fields below are exactly the ones an agent
/// branches on, and they are bounded by construction: they are scalars and two
/// small maps taken out of the verdict, never the tree, the step list or the
/// log.
fn capped_result_pointer(result: &Value, max_bytes: usize, measure: fn(&Value) -> usize) -> Value {
    let mut replacement = Map::new();
    replacement.insert("reply_capped".into(), Value::Bool(true));
    replacement.insert("cap_bytes".into(), json!(max_bytes));
    replacement.insert(
        "note".into(),
        Value::String(
            "this result was larger than the reply cap; the bulk (tree, steps, logs) was \
             dropped, and the summary scalars plus artifact/capture paths are kept inline"
                .to_string(),
        ),
    );

    // Pointers to the evidence that stays on disk.
    for key in [
        "tree_path",
        "verdict_path",
        "artifacts_dir",
        "log_path",
        "session_exit_path",
        "full_result_path",
        "apk_path",
        "session_id",
        "frame_seq",
        "tree_node_count",
    ] {
        if let Some(value) = result.get(key) {
            replacement.insert(key.to_string(), value.clone());
        }
    }

    if let Some(summary) = inspect_summary(result) {
        for (key, value) in summary {
            replacement.insert(key, value);
        }
    }

    let verdict = result.get("verdict");
    for key in ["captures", "evidence"] {
        if let Some(value) = result.get(key).or_else(|| verdict.and_then(|v| v.get(key))) {
            if measure(value) <= 2048 {
                replacement.insert(key.to_string(), value.clone());
            }
        }
    }

    // The verdict's own outcome. `verdict.status` is authoritative; the legacy
    // `verdict.verdict` alias is used only when it is absent.
    let verdict = result.get("verdict");
    let verdict_status = verdict
        .and_then(|verdict| verdict.pointer("/status"))
        .or_else(|| verdict.and_then(|verdict| verdict.pointer("/verdict")))
        .or_else(|| result.get("status"))
        .cloned();
    if let Some(status) = verdict_status {
        replacement.insert("verdict_status".into(), status);
    }

    // The failing step, said in one line: index, kind, message. `step` is the
    // scenario's step kind; `message` is the step error's message (a failing
    // step always carries one), falling back to the verdict's failure summary.
    //
    // Only a run that did not pass has a failing step. Since MERGEINTEG §5 a
    // step is one entry whose `status` is the final outcome and a retried
    // attempt lives in `attempts[]`, so a passing verdict's steps are all
    // `pass`; this gate keeps that true even for a verdict written by an older
    // build (a transient non-pass attempt must never become "the failing step"
    // of a passing run).
    let verdict_passed = replacement
        .get("verdict_status")
        .and_then(Value::as_str)
        .is_some_and(|status| status == "pass");
    let failure_step = verdict
        .and_then(|verdict| verdict.pointer("/failure/step_index"))
        .and_then(Value::as_u64);
    if let Some(step) = (!verdict_passed)
        .then(|| {
            verdict
                .and_then(|verdict| verdict.pointer("/steps"))
                .and_then(Value::as_array)
                .and_then(|steps| {
                    steps.iter().find(|step| {
                        step.get("status")
                            .and_then(Value::as_str)
                            .is_some_and(|status| status != "pass")
                    })
                })
        })
        .flatten()
    {
        let mut summary = Map::new();
        for (key, from) in [
            ("index", "/index"),
            ("kind", "/step"),
            ("status", "/status"),
        ] {
            if let Some(value) = step.pointer(from) {
                summary.insert(key.to_string(), value.clone());
            }
        }
        if let Some(index) = failure_step {
            summary.insert("failure_index".into(), json!(index));
        }
        if let Some(message) = step
            .pointer("/error/message")
            .or_else(|| verdict.and_then(|verdict| verdict.pointer("/failure/summary")))
        {
            summary.insert("message".into(), message.clone());
        }
        replacement.insert("failed_step".into(), Value::Object(summary));
    }

    // Provenance: which APK/scenario produced this (REL3B `result.provenance`)
    // and which evidence classes are host-observed vs guest-asserted
    // (`verdict.evidence_provenance`).
    if let Some(provenance) = result.get("provenance") {
        replacement.insert("provenance".into(), provenance.clone());
    }
    if let Some(provenance) = verdict.and_then(|verdict| verdict.pointer("/evidence_provenance")) {
        replacement.insert("evidence_provenance".into(), provenance.clone());
    }
    if let Some(failure) = verdict.and_then(|verdict| verdict.pointer("/failure")) {
        replacement.insert("failure".into(), failure.clone());
    }

    // The summary above is small, but it is not allowed to break the cap it
    // exists to respect: drop the optional halves from the outside in, keeping
    // the outcome and the failing step (the two answers the cap must never take
    // away), and finally fall back to bare pointers.
    let mut value = Value::Object(replacement);
    for key in ["failure", "evidence_provenance", "provenance"] {
        if measure(&value) <= max_bytes {
            break;
        }
        if let Some(object) = value.as_object_mut() {
            object.remove(key);
        }
    }
    value
}

fn tree_page_len(value: &Value) -> Option<usize> {
    let result = value.get("result")?;
    let tree = result.get("tree")?;
    match tree {
        Value::Array(nodes) => Some(nodes.len()),
        Value::Object(map) => map
            .get("nodes")
            .and_then(Value::as_array)
            .map(Vec::len),
        _ => None,
    }
}

fn convert_full_tree_for_cap(value: &mut Value) {
    let tree_path = value
        .pointer("/result/tree_path")
        .and_then(Value::as_str)
        .map(str::to_string);
    let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) else {
        return;
    };
    let result_truncated = result
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_nodes = result
        .get("max_nodes")
        .or_else(|| result.get("tree_max_nodes"))
        .and_then(Value::as_u64)
        .map(|max| max.max(1) as usize);
    let converted = {
        let Some(tree) = result.get("tree") else {
            return;
        };
        if result
            .get("tree_compact")
            .and_then(Value::as_bool)
            == Some(true)
            || tree
                .get("compact")
                .and_then(Value::as_bool)
                == Some(true)
        {
            return;
        }
        let has_nodes = match tree {
            Value::Array(_) => true,
            Value::Object(map) => map
                .get("nodes")
                .and_then(Value::as_array)
                .is_some(),
            _ => false,
        };
        if !has_nodes {
            return;
        }
        let guest_truncated = tree
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(result_truncated);
        shape_compact_page(
            tree,
            0,
            DEFAULT_PAGE_SIZE,
            max_nodes,
            guest_truncated,
            tree_path.as_deref(),
            false,
            None,
            false,
            false,
        )
    };
    let completeness = converted.completeness;
    result.insert("tree".into(), converted.view);
    result.insert("tree_shaped".into(), Value::Bool(true));
    result.insert("tree_compact".into(), Value::Bool(true));
    result.insert("tree_cursor".into(), json!(0));
    result.insert("truncated".into(), json!(!completeness.complete));
    result.insert("tree_truncated".into(), json!(!completeness.complete));
    result.insert("tree_complete".into(), json!(completeness.complete));
    result.insert(
        "tree_truncated_by".into(),
        completeness
            .truncated_by
            .map_or(Value::Null, |reason| json!(reason)),
    );
    result.insert(
        "tree_guest_truncated".into(),
        json!(completeness.guest_truncated),
    );
    result.insert(
        "tree_max_nodes_truncated".into(),
        json!(completeness.max_nodes_truncated),
    );
    result.insert("tree_node_count".into(), json!(converted.total));
    if result.contains_key("node_count") {
        result.insert("node_count".into(), json!(converted.total));
    }
    result.insert("tree_returned".into(), json!(converted.returned));
    result.insert(
        "tree_next_cursor".into(),
        converted
            .next_cursor
            .map_or(Value::Null, |cursor| json!(cursor)),
    );
    if let Some(max) = max_nodes {
        result.insert("max_nodes".into(), json!(max));
        result.insert("tree_max_nodes".into(), json!(max));
    }
    if let Some(path) = tree_path {
        result.insert("tree_path".into(), Value::String(path));
    }
    sync_tree_text(result);
}

fn shrink_tree_page(value: &mut Value, page: usize) {
    let Some(result) = value.get_mut("result").and_then(Value::as_object_mut) else {
        return;
    };
    if result.get("tree").is_some_and(Value::is_array) {
        let cursor = result
            .get("tree_cursor")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let total = result
            .get("tree_node_count")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let returned = {
            let Some(nodes) = result.get_mut("tree").and_then(Value::as_array_mut) else {
                return;
            };
            nodes.truncate(page.max(1));
            nodes.len()
        };
        let next = cursor.saturating_add(returned);
        let next_json = if next < total {
            json!(next)
        } else {
            Value::Null
        };
        result.insert("tree_returned".into(), json!(returned));
        result.insert("tree_next_cursor".into(), next_json);
        if result.contains_key("node_count") {
            result.insert("node_count".into(), json!(total));
        }
        sync_tree_text(result);
        return;
    }
    let (returned, next_json) = {
        let Some(tree_value) = result.get_mut("tree").and_then(Value::as_object_mut) else {
            return;
        };
        let cursor = tree_value
            .get("cursor")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let total = tree_value
            .get("node_count")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let Some(nodes) = tree_value.get_mut("nodes").and_then(Value::as_array_mut) else {
            return;
        };
        nodes.truncate(page.max(1));
        let returned = nodes.len();
        tree_value.insert("returned".into(), json!(returned));
        let next = cursor.saturating_add(returned);
        let next_json = if next < total {
            json!(next)
        } else {
            Value::Null
        };
        tree_value.insert("next_cursor".into(), next_json.clone());
        (returned, next_json)
    };
    result.insert("tree_returned".into(), json!(returned));
    result.insert("tree_next_cursor".into(), next_json);
    sync_tree_text(result);
}

fn serialized_len(value: &Value) -> usize {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

fn serialized_pretty_len(value: &Value) -> usize {
    serde_json::to_string_pretty(value)
        .map(|text| text.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(text: &str, top: i32, clickable: bool) -> Value {
        json!({
            "id": format!("n{top}"),
            "class": "android.widget.TextView",
            "resource_id": format!("app:id/row{top}"),
            "text": text,
            "content_desc": "",
            "bounds": format!("[0,{top}][1080,{}]", top + 48),
            "visible": true,
            "clickable": clickable,
            "children": [],
        })
    }

    fn large_tree(rows: usize) -> Value {
        let nodes: Vec<Value> = (0..rows)
            .map(|i| {
                node(
                    &format!("Settings row {i} — the content in the middle"),
                    i as i32 * 50,
                    i % 2 == 0,
                )
            })
            .collect();
        json!({"max_nodes": 2000, "truncated": false, "nodes": nodes})
    }

    #[test]
    fn compact_view_keeps_the_middle_text_and_the_ids() {
        let tree = large_tree(80);
        let opts = TreeShapeOptions::default();
        let shaped = shape_tree(&tree, Some(9), &opts);
        assert_eq!(shaped.total, 80);
        assert_eq!(shaped.returned, DEFAULT_PAGE_SIZE);
        assert_eq!(shaped.next_cursor, Some(DEFAULT_PAGE_SIZE));
        let nodes = shaped.view["nodes"].as_array().unwrap();
        // Reading order is preserved: the page is the first page, not head+tail.
        assert_eq!(
            nodes[0]["text"],
            "Settings row 0 — the content in the middle"
        );
        assert_eq!(
            nodes[DEFAULT_PAGE_SIZE - 1]["text"],
            "Settings row 39 — the content in the middle"
        );
        assert!(nodes[0]["bounds"].as_str().unwrap().starts_with("[0,0]"));
        assert_eq!(nodes[0]["clickable"], true);
        assert_eq!(nodes[0]["id"], "n0");
        assert_eq!(nodes[0]["resource_id"], "app:id/row0");
    }

    #[test]
    fn compact_view_omits_occluded_nodes_unless_requested() {
        let tree = json!({
            "truncated": false,
            "occluded_hidden": 1,
            "nodes": [
                {"id": "n1", "class": "android.widget.TextView", "resource_id": "",
                 "text": "Covered", "content_desc": "", "bounds": "[0,0][10,10]",
                 "visible": true, "occluded": true, "clickable": false, "children": []},
                {"id": "n2", "class": "android.widget.TextView", "resource_id": "",
                 "text": "Visible", "content_desc": "", "bounds": "[0,0][10,10]",
                 "visible": true, "clickable": false, "children": []}
            ]
        });
        let nodes = compact_nodes(&tree);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["text"], "Visible");
        let opts = TreeShapeOptions {
            artifacts_dir: None,
            ..TreeShapeOptions::default()
        };
        let shaped = shape_tree(&tree, None, &opts);
        assert_eq!(shaped.view["occluded_hidden"], 1);
        assert_eq!(shaped.total, 1);
        let included = compact_nodes_with(&tree, true);
        assert_eq!(included.len(), 2);
        assert_eq!(included[0]["text"], "Covered");
        assert_eq!(included[0]["occluded"], true);
        assert!(included[1].get("occluded").is_none());
    }

    #[test]
    fn compact_view_keeps_interactive_nodes_and_merges_descendant_labels() {
        let tree = json!({
            "truncated": false,
            "nodes": [{
                "id": "root",
                "class": "android.widget.FrameLayout",
                "resource_id": "",
                "text": "",
                "content_desc": "",
                "bounds": "[0,0][1080,2400]",
                "visible": true,
                "clickable": false,
                "children": [{
                    "id": "button",
                    "class": "android.view.View",
                    "resource_id": "",
                    "text": "",
                    "content_desc": "",
                    "bounds": "[100,100][500,220]",
                    "visible": true,
                    "clickable": true,
                    "children": [{
                        "id": "label",
                        "class": "android.widget.TextView",
                        "resource_id": "",
                        "text": "Compose button",
                        "content_desc": "",
                        "bounds": "[160,140][440,180]",
                        "visible": true,
                        "clickable": false,
                        "children": []
                    }]
                }, {
                    "id": "scroller",
                    "class": "androidx.recyclerview.widget.RecyclerView",
                    "resource_id": "",
                    "text": "",
                    "content_desc": "",
                    "bounds": "[0,300][1080,900]",
                    "visible": true,
                    "clickable": false,
                    "scrollable": true,
                    "children": []
                }, {
                    "id": "long",
                    "class": "android.view.View",
                    "resource_id": "",
                    "text": "",
                    "content_desc": "",
                    "bounds": "[100,1000][500,1120]",
                    "visible": true,
                    "long_clickable": true,
                    "children": [{
                        "id": "long_label",
                        "class": "android.view.View",
                        "resource_id": "",
                        "text": "",
                        "content_desc": "Long press me",
                        "bounds": "[120,1020][480,1100]",
                        "visible": true,
                        "clickable": false,
                        "children": []
                    }]
                }]
            }]
        });
        let nodes = compact_nodes(&tree);
        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0]["id"], "button");
        assert_eq!(nodes[0]["text"], "Compose button");
        assert_eq!(nodes[0]["clickable"], true);
        assert_eq!(nodes[1]["id"], "scroller");
        assert_eq!(nodes[1]["scrollable"], true);
        assert_eq!(nodes[2]["id"], "long");
        assert_eq!(nodes[2]["content_desc"], "Long press me");
        assert_eq!(nodes[2]["long_clickable"], true);
    }

    #[test]
    fn compact_area_handles_full_range_signed_edges() {
        let extreme = crate::ui::Bounds::new(-1, -1, i32::MAX, i32::MAX);
        assert_eq!(compact_area(extreme), 4_611_686_018_427_387_904_i128);
        let full = crate::ui::Bounds::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX);
        assert_eq!(compact_area(full), 18_446_744_065_119_617_025_i128);
        let tree = json!({
            "nodes": [
                {"id": "leaf", "class": "android.view.View", "resource_id": "",
                 "text": "", "content_desc": "", "bounds": "[-1,0][2147483647,10]",
                 "visible": true, "clickable": true, "children": []},
                {"id": "label", "class": "android.widget.TextView", "resource_id": "",
                 "text": "Label", "content_desc": "", "bounds": "[0,0][10,10]",
                 "visible": true, "clickable": false, "children": []}
            ]
        });
        let nodes = compact_nodes(&tree);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["id"], "leaf");
        assert_eq!(nodes[0]["text"], "Label");
    }

    #[test]
    fn compact_view_merges_flat_sibling_labels_into_the_smallest_interactive_owner() {
        let tree = json!({
            "truncated": false,
            "nodes": [
                {"id": "scroll", "class": "android.widget.ScrollView", "resource_id": "",
                 "text": "", "content_desc": "", "bounds": "[0,0][1080,2400]",
                 "visible": true, "scrollable": true, "clickable": false, "children": []},
                {"id": "btn", "class": "android.view.View", "resource_id": "",
                 "text": "", "content_desc": "", "bounds": "[287,1139][793,1265]",
                 "visible": true, "clickable": true, "children": []},
                {"id": "lbl", "class": "android.widget.TextView", "resource_id": "",
                 "text": "Add a new location", "content_desc": "",
                 "bounds": "[350,1177][730,1226]", "visible": true,
                 "clickable": false, "children": []}
            ]
        });
        let nodes = compact_nodes(&tree);
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0]["id"], "scroll");
        assert_eq!(nodes[0]["text"], "");
        assert_eq!(nodes[0]["scrollable"], true);
        assert_eq!(nodes[1]["id"], "btn");
        assert_eq!(nodes[1]["text"], "Add a new location");
        assert_eq!(nodes[1]["clickable"], true);
        assert_eq!(nodes[1]["bounds"], "[287,1139][793,1265]");
        assert!(nodes.iter().all(|node| node["id"] != "lbl"));
    }

    #[test]
    fn compact_view_keeps_clickable_children_of_an_absorbed_label_group() {
        let tree = json!({
            "truncated": false,
            "nodes": [{
                "id": "card",
                "class": "android.view.View",
                "resource_id": "app:id/card",
                "text": "",
                "content_desc": "",
                "bounds": "[0,0][1080,600]",
                "visible": true,
                "clickable": true,
                "children": [{
                    "id": "group",
                    "class": "android.view.ViewGroup",
                    "resource_id": "",
                    "text": "",
                    "content_desc": "Card",
                    "bounds": "[0,0][1080,600]",
                    "visible": true,
                    "clickable": false,
                    "children": [{
                        "id": "delete",
                        "class": "android.widget.Button",
                        "resource_id": "app:id/delete",
                        "text": "Delete",
                        "content_desc": "",
                        "bounds": "[800,500][1000,580]",
                        "visible": true,
                        "clickable": true,
                        "children": []
                    }, {
                        "id": "body",
                        "class": "android.widget.TextView",
                        "resource_id": "",
                        "text": "Body text",
                        "content_desc": "",
                        "bounds": "[50,100][500,150]",
                        "visible": true,
                        "clickable": false,
                        "children": []
                    }]
                }]
            }]
        });
        let nodes = compact_nodes(&tree);
        let ids: Vec<&str> = nodes
            .iter()
            .map(|node| node["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["card", "delete", "body"]);
        assert_eq!(nodes[0]["content_desc"], "Card");
        assert_eq!(nodes[1]["text"], "Delete");
        assert_eq!(nodes[1]["clickable"], true);
        assert_eq!(nodes[2]["text"], "Body text");
    }

    #[test]
    fn compact_view_keeps_a_list_header_under_a_scrollable_container() {
        let tree = json!({
            "truncated": false,
            "nodes": [{
                "id": "scroll",
                "class": "android.widget.ScrollView",
                "resource_id": "",
                "text": "",
                "content_desc": "",
                "bounds": "[0,0][1080,2400]",
                "visible": true,
                "scrollable": true,
                "clickable": false,
                "children": [{
                    "id": "list",
                    "class": "android.widget.LinearLayout",
                    "resource_id": "",
                    "text": "",
                    "content_desc": "",
                    "bounds": "[0,0][1080,2400]",
                    "visible": true,
                    "children": [{
                        "id": "header",
                        "class": "android.widget.TextView",
                        "resource_id": "app:id/title",
                        "text": "Account",
                        "content_desc": "",
                        "bounds": "[40,120][300,180]",
                        "visible": true,
                        "children": []
                    }, {
                        "id": "row",
                        "class": "android.widget.TextView",
                        "resource_id": "",
                        "text": "Sign out",
                        "content_desc": "",
                        "bounds": "[40,220][500,280]",
                        "visible": true,
                        "clickable": true,
                        "children": []
                    }]
                }]
            }]
        });
        let nodes = compact_nodes(&tree);
        let ids: Vec<&str> = nodes
            .iter()
            .map(|node| node["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["scroll", "header", "row"]);
        assert_eq!(nodes[0]["text"], "");
        assert_eq!(nodes[0]["scrollable"], true);
        assert_eq!(nodes[1]["text"], "Account");
        assert_eq!(nodes[1]["resource_id"], "app:id/title");
        assert_eq!(nodes[1]["bounds"], "[40,120][300,180]");
    }

    #[test]
    fn compact_view_requires_containment_for_nested_descendant_labels() {
        let tree = json!({
            "truncated": false,
            "nodes": [{
                "id": "button",
                "class": "android.view.View",
                "resource_id": "",
                "text": "",
                "content_desc": "",
                "bounds": "[100,100][500,220]",
                "visible": true,
                "clickable": true,
                "children": [{
                    "id": "wrapper",
                    "class": "android.view.ViewGroup",
                    "resource_id": "",
                    "text": "",
                    "content_desc": "",
                    "bounds": "[100,100][500,220]",
                    "visible": true,
                    "children": [{
                        "id": "outside",
                        "class": "android.widget.TextView",
                        "resource_id": "",
                        "text": "Outside label",
                        "content_desc": "",
                        "bounds": "[600,100][900,180]",
                        "visible": true,
                        "children": []
                    }]
                }]
            }]
        });
        let nodes = compact_nodes(&tree);
        let ids: Vec<&str> = nodes
            .iter()
            .map(|node| node["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["button", "outside"]);
        assert_eq!(nodes[0]["text"], "");
        assert_eq!(nodes[0]["bounds"], "[100,100][500,220]");
        assert_eq!(nodes[1]["text"], "Outside label");
        assert_eq!(nodes[1]["bounds"], "[600,100][900,180]");
    }

    #[test]
    fn the_second_page_reaches_the_middle_and_later_rows() {
        let tree = large_tree(80);
        let opts = TreeShapeOptions {
            cursor: 40,
            ..TreeShapeOptions::default()
        };
        let shaped = shape_tree(&tree, None, &opts);
        let nodes = shaped.view["nodes"].as_array().unwrap();
        assert_eq!(
            nodes[0]["text"],
            "Settings row 40 — the content in the middle"
        );
        assert_eq!(
            nodes[39]["text"],
            "Settings row 79 — the content in the middle"
        );
        assert_eq!(shaped.next_cursor, None);
    }

    #[test]
    fn the_full_tree_is_written_once_and_named() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/raydo-reply-tests")
            .join(format!(
                "tree-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
        let tree = large_tree(3);
        let opts = TreeShapeOptions {
            artifacts_dir: Some(dir.clone()),
            ..TreeShapeOptions::default()
        };
        let shaped = shape_tree(&tree, Some(193), &opts);
        let path = shaped.tree_path.expect("path");
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["nodes"].as_array().unwrap().len(), 3);
        assert_eq!(
            written["nodes"][1]["text"],
            "Settings row 1 — the content in the middle"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    fn reply_test_dir(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/raydo-reply-tests")
            .join(format!(
                "{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ))
    }

    /// PERF3: an unchanged screen is observed many times. The second write of
    /// the same content names the artifact already on disk instead of dirtying
    /// another file on the reply path.
    #[test]
    fn identical_tree_content_reuses_the_named_artifact() {
        let dir = reply_test_dir("tree-reuse");
        let tree = large_tree(3);
        let first = write_full_tree(&dir, 7, &tree).expect("first write");
        let second = write_full_tree(&dir, 8, &tree).expect("second write");
        assert_eq!(first, second, "byte-identical content is not rewritten");
        let written: Value = serde_json::from_slice(&std::fs::read(&second).unwrap()).unwrap();
        assert_eq!(written["nodes"].as_array().unwrap().len(), 3);

        // A removed artifact is not trusted from the cache: the next request
        // writes it again and still returns a readable path.
        std::fs::remove_file(&second).expect("remove artifact");
        let third = write_full_tree(&dir, 9, &tree).expect("rewrite");
        assert!(third.is_file(), "a missing artifact is written again");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A frame sequence can be reused by a relaunched guest with a different
    /// tree. The new content must not replace the file an earlier reply named.
    #[test]
    fn a_different_tree_for_a_used_sequence_gets_its_own_artifact() {
        let dir = reply_test_dir("tree-seq-reuse");
        let first = write_full_tree(&dir, 7, &large_tree(3)).expect("first write");
        let other = json!({"max_nodes": 2000, "truncated": false, "nodes": [
            node("a different screen", 0, false)
        ]});
        let second = write_full_tree(&dir, 7, &other).expect("second write");
        assert_ne!(first, second, "different content must not overwrite");
        let old: Value = serde_json::from_slice(&std::fs::read(&first).unwrap()).unwrap();
        assert_eq!(old["nodes"].as_array().unwrap().len(), 3);
        let new: Value = serde_json::from_slice(&std::fs::read(&second).unwrap()).unwrap();
        assert_eq!(new["nodes"][0]["text"], "a different screen");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn enforce_cap_shrinks_a_compact_page_instead_of_cutting_the_middle() {
        let tree = large_tree(400);
        let opts = TreeShapeOptions::default();
        let mut envelope = json!({"result": {"tree": shape_tree(&tree, None, &opts).view}});
        let reduced = enforce_cap(&mut envelope, 8 * 1024);
        assert!(reduced > 0, "the fixture must exceed the cap");
        assert!(
            serialized_len(&envelope) <= 8 * 1024,
            "{}",
            serialized_len(&envelope)
        );
        let nodes = envelope
            .pointer("/result/tree/nodes")
            .unwrap()
            .as_array()
            .unwrap();
        assert!(!nodes.is_empty());
        // Still reading order, and the cursor says where to continue.
        assert!(nodes[0]["text"]
            .as_str()
            .unwrap()
            .contains("Settings row 0"));
        assert!(envelope
            .pointer("/result/tree/next_cursor")
            .unwrap()
            .as_u64()
            .is_some());
    }

    #[test]
    fn byte_cap_keeps_result_tree_cursor_in_sync_across_every_page() {
        let dir = reply_test_dir("cap-cursor-sync");
        let tree = large_tree(200);
        let limit = 8 * 1024;
        let mut cursor = 0usize;
        let mut seen = Vec::new();
        let mut shrunk = false;
        for _ in 0..200 {
            let mut envelope = json!({"result": {"tree": tree.clone()}});
            let opts = TreeShapeOptions {
                cursor,
                artifacts_dir: Some(dir.clone()),
                max_nodes: Some(2000),
                ..TreeShapeOptions::default()
            };
            assert!(shape_result_tree(&mut envelope, None, &opts));
            let reduced = enforce_cap(&mut envelope, limit);
            shrunk |= reduced > 0;
            assert!(serialized_len(&envelope) <= limit);
            let view = envelope.pointer("/result/tree").unwrap();
            let returned = view["returned"].as_u64().unwrap();
            assert_eq!(envelope.pointer("/result/tree_returned"), Some(&json!(returned)));
            assert_eq!(
                envelope.pointer("/result/tree_next_cursor"),
                view.get("next_cursor")
            );
            let nodes = view["nodes"].as_array().unwrap();
            assert_eq!(nodes.len() as u64, returned);
            for node in nodes {
                seen.push(node["text"].as_str().unwrap().to_string());
            }
            match envelope
                .pointer("/result/tree_next_cursor")
                .and_then(Value::as_u64)
            {
                Some(next) => {
                    assert!(next > cursor as u64);
                    cursor = next as usize;
                }
                None => break,
            }
        }
        let expected: Vec<String> = (0..200)
            .map(|i| format!("Settings row {i} — the content in the middle"))
            .collect();
        assert!(shrunk, "the byte cap must shrink at least one page");
        assert_eq!(seen, expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_full_tree_becomes_compact_page_with_cursor_and_complete_artifact() {
        let dir = reply_test_dir("oversized-full");
        let tree = large_tree(300);
        let opts = TreeShapeOptions {
            full: true,
            artifacts_dir: Some(dir.clone()),
            max_nodes: Some(2000),
            ..TreeShapeOptions::default()
        };
        let mut envelope = json!({"result": {"tree": tree.clone()}});
        assert!(shape_result_tree(&mut envelope, Some(42), &opts));
        assert!(envelope.pointer("/result/tree/compact").is_none());
        assert!(serialized_len(&envelope) > MAX_REPLY_BYTES);
        let reduced = enforce_cap(&mut envelope, MAX_REPLY_BYTES);
        assert!(reduced > 0);
        assert!(serialized_len(&envelope) <= MAX_REPLY_BYTES);
        let view = envelope.pointer("/result/tree").unwrap();
        assert_eq!(view["compact"], true);
        assert_eq!(view["complete"], true);
        assert_eq!(view["truncated"], false);
        assert_eq!(view["truncated_by"], Value::Null);
        assert_eq!(envelope.pointer("/result/tree_complete"), Some(&json!(true)));
        assert_eq!(
            envelope.pointer("/result/tree_truncated_by"),
            Some(&Value::Null)
        );
        let first_next = envelope
            .pointer("/result/tree_next_cursor")
            .and_then(Value::as_u64)
            .expect("first compact page cursor");
        assert_eq!(view["next_cursor"], json!(first_next));
        assert_eq!(
            envelope.pointer("/result/tree_returned"),
            Some(&json!(view["returned"]))
        );
        let path = envelope
            .pointer("/result/tree_path")
            .and_then(Value::as_str)
            .expect("tree_path");
        let written: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(written["nodes"].as_array().unwrap().len(), 300);

        let mut seen: Vec<String> = view["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["text"].as_str().unwrap().to_string())
            .collect();
        let mut cursor = first_next as usize;
        while cursor < 300 {
            let mut envelope = json!({"result": {"tree": tree.clone()}});
            let opts = TreeShapeOptions {
                cursor,
                full: true,
                artifacts_dir: Some(dir.clone()),
                max_nodes: Some(2000),
                ..TreeShapeOptions::default()
            };
            assert!(shape_result_tree(&mut envelope, Some(42), &opts));
            enforce_cap(&mut envelope, MAX_REPLY_BYTES);
            let view = envelope.pointer("/result/tree").unwrap();
            assert_eq!(view["compact"], true);
            assert_eq!(view["complete"], true);
            seen.extend(
                view["nodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|node| node["text"].as_str().unwrap().to_string()),
            );
            match envelope
                .pointer("/result/tree_next_cursor")
                .and_then(Value::as_u64)
            {
                Some(next) => cursor = next as usize,
                None => break,
            }
        }
        let expected: Vec<String> = (0..300)
            .map(|i| format!("Settings row {i} — the content in the middle"))
            .collect();
        assert_eq!(seen, expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn oversized_full_tree_respects_max_nodes_and_marks_incomplete() {
        let dir = reply_test_dir("oversized-full-max-nodes");
        let tree = large_tree(300);
        for max in [1usize, 5] {
            let mut envelope = json!({"result": {"tree": tree.clone(), "node_count": 300}});
            let opts = TreeShapeOptions {
                full: true,
                artifacts_dir: Some(dir.clone()),
                max_nodes: Some(max),
                ..TreeShapeOptions::default()
            };
            assert!(shape_result_tree(&mut envelope, Some(42), &opts));
            assert!(serialized_len(&envelope) > MAX_REPLY_BYTES);
            enforce_cap(&mut envelope, MAX_REPLY_BYTES);
            let view = envelope.pointer("/result/tree").unwrap();
            assert_eq!(view["compact"], true);
            assert_eq!(view["nodes"].as_array().unwrap().len(), max);
            assert_eq!(view["returned"], json!(max));
            assert_eq!(view["node_count"], json!(max));
            assert_eq!(view["complete"], false);
            assert_eq!(view["truncated_by"], "max_nodes");
            assert_eq!(view["max_nodes"], json!(max));
            assert_eq!(view["max_nodes_truncated"], true);
            assert_eq!(view["next_cursor"], Value::Null);
            assert_eq!(envelope.pointer("/result/tree_complete"), Some(&json!(false)));
            assert_eq!(
                envelope.pointer("/result/tree_truncated_by"),
                Some(&json!("max_nodes"))
            );
            assert_eq!(
                envelope.pointer("/result/tree_max_nodes_truncated"),
                Some(&json!(true))
            );
            assert_eq!(
                envelope.pointer("/result/tree_next_cursor"),
                Some(&Value::Null)
            );
            assert_eq!(
                envelope.pointer("/result/tree_node_count"),
                Some(&json!(max))
            );
            assert_eq!(envelope.pointer("/result/node_count"), Some(&json!(max)));
            assert_eq!(envelope.pointer("/result/max_nodes"), Some(&json!(max)));
            let path = envelope
                .pointer("/result/tree_path")
                .and_then(Value::as_str)
                .expect("tree_path");
            let written: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(written["nodes"].as_array().unwrap().len(), 300);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    fn large_array_tree(rows: usize) -> Value {
        Value::Array(
            (0..rows)
                .map(|i| {
                    json!({
                        "id": format!("n{i}"),
                        "class": "android.widget.TextView",
                        "resource_id": format!("app:id/row{i}"),
                        "text": format!("row {i} {}", "x".repeat(500)),
                        "content_desc": "",
                        "bounds": format!("[0,{}][100,{}]", i * 10, i * 10 + 8),
                        "visible": true,
                        "clickable": false,
                        "children": []
                    })
                })
                .collect(),
        )
    }

    #[test]
    fn capped_shaped_array_page_shrinks_and_pages_all_nodes() {
        let dir = reply_test_dir("array-cap-pages");
        let raw = large_array_tree(100);
        for max_nodes in [None, Some(60usize)] {
            let expected_rows = max_nodes.unwrap_or(100);
            let mut cursor = 0usize;
            let mut seen = Vec::new();
            let mut shrunk = false;
            loop {
                let mut envelope = json!({"result": {"tree": raw.clone()}});
                let opts = TreeShapeOptions {
                    cursor,
                    page_size: DEFAULT_PAGE_SIZE,
                    full: false,
                    artifacts_dir: Some(dir.clone()),
                    session: Some("s_array".to_string()),
                    max_nodes: Some(max_nodes.unwrap_or(2000)),
                    include_occluded: false,
                    ..Default::default()
                };
                assert!(shape_result_tree(&mut envelope, Some(5), &opts));
                let reduced = enforce_cap(&mut envelope, MAX_REPLY_BYTES);
                shrunk |= reduced > 0;
                assert!(serialized_len(&envelope) <= MAX_REPLY_BYTES);
                let result = envelope["result"].as_object().unwrap();
                assert_eq!(result["tree_shaped"], true);
                assert_eq!(result["tree_compact"], true);
                let nodes = result["tree"].as_array().unwrap();
                let returned = nodes.len();
                assert!(returned > 0);
                assert_eq!(result["tree_returned"], json!(returned));
                assert_eq!(result["tree_node_count"], json!(expected_rows));
                assert_eq!(
                    result["tree_complete"],
                    json!(max_nodes.is_none())
                );
                assert_eq!(
                    result["tree_truncated_by"],
                    if max_nodes.is_some() {
                        json!("max_nodes")
                    } else {
                        Value::Null
                    }
                );
                assert_eq!(
                    result["tree_max_nodes_truncated"],
                    json!(max_nodes.is_some())
                );
                let next = result["tree_next_cursor"].as_u64().map(|v| v as usize);
                if let Some(next) = next {
                    assert!(next > cursor);
                }
                for node in nodes {
                    let text = node["text"].as_str().unwrap();
                    let row = text.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap();
                    seen.push(row);
                }
                match next {
                    Some(next) => cursor = next,
                    None => break,
                }
            }
            assert!(shrunk, "large labels must force the byte cap to shrink a page");
            assert_eq!(seen, (0..expected_rows).collect::<Vec<_>>());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn text_is_regenerated_from_final_compact_page_after_shaping_and_shrink() {
        let dir = reply_test_dir("text-sync");
        let tree = large_tree(120);
        let mut envelope = json!({
            "result": {
                "tree": tree.clone(),
                "text": "raw uncapped tree text"
            }
        });
        let opts = TreeShapeOptions {
            cursor: 0,
            artifacts_dir: Some(dir.clone()),
            max_nodes: Some(80),
            ..TreeShapeOptions::default()
        };
        assert!(shape_result_tree(&mut envelope, None, &opts));
        let result = envelope["result"].as_object().unwrap();
        assert_eq!(result["tree_returned"], json!(40));
        assert_eq!(result["text_node_count"], json!(80));
        assert_eq!(result["text_next_cursor"], json!(40));
        let text = result["text"].as_str().unwrap();
        assert!(text.contains("Settings row 0"));
        assert!(text.contains("Settings row 39"));
        assert!(!text.contains("Settings row 40"));
        assert!(!text.contains("raw uncapped"));
        assert_eq!(text.lines().count(), 40);

        let reduced = enforce_cap(&mut envelope, 6 * 1024);
        assert!(reduced > 0);
        let result = envelope["result"].as_object().unwrap();
        let view = result["tree"].as_object().unwrap();
        let returned = view["returned"].as_u64().unwrap();
        assert!(returned < 40);
        let text = result["text"].as_str().unwrap();
        assert_eq!(text.lines().count() as u64, returned);
        assert_eq!(result["text_node_count"], json!(80));
        assert_eq!(result["text_next_cursor"], view["next_cursor"]);
        assert_eq!(result["text_next_cursor"], result["tree_next_cursor"]);
        let page_texts: Vec<&str> = view["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|node| node["text"].as_str().unwrap())
            .collect();
        for (line, expected) in text.lines().zip(page_texts) {
            assert!(line.contains(expected), "{line:?} must contain {expected:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_enormous_non_tree_result_is_replaced_by_a_pointer_not_silently_cut() {
        // Genuinely unshrinkable: many *small* strings, so bounding a string
        // cannot help and the result can only be replaced by a pointer.
        let junk: Vec<Value> = (0..600)
            .map(|i| json!(format!("junk row {i} {}", "y".repeat(60))))
            .collect();
        let mut envelope = json!({"ok": false, "error": {"message": "boom"},
                                  "result": {"tree_path": "out/tree/1.json", "junk": junk}});
        enforce_cap(&mut envelope, 4096);
        assert_eq!(envelope["result"]["reply_capped"], true);
        assert_eq!(envelope["result"]["tree_path"], "out/tree/1.json");
        assert!(serialized_len(&envelope) <= 4096);
    }

    #[test]
    fn an_oversized_string_is_bounded_in_place_before_the_result_is_replaced() {
        // One long string is content, not structure: bound it (head + tail +
        // marker) and keep the rest of the result, instead of throwing the
        // result away.
        let huge = "x".repeat(40_000);
        let mut envelope = json!({"ok": false, "error": {"message": "boom"},
                                  "result": {"tree_path": "out/tree/1.json", "junk": huge}});
        enforce_cap(&mut envelope, 4096);
        assert!(envelope["result"]["reply_capped"].is_null());
        assert_eq!(envelope["result"]["tree_path"], "out/tree/1.json");
        let junk = envelope["result"]["junk"].as_str().unwrap();
        assert!(junk.contains("bounded for size"), "{junk}");
        assert!(junk.contains("40000 bytes"), "{junk}");
        assert!(serialized_len(&envelope) <= 4096);
    }

    #[test]
    fn a_blocked_launch_keeps_its_ladder_and_shortens_the_repeated_blocker() {
        // The launch ladder names every rung and repeats one blocker text on
        // each unproven one (a real `cos launch` reply: 5 x 13 KB). The cap
        // must keep `reached_stage`, every rung's status and the blocker code:
        // that is what an agent acts on. REL3C replaced the whole result here.
        let blocker =
            format!("vm: nativeHello() is not implemented\n{}", "frame 1\n".repeat(1600));
        let stages: Vec<Value> = [
            ("apk_parsed", "ok"),
            ("process_booted", "ok"),
            ("bind_application", "ok"),
            ("application_on_create", "blocked"),
            ("client_transaction", "not_reached"),
            ("activity_on_create", "not_reached"),
            ("on_resume", "not_reached"),
            ("first_frame", "not_reached"),
        ]
        .into_iter()
        .map(|(stage, status)| {
            json!({
                "stage": stage,
                "ok": status == "ok",
                "status": status,
                "blocker": if status == "ok" { Value::Null } else { json!({
                    "code": "UNSUPPORTED_JAVA_API",
                    "message": blocker,
                    "details": {"stage": stage},
                }) },
            })
        })
        .collect();
        let mut envelope = json!({
            "ok": false,
            "status": "unsupported",
            "error": {"code": "UNSUPPORTED_JAVA_API", "message": blocker},
            "result": {
                "reached_stage": "bind_application",
                "stages": stages,
                "package": "dev.acos.fixtures.nativehello",
                "events": ["bind_application=ok", "application_on_create=blocked"],
            },
        });
        assert!(serialized_len(&envelope) > MAX_REPLY_BYTES);
        enforce_cap(&mut envelope, MAX_REPLY_BYTES);
        assert!(serialized_len(&envelope) <= MAX_REPLY_BYTES);
        assert!(envelope["result"]["reply_capped"].is_null());
        assert_eq!(envelope["result"]["reached_stage"], "bind_application");
        let stages = envelope["result"]["stages"].as_array().unwrap();
        assert_eq!(stages.len(), 8);
        assert_eq!(stages[3]["stage"], "application_on_create");
        assert_eq!(stages[3]["status"], "blocked");
        assert_eq!(stages[3]["blocker"]["code"], "UNSUPPORTED_JAVA_API");
        // The whole text appears once (the envelope's top-level error is walked
        // first), bounded head-and-tail with a marker; every later copy is a
        // back-reference that still carries the actionable first line, so an
        // agent reading any rung finds the `--native` hint.
        let message = envelope["error"]["message"].as_str().unwrap();
        assert!(message.contains("nativeHello() is not implemented"), "{message}");
        assert!(message.contains("bounded for size"), "{message}");
        assert!(message.contains("frame 1"), "the tail survives: {message}");
        for rung in [3usize, 4, 7] {
            let repeat = stages[rung]["blocker"]["message"].as_str().unwrap();
            assert!(repeat.contains("not repeated"), "{repeat}");
            assert!(
                repeat.contains("nativeHello() is not implemented"),
                "{repeat}"
            );
        }
        // The top-level error keeps its code.
        assert_eq!(envelope["error"]["code"], "UNSUPPORTED_JAVA_API");
    }

    /// A blocked launch ladder must survive the cap: the reply has to be able to
    /// say which rung blocked. The blocker message is the bulk (the VM appends
    /// its API dump, and the same blocker repeats on every later rung), so only
    /// that text is bounded - the ladder, the statuses and the blocker code stay.
    #[test]
    fn a_capped_launch_ladder_keeps_every_rung_and_the_blocker() {
        let long = format!(
            "vm: Ldev/acos/fixtures/nativehello/NativeHelloApp;->nativeHello()Ljava/lang/String; \
             is not implemented\n{}",
            "  at frameworks/base/api-34\n".repeat(900)
        );
        assert!(long.len() > 12_000);
        let rung = |name: &str, status: &str, blocker: Value| {
            json!({"stage": name, "status": status, "ok": status == "ok", "ms": null,
                   "blocker": blocker})
        };
        let blocked = || {
            json!({"code": "UNSUPPORTED_JAVA_API", "message": long,
                   "details": {"api": "Ldev/raydo/...;->nativeHello()", "hint": "re-run with --native"}})
        };
        let mut envelope = json!({
            "ok": false,
            "status": "unsupported",
            "error": {"code": "UNSUPPORTED_JAVA_API", "message": "the native call did not run"},
            "result": {
                "stages": [
                    rung("apk_parsed", "ok", Value::Null),
                    rung("bind_application", "ok", Value::Null),
                    rung("application_on_create", "blocked", blocked()),
                    rung("client_transaction", "not_reached", blocked()),
                    rung("activity_on_create", "not_reached", blocked()),
                    rung("first_frame", "not_reached", blocked()),
                ],
                "reached_stage": "bind_application",
                "classes_loaded": 1659,
            },
        });
        assert!(
            serialized_pretty_len(&envelope) > MAX_REPLY_BYTES,
            "the fixture must exceed the cap: {}",
            serialized_pretty_len(&envelope)
        );
        let reduced = enforce_cap_pretty(&mut envelope, MAX_REPLY_BYTES);
        assert!(
            serialized_pretty_len(&envelope) <= MAX_REPLY_BYTES,
            "{}",
            serialized_pretty_len(&envelope)
        );
        assert!(reduced > 0);
        // The ladder is intact: every rung, in order, with its status.
        let stages = envelope["result"]["stages"].as_array().expect("ladder");
        assert_eq!(stages.len(), 6);
        assert_eq!(
            stages.iter().map(|s| s["stage"].as_str().unwrap()).collect::<Vec<_>>(),
            ["apk_parsed", "bind_application", "application_on_create",
             "client_transaction", "activity_on_create", "first_frame"]
        );
        assert_eq!(envelope["result"]["reached_stage"], "bind_application");
        // The blocking rung still answers "which, and why": code + first line,
        // with the byte count and the truncation flag.
        let blocker = &stages[2]["blocker"];
        assert_eq!(blocker["code"], "UNSUPPORTED_JAVA_API");
        assert_eq!(blocker["message_truncated"], true);
        assert!(
            blocker["message_bytes"].as_u64().unwrap() > 12_000,
            "{blocker:#?}"
        );
        let message = blocker["message"].as_str().expect("message");
        assert!(message.contains("nativeHello()"), "{message}");
        assert!(!message.contains("frameworks/base/api-34"), "{message}");
        // The pointer fallback is not used: this reply is still a ladder.
        assert!(envelope["result"].get("reply_capped").is_none());
    }

    /// A fix-shaped envelope whose `result` is far over the cap but whose
    /// diagnosis is small: the REL3C integration requirement is that the capped
    /// object still answers "did it pass, which step failed and why, and what
    /// produced this", not only "read the file".
    #[test]
    fn a_capped_verify_reply_keeps_the_outcome_failing_step_and_provenance() {
        let step = |index: usize, kind: &str, status: &str| json!({"index": index, "step": kind, "status": status, "duration_ms": 1});
        let mut steps = vec![
            step(0, "launch", "pass"),
            step(1, "tap", "pass"),
            json!({
                "index": 2,
                "step": "assert_text",
                "status": "fail",
                "duration_ms": 3,
                "error": {"code": "assertion_failed", "message": "expected \"Todo\" in the tree"},
            }),
        ];
        // Bulk: the real cap-filler is the step list and the assertion detail.
        for index in 3..400 {
            steps.push(json!({
                "index": index,
                "step": "assert_text",
                "status": "pass",
                "duration_ms": 1,
                "assertions": [{"detail": "y".repeat(120)}],
            }));
        }
        let mut envelope = json!({
            "ok": false,
            "status": "fail",
            "error": {"code": "assertion_failed", "message": "step 2 failed"},
            "result": {
                "artifacts_dir": "out/run",
                "verdict_path": "out/run/verdict.json",
                "provenance": {
                    "engine": "art",
                    "fidelity": "art-reference",
                    "apk": {"sha256_12": "8170835e70f2"},
                    "scenario": {"sha256_12": "4ac610c4ce06"},
                    "warnings": []
                },
                "verdict": {
                    "status": "fail",
                    "evidence_provenance": {"frames": "host-observed", "logs": "guest-asserted"},
                    "failure": {"code": "assertion_failed", "step_index": 2, "summary": "assert_text failed"},
                    "steps": steps,
                },
            },
        });
        assert!(
            serialized_len(&envelope) > MAX_REPLY_BYTES,
            "the fixture must exceed the cap: {}",
            serialized_len(&envelope)
        );
        let reduced = enforce_cap(&mut envelope, MAX_REPLY_BYTES);
        assert!(reduced > 0);
        assert!(serialized_len(&envelope) <= MAX_REPLY_BYTES);
        // Envelope outcome survives untouched.
        assert_eq!(envelope["status"], "fail");
        assert_eq!(envelope["error"]["code"], "assertion_failed");
        // Verdict outcome.
        assert_eq!(envelope["result"]["reply_capped"], true);
        assert_eq!(envelope["result"]["verdict_status"], "fail");
        // Failing step summary: index, kind, message.
        assert_eq!(envelope["result"]["failed_step"]["index"], 2);
        assert_eq!(envelope["result"]["failed_step"]["kind"], "assert_text");
        assert_eq!(
            envelope["result"]["failed_step"]["message"],
            "expected \"Todo\" in the tree"
        );
        // Provenance: apk/scenario identity and host vs guest evidence.
        assert_eq!(
            envelope["result"]["provenance"]["apk"]["sha256_12"],
            "8170835e70f2"
        );
        assert_eq!(
            envelope["result"]["evidence_provenance"]["frames"],
            "host-observed"
        );
        // Only the bulk is gone: no step list, no tree, no log list inline.
        assert!(envelope["result"].get("steps").is_none());
        assert!(envelope["result"].get("verdict").is_none());
    }

    #[test]
    fn shape_tree_with_disk_preserves_untruncated_disk_tree_when_inline_is_capped() {
        let dir = reply_test_dir("shape-with-disk");
        let inline_tree = large_tree(2);
        let disk_tree = large_tree(5);
        let opts = TreeShapeOptions {
            artifacts_dir: Some(dir.clone()),
            ..TreeShapeOptions::default()
        };
        let shaped = shape_tree_with_disk(&inline_tree, &disk_tree, Some(11), &opts);
        assert_eq!(shaped.total, 2);
        assert_eq!(shaped.returned, 2);
        let path = shaped.tree_path.expect("tree_path");
        let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(written["nodes"].as_array().unwrap().len(), 5);
        assert_eq!(
            written["nodes"][4]["text"],
            "Settings row 4 — the content in the middle"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn out_of_range_cursor_keeps_caller_cursor_and_sets_flag_and_note() {
        let dir = reply_test_dir("cursor-oor");
        let tree = large_tree(10);
        let opts = TreeShapeOptions {
            cursor: 50,
            artifacts_dir: Some(dir.clone()),
            ..TreeShapeOptions::default()
        };
        let shaped = shape_tree(&tree, Some(3), &opts);
        assert_eq!(shaped.total, 10);
        assert_eq!(shaped.returned, 0);
        assert_eq!(shaped.next_cursor, None);
        assert_eq!(shaped.view["cursor"], 50);
        assert_eq!(shaped.view["returned"], 0);
        assert_eq!(shaped.view["node_count"], 10);
        assert_eq!(shaped.view["cursor_out_of_range"], true);
        assert!(shaped.view.get("next_cursor").is_none());
        assert_eq!(shaped.view["nodes"].as_array().unwrap().len(), 0);
        let note = shaped.view["note"].as_str().unwrap();
        assert!(note.contains("cursor 50 is out of range"), "{note}");
        assert!(note.contains("10 compact nodes available"), "{note}");
        assert!(note.contains("full tree:"), "{note}");

        let empty_tree = json!({"max_nodes": 2000, "truncated": false, "nodes": []});
        let empty_opts = TreeShapeOptions {
            cursor: 1,
            ..TreeShapeOptions::default()
        };
        let empty_shaped = shape_tree(&empty_tree, None, &empty_opts);
        assert_eq!(empty_shaped.returned, 0);
        assert_eq!(empty_shaped.view["cursor"], 1);
        assert_eq!(empty_shaped.view["cursor_out_of_range"], true);
        assert!(empty_shaped.view["note"]
            .as_str()
            .unwrap()
            .contains("0 compact nodes available"));
        // Zero cursor on an empty tree is in-range (normal empty view).
        let ok_empty = shape_tree(&empty_tree, None, &TreeShapeOptions::default());
        assert!(ok_empty.view.get("cursor_out_of_range").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn max_nodes_caps_visible_compact_nodes_after_filtering_and_pages() {
        let dir = reply_test_dir("max-nodes-compact");
        let mut nodes = Vec::new();
        for i in 0..50 {
            nodes.push(json!({
                "id": format!("w{i}"),
                "class": "android.view.View",
                "resource_id": "",
                "text": "",
                "content_desc": "",
                "bounds": "[0,0][1,1]",
                "visible": true,
                "clickable": false,
                "children": []
            }));
        }
        for i in 0..45 {
            nodes.push(node(
                &format!("Settings row {i} — the content in the middle"),
                i as i32 * 50,
                false,
            ));
        }
        let tree = json!({"max_nodes": 2000, "truncated": false, "nodes": nodes});
        let one_opts = TreeShapeOptions {
            max_nodes: Some(1),
            artifacts_dir: Some(dir.clone()),
            ..TreeShapeOptions::default()
        };
        let one = shape_tree(&tree, Some(7), &one_opts);
        assert_eq!(one.total, 1);
        assert_eq!(one.returned, 1);
        assert_eq!(
            one.view["nodes"][0]["text"],
            "Settings row 0 — the content in the middle"
        );
        assert!(!one.complete);
        assert_eq!(one.truncated_by, Some("max_nodes"));
        assert!(!one.guest_truncated);
        assert!(one.max_nodes_truncated);
        assert_eq!(one.view["complete"], false);
        assert_eq!(one.view["truncated_by"], "max_nodes");
        assert_eq!(one.view["guest_truncated"], false);
        assert_eq!(one.view["max_nodes_truncated"], true);
        let path = one.tree_path.expect("tree_path");
        let on_disk: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(on_disk["nodes"].as_array().unwrap().len(), 95);
        assert_eq!(on_disk["truncated"], false);

        let capped_opts = TreeShapeOptions {
            max_nodes: Some(44),
            artifacts_dir: Some(dir.clone()),
            ..TreeShapeOptions::default()
        };
        let page1 = shape_tree(&tree, Some(7), &capped_opts);
        assert_eq!(page1.total, 44);
        assert_eq!(page1.returned, 40);
        assert_eq!(page1.next_cursor, Some(40));
        assert!(!page1.complete);
        let page2_opts = TreeShapeOptions {
            cursor: 40,
            max_nodes: Some(44),
            artifacts_dir: Some(dir.clone()),
            ..TreeShapeOptions::default()
        };
        let page2 = shape_tree(&tree, Some(7), &page2_opts);
        assert_eq!(page2.returned, 4);
        assert_eq!(page2.next_cursor, None);
        assert_eq!(
            page2.view["nodes"][0]["text"],
            "Settings row 40 — the content in the middle"
        );

        let all_opts = TreeShapeOptions {
            max_nodes: Some(45),
            artifacts_dir: Some(dir.clone()),
            ..TreeShapeOptions::default()
        };
        let exact = shape_tree(&tree, Some(7), &all_opts);
        assert!(exact.complete);
        assert_eq!(exact.truncated_by, None);
        let uncapped = shape_tree(&tree, Some(7), &TreeShapeOptions::default());
        assert_eq!(uncapped.total, 45);
        assert!(uncapped.complete);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn guest_truncation_and_max_nodes_are_reported_separately() {
        let mut tree = json!({
            "max_nodes": 2000,
            "truncated": true,
            "nodes": [node("Only", 0, false)]
        });
        let shaped = shape_tree(&tree, None, &TreeShapeOptions::default());
        assert!(!shaped.complete);
        assert_eq!(shaped.truncated_by, Some("guest"));
        assert!(shaped.guest_truncated);
        assert!(!shaped.max_nodes_truncated);
        assert_eq!(shaped.view["complete"], false);
        assert_eq!(shaped.view["truncated_by"], "guest");
        assert_eq!(shaped.view["guest_truncated"], true);
        assert_eq!(shaped.view["max_nodes_truncated"], false);

        let empty = json!({"max_nodes": 2000, "truncated": false, "nodes": []});
        let empty_shaped = shape_tree(&empty, None, &TreeShapeOptions::default());
        assert_eq!(empty_shaped.total, 0);
        assert!(empty_shaped.complete);
        assert_eq!(empty_shaped.truncated_by, None);
        assert_eq!(empty_shaped.view["complete"], true);
        assert_eq!(empty_shaped.view["truncated_by"], Value::Null);

        let empty_guest = json!({"max_nodes": 2000, "truncated": true, "nodes": []});
        let empty_guest_shaped = shape_tree(&empty_guest, None, &TreeShapeOptions::default());
        assert!(!empty_guest_shaped.complete);
        assert_eq!(empty_guest_shaped.truncated_by, Some("guest"));

        tree["nodes"] = json!([node("A", 0, false), node("B", 1, false)]);
        let capped_opts = TreeShapeOptions {
            max_nodes: Some(1),
            ..TreeShapeOptions::default()
        };
        let both = shape_tree(&tree, None, &capped_opts);
        assert_eq!(both.total, 1);
        assert!(!both.complete);
        assert_eq!(both.truncated_by, Some("guest"));
        assert!(both.guest_truncated);
        assert!(both.max_nodes_truncated);
        assert_eq!(both.view["truncated_by"], "guest");
        assert_eq!(both.view["max_nodes_truncated"], true);
    }

    #[test]
    fn strip_internal_reply_markers_removes_only_internal_fields() {
        let mut value = json!({
            "result": {
                "tree_shaped": true,
                "tree_compact": true,
                "tree_cursor": 0,
                "tree_complete": true,
                "tree": []
            }
        });
        strip_internal_reply_markers(&mut value);
        let result = value["result"].as_object().unwrap();
        assert!(!result.contains_key("tree_shaped"));
        assert!(!result.contains_key("tree_compact"));
        assert!(!result.contains_key("tree_cursor"));
        assert_eq!(result["tree_complete"], true);
    }

    #[test]
    fn compact_page_text_renders_the_capped_page_only() {
        let tree = large_tree(5);
        let opts = TreeShapeOptions {
            max_nodes: Some(2),
            ..TreeShapeOptions::default()
        };
        let shaped = shape_tree(&tree, None, &opts);
        let page = shaped.view["nodes"].as_array().unwrap();
        let text = compact_page_text(page);
        assert!(text.contains("Settings row 0"));
        assert!(text.contains("Settings row 1"));
        assert!(!text.contains("Settings row 2"));
        assert_eq!(page.len(), 2);
    }

    #[test]
    fn shape_result_tree_publishes_completeness_fields() {
        let mut value = json!({"result": {"tree": large_tree(4)}});
        let opts = TreeShapeOptions {
            max_nodes: Some(2),
            ..TreeShapeOptions::default()
        };
        assert!(shape_result_tree(&mut value, Some(5), &opts));
        assert_eq!(value.pointer("/result/tree_complete"), Some(&json!(false)));
        assert_eq!(
            value.pointer("/result/tree_truncated_by"),
            Some(&json!("max_nodes"))
        );
        assert_eq!(value.pointer("/result/truncated"), Some(&json!(true)));
        assert_eq!(value.pointer("/result/tree_guest_truncated"), Some(&json!(false)));
        assert_eq!(
            value.pointer("/result/tree_max_nodes_truncated"),
            Some(&json!(true))
        );

        let mut complete = json!({"result": {"tree": large_tree(2)}});
        assert!(shape_result_tree(
            &mut complete,
            Some(5),
            &TreeShapeOptions::default()
        ));
        assert_eq!(
            complete.pointer("/result/tree_complete"),
            Some(&json!(true))
        );
        assert_eq!(
            complete.pointer("/result/tree_truncated_by"),
            Some(&Value::Null)
        );
    }

    fn inspect_like_result() -> Value {
        json!({
            "apk_path": "/tmp/large.apk",
            "package": "com.example.large",
            "version_name": "1.2.3",
            "version_code": 42,
            "min_sdk": 24,
            "target_sdk": 34,
            "apk_size_bytes": 12345678,
            "launcher_activity": "com.example.large/.Main",
            "native_abis": ["x86_64"],
            "components": {
                "activities": [{"name": "A"}, {"name": "B"}],
                "services": [{"name": "S"}],
                "receivers": [],
                "providers": [{"name": "P"}]
            },
            "dex_files": (0..400).map(|i| json!({"name": format!("classes{i}.dex"), "size": 1000})).collect::<Vec<_>>(),
            "native_libs": [{"abi": "x86_64", "name": "libx.so", "size": 2}],
            "permissions": [{"name": "android.permission.INTERNET", "max_sdk": null}],
        })
    }

    #[test]
    fn inspect_summary_keeps_the_scalars_an_agent_acts_on() {
        let summary = inspect_summary(&inspect_like_result()).expect("inspect summary");
        assert_eq!(summary["package"], json!("com.example.large"));
        assert_eq!(summary["version"], json!("1.2.3"));
        assert_eq!(summary["version_name"], json!("1.2.3"));
        assert_eq!(summary["activities_count"], json!(2));
        assert_eq!(summary["component_counts"]["services"], json!(1));
        assert_eq!(
            summary["launcher_activity"],
            json!("com.example.large/.Main")
        );
        assert_eq!(summary["native_abis"], json!(["x86_64"]));
        assert_eq!(summary["min_sdk"], json!(24));
        assert_eq!(summary["target_sdk"], json!(34));
        assert_eq!(summary["apk_size_bytes"], json!(12345678));
        assert!(inspect_summary(&json!({"package": "x"})).is_none());
    }

    #[test]
    fn a_capped_inspect_reply_keeps_its_summary_and_artifact_path_inline() {
        let mut value = json!({"result": inspect_like_result()});
        let before = serialized_len(&value);
        assert!(before > 2 * 1024);
        assert!(enforce_cap(&mut value, 2 * 1024) > 0);
        let result = value["result"].as_object().expect("result");
        assert_eq!(result["reply_capped"], json!(true));
        assert_eq!(result["package"], json!("com.example.large"));
        assert_eq!(result["version"], json!("1.2.3"));
        assert_eq!(result["activities_count"], json!(2));
        assert_eq!(
            result["launcher_activity"],
            json!("com.example.large/.Main")
        );
        assert_eq!(result["native_abis"], json!(["x86_64"]));
        assert!(result.get("dex_files").is_none());
    }

    #[test]
    fn a_capped_verify_reply_keeps_capture_and_evidence_paths_inline() {
        let mut value = json!({"result": {
            "artifacts_dir": "/tmp/out-c5",
            "verdict_path": "/tmp/out-c5/verdict.json",
            "verdict": {
                "status": "pass",
                "captures": {"shot0": "frames/2-shot0.png"},
                "evidence": {
                    "artifacts": "/tmp/out-c5",
                    "verdict": "/tmp/out-c5/verdict.json",
                    "engine_report": "/tmp/out-c5/engine.json"
                },
                "steps": (0..500).map(|i| json!({"index": i, "status": "pass", "message": "x".repeat(100)})).collect::<Vec<_>>()
            }
        }});
        assert!(enforce_cap(&mut value, 4 * 1024) > 0);
        let result = value["result"].as_object().expect("result");
        assert_eq!(result["reply_capped"], json!(true));
        assert_eq!(result["captures"]["shot0"], json!("frames/2-shot0.png"));
        assert_eq!(
            result["evidence"]["verdict"],
            json!("/tmp/out-c5/verdict.json")
        );
        assert_eq!(result["artifacts_dir"], json!("/tmp/out-c5"));
        assert_eq!(result["verdict_path"], json!("/tmp/out-c5/verdict.json"));
    }

    #[test]
    fn targeted_control_query_filters_adds_role_and_preserves_truncation() {
        let tree = json!({
            "truncated": true,
            "nodes": [
                {
                    "id": "n0",
                    "class": "android.widget.TextView",
                    "resource_id": "com.example:id/title",
                    "text": "Save",
                    "content_desc": "",
                    "bounds": "[0,0][200,80]",
                    "visible": true,
                    "enabled": true,
                    "clickable": false,
                    "children": []
                },
                {
                    "id": "n1",
                    "class": "android.widget.Button",
                    "resource_id": "com.example:id/save_btn",
                    "text": "Save",
                    "content_desc": "",
                    "bounds": "[0,100][200,180]",
                    "visible": true,
                    "enabled": true,
                    "clickable": true,
                    "children": []
                },
                {
                    "id": "n2",
                    "class": "android.widget.Button",
                    "resource_id": "com.example:id/cancel_btn",
                    "text": "Cancel",
                    "content_desc": "",
                    "bounds": "[0,200][200,280]",
                    "visible": true,
                    "enabled": true,
                    "clickable": true,
                    "children": []
                }
            ]
        });
        let opts = TreeShapeOptions {
            query: Some("save".into()),
            clickable_only: true,
            omit_bounds: true,
            ..Default::default()
        };
        let shaped = shape_tree_with_disk(&tree, &tree, Some(1), &opts);
        assert_eq!(shaped.total, 1);
        assert!(!shaped.complete);
        assert_eq!(shaped.truncated_by, Some("guest"));
        let nodes = shaped.view["nodes"].as_array().unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0]["id"], json!("n1"));
        assert_eq!(nodes[0]["role"], json!("button"));
        assert_eq!(nodes[0]["clickable"], json!(true));
        assert!(nodes[0].get("bounds").is_none());
    }
}
