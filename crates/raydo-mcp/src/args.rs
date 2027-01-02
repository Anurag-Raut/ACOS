//! Unknown-argument rejection for every MCP tool.
//!
//! The bug this module exists for (feedback 2026-11-15): the session tools
//! advertised `"additionalProperties": true`, so `raydo_observe_tree
//! {"screenshot": true}` on a build that had no `screenshot` argument looked
//! like a success — the caller believed it had a PNG, and the reply was an
//! ordinary tree. An unknown argument is a caller error and must be answered
//! as one, naming the argument and the names that do exist, so a typo costs one
//! error instead of a silently wrong run.
//!
//! Two layers, one rule:
//!
//! 1. every published schema says `"additionalProperties": false`
//!    ([`crate::descriptors`]), so a client that validates locally refuses the
//!    same call;
//! 2. [`check`] rejects it in the dispatcher ([`crate::server`]) regardless of
//!    what the client validated, because a schema is advice and the server is
//!    the authority.
//!
//! Only top-level argument names are checked: `base` is an object the protocol
//! owns and its own fields are typed there.

use serde_json::{json, Value};

use raydo_protocol::{
    Backend as ProtocolBackend, Envelope, ErrorCode, Fidelity, Metrics, ProtocolError,
};

/// A `did you mean` suggestion for a misspelled argument, if one is close.
///
/// Case-insensitive edit distance 1 (one insertion/deletion/substitution) or a
/// prefix match, which covers the typos that actually happen
/// (`screenshot`/`screenshots`, `timeout` for `timeout_ms` is reported but not
/// guessed as a rename).
pub fn suggestion<'a>(unknown: &str, valid: &'a [String]) -> Option<&'a str> {
    let mut best: Option<(usize, &str)> = None;
    for name in valid {
        let distance = edit_distance(&unknown.to_ascii_lowercase(), &name.to_ascii_lowercase());
        let is_prefix = name.len() > unknown.len() && name.starts_with(unknown);
        let score = if distance <= 1 || is_prefix {
            Some(distance)
        } else {
            None
        };
        if let Some(score) = score {
            if best.is_none_or(|(current, _)| score < current) {
                best = Some((score, name.as_str()));
            }
        }
    }
    best.map(|(_, name)| name)
}

/// Levenshtein distance, capped at two (only "is it a typo" matters).
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.len().abs_diff(b.len()) > 2 {
        return 3;
    }
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let substitute = previous[j] + usize::from(ca != cb);
            let insert = current[j] + 1;
            let delete = previous[j + 1] + 1;
            current.push(substitute.min(insert).min(delete));
        }
        previous = current;
    }
    previous[b.len()]
}

/// Reject the call when `args` carries a top-level name `schema` does not
/// declare. Returns `None` for a valid call (or a schema without properties).
///
/// The error is `INVALID_ARGUMENT` — the caller's mistake, retryable after
/// fixing the argument — with `details.unknown` and `details.valid`, and a hint
/// that lists the valid names.
pub fn check(tool: &str, args: &Value, schema: &Value) -> Option<Envelope> {
    let mut unknown = std::collections::BTreeMap::new();
    collect_unknown(schema, schema, args, "", &mut unknown);
    if unknown.is_empty() {
        return None;
    }
    let all_top_level = unknown
        .keys()
        .all(|path| !path.contains('.') && !path.contains('['));
    if all_top_level {
        let unknown_names: Vec<&str> = unknown.keys().map(String::as_str).collect();
        let valid: Vec<String> = schema
            .get("properties")
            .and_then(Value::as_object)
            .map(|properties| properties.keys().cloned().collect())
            .unwrap_or_default();
        return Some(unknown_envelope(tool, &unknown_names, &valid, None));
    }
    let names: Vec<String> = unknown.keys().cloned().collect();
    let (path, (key, valid)) = unknown.iter().next().expect("non-empty");
    let message = format!(
        "unknown argument{} for `{tool}`: {}",
        if names.len() == 1 { "" } else { "s" },
        names
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut valid_sorted = valid.clone();
    valid_sorted.sort();
    let hint = format!(
        "`{path}` is not a declared field (`{key}` is unknown). Valid fields at that object: {}. An unknown argument is rejected instead of ignored.",
        valid_sorted
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let error = ProtocolError::new(ErrorCode::InvalidArgument, message)
        .with_hint(hint)
        .with_details(json!({
            "tool": tool,
            "unknown": names,
            "path": path,
            "key": key,
            "valid": valid_sorted,
            "field": "arguments",
        }));
    Some(Envelope::failure(
        "req_invalid_argument",
        ProtocolBackend::RaydoNative,
        Fidelity::StaticAnalysis,
        error,
        Metrics::wall_ms(0),
    ))
}

fn unknown_envelope(tool: &str, unknown: &[&str], valid: &[String], path: Option<&str>) -> Envelope {
    let mut valid_sorted: Vec<String> = valid.to_vec();
    valid_sorted.sort();
    let mut message = format!(
        "unknown argument{} for `{tool}`: {}",
        if unknown.len() == 1 { "" } else { "s" },
        unknown
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    if let Some(guess) = unknown
        .iter()
        .find_map(|name| suggestion(name, &valid_sorted).map(|guess| (*name, guess)))
    {
        message.push_str(&format!(" (did you mean `{}`?)", guess.1));
    }
    let hint = format!(
        "Valid arguments for `{tool}`: {}. An unknown argument is rejected instead of ignored: \
         a call that silently drops an argument looks like a success for work that never \
         happened.",
        valid_sorted
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let mut details = json!({
        "tool": tool,
        "unknown": unknown,
        "valid": valid_sorted,
        "field": "arguments",
    });
    if let Some(path) = path {
        details["path"] = json!(path);
    }
    let error = ProtocolError::new(ErrorCode::InvalidArgument, message)
        .with_hint(hint)
        .with_details(details);
    Envelope::failure(
        "req_invalid_argument",
        ProtocolBackend::RaydoNative,
        Fidelity::StaticAnalysis,
        error,
        Metrics::wall_ms(0),
    )
}

fn resolve_schema<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let pointer = reference.strip_prefix('#').unwrap_or(reference);
        if let Some(target) = root.pointer(pointer) {
            return resolve_schema(root, target);
        }
    }
    schema
}

fn json_type_matches(value: &Value, expected: &str) -> bool {
    match expected {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn schema_type_matches(value: &Value, schema: &Value) -> bool {
    match schema.get("type") {
        Some(Value::String(expected)) => json_type_matches(value, expected),
        Some(Value::Array(expected)) => expected
            .iter()
            .filter_map(Value::as_str)
            .any(|expected| json_type_matches(value, expected)),
        _ => true,
    }
}

fn schema_enum_matches(value: &Value, schema: &Value) -> bool {
    schema
        .get("enum")
        .and_then(Value::as_array)
        .is_none_or(|values| values.contains(value))
}

fn branch_matches(root: &Value, schema: &Value, value: &Value) -> bool {
    if schema == &Value::Bool(true) || schema == &Value::Bool(false) {
        return schema == &Value::Bool(true);
    }
    let schema = resolve_schema(root, schema);
    if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
        if !branches.iter().all(|branch| branch_matches(root, branch, value)) {
            return false;
        }
    }
    if let Some(branches) = schema
        .get("anyOf")
        .or_else(|| schema.get("oneOf"))
        .and_then(Value::as_array)
    {
        if !branches.iter().any(|branch| branch_matches(root, branch, value)) {
            return false;
        }
    }
    if !schema_type_matches(value, schema) || !schema_enum_matches(value, schema) {
        return false;
    }
    if let Some(object) = value.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for field in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(field) {
                    return false;
                }
            }
        }
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (key, child) in object {
                if let Some(property) = properties.get(key) {
                    if !branch_matches(root, property, child) {
                        return false;
                    }
                }
            }
        }
    }
    if let Some(array) = value.as_array() {
        if let Some(items) = schema.get("items") {
            if !array.iter().all(|item| branch_matches(root, items, item)) {
                return false;
            }
        }
    }
    true
}

fn path_child(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else if key.starts_with('[') {
        format!("{path}{key}")
    } else {
        format!("{path}.{key}")
    }
}

fn collect_unknown(
    root: &Value,
    schema: &Value,
    value: &Value,
    path: &str,
    unknown: &mut std::collections::BTreeMap<String, (String, Vec<String>)>,
) {
    if schema == &Value::Bool(true) || schema == &Value::Bool(false) {
        return;
    }
    let schema = resolve_schema(root, schema);
    if let Some(branches) = schema.get("allOf").and_then(Value::as_array) {
        for branch in branches {
            collect_unknown(root, branch, value, path, unknown);
        }
    }
    if let Some(branches) = schema
        .get("anyOf")
        .or_else(|| schema.get("oneOf"))
        .and_then(Value::as_array)
    {
        for branch in branches {
            if branch_matches(root, branch, value) {
                collect_unknown(root, branch, value, path, unknown);
            }
        }
        return;
    }
    if let Some(object) = value.as_object() {
        let properties = schema.get("properties").and_then(Value::as_object);
        let additional = schema.get("additionalProperties");
        let closed = additional == Some(&Value::Bool(false))
            || (properties.is_some() && additional.is_none());
        for (key, child) in object {
            let child_path = path_child(path, key);
            if let Some(property) = properties.and_then(|properties| properties.get(key)) {
                collect_unknown(root, property, child, &child_path, unknown);
            } else if closed {
                let mut valid: Vec<String> = properties
                    .map(|properties| properties.keys().cloned().collect())
                    .unwrap_or_default();
                valid.sort();
                unknown.insert(child_path, (key.clone(), valid));
            } else if let Some(additional) = additional {
                if additional != &Value::Bool(true) {
                    collect_unknown(root, additional, child, &child_path, unknown);
                }
            }
        }
    }
    if let Some(array) = value.as_array() {
        if let Some(items) = schema.get("items") {
            for (index, item) in array.iter().enumerate() {
                collect_unknown(root, items, item, &path_child(path, &format!("[{index}]")), unknown);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "apk": {"type": "string"},
                "settle": {"type": "string"},
                "screenshot": {"type": "boolean"},
                "base": {"type": "object"}
            }
        })
    }

    #[test]
    fn known_arguments_pass() {
        assert!(check("raydo_observe_tree", &json!({"screenshot": true}), &schema()).is_none());
        assert!(check("raydo_observe_tree", &json!({}), &schema()).is_none());
    }

    #[test]
    fn an_unknown_argument_names_itself_and_the_valid_ones() {
        let envelope = check(
            "raydo_observe",
            &json!({"apk": "a.apk", "screenshots": true}),
            &schema(),
        )
        .expect("rejected");
        assert_eq!(envelope.status().as_str(), "error");
        let error = envelope.error().expect("error");
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        assert!(error.message.contains("`screenshots`"), "{}", error.message);
        assert!(error.hint.as_str().contains("`settle`"), "{:?}", error.hint);
        let details = error.details.clone().expect("details");
        assert_eq!(details["unknown"], json!(["screenshots"]));
        assert_eq!(
            details["valid"],
            json!(["apk", "base", "screenshot", "settle"])
        );
        // The near miss is named, so one retry is enough.
        assert!(
            error.message.contains("did you mean `screenshot`"),
            "{}",
            error.message
        );
    }

    #[test]
    fn a_far_off_name_is_still_rejected_without_a_guess() {
        let envelope = check("raydo_tap", &json!({"x": 1, "y": 2, "nope": 3}), &schema()).unwrap();
        let error = envelope.error().unwrap();
        assert!(error.message.contains("`nope`"), "{}", error.message);
        assert!(!error.message.contains("did you mean"), "{}", error.message);
    }

    #[test]
    fn edit_distance_is_capped() {
        assert_eq!(edit_distance("apk", "apk"), 0);
        assert_eq!(edit_distance("apk", "apks"), 1);
        assert_eq!(edit_distance("settle", "settl"), 1);
        assert_eq!(edit_distance("completely-different", "apk"), 3);
    }

    #[test]
    fn nested_unknown_arguments_are_rejected_with_their_path() {
        let schema = json!({
            "type": "object",
            "properties": {
                "base": {"$ref": "#/$defs/base"},
                "action": {
                    "oneOf": [
                        {"type": "object", "required": ["type", "selector"], "properties": {
                            "type": {"type": "string", "enum": ["tap"]},
                            "selector": {"$ref": "#/$defs/selector"},
                            "bogus": {"type": "boolean"}
                        }, "additionalProperties": false},
                        {"type": "object", "required": ["type", "text"], "properties": {
                            "type": {"type": "string", "enum": ["type"]},
                            "text": {"type": "string"}
                        }, "additionalProperties": false}
                    ]
                },
                "extras": {"type": "object", "additionalProperties": {"$ref": "#/$defs/extra"}}
            },
            "additionalProperties": false,
            "$defs": {
                "base": {
                    "type": "object",
                    "properties": {"session_id": {"type": "string"}},
                    "additionalProperties": false
                },
                "selector": {
                    "type": "object",
                    "properties": {"id": {"type": "string"}, "text": {"type": "string"}},
                    "additionalProperties": false
                },
                "extra": {
                    "oneOf": [
                        {"type": "string"},
                        {"type": "object", "required": ["type", "value"], "properties": {
                            "type": {"type": "string"},
                            "value": {}
                        }, "additionalProperties": false}
                    ]
                }
            }
        });

        let base = check("raydo_tap", &json!({"base": {"bogus": 1}}), &schema).unwrap();
        let error = base.error().unwrap();
        assert!(error.message.contains("base.bogus"), "{}", error.message);
        let details = error.details.clone().unwrap();
        assert_eq!(details["path"], "base.bogus");
        assert_eq!(details["key"], "bogus");
        assert_eq!(details["valid"], json!(["session_id"]));

        let selector = check(
            "raydo_tap",
            &json!({"action": {"type": "tap", "selector": {"id": "x", "nope": true}}}),
            &schema,
        )
        .unwrap();
        let error = selector.error().unwrap();
        assert!(
            error.message.contains("action.selector.nope"),
            "{}",
            error.message
        );
        assert_eq!(
            error.details.as_ref().unwrap()["path"],
            "action.selector.nope"
        );

        let selected_branch = check(
            "raydo_tap",
            &json!({"action": {"type": "type", "text": "hello"}}),
            &schema,
        );
        assert!(selected_branch.is_none());

        let extra = check(
            "raydo_tap",
            &json!({"extras": {"count": {"type": "int", "value": 1, "oops": 2}}}),
            &schema,
        )
        .unwrap();
        let error = extra.error().unwrap();
        assert!(
            error.message.contains("extras.count.oops"),
            "{}",
            error.message
        );
        assert_eq!(
            error.details.as_ref().unwrap()["path"],
            "extras.count.oops"
        );
    }

    #[test]
    fn published_session_tool_schemas_reject_unknown_nested_fields() {
        for (tool, args, path) in [
            (
                "raydo_launch",
                json!({"base": {"session_id": "s", "extra": true}}),
                "base.extra",
            ),
            (
                "raydo_swipe",
                json!({"from": {"x": 1, "y": 2, "z": 3}}),
                "from.z",
            ),
            (
                "raydo_swipe",
                json!({"until": {"text": "Row", "bogus": 1}}),
                "until.bogus",
            ),
            (
                "raydo_annotations",
                json!({"action": "add", "nodes": [{"class": "View", "bogus": 1}]}),
                "nodes[0].bogus",
            ),
        ] {
            let info = crate::descriptors::tool_infos(&crate::backend::Capabilities::unprobed())
                .into_iter()
                .find(|info| info.tool_name == tool)
                .expect("tool advertised");
            let envelope = check(tool, &args, &info.input_schema)
                .unwrap_or_else(|| panic!("{tool} accepted {args}"));
            let error = envelope.error().unwrap();
            assert!(
                error.message.contains(path),
                "{tool}: {} missing {path}",
                error.message
            );
        }
    }
}
