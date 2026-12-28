//! `svc.clipboard`: a real in-memory `IClipboard` with a `ClipData` round trip.
//!
//! The clipboard stores the **marshalled `ClipData` bytes** the framework's own
//! `ClipData.writeToParcel` produced, exactly as the platform service stores the
//! `ClipData` object. `getPrimaryClip` hands those bytes back untouched, so the
//! caller's `ClipData.CREATOR.createFromParcel` reads the same clip that was
//! set — including `ClipDescription`, MIME types, text, HTML text, URI, Intent
//! and the per-item styles. App-set clips are never re-encoded: the store keeps
//! the bytes the framework wrote (`research/service-layer/REPORT.md` §3.6).
//! Agent-set clips use [`crate::parcelable::write_clip_data`] (the same image
//! wire layout) and are parsed once with the reader to verify the bytes.
//!
//! `hasClipboardText`/`hasPrimaryClip` need *semantic* knowledge, which the
//! store gets from the decoded `ClipData` facts the runtime hands in with the
//! bytes ([`ClipFacts`]) — read from the real Java object, not guessed from the
//! bytes.
//!
//! There is one clipboard, for the single ACOS user (id 0); per-user and
//! per-device clipboards do not exist here and are reported as
//! [`ServiceError::UnsupportedAndroidApi`] when a caller asks for another user.

use std::sync::{Arc, Mutex};

use acos_parcel::binder::BinderId;
use acos_parcel::Parcel;
use serde_json::{json, Value as JsonValue};

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject};
use crate::value::Value;

/// The facts the runtime read from the real `ClipData` object.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipFacts {
    /// `ClipDescription.getLabel()`.
    pub label: String,
    /// `ClipDescription.getMimeTypeCount()` / each MIME type.
    pub mime_types: Vec<String>,
    /// `ClipData.getItemCount()`.
    pub item_count: i32,
    /// `ClipData.getItemAt(0).getText() != null`.
    pub has_text: bool,
    /// `ClipData.getItemAt(0).getUri() != null`.
    pub has_uri: bool,
    /// `ClipData.getItemAt(0).getIntent() != null`.
    pub has_intent: bool,
    /// `ClipData.getItemAt(0).getText()` (`None` when null).
    pub text: Option<String>,
    /// `ClipData.getItemAt(0).getHtmlText()` (`None` when null).
    pub html: Option<String>,
    /// `ClipData.getItemAt(0).getUri()` as text (`None` when null).
    pub uri: Option<String>,
    /// The marshalled `ClipDescription` (the clip's leading bytes), replayed
    /// verbatim by `getPrimaryClipDescription` on the ART wire path. Empty when
    /// the facts were not read from a parcel.
    pub description_bytes: Vec<u8>,
}

impl ClipFacts {
    /// A one-item text clip.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self {
            label: String::new(),
            mime_types: vec!["text/plain".to_string()],
            item_count: 1,
            has_text: !text.is_empty(),
            has_uri: false,
            has_intent: false,
            text: Some(text.to_string()),
            html: None,
            uri: None,
            description_bytes: Vec::new(),
        }
    }
}

/// One stored clip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipEntry {
    /// The marshalled `ClipData` (produced by the real `writeToParcel`).
    pub bytes: Vec<u8>,
    /// Facts read from the real object.
    pub facts: ClipFacts,
    /// The package that set it (`setPrimaryClip`'s calling package).
    pub source: String,
}

/// `IClipboard` state.
#[derive(Debug, Default)]
pub struct ClipboardState {
    /// The primary clip, if any.
    pub primary: Option<ClipEntry>,
    /// Registered `IOnPrimaryClipChangedListener` binders.
    pub listeners: Vec<BinderId>,
    /// `setPrimaryClip*` calls recorded.
    pub sets: Vec<String>,
    /// `getPrimaryClip` calls recorded.
    pub gets: u32,
    /// Whether clipboard-access notifications are enabled for user 0.
    pub access_notifications: bool,
}

impl ClipboardState {
    /// An empty clipboard.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `setPrimaryClip(bytes, facts, source)`.
    pub fn set_primary_clip(&mut self, bytes: Vec<u8>, facts: ClipFacts, source: String) {
        self.sets.push(source.clone());
        self.primary = Some(ClipEntry {
            bytes,
            facts,
            source,
        });
    }

    /// `getPrimaryClip()`: the stored marshalled clip.
    #[must_use]
    pub fn get_primary_clip(&mut self) -> Option<&ClipEntry> {
        self.gets += 1;
        self.primary.as_ref()
    }

    /// `clearPrimaryClip()`.
    pub fn clear(&mut self) {
        self.primary = None;
    }

    /// `hasPrimaryClip()`.
    #[must_use]
    pub fn has_primary_clip(&self) -> bool {
        self.primary.is_some()
    }

    /// `hasClipboardText()`.
    #[must_use]
    pub fn has_clipboard_text(&self) -> bool {
        self.primary.as_ref().is_some_and(|e| e.facts.has_text)
    }

    /// `getPrimaryClipDescription()` facts.
    #[must_use]
    pub fn description(&self) -> Option<&ClipFacts> {
        self.primary.as_ref().map(|e| &e.facts)
    }

    /// `addPrimaryClipChangedListener`.
    pub fn add_listener(&mut self, listener: Option<BinderId>) {
        if let Some(l) = listener {
            if !self.listeners.contains(&l) {
                self.listeners.push(l);
            }
        }
    }

    /// `removePrimaryClipChangedListener`.
    pub fn remove_listener(&mut self, listener: Option<BinderId>) {
        if let Some(l) = listener {
            self.listeners.retain(|x| *x != l);
        }
    }
}

fn unsupported(interface: &str, method: &acos_aidl::MethodInfo) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: interface.to_string(),
        code: method.code,
        method: method.name.clone(),
    }
}

/// `IClipboard` handler for the transactions whose layout is fully decoded.
///
/// `setPrimaryClip`/`setPrimaryClipAsPackage` carry a `ClipData` request that
/// only the real `ClipData.CREATOR` can read, so they are handled on the wire
/// side (`acos-runtime::clipboard_java`) which stores into this same state and
/// answers here. If one reaches this handler (no VM available) it is a
/// structured error, never a silent drop.
pub struct ClipboardService {
    state: Arc<Mutex<ClipboardState>>,
    /// `onPrimaryClipChanged` deliveries a raw clip transaction queued.
    pending: Vec<crate::host::PendingDelivery>,
}

/// `IOnPrimaryClipChangedListener`.
const LISTENER_DESCRIPTOR: &str = "android.content.IOnPrimaryClipChangedListener";

/// The package recorded as the source of a clip an agent sets.
pub const AGENT_SOURCE: &str = "dev.acos.agent";

/// `ClipDescription.CLASSIFICATION_NOT_PERFORMED`: ACOS has no
/// `TextClassificationManager` service, so a copied clip's classification is
/// explicitly not performed (the platform sets the same status for empty or
/// too-long text without invoking a classifier).
const CLASSIFICATION_NOT_PERFORMED: i32 = 2;

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// One `IOnPrimaryClipChangedListener.onPrimaryClipChanged()` delivery.
#[must_use]
pub fn primary_clip_changed_delivery(target: BinderId) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(LISTENER_DESCRIPTOR);
    PendingDelivery {
        target,
        interface: LISTENER_DESCRIPTOR.to_string(),
        code: 1,
        method: "onPrimaryClipChanged".to_string(),
        data,
    }
}

impl ClipboardService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<ClipboardState>>) -> Self {
        Self {
            state,
            pending: Vec::new(),
        }
    }

    /// Queue `onPrimaryClipChanged()` for every registered listener.
    fn notify_listeners(&mut self, listeners: &[BinderId]) {
        for listener in listeners {
            self.pending.push(primary_clip_changed_delivery(*listener));
        }
    }
}

fn bad_request(method: &str, error: impl std::fmt::Display) -> ServiceError {
    ServiceError::BadRequest {
        interface: "android.content.IClipboard".to_string(),
        method: method.to_string(),
        detail: error.to_string(),
    }
}

/// The four trailing `(String callingPackage, String attributionTag, int userId,
/// int deviceId)` arguments every `IClipboard` clip method ends with; returns
/// the calling package.
fn read_caller(data: &mut acos_parcel::Parcel, method: &str) -> Result<String> {
    let package = data
        .read_string16()
        .map_err(|e| bad_request(method, e))?
        .unwrap_or_default();
    let _attribution = data.read_string16().map_err(|e| bad_request(method, e))?;
    let _user = data.read_int32().map_err(|e| bad_request(method, e))?;
    let _device = data.read_int32().map_err(|e| bad_request(method, e))?;
    Ok(package)
}

impl ServiceObject for ClipboardService {
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        interface == "android.content.IClipboard"
            && matches!(
                method,
                "setPrimaryClip"
                    | "setPrimaryClipAsPackage"
                    | "getPrimaryClip"
                    | "getPrimaryClipDescription"
                    | "clearPrimaryClip"
            )
    }

    fn drain_raw_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        std::mem::take(&mut self.pending)
    }

    /// The `ClipData`-carrying methods, on the wire path of the ART engine.
    ///
    /// The clip is stored as the **bytes the framework's own
    /// `ClipData.writeToParcel` produced** (located with
    /// [`crate::parcelable::read_clip_shape`], which walks the image's field
    /// order), and `getPrimaryClip` replays them, so the caller's
    /// `ClipData.CREATOR` reads exactly what was copied. No `ClipData` is ever
    /// re-encoded here.
    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut acos_parcel::Parcel,
        reply: &mut acos_parcel::Parcel,
    ) -> Result<bool> {
        if interface != "android.content.IClipboard" {
            return Ok(false);
        }
        let Some(method) = acos_aidl::lookup(interface, code) else {
            return Ok(false);
        };
        let name = method.name.clone();
        match name.as_str() {
            "setPrimaryClip" | "setPrimaryClipAsPackage" => {
                let present = data.read_int32().map_err(|e| bad_request(&name, e))?;
                if present == 0 {
                    return Err(bad_request(&name, "clip is null"));
                }
                let start = data.data_position();
                let shape = crate::parcelable::read_clip_shape(data)?;
                let end = data.data_position();
                let whole = data.marshall();
                let mut bytes = whole
                    .get(start..end)
                    .ok_or_else(|| bad_request(&name, "clip extent is outside the parcel"))?
                    .to_vec();
                crate::parcelable::stamp_clip_description(
                    &mut bytes,
                    &shape,
                    now_millis(),
                    CLASSIFICATION_NOT_PERFORMED,
                )?;
                let description_len = shape.description_len.min(bytes.len());
                let package = read_caller(data, &name)?;
                let source = if name == "setPrimaryClipAsPackage" {
                    data.read_string16()
                        .map_err(|e| bad_request(&name, e))?
                        .unwrap_or_default()
                } else {
                    package
                };
                let facts = ClipFacts {
                    label: shape.label,
                    mime_types: shape.mime_types,
                    item_count: shape.item_count,
                    has_text: shape.has_text,
                    has_uri: shape.has_uri,
                    has_intent: shape.has_intent,
                    text: shape.text,
                    html: shape.html,
                    uri: shape.uri,
                    description_bytes: bytes[..description_len].to_vec(),
                };
                let listeners = {
                    let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.set_primary_clip(bytes, facts, source);
                    state.listeners.clone()
                };
                self.notify_listeners(&listeners);
                crate::exception::write_no_exception(reply);
                Ok(true)
            }
            "clearPrimaryClip" => {
                let _ = read_caller(data, &name)?;
                let listeners = {
                    let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    let had = state.has_primary_clip();
                    state.clear();
                    if had { state.listeners.clone() } else { Vec::new() }
                };
                self.notify_listeners(&listeners);
                crate::exception::write_no_exception(reply);
                Ok(true)
            }
            "getPrimaryClip" => {
                let _ = read_caller(data, &name)?;
                let entry = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_primary_clip()
                    .cloned();
                crate::exception::write_no_exception(reply);
                match entry {
                    Some(entry) => {
                        reply.write_int32(1);
                        reply.write_raw_bytes(&entry.bytes);
                    }
                    None => reply.write_int32(0),
                }
                Ok(true)
            }
            "getPrimaryClipDescription" => {
                let _ = read_caller(data, &name)?;
                let facts = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .description()
                    .cloned();
                crate::exception::write_no_exception(reply);
                match facts {
                    Some(facts) if !facts.description_bytes.is_empty() => {
                        reply.write_int32(1);
                        reply.write_raw_bytes(&facts.description_bytes);
                    }
                    _ => reply.write_int32(0),
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
        args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.content.IClipboard" {
            return Err(unsupported(interface, method));
        }
        let mut state = self.state.lock().unwrap();
        let reply = match method.name.as_str() {
            // The reply is the stored marshalled clip; only the runtime
            // wire path (`clipboard_java`) can emit it verbatim. Answering
            // with a generic codec here would hand the client bytes that
            // `ClipData.CREATOR` misreads, so it is a structured error.
            "getPrimaryClip" => return Err(unsupported(interface, method)),
            "getPrimaryClipDescription" => {
                let facts = state.description().cloned();
                match facts {
                    Some(f) => vec![Value::TypedObject(crate::value::Parcelable::ordered(
                        "android.content.ClipDescription",
                        vec![
                            Value::Str8(Some(f.label.clone())),
                            Value::StringArray(Some(
                                f.mime_types.iter().cloned().map(Some).collect(),
                            )),
                        ],
                    ))],
                    None => vec![Value::TypedObject(crate::value::Parcelable::Null)],
                }
            }
            "hasPrimaryClip" => vec![Value::Bool(state.has_primary_clip())],
            "hasClipboardText" => vec![Value::Bool(state.has_clipboard_text())],
            "getPrimaryClipSource" => vec![Value::Str8(
                state.primary.as_ref().map(|e| e.source.clone()),
            )],
            "clearPrimaryClip" => {
                state.clear();
                Vec::new()
            }
            "addPrimaryClipChangedListener" => {
                let listener = args.first().and_then(Value::as_binder);
                state.add_listener(listener);
                Vec::new()
            }
            "removePrimaryClipChangedListener" => {
                let listener = args.first().and_then(Value::as_binder);
                state.remove_listener(listener);
                Vec::new()
            }
            "areClipboardAccessNotificationsEnabledForUser" => {
                vec![Value::Bool(state.access_notifications)]
            }
            "setClipboardAccessNotificationsEnabledForUser" => {
                state.access_notifications = args
                    .first()
                    .and_then(|v| match v {
                        Value::Bool(b) => Some(*b),
                        _ => None,
                    })
                    .unwrap_or(false);
                Vec::new()
            }
            // Needs the real `ClipData` reader; handled on the wire path.
            "setPrimaryClip" | "setPrimaryClipAsPackage" => {
                return Err(unsupported(interface, method))
            }
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

/// One clip an agent sets through `clipboard_set`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentClip {
    label: Option<String>,
    text: Option<String>,
    html: Option<String>,
    uri: Option<String>,
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: "core",
        detail: detail.into(),
    }
}

fn expect_no_args(op: &str, args: &JsonValue) -> Result<()> {
    match args {
        JsonValue::Null => Ok(()),
        JsonValue::Object(map) if map.is_empty() => Ok(()),
        _ => Err(rejected(format!("{op} takes no arguments"))),
    }
}

fn parse_agent_clip(args: &JsonValue) -> Result<AgentClip> {
    let Some(object) = args.as_object() else {
        return Err(rejected(
            "clipboard_set needs an object with text, uri, or html with text",
        ));
    };
    let mut label = None;
    let mut text = None;
    let mut html = None;
    let mut uri = None;
    for (key, value) in object {
        let Some(value) = value.as_str() else {
            return Err(rejected(format!(
                "clipboard_set `{key}` must be a string"
            )));
        };
        match key.as_str() {
            "label" => label = Some(value.to_string()),
            "text" => {
                if value.is_empty() {
                    return Err(rejected("clipboard_set `text` must not be empty"));
                }
                text = Some(value.to_string());
            }
            "html" => {
                if value.is_empty() {
                    return Err(rejected("clipboard_set `html` must not be empty"));
                }
                html = Some(value.to_string());
            }
            "uri" => {
                if value.is_empty() {
                    return Err(rejected("clipboard_set `uri` must not be empty"));
                }
                uri = Some(value.to_string());
            }
            other => {
                return Err(rejected(format!(
                    "clipboard_set does not accept `{other}` (use text, uri, html, label)"
                )))
            }
        }
    }
    if uri.is_some() {
        if text.is_some() || html.is_some() {
            return Err(rejected(
                "clipboard_set `uri` cannot be combined with `text` or `html`",
            ));
        }
        return Ok(AgentClip {
            label,
            text: None,
            html: None,
            uri,
        });
    }
    if html.is_some() {
        // AOSP `ClipData.Item` throws `IllegalArgumentException` for this shape,
        // so an app could never read the clip.
        if text.is_none() {
            return Err(rejected(
                "clipboard_set `html` needs `text`: plain text must be supplied if HTML text is supplied",
            ));
        }
        return Ok(AgentClip {
            label,
            text,
            html,
            uri: None,
        });
    }
    if text.is_some() {
        return Ok(AgentClip {
            label,
            text,
            html: None,
            uri: None,
        });
    }
    Err(rejected(
        "clipboard_set needs `text`, `uri`, or `html` with `text`",
    ))
}

fn agent_clip_entry(clip: &AgentClip) -> Result<(Vec<u8>, ClipFacts)> {
    let (mime_type, text, html, uri) = if clip.uri.is_some() {
        ("text/uri-list", None, None, clip.uri.as_deref())
    } else if clip.html.is_some() {
        ("text/html", clip.text.as_deref(), clip.html.as_deref(), None)
    } else {
        ("text/plain", clip.text.as_deref(), None, None)
    };
    let mut parcel = Parcel::new();
    crate::parcelable::write_clip_data(
        &mut parcel,
        clip.label.as_deref(),
        mime_type,
        text,
        html,
        uri,
    )?;
    let mut bytes = parcel.marshall();
    let mut decoded = Parcel::new();
    decoded.unmarshall(&bytes);
    let shape = crate::parcelable::read_clip_shape(&mut decoded)?;
    if decoded.data_position() != bytes.len() {
        return Err(ServiceError::BadReply {
            interface: "android.content.ClipData".to_string(),
            method: "writeToParcel".to_string(),
            detail: format!(
                "encoded clip is {} bytes but the reader stopped at {}",
                bytes.len(),
                decoded.data_position()
            ),
        });
    }
    crate::parcelable::stamp_clip_description(
        &mut bytes,
        &shape,
        now_millis(),
        CLASSIFICATION_NOT_PERFORMED,
    )?;
    let description_len = shape.description_len.min(bytes.len());
    let description_bytes = bytes[..description_len].to_vec();
    let facts = ClipFacts {
        label: shape.label,
        mime_types: shape.mime_types,
        item_count: shape.item_count,
        has_text: shape.has_text,
        has_uri: shape.has_uri,
        has_intent: shape.has_intent,
        text: shape.text,
        html: shape.html,
        uri: shape.uri,
        description_bytes,
    };
    Ok((bytes, facts))
}

fn clip_facts_json(facts: &ClipFacts, source: Option<&str>) -> JsonValue {
    json!({
        "present": true,
        "label": &facts.label,
        "mime_types": &facts.mime_types,
        "item_count": facts.item_count,
        "has_text": facts.has_text,
        "has_uri": facts.has_uri,
        "has_intent": facts.has_intent,
        "text": &facts.text,
        "html": &facts.html,
        "uri": &facts.uri,
        "source": source,
    })
}

fn clip_json(entry: Option<&ClipEntry>) -> JsonValue {
    match entry {
        Some(entry) => clip_facts_json(&entry.facts, Some(&entry.source)),
        None => json!({
            "present": false,
            "label": null,
            "mime_types": [],
            "item_count": 0,
            "has_text": false,
            "has_uri": false,
            "has_intent": false,
            "text": null,
            "html": null,
            "uri": null,
            "source": null,
        }),
    }
}

fn queue_listener_deliveries(host: &mut ServiceHost, listeners: &[BinderId]) -> usize {
    for listener in listeners {
        host.queue_delivery(primary_clip_changed_delivery(*listener));
    }
    listeners.len()
}

fn control_set(host: &mut ServiceHost, args: &JsonValue) -> Result<JsonValue> {
    let clip = parse_agent_clip(args)?;
    let (bytes, facts) = agent_clip_entry(&clip)?;
    let mut value = clip_facts_json(&facts, Some(AGENT_SOURCE));
    let listeners = {
        let shared = shared();
        let mut state = shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.set_primary_clip(bytes, facts, AGENT_SOURCE.to_string());
        state.listeners.clone()
    };
    let notified = queue_listener_deliveries(host, &listeners);
    value["set"] = json!(true);
    value["listeners_notified"] = json!(notified);
    Ok(value)
}

fn control_get(args: &JsonValue) -> Result<JsonValue> {
    expect_no_args("clipboard_get", args)?;
    let shared = shared();
    let entry = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .primary
        .clone();
    Ok(clip_json(entry.as_ref()))
}

fn control_clear(host: &mut ServiceHost, args: &JsonValue) -> Result<JsonValue> {
    expect_no_args("clipboard_clear", args)?;
    let (cleared, listeners) = {
        let shared = shared();
        let mut state = shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleared = state.has_primary_clip();
        state.clear();
        let listeners = if cleared {
            state.listeners.clone()
        } else {
            Vec::new()
        };
        (cleared, listeners)
    };
    let notified = queue_listener_deliveries(host, &listeners);
    Ok(json!({
        "present": false,
        "cleared": cleared,
        "listeners_notified": notified,
    }))
}

/// Apply one `core` clipboard control op (`clipboard_set`, `clipboard_get`,
/// `clipboard_clear`).
pub fn control(host: &mut ServiceHost, op: &str, args: &JsonValue) -> Result<JsonValue> {
    match op {
        "clipboard_set" => control_set(host, args),
        "clipboard_get" => control_get(args),
        "clipboard_clear" => control_clear(host, args),
        other => Err(rejected(format!(
            "unknown clipboard control op {other:?}"
        ))),
    }
}

/// The process-wide clipboard state (one clipboard per ACOS user).
static CLIPBOARD: Mutex<Option<Arc<Mutex<ClipboardState>>>> = Mutex::new(None);

/// The shared clipboard state, installing a fresh one on first use.
#[must_use]
pub fn shared() -> Arc<Mutex<ClipboardState>> {
    let mut slot = CLIPBOARD.lock().unwrap();
    if let Some(state) = slot.as_ref() {
        return Arc::clone(state);
    }
    let state = Arc::new(Mutex::new(ClipboardState::new()));
    *slot = Some(Arc::clone(&state));
    state
}

/// Replace the shared clipboard state (test isolation / session reset).
pub fn install(state: Arc<Mutex<ClipboardState>>) {
    *CLIPBOARD.lock().unwrap() = Some(state);
}
