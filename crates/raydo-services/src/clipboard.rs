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
//! There is one clipboard, for the single Raydo user (id 0); per-user and
//! per-device clipboards do not exist here and are reported as
//! [`ServiceError::UnsupportedAndroidApi`] when a caller asks for another user.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_parcel::binder::BinderId;
use raydo_parcel::Parcel;
use serde_json::{json, Value as JsonValue};

use crate::atms::AtmsState;
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject};
use crate::permissions::PermissionStore;
use crate::provider::{Namespace, SettingsState};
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
    /// `(listener, uid, package)` recorded by `addPrimaryClipChangedListener`;
    /// listeners added directly (without an owner) bypass the read check.
    pub listener_owners: Vec<(BinderId, u32, String)>,
    /// When the auto-clear timer fires, if one is scheduled.
    pub auto_clear_at: Option<Instant>,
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
        self.auto_clear_at = None;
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
        self.auto_clear_at = None;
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

    /// Record the caller that registered `listener`.
    pub fn add_listener_with_owner(
        &mut self,
        listener: Option<BinderId>,
        uid: u32,
        package: String,
    ) {
        let Some(listener) = listener else {
            return;
        };
        if !self.listeners.contains(&listener) {
            self.listeners.push(listener);
        }
        self.listener_owners.retain(|(l, _, _)| *l != listener);
        self.listener_owners.push((listener, uid, package));
    }

    /// `removePrimaryClipChangedListener`.
    pub fn remove_listener(&mut self, listener: Option<BinderId>) {
        if let Some(l) = listener {
            self.listeners.retain(|x| *x != l);
            self.listener_owners.retain(|(x, _, _)| *x != l);
        }
    }

    /// Registered listeners and the owner recorded for each, when known.
    #[must_use]
    pub fn listener_targets(&self) -> Vec<(BinderId, Option<(u32, String)>)> {
        self.listeners
            .iter()
            .map(|listener| {
                let owner = self
                    .listener_owners
                    .iter()
                    .find(|(l, _, _)| l == listener)
                    .map(|(_, uid, package)| (*uid, package.clone()));
                (*listener, owner)
            })
            .collect()
    }
}

fn unsupported(interface: &str, method: &raydo_aidl::MethodInfo) -> ServiceError {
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
/// side (`raydo-runtime::clipboard_java`) which stores into this same state and
/// answers here. If one reaches this handler (no VM available) it is a
/// structured error, never a silent drop.
pub struct ClipboardService {
    state: Arc<Mutex<ClipboardState>>,
    /// `onPrimaryClipChanged` deliveries a raw clip transaction queued.
    pending: Vec<crate::host::PendingDelivery>,
    /// Runtime permission table; absent in standalone unit tests (reads then
    /// keep the old allow-all behavior).
    permissions: Option<Arc<Mutex<PermissionStore>>>,
    /// Activity manager state supplying the focused uid.
    atms: Option<Arc<Mutex<AtmsState>>>,
    /// Settings table holding the default IME and clipboard DeviceConfig.
    settings: Option<Arc<Mutex<SettingsState>>>,
}

/// `IOnPrimaryClipChangedListener`.
const LISTENER_DESCRIPTOR: &str = "android.content.IOnPrimaryClipChangedListener";

/// The package recorded as the source of a clip an agent sets.
pub const AGENT_SOURCE: &str = "dev.raydo.agent";

/// `ClipDescription.CLASSIFICATION_NOT_PERFORMED`: Raydo has no
/// `TextClassificationManager` service, so a copied clip's classification is
/// explicitly not performed (the platform sets the same status for empty or
/// too-long text without invoking a classifier).
const CLASSIFICATION_NOT_PERFORMED: i32 = 2;

pub(crate) fn now_millis() -> i64 {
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
            permissions: None,
            atms: None,
            settings: None,
        }
    }

    /// Gate reads on the session's runtime permission table.
    #[must_use]
    pub fn with_permissions(mut self, permissions: Arc<Mutex<PermissionStore>>) -> Self {
        self.permissions = Some(permissions);
        self
    }

    /// Resolve the focused uid from the activity manager state.
    #[must_use]
    pub fn with_atms(mut self, atms: Arc<Mutex<AtmsState>>) -> Self {
        self.atms = Some(atms);
        self
    }

    /// Read the default IME and clipboard DeviceConfig values from settings.
    #[must_use]
    pub fn with_settings(mut self, settings: Arc<Mutex<SettingsState>>) -> Self {
        self.settings = Some(settings);
        self
    }

    /// AOSP `clipboardAccessAllowed(OP_READ_CLIPBOARD)`: the background
    /// permission, the default IME, or the focused uid grants read access.
    fn read_allowed(&self, uid: u32, package: &str) -> bool {
        if self.permissions.is_none() && self.atms.is_none() {
            return true;
        }
        if let Some(permissions) = &self.permissions {
            let store = permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if store.check_uid_permission(uid, READ_CLIPBOARD_IN_BACKGROUND)
                == crate::permissions::PERMISSION_GRANTED
            {
                return true;
            }
            if !package.is_empty()
                && store.shell_identity_allows_package(package, READ_CLIPBOARD_IN_BACKGROUND)
            {
                return true;
            }
        }
        if self.is_default_ime(package) {
            return true;
        }
        if let Some(atms) = &self.atms {
            let focused = atms
                .lock()
                .map(|state| state.is_uid_focused(uid as i32))
                .unwrap_or(false);
            if focused {
                return true;
            }
        }
        false
    }

    fn is_default_ime(&self, package: &str) -> bool {
        if package.is_empty() {
            return false;
        }
        let Some(settings) = &self.settings else {
            return false;
        };
        let default = settings
            .lock()
            .ok()
            .and_then(|state| state.get(Namespace::Secure, "default_input_method"))
            .unwrap_or_default();
        let Some((ime_package, _)) = default.split_once('/') else {
            return false;
        };
        !ime_package.is_empty() && ime_package == package
    }

    /// The DeviceConfig clipboard auto-clear delay, or `None` when disabled.
    fn auto_clear_delay(&self) -> Option<Duration> {
        let (enabled, timeout_ms) = match &self.settings {
            Some(settings) => {
                let state = settings
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let enabled = state
                    .config
                    .get("clipboard/auto_clear_enabled")
                    .map_or(true, |value| value.eq_ignore_ascii_case("true"));
                let timeout_ms = state
                    .config
                    .get("clipboard/auto_clear_timeout")
                    .and_then(|value| value.parse::<i64>().ok())
                    .unwrap_or(DEFAULT_CLIPBOARD_TIMEOUT_MS);
                (enabled, timeout_ms)
            }
            None => (true, DEFAULT_CLIPBOARD_TIMEOUT_MS),
        };
        enabled.then(|| Duration::from_millis(timeout_ms.max(0).cast_unsigned()))
    }

    /// Clear the primary clip and notify allowed listeners once the deadline
    /// has passed.
    fn expire_auto_clear(&mut self, now: Instant) {
        let targets = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.auto_clear_at.is_some_and(|at| now >= at) {
                return;
            }
            state.clear();
            state.listener_targets()
        };
        self.notify_listeners(&targets);
    }

    /// Queue `onPrimaryClipChanged()` for every registered listener whose
    /// caller is still allowed to read the clipboard.
    fn notify_listeners(&mut self, targets: &[(BinderId, Option<(u32, String)>)]) {
        for (listener, owner) in targets {
            let allowed = match owner {
                Some((uid, package)) => self.read_allowed(*uid, package),
                None => true,
            };
            if allowed {
                self.pending.push(primary_clip_changed_delivery(*listener));
            }
        }
    }
}

const READ_CLIPBOARD_IN_BACKGROUND: &str = "android.permission.READ_CLIPBOARD_IN_BACKGROUND";
const DEFAULT_CLIPBOARD_TIMEOUT_MS: i64 = 3_600_000;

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
fn read_caller(data: &mut raydo_parcel::Parcel, method: &str) -> Result<String> {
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
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != "android.content.IClipboard" {
            return Ok(false);
        }
        let Some(method) = raydo_aidl::lookup(interface, code) else {
            return Ok(false);
        };
        let name = method.name.clone();
        let now = Instant::now();
        self.expire_auto_clear(now);
        let uid = raydo_parcel::calling_uid();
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
                let delay = self.auto_clear_delay();
                let targets = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.set_primary_clip(bytes, facts, source);
                    state.auto_clear_at = delay.map(|delay| now + delay);
                    state.listener_targets()
                };
                self.notify_listeners(&targets);
                crate::exception::write_no_exception(reply);
                Ok(true)
            }
            "clearPrimaryClip" => {
                let _ = read_caller(data, &name)?;
                let targets = {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let had = state.has_primary_clip();
                    state.clear();
                    if had {
                        state.listener_targets()
                    } else {
                        Vec::new()
                    }
                };
                self.notify_listeners(&targets);
                crate::exception::write_no_exception(reply);
                Ok(true)
            }
            "getPrimaryClip" => {
                let package = read_caller(data, &name)?;
                let entry = if self.read_allowed(uid, &package) {
                    let delay = self.auto_clear_delay();
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(delay) = delay {
                        if state.has_primary_clip() {
                            state.auto_clear_at = Some(now + delay);
                        }
                    }
                    state.get_primary_clip().cloned()
                } else {
                    None
                };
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
                let package = read_caller(data, &name)?;
                let facts = if self.read_allowed(uid, &package) {
                    self.state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .description()
                        .cloned()
                } else {
                    None
                };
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
        method: &raydo_aidl::MethodInfo,
        args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.content.IClipboard" {
            return Err(unsupported(interface, method));
        }
        let now = Instant::now();
        self.expire_auto_clear(now);
        let method_name = method.name.as_str();
        // The reply is the stored marshalled clip; only the runtime wire path
        // (`clipboard_java`) can emit it verbatim. Answering with a generic
        // codec here would hand the client bytes that `ClipData.CREATOR`
        // misreads, so it is a structured error.
        if method_name == "getPrimaryClip" {
            return Err(unsupported(interface, method));
        }
        let package = match method_name {
            "addPrimaryClipChangedListener" | "removePrimaryClipChangedListener" => args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            "getPrimaryClipDescription"
            | "hasPrimaryClip"
            | "hasClipboardText"
            | "getPrimaryClipSource"
            | "clearPrimaryClip" => args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        };
        let uid = raydo_parcel::calling_uid();
        let allowed = self.read_allowed(uid, &package);
        let mut clear_targets = Vec::new();
        let reply = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match method_name {
                "getPrimaryClipDescription" => {
                    let facts = if allowed {
                        state.description().cloned()
                    } else {
                        None
                    };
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
                "hasPrimaryClip" => vec![Value::Bool(allowed && state.has_primary_clip())],
                "hasClipboardText" => vec![Value::Bool(allowed && state.has_clipboard_text())],
                "getPrimaryClipSource" => {
                    let source = if allowed {
                        state.primary.as_ref().map(|e| e.source.clone())
                    } else {
                        None
                    };
                    vec![Value::Str8(source)]
                }
                "clearPrimaryClip" => {
                    let had = state.has_primary_clip();
                    state.clear();
                    if had {
                        clear_targets = state.listener_targets();
                    }
                    Vec::new()
                }
                "addPrimaryClipChangedListener" => {
                    let listener = args.first().and_then(Value::as_binder);
                    state.add_listener_with_owner(listener, uid, package);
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
            }
        };
        if !clear_targets.is_empty() {
            self.notify_listeners(&clear_targets);
        }
        let deliveries = std::mem::take(&mut self.pending);
        Ok(CallResult { reply, deliveries })
    }

    fn next_delivery_deadline(&self) -> Option<Instant> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.auto_clear_at)
    }

    fn advance_timed(&mut self, now: Instant) {
        self.expire_auto_clear(now);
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

/// The process-wide clipboard state (one clipboard per Raydo user).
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
