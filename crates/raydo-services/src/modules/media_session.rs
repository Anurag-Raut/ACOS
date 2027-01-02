//! `media.session` — app `MediaSession`s the agent can read and drive (`stub`,
//! `scripted`).
//!
//! An app that plays media creates a `MediaSession`, publishes what it is
//! playing (`setMetadata`) and how (`setPlaybackState`), and answers transport
//! commands through `MediaSession.Callback`. On a phone `MediaSessionService`
//! (system_server) sits between that app and the lock screen, the media
//! notification, a headset button or another app's `MediaController`. Raydo has
//! none of those consumers, so this module is the service half: it hands the app
//! real `ISession`/`ISessionController` binders, remembers what the app said,
//! lets the **agent** read it, and lets the agent send `play`, `pause`, `next`…
//! through the same `ISessionCallback` the platform uses, so they reach the app's
//! own `MediaSession.Callback`. **Off** is the tombstone (`media_session` →
//! structured `UNSUPPORTED_ANDROID_API`; a null binder would be an NPE out of
//! `getSystemService`).
//!
//! # What is served
//!
//! `ISessionManager` (`media_session`), image dex:
//!
//! | code | method | answer |
//! |---|---|---|
//! | 1 | `createSession(pkg, ISessionCallback, tag, Bundle, userId)` | a new `ISession` binder (+ its `ISessionController`); the callback is held with a host strong reference |
//! | 7 | `dispatchVolumeKeyEvent(pkg, opPkg, asSystem, KeyEvent, stream, musicOnly)` | volume up/down/mute key events adjust the shared `IAudioService` stream state and queue its broadcasts |
//! | 8 | `dispatchVolumeKeyEventToSessionAsSystemService(pkg, opPkg, KeyEvent, Token)` | a missing or unknown session token falls back to default stream handling on the shared audio state |
//! | 9 | `dispatchAdjustVolume(pkg, opPkg, suggestedStream, delta, flags)` | applies the delta to the suggested stream (or music for `USE_DEFAULT_STREAM_TYPE`/unknown), clamped to the stream range |
//! | 16 | `isGlobalPriorityActive()` | `false` |
//!
//! The off tombstone answers codes 7, 8 and 9 from the same shared audio state
//! without attaching the module or consuming the first-use hook; every other
//! manager transaction stays `ModuleUnavailable` while off.
//!
//! `ISession` (one node per session): `setActive`, `setFlags`, `setMetadata`
//! (decoded with the `MediaMetadata` codec; **kept as the framework's own bytes**
//! and replayed to a controller), `setPlaybackState` (the same), `setQueueTitle`
//! and `setExtras` (kept as the framework's own bytes and replayed to a
//! controller), `setQueue`/`resetQueue` (each item kept as the framework's own
//! bytes), `setRatingType`, `getController`, `destroySession`.
//! `setMediaButtonReceiver`, `setMediaButtonBroadcastReceiver`,
//! `sendEvent`, `setPlaybackToLocal/Remote` and `setCurrentVolume` are
//! accepted and listed under `ignored` in `state` — Raydo has
//! no media-key router or volume UI to give them meaning.
//! `setLaunchPendingIntent` stores the `PendingIntent`'s `IIntentSender` binder
//! with a host strong reference (`null` clears it); a non-null `PendingIntent`
//! without a sender binder is malformed.
//!
//! `ISessionController` (one node per session): `getPlaybackState`,
//! `getMetadata`, `getQueue`,
//! `getQueueTitle`, `getExtras`, `getSessionInfo`, `getLaunchPendingIntent`
//! (the stored sender binder or null), `getPackageName`, `getTag`, `getFlags`,
//! `getRatingType`, `registerCallback`/`unregisterCallback` (a registered
//! `ISessionControllerCallback` is told `onPlaybackStateChanged`,
//! `onMetadataChanged`, `onQueueChanged`, `onQueueTitleChanged`, `onExtrasChanged`,
//! `onSessionDestroyed`), and the transport methods (`play`, `pause`, `stop`,
//! `next`, `previous`, `fastForward`, `rewind`, `seekTo`, `skipToQueueItem`,
//! `prepare`, `sendCustomAction`), which a `MediaController` in any app calls
//! and which are forwarded to the session's `ISessionCallback`.
//!
//! Everything else (`getSessions`, `addSessionsListener`,
//! media key dispatch, remote sessions) answers a structured
//! `UNSUPPORTED_ANDROID_API` naming the method. `media_router` belongs to `core`
//! ([`crate::misc::MediaRouterService`]).
//!
//! # Limits that matter
//!
//! * Album art in shared memory is kept as its file descriptor and goes to a
//!   controller unchanged. A `MediaMetadata` bundle that holds a value the host
//!   cannot decode is accepted by `setMetadata` (the app must not crash), but is
//!   recorded as `unreadable` with the reason, and a controller's `getMetadata`
//!   then answers a structured error instead of an invented value.
//! * The command source is `dev.raydo.agent` (pid 0, uid 2000): the caller
//!   `MediaSession.Callback` sees through `getCurrentControllerInfo()`.
//!
//! # Control ops (`scripted` drives; `stub` only reads)
//!
//! `sessions` (read: id, package, tag, active, playback, metadata, sent
//! commands), `play`, `pause`, `stop`, `next`, `previous`, `fast_forward`,
//! `rewind`, `seek {position}`, `skip_to_item {id}`, `custom_action {action}`,
//! `reset`. Every command takes an optional `session` (id or tag); the default
//! is the active session, else the newest.

use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::exception::{write_no_exception, EX_ILLEGAL_ARGUMENT, EX_SECURITY};
use crate::host::{NodeRegistrar, PendingDelivery, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::parcelable;
use crate::refs::GuestRefs;
use crate::value::{Parcelable, Value as PV};

/// The module id.
pub const MODULE_ID: &str = "media.session";
/// `ServiceManager` name of the session manager.
pub const MANAGER_NAME: &str = "media_session";
/// `ISessionManager`.
pub const MANAGER_DESCRIPTOR: &str = "android.media.session.ISessionManager";
/// `ISession`.
pub const SESSION_DESCRIPTOR: &str = "android.media.session.ISession";
/// `ParcelableListBinder`, the receiver of `MediaSession.setQueue`.
const QUEUE_RECEIVER_DESCRIPTOR: &str = "android.media.session.ParcelableListBinder";
/// The retriever binder of a `ParceledListSlice`.
const QUEUE_RETRIEVER_DESCRIPTOR: &str = "android.content.pm.BaseParceledListSlice";
const QUEUE_ITEM_CLASS: &str = "android.media.session.MediaSession$QueueItem";
/// `IBinder.getSuggestedMaxIpcSizeBytes()`.
const MAX_SLICE_BYTES: usize = 64 * 1024;
/// `ISessionController`.
pub const CONTROLLER_DESCRIPTOR: &str = "android.media.session.ISessionController";
/// `ISessionCallback` (the app's `MediaSession.CallbackStub`).
pub const SESSION_CALLBACK_DESCRIPTOR: &str = "android.media.session.ISessionCallback";
/// `ISessionControllerCallback` (a `MediaController`'s listener).
pub const CONTROLLER_CALLBACK_DESCRIPTOR: &str = "android.media.session.ISessionControllerCallback";

/// Who the platform says sent a command the agent scripted.
const AGENT_PACKAGE: &str = "dev.raydo.agent";
const AGENT_PID: i32 = 0;
const AGENT_UID: i32 = 2000;

/// `ISessionCallback` transaction codes (image dex).
const CB_PREPARE: u32 = 4;
const CB_PLAY: u32 = 8;
const CB_SKIP_TO_TRACK: u32 = 12;
const CB_PAUSE: u32 = 13;
const CB_STOP: u32 = 14;
const CB_NEXT: u32 = 15;
const CB_PREVIOUS: u32 = 16;
const CB_FAST_FORWARD: u32 = 17;
const CB_REWIND: u32 = 18;
const CB_SEEK_TO: u32 = 19;
const CB_CUSTOM_ACTION: u32 = 22;

/// `PlaybackState.STATE_*` names.
#[must_use]
pub fn playback_state_name(state: i32) -> &'static str {
    match state {
        0 => "NONE",
        1 => "STOPPED",
        2 => "PAUSED",
        3 => "PLAYING",
        4 => "FAST_FORWARDING",
        5 => "REWINDING",
        6 => "BUFFERING",
        7 => "ERROR",
        8 => "CONNECTING",
        9 => "SKIPPING_TO_PREVIOUS",
        10 => "SKIPPING_TO_NEXT",
        11 => "SKIPPING_TO_QUEUE_ITEM",
        _ => "UNKNOWN",
    }
}

/// The bytes of a parcelable as the app wrote them, with the file descriptors in
/// them (the shared memory of an artwork `Bitmap`), so that a replay is complete.
#[derive(Debug, Clone)]
struct RawParcelable {
    bytes: Vec<u8>,
    fds: Vec<(usize, Arc<raydo_parcel::ParcelFd>)>,
}

impl RawParcelable {
    /// Keep the bytes from `start` to the current position of `data`.
    fn since(data: &mut raydo_parcel::Parcel, start: usize) -> Result<Self> {
        let end = data.data_position();
        let offsets: Vec<usize> = data
            .objects()
            .iter()
            .copied()
            .filter(|offset| (start..end).contains(offset))
            .collect();
        let mut fds = Vec::new();
        for offset in offsets {
            data.set_data_position(offset);
            let Ok(Some(raw)) = data.read_file_descriptor() else {
                continue;
            };
            if let Some(fd) = data.borrowed_file_descriptor(raw) {
                fds.push((offset - start, Arc::new(raydo_parcel::ParcelFd::dup(fd)?)));
            }
        }
        data.set_data_position(end);
        Ok(Self {
            bytes: data.marshall()[start..end].to_vec(),
            fds,
        })
    }

    fn write(&self, out: &mut raydo_parcel::Parcel) -> Result<()> {
        let mut written = 0;
        for (offset, fd) in &self.fds {
            out.write_raw_bytes(&self.bytes[written..*offset]);
            let before = out.data_position();
            out.write_file_descriptor(fd.as_fd())?;
            written = offset + (out.data_position() - before);
        }
        out.write_raw_bytes(&self.bytes[written..]);
        Ok(())
    }
}

/// One `setMetadata`/`setPlaybackState` value: the framework's own bytes (replayed
/// to a controller) and what the host could read of them.
#[derive(Debug, Clone)]
struct Stored {
    /// The parcelable payload exactly as the app's `writeToParcel` produced it;
    /// `None` when the host could not decode it (see `reason`).
    raw: Option<RawParcelable>,
    summary: Value,
    reason: Option<String>,
}

/// The play queue an app published with `MediaSession.setQueue`. Each item is the
/// `writeToParcel` bytes of a `QueueItem`, replayed to a controller unchanged.
#[derive(Debug, Clone, Default)]
struct Queue {
    items: Vec<RawParcelable>,
    titles: Vec<Value>,
    /// Why the host could not read an item; the queue then has no items.
    unreadable: Option<String>,
}

/// One live `MediaSession`.
#[derive(Debug)]
struct SessionRecord {
    id: u32,
    package: String,
    tag: String,
    user_id: i32,
    callback: u64,
    session_binder: u64,
    controller_binder: u64,
    active: bool,
    destroyed: bool,
    flags: i64,
    rating_type: i32,
    /// The `IIntentSender` binder inside the launch `PendingIntent`, if set.
    launch_pending_intent: Option<u64>,
    metadata: Option<Stored>,
    playback: Option<Stored>,
    queue: Option<Queue>,
    queue_title: Option<Stored>,
    extras: Option<Stored>,
    session_info: Option<Stored>,
    controller_callbacks: Vec<u64>,
    /// Commands delivered to the app's callback (evidence).
    commands: Vec<String>,
    /// `ISession` calls accepted without meaning (see the module docs).
    ignored: Vec<String>,
}

/// The module's state, shared by the manager and every session node.
#[derive(Debug)]
pub struct MediaState {
    sessions: Vec<SessionRecord>,
    next_id: u32,
    /// The module detached: nodes created for sessions answer "module is off".
    detached: bool,
    refs: GuestRefs,
    unsupported: Vec<String>,
}

impl MediaState {
    fn new() -> Self {
        Self {
            sessions: Vec::new(),
            next_id: 1,
            detached: false,
            refs: GuestRefs::new(),
            unsupported: Vec::new(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "sessions": self.sessions.iter().map(session_json).collect::<Vec<_>>(),
            "unsupported": self.unsupported,
        })
    }

    fn session_mut(&mut self, id: u32) -> Option<&mut SessionRecord> {
        self.sessions.iter_mut().find(|session| session.id == id)
    }

    /// Release a guest binder from the shared `GuestRefs` ledger only after no
    /// live session still references it (callbacks or launch `PendingIntent`).
    fn release_if_unused(&mut self, id: u64) {
        let still_held = self.sessions.iter().any(|session| {
            !session.destroyed
                && (session.callback == id
                    || session.launch_pending_intent == Some(id)
                    || session.controller_callbacks.contains(&id))
        });
        if !still_held {
            self.refs.release(raydo_parcel::BinderId(id));
        }
    }
}

fn session_json(session: &SessionRecord) -> Value {
    json!({
        "id": session.id,
        "package": session.package,
        "tag": session.tag,
        "user_id": session.user_id,
        "active": session.active,
        "destroyed": session.destroyed,
        "flags": session.flags,
        "rating_type": session.rating_type,
        "playback": session.playback.as_ref().map(|stored| &stored.summary),
        "metadata": session.metadata.as_ref().map(|stored| &stored.summary),
        "queue": session.queue.as_ref().map(|queue| match &queue.unreadable {
            Some(reason) => json!({"unreadable": reason}),
            None => json!({"size": queue.items.len(), "titles": queue.titles}),
        }),
        "queue_title": session.queue_title.as_ref().map(|stored| &stored.summary),
        "extras": session.extras.as_ref().map(|stored| &stored.summary),
        "session_info": session.session_info.as_ref().map(|stored| &stored.summary),
        "controller_callbacks": session.controller_callbacks.len(),
        "commands": session.commands,
        "ignored": session.ignored,
    })
}

fn lock(state: &Arc<Mutex<MediaState>>) -> MutexGuard<'_, MediaState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: detail.into(),
    }
}

fn unavailable(interface: &str) -> ServiceError {
    ServiceError::ModuleUnavailable {
        service: MANAGER_NAME.to_string(),
        interface: interface.to_string(),
        module: MODULE_ID,
        attach: "raydo_launch {services: [{id: \"media.session\", profile: \"scripted\"}]}"
            .to_string(),
    }
}

/// The package claim of an incoming `ISessionManager.createSession` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateSessionClaim {
    /// Not a well-formed `createSession` request (wrong code/token, missing
    /// callback, malformed Bundle, trailing bytes).
    Malformed,
    /// A well-formed request whose `packageName` is null or empty.
    MissingPackage,
    /// A well-formed request claiming this non-empty package.
    Package(String),
}

/// Parse and strictly validate an incoming `ISessionManager.createSession`
/// transaction on a clone, so the hook can inspect it and forward the original
/// unchanged. A well-formed request with a null or empty package is reported
/// separately from malformed wire shape.
#[must_use]
pub fn parse_create_session_claim(code: u32, data: &raydo_parcel::Parcel) -> CreateSessionClaim {
    if code != 1 {
        return CreateSessionClaim::Malformed;
    }
    let mut parcel = data.clone();
    parcel.set_data_position(0);
    if !matches!(
        parcel.peek_interface_token(),
        Ok(Some(descriptor)) if descriptor == MANAGER_DESCRIPTOR
    ) {
        return CreateSessionClaim::Malformed;
    }
    // Consume the token prefix (`peek_interface_token` leaves the position at
    // its start): strict policy, work-source uid, header, descriptor.
    for _ in 0..3 {
        if parcel.read_int32().is_err() {
            return CreateSessionClaim::Malformed;
        }
    }
    if !matches!(
        parcel.read_string16(),
        Ok(Some(descriptor)) if descriptor == MANAGER_DESCRIPTOR
    ) {
        return CreateSessionClaim::Malformed;
    }
    let package = match parcel.read_string16() {
        Ok(package) => package,
        Err(_) => return CreateSessionClaim::Malformed,
    };
    if !matches!(parcel.read_strong_binder(), Ok(Some(_))) {
        return CreateSessionClaim::Malformed;
    }
    if parcel.read_string16().is_err() {
        return CreateSessionClaim::Malformed;
    }
    match parcel.read_int32() {
        Ok(0) => {}
        Ok(1) => {
            if parcelable::read_bundle(&mut parcel).is_err() {
                return CreateSessionClaim::Malformed;
            }
        }
        _ => return CreateSessionClaim::Malformed,
    }
    if parcel.read_int32().is_err() {
        return CreateSessionClaim::Malformed;
    }
    if parcel.data_position() != parcel.data_size() {
        return CreateSessionClaim::Malformed;
    }
    match package {
        None => CreateSessionClaim::MissingPackage,
        Some(package) if package.is_empty() => CreateSessionClaim::MissingPackage,
        Some(package) => CreateSessionClaim::Package(package),
    }
}

fn security_error(message: &str) -> ServiceError {
    ServiceError::android(EX_SECURITY, message.to_string())
}

fn illegal_argument_error(message: &str) -> ServiceError {
    ServiceError::android(EX_ILLEGAL_ARGUMENT, message.to_string())
}

/// Authenticate the `createSession` `packageName` against the calling identity
/// and the PackageManager uid table. Only a caller with a positive pid and
/// either the single package registered for its uid, or user-0 root/system
/// (`app_id == 0 || app_id == 1000`) claiming a non-empty package, is accepted.
pub fn authenticate_create_session_package(
    claimed: &str,
    pms: Option<&Arc<Mutex<crate::pms::PmsState>>>,
) -> Result<()> {
    if claimed.is_empty() {
        return Err(illegal_argument_error(
            "createSession requires a non-empty packageName",
        ));
    }
    let pid = raydo_parcel::calling_pid();
    if pid <= 0 {
        return Err(security_error(
            "createSession caller has no authenticated pid",
        ));
    }
    let uid = raydo_parcel::calling_uid();
    let uid_i32 = i32::try_from(uid)
        .map_err(|_| security_error("createSession caller uid is out of range"))?;
    let user = uid_i32 / 100_000;
    let app_id = uid_i32 % 100_000;
    let trusted_user_zero = user == 0 && (app_id == 0 || app_id == 1000);
    let packages = match pms {
        Some(pms) => pms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .packages_for_uid(uid_i32),
        None => Vec::new(),
    };
    if packages.len() == 1 && packages[0] == claimed {
        return Ok(());
    }
    if trusted_user_zero {
        return Ok(());
    }
    if packages.len() > 1 {
        return Err(security_error(
            "createSession package claim is ambiguous for a shared uid",
        ));
    }
    Err(security_error(
        "createSession packageName does not belong to the calling uid",
    ))
}

// ---------------------------------------------------------------------------
// Decoding what the app published
// ---------------------------------------------------------------------------

fn ordered_values(value: &Parcelable) -> Option<&[PV]> {
    match value {
        Parcelable::Ordered { values, .. } => Some(values),
        _ => None,
    }
}

fn bundle_summary(bundle: &crate::value::Bundle) -> Value {
    let mut out = serde_json::Map::new();
    for (key, value) in &bundle.entries {
        let key = key
            .strip_prefix("android.media.metadata.")
            .unwrap_or(key)
            .to_string();
        let json = match value {
            PV::Str(Some(text)) | PV::Str8(Some(text)) => json!(text),
            PV::Int(number) => json!(number),
            PV::Long(number) => json!(number),
            PV::Bool(flag) => json!(flag),
            other => json!(format!("<{}>", value_kind(other))),
        };
        out.insert(key, json);
    }
    Value::Object(out)
}

fn value_kind(value: &PV) -> &'static str {
    match value {
        PV::Parcelable(_) | PV::TypedObject(_) | PV::NamedParcelable(_) => "parcelable",
        PV::ByteArray(_) => "bytes",
        PV::Bundle(_) => "bundle",
        _ => "value",
    }
}

/// Read one typed-object `MediaMetadata`/`PlaybackState` argument: the presence
/// word, then the parcelable payload. Returns the stored form, or `None` for a
/// null object.
fn read_typed(data: &mut raydo_parcel::Parcel, class: &str) -> Result<Option<Stored>> {
    if data.read_int32()? == 0 {
        return Ok(None);
    }
    let start = data.data_position();
    let parsed = parcelable::read_payload(class, data);
    Ok(Some(match parsed {
        Ok(parcelable) => {
            let raw = Some(RawParcelable::since(data, start)?);
            let summary = summarize(class, &parcelable);
            Stored {
                raw,
                summary,
                reason: None,
            }
        }
        Err(error) => Stored {
            raw: None,
            summary: json!({"unreadable": error.to_string()}),
            reason: Some(error.to_string()),
        },
    }))
}

/// Read a nullable AIDL `in Bundle` argument (`presence marker` then the
/// Bundle's own `writeToParcel` bytes). The bytes are kept verbatim so a
/// controller's `getExtras`/`getSessionInfo` replies with the app's own value.
fn read_optional_bundle(
    data: &mut raydo_parcel::Parcel,
    interface: &str,
    method: &str,
) -> Result<Option<Stored>> {
    let marker = data.read_int32()?;
    match marker {
        0 => Ok(None),
        1 => {
            let start = data.data_position();
            let parsed = parcelable::read_bundle(data);
            Ok(Some(match parsed {
                Ok(bundle) => Stored {
                    raw: Some(RawParcelable::since(data, start)?),
                    summary: bundle.as_ref().map_or(Value::Null, bundle_summary),
                    reason: None,
                },
                Err(error) => Stored {
                    raw: None,
                    summary: json!({"unreadable": error.to_string()}),
                    reason: Some(error.to_string()),
                },
            }))
        }
        other => Err(ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.to_string(),
            detail: format!("nullable Bundle presence marker {other}, expected 0 or 1"),
        }),
    }
}

/// Read a nullable AIDL `in CharSequence` argument (`presence marker`, then
/// `TextUtils.writeToParcel`). The inner payload bytes are kept verbatim so the
/// controller and its callbacks receive the exact value the app set.
fn read_optional_char_sequence(
    data: &mut raydo_parcel::Parcel,
    interface: &str,
    method: &str,
) -> Result<Option<Stored>> {
    let marker = data.read_int32()?;
    match marker {
        0 => Ok(None),
        1 => {
            let start = data.data_position();
            let parsed = crate::ime_wire::read_char_sequence(data);
            Ok(Some(match parsed {
                Ok(text) => Stored {
                    raw: Some(RawParcelable::since(data, start)?),
                    summary: json!(text),
                    reason: None,
                },
                Err(error) => Stored {
                    raw: None,
                    summary: json!({"unreadable": error.to_string()}),
                    reason: Some(error.to_string()),
                },
            }))
        }
        other => Err(ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.to_string(),
            detail: format!("nullable CharSequence presence marker {other}, expected 0 or 1"),
        }),
    }
}

fn summarize(class: &str, parcelable: &Parcelable) -> Value {
    let Some(values) = ordered_values(parcelable) else {
        return Value::Null;
    };
    if class == "android.media.MediaMetadata" {
        return match values.first() {
            Some(PV::Bundle(Some(bundle))) => bundle_summary(bundle),
            _ => json!({}),
        };
    }
    let int = |index: usize| match values.get(index) {
        Some(PV::Int(value)) => *value,
        _ => 0,
    };
    let long = |index: usize| match values.get(index) {
        Some(PV::Long(value)) => *value,
        _ => 0,
    };
    let state = int(0);
    json!({
        "state": playback_state_name(state),
        "state_code": state,
        "position": long(1),
        "speed": match values.get(2) {
            Some(PV::Float(speed)) => f64::from(*speed),
            _ => 0.0,
        },
        "update_time": long(3),
        "buffered_position": long(4),
        "actions": long(5),
        "active_item_id": long(7),
        "error": match values.get(8) {
            Some(PV::Str(Some(text)) | PV::Str8(Some(text))) => json!(text),
            _ => Value::Null,
        },
        "custom_actions": match values.get(6) {
            Some(PV::List(Some(items))) => items.len(),
            _ => 0,
        },
    })
}

// ---------------------------------------------------------------------------
// Deliveries
// ---------------------------------------------------------------------------

/// Who a command is attributed to in `MediaSession.getCurrentControllerInfo()`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Sender {
    /// The agent's control op (`dev.raydo.agent`, uid 2000).
    Agent,
    /// A `MediaController` in an app: the package it named in the call.
    /// `MediaSessionService` reads the caller's real pid/uid from binder; the
    /// service host does not hand a `ServiceObject` the calling identity, so
    /// both are reported as unknown (`-1`) rather than invented.
    Controller(String),
}

fn callback_delivery(
    target: u64,
    code: u32,
    method: &str,
    sender: &Sender,
    extra: impl FnOnce(&mut raydo_parcel::Parcel),
) -> Option<PendingDelivery> {
    let mut data = raydo_parcel::Parcel::new();
    data.write_interface_token(SESSION_CALLBACK_DESCRIPTOR).ok()?;
    match sender {
        Sender::Agent => {
            data.write_string16(AGENT_PACKAGE).ok()?;
            data.write_int32(AGENT_PID);
            data.write_int32(AGENT_UID);
        }
        Sender::Controller(package) => {
            data.write_string16(package).ok()?;
            data.write_int32(-1);
            data.write_int32(-1);
        }
    }
    extra(&mut data);
    Some(PendingDelivery {
        target: raydo_parcel::BinderId(target),
        interface: SESSION_CALLBACK_DESCRIPTOR.to_string(),
        code,
        method: method.to_string(),
        data,
    })
}

fn controller_callback_delivery(
    target: u64,
    code: u32,
    method: &str,
    body: impl FnOnce(&mut raydo_parcel::Parcel) -> Result<()>,
) -> Option<PendingDelivery> {
    let mut data = raydo_parcel::Parcel::new();
    data.write_interface_token(CONTROLLER_CALLBACK_DESCRIPTOR)
        .ok()?;
    body(&mut data).ok()?;
    Some(PendingDelivery {
        target: raydo_parcel::BinderId(target),
        interface: CONTROLLER_CALLBACK_DESCRIPTOR.to_string(),
        code,
        method: method.to_string(),
        data,
    })
}

/// The transport commands, shared by a `MediaController`'s `ISessionController`
/// call and the agent's control op: one table, one delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Transport {
    Prepare,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    FastForward,
    Rewind,
    SeekTo(i64),
    SkipToItem(i64),
    CustomAction,
}

impl Transport {
    fn name(self) -> &'static str {
        match self {
            Self::Prepare => "prepare",
            Self::Play => "play",
            Self::Pause => "pause",
            Self::Stop => "stop",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::FastForward => "fast_forward",
            Self::Rewind => "rewind",
            Self::SeekTo(_) => "seek",
            Self::SkipToItem(_) => "skip_to_item",
            Self::CustomAction => "custom_action",
        }
    }

    fn code(self) -> (u32, &'static str) {
        match self {
            Self::Prepare => (CB_PREPARE, "onPrepare"),
            Self::Play => (CB_PLAY, "onPlay"),
            Self::Pause => (CB_PAUSE, "onPause"),
            Self::Stop => (CB_STOP, "onStop"),
            Self::Next => (CB_NEXT, "onNext"),
            Self::Previous => (CB_PREVIOUS, "onPrevious"),
            Self::FastForward => (CB_FAST_FORWARD, "onFastForward"),
            Self::Rewind => (CB_REWIND, "onRewind"),
            Self::SeekTo(_) => (CB_SEEK_TO, "onSeekTo"),
            Self::SkipToItem(_) => (CB_SKIP_TO_TRACK, "onSkipToTrack"),
            Self::CustomAction => (CB_CUSTOM_ACTION, "onCustomAction"),
        }
    }
}

/// Record a command on `session` and build its `ISessionCallback` delivery.
fn deliver(
    session: &mut SessionRecord,
    command: Transport,
    action: &str,
    sender: &Sender,
) -> Option<PendingDelivery> {
    if session.destroyed {
        return None;
    }
    let (code, method) = command.code();
    let name = match command {
        Transport::SeekTo(position) => format!("seek {position}"),
        Transport::SkipToItem(id) => format!("skip_to_item {id}"),
        Transport::CustomAction => format!("custom_action {action}"),
        other => other.name().to_string(),
    };
    session.commands.push(match sender {
        Sender::Agent => format!("{name} (agent)"),
        Sender::Controller(package) => format!("{name} ({package})"),
    });
    let action = action.to_string();
    callback_delivery(session.callback, code, method, sender, move |data| match command {
        Transport::SeekTo(position) | Transport::SkipToItem(position) => {
            data.write_int64(position);
        }
        Transport::CustomAction => {
            let _ = data.write_string16(&action);
            data.write_int32(0); // `Bundle` extras: a null typed object
        }
        _ => {}
    })
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

const CONTROL_OPS: [ControlOp; 12] = [
    ControlOp {
        name: "sessions",
        args: "none — every session: package, tag, active, playback state, metadata, delivered commands",
    },
    ControlOp {
        name: "play",
        args: "{session?} (scripted) — ISessionCallback.onPlay reaches MediaSession.Callback.onPlay",
    },
    ControlOp {
        name: "pause",
        args: "{session?} (scripted) — onPause",
    },
    ControlOp {
        name: "stop",
        args: "{session?} (scripted) — onStop",
    },
    ControlOp {
        name: "next",
        args: "{session?} (scripted) — onSkipToNext",
    },
    ControlOp {
        name: "previous",
        args: "{session?} (scripted) — onSkipToPrevious",
    },
    ControlOp {
        name: "fast_forward",
        args: "{session?} (scripted) — onFastForward",
    },
    ControlOp {
        name: "rewind",
        args: "{session?} (scripted) — onRewind",
    },
    ControlOp {
        name: "seek",
        args: "{session?, position} (scripted) — onSeekTo(position ms)",
    },
    ControlOp {
        name: "skip_to_item",
        args: "{session?, id} (scripted) — onSkipToQueueItem(id)",
    },
    ControlOp {
        name: "custom_action",
        args: "{session?, action} (scripted) — onCustomAction(action, null)",
    },
    ControlOp {
        name: "reset",
        args: "none — clear the recorded `unsupported` calls",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "media sessions: stub (record what apps publish) / scripted (agent play, pause, next, seek reach MediaSession.Callback); volume keys adjust the shared audio stream and broadcast through IAudioService; no media-key routing or remote sessions",
        services: &[
            ServiceProvide {
                name: MANAGER_NAME,
                descriptor: MANAGER_DESCRIPTOR,
            },
        ],
        replaces: &[],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Stub, Profile::Scripted],
        budget: Budget {
            ram_mib: 1,
            startup_ms: 5,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

/// The module.
pub struct MediaSessionModule {
    profile: Profile,
    state: Option<Arc<Mutex<MediaState>>>,
}

impl MediaSessionModule {
    /// A detached module.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            state: None,
        }
    }

    /// The manifest (tests and the registry).
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for MediaSessionModule {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// The nodes
// ---------------------------------------------------------------------------

struct ManagerService {
    state: Arc<Mutex<MediaState>>,
    nodes: NodeRegistrar,
    pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
    audio: Arc<Mutex<crate::misc::AudioState>>,
}

fn lock_audio(
    state: &Arc<Mutex<crate::misc::AudioState>>,
) -> MutexGuard<'_, crate::misc::AudioState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn unsupported_detail(interface: &str, method: &str, detail: impl Into<String>) -> ServiceError {
    ServiceError::BadRequest {
        interface: interface.to_string(),
        method: method.to_string(),
        detail: detail.into(),
    }
}

struct VolumeKeyEvent {
    action: i32,
    key_code: i32,
    repeat_count: i32,
}

fn read_volume_key_event(
    data: &mut raydo_parcel::Parcel,
    interface: &str,
    method: &str,
) -> Result<Option<VolumeKeyEvent>> {
    match data.read_int32()? {
        0 => Ok(None),
        1 => {
            let token = data.read_int32()?;
            if token != 2 {
                return Err(unsupported_detail(
                    interface,
                    method,
                    format!("KeyEvent parcel token {token}, expected 2"),
                ));
            }
            let _id = data.read_int32()?;
            let _device_id = data.read_int32()?;
            let _source = data.read_int32()?;
            let _display_id = data.read_int32()?;
            let _hmac = data.read_byte_array()?;
            let action = data.read_int32()?;
            let key_code = data.read_int32()?;
            let repeat_count = data.read_int32()?;
            let _meta_state = data.read_int32()?;
            let _scan_code = data.read_int32()?;
            let _flags = data.read_int32()?;
            let _down_time = data.read_int64()?;
            let _event_time = data.read_int64()?;
            let _characters = data.read_string16()?;
            Ok(Some(VolumeKeyEvent {
                action,
                key_code,
                repeat_count,
            }))
        }
        other => Err(unsupported_detail(
            interface,
            method,
            format!("KeyEvent presence marker {other}, expected 0 or 1"),
        )),
    }
}

fn read_session_token(
    data: &mut raydo_parcel::Parcel,
    interface: &str,
    method: &str,
) -> Result<Option<raydo_parcel::BinderId>> {
    match data.read_int32()? {
        0 => Ok(None),
        1 => {
            let _uid = data.read_int32()?;
            Ok(data.read_strong_binder()?)
        }
        other => Err(unsupported_detail(
            interface,
            method,
            format!("MediaSession.Token presence marker {other}, expected 0 or 1"),
        )),
    }
}

/// Handle `ISessionManager` volume transactions (7/8/9) against the shared
/// `IAudioService` state. Returns `Ok(false)` for any other code.
pub(crate) fn dispatch_volume_transaction(
    code: u32,
    interface: &str,
    data: &mut raydo_parcel::Parcel,
    reply: &mut raydo_parcel::Parcel,
    audio: &Arc<Mutex<crate::misc::AudioState>>,
) -> Result<bool> {
    let method = match code {
        7 => "dispatchVolumeKeyEvent",
        8 => "dispatchVolumeKeyEventToSessionAsSystemService",
        9 => "dispatchAdjustVolume",
        _ => return Ok(false),
    };
    match code {
        7 => {
            let _package = data.read_string16()?;
            let _op_package = data.read_string16()?;
            let _as_system_service = data.read_bool()?;
            let event = read_volume_key_event(data, interface, method)?;
            let stream = data.read_int32()?;
            let music_only = data.read_bool()?;
            if let Some(event) = event {
                if matches!(event.key_code, 24 | 25 | 164) {
                    let mut state = lock_audio(audio);
                    state.dispatch_volume_key(
                        event.key_code,
                        event.action,
                        event.repeat_count,
                        stream,
                        music_only,
                    );
                }
            }
        }
        8 => {
            let _package = data.read_string16()?;
            let _op_package = data.read_string16()?;
            let event = read_volume_key_event(data, interface, method)?;
            let _token = read_session_token(data, interface, method)?;
            if let Some(event) = event {
                if matches!(event.key_code, 24 | 25 | 164) {
                    let mut state = lock_audio(audio);
                    state.dispatch_volume_key(
                        event.key_code,
                        event.action,
                        event.repeat_count,
                        crate::misc::USE_DEFAULT_STREAM_TYPE,
                        false,
                    );
                }
            }
        }
        9 => {
            let _package = data.read_string16()?;
            let _op_package = data.read_string16()?;
            let suggested_stream = data.read_int32()?;
            let delta = data.read_int32()?;
            let _flags = data.read_int32()?;
            let mut state = lock_audio(audio);
            state.adjust_suggested_stream_volume(suggested_stream, delta)?;
        }
        _ => return Ok(false),
    }
    write_no_exception(reply);
    Ok(true)
}

impl ServiceObject for ManagerService {
    fn drain_retained(&mut self) -> Vec<raydo_parcel::BinderId> {
        lock(&self.state).refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<raydo_parcel::BinderId> {
        lock(&self.state).refs.drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<raydo_parcel::BinderId> {
        lock(&self.state).refs.release_all()
    }

    fn drain_broadcasts(&mut self) -> Vec<crate::ams::IntentFacts> {
        lock_audio(&self.audio).drain_broadcasts()
    }

    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        lock(&self.state)
            .unsupported
            .push(format!("{interface}::{}", method.name));
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!("{MODULE_ID}: {} has no stub answer", method.name),
        })
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != MANAGER_DESCRIPTOR {
            return Ok(false);
        }
        if lock(&self.state).detached {
            return Err(unavailable(interface));
        }
        if matches!(code, 7 | 8 | 9) {
            return dispatch_volume_transaction(
                code,
                interface,
                data,
                reply,
                &self.audio,
            );
        }
        match code {
            // ISession createSession(String packageName, ISessionCallback cb,
            //                        String tag, in Bundle sessionInfo, int userId)
            1 => {
                let package = data
                    .read_string16()?
                    .ok_or_else(|| {
                        illegal_argument_error("createSession requires a non-empty packageName")
                    })?;
                authenticate_create_session_package(&package, self.pms.as_ref())?;
                let callback = data.read_strong_binder()?.ok_or_else(|| ServiceError::BadRequest {
                    interface: interface.to_string(),
                    method: "createSession".to_string(),
                    detail: "the ISessionCallback binder is null".to_string(),
                })?;
                let tag = data.read_string16()?.unwrap_or_default();
                let session_info =
                    read_optional_bundle(data, interface, "createSession")?;
                let user_id = data.read_int32().unwrap_or(0);

                let session_id = lock(&self.state).next_id;
                let session_binder = self.nodes.register(
                    SESSION_DESCRIPTOR,
                    Box::new(SessionNode {
                        state: Arc::clone(&self.state),
                        id: session_id,
                        nodes: self.nodes.clone(),
                        queued: Vec::new(),
                    }),
                );
                let controller_binder = self.nodes.register(
                    CONTROLLER_DESCRIPTOR,
                    Box::new(ControllerNode {
                        state: Arc::clone(&self.state),
                        id: session_id,
                        nodes: self.nodes.clone(),
                        queued: Vec::new(),
                    }),
                );
                {
                    let mut state = lock(&self.state);
                    state.next_id += 1;
                    state.refs.hold(callback);
                    state.sessions.push(SessionRecord {
                        id: session_id,
                        package,
                        tag,
                        user_id,
                        callback: callback.0,
                        session_binder: session_binder.0,
                        controller_binder: controller_binder.0,
                        active: false,
                        destroyed: false,
                        flags: 0,
                        rating_type: 0,
                        launch_pending_intent: None,
                        metadata: None,
                        playback: None,
                        queue: None,
                        queue_title: None,
                        extras: None,
                        session_info,
                        controller_callbacks: Vec::new(),
                        commands: Vec::new(),
                        ignored: Vec::new(),
                    });
                }
                write_no_exception(reply);
                reply.write_strong_binder(session_binder);
                Ok(true)
            }
            // boolean isGlobalPriorityActive()
            16 => {
                write_no_exception(reply);
                reply.write_int32(0);
                Ok(true)
            }
            _ => {
                let name = raydo_aidl::lookup(MANAGER_DESCRIPTOR, code)
                    .map_or_else(|| format!("code {code}"), |method| method.name.clone());
                lock(&self.state).unsupported.push(name);
                Ok(false)
            }
        }
    }
}

/// Run `f` on the node's session while the module is attached and the session is
/// live enough to answer.
fn with_session<R>(
    state: &Arc<Mutex<MediaState>>,
    id: u32,
    interface: &str,
    f: impl FnOnce(&mut SessionRecord, &mut GuestRefs) -> R,
) -> Result<R> {
    let mut guard = lock(state);
    if guard.detached {
        return Err(unavailable(interface));
    }
    let state = &mut *guard;
    let refs = &mut state.refs;
    let session = state
        .sessions
        .iter_mut()
        .find(|session| session.id == id)
        .ok_or_else(|| unavailable(interface))?;
    Ok(f(session, refs))
}

fn controller_updates(
    session: &SessionRecord,
    code: u32,
    method: &str,
    stored: Option<&Stored>,
) -> Vec<PendingDelivery> {
    let Some(raw) = stored.and_then(|stored| stored.raw.clone()) else {
        return Vec::new();
    };
    session
        .controller_callbacks
        .iter()
        .filter_map(|callback| {
            let raw = raw.clone();
            controller_callback_delivery(*callback, code, method, move |data| {
                data.write_int32(1);
                raw.write(data)
            })
        })
        .collect()
}

/// Build the controller callbacks for a raw optional value (a `CharSequence` or
/// a Bundle): `None` is the cleared value (`presence 0`); an unreadable value
/// sends nothing instead of inventing one.
fn controller_optional_updates(
    session: &SessionRecord,
    code: u32,
    method: &str,
    stored: Option<&Stored>,
) -> Vec<PendingDelivery> {
    let payload = match stored {
        None => Some(None),
        Some(Stored { raw: Some(raw), .. }) => Some(Some(raw.clone())),
        Some(Stored { raw: None, .. }) => None,
    };
    let Some(payload) = payload else {
        return Vec::new();
    };
    session
        .controller_callbacks
        .iter()
        .filter_map(|callback| {
            let payload = payload.clone();
            controller_callback_delivery(*callback, code, method, move |data| {
                match &payload {
                    None => {
                        data.write_int32(0);
                        Ok(())
                    }
                    Some(raw) => {
                        data.write_int32(1);
                        raw.write(data)
                    }
                }
            })
        })
        .collect()
}

/// Write an optional stored raw value (nullable CharSequence / Bundle /
/// ParceledListSlice payload) with its AIDL presence marker.
fn write_optional_stored_reply(
    reply: &mut raydo_parcel::Parcel,
    interface: &str,
    code: u32,
    method: &str,
    stored: Option<Stored>,
) -> Result<()> {
    match stored {
        None => {
            write_no_exception(reply);
            reply.write_int32(0);
        }
        Some(Stored { raw: Some(raw), .. }) => {
            write_no_exception(reply);
            reply.write_int32(1);
            raw.write(reply)?;
        }
        Some(Stored { reason, .. }) => {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code,
                method: format!(
                    "{MODULE_ID}: the session published a {method} value the host could not decode ({});                      it will not invent one",
                    reason.unwrap_or_default()
                ),
            })
        }
    }
    Ok(())
}

struct SessionNode {
    state: Arc<Mutex<MediaState>>,
    id: u32,
    nodes: NodeRegistrar,
    queued: Vec<PendingDelivery>,
}

impl ServiceObject for SessionNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!("{MODULE_ID}: {} has no stub answer", method.name),
        })
    }

    fn finished(&self) -> bool {
        let state = lock(&self.state);
        state.detached
            || state
                .sessions
                .iter()
                .find(|session| session.id == self.id)
                .is_none_or(|session| session.destroyed)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.queued)
    }

    fn drain_retained(&mut self) -> Vec<raydo_parcel::BinderId> {
        lock(&self.state).refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<raydo_parcel::BinderId> {
        lock(&self.state).refs.drain_released()
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != SESSION_DESCRIPTOR {
            return Ok(false);
        }
        let ignored = |name: &'static str| {
            move |session: &mut SessionRecord, _refs: &mut GuestRefs| {
                session.ignored.push(name.to_string());
            }
        };
        match code {
            // void sendEvent(String, in Bundle)
            1 => with_session(&self.state, self.id, interface, ignored("sendEvent"))?,
            // IBinder getController()
            2 => {
                let controller =
                    with_session(&self.state, self.id, interface, |session, _| {
                        session.controller_binder
                    })?;
                write_no_exception(reply);
                reply.write_strong_binder(raydo_parcel::BinderId(controller));
                return Ok(true);
            }
            // void setFlags(int)
            3 => {
                let flags = data.read_int32()?;
                with_session(&self.state, self.id, interface, |session, _| {
                    session.flags = i64::from(flags);
                })?;
            }
            // void setActive(boolean)
            4 => {
                let active = data.read_bool()?;
                with_session(&self.state, self.id, interface, |session, _| {
                    session.active = active;
                })?;
            }
            5 => with_session(
                &self.state,
                self.id,
                interface,
                ignored("setMediaButtonReceiver"),
            )?,
            6 => with_session(
                &self.state,
                self.id,
                interface,
                ignored("setMediaButtonBroadcastReceiver"),
            )?,
            7 => {
                let pending = match data.read_int32()? {
                    0 => None,
                    1 => Some(data.read_strong_binder()?.ok_or_else(|| {
                        ServiceError::BadRequest {
                            interface: interface.to_string(),
                            method: "setLaunchPendingIntent".to_string(),
                            detail: "non-null PendingIntent has a null IIntentSender binder"
                                .to_string(),
                        }
                    })?),
                    other => {
                        return Err(ServiceError::BadRequest {
                            interface: interface.to_string(),
                            method: "setLaunchPendingIntent".to_string(),
                            detail: format!(
                                "nullable PendingIntent presence marker {other}, expected 0 or 1"
                            ),
                        });
                    }
                };
                let mut guard = lock(&self.state);
                if guard.detached {
                    return Err(unavailable(interface));
                }
                let Some(session) = guard.session_mut(self.id) else {
                    return Err(unavailable(interface));
                };
                let new_id = pending.map(|id| id.0);
                let old_id = if session.launch_pending_intent != new_id {
                    let prev = session.launch_pending_intent;
                    session.launch_pending_intent = new_id;
                    prev
                } else {
                    None
                };
                if let Some(id) = pending {
                    guard.refs.hold(id);
                }
                if let Some(old) = old_id {
                    guard.release_if_unused(old);
                }
            }
            // void destroySession()
            8 => {
                let deliveries = {
                    let mut guard = lock(&self.state);
                    if guard.detached {
                        return Err(unavailable(interface));
                    }
                    let Some(session) = guard.session_mut(self.id) else {
                        return Err(unavailable(interface));
                    };
                    session.destroyed = true;
                    session.active = false;
                    let session_callback = session.callback;
                    let callbacks = std::mem::take(&mut session.controller_callbacks);
                    let pending = session.launch_pending_intent.take();
                    guard.release_if_unused(session_callback);
                    for callback in &callbacks {
                        guard.release_if_unused(*callback);
                    }
                    if let Some(pending) = pending {
                        guard.release_if_unused(pending);
                    }
                    callbacks
                        .iter()
                        .filter_map(|callback| {
                            controller_callback_delivery(
                                *callback,
                                2,
                                "onSessionDestroyed",
                                |_| Ok(()),
                            )
                        })
                        .collect::<Vec<_>>()
                };
                self.queued.extend(deliveries);
            }
            // void setMetadata(in MediaMetadata, long duration, String description)
            9 => {
                let stored = read_typed(data, "android.media.MediaMetadata")?;
                let deliveries = with_session(&self.state, self.id, interface, |session, _| {
                    session.metadata = stored.clone();
                    controller_updates(session, 4, "onMetadataChanged", stored.as_ref())
                })?;
                self.queued.extend(deliveries);
            }
            // void setPlaybackState(in PlaybackState)
            10 => {
                let stored = read_typed(data, "android.media.session.PlaybackState")?;
                let deliveries = with_session(&self.state, self.id, interface, |session, _| {
                    session.playback = stored.clone();
                    controller_updates(session, 3, "onPlaybackStateChanged", stored.as_ref())
                })?;
                self.queued.extend(deliveries);
            }
            // void resetQueue()
            11 => {
                let deliveries = with_session(&self.state, self.id, interface, |session, _| {
                    session.queue = None;
                    queue_updates(session, &self.nodes)
                })?;
                self.queued.extend(deliveries);
            }
            // IBinder getBinderForSetQueue()
            12 => {
                with_session(&self.state, self.id, interface, |_, _| ())?;
                let receiver = self.nodes.register(
                    QUEUE_RECEIVER_DESCRIPTOR,
                    Box::new(QueueReceiver {
                        state: Arc::clone(&self.state),
                        id: self.id,
                        nodes: self.nodes.clone(),
                        expected: None,
                        queue: Queue::default(),
                        done: false,
                        queued: Vec::new(),
                    }),
                );
                write_no_exception(reply);
                reply.write_strong_binder(receiver);
                return Ok(true);
            }
            // void setQueueTitle(CharSequence title)
            13 => {
                let title = read_optional_char_sequence(data, interface, "setQueueTitle")?;
                let deliveries = with_session(&self.state, self.id, interface, |session, _| {
                    session.queue_title = title.clone();
                    controller_optional_updates(session, 6, "onQueueTitleChanged", title.as_ref())
                })?;
                self.queued.extend(deliveries);
            }
            // void setExtras(in Bundle extras)
            14 => {
                let extras = read_optional_bundle(data, interface, "setExtras")?;
                let deliveries = with_session(&self.state, self.id, interface, |session, _| {
                    session.extras = extras.clone();
                    controller_optional_updates(session, 7, "onExtrasChanged", extras.as_ref())
                })?;
                self.queued.extend(deliveries);
            }
            // void setRatingType(int)
            15 => {
                let rating = data.read_int32()?;
                with_session(&self.state, self.id, interface, |session, _| {
                    session.rating_type = rating;
                })?;
            }
            16 => with_session(
                &self.state,
                self.id,
                interface,
                ignored("setPlaybackToLocal"),
            )?,
            17 => with_session(
                &self.state,
                self.id,
                interface,
                ignored("setPlaybackToRemote"),
            )?,
            18 => with_session(
                &self.state,
                self.id,
                interface,
                ignored("setCurrentVolume"),
            )?,
            _ => {
                let name = raydo_aidl::lookup(SESSION_DESCRIPTOR, code)
                    .map_or_else(|| format!("code {code}"), |method| method.name.clone());
                lock(&self.state).unsupported.push(format!("ISession::{name}"));
                return Ok(false);
            }
        }
        write_no_exception(reply);
        Ok(true)
    }
}

/// Read one `writeParcelable` of a `MediaSession.QueueItem` and return its title.
/// The caller keeps the bytes; this only finds where the item ends.
fn read_queue_item(data: &mut raydo_parcel::Parcel) -> Result<Option<String>> {
    let bad = |detail: String| ServiceError::BadRequest {
        interface: SESSION_DESCRIPTOR.to_string(),
        method: "setQueue".to_string(),
        detail,
    };
    let read_uri = |data: &mut raydo_parcel::Parcel| -> Result<()> {
        if let Some(class) = data.read_string16()? {
            if !class.starts_with("android.net.Uri$") {
                return Err(bad(format!("expected a Uri, got {class}")));
            }
            parcelable::read_payload("android.net.Uri", data)?;
        }
        Ok(())
    };
    let _media_id = data.read_string16()?;
    let title = crate::ime_wire::read_char_sequence(data)?;
    let _subtitle = crate::ime_wire::read_char_sequence(data)?;
    let _description = crate::ime_wire::read_char_sequence(data)?;
    if let Some(class) = data.read_string16()? {
        if class != parcelable::BITMAP_CLASS {
            return Err(bad(format!("expected a Bitmap, got {class}")));
        }
        parcelable::read_bitmap(data)?;
    }
    read_uri(data)?;
    parcelable::read_bundle(data)?;
    read_uri(data)?;
    data.read_int64()?;
    Ok(title)
}

/// Write a nullable `ParceledListSlice<QueueItem>`. Items after the first
/// `MAX_SLICE_BYTES` stay on the host, and the reader fetches them from the
/// retriever binder in the slice.
fn write_queue(
    out: &mut raydo_parcel::Parcel,
    queue: Option<&Queue>,
    nodes: &NodeRegistrar,
) -> Result<()> {
    let Some(queue) = queue else {
        out.write_int32(0);
        return Ok(());
    };
    out.write_int32(1);
    out.write_int32(i32::try_from(queue.items.len()).unwrap_or(i32::MAX));
    if queue.items.is_empty() {
        return Ok(());
    }
    let _ = out.write_string16(QUEUE_ITEM_CLASS);
    let next = write_queue_items(out, &queue.items, 0)?;
    if next < queue.items.len() {
        let retriever = nodes.register(
            QUEUE_RETRIEVER_DESCRIPTOR,
            Box::new(QueueRetriever {
                items: queue.items.clone(),
                done: false,
            }),
        );
        out.write_strong_binder(retriever);
    }
    Ok(())
}

/// Write items from `start` until the parcel is full, then the end mark when
/// items are left. Returns the index of the first item that was not written.
fn write_queue_items(
    out: &mut raydo_parcel::Parcel,
    items: &[RawParcelable],
    start: usize,
) -> Result<usize> {
    let mut next = start;
    while next < items.len() && out.data_size() < MAX_SLICE_BYTES {
        out.write_int32(1);
        items[next].write(out)?;
        next += 1;
    }
    if next < items.len() {
        out.write_int32(0);
    }
    Ok(next)
}

/// `onQueueChanged` for every controller of the session.
fn queue_updates(session: &SessionRecord, nodes: &NodeRegistrar) -> Vec<PendingDelivery> {
    if session
        .queue
        .as_ref()
        .is_some_and(|queue| queue.unreadable.is_some())
    {
        return Vec::new();
    }
    session
        .controller_callbacks
        .iter()
        .filter_map(|callback| {
            controller_callback_delivery(*callback, 5, "onQueueChanged", |data| {
                write_queue(data, session.queue.as_ref(), nodes)
            })
        })
        .collect()
}

/// The host half of `ParcelableListBinder`: it receives the queue in one or more
/// transactions and publishes it when the last item has arrived.
struct QueueReceiver {
    state: Arc<Mutex<MediaState>>,
    id: u32,
    nodes: NodeRegistrar,
    expected: Option<usize>,
    queue: Queue,
    done: bool,
    queued: Vec<PendingDelivery>,
}

impl QueueReceiver {
    fn receive(&mut self, data: &mut raydo_parcel::Parcel) -> Result<()> {
        let expected = match self.expected {
            Some(expected) => expected,
            None => {
                let count = usize::try_from(data.read_int32()?).unwrap_or(0);
                *self.expected.insert(count)
            }
        };
        while self.queue.items.len() < expected && data.read_int32()? != 0 {
            match data.read_string16()? {
                Some(class) if class == QUEUE_ITEM_CLASS => {}
                other => return Err(rejected(format!("a queue item has the class {other:?}"))),
            }
            let start = data.data_position();
            let title = read_queue_item(data)?;
            self.queue.items.push(RawParcelable::since(data, start)?);
            self.queue.titles.push(json!(title));
        }
        self.done = self.queue.items.len() >= expected;
        Ok(())
    }
}

impl ServiceObject for QueueReceiver {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn tokenless(&self) -> bool {
        true
    }

    fn finished(&self) -> bool {
        self.done
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.queued)
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        _reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if code != 1 {
            return Ok(false);
        }
        if self.queue.unreadable.is_some() {
            return Ok(true);
        }
        if let Err(error) = self.receive(data) {
            self.queue = Queue {
                unreadable: Some(error.to_string()),
                ..Queue::default()
            };
        }
        if self.done || self.queue.unreadable.is_some() {
            let queue = self.queue.clone();
            let deliveries = with_session(&self.state, self.id, interface, |session, _| {
                session.queue = Some(queue);
                queue_updates(session, &self.nodes)
            })?;
            self.queued.extend(deliveries);
        }
        Ok(true)
    }
}

/// The retriever of a `ParceledListSlice` that did not fit in one transaction.
struct QueueRetriever {
    items: Vec<RawParcelable>,
    done: bool,
}

impl ServiceObject for QueueRetriever {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn tokenless(&self) -> bool {
        true
    }

    fn finished(&self) -> bool {
        self.done
    }

    fn raw_transact(
        &mut self,
        _interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if code != 1 {
            return Ok(false);
        }
        let start = usize::try_from(data.read_int32()?).unwrap_or(usize::MAX);
        write_no_exception(reply);
        self.done = write_queue_items(reply, &self.items, start)? >= self.items.len();
        Ok(true)
    }
}

struct ControllerNode {
    state: Arc<Mutex<MediaState>>,
    id: u32,
    nodes: NodeRegistrar,
    queued: Vec<PendingDelivery>,
}

impl ServiceObject for ControllerNode {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: format!("{MODULE_ID}: {} has no stub answer", method.name),
        })
    }

    fn finished(&self) -> bool {
        let state = lock(&self.state);
        state.detached
            || state
                .sessions
                .iter()
                .find(|session| session.id == self.id)
                .is_none_or(|session| session.destroyed)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.queued)
    }

    fn drain_retained(&mut self) -> Vec<raydo_parcel::BinderId> {
        lock(&self.state).refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<raydo_parcel::BinderId> {
        lock(&self.state).refs.drain_released()
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut raydo_parcel::Parcel,
        reply: &mut raydo_parcel::Parcel,
    ) -> Result<bool> {
        if interface != CONTROLLER_DESCRIPTOR {
            return Ok(false);
        }
        let state = Arc::clone(&self.state);
        let id = self.id;
        // The transport methods a `MediaController` calls: the platform forwards
        // each to the session's `ISessionCallback`, with the caller's identity.
        let transport = match code {
            13 => Some(Transport::Prepare),
            17 => Some(Transport::Play),
            22 => Some(Transport::Pause),
            23 => Some(Transport::Stop),
            24 => Some(Transport::Next),
            25 => Some(Transport::Previous),
            26 => Some(Transport::FastForward),
            27 => Some(Transport::Rewind),
            _ => None,
        };
        if let Some(command) = transport {
            let sender = Sender::Controller(data.read_string16()?.unwrap_or_default());
            let delivery = with_session(&state, id, interface, |session, _| {
                deliver(session, command, "", &sender)
            })?;
            self.queued.extend(delivery);
            write_no_exception(reply);
            return Ok(true);
        }
        match code {
            // void seekTo(String packageName, long pos)
            28 => {
                let sender = Sender::Controller(data.read_string16()?.unwrap_or_default());
                let position = data.read_int64()?;
                let delivery = with_session(&state, id, interface, |session, _| {
                    deliver(session, Transport::SeekTo(position), "", &sender)
                })?;
                self.queued.extend(delivery);
            }
            // void skipToQueueItem(String packageName, long id)
            21 => {
                let sender = Sender::Controller(data.read_string16()?.unwrap_or_default());
                let item = data.read_int64()?;
                let delivery = with_session(&state, id, interface, |session, _| {
                    deliver(session, Transport::SkipToItem(item), "", &sender)
                })?;
                self.queued.extend(delivery);
            }
            // void sendCustomAction(String packageName, String action, in Bundle args)
            31 => {
                let sender = Sender::Controller(data.read_string16()?.unwrap_or_default());
                let action = data.read_string16()?.unwrap_or_default();
                let delivery = with_session(&state, id, interface, |session, _| {
                    deliver(session, Transport::CustomAction, &action, &sender)
                })?;
                self.queued.extend(delivery);
            }
            // void registerCallback(String packageName, ISessionControllerCallback cb)
            3 => {
                let _ = data.read_string16()?;
                if let Some(callback) = data.read_strong_binder()? {
                    with_session(&state, id, interface, |session, refs| {
                        if !session.controller_callbacks.contains(&callback.0) {
                            session.controller_callbacks.push(callback.0);
                        }
                        refs.hold(callback);
                    })?;
                }
            }
            // void unregisterCallback(ISessionControllerCallback cb)
            4 => {
                if let Some(callback) = data.read_strong_binder()? {
                    let mut guard = lock(&state);
                    if guard.detached {
                        return Err(unavailable(interface));
                    }
                    let Some(session) = guard.session_mut(id) else {
                        return Err(unavailable(interface));
                    };
                    session.controller_callbacks.retain(|c| *c != callback.0);
                    guard.release_if_unused(callback.0);
                }
            }
            // String getPackageName() / String getTag()
            5 | 6 => {
                let text = with_session(&state, id, interface, |session, _| {
                    if code == 5 {
                        session.package.clone()
                    } else {
                        session.tag.clone()
                    }
                })?;
                write_no_exception(reply);
                reply.write_string16_opt(Some(&text))?;
                return Ok(true);
            }
            // Bundle getSessionInfo() / Bundle getExtras()
            7 | 36 => {
                let stored = with_session(&state, id, interface, |session, _| {
                    if code == 7 {
                        session.session_info.clone()
                    } else {
                        session.extras.clone()
                    }
                })?;
                write_optional_stored_reply(
                    reply,
                    interface,
                    code,
                    if code == 7 { "getSessionInfo" } else { "getExtras" },
                    stored,
                )?;
                return Ok(true);
            }
            // PendingIntent getLaunchPendingIntent(): the stored IIntentSender
            // binder or null, in the AIDL nullable-parcelable framing.
            8 => {
                let pending = with_session(&state, id, interface, |session, _| {
                    session.launch_pending_intent
                })?;
                write_no_exception(reply);
                match pending {
                    Some(pending) => {
                        reply.write_int32(1);
                        reply.write_strong_binder(raydo_parcel::BinderId(pending));
                    }
                    None => {
                        reply.write_int32(0);
                    }
                }
                return Ok(true);
            }
            // long getFlags()
            9 => {
                let flags = with_session(&state, id, interface, |session, _| session.flags)?;
                write_no_exception(reply);
                reply.write_int64(flags);
                return Ok(true);
            }
            // MediaMetadata getMetadata() / PlaybackState getPlaybackState()
            32 | 33 => {
                let stored = with_session(&state, id, interface, |session, _| {
                    if code == 32 {
                        session.metadata.clone()
                    } else {
                        session.playback.clone()
                    }
                })?;
                match stored {
                    None => {
                        write_no_exception(reply);
                        reply.write_int32(0);
                    }
                    Some(Stored { raw: Some(raw), .. }) => {
                        write_no_exception(reply);
                        reply.write_int32(1);
                        raw.write(reply)?;
                    }
                    Some(Stored { reason, .. }) => {
                        return Err(ServiceError::UnsupportedAndroidApi {
                            interface: interface.to_string(),
                            code,
                            method: format!(
                                "{MODULE_ID}: the session published a value the host could not decode ({}); \
                                 it will not invent one",
                                reason.unwrap_or_default()
                            ),
                        })
                    }
                }
                return Ok(true);
            }
            // ParceledListSlice getQueue()
            34 => {
                let queue =
                    with_session(&state, id, interface, |session, _| session.queue.clone())?;
                if let Some(reason) = queue.as_ref().and_then(|queue| queue.unreadable.as_ref()) {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: interface.to_string(),
                        code,
                        method: format!(
                            "{MODULE_ID}: the session published a queue the host could not decode ({reason})"
                        ),
                    });
                }
                write_no_exception(reply);
                write_queue(reply, queue.as_ref(), &self.nodes)?;
                return Ok(true);
            }
            // CharSequence getQueueTitle()
            35 => {
                let stored = with_session(&state, id, interface, |session, _| {
                    session.queue_title.clone()
                })?;
                write_optional_stored_reply(reply, interface, code, "getQueueTitle", stored)?;
                return Ok(true);
            }
            // int getRatingType()
            37 => {
                let rating = with_session(&state, id, interface, |session, _| session.rating_type)?;
                write_no_exception(reply);
                reply.write_int32(rating);
                return Ok(true);
            }
            _ => {
                let name = raydo_aidl::lookup(CONTROLLER_DESCRIPTOR, code)
                    .map_or_else(|| format!("code {code}"), |method| method.name.clone());
                lock(&self.state)
                    .unsupported
                    .push(format!("ISessionController::{name}"));
                return Ok(false);
            }
        }
        write_no_exception(reply);
        Ok(true)
    }
}

// ---------------------------------------------------------------------------
// The module
// ---------------------------------------------------------------------------

impl Module for MediaSessionModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if !matches!(profile, Profile::Stub | Profile::Scripted) {
            return Err(rejected(format!(
                "{profile} is not implemented: Raydo has no media-key router or system UI, so use `stub` or `scripted`"
            )));
        }
        if !config.is_empty() {
            return Err(rejected(format!(
                "this module takes no config, got {}",
                config.to_json()
            )));
        }
        let state = Arc::new(Mutex::new(MediaState::new()));
        let pms = host.pms_state();
        let audio = host.audio_state().unwrap_or_else(|| {
            Arc::new(Mutex::new(crate::misc::AudioState::new()))
        });
        host.register_dynamic_named(
            MANAGER_NAME,
            MANAGER_DESCRIPTOR,
            Box::new(ManagerService {
                state: Arc::clone(&state),
                nodes: host.node_registrar(),
                pms,
                audio,
            }),
        );
        self.state = Some(state);
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        if let Some(state) = self.state.take() {
            let mut guard = lock(&state);
            guard.detached = true;
            for session in &mut guard.sessions {
                session.launch_pending_intent = None;
            }
        }
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        let Some(shared) = self.state.as_ref().cloned() else {
            return Err(rejected(format!(
                "module is off, so {op:?} was not applied"
            )));
        };
        let command = match op {
            "sessions" => return Ok(lock(&shared).to_json()),
            "reset" => {
                lock(&shared).unsupported.clear();
                return Ok(json!({"reset": true}));
            }
            "play" => Transport::Play,
            "pause" => Transport::Pause,
            "stop" => Transport::Stop,
            "next" => Transport::Next,
            "previous" => Transport::Previous,
            "fast_forward" => Transport::FastForward,
            "rewind" => Transport::Rewind,
            "seek" => Transport::SeekTo(
                args.get("position")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| rejected("seek needs {position: <ms>}"))?,
            ),
            "skip_to_item" => Transport::SkipToItem(
                args.get("id")
                    .and_then(Value::as_i64)
                    .ok_or_else(|| rejected("skip_to_item needs {id: <queue item id>}"))?,
            ),
            "custom_action" => Transport::CustomAction,
            other => {
                return Err(rejected(format!(
                    "unknown control op {other:?}; this module implements {}",
                    CONTROL_OPS
                        .iter()
                        .map(|op| op.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                )))
            }
        };
        if self.profile != Profile::Scripted {
            return Err(rejected(format!(
                "{op:?} sends a command to the app, and the `stub` profile only records; \
                 attach `scripted` ({{\"id\": \"{MODULE_ID}\", \"profile\": \"scripted\"}}) to drive it"
            )));
        }
        let action = match (command, args.get("action")) {
            (Transport::CustomAction, Some(Value::String(action))) if !action.is_empty() => {
                action.clone()
            }
            (Transport::CustomAction, _) => {
                return Err(rejected("custom_action needs {action: <string>}"))
            }
            _ => String::new(),
        };
        let selector = args.get("session");
        let (delivery, summary) = {
            let mut state = lock(&shared);
            let session = pick_session(&mut state, selector)?;
            let delivery = deliver(session, command, &action, &Sender::Agent);
            (delivery, session_json(session))
        };
        let Some(delivery) = delivery else {
            return Err(rejected(
                "the selected session is destroyed; there is no callback to reach",
            ));
        };
        host.queue_delivery(delivery);
        Ok(json!({
            "sent": command.name(),
            "callback": command.code().1,
            "session": summary,
        }))
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            let count = self
                .state
                .as_ref()
                .map_or(0, |state| lock(state).sessions.len());
            report.reason = Some(format!(
                "{} profile: sessions are recorded and commands are delivered to the app's MediaSession.Callback; {count} session(s) so far; volume keys and suggested-stream adjustments update the shared IAudioService state and queue its broadcasts; no media-key routing or remote sessions (UNSUPPORTED_ANDROID_API); metadata with an undecodable value is accepted but reported unreadable",
                self.profile
            ));
        }
        report
    }
}

/// The session a command targets: `session` (id or tag), else the active one,
/// else the newest live one.
fn pick_session<'a>(
    state: &'a mut MediaState,
    selector: Option<&Value>,
) -> Result<&'a mut SessionRecord> {
    let live = |session: &&mut SessionRecord| !session.destroyed;
    let index = match selector {
        None | Some(Value::Null) => {
            let sessions = &state.sessions;
            sessions
                .iter()
                .rposition(|session| !session.destroyed && session.active)
                .or_else(|| sessions.iter().rposition(|session| !session.destroyed))
        }
        Some(Value::Number(number)) => {
            let id = number.as_u64().and_then(|id| u32::try_from(id).ok());
            state
                .sessions
                .iter()
                .position(|session| Some(session.id) == id && !session.destroyed)
        }
        Some(Value::String(tag)) => state
            .sessions
            .iter()
            .rposition(|session| session.tag == *tag && !session.destroyed),
        Some(other) => {
            return Err(rejected(format!(
                "`session` must be a session id or a tag, got {other}"
            )))
        }
    };
    let _ = live;
    match index {
        Some(index) => Ok(&mut state.sessions[index]),
        None => Err(rejected(
            "no such live session: the app has not created a MediaSession (or it was released); \
             `sessions` lists what exists",
        )),
    }
}
