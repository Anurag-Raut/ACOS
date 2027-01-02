//! MCP protocol constants and tool-descriptor augmentation.
//!
//! The tool list is the protocol's [`raydo_protocol::mcp_tools`] plus two server
//! tools (`raydo_capabilities`, `raydo_help`). Every command appears whether or not
//! it is implemented: the descriptor is annotated with `available` and `fidelity`
//! in `annotations` and `_meta` so an agent can see what exists *now*.

use raydo_protocol::{mcp_tools, Backend, CommandName, Fidelity};
use serde_json::{json, Value};

use crate::backend::Capabilities;

/// The protocol revision this server defaults to.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-03-26";

/// Protocol revisions this server understands, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26"];

/// Choose the revision to use for a client's requested version.
///
/// If the client requests a revision we implement we echo it; otherwise we
/// answer with our default, which the client must accept or disconnect.
pub fn negotiate(client_version: &str) -> String {
    if SUPPORTED_PROTOCOL_VERSIONS.contains(&client_version) {
        client_version.to_string()
    } else {
        LATEST_PROTOCOL_VERSION.to_string()
    }
}

/// Whether the negotiated revision carries `structuredContent` (2025-06-18).
pub fn supports_structured_content(version: &str) -> bool {
    version == "2025-06-18"
}

/// Server name reported in `initialize`.
pub const SERVER_NAME: &str = "raydo-mcp";

/// Server version reported in `initialize`.
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Tool name for the capability probe.
pub const CAPABILITIES_TOOL: &str = "raydo_capabilities";

/// Tool name for the self-description.
pub const HELP_TOOL: &str = "raydo_help";

/// Server-local in-process session tool names (served by
/// [`crate::session_backend::SessionBackend`], not by the `raydo` subprocess).
///
/// `raydo_test` runs `raydo test --json` and holds no session.
///
/// `raydo_doctor` is also server-local: it delegates to `raydo doctor --json`,
/// but its report is a JSON object rather than an Raydo envelope, so it is
/// handled in the same dispatch path.
pub const SESSION_TOOL_NAMES: &[&str] = &[
    // NET4: the network module's control verb, advertised with the schema
    // `raydo_netd::net_ctl` defines (the session API dispatches the same verb).
    raydo_netd::net_ctl::NET_CTL_TOOL,
    "raydo_launch",
    "raydo_observe_tree",
    "raydo_tap",
    "raydo_key",
    "raydo_text",
    "raydo_swipe",
    "raydo_logs",
    "raydo_files",
    "raydo_status",
    "raydo_doctor",
    "raydo_test",
    "raydo_services",
    "raydo_service_ctl",
    "raydo_annotations",
    "raydo_record",
];

/// Identify a command from its wire name (`run-dex`).
pub fn command_from_wire(wire: &str) -> Option<CommandName> {
    all_commands().iter().copied().find(|c| c.as_str() == wire)
}

/// Identify a command from its MCP tool name (`raydo_run_dex`).
pub fn command_from_tool(tool: &str) -> Option<CommandName> {
    all_commands()
        .iter()
        .copied()
        .find(|c| c.tool_name() == tool)
}

/// Every command, in stable order.
pub fn all_commands() -> &'static [CommandName] {
    &[
        CommandName::Inspect,
        CommandName::RunDex,
        CommandName::Run,
        CommandName::Observe,
        CommandName::Capture,
        CommandName::Action,
        CommandName::Assert,
        CommandName::Events,
        CommandName::Reset,
        CommandName::Profile,
        CommandName::Destroy,
        CommandName::Verify,
        CommandName::CapabilityReport,
    ]
}

/// The fidelity a command produces (or will produce) when it works.
pub fn command_fidelity(command: CommandName) -> Fidelity {
    match command {
        CommandName::Inspect | CommandName::CapabilityReport => Fidelity::StaticAnalysis,
        _ => Fidelity::NativeRuntime,
    }
}

/// The backend expected to serve a command when implemented.
pub fn command_backend(_command: CommandName) -> Backend {
    Backend::RaydoNative
}

/// One tool as exposed by this server.
#[derive(Debug, Clone)]
pub struct ToolInfo {
    /// MCP tool name.
    pub tool_name: String,
    /// The underlying Raydo command, when this is a protocol tool.
    pub command: Option<CommandName>,
    /// Agent-facing description.
    pub description: String,
    /// JSON Schema for `arguments`.
    pub input_schema: Value,
    /// Whether the current backend can execute it.
    pub available: bool,
    /// Expected fidelity.
    pub fidelity: Fidelity,
    /// Why it is unavailable, when it is.
    pub reason: Option<String>,
}

impl ToolInfo {
    /// Render the tool for `tools/list`, annotated for the negotiated revision.
    pub fn to_json(&self, protocol_version: &str) -> Value {
        let availability = if self.available {
            "available=true".to_string()
        } else {
            "available=false".to_string()
        };
        let marker = match self.command {
            Some(command) => format!(
                "\n\n[MCP: {availability} fidelity={} command={}]",
                self.fidelity.as_str(),
                command.as_str()
            ),
            None => format!(
                "\n\n[MCP: {availability} fidelity={}]",
                self.fidelity.as_str()
            ),
        };
        let description = format!("{}{marker}", self.description);

        let read_only = matches!(
            self.command,
            Some(
                CommandName::Inspect
                    | CommandName::Observe
                    | CommandName::Events
                    | CommandName::Profile
                    | CommandName::CapabilityReport
            )
        ) || self.command.is_none();
        let annotations = json!({
            "title": title_for(self),
            "readOnlyHint": read_only,
            "destructiveHint": false,
            "idempotentHint": read_only,
            "openWorldHint": false,
            "available": self.available,
            "fidelity": self.fidelity.as_str(),
        });
        let meta = json!({
            "raydo": {
                "available": self.available,
                "fidelity": self.fidelity.as_str(),
                "command": self.command.map(|c| c.as_str()),
                "tool": self.tool_name,
                "reason": self.reason,
            }
        });
        let mut tool = json!({
            "name": self.tool_name,
            "description": description,
            "inputSchema": self.input_schema,
            "annotations": annotations,
            "_meta": meta,
        });
        if protocol_version == "2025-06-18" {
            // `title` is a first-class field in 2025-06-18.
            tool["title"] = json!(title_for(self));
        }
        tool
    }
}

fn title_for(tool: &ToolInfo) -> String {
    match tool.command {
        Some(command) => format!("raydo {}", command.as_str()),
        None => tool.tool_name.clone(),
    }
}

/// Build all tool descriptors for the current capability snapshot.
pub fn tool_infos(caps: &Capabilities) -> Vec<ToolInfo> {
    let mut tools: Vec<ToolInfo> = mcp_tools()
        .tools
        .into_iter()
        .map(|descriptor| {
            let command = command_from_tool(&descriptor.name);
            let command = command.or_else(|| {
                descriptor
                    .name
                    .strip_prefix("raydo_")
                    .and_then(|s| command_from_wire(&s.replace('_', "-")))
            });
            let (available, reason) = match command {
                Some(command) if caps.is_supported(command) => (true, None),
                Some(_) => (
                    false,
                    Some(if caps.probed {
                        "the raydo backend does not implement this command yet".to_string()
                    } else {
                        caps.probe_error
                            .clone()
                            .unwrap_or_else(|| "the raydo backend was not found".to_string())
                    }),
                ),
                None => (false, Some("unrecognised protocol command".to_string())),
            };
            let input_schema = protocol_tool_schema(&descriptor.name, descriptor.input_schema);
            ToolInfo {
                tool_name: descriptor.name,
                command,
                description: descriptor.description,
                input_schema,
                available,
                fidelity: command
                    .map(command_fidelity)
                    .unwrap_or(Fidelity::StaticAnalysis),
                reason,
            }
        })
        .collect();
    tools.push(capabilities_tool());
    tools.push(help_tool());
    tools.extend(session_tools());
    tools
}

/// Protocol tools the session backend addresses by session id.
///
/// `SessionBackend` resolves the session from `base.session_id` **or** a
/// top-level `session_id` (`session_backend::session_id`, and
/// `forward_session_tool` copies the top-level form into `base` before any
/// daemon sees it). The typed protocol request structs carry the id in `base`
/// only, so the published schema is extended here — one helper used by both the
/// tool list and the dispatcher's argument check, so the two cannot drift and a
/// documented call (`tools/release/mcp_smoke.py`'s
/// `raydo_destroy {"session_id": sid}`) is not rejected by our own schema.
pub const SESSION_ADDRESSED_PROTOCOL_TOOLS: &[&str] =
    &["raydo_observe", "raydo_reset", "raydo_destroy", "raydo_run", "raydo_action"];

/// The `settle_timeout_ms` property the session verbs publish.
///
/// The daemon applies a per-request settle deadline to **every** session verb
/// (`ArtSession::set_settle_timeout` before the verb runs), and `raydo session
/// key`/`raydo session text` forward it. The schemas for those two verbs did not
/// declare it, so REL3B's unknown-argument rule turned the CLI's own documented
/// call into `INVALID_ARGUMENT`. One property, one description.
fn settle_timeout_property() -> Value {
    json!({
        "type": "integer", "minimum": 1, "maximum": 600000,
        "description": "P12b: bound this verb's strict/fast settle wait. On timeout the reply \
                        still carries the latest tree and frame identity with `settled:false` \
                        and `bound:timeout`; a timeout is never assertion evidence."
    })
}

fn verbose_property() -> Value {
    json!({
        "type": "boolean",
        "description": "v0.8.0: return the pre-lean verbose blocks. Launch replies keep the \
                        full module catalog (`modules`), input replies keep the full hit-test \
                        `target`, and observation/action replies keep every settle/timing \
                        field. Default false."
    })
}

/// The `session_id` property every session-addressed tool publishes.
fn session_id_property() -> Value {
    json!({
        "type": "string",
        "description": "Session to address, the same value as `base.session_id` (the \
                        documented short form: `raydo_observe_tree {\"session_id\": \
                        \"mcp-1234\", \"screenshot\": true}`). Omit it when exactly one \
                        live session exists; with zero or two or more live sessions the \
                        tool returns SESSION_NOT_FOUND listing the live session ids."
    })
}

/// Add the top-level `session_id` to a closed schema (idempotent) and drop
/// `base` from `required` because `SessionBackend` defaults `base` to this
/// server's session id (`mcp-<pid>`).
fn with_session_id(mut schema: Value) -> Value {
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        properties
            .entry("session_id".to_string())
            .or_insert_with(session_id_property);
    }
    if let Some(obj) = schema.as_object_mut() {
        let empty = if let Some(req) = obj.get_mut("required").and_then(Value::as_array_mut) {
            req.retain(|v| v.as_str() != Some("base"));
            req.is_empty()
        } else {
            false
        };
        if empty {
            obj.remove("required");
        }
    }
    schema
}

/// Protocol tools whose reply REL3C shapes with `full`/`cursor`, and/or whose
/// verb honours a per-request settle deadline.
///
/// REL3C added the compact/paged reply (`full`, `cursor`) and the daemon applies
/// `settle_timeout_ms` to *every* session verb (`set_settle_timeout` before the
/// verb runs), but only the session-tool schemas learned about them. The
/// protocol tools kept the schema generated from their request struct, so
/// callers that use the documented arguments were rejected by REL3B's
/// unknown-argument rule: the REL3C reply test's own `raydo_verify {cursor: 200}`
/// and the CLI's own `raydo session observe` (`full`, `cursor`,
/// `settle_timeout_ms`) both came back `INVALID_ARGUMENT`. Publishing them here
/// is the honest side of that contract: the arguments exist and do work, so the
/// schema must not deny them.
pub const PAGED_REPLY_PROTOCOL_TOOLS: &[&str] = &["raydo_observe", "raydo_verify"];

/// Protocol tools that honour `settle_timeout_ms`.
///
/// The daemon sets the per-request settle deadline before every session verb, so
/// the tools that can be pointed at a live session take it. `raydo_verify` is a
/// whole run, not a verb on a held session, so it does not.
pub const SETTLE_PROTOCOL_TOOLS: &[&str] = &["raydo_observe"];

/// Add the reply-shaping (`full`, `cursor`) and/or settle arguments the server
/// layer accepts on top of a protocol tool's own request (idempotent).
fn with_reply_arguments(mut schema: Value, paging: bool, settle: bool) -> Value {
    let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return schema;
    };
    if paging {
        properties.entry("full".to_string()).or_insert_with(|| {
            json!({
                "type": "boolean",
                "description": "REL3C: include the full tree inline instead of the compact \
                                screen (default false). The full tree is always written to \
                                `tree_path`; a full tree over the reply cap is replaced by the \
                                compact view and the path."
            })
        });
        properties.entry("cursor".to_string()).or_insert_with(|| {
            json!({
                "type": "integer", "minimum": 0,
                "description": "REL3C: compact-screen page cursor from a previous reply's \
                                `tree_next_cursor`."
            })
        });
    }
    if settle {
        properties
            .entry("settle_timeout_ms".to_string())
            .or_insert_with(settle_timeout_property);
    }
    schema
}

/// The schema a protocol tool publishes: its own, plus the arguments this
/// server layer adds on top of the protocol request (top-level `session_id`, the
/// reply-shaping/settle pair). One helper for both `tools/list` and the
/// dispatcher's argument check, so the two cannot drift.
/// An `raydo_action` action takes the arguments of the tool for its verb
/// (`raydo_tap`, `raydo_swipe`, `raydo_key`, `raydo_text`), not only the protocol's
/// own form. Publish them, so the unknown-argument check knows them.
fn with_action_verb_arguments(schema: &mut Value) {
    let Some(branches) = schema
        .pointer_mut("/definitions/Action/oneOf")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for branch in branches {
        let kind = branch
            .pointer("/properties/kind/enum/0")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let own = match kind.as_str() {
            "tap" | "long_press" => json!({
                "id": {"type": "string", "description": "Short form of `selector.id`."},
                "text": {"type": "string", "description": "Exact text of the target."},
                "content_desc": {"type": "string", "description": "Exact content description."},
                "index": {"type": "integer", "minimum": 0, "description": "Which match (0-based)."},
                "bounds": {"type": "string", "description": "`[left,top][right,bottom]`."},
            }),
            "swipe" => json!({
                "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                "distance": {"type": "number", "description": "Pixels, with `direction`."},
                "hold_ms": {"type": "integer", "minimum": 0},
                "fling": {"type": "boolean"},
                "until": {"type": "object", "description": "Selector to scroll to."},
                "max_attempts": {"type": "integer", "minimum": 1},
            }),
            "key" => json!({
                "code": {"type": ["integer", "string"], "description": "Key code or name."},
            }),
            "type" | "back" => json!({}),
            _ => continue,
        };
        let shared = json!({
            "settle": {"type": "string"},
            "diff": {"type": ["boolean", "string"]},
            "expect_change": {"type": "boolean"},
        });
        if let Some(properties) = branch.get_mut("properties").and_then(Value::as_object_mut) {
            for more in [own, shared] {
                for (name, property) in more.as_object().into_iter().flatten() {
                    properties.entry(name.clone()).or_insert_with(|| property.clone());
                }
            }
        }
        if matches!(kind.as_str(), "swipe" | "key") {
            branch["required"] = json!(["kind"]);
        }
    }
}

fn protocol_tool_schema(tool_name: &str, mut schema: Value) -> Value {
    if SESSION_ADDRESSED_PROTOCOL_TOOLS.contains(&tool_name) {
        schema = with_session_id(schema);
    }
    let paging = PAGED_REPLY_PROTOCOL_TOOLS.contains(&tool_name);
    let settle = SETTLE_PROTOCOL_TOOLS.contains(&tool_name);
    if paging || settle {
        schema = with_reply_arguments(schema, paging, settle);
    }
    if tool_name == "raydo_action" {
        with_action_verb_arguments(&mut schema);
    }
    if tool_name == "raydo_observe" {
        if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
            properties
                .entry("verbose".to_string())
                .or_insert_with(verbose_property);
        }
    }
    schema
}

/// The tools `tools/list` advertises: every tool this build can actually run.
///
/// An unavailable protocol command (`raydo_capture`, `raydo_assert`,
/// `raydo_events`, `raydo_profile`, `raydo_capability_report`, ...) is **hidden**
/// rather than listed and answered with `unsupported`: a fresh agent that sees
/// 23 tools tries the stubs, pays a round trip for each and learns nothing. The
/// names stay reserved — [`tool_infos`] (and `docs/MCP.md`) still carry them, the
/// protocol's `mcp_tools()` descriptors are unchanged, and a call to a hidden
/// name returns the same structured `unsupported` envelope it always did.
#[must_use]
pub fn available_tool_infos(caps: &Capabilities) -> Vec<ToolInfo> {
    tool_infos(caps)
        .into_iter()
        .filter(|tool| tool.available)
        .collect()
}

/// The server-local in-process session tools.
///
/// They are marked available unconditionally: the default `raydo-mcp` binary
/// installs the [`crate::session_backend::SessionBackend`] which serves them.
/// A server wired to the bare [`crate::backend::CliBackend`] answers with a
/// structured `unsupported` envelope rather than a false pass.
pub fn session_tools() -> Vec<ToolInfo> {
    let mut out = Vec::with_capacity(SESSION_TOOL_NAMES.len());
    for name in SESSION_TOOL_NAMES {
        let (description, schema) = session_tool_spec(name);
        // `raydo_doctor` is a host preflight, not a runtime session op — and, like
        // `raydo_help`/`raydo_capabilities`, it says nothing about app behaviour, so
        // its fidelity is `n/a` rather than a misleading `static-analysis`.
        let fidelity = if *name == "raydo_doctor" {
            Fidelity::NotApplicable
        } else {
            Fidelity::NativeRuntime
        };
        out.push(ToolInfo {
            tool_name: (*name).to_string(),
            command: None,
            description: description.to_string(),
            input_schema: schema,
            available: true,
            fidelity,
            reason: None,
        });
    }
    out
}

/// The published argument schema of one tool, for the dispatcher's
/// unknown-argument check.
///
/// It is the same schema `tools/list` publishes (protocol command, session tool,
/// `raydo_capabilities`, `raydo_help`), so the rule a client validates against and
/// the rule the server enforces cannot drift.
#[must_use]
pub fn tool_schema(tool_name: &str) -> Option<Value> {
    if tool_name == CAPABILITIES_TOOL {
        return Some(capabilities_tool().input_schema);
    }
    if tool_name == HELP_TOOL {
        return Some(help_tool().input_schema);
    }
    if SESSION_TOOL_NAMES.contains(&tool_name) {
        return Some(session_tool_spec(tool_name).1);
    }
    // ARGS: the protocol descriptors already close their object
    // (`McpToolDescriptor::new`), so the schema a client validates and the
    // schema this check enforces are the same document — including the
    // top-level `session_id` the session backend accepts (see
    // [`SESSION_ADDRESSED_PROTOCOL_TOOLS`]).
    raydo_protocol::mcp_tools()
        .tools
        .into_iter()
        .find(|tool| tool.name == tool_name)
        .map(|tool| protocol_tool_schema(&tool_name, tool.input_schema))
}

/// The tool names `tools/list` may advertise: protocol commands plus
/// `raydo_capabilities`, `raydo_help` and the session tools.
#[must_use]
pub fn known_tool_names() -> Vec<String> {
    let mut names: Vec<String> = raydo_protocol::mcp_tools()
        .tools
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    names.push(CAPABILITIES_TOOL.to_string());
    names.push(HELP_TOOL.to_string());
    names.extend(SESSION_TOOL_NAMES.iter().map(|name| (*name).to_string()));
    names
}

fn session_tool_spec(name: &str) -> (&'static str, Value) {
    let base = json!({
        "type": "object",
        "description": "Identity fields; only `session_id` is meaningful here.",
        "properties": {
            "request_id": {"type": "string"},
            "session_id": {"type": "string"}
        },
        "additionalProperties": false
    });
    // ARGS: a closed object. An unknown argument is a caller error, not a flag
    // to ignore: `raydo_observe_tree {"screenshot": true}` on a build without it
    // read as a success (feedback 2026-11-15). The server enforces the same rule
    // in `crate::args::check`, so a client that does not validate still cannot
    // get a silent no-op.
    //
    // The published schema names **every** argument the session backend reads.
    // The backend accepts `session_id` at the top level as well as in `base`
    // (older clients and `tools/release/mcp_smoke.py` send it there), and a
    // closed schema that rejected it would be lying about what works — the
    // exact failure this module was created to stop, from the other side. The
    // test `tests/documentation_args.rs` walks every documented call in
    // `docs/*.md`, `tools/**/*mcp*.py` and `tests/` and fails when a documented
    // argument is not in the schema.
    let closed = |properties: Value| {
        let mut schema = json!({
            "type": "object",
            "properties": properties,
            "additionalProperties": false
        });
        schema["properties"]["base"] = base.clone();
        schema
    };
    let with_base = |properties: Value| {
        let mut schema = closed(properties);
        schema["properties"]["session_id"] = session_id_property();
        schema
    };
    // `raydo_doctor` is a host preflight, not a session operation: it has no
    // session to address, so it does not publish `session_id`.
    let host_only = closed;
    match name {
        // NET4: the network module's controls, on the session's own netns.
        // The argument schema is *not* written here: it is
        // `raydo_netd::net_ctl::net_ctl_schema()`, the same value the session API
        // parses with, so the CLI and MCP surfaces cannot drift (asserted by
        // `tests/net_ctl_parity.rs`).
        raydo_netd::net_ctl::NET_CTL_TOOL => (
            "Control the network of a session you hold: the relay state, this session's \
             own connectivity (`offline`/`online`), latency/loss shaping (`delay`) and \
             throughput caps (`speed` with `down_kbps`/`up_kbps` or a named preset, on \
             this session's veth only), and the explicit host-loopback opt-in \
             (`hostport`, e.g. Metro's ws://localhost:8081). It is the MCP face of the \
             CLI's `raydo_net` verb: same name, same arguments, closed schema. Needs the \
             session to have the network module on; a session without a relay netns \
             answers `networked:false` (status) and a dead relay is `NETWORK_UNAVAILABLE`, \
             never a silent offline. `status` also reports `blocked` (`names`, `count`) \
             from the module's opt-in name block list. Common errors: SESSION_NOT_FOUND, \
             NETWORK_UNAVAILABLE, INVALID_ARGUMENT (unknown argument, unknown action, unknown \
             preset, port out of range).",
            raydo_netd::net_ctl::net_ctl_schema(),
        ),
        "raydo_launch" => (
            "Call this FIRST for an app you want to drive: it boots the APK in an in-process \
             session that persists across MCP calls (the CLI relaunches per invocation). Returns \
             the honest launch stage ladder (apk_parsed -> process_booted -> bind_application -> \
             application_on_create -> client_transaction -> activity_on_create -> on_resume -> \
             first_frame), `session_id`, `artifacts_dir`, `reached_stage`, `classes_loaded`, and \
             the attached `modules` only (compact `id`/`profile`, plus `modules_off` and a \
             pointer to `raydo_services`; pass `verbose:true` for the full catalog). \
             `{theme: \"light\"|\"dark\"}` sets the launch-time Android UI theme before the first \
             frame (`-night` resources apply); change it live with `raydo_service_ctl {module: \
             \"ui\", op: \"set_theme\"}`. `ok:true` is \
             only returned when every rung ran; otherwise the first blocked rung carries the \
             structured blocker with a code and `details`. Re-launching the same session id on \
             a live guest is idempotent: it returns the existing tree with \
             `reused_live_session:true` and `relaunch:false` without restarting anything. Pass \
             `replace:true` to restart the task on a live guest (via the reset task path); app \
             data is preserved. A launch after the task has finished restarts it with app data \
             preserved and reports `restarted_finished_task:true`. Common errors: APK_*, WRONG_ABI, CONFINEMENT_UNAVAILABLE \
             (native), TIMEOUT, RESOURCE_LIMIT, UNSUPPORTED_JAVA_API/UNSUPPORTED_ANDROID_API (a \
             framework native the engine does not implement yet, naming `details.api`).",
            with_base(json!({
                "apk": {"type": "string", "description": "Path to the .apk (or a .apks/.xapk/.apkm archive or APK directory), under RAYDO_ALLOWED_ROOTS."},
                "splits": {
                    "type": "array", "items": {"type": "string"},
                    "description": "Optional split APK paths belonging to the same package as `apk` (config and feature splits), under RAYDO_ALLOWED_ROOTS. ART only; pass `replace: true` on a live session to update to a different split set for the same package while preserving app data."
                },
                "verbose": verbose_property(),
                "full": {
                    "type": "boolean",
                    "description": "Include the full tree inline instead of the compact screen (default false). \
                                    The full tree is always written to `tree_path`; a full tree that would \
                                    exceed the reply cap is replaced by the compact view and the path."
                },
                "cursor": {
                    "type": "integer", "minimum": 0,
                    "description": "Compact-screen page cursor from a previous reply's `tree_next_cursor`."
                },
                "timeout_ms": {"type": "integer", "minimum": 1, "description": "Wall-clock ceiling for the launch (defaults to the server call budget)."},
                "stable_for_ms": {
                    "type": "integer", "minimum": 0, "maximum": 600000,
                    "description": "Wait this many milliseconds after the first frame, then read the screen again: the tree, frame and settle of the reply describe the end of the wait. If the app process dies in the window the reply is the normal APP_CRASHED failure. 0 or omitted adds no wait. ART engine only."
                },
                "replace": {
                    "type": "boolean",
                    "description": "E3: on a live session with the same APK (or a different split set for the same package), restart the guest \
                                    process (task reset, app data preserved) instead of returning \
                                    the existing live tree. The reply reports `relaunch:true` and \
                                    `reused_live_session:false`."
                },
                "display": {
                    "type": "string",
                    "description": "Display override, `WIDTHxHEIGHT` or \
                                    `WIDTHxHEIGHT@DPI[/STATUS[/NAV]]` (for example `1125x2436` or \
                                    `1080x2400@400`). Applies to both the in-process engine and \
                                    ART sessions; launch-time on a live ART session (a differing \
                                    value is refused until raydo_destroy then relaunch)."
                },
                "settle": {
                    "type": "string", "enum": ["fast", "strict", "content"],
                    "description": "How the launch reply binds its tree. `strict` (default) keeps the \
                                    150 ms quiet window and is assertion evidence. `fast` binds the app's \
                                    first traversal from a fresh in-guest probe sample with no quiet \
                                    window; it may be mid-animation and is never assertion evidence. \
                                    `content` (SE2) is the content-stable rule for a screen that animates \
                                    forever: settled when the UI tree content signature is unchanged \
                                    for a >=300 ms window across >=2 traversals; it backs UI/text \
                                    observations only, never pixels. The reply's `settle` object names \
                                    the mode and how it was bound."
                },
                "pixels": {
                    "type": "boolean",
                    "description": "Capture a PNG for the launch reply (default false). Without it the \
                                    reply carries the bound C1 frame identity (`buffer_generation`, \
                                    `frame_number`) and no md5; `settle:fast` and `settle:content`                                     refuse pixels (a content-settled frame is tree-content evidence                                     only; its pixels may still be animating)."
                },
                "settle_timeout_ms": {
                    "type": "integer", "minimum": 1, "maximum": 600000,
                    "description": "P12: bound the strict/fast settle wait. On timeout the reply still \
                                    carries the latest tree and frame identity with `settled:false` and \
                                    `bound:timeout`; a timeout is never assertion evidence."
                },
                "extra_apks": {
                    "type": "array", "items": {"type": "string"},
                    "description": "MPROC1: APK paths to install into this session beside `apk` \
                                    (each at its own uid, with its own guest paths), so the app \
                                    can query them through PackageManager/getPackageInfo/\
                                    createPackageContext exactly as it would see a second \
                                    installed app. Resolved under RAYDO_ALLOWED_ROOTS like `apk`. \
                                    ART only, and launch-time: a live session cannot change its \
                                    installed packages (raydo_destroy, then relaunch). The launch \
                                    reply echoes the list and `result.extra_packages` names each \
                                    package, uid and guest sourceDir/nativeLibraryDir."
                },
                "app_files": {
                    "type": "array",
                    "description": "Files seeded into the app's private data directory before \
                                    the guest starts (SharedPreferences XML, databases, files). \
                                    `path` is relative to that directory and must start with \
                                    `files/`, `shared_prefs/`, `databases/`, `cache/` or \
                                    `no_backup/`; `host_path` is an absolute path under \
                                    RAYDO_ALLOWED_ROOTS. Seeding happens before the guest boots, \
                                    so the app's own reads observe the bytes. On a live session \
                                    pass `replace: true` (seeds first, then restarts the task) or \
                                    use `raydo_files {op: \"push\", restart_task: true}`.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["path", "host_path"],
                        "properties": {
                            "path": {"type": "string", "description": "Data-relative path (`shared_prefs/app_prefs.xml`, `files/data.bin`, ...)."},
                            "host_path": {"type": "string", "description": "Absolute host file path under RAYDO_ALLOWED_ROOTS."}
                        }
                    }
                },
                "intent_action": {
                    "type": "string",
                    "description": "LAUNCHEXTRAS: the Intent action the launched Activity receives \
                                    (`getIntent().getAction()`). The host builds the launch \
                                    `LaunchActivityItem` Intent, so the app observes exactly this. \
                                    Absent keeps the launcher's `android.intent.action.MAIN` (plus \
                                    CATEGORY_LAUNCHER). ART only, launch-time: a live session cannot \
                                    replace the Intent its first launch already delivered."
                },
                "data": {
                    "type": "string",
                    "description": "LAUNCHEXTRAS: the Intent data URI \
                                    (`getIntent().getDataString()`), written as the image's own \
                                    `Uri.parse` StringUri. ART only, launch-time."
                },
                "extras": {
                    "type": "object",
                    "additionalProperties": {
                        "oneOf": [
                            {"type": "string", "description": "a string extra"},
                            {"type": "integer", "description": "an int extra (a long when it does not fit an int)"},
                            {"type": "number", "description": "a double extra (a plain JSON float)"},
                            {"type": "boolean", "description": "a boolean extra"},
                            {"type": "array", "items": {"type": "string"}, "description": "a String[] extra"},
                            {"type": "object", "required": ["type", "value"],
                             "properties": {
                                 "type": {"type": "string", "enum": ["string", "int", "long", "float", "double", "boolean", "string_array", "parcelable"]},
                                 "value": {}
                             },
                             "additionalProperties": false,
                             "description": "explicit type: pins long vs int and float vs double; a \
                                             `parcelable` extra is refused with UNSUPPORTED_ANDROID_API \
                                             naming the key and class"}
                        ]
                    },
                    "description": "LAUNCHEXTRAS: typed Intent extras (`getIntent().getExtras()`). \
                                    Plain JSON scalars/arrays infer (string, int, long when it does \
                                    not fit an int, boolean, double for a float, string array); the \
                                    `{type, value}` form pins the type. A `parcelable` extra is a \
                                    structured UNSUPPORTED_ANDROID_API (key + class named) before any \
                                    guest starts, never a silent drop. ART only, launch-time."
                },
                "idle_kill_seconds": {
                    "type": "integer", "minimum": 0, "maximum": 86400,
                    "description": "MPROC7: how long a lazily spawned secondary ART process may sit \
                                    idle (no started activity, no started/bound service, no visible \
                                    window) before the launcher kills it; the next intent respawns it. \
                                    `0` disables the idle kill (launcher default 30). Launch-time: a \
                                    live session cannot change it (raydo_destroy, then relaunch). ART \
                                    only; the reply names the value the launcher used."
                },
                "animations": {
                    "type": "string", "enum": ["on", "off"],
                    "description": "P12: per-session framework animation scales. `on` (default) is real \
                                    Android behaviour. `off` sets the three animation scales to 0 \
                                    (standard CI practice) so functional checks are not slowed by the \
                                    framework's ~0.9 s press/elevation animator; never use it for \
                                    animation/transition testing. Launch-time only: every reply states \
                                    `animations`."
                },
                "theme": {
                    "type": "string", "enum": ["light", "dark"],
                    "description": "Launch-time Android UI theme (`light` default, `dark` night mode). \
                                    Sets `Configuration.uiMode` before the first frame so `-night` \
                                    resources and day/night themes resolve dark. Launch-time only: \
                                    change it live with `raydo_service_ctl {module: \"ui\", op: \
                                    \"set_theme\", args: {\"theme\": \"dark\"|\"light\"}}`. WebView CSS \
                                    `prefers-color-scheme` is not changed; an attached `webview` \
                                    module returns an explicit fidelity note."
                },
                "native": {
                    "type": "boolean",
                    "description": "Legacy flag for the frozen `engine: \"rust-vm\"` route. On the \
                                    default ART engine every APK loads its own \
                                    lib/<abi>/*.so, so `native: true` is ignored and adds a \
                                    `NATIVE_FLAG_UNNECESSARY_ON_ART` warning."
                },
                "flutter": {
                    "type": "boolean",
                    "description": "Legacy flag for the frozen `engine: \"rust-vm\"` route. Flutter \
                                    APKs run on the default ART engine with plain \
                                    `raydo_launch {\"apk\": ...}`; there `flutter: true` is \
                                    ignored and adds a `FLUTTER_FLAG_UNNECESSARY_ON_ART` \
                                    warning."
                },
                "rn": {
                    "type": "boolean",
                    "description": "Legacy diagnostic flag for the frozen RN-bridge child route \
                                    (used only with `RAYDO_MCP_ENGINE=legacy` / `engine: \"rust-vm\"`). \
                                    On the default ART engine, React Native APKs launch natively with \
                                    plain `raydo_launch {\"apk\": ...}` — passing `rn: true` still boots \
                                    on ART and adds an `RN_FLAG_UNNECESSARY_ON_ART` warning."
                },
                "label": {
                    "type": "string",
                    "description": "FB5: a name for this session, echoed in the launch reply and in \
                                    `raydo_status` (`sessions[].label`). Give each session you park a \
                                    label you can recognise — the server destroys its own idle \
                                    sessions, and the label is how you tell which one went."
                },
                "device_name": {
                    "type": "string",
                    "description": "Display name for this ART session in `raydo view` (for example \
                                    `Checkout Form`; ART engine only, ignored by legacy/native \
                                    launches). Defaults to `<app label or package> · <session_id>`. \
                                    Control characters, newlines, and `=` are stripped and the name \
                                    is capped at 64 characters."
                },
                "services": {
                    "type": "array",
                    "description": "ADR-0029 item 4: service modules to attach at launch, in order \
                                    (`core` is always attached first at `real`). The reply's \
                                    `modules` list reports what was actually attached and its \
                                    fidelity; a module at `stub`/`scripted` is never a real \
                                    implementation and a verdict that relies on it says so. \
                                    Attach a module you need instead of assuming it is there.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["id"],
                        "properties": {
                            "id": {"type": "string", "minLength": 1, "description": "Module id, e.g. `feedback.vibrator` (see raydo_capabilities.modules.modules)."},
                            "profile": {"type": "string", "enum": ["off", "stub", "scripted", "real", "microg"], "description": "Requested profile; omit for the module's strongest implemented profile. `off` detaches and the reply says so."},
                            "config": {"type": "object", "description": "Module configuration object (scripted state, launch config)."}
                        }
                    }
                },
                "idle_ttl_s": {
                    "type": "integer", "minimum": 0,
                    "description": "FB5: seconds of idleness before this server destroys the session \
                                    (default 600 = 10 min, or RAYDO_SESSION_IDLE_TTL_S; `0` disables). \
                                    Any later MCP call on the session renews the clock. An expired \
                                    session's guest is gone and the next call returns \
                                    SESSION_NOT_FOUND with `details.reason=idle_ttl_expired` and the \
                                    TTL, so a parked session fails loudly instead of eating memory."
                }
            })),
        ),
        "raydo_observe_tree" => (
            "Walk the live framework View hierarchy of the held session (WindowManagerGlobal -> \
             ViewRootImpl -> ViewGroup) and return a COMPACT screen by default: the visible \
             text/content_desc and interactive (clickable, long-clickable, scrollable) nodes in \
             reading order with bounds, clickable flag and ids, paged with `cursor` (never \
             head/tail-cut). An interactive node with no text of its own carries the label of its \
             first labelled descendant, and that label is not repeated as a second node. `max_nodes` caps the compact visible nodes after \
             filtering (so `max_nodes:1` returns the first visible node); the reply's \
             `tree.complete` / `tree.truncated_by` distinguish a complete tree from one truncated \
             by `max_nodes` or by the guest probe. A truncated or empty truncated tree is never \
             proof that a node is absent. Nodes fully covered by a later-drawn opaque sibling \
             subtree are omitted and counted in `tree.occluded_hidden` (the raw occluded node count, \
             including when `include_occluded:true`); `include_occluded:true` returns them flagged \
             `occluded:true`. The full untruncated tree is always written to \
             `tree_path` (even when `max_nodes` caps the inline reply); `full:true` returns it \
             inline when it fits the reply cap. Out-of-range `cursor` values report \
             `cursor_out_of_range: true` with `returned: 0` and keep `tree_path`. Call it after \
             `raydo_launch`, before any selector-based tap. Before the app adds a window it returns \
             `UNSUPPORTED_BACKEND` with `details.reason=not_ready` and `details.stage_reached`, \
             never an empty tree. Common errors: UNSUPPORTED_BACKEND (not_ready), TIMEOUT.",
            with_base(json!({
                "max_nodes": {"type": "integer", "minimum": 1, "description": "Cap the visible compact nodes returned (after filtering, before paging); default 2000. `tree_path` on disk still contains the full untruncated tree; omissions set `tree.complete:false` and `tree.truncated_by:\"max_nodes\"`."},
                "verbose": verbose_property(),
                "full": {
                    "type": "boolean",
                    "description": "Include the full tree inline instead of the compact screen (default false). \
                                    The full tree is always written to `tree_path`; a full tree that would \
                                    exceed the reply cap is replaced by the compact view and the path."
                },
                "cursor": {
                    "type": "integer", "minimum": 0,
                    "description": "Compact-screen page cursor from a previous reply's `tree_next_cursor`."
                },
                "include_occluded": {
                    "type": "boolean",
                    "description": "Include nodes fully covered by a later-drawn opaque sibling subtree in the compact tree, flagged `occluded:true` (default false: they are omitted and counted in `tree.occluded_hidden`, which always reports the raw occluded node count)."
                },
                "query": {
                    "type": "string",
                    "description": "Case-insensitive substring filter matching compact nodes by `text`, `content_desc`, `resource_id`, or `id`. Preserves pagination and truncation flags and adds `role` to each returned control."
                },
                "clickable_only": {
                    "type": "boolean",
                    "description": "Return only clickable controls (default false). Useful to avoid non-clickable titles when looking for buttons or tabs."
                },
                "include_bounds": {
                    "type": "boolean",
                    "description": "Include `bounds` on each returned compact node (default true). Set `false` to omit coordinates and save tokens."
                },
                "settle": {
                    "type": "string", "enum": ["fast", "strict", "content"],
                    "description": "`strict` (default) is the event-settled rule and assertion evidence. \
                                    `fast` binds the newest probe sample immediately (may be \
                                    mid-animation; not assertion evidence). `content` (SE2) proves \
                                    the tree content stable for a >=300 ms window and is the \
                                    documented answer for a screen that animates forever in pixels."
                },
                "settle_timeout_ms": {
                    "type": "integer", "minimum": 1, "maximum": 600000,
                    "description": "P12: bound the strict settle wait. On timeout the tree is still \
                                    returned with `settled:false` and `bound:timeout`."
                },
                "screenshot": {
                    "type": ["boolean", "string"],
                    "description": "FB2: `true` writes this frame's lossless PNG under the session's \
                                    artifacts (`<verb>-<frame_seq>.png`, appending `-1`/`-2`... if that \
                                    file already exists) and returns `screenshot.path` (absolute), \
                                    `width`, `height`, `display_size`, `display_origin` and `frame_seq`, \
                                    plus a bounded inline preview in this reply. A path string writes \
                                    to that path instead (inside the session's artifacts, an allowed \
                                    workspace root, or the temp directory) and returns no inline image \
                                    preview (\"true\"/\"false\" strings are treated as booleans, never \
                                    literal filenames; one level of surrounding literal quotes is \
                                    stripped). \
                                    A placeholder/no-pixel frame answers NO_FRESH_FRAME, never an empty \
                                    success. `display_origin` is the offset between PNG pixels and tree \
                                    bounds: png_y = display_y - display_origin.y."
                }
            })),
        ),
        "raydo_tap" => (
            "Tap in the held session. Identify the target by `id` (a node whose `resource_id` \
             equals it, or its bare local name after `/`, exactly what `raydo_observe_tree` \
             exposes), by `content_desc` (a node's accessibility label — what a React Native \
             pressable carries its whole name in, e.g. \"Search the dictionary\"), by \
             `text` (the platform's *accessible name*: the node's text, else its content \
             description among nodes the user can see), by a React Native `testID` (resolves \
             to the nearest clickable ancestor), or by a point `x`,`y` (both required). \
             Precedence is `id`, then `content_desc`, then `text`, then `testID`, then `x`/`y`. \
             A selector that matches more than one user-visible node is refused as \
             `AMBIGUOUS_SELECTOR` with every candidate (`id`, `text`, `content_desc`, `bounds`) \
             — narrow it or pass `index`; nothing is tapped silently. Requires \
             `raydo_observe_tree` first for selector taps. Returns action/accepted/input_ack_seq \
             plus `changes`, the settled tree diff of the tap as a bounded summary (`counts`, \
             `screen_replaced`, at most 20 entries per list) so the next step usually needs no \
             `raydo_observe_tree`; `diff:\"full\"` (or `true`) returns the complete diff, \
             `diff:false` turns it off. \
             Common errors: AMBIGUOUS_SELECTOR (several matches), ELEMENT_NOT_FOUND with \
             `details.kind=NoSuchNode`/`NoUiTree` (observe first), ELEMENT_OFFSCREEN (only an \
             invisible node matches), TIMEOUT. A React Native session has no View tree and no \
             pixel frame, so point taps are unsupported there.",
            with_base(json!({
                "diff": {
                    "type": ["boolean", "string"],
                    "description": "v0.8.0: `changes` is a bounded summary by default: `counts`, \
                                    `screen_replaced` (true when most of the screen changed) and \
                                    at most 20 entries per list. `false` turns it off; `true` or \
                                    \"full\" returns the pre-v0.8.0 complete diff (40 entries per \
                                    list, `truncated` with the true counts); \"summary\" is the \
                                    default explicitly. Computed from trees the session already \
                                    holds. `changes.baseline:\"none\"` means the session held no \
                                    pre-action tree (no diff is invented)."
                },
                "verbose": verbose_property(),
                "x": {"type": "integer", "description": "X coordinate for a point tap (requires `y`)."},
                "y": {"type": "integer", "description": "Y coordinate for a point tap (requires `x`)."},
                "text": {"type": "string", "description": "Node label to tap: the platform's accessible name (text, else content description) among visible nodes."},
                "content_desc": {"type": "string", "description": "Node `content_desc` to tap (exact). Prefer it for React Native `accessibilityLabel`s; takes precedence over `text`."},
                "id": {"type": "string", "description": "Node `resource_id` (or bare local name) to tap; takes precedence over content_desc/text and x/y."},
                "index": {"type": "integer", "minimum": 0, "description": "Pick the Nth match of the other fields, document order. Use it only when the same label is legitimately repeated."},
                "clickable_only": {"type": "boolean", "description": "Restrict selector matching to enabled clickable controls (default false). Use this when a title and button share the same label; multiple enabled buttons still return AMBIGUOUS_SELECTOR without tapping."},
                "bounds": {"type": "string", "description": "Exact screen bounds in the uiautomator form `[left,top][right,bottom]` (pixels). Use it to name one of several nodes that share a label."},
                "testID": {"type": "string", "description": "React Native testID to tap (resolves to the nearest clickable ancestor); used when `id` and `text` are absent."},
                "settle": {
                    "type": "string", "enum": ["fast", "strict", "content"],
                    "description": "`fast` for navigation (may be mid-animation); `strict` (default) is \
                                    the event-settled rule; `content` (SE2) is the content-stable rule \
                                    for a screen that animates forever in pixels (tree content proven \
                                    stable >=300 ms; never pixel evidence)."
                },
                "settle_timeout_ms": {
                    "type": "integer", "minimum": 1, "maximum": 600000,
                    "description": "P12: bound the settle wait. On timeout the reply still carries the \
                                    latest tree and frame identity with `settled:false`, `bound:timeout`."
                },
                "expect_change": {
                    "type": "boolean",
                    "description": "SE1: opt-in verification of the action's effect. After the \
                                    strict settle, fail the action (ASSERTION_FAILED, \
                                    `details.reason=\"expect_change\"`, `pixels_changed:false`, \
                                    before/after frame refs) when the settled frame's pixels are \
                                    identical to the pre-action frame. Use it on a tap/type/key \
                                    whose point is to change the screen; `settle:fast` with \
                                    `expect_change:true` is rejected (a fast frame is never \
                                    assertion evidence), and a reply with no measured \
                                    `pixels_changed` is UNSUPPORTED_ASSERTION, never a pass."
                },
            })),
        ),
        "raydo_key" => (
            "Press a key in the held session. `code` is an Android key code (4=BACK, 66=ENTER, \
             3=HOME) or a name (`back`, `home`, `enter`, `menu`, `tab`, `escape`, `delete`, \
             `volume_up`, `volume_down`, `power`, `dpad_up`, `dpad_down`, `dpad_left`, \
             `dpad_right`). HOME needs the guest launcher attached at launch (`services: \
             [{\"id\":\"system.launcher\",\"profile\":\"real\"}]`); without it HOME returns \
             UNSUPPORTED_ANDROID_API / HOME_UNAVAILABLE. APP_SWITCH (187, recents) returns \
             UNSUPPORTED_ANDROID_API (`recents not implemented`). Returns `changes` (the settled \
             tree diff of the key) as a bounded summary by default; `diff:\"full\"` returns the \
             complete diff. Common errors: ELEMENT_NOT_FOUND with \
             `details.kind=NoFocusedWindow` (launch/observe first).",
            with_base(json!({
                "diff": {
                    "type": ["boolean", "string"],
                    "description": "v0.8.0: `changes` is a bounded summary by default: `counts`, \
                                    `screen_replaced` (true when most of the screen changed) and \
                                    at most 20 entries per list. `false` turns it off; `true` or \
                                    \"full\" returns the pre-v0.8.0 complete diff (40 entries per \
                                    list, `truncated` with the true counts); \"summary\" is the \
                                    default explicitly. Computed from trees the session already \
                                    holds. `changes.baseline:\"none\"` means the session held no \
                                    pre-action tree (no diff is invented)."
                },
                "verbose": verbose_property(),
                "code": {"type": ["integer", "string"], "description": "Numeric key code or name."},
                "settle": {
                    "type": "string", "enum": ["fast", "strict", "content"],
                    "description": "`fast` for navigation (may be mid-animation); `strict` (default) is \
                                    the event-settled rule; `content` (SE2) is the content-stable rule \
                                    for a screen that animates forever in pixels (tree content proven \
                                    stable >=300 ms; never pixel evidence)."
                },
                "settle_timeout_ms": settle_timeout_property(),
                "expect_change": {
                    "type": "boolean",
                    "description": "SE1: opt-in verification of the action's effect. After the \
                                    strict settle, fail the action (ASSERTION_FAILED, \
                                    `details.reason=\"expect_change\"`, `pixels_changed:false`, \
                                    before/after frame refs) when the settled frame's pixels are \
                                    identical to the pre-action frame. Use it on a tap/type/key \
                                    whose point is to change the screen; `settle:fast` with \
                                    `expect_change:true` is rejected (a fast frame is never \
                                    assertion evidence), and a reply with no measured \
                                    `pixels_changed` is UNSUPPORTED_ASSERTION, never a pass."
                },
            })),
        ),
        "raydo_text" => (
            "Type `text` into the session's focused editor — the same path a scenario `type` \
             step takes: the guest's own `type_text` command drives the focused text field \
             (real `InputConnection.commitText`/virtual-keyboard path), so `TextWatcher`s, the \
             selection and the cursor update as on a device. There is no need for the node's \
             class to be `EditText`: React Native `TextInput`s are obfuscated subclasses, so a \
             field you focused by `content_desc` accepts text. Focus the field first (observe, \
             then `raydo_tap`), then type. The reply's `result.target.node` is the field the input went to, \
             as the tree shows it (the focused node). The typed text is echoed only for a focused non-password field; \
             otherwise it is masked (`target.text_masked = true`, `chars` only, `reason`): a \
             password field, `mask: true`, or an unknown target (the tree names no focused field \
             -- nothing is guessed). When the tree names no focused field and every key ack is \
             unhandled, the call fails INPUT_NOT_HANDLED with `details.acks`, `details.focused_node: \
             null` and a hint to tap the field first instead of passing with nothing typed. Common \
             errors: INPUT_NOT_HANDLED (no focused field), UNSUPPORTED_BACKEND when a character \
             cannot be represented on the key-event fallback, TIMEOUT when the screen never settles. \
             Composing text and IME actions are not modelled. `clear: true` selects the focused \
             field's whole text and deletes it through the InputConnection before typing \
             (`text` is optional then, so clear-only is allowed). `from_file` reads the text from \
             a file under `RAYDO_ALLOWED_ROOTS`; its contents are never echoed in the reply, the \
             logs or the artifacts, and the reply reports only `chars` and `masked: true`. \
             Returns `changes` (the settled tree diff of the typing) by default; `diff:false` \
             turns it off.",
            with_base(json!({
                "diff": {
                    "type": ["boolean", "string"],
                    "description": "v0.8.0: `changes` is a bounded summary by default: `counts`, \
                                    `screen_replaced` (true when most of the screen changed) and \
                                    at most 20 entries per list. `false` turns it off; `true` or \
                                    \"full\" returns the pre-v0.8.0 complete diff (40 entries per \
                                    list, `truncated` with the true counts); \"summary\" is the \
                                    default explicitly. Computed from trees the session already \
                                    holds. `changes.baseline:\"none\"` means the session held no \
                                    pre-action tree (no diff is invented)."
                },
                "verbose": verbose_property(),
                "text": {"type": "string", "description": "Text to type into the focused field."},
                "settle": {
                    "type": "string", "enum": ["fast", "strict", "content"],
                    "description": "`fast` for navigation (may be mid-animation); `strict` (default) is \
                                    the event-settled rule; `content` (SE2) is the content-stable rule \
                                    for a screen that animates forever in pixels (tree content proven \
                                    stable >=300 ms; never pixel evidence)."
                },
                "settle_timeout_ms": settle_timeout_property(),
                "mask": {"type": "boolean", "description": "Withhold the typed text from the reply (`target.text_masked`, `target.chars`). Use it for a secret whose field the tree does not report as focused. Without it, a focused non-password field is echoed and any other target is masked."},
                "clear": {"type": "boolean", "description": "Select the focused field's whole text and delete it through the InputConnection before typing. `text` may be omitted (clear only) or given (replace). Needs an editable focused field; otherwise the call fails instead of claiming a clear."},
                "from_file": {"type": "string", "description": "Read the text from this file under RAYDO_ALLOWED_ROOTS instead of `text`; one trailing newline (`\\n` or `\\r\\n`) is stripped. The secret never appears in the reply, logs or artifacts: only `chars` and `masked: true` are reported. Mutually exclusive with `text` and `clear`."},
                "expect_change": {
                    "type": "boolean",
                    "description": "SE1: opt-in verification of the action's effect. After the \
                                    strict settle, fail the action (ASSERTION_FAILED, \
                                    `details.reason=\"expect_change\"`, `pixels_changed:false`, \
                                    before/after frame refs) when the settled frame's pixels are \
                                    identical to the pre-action frame. Use it on a tap/type/key \
                                    whose point is to change the screen; `settle:fast` with \
                                    `expect_change:true` is rejected (a fast frame is never \
                                    assertion evidence), and a reply with no measured \
                                    `pixels_changed` is UNSUPPORTED_ASSERTION, never a pass."
                },
            })),
        ),
        "raydo_swipe" => (
            "Swipe/scroll in the held session: `from`+`to` points (objects with integer `x` and \
             `y`), or `direction` (`up`/`down`/`left`/`right`) plus an optional `distance` in \
             pixels (default 60% of the display along that axis). The ART engine publishes a real \
             interpolated MotionEvent stream (DOWN, MOVEs at the display refresh cadence with real \
             timestamps, UP) through the same input channel a tap uses, so a ListView/RecyclerView/ \
             RN FlatList flings with its own physics; `duration_ms` defaults to 400 (120 when \
             `fling: true`). `handled` is the window's own `finishInputEvent` bit per event \
             (REL3E), and `changes` is the settled tree diff as a bounded summary (FB3); \
             `diff:\"full\"` returns the complete diff.\n\n`until` (a selector object, \
             e.g. `{\"text\": \"Row 80\"}`) turns the call into a bounded `scroll_until` search: it \
             swipes, takes a fresh **settled** traversal and repeats up to `max_attempts` (default \
             6, 10 with `fling`). `until.found` is only ever reported from such a traversal; a miss \
             is ELEMENT_NOT_FOUND with `details.attempts` and `details.last_tree_texts`.\n\nCommon \
             errors: ELEMENT_NOT_FOUND `details.kind=NoWindowAtPoint` (no frame yet), \
             INVALID_ARGUMENT (missing point/direction, or `until` with a non-strict settle).",
            with_base(json!({
                "from": {
                    "type": "object",
                    "description": "Gesture start point `{x,y}` in display pixels.",
                    "properties": {"x": {"type": "integer"}, "y": {"type": "integer"}},
                    "required": ["x", "y"],
                    "additionalProperties": false
                },
                "to": {
                    "type": "object",
                    "description": "Gesture end point `{x,y}` in display pixels.",
                    "properties": {"x": {"type": "integer"}, "y": {"type": "integer"}},
                    "required": ["x", "y"],
                    "additionalProperties": false
                },
                "direction": {
                    "type": "string",
                    "enum": ["up", "down", "left", "right"],
                    "description": "Direction-based gesture used when `from`/`to` are absent: `up` \
                                    moves the finger up, i.e. the content scrolls up and later rows \
                                    come into view."
                },
                "distance": {
                    "type": "integer",
                    "description": "Direction-based gesture length in pixels (default 60% of the \
                                    display along the direction's axis)."
                },
                "verbose": verbose_property(),
                "hold_ms": {
                    "type": "integer",
                    "description": "Hold the finger down at `from` for this many milliseconds \
                                    before moving (default 0). A long hold lets the app's \
                                    long-press handler start a drag."
                },
                "fling": {
                    "type": "boolean",
                    "description": "A fast gesture (short duration, high velocity) instead of a slow \
                                    drag. The list's own fling physics decide how far it coasts."
                },
                "until": {
                    "type": "object",
                    "description": "Selector to scroll into view (`id`/`content_desc`/`text`); the \
                                    call repeats the swipe up to `max_attempts` and reports \
                                    `until.found` only from a settled observation.",
                    "properties": {
                        "id": {"type": "string"},
                        "content_desc": {"type": "string"},
                        "text": {"type": "string"},
                        "index": {"type": "integer", "minimum": 0},
                        "bounds": {"type": "string"}
                    },
                    "additionalProperties": false
                },
                "max_attempts": {
                    "type": "integer",
                    "description": "Bound for an `until` search (1..50; default 6, or 10 with \
                                    `fling`)."
                },
                "diff": {
                    "type": ["boolean", "string"],
                    "description": "v0.8.0: `changes` is a bounded summary by default: `counts`, \
                                    `screen_replaced` (true when most of the screen changed) and \
                                    at most 20 entries per list. `false` turns it off; `true` or \
                                    \"full\" returns the pre-v0.8.0 complete diff (40 entries per \
                                    list, `truncated` with the true counts); \"summary\" is the \
                                    default explicitly. Computed from trees the session already \
                                    holds. `changes.baseline:\"none\"` means the session held no \
                                    pre-action tree (no diff is invented)."
                },
                "duration_ms": {"type": "integer", "minimum": 1},
                "settle": {
                    "type": "string", "enum": ["fast", "strict", "content"],
                    "description": "`fast` for navigation (may be mid-animation); `strict` (default) is \
                                    the event-settled rule; `content` (SE2) is the content-stable rule \
                                    for a screen that animates forever in pixels (tree content proven \
                                    stable >=300 ms; never pixel evidence)."
                },
                "settle_timeout_ms": settle_timeout_property(),
                "expect_change": {
                    "type": "boolean",
                    "description": "SE1: opt-in verification of the action's effect. After the \
                                    strict settle, fail the action (ASSERTION_FAILED, \
                                    `details.reason=\"expect_change\"`, `pixels_changed:false`, \
                                    before/after frame refs) when the settled frame's pixels are \
                                    identical to the pre-action frame. `settle:fast` with \
                                    `expect_change:true` is rejected, and a reply with no measured \
                                    `pixels_changed` is UNSUPPORTED_ASSERTION, never a pass."
                }
            })),
        ),
        "raydo_logs" => (
            "Read the guest log buffer of the held session. By DEFAULT it returns the agent-relevant \
             view: records at priority `W` and above plus anything that names the app's own package, \
             so framework/SoLoader noise does not bury the app's words. Optional `tag` (substring, \
             case-insensitive), `min_priority` (`V`/`D`/`I`/`W`/`E`/`F` or `2`..=`7`, default `W`) and \
             `all: true` (no defaults at all: the whole buffer) filter the records. The unfiltered \
             buffer stays on disk (`logs/logcat.txt` in a verify run), and `min_priority: \"V\"` \
             returns it. Consecutive identical records are collapsed: each carries `repeat_count` and \
             its `line` gains a `(repeated N times)` suffix. Returns `total`, `count`, `collapsed`, \
             `filter` (the defaults that were applied) plus `launched` and `stage_reached`. An empty \
             buffer is a valid pass, but is only meaningful once the app reached `onCreate`; check \
             `stage_reached` before concluding the run was clean. It never fabricates lifecycle lines. \
             After the guest dies (including an app crash) it still succeeds with `live: false`, \
             serving the persisted `logs/logcat.txt` and the `session-exit.json` crash record in \
             `crash` (`exception`, `message`, `stack`).",
            with_base(json!({
                "tag": {"type": "string", "description": "Keep only records whose tag contains this substring."},
                "min_priority": {"type": ["string", "integer"], "description": "Minimum logcat priority (`V`/`D`/`I`/`W`/`E`/`F` or 2..7). Defaults to `W`."},
                "all": {"type": "boolean", "description": "Return the whole buffer with no default priority/package filter (the same view as `min_priority: \"V\"`)."}
            })),
        ),
        "raydo_files" => (
            "Seed and inspect the held app's private data directory (the Android \
             `/data/data/<package>` equivalent) or the Session's shared storage volume \
             (`/storage/emulated/0`) without an emulator or `adb run-as`. `op` is \
             `push` (copy `host_path` to data-relative `path`), `pull` (copy `path` to \
             `host_path`), `ls` (list one directory), `rm` (remove one file or empty directory) \
             or `read` (return a file's bytes and sha256, with UTF-8 text inline only when it is \
             at most 16 KiB). `path` is relative to the app's data directory and must start with \
             `files/`, `shared_prefs/`, `databases/`, `cache/` or `no_backup/`; `..`, absolute \
             paths and symlinks anywhere along the path are refused. `host_path` is confined to \
             RAYDO_ALLOWED_ROOTS. Replies report `bytes` and `sha256` (a pull's `sha256` is the \
             file that was written), never file contents for push/pull. A push to \
             `shared_prefs/` or `databases/` of a running app returns `live_cache_warning`: the \
             live SharedPreferencesImpl/SQLite cache will not see it; repeat with \
             `restart_task: true` (restart the task, keep app data) or call \
             `raydo_reset {scope: \"task\"}`. The shared-storage ops act as the shell \
             (`com.android.shell`) on the same Session volume: `shared_put` copies `host_path` \
             to `path` relative to the shared root (creating parent directories; existing files \
             need `overwrite: true`), `shared_ls` lists one shared directory (`path` empty or \
             `.` for the root), `shared_read` returns a shared file's bytes/sha256 and inline \
             text, and `shared_rm` removes a shared file or empty directory. `..`, absolute \
             paths and `host_path` for any op except push/pull/shared_put are refused. Common \
             errors: SESSION_NOT_FOUND, UNSAFE_PATH (path or host_path outside the roots), \
             ELEMENT_NOT_FOUND (missing path), INVALID_ARGUMENT (an existing file without \
             `overwrite: true`).",
            {
                let mut schema = with_base(json!({
                "op": {
                    "type": "string",
                    "enum": ["push", "pull", "ls", "rm", "read", "shared_put", "shared_ls", "shared_read", "shared_rm"],
                    "description": "`push`/`pull` copy between `host_path` and private `path`; `ls` lists one private data directory; `rm` removes one private file or empty directory; `read` returns private bytes+sha256 with small text inline. `shared_put` copies `host_path` into shared storage, `shared_ls` lists one shared directory, `shared_read` reads one shared file, and `shared_rm` removes one shared file or empty directory."
                },
                "path": {
                    "type": "string",
                    "description": "For private ops, path relative to the app's private data directory, rooted at `files/`, `shared_prefs/`, `databases/`, `cache/` or `no_backup/`. For shared ops, path relative to the shared storage root (`/storage/emulated/0`), such as `Download/report.txt` (empty or `.` lists the root). `..`, absolute paths and symlinks are refused."
                },
                "host_path": {
                    "type": "string",
                    "description": "Absolute host path under RAYDO_ALLOWED_ROOTS (required by push/pull/shared_put, refused by ls/rm/read/shared_ls/shared_read/shared_rm)."
                },
                "overwrite": {
                    "type": "boolean",
                    "description": "Replace an existing destination file (default false). Without it an existing file is INVALID_ARGUMENT."
                },
                "restart_task": {
                    "type": "boolean",
                    "description": "push only: after a successful push, restart the task through the reset `task` path (fresh guest process, app data preserved) so the app reads the new bytes on start. The reply reports `restarted:true`, `restart_scope:\"task\"`."
                }
            }));
                schema["required"] = json!(["op", "path"]);
                schema
            },
        ),
        "raydo_status" => (
            "Report whether the held session has launched, the last launch stage reached, and the \
             published frame count. Use it to tell 'app never started' from 'app started but no \
             window/frame yet' before reading logs or observing. After the app's last activity \
             finishes, reports `launched:false` with `reason:\"task_finished\"`. Also lists **this server's** \
             sessions under `sessions[]` (FB5): `session_id`, `label`, `package`, `activity`, \
             `age_s`, `idle_s`, the applicable `idle_ttl_s`, the guest's `guest_pid` and \
             `guest_rss_kb`, and `live`. Use it to find and clean up every session you left \
             behind — the server also reclaims its own after the idle TTL.",
            with_base(json!({})),
        ),
        "raydo_services" => (
            "ADR-0029 item 4: the service modules of a live session. `op: \"list\"` (default) \
             returns `attached`, honest per-module `modules` rows, any `capability_prompts` \
             recorded during the session, and `gms_probed` (counts of the Google Play services \
             probes Raydo answered \"absent\", present only when the app probed them); `warnings` (present only when a Session \
             check fell back, e.g. `PROTECTED_BROADCAST_LIST_UNAVAILABLE`) names the `code` and `reason`; `status` is the same set with allow/refuse detail; \
             `attach`/`detach` change the session and answer with the new set. Only `hot` modules \
             can change on a live session (including `system.settings` and `accessibility`): an \
             `at-launch` module (e.g. `core`) is refused with the launch call in the message, \
             never silently ignored. `ctl` drives a scripted module's control operation \
             (`location`: `set_location`, `play_track`, ...) and answers the module's own result; \
             `replay_intent` replays a previously missed `intent_id` from `capability_prompts` \
             after hot-attaching its module; `raydo_capabilities` with `session_id` shows the same set.",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["op"],
                "properties": {
                    "op": {
                        "type": "string",
                        "enum": ["list", "status", "attach", "detach", "ctl", "replay_intent"],
                        "description": "`list`/`status` are read-only. `attach`/`detach`/`ctl` need `id`; `replay_intent` needs `intent_id`; `attach`/`detach` are refused for an `at-launch` module."
                    },
                    "id": {"type": "string", "minLength": 1, "description": "Module id for attach/detach/ctl (`location`, `system.settings`, `accessibility`)."},
                    "profile": {"type": "string", "enum": ["off", "stub", "scripted", "real", "microg"], "description": "attach: requested profile; omit for the module's default."},
                    "config": {"type": "object", "description": "attach: module configuration object."},
                    "ctl_op": {"type": "string", "minLength": 1, "description": "ctl: the module control operation (`set_location`). The module's `controls` in `raydo_capabilities` lists them."},
                    "args": {"type": "object", "description": "ctl: operation arguments (`{lat, lng}` for `set_location`)."},
                    "intent_id": {"type": "integer", "minimum": 1, "description": "replay_intent: saved intent id from a `capability_prompts` option's `replay_intent` field."},
                    "base": base.clone()
                }
            }),
        ),
        "raydo_service_ctl" => (
            "ADR-0029 item 4: drive a scripted module's state or the `intents` router on a live \
             session (`raydo_service_ctl`). `module` is the id (`intents`, `net.telephony`, \
             `hw.biometric`, ...), `op` is the module's own control operation (`open_url`, \
             `pick_file`, `pick_tree`, `last`, `list`, `result`, `clear`, `calls`, `reset`, `sms`, \
             `call_state`, `scan`, `auth`, ...) and `args` is that op's object. The built-in \
             `module: ui` controls the live display: `op: set_theme` (`args: {\"theme\": \
             \"dark\"|\"light\"}`) for a live Android `uiMode` change; when the `webview` \
             module is attached the reply carries an explicit fidelity note that WebView CSS \
             `prefers-color-scheme` is not changed; `op: rotate` (`args: {\"rotation\": \
             0|90|180|270}`); `op: set_locale` (`args: {\"locale\": \"fr-FR\"}`) updates the \
             locale/layout direction and broadcasts `ACTION_LOCALE_CHANGED` (reply carries \
             `layout_direction`, `broadcast_action`, `receivers`); `op: set_density` (`args: \
             {\"density_dpi\": 72..1000}`) updates density and display metrics; `op: set_ime_mode` \
             (`args: {\"mode\": \"full\"|\"toolbar\"}`) selects the phone keyboard or the 48 dp \
             hardware-keyboard toolbar and replies `mode` and `ime_height`. For `intents`: \
             `open_url` (`{url, package?, mime_type?, flags?}`) resolves and delivers an \
             `ACTION_VIEW` deep link / App Link (when unmatched, `error.code` is \
             `INVALID_ARGUMENT` and clients should check `error.details.art_code` for \
             `START_NOT_FOUND`; `flags` may hold only `FLAG_ACTIVITY_NEW_TASK` `0x10000000`, \
             `FLAG_ACTIVITY_SINGLE_TOP` `0x20000000`, `FLAG_ACTIVITY_CLEAR_TOP` `0x4000000` and \
             `FLAG_ACTIVITY_CLEAR_TASK` `0x8000` (clears the app's task), else \
             `UNSUPPORTED_ANDROID_API`; a link always starts with `NEW_TASK`, so it joins the \
             app's task); \
             `pick_file` (`{path?, cancel?, display_name?, mime_type?, writable?, capture_seq?}`) \
             fulfills a captured file/photo picker via `content://com.raydo.picker/...` or cancels \
             it with `RESULT_CANCELED`; it answers only picker captures. \
             `pick_tree` (`{path?, cancel?, capture_seq?}`) fulfills a captured \
             `ACTION_OPEN_DOCUMENT_TREE` with a folder under `/storage/emulated/0` (an empty \
             path selects the storage root) and answers the delivered tree URI with \
             read/write/persistable flags; `cancel: true` answers `RESULT_CANCELED`. It answers \
             only tree captures. `pick_file`, `pick_tree` and \
             `result` answer the activity that made the captured request, in whichever app \
             process (when a reply cannot reach it or the capture already has an acknowledged \
             answer — even if that acknowledgement came after an earlier reply said \
             `delivered:false` — `error.code` is `INVALID_ARGUMENT` and clients should check \
             `error.details.art_code` for `PICKER_REQUESTER_GONE` or `PICKER_ALREADY_ANSWERED`); \
             `delivered:false` means unconfirmed. \
             The module answers with the op's own value plus compact \
             `modules_summary` (use `raydo_services` for the full 28-module catalog): a refused or \
             unknown op is a structured error, never a silent success. `intents` is a core service \
             and answers without attaching. A detached scripted module says so (`attach` it \
             first with `raydo_services`). The `core` module exposes the clipboard controls \
             `clipboard_set` (`{text, html?|uri, label?}`; `html` needs `text`), \
             `clipboard_get` (stored clip facts: label, MIME types, text, html, uri, source) and \
             `clipboard_clear`; they use the real in-memory `IClipboard` store and deliver \
             `IOnPrimaryClipChangedListener.onPrimaryClipChanged()` to registered apps. \
             METRO5: `module: react_native` \
             is the session's React Native dev-loop control (no attach): `op: reload` broadcasts \
             `<package>.RELOAD_APP_ACTION` (zero receivers is `UNSUPPORTED_RN`), `op: dev_menu` \
             sends `KEYCODE_MENU` (the dev menu without a shake); `args: {metro_port}` also sends \
             Metro's `POST /reload` / `devMenu`. `module: app`, `op: reload` \
             (`args: {apk}`, no attach) runs a new build of the session's app: `mode` is \
             `swapped` (same process, state kept), `app_restarted` (data kept, `reason` says \
             why) or `no_change`. For `media.playback`: `op: set_microphone` \
             (`args: {source?: \"silence\"|\"wav\", path?, loop?}`) selects silence or a WAV file \
             as the microphone source; the module must be attached (`profile: real`).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["module", "op"],
                "properties": {
                    "module": {"type": "string", "minLength": 1, "description": "Module id (`app`, `intents`, `net.telephony`, `hw.biometric`, `hw.bluetooth`, `feedback.vibrator`)."},
                    "op": {"type": "string", "minLength": 1, "description": "The module's control operation name (`reload`, `open_url`, `pick_file`, `pick_tree`, `last`, `calls`, `sms`, `auth`, `scan`, ...)."},
                    "args": {"type": "object", "description": "Op arguments (op-specific; see `raydo_capabilities` modules[].controls)."},
                    "base": base.clone()
                }
            }),
        ),
        "raydo_annotations" => (
            "Read and manage visual review annotations pinned to a live session in `raydo view` \
             (or added directly by an agent). Annotations are stored host-side per session (max \
             64) with zero guest window-stack contamination; each entry snapshots its own \
             `activity`, `package`, `display`, `bounds`, matched Android UI `nodes`, `comment`, \
             `kind` (`element`/`box`/`freehand`), `status` (`open`/`resolved`), `created_ms`, \
             and optional annotated PNG `screenshot_path` on disk so multi-screen batches stay \
             intact across navigation. Default `action` is `list` (`status: \"open\"` default). \
             Use `resolve` (with `id` and optional `resolution_note`) after fixing an item, \
             `delete` to remove one, or `clear` to wipe matching items. Pass a unique `request_id` \
             on `add` to make a retry safe: repeating it returns the stored annotation \
             (`deduplicated: true`) instead of adding another.",
            with_base(json!({
                "action": {
                    "type": "string",
                    "enum": ["list", "add", "resolve", "delete", "clear"],
                    "description": "Operation to perform (default `list`)."
                },
                "status": {
                    "type": "string",
                    "enum": ["open", "resolved", "all"],
                    "description": "Filter for `list` (default `open`) or `clear` (default `all`)."
                },
                "id": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Annotation id for `resolve` or `delete`."
                },
                "comment": {
                    "type": "string",
                    "minLength": 1,
                    "description": "`add`: human or agent review comment describing the issue or requested change."
                },
                "kind": {
                    "type": "string",
                    "enum": ["element", "box", "freehand"],
                    "description": "`add`: annotation capture mode (`element` default, `box`, or `freehand`)."
                },
                "bounds": {
                    "type": "array",
                    "items": {"type": "integer"},
                    "minItems": 4,
                    "maxItems": 4,
                    "description": "`add`: target display bounding box `[left, top, right, bottom]`."
                },
                "nodes": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "class": {"type": "string"},
                            "resource_id": {"type": "string"},
                            "text": {"type": "string"},
                            "content_desc": {"type": "string"},
                            "package": {"type": "string"},
                            "activity": {"type": "string"},
                            "window": {"type": "string"},
                            "clickable": {"type": "boolean"},
                            "enabled": {"type": "boolean"},
                            "scrollable": {"type": "boolean"},
                            "bounds": {"anyOf": [
                                {"type": "array", "items": {"type": "integer"}, "minItems": 4, "maxItems": 4},
                                {"type": "string"}
                            ]}
                        }
                    },
                    "description": "`add`: matched Android UI node metadata snapshots (class, resource_id, text, content_desc, bounds, clickable)."
                },
                "activity": {
                    "type": "string",
                    "description": "`add`: Activity name at capture time (defaults to the session's current activity)."
                },
                "package": {
                    "type": "string",
                    "description": "`add`: package name at capture time (defaults to the session's package)."
                },
                "display": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["w", "h"],
                    "properties": {
                        "w": {"type": "integer", "minimum": 1},
                        "h": {"type": "integer", "minimum": 1}
                    },
                    "description": "`add`: display size `{w, h}` at capture time (defaults to the session's display)."
                },
                "image_png_base64": {
                    "type": "string",
                    "description": "`add`: optional base64-encoded PNG (max 4 MiB decoded) saved under `<session_artifacts>/annotations/<id>.png` and returned as `screenshot_path`."
                },
                "resolution_note": {
                    "type": "string",
                    "description": "`resolve`: optional short note recording how the annotation was addressed."
                },
                "request_id": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 128,
                    "description": "`add`: optional idempotency key (max 128 bytes). Repeating it returns the annotation the first `add` stored, with `deduplicated: true`; if that annotation was since deleted or cleared, the reply has `removed: true` and its `id`, and nothing is added. The session remembers the newest 256 keys."
                }
            })),
        ),
        "raydo_record" => (
            "Record the live screen of the held session off the off-path live-view frame stream. \
             `action: start` starts a recording (default `max_fps: 10`, cap 30; `scale: 0.5`; \
             `format: frames|apng|mp4`, default `frames`) and returns a `recording_id`; a second \
             start while one is active is refused with INVALID_ARGUMENT. Every recording writes \
             timestamped PNG frames and `manifest.json` under `<session artifacts>/recordings/`; \
             `format: apng` also encodes an animated PNG in pure Rust, and `format: mp4` encodes a \
             variable-frame-rate H.264 stream from the manifest timestamps via `ffmpeg` when it is \
             on PATH (absent ffmpeg is a structured UNSUPPORTED_BACKEND naming ffmpeg). \
             `action: stop` finalises and returns paths and stats; `action: status` reports the \
             active recording. Replies always report `frames`, `dropped` (C1 frames the recorder \
             missed), `duration_ms`, actual `fps`, and `variable_frame_rate: true`; frames are never \
             duplicated or padded to fake an fps. Limits `max_duration_ms` (default 120000), \
             `max_frames` (default 3600) and `max_bytes` (default 256 MiB) stop automatically and \
             report `stop_reason`. Only one recording may run per session.",
            with_base(json!({
                "action": {
                    "type": "string",
                    "enum": ["start", "stop", "status"],
                    "description": "`start`, `stop` or `status` (default `status`)."
                },
                "max_fps": {
                    "type": "integer", "minimum": 1, "maximum": 30,
                    "description": "Frame rate cap for `start` (default 10, cap 30)."
                },
                "scale": {
                    "type": "number", "minimum": 0.05, "maximum": 1.0,
                    "description": "Downscale factor for `start` (default 0.5)."
                },
                "format": {
                    "type": "string", "enum": ["frames", "apng", "mp4"],
                    "description": "Output format for `start` (default `frames`): PNG frames + manifest, optional APNG, or optional MP4 via ffmpeg."
                },
                "max_duration_ms": {
                    "type": "integer", "minimum": 1, "maximum": 120000,
                    "description": "Automatic stop after this many milliseconds (default 120000, hard maximum 120000)."
                },
                "max_frames": {
                    "type": "integer", "minimum": 1, "maximum": 3600,
                    "description": "Automatic stop after this many frames (default 3600, hard maximum 3600)."
                },
                "max_bytes": {
                    "type": "integer", "minimum": 1, "maximum": 268435456,
                    "description": "Automatic stop after this many bytes of frame PNGs (default 268435456, hard maximum 268435456)."
                },
                "verbose": verbose_property()
            })),
        ),
        "raydo_doctor" => (
            "Run the host preflight (`raydo doctor`) and return its JSON report. Call it FIRST when \
             a build or launch fails before the app runs: it checks the Android SDK/build-tools, \
             `android.jar`, the JDK (`java`/`javac`/`keytool`), the workspace helper and debug \
             keystore, the boot-classpath cache, and host memory. Each failing check carries a \
             concrete `fix` string. The tool returns `fail` with `ASSERTION_FAILED` when any \
             required check fails, with the full report under `result.checks`.",
            host_only(json!({})),
        ),
        "raydo_test" => (
            "Run a project's own instrumented tests (JUnit4 with AndroidJUnitRunner, Espresso) from \
             the app APK and its androidTest APK, as `am instrument -w -r` does. Both APKs are \
             installed in a new session; no live session is needed or changed. Returns one record \
             per test (`class`, `method`, `status`, `stack`), `counts`, and the raw `am` text. \
             `ok:true` needs a finished run, at least one passed test, no failure, and a result for \
             each announced test. A failing test is ASSERTION_FAILED, a dead process APP_CRASHED, \
             the time limit TIMEOUT, a refused start INVALID_ARGUMENT with the platform's text. \
             `UiAutomation` and UiAutomator are not supported: a test that asks for them fails with \
             the reason.",
            {
                let mut schema = host_only(json!({
                    "apk": {"type": "string", "description": "Absolute path of the app APK under test. Omit it for a test APK that instruments itself (a library module)."},
                    "test_apk": {"type": "string", "description": "Absolute path of the test APK (`app-debug-androidTest.apk`)."},
                    "runner": {"type": "string", "description": "`package/class` or a runner class. Default: the only `<instrumentation>` of the test APK."},
                    "args": {
                        "type": "object",
                        "additionalProperties": {"type": "string"},
                        "description": "Runner arguments, as `am instrument -e KEY VALUE`, for example `{\"class\": \"com.example.FooTest#bar\"}`."
                    },
                    "artifacts": {"type": "string", "description": "Absolute output directory for `instrumentation.json`, `am-instrument.txt` and the launcher log. Default: a directory of the server."},
                    "animations": {"type": "string", "enum": ["on", "off"], "description": "Android's three animation scales. `off` is Gradle's `animationsDisabled`. Default `on`."},
                    "timeout_secs": {"type": "integer", "minimum": 1, "maximum": 3600, "description": "Time limit of the run. Default: the call's own time budget."}
                }));
                schema["required"] = json!(["test_apk"]);
                schema
            },
        ),
        _ => ("In-process session tool.", with_base(json!({}))),
    }
}

/// Render the full tool list as a deterministic Markdown table.
///
/// This is the single source of the `docs/MCP.md` tool table: the
/// `docs_tool_table_matches_descriptors` test compares the checked-in block
/// against this output, so the docs cannot drift from the descriptor list.
/// Availability and per-call schemas are still delivered live by `tools/list`;
/// only the structural list is generated here.
#[must_use]
pub fn tools_markdown() -> String {
    let caps = Capabilities::unprobed();
    let mut out = String::from("| tool | kind | command | fidelity | required args |\n");
    out.push_str("|---|---|---|---|---|\n");
    for tool in tool_infos(&caps) {
        let kind = if tool.command.is_some() {
            "protocol"
        } else {
            "server"
        };
        let command = tool
            .command
            .map(|command| format!("`{}`", command.as_str()))
            .unwrap_or_else(|| "-".to_string());
        let required: Vec<String> = tool
            .input_schema
            .get("required")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|name| format!("`{name}`"))
                    .collect()
            })
            .unwrap_or_default();
        let required = if required.is_empty() {
            "-".to_string()
        } else {
            required.join(", ")
        };
        out.push_str(&format!(
            "| `{}` | {kind} | {command} | `{}` | {required} |\n",
            tool.tool_name,
            tool.fidelity.as_str()
        ));
    }
    out
}

/// The `raydo_capabilities` tool descriptor.
pub fn capabilities_tool() -> ToolInfo {
    ToolInfo {
        tool_name: CAPABILITIES_TOOL.to_string(),
        command: None,
        description: concat!(
            "Report what the Raydo backend can do right now: which Raydo commands are implemented, ",
            "the resolved `raydo` binary/version, and the server's limits. ",
            "Call it when a tool returns `unsupported` or when the available set may have changed; ",
            "pass `refresh: true` to re-probe the backend after a rebuild."
        )
        .to_string(),
        // ADR-0029 item 4/6: a named session adds its attached modules to the
        // answer (`docs/MCP.md`), so the closed schema must accept the name.
        input_schema: with_session_id(json!({
            "type": "object",
            "properties": {
                "refresh": {
                    "type": "boolean",
                    "description": "Re-run the backend capability probe before answering."
                }
            },
            "additionalProperties": false
        })),
        available: true,
        fidelity: Fidelity::NotApplicable,
        reason: None,
    }
}

/// The `raydo_help` tool descriptor.
pub fn help_tool() -> ToolInfo {
    ToolInfo {
        tool_name: HELP_TOOL.to_string(),
        command: None,
        description: concat!(
            "The Raydo agent guide. With no `topic` this returns a SHORT skeleton: the three status ",
            "rules, the loop in ten lines, and the topic list with one-line descriptions. Call it ",
            "before your first Raydo call, then ask for one section by name: `mcp` (every advertised ",
            "MCP tool: required/optional args, one example call, what it returns — generated from the ",
            "tool descriptors), `workflow` (the loop plus the screenshot/type/content_desc/prove-a-flow ",
            "recipes), `cli` (every command with a runnable example), `scenarios` (writing a verify YAML), ",
            "`errors` (code -> action), `limits` (one support row per route for native Views, React ",
            "Native and Flutter; API 34, x86_64, rotation, memory admission). Each topic is bounded; ",
            "a long one names `guide_path` for the complete text. `topic: \"all\"` writes the complete ",
            "guide to `guide_path` instead of inlining it; an unknown topic returns the skeleton again."
        )
        .to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "topic": {
                    "type": "string",
                    "enum": ["overview", "mcp", "workflow", "cli", "scenarios", "errors", "limits", "all"],
                    "description": "Optional section of the guide: `overview` (the default skeleton), \n`workflow` (the loop), `cli` (commands + examples), `scenarios` (verify YAML), `errors` \n(codes -> action), `limits` (what is not supported), `all` (the whole guide)."
                }
            },
            "additionalProperties": false
        }),
        available: true,
        fidelity: Fidelity::NotApplicable,
        reason: None,
    }
}

/// Instructions returned by `initialize` (and embedded in `raydo_help`).
pub const INSTRUCTIONS: &str = concat!(
    "Raydo exposes an agent-oriented Android verification API. ",
    "Start with raydo_help (a short skeleton; ask for one topic: loop, CLI examples, scenario YAML, ",
    "errors, limits) and raydo_capabilities for what is implemented. ",
    "The core loop is inspect -> verify -> read the verdict -> fix -> rerun. ",
    "`unsupported` means the engine cannot do it: never rewrite the app to hide it, never call it a pass. ",
    "`fail` means the app ran and a check did not hold: read the assertion diff. ",
    "An app that declares the INTERNET permission reaches real servers by default. ",
    "Test a development build, and block its telemetry: raydo_launch ",
    "{\"services\": [{\"id\": \"network\", \"profile\": \"real\", \"config\": {\"block\": [\"telemetry\"]}}]}. ",
    "Launch a production build, or a build whose server you do not know, with ",
    "{\"services\": [{\"id\": \"network\", \"profile\": \"off\"}]}, unless the user asks for a real server test. ",
    "Tool results are the Raydo JSON envelope; `isError` is true whenever status != pass."
);

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn command_lookup_round_trips() {
        for command in all_commands() {
            assert_eq!(command_from_wire(command.as_str()), Some(*command));
            assert_eq!(command_from_tool(command.tool_name()), Some(*command));
        }
        assert_eq!(command_from_tool("nope"), None);
    }

    #[test]
    fn every_protocol_tool_is_mapped_to_a_command() {
        let caps = Capabilities::unprobed();
        let infos = tool_infos(&caps);
        // 13 protocol tools + raydo_capabilities + raydo_help + the session tools
        // (`SESSION_TOOL_NAMES`).
        assert_eq!(infos.len(), 13 + 2 + SESSION_TOOL_NAMES.len());
        let names: BTreeSet<&str> = infos.iter().map(|t| t.tool_name.as_str()).collect();
        for descriptor in mcp_tools().tools {
            assert!(
                names.contains(descriptor.name.as_str()),
                "{}",
                descriptor.name
            );
        }
        for info in &infos {
            let is_server_tool = info.tool_name == CAPABILITIES_TOOL
                || info.tool_name == HELP_TOOL
                || SESSION_TOOL_NAMES.contains(&info.tool_name.as_str());
            if !is_server_tool {
                assert!(info.command.is_some(), "{}", info.tool_name);
            }
        }
    }

    #[test]
    fn action_and_reset_schemas_publish_verbose_and_diff_modes() {
        let caps = Capabilities::unprobed();
        let infos = tool_infos(&caps);
        let action = infos
            .iter()
            .find(|t| t.tool_name == "raydo_action")
            .expect("raydo_action");
        let reset = infos
            .iter()
            .find(|t| t.tool_name == "raydo_reset")
            .expect("raydo_reset");
        assert!(action.input_schema["properties"].get("verbose").is_some());
        assert!(action.input_schema["properties"].get("diff").is_some());
        assert!(reset.input_schema["properties"].get("verbose").is_some());
        let text = serde_json::to_string(&action.input_schema).unwrap();
        assert!(text.contains("boolean"), "{text}");
        assert!(text.contains("summary") && text.contains("full"), "{text}");
        let parsed: raydo_protocol::commands::ActionRequest = serde_json::from_value(json!({
            "base": {"request_id": "r", "session_id": "s"},
            "action": {"kind": "tap", "x": 1, "y": 2},
            "diff": "full",
            "verbose": true
        }))
        .expect("diff union and verbose accepted");
        assert!(parsed.verbose == Some(true));
        let reset: raydo_protocol::commands::ResetRequest = serde_json::from_value(json!({
            "base": {"request_id": "r", "session_id": "s"},
            "scope": "task",
            "verbose": true
        }))
        .expect("reset verbose accepted");
        assert!(reset.verbose == Some(true));
    }

    #[test]
    fn an_action_takes_the_arguments_of_its_verb_and_no_other() {
        let schema = tool_schema("raydo_action").expect("schema");
        let check = |action: Value| {
            crate::args::check("raydo_action", &json!({"session_id": "s", "action": action}), &schema)
        };
        for action in [
            json!({"kind": "tap", "text": "Increment"}),
            json!({"kind": "tap", "id": "inc", "index": 1, "settle": "fast"}),
            json!({"kind": "tap", "selector": {"text": {"exact": "Increment"}}}),
            json!({"kind": "long_press", "content_desc": "More", "duration_ms": 700}),
            json!({"kind": "swipe", "direction": "up", "until": {"text": "Last"}}),
            json!({"kind": "swipe", "from": {"x": 1, "y": 2}, "to": {"x": 3, "y": 4}, "fling": true}),
            json!({"kind": "key", "code": 4}),
            json!({"kind": "key", "key": "enter"}),
            json!({"kind": "type", "text": "a", "expect_change": true}),
            json!({"kind": "back", "diff": false}),
        ] {
            assert!(check(action.clone()).is_none(), "{action}");
        }
        for action in [
            json!({"kind": "tap", "txt": "Increment"}),
            json!({"kind": "swipe", "direction": "up", "attempts": 3}),
            json!({"kind": "key", "code": 4, "repeat": 2}),
        ] {
            assert!(check(action.clone()).is_some(), "{action}");
        }
    }

    #[test]
    fn occluded_hidden_description_reports_raw_occluded_count() {
        let observe = session_tools()
            .into_iter()
            .find(|t| t.tool_name == "raydo_observe_tree")
            .expect("raydo_observe_tree descriptor");
        assert!(
            observe.description.contains("raw occluded node count"),
            "{}",
            observe.description
        );
        assert!(observe.description.contains("including when `include_occluded:true`"));
        let property = observe.input_schema["properties"]["include_occluded"]["description"]
            .as_str()
            .expect("include_occluded description");
        assert!(property.contains("raw occluded node count"), "{property}");
    }

    #[test]
    fn availability_reflects_capabilities() {
        let mut caps = Capabilities::unprobed();
        caps.supported.insert(CommandName::Inspect);
        let infos = tool_infos(&caps);
        let inspect = infos
            .iter()
            .find(|t| t.tool_name == "raydo_inspect")
            .unwrap();
        assert!(inspect.available);
        let run = infos.iter().find(|t| t.tool_name == "raydo_run").unwrap();
        assert!(!run.available);
        let json = run.to_json("2025-06-18");
        assert_eq!(json["annotations"]["available"], false);
        assert_eq!(json["_meta"]["raydo"]["available"], false);
        assert!(json["description"]
            .as_str()
            .unwrap()
            .contains("available=false"));
        assert_eq!(json["title"], "raydo run");
    }
}
