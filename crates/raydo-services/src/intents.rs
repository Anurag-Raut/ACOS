//! MPROC1 step 2: the intent **capture target** (the built-in share/pick receiver).
//!
//! On a device, `ACTION_SEND` / `ACTION_VIEW` / `ACTION_PICK` /
//! `ACTION_GET_CONTENT` are resolved by the package manager to some installed
//! app — the share sheet, a browser, the photo picker. A session may have no
//! such app installed (it is one APK), and the old behaviour was an
//! `UNSUPPORTED_ANDROID_API` marker from the guest's `IActivityTaskManager`
//! guard: the app's `startActivity` silently did nothing and a
//! `startActivityForResult` waited forever.
//!
//! The capture target is what the plan calls for: a receiver in the broker
//! (the Rust service layer, which already plays system_server), with **no
//! process**. The unresolved intent is recorded verbatim — action, data, MIME
//! type, categories, extras, the synthetic component the caller was told, the
//! intent flags and the request code — and `startActivity` answers
//! `START_SUCCESS` because on a phone the share sheet *would* have accepted it.
//! Nothing pretends an app handled it: every reply says `captured`.
//!
//! The agent reads the record with the session control op
//! `raydo_service_ctl {module: "intents", op: "last" || "list"}` and can script
//! the answer a picker would give
//! (`op: "result", args: {result_code, data, mime_type, extras}`), which is
//! delivered to the waiting activity as the framework's own
//! `ActivityResultItem` `ClientTransaction` (see `LaunchMain.deliverScriptedResult`).
//!
//! What is captured is deliberately small and documented: only the four
//! intent families above, only when **nothing installed matches**. Every other
//! unresolvable start stays `START_NOT_FOUND`, so a typo in an explicit
//! component never turns into a fake capture.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;

use crate::ams::{Extra, IntentFacts};
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, ServiceObject};
use crate::value::Value;

/// `ServiceManager` name of the broker (a session service, not an Android one).
pub const SERVICE_NAME: &str = "raydo.intents";

/// The AIDL-ish descriptor the broker registers under. Nothing in the guest
/// calls it: it exists so the broker is a real, listable session service like
/// every other module (`ServiceManager.getService("raydo.intents")`).
pub const DESCRIPTOR: &str = "dev.raydo.intents.IIntentBroker";

/// Package of the synthetic capture component the caller is told about.
pub const CAPTURE_PACKAGE: &str = "com.raydo.capture";

/// Class of the synthetic capture component.
pub const CAPTURE_CLASS: &str = "com.raydo.capture.Capture";

/// Storage Access Framework document open action.
pub const ACTION_OPEN_DOCUMENT: &str = "android.intent.action.OPEN_DOCUMENT";
/// Storage Access Framework document create action.
pub const ACTION_CREATE_DOCUMENT: &str = "android.intent.action.CREATE_DOCUMENT";
/// Storage Access Framework directory tree action.
pub const ACTION_OPEN_DOCUMENT_TREE: &str = "android.intent.action.OPEN_DOCUMENT_TREE";
/// Android 13+ photo picker action (`MediaStore.ACTION_PICK_IMAGES`).
pub const ACTION_PICK_IMAGES: &str = "android.provider.action.PICK_IMAGES";
/// Generic content picker action.
pub const ACTION_GET_CONTENT: &str = "android.intent.action.GET_CONTENT";
/// Legacy gallery/content pick action.
pub const ACTION_PICK: &str = "android.intent.action.PICK";
/// Chooser wrapper action (`Intent.createChooser`).
pub const ACTION_CHOOSER: &str = "android.intent.action.CHOOSER";
/// Wrapped target intent extra inside `ACTION_CHOOSER`.
pub const EXTRA_INTENT: &str = "android.intent.extra.INTENT";
/// Suggested file name / chooser title extra.
pub const EXTRA_TITLE: &str = "android.intent.extra.TITLE";
/// Optional list of acceptable MIME types on document/content pickers.
pub const EXTRA_MIME_TYPES: &str = "android.intent.extra.MIME_TYPES";

/// `Intent.FLAG_GRANT_READ_URI_PERMISSION`.
pub const FLAG_GRANT_READ_URI_PERMISSION: i32 = 0x0000_0001;
/// `Intent.FLAG_GRANT_WRITE_URI_PERMISSION`.
pub const FLAG_GRANT_WRITE_URI_PERMISSION: i32 = 0x0000_0002;
/// `Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION`.
pub const FLAG_GRANT_PERSISTABLE_URI_PERMISSION: i32 = 0x0000_0040;
/// `Intent.FLAG_GRANT_PREFIX_URI_PERMISSION`.
pub const FLAG_GRANT_PREFIX_URI_PERMISSION: i32 = 0x0000_0080;

/// True when `action` is one of Android's file/photo picker actions.
#[must_use]
pub fn is_picker_action(action: &str) -> bool {
    matches!(
        action,
        ACTION_OPEN_DOCUMENT
            | ACTION_CREATE_DOCUMENT
            | ACTION_OPEN_DOCUMENT_TREE
            | ACTION_GET_CONTENT
            | ACTION_PICK
            | ACTION_PICK_IMAGES
    )
}

/// Unwrap the target `Intent` from an `Intent.ACTION_CHOOSER` wrapper, if
/// present and decodable.
#[must_use]
pub fn unwrap_chooser(facts: &IntentFacts) -> Option<IntentFacts> {
    if facts.action.as_deref() != Some(ACTION_CHOOSER) {
        return None;
    }
    match facts.extras.get(EXTRA_INTENT)? {
        Extra::Parcelable(parcelable) => Some(IntentFacts::from_parcelable(parcelable)),
        _ => None,
    }
}

/// The component name the caller sees (`com.raydo.capture/.Capture`).
#[must_use]
pub fn capture_component() -> String {
    format!("{CAPTURE_PACKAGE}/.Capture")
}

/// How many captures one session keeps (oldest dropped first).
pub const MAX_CAPTURES: usize = 256;

/// One captured intent: what the app asked for, verbatim.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedIntent {
    /// Monotonic capture sequence (1-based, per session).
    pub seq: u64,
    /// Capture time (host wall clock, ms since the epoch).
    pub utc_ms: u64,
    /// `Intent.getAction()`.
    pub action: String,
    /// When `action` is `ACTION_CHOOSER`, the wrapped `EXTRA_INTENT`'s action.
    pub wrapped_action: Option<String>,
    /// `Intent.getDataString()` (a URI string, when present).
    pub data: Option<String>,
    /// `Intent.getType()` (the MIME type).
    pub mime_type: Option<String>,
    /// When `action` is `ACTION_CHOOSER`, the wrapped `EXTRA_INTENT`'s MIME type.
    pub wrapped_mime_type: Option<String>,
    /// `Intent.getCategories()`.
    pub categories: Vec<String>,
    /// `Intent.getExtras()`, by value; only an extra Raydo cannot deliver is
    /// recorded as present-without-value (`Extra::Present`).
    pub extras: BTreeMap<String, Extra>,
    /// The synthetic component the caller was told accepts the intent.
    pub component: String,
    /// `Intent.getFlags()`.
    pub flags: i32,
    /// The request code of `startActivityForResult` (0 when the caller did not
    /// ask for a result).
    pub request_code: i32,
    /// True when the caller passed a result target (`startActivityForResult` /
    /// `startActivityIfNeeded`), i.e. it is waiting for a result.
    pub for_result: bool,
    /// The answer scripted for this capture, when one was scripted.
    pub scripted_result: Option<ScriptedResult>,
    /// Which activity of which process made the request.
    pub origin: CaptureOrigin,
    /// The process instance that made the request has since been replaced, so
    /// no live activity can receive the answer.
    pub requester_gone: bool,
    /// The guest acknowledged an answer. Stands even when that answer's payload
    /// is no longer kept, so `scripted_result` cannot carry it.
    pub answered: bool,
}

/// The requester of a captured intent: where its result has to go.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureOrigin {
    /// The app process tag (`0` is the primary process).
    pub process_tag: u32,
    /// The requesting activity's token (`resultTo`; `0` when there is none).
    pub requester: u64,
}

/// Why a captured request can no longer be answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyRefusal {
    /// The guest already acknowledged an answer; that record stands.
    AlreadyAnswered,
    /// The requesting process instance is gone.
    RequesterGone,
}

/// A scripted answer: what the capture target "returns" to a waiting activity.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptedResult {
    /// The capture this result answers.
    pub capture_seq: u64,
    /// Which scripted answer of the session this is: the guest's
    /// acknowledgement echoes it, so an earlier answer's cannot confirm it.
    pub attempt: u64,
    /// `Activity.RESULT_OK` (-1) by default; any `Activity.RESULT_*` value.
    pub result_code: i32,
    /// The request code the result is delivered for.
    pub request_code: i32,
    /// `Intent.getAction()` of the result data (`null` = no data Intent).
    pub action: Option<String>,
    /// `Intent.getDataString()` of the result data (`content://…` for a pick).
    pub data: Option<String>,
    /// `Intent.getType()` of the result data.
    pub mime_type: Option<String>,
    /// `Intent.getFlags()` on the result data Intent (e.g. `FLAG_GRANT_READ_URI_PERMISSION`).
    pub flags: i32,
    /// String extras on the result data Intent.
    pub extras: BTreeMap<String, String>,
    /// When the launcher handed it to the guest (host wall clock, ms).
    pub delivered_utc_ms: Option<u64>,
    /// The picker registry entry minted for this attempt, dropped if the guest
    /// refuses the attempt.
    pub picker_entry: Option<u64>,
}

impl ScriptedResult {
    /// The result as reply JSON (never a claim that a file exists).
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "capture_seq": self.capture_seq,
            "result_code": self.result_code,
            "request_code": self.request_code,
            "action": self.action,
            "data": self.data,
            "mime_type": self.mime_type,
            "flags": self.flags,
            "extras": self.extras,
            "delivered": self.delivered_utc_ms.is_some(),
            "delivered_utc_ms": self.delivered_utc_ms,
        })
    }
}

impl CapturedIntent {
    /// Effective action: the wrapped target action for `ACTION_CHOOSER`, else `self.action`.
    #[must_use]
    pub fn effective_action(&self) -> &str {
        self.wrapped_action.as_deref().unwrap_or(&self.action)
    }

    /// Effective MIME type: the wrapped target MIME type for `ACTION_CHOOSER`, else `self.mime_type`.
    #[must_use]
    pub fn effective_mime_type(&self) -> Option<&str> {
        self.wrapped_mime_type
            .as_deref()
            .or(self.mime_type.as_deref())
    }

    /// True when this captured intent is a file/photo picker request.
    #[must_use]
    pub fn is_picker(&self) -> bool {
        is_picker_action(self.effective_action())
    }

    /// True when this captured intent is `ACTION_CREATE_DOCUMENT` (writable target).
    #[must_use]
    pub fn is_create_document(&self) -> bool {
        self.effective_action() == ACTION_CREATE_DOCUMENT
    }

    /// True when this captured intent is `ACTION_OPEN_DOCUMENT_TREE`.
    #[must_use]
    pub fn is_tree_document(&self) -> bool {
        self.effective_action() == ACTION_OPEN_DOCUMENT_TREE
    }

    /// Suggested filename from `EXTRA_TITLE` (e.g. `ACTION_CREATE_DOCUMENT`).
    #[must_use]
    pub fn suggested_filename(&self) -> Option<&str> {
        match self.extras.get(EXTRA_TITLE) {
            Some(Extra::String(name)) if !name.trim().is_empty() => Some(name.as_str()),
            _ => None,
        }
    }

    /// Acceptable MIME types for an HTML `<input type="file" accept="...">` hint.
    #[must_use]
    pub fn picker_accept_hint(&self) -> Option<String> {
        if let Some(Extra::Strings(list)) = self.extras.get(EXTRA_MIME_TYPES) {
            let filtered: Vec<&str> = list
                .iter()
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
                .collect();
            if !filtered.is_empty() {
                return Some(filtered.join(","));
            }
        }
        self.effective_mime_type()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    }

    /// The capture as reply JSON: exactly the payload the agent asserts on.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let extras: serde_json::Map<String, serde_json::Value> = self
            .extras
            .iter()
            .map(|(key, value)| {
                let value = match value {
                    Extra::String(text) => serde_json::json!(text),
                    Extra::Int(number) => serde_json::json!(number),
                    Extra::Long(number) => serde_json::json!(number),
                    Extra::Bool(flag) => serde_json::json!(flag),
                    // MODNOTIF3/MODBLUETOOTH: the extra kinds the modules added
                    // are rendered in the shape the Android API returns them in,
                    // never dropped from the capture.
                    Extra::Short(short) => serde_json::json!(short),
                    Extra::Strings(items) => serde_json::json!(items),
                    Extra::Ints(items) => serde_json::json!(items),
                    Extra::Bytes(bytes) => serde_json::json!(bytes),
                    Extra::ByteArrays(items) => serde_json::json!(items),
                    Extra::Bundle(nested) => serde_json::json!({
                        "bundle": nested
                            .entries
                            .iter()
                            .map(|(k, v)| (k.clone(), serde_json::json!(format!("{v:?}"))))
                            .collect::<serde_json::Map<String, serde_json::Value>>()
                    }),
                    Extra::Parcelable(parcelable) => {
                        serde_json::json!({"parcelable": format!("{parcelable:?}")})
                    }
                    Extra::Dynamic(value) => {
                        serde_json::json!({"value": format!("{value:?}")})
                    }
                    Extra::Present => serde_json::json!({"present": true}),
                };
                (key.clone(), value)
            })
            .collect();
        let mut obj = serde_json::json!({
            "seq": self.seq,
            "utc_ms": self.utc_ms,
            "action": self.action,
            "data": self.data,
            "mime_type": self.mime_type,
            "categories": self.categories,
            "extras": extras,
            "component": self.component,
            "process_tag": self.origin.process_tag,
            "flags": self.flags,
            "request_code": self.request_code,
            "for_result": self.for_result,
            "is_picker": self.is_picker(),
            "handled_by": "captured",
            "scripted_result": self.scripted_result.as_ref().map(ScriptedResult::to_json),
        });
        if let Some(map) = obj.as_object_mut() {
            if let Some(ref wrapped) = self.wrapped_action {
                map.insert("wrapped_action".into(), serde_json::json!(wrapped));
            }
            if let Some(ref wrapped_mime) = self.wrapped_mime_type {
                map.insert("wrapped_mime_type".into(), serde_json::json!(wrapped_mime));
            }
        }
        obj
    }
}

/// Is this intent one the capture target stands in for?
///
/// Only the documented families, and only an implicit intent (an explicit
/// component that failed to resolve is the app's own bug and stays
/// `START_NOT_FOUND`):
///
/// | action | condition |
/// |---|---|
/// | `SEND` / `SEND_MULTIPLE` | empty, `text/*`, `image/*` or `*/*` type |
/// | `VIEW` | an `http`/`https` data URI, or an `image/*` `content`/`file` URI |
/// | `OPEN_DOCUMENT` / `CREATE_DOCUMENT` | always (SAF document picker) |
/// | `PICK` / `GET_CONTENT` | a MIME type, `EXTRA_MIME_TYPES`, or data URI |
/// | `CHOOSER` | when the wrapped `EXTRA_INTENT` is capture-eligible |
///
/// Everything else is not captured. Returning `false` leaves the caller's
/// `START_NOT_FOUND`, so nothing is ever invented for an unknown action.
#[must_use]
pub fn capture_eligible(facts: &IntentFacts) -> bool {
    if facts.component.is_some() {
        return false;
    }
    let action = facts.action.as_deref().unwrap_or_default();
    let mime = facts.mime_type.as_deref().unwrap_or_default();
    match action {
        "android.intent.action.SEND" | "android.intent.action.SEND_MULTIPLE" => {
            mime.is_empty()
                || mime.starts_with("text/")
                || mime.starts_with("image/")
                || mime == "*/*"
        }
        "android.intent.action.VIEW" => match facts.data.as_deref() {
            Some(uri) => {
                uri.starts_with("http://")
                    || uri.starts_with("https://")
                    || (facts
                        .mime_type
                        .as_deref()
                        .is_some_and(|mime| mime.starts_with("image/"))
                        && (uri.starts_with("content://") || uri.starts_with("file://")))
            }
            None => false,
        },
        ACTION_OPEN_DOCUMENT
        | ACTION_CREATE_DOCUMENT
        | ACTION_OPEN_DOCUMENT_TREE
        | ACTION_PICK_IMAGES => true,
        ACTION_PICK | ACTION_GET_CONTENT => {
            !mime.is_empty()
                || facts.data.is_some()
                || facts.extras.contains_key(EXTRA_MIME_TYPES)
        }
        ACTION_CHOOSER => unwrap_chooser(facts).is_some_and(|inner| capture_eligible(&inner)),
        _ => false,
    }
}

/// The session's capture state (one per `ServiceHost`, shared by ATMS and the
/// broker service so `startActivity` can capture without a second table).
#[derive(Debug, Default)]
pub struct IntentState {
    captures: VecDeque<CapturedIntent>,
    next_seq: u64,
    next_attempt: u64,
    /// Unacknowledged answers that a later one replaced, oldest first: the app
    /// may turn out to have received one (see [`IntentState::mark_already_delivered`]).
    replaced: VecDeque<ScriptedResult>,
}

/// How many replaced answers are kept.
const MAX_REPLACED_RESULTS: usize = 256;

impl IntentState {
    /// Empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// [`Self::capture_from`] for the primary process with no requesting
    /// activity.
    pub fn capture(
        &mut self,
        facts: &IntentFacts,
        flags: i32,
        request_code: i32,
        for_result: bool,
        utc_ms: u64,
    ) -> Option<CapturedIntent> {
        self.capture_from(
            CaptureOrigin::default(),
            facts,
            flags,
            request_code,
            for_result,
            utc_ms,
        )
    }

    /// Record one captured intent and return it. `None` when the intent is not
    /// one the capture target stands in for (see [`capture_eligible`]).
    pub fn capture_from(
        &mut self,
        origin: CaptureOrigin,
        facts: &IntentFacts,
        flags: i32,
        request_code: i32,
        for_result: bool,
        utc_ms: u64,
    ) -> Option<CapturedIntent> {
        if !capture_eligible(facts) {
            return None;
        }
        let wrapped = unwrap_chooser(facts);
        let wrapped_action = wrapped.as_ref().and_then(|w| w.action.clone());
        let wrapped_mime_type = wrapped.as_ref().and_then(|w| w.mime_type.clone());
        let mut extras = facts.extras.clone();
        if let Some(inner) = wrapped.as_ref() {
            // `Intent.createChooser` puts the dialog title in the outer
            // `EXTRA_TITLE`; for a picker the inner one is the suggested file
            // name, so it wins.
            let inner_is_picker = inner.action.as_deref().is_some_and(is_picker_action);
            for key in [EXTRA_TITLE, EXTRA_MIME_TYPES] {
                if (inner_is_picker && key == EXTRA_TITLE) || !extras.contains_key(key) {
                    if let Some(val) = inner.extras.get(key) {
                        extras.insert(key.to_string(), val.clone());
                    }
                }
            }
        }
        self.next_seq += 1;
        let record = CapturedIntent {
            seq: self.next_seq,
            utc_ms,
            action: facts.action.clone().unwrap_or_default(),
            wrapped_action,
            data: facts.data.clone(),
            mime_type: facts.mime_type.clone(),
            wrapped_mime_type,
            categories: facts.categories.clone(),
            extras,
            component: capture_component(),
            flags,
            request_code,
            for_result,
            scripted_result: None,
            origin,
            requester_gone: false,
            answered: false,
        };
        if self.captures.len() >= MAX_CAPTURES {
            self.captures.pop_front();
        }
        self.captures.push_back(record.clone());
        Some(record)
    }

    /// Process `tag` is about to be started again: whatever its earlier
    /// instances requested has no activity left to receive an answer.
    pub fn orphan_process(&mut self, tag: u32) {
        for capture in &mut self.captures {
            if capture.origin.process_tag == tag {
                capture.requester_gone = true;
            }
        }
    }

    /// Whether the answer to capture `seq` can still reach its requester.
    /// An unknown `seq` is not refused here: scripting it reports that.
    pub fn reply_refusal(&self, seq: u64) -> Option<ReplyRefusal> {
        let target = self.by_seq(seq)?;
        if target.answered {
            return Some(ReplyRefusal::AlreadyAnswered);
        }
        target.requester_gone.then_some(ReplyRefusal::RequesterGone)
    }

    /// The newest capture.
    #[must_use]
    pub fn last(&self) -> Option<&CapturedIntent> {
        self.captures.back()
    }

    /// Look up a capture by sequence number.
    #[must_use]
    pub fn by_seq(&self, seq: u64) -> Option<&CapturedIntent> {
        self.captures.iter().find(|c| c.seq == seq)
    }

    /// The newest captured picker intent, if any.
    #[must_use]
    pub fn last_picker(&self) -> Option<&CapturedIntent> {
        self.captures.iter().rev().find(|c| c.is_picker())
    }

    /// The picker request a file answer goes to: capture `seq`, else the newest
    /// picker. Any other kind of capture is refused with the reason.
    pub fn picker_target(
        &self,
        seq: Option<u64>,
    ) -> std::result::Result<&CapturedIntent, String> {
        let Some(seq) = seq else {
            return self
                .last_picker()
                .ok_or_else(|| "no captured picker intent to answer".to_string());
        };
        let target = self
            .by_seq(seq)
            .ok_or_else(|| format!("no captured intent with seq {seq}"))?;
        if !target.is_picker() {
            return Err(format!(
                "capture {seq} is {}, not a file picker request; answer it with `result`",
                target.effective_action()
            ));
        }
        Ok(target)
    }

    /// Every capture, oldest first.
    #[must_use]
    pub fn list(&self) -> Vec<&CapturedIntent> {
        self.captures.iter().collect()
    }

    /// Drop every capture. Returns how many were dropped.
    pub fn clear(&mut self) -> usize {
        let n = self.captures.len();
        self.captures.clear();
        n
    }

    /// Script the answer for one capture (the newest by default).
    ///
    /// `result_code` defaults to `Activity.RESULT_OK` (-1) and `request_code` to
    /// the capture's own request code; `data` defaults to `None` (a result
    /// without data, which is what a cancel-like answer looks like).
    pub fn script_result(
        &mut self,
        capture_seq: Option<u64>,
        result_code: Option<i32>,
        data: Option<String>,
        mime_type: Option<String>,
        action: Option<String>,
        extras: BTreeMap<String, String>,
    ) -> Result<ScriptedResult> {
        self.script_result_with_flags(
            capture_seq,
            result_code,
            data,
            mime_type,
            action,
            0,
            extras,
        )
    }

    /// Like [`Self::script_result`], with explicit Intent flags (e.g.
    /// [`FLAG_GRANT_READ_URI_PERMISSION`] for picker `content://` results).
    #[allow(clippy::too_many_arguments)]
    pub fn script_result_with_flags(
        &mut self,
        capture_seq: Option<u64>,
        result_code: Option<i32>,
        data: Option<String>,
        mime_type: Option<String>,
        action: Option<String>,
        flags: i32,
        extras: BTreeMap<String, String>,
    ) -> Result<ScriptedResult> {
        let seq = capture_seq.or_else(|| self.captures.back().map(|c| c.seq));
        let Some(seq) = seq else {
            return Err(ServiceError::BadRequest {
                interface: DESCRIPTOR.into(),
                method: "result".into(),
                detail: "no captured intent to script a result for".into(),
            });
        };
        let Some(capture) = self.captures.iter_mut().find(|c| c.seq == seq) else {
            return Err(ServiceError::BadRequest {
                interface: DESCRIPTOR.into(),
                method: "result".into(),
                detail: format!("no captured intent with seq {seq}"),
            });
        };
        self.next_attempt += 1;
        let result = ScriptedResult {
            capture_seq: seq,
            attempt: self.next_attempt,
            result_code: result_code.unwrap_or(-1),
            request_code: capture.request_code,
            action,
            data,
            mime_type,
            flags,
            extras,
            delivered_utc_ms: None,
            picker_entry: None,
        };
        if let Some(previous) = capture.scripted_result.replace(result.clone()) {
            if previous.delivered_utc_ms.is_none() {
                if self.replaced.len() >= MAX_REPLACED_RESULTS {
                    self.replaced.pop_front();
                }
                self.replaced.push_back(previous);
            }
        }
        Ok(result)
    }

    /// Record that picker entry `entry` was registered for answer `attempt`,
    /// the current answer of capture `seq`.
    pub fn bind_picker_entry(&mut self, seq: u64, attempt: u64, entry: u64) {
        if let Some(result) = self
            .captures
            .iter_mut()
            .find(|c| c.seq == seq)
            .and_then(|c| c.scripted_result.as_mut())
            .filter(|r| r.attempt == attempt)
        {
            result.picker_entry = Some(entry);
        }
    }

    /// The scripted result for `seq` that has not been delivered to the guest.
    #[must_use]
    pub fn undelivered_result(&self, seq: u64) -> Option<&ScriptedResult> {
        self.captures
            .iter()
            .find(|c| c.seq == seq)
            .and_then(|c| c.scripted_result.as_ref())
            .filter(|r| r.delivered_utc_ms.is_none())
    }

    /// Mark `seq`'s scripted result delivered at `utc_ms`.
    pub fn mark_delivered(&mut self, seq: u64, utc_ms: u64) -> bool {
        if let Some(capture) = self.captures.iter_mut().find(|c| c.seq == seq) {
            if let Some(result) = capture.scripted_result.as_mut() {
                result.delivered_utc_ms = Some(utc_ms);
                capture.answered = true;
                return true;
            }
        }
        false
    }

    /// The guest reports that the app had already received answer `attempt` of
    /// capture `seq`, so no other answer to it was delivered. The received one
    /// becomes the capture's record again; if it is no longer kept, the capture
    /// records no answer rather than an undelivered one, and stays answered.
    /// Returns the picker entries of the answers that were never delivered.
    #[must_use]
    pub fn mark_already_delivered(&mut self, seq: u64, attempt: u64, utc_ms: u64) -> Vec<u64> {
        let Some(capture) = self.captures.iter_mut().find(|c| c.seq == seq) else {
            return Vec::new();
        };
        capture.answered = true;
        let (replaced, others): (VecDeque<_>, VecDeque<_>) = std::mem::take(&mut self.replaced)
            .into_iter()
            .partition(|r| r.capture_seq == seq);
        self.replaced = others;
        let current = capture.scripted_result.take();
        let mut refused = Vec::new();
        for mut result in current.into_iter().chain(replaced) {
            if result.attempt == attempt {
                result.mark_delivered(utc_ms);
                capture.scripted_result = Some(result);
            } else {
                refused.extend(result.picker_entry);
            }
        }
        refused
    }

    /// The newest capture that is still waiting for a scripted result.
    #[must_use]
    pub fn last_pending_result(&self) -> Option<&ScriptedResult> {
        self.captures
            .iter()
            .rev()
            .filter_map(|c| c.scripted_result.as_ref())
            .find(|r| r.delivered_utc_ms.is_none())
    }
}

impl ScriptedResult {
    /// Mark this result delivered (used by the launcher once the guest acked).
    pub fn mark_delivered(&mut self, utc_ms: u64) {
        self.delivered_utc_ms = Some(utc_ms);
    }
}

/// The broker service object.
///
/// It owns the shared state and answers nothing over binder: an app cannot
/// talk to the capture target (it has no process and no API surface). The
/// agent reads and scripts it through the session control op, which calls the
/// Rust methods below — that is what keeps "captured" an observation, never an
/// app-visible fake app.
pub struct IntentBrokerService {
    state: Arc<Mutex<IntentState>>,
}

impl IntentBrokerService {
    /// New broker over `state`.
    #[must_use]
    pub fn new(state: Arc<Mutex<IntentState>>) -> Self {
        Self { state }
    }

    /// The shared capture state.
    #[must_use]
    pub fn state(&self) -> &Arc<Mutex<IntentState>> {
        &self.state
    }
}

impl ServiceObject for IntentBrokerService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        // No AIDL surface: `descriptor` has no generated table, and no guest
        // code calls it. A transaction that reaches here is a structured
        // unsupported answer, never a fabricated success.
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }
}

/// The host wall clock in ms since the epoch (the capture/result timestamps).
#[must_use]
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// A `Parcel`-free helper for tests: the reply value of `op: "last"`.
#[must_use]
pub fn last_reply(state: &IntentState) -> serde_json::Value {
    match state.last() {
        Some(capture) => capture.to_json(),
        None => serde_json::Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send_text() -> IntentFacts {
        let mut extras = BTreeMap::new();
        extras.insert(
            "android.intent.extra.TEXT".to_string(),
            Extra::String("hello".into()),
        );
        IntentFacts {
            action: Some("android.intent.action.SEND".into()),
            mime_type: Some("text/plain".into()),
            extras,
            ..IntentFacts::default()
        }
    }

    #[test]
    fn a_share_is_captured_with_its_payload_and_reported_as_captured() {
        let mut state = IntentState::new();
        let captured = state
            .capture(&send_text(), 0x1000_0000, 0, false, 42)
            .expect("a SEND text/plain is capture-eligible");
        assert_eq!(captured.action, "android.intent.action.SEND");
        assert_eq!(captured.mime_type.as_deref(), Some("text/plain"));
        assert_eq!(captured.component, "com.raydo.capture/.Capture");
        assert_eq!(captured.flags, 0x1000_0000);
        assert_eq!(
            captured.extras.get("android.intent.extra.TEXT"),
            Some(&Extra::String("hello".into()))
        );
        let json = captured.to_json();
        assert_eq!(json["handled_by"], "captured");
        assert_eq!(state.last().map(|c| c.seq), Some(1));
    }

    #[test]
    fn a_view_https_is_captured_but_a_typo_component_is_not() {
        let mut state = IntentState::new();
        let view = IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some("https://example.com/x".into()),
            ..IntentFacts::default()
        };
        assert!(state.capture(&view, 0, 0, false, 1).is_some());
        // An explicit component that failed to resolve is the app's bug: never
        // captured (the caller must see START_NOT_FOUND).
        let explicit = IntentFacts::explicit("dev.raydo.nope", "dev.raydo.nope.Main");
        assert!(state.capture(&explicit, 0, 0, false, 2).is_none());
        // An unknown action is not a share/pick/view: never captured.
        let unknown = IntentFacts {
            action: Some("dev.raydo.FROBNICATE".into()),
            ..IntentFacts::default()
        };
        assert!(state.capture(&unknown, 0, 0, false, 3).is_none());
    }

    #[test]
    fn a_view_of_an_image_uri_is_captured_but_a_text_uri_is_not() {
        let mut state = IntentState::new();
        let image = IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some("file:///sdcard/meow.jpg".into()),
            mime_type: Some("image/jpeg".into()),
            ..IntentFacts::default()
        };
        assert!(state.capture(&image, 0, 0, false, 1).is_some());
        let text = IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some("file:///sdcard/notes.txt".into()),
            mime_type: Some("text/plain".into()),
            ..IntentFacts::default()
        };
        assert!(state.capture(&text, 0, 0, false, 2).is_none());
    }

    #[test]
    fn a_scripted_pick_result_round_trips_and_is_delivered_once() {
        let mut state = IntentState::new();
        let captured = state
            .capture(
                &IntentFacts {
                    action: Some("android.intent.action.GET_CONTENT".into()),
                    mime_type: Some("image/*".into()),
                    ..IntentFacts::default()
                },
                0,
                7,
                true,
                10,
            )
            .expect("a picker intent is capture-eligible");
        assert!(captured.for_result);
        let result = state
            .script_result(
                None,
                None,
                Some("content://com.raydo.capture.images/pick.png".into()),
                Some("image/png".into()),
                Some("android.intent.action.SEND".into()),
                BTreeMap::new(),
            )
            .expect("scripting a result for the capture succeeds");
        assert_eq!(result.result_code, -1, "RESULT_OK by default");
        assert_eq!(result.request_code, 7, "the capture's own request code");
        assert!(state.undelivered_result(captured.seq).is_some());
        assert!(state.mark_delivered(captured.seq, 99));
        assert!(state.undelivered_result(captured.seq).is_none());
        assert!(state.last_pending_result().is_none());
        let json = state.last().expect("capture").to_json();
        assert_eq!(json["scripted_result"]["delivered"], true);
        assert_eq!(
            json["scripted_result"]["data"],
            "content://com.raydo.capture.images/pick.png"
        );
    }

    #[test]
    fn photo_picker_and_tree_picker_are_captured() {
        let mut state = IntentState::new();
        let pick_images = IntentFacts {
            action: Some(ACTION_PICK_IMAGES.into()),
            mime_type: Some("image/*".into()),
            ..IntentFacts::default()
        };
        let captured = state
            .capture(&pick_images, 0, 5, true, 20)
            .expect("PICK_IMAGES is capture-eligible");
        assert!(captured.is_picker());
        assert_eq!(captured.picker_accept_hint().as_deref(), Some("image/*"));
        let tree = IntentFacts {
            action: Some(ACTION_OPEN_DOCUMENT_TREE.into()),
            ..IntentFacts::default()
        };
        let captured = state
            .capture(&tree, 0, 6, true, 21)
            .expect("OPEN_DOCUMENT_TREE is capture-eligible");
        assert!(captured.is_picker());
        assert!(captured.is_tree_document());
    }

    #[test]
    fn scripting_without_a_capture_is_a_structured_error() {
        let mut state = IntentState::new();
        let err = state
            .script_result(None, None, None, None, None, BTreeMap::new())
            .expect_err("nothing captured yet");
        assert!(matches!(err, ServiceError::BadRequest { .. }));
    }
}
