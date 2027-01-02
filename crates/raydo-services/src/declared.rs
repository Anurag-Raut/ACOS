//! The **declared** service set: interfaces an app can reach through
//! `ServiceManager` that the measured hello-views trace never calls.
//!
//! These exist because the launch trace is not the whole surface: the reference
//! apps only exercise the calls they make. Everything here is still answered
//! from the *mechanically decoded* `raydo-aidl` tables (see
//! `raydo_aidl::generate::DECLARED_INTERFACES`), never from a hand-typed code
//! table, and every unimplemented transaction is a structured
//! [`ServiceError::UnsupportedAndroidApi`] — no default success.
//!
//! Reply values:
//!
//! * `IAppOpsService.checkOperation` / `checkOperationRaw` /
//!   `checkAudioOperation` → `MODE_ALLOWED` (0) when the caller's live
//!   [`crate::permissions::PermissionStore`] grants the op's API-34 permission,
//!   `MODE_ERRORED` (2) when it does not, and `MODE_IGNORED` (1) for ops whose
//!   AOSP default mode is ignored. Switched ops (41/42 → coarse location,
//!   and the other API-34 switches) use their switch op's permission. The
//!   caller may only query its own uid, or any uid with
//!   `UPDATE_APP_OPS_STATS`, and the package must belong to that uid.
//! * `IAppOpsService.shouldCollectNotes` → the pinned Android 14 r75 policy
//!   over API-34 permission metadata. It is independent of grants and never
//!   implies asynchronous note collection or callback delivery.
//! * `IAppOpsService.noteOperation` / `startOperation` use the same checks and
//!   return `android.app.SyncNotedAppOp` with the resolved mode. A denied call
//!   does not grant anything; an allowed `startOperation` is tracked by owner
//!   and binder token until a matching `finishOperation`.
//! * `IAppOpsService.noteProxyOperation` / `startProxyOperation` /
//!   `finishProxyOperation` accept a one-hop `AttributionSource` chain, validate
//!   the proxy caller with the Android 14 r75 `verifyIncomingProxyUid` rules,
//!   reject unsupported chains and untrusted skip requests, and resolve both
//!   proxy and proxied grant modes. Allowed starts track both actors and are
//!   removed by a matching finish; a rejected start tracks neither actor.
//! * `IAppOpsService.startWatchingMode` / `startWatchingModeWithFlags` /
//!   `stopWatchingMode` keep strong references to the callback binders, and
//!   `setMode`/`setUidMode` deliver `IAppOpsCallback.opChanged` to matching
//!   watchers. History and active-watching calls stay rejected with
//!   [`ServiceError::UnsupportedAndroidApi`].
//! * `IPermissionManager.getPermissionFlags` → 0, `shouldShowRequestPermission-
//!   Rationale` → false, and the runtime-permission mutators are **recorded**
//!   no-ops (they would change system state on Android, so they are reported as
//!   [`ServiceError::UnsupportedAndroidApi`] instead).
//! * `IUserManager` → the single Raydo user (`id = 0`, `UserHandle.USER_SYSTEM`,
//!   name `Raydo`). It is a real state machine: create/remove/rename are
//!   `UnsupportedAndroidApi`, not silent successes.
//! * `INotificationManager` → notifications are **not displayed** (there is no
//!   status bar). `enqueue*`/`cancel*` are recorded and report
//!   `UnsupportedAndroidApi`; the read-only queries answer "nothing enabled".
//! * `IStatusBarService` → minimal: panel/icon/session transactions are
//!   recorded no-ops, everything else is unsupported.
//! * `IConnectivityManager` lives in [`crate::connectivity`] (NET1): the
//!   default-network state machine and the `NetworkCallback` protocol.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::binder::BinderId;
use raydo_parcel::Parcel;

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceObject};
use crate::value::Value;

const OP_LEGACY_STORAGE: i32 = 87;
const OP_MANAGE_EXTERNAL_STORAGE: i32 = 92;
/// `AppOpsManager.MODE_ALLOWED`.
pub const MODE_ALLOWED: i32 = 0;
/// `AppOpsManager.MODE_IGNORED`.
pub const MODE_IGNORED: i32 = 1;
/// `AppOpsManager.MODE_ERRORED`.
pub const MODE_ERRORED: i32 = 2;
/// `AppOpsManager.MODE_DEFAULT`.
pub const MODE_DEFAULT: i32 = 3;
/// `AppOpsManager.MODE_FOREGROUND`.
pub const MODE_FOREGROUND: i32 = 4;

/// `PackageManager.PERMISSION_GRANTED`.
pub const PERMISSION_GRANTED: i32 = 0;
/// `PackageManager.PERMISSION_DENIED`.
pub const PERMISSION_DENIED: i32 = -1;

/// The Raydo user id (`UserHandle.USER_SYSTEM`).
pub const USER_SYSTEM: i32 = 0;

fn unsupported(interface: &str, method: &MethodInfo) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: interface.to_string(),
        code: method.code,
        method: method.name.clone(),
    }
}

fn int_arg(args: &[Value], i: usize) -> i32 {
    args.get(i).and_then(Value::as_int).unwrap_or(0)
}

fn str_arg(args: &[Value], i: usize) -> String {
    args.get(i)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn direct_bad_arg(
    interface: &str,
    method: &MethodInfo,
    index: usize,
    expected: &str,
    actual: Option<&Value>,
) -> ServiceError {
    let actual = actual.map_or_else(|| "missing".to_string(), |value| format!("{value:?}"));
    ServiceError::BadRequest {
        interface: interface.to_string(),
        method: method.name.clone(),
        detail: format!("argument {index} expects {expected}, got {actual}"),
    }
}

fn direct_int_arg(
    args: &[Value],
    index: usize,
    interface: &str,
    method: &MethodInfo,
) -> Result<i32> {
    match args.get(index) {
        Some(Value::Int(value)) => Ok(*value),
        other => Err(direct_bad_arg(interface, method, index, "int", other)),
    }
}

fn direct_nullable_str_arg(
    args: &[Value],
    index: usize,
    interface: &str,
    method: &MethodInfo,
) -> Result<Option<String>> {
    match args.get(index) {
        Some(Value::Str(value)) | Some(Value::Str8(value)) => Ok(value.clone()),
        other => Err(direct_bad_arg(interface, method, index, "string", other)),
    }
}

fn direct_token_arg(
    args: &[Value],
    index: usize,
    interface: &str,
    method: &MethodInfo,
) -> Result<BinderId> {
    match args.get(index) {
        Some(Value::Binder(Some(token))) if !token.is_null() => Ok(*token),
        other => Err(direct_bad_arg(interface, method, index, "binder token", other)),
    }
}

fn direct_bool_arg(
    args: &[Value],
    index: usize,
    interface: &str,
    method: &MethodInfo,
) -> Result<bool> {
    match args.get(index) {
        Some(Value::Bool(value)) => Ok(*value),
        other => Err(direct_bad_arg(interface, method, index, "bool", other)),
    }
}

fn direct_attribution_source_arg(
    args: &[Value],
    index: usize,
    interface: &str,
    method: &MethodInfo,
) -> Result<crate::parcelable::AttributionSourceData> {
    let value = args.get(index).ok_or_else(|| {
        direct_bad_arg(interface, method, index, "AttributionSource", None)
    })?;
    if !matches!(
        value,
        Value::TypedObject(_) | Value::Parcelable(_) | Value::NamedParcelable(_)
    ) {
        return Err(direct_bad_arg(
            interface,
            method,
            index,
            "AttributionSource",
            Some(value),
        ));
    }
    crate::parcelable::attribution_source_data(value).map_err(|detail| {
        ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.name.clone(),
            detail: format!("argument {index}: {detail}"),
        }
    })
}

/// Read an AIDL nullable `CharSequence` argument.
///
/// The wire shape (see `raydo_aidl::decode`) is `Cond { marker: I32, ops:
/// [Cond { marker: I32, ops: [Str8] }] }`: the outer marker is AIDL's
/// presence flag, the inner one is `TextUtils.writeToParcel`'s "not Spanned"
/// flag. Only a plain (non-Spanned) value is modelled; a Spanned payload comes
/// back with the inner marker false and is reported as absent rather than
/// guessed at.
pub(crate) fn char_sequence_arg(args: &[Value], i: usize) -> Option<String> {
    fn text_of(value: &Value) -> Option<String> {
        match value {
            Value::Cond { present, values } => {
                if !*present {
                    return None;
                }
                values.first().and_then(text_of)
            }
            other => other.as_str().map(str::to_string),
        }
    }
    args.get(i).and_then(text_of)
}

// ---------------------------------------------------------------------------
// IAppOpsService
// ---------------------------------------------------------------------------

/// `AppOpsManager._NUM_OP` in API 34 (`AppOpsManager.java:1590`).
const OP_COUNT: i32 = 148;

/// One API-34 `AppOpsManager.sAppOpInfos` row, indexed by op code.
#[derive(Debug, Clone, Copy)]
struct AppOpMeta {
    /// `APP_OPS_PLATFORM_OPS`: the permission `AppOpsManager.opToPermission`
    /// returns, or `None` when the op has no permission mapping.
    permission: Option<&'static str>,
    /// `AppOpsManager.opToSwitch`: `-1` means the op is its own switch.
    switch_code: i16,
    /// `AppOpsManager.opToDefaultMode`: 0 allowed, 1 ignored, 2 errored,
    /// 3 default.
    default_mode: i32,
    /// `AppOpInfo.forceCollectNotes`.
    force_collect_notes: bool,
}

const fn op(
    permission: Option<&'static str>,
    switch_code: i16,
    default_mode: i32,
    force_collect_notes: bool,
) -> AppOpMeta {
    AppOpMeta {
        permission,
        switch_code,
        default_mode,
        force_collect_notes,
    }
}

// API 34 r75 `AppOpsManager.sAppOpInfos` (index 96 is the OP_NONE slot).
const APP_OPS: [AppOpMeta; 148] = [
    op(Some("android.permission.ACCESS_COARSE_LOCATION"), -1, 0, false), //   0 OP_COARSE_LOCATION
    op(Some("android.permission.ACCESS_FINE_LOCATION"), -1, 0, false), //   1 OP_FINE_LOCATION
    op(None, 0, 0, false), //   2 OP_GPS
    op(Some("android.permission.VIBRATE"), -1, 0, false), //   3 OP_VIBRATE
    op(Some("android.permission.READ_CONTACTS"), -1, 0, false), //   4 OP_READ_CONTACTS
    op(Some("android.permission.WRITE_CONTACTS"), -1, 0, false), //   5 OP_WRITE_CONTACTS
    op(Some("android.permission.READ_CALL_LOG"), -1, 0, false), //   6 OP_READ_CALL_LOG
    op(Some("android.permission.WRITE_CALL_LOG"), -1, 0, false), //   7 OP_WRITE_CALL_LOG
    op(Some("android.permission.READ_CALENDAR"), -1, 0, false), //   8 OP_READ_CALENDAR
    op(Some("android.permission.WRITE_CALENDAR"), -1, 0, false), //   9 OP_WRITE_CALENDAR
    op(Some("android.permission.ACCESS_WIFI_STATE"), 0, 0, false), //  10 OP_WIFI_SCAN
    op(Some("android.permission.POST_NOTIFICATIONS"), -1, 0, false), //  11 OP_POST_NOTIFICATION
    op(None, 0, 0, false), //  12 OP_NEIGHBORING_CELLS
    op(Some("android.permission.CALL_PHONE"), -1, 0, false), //  13 OP_CALL_PHONE
    op(Some("android.permission.READ_SMS"), -1, 0, false), //  14 OP_READ_SMS
    op(None, -1, 1, false), //  15 OP_WRITE_SMS
    op(Some("android.permission.RECEIVE_SMS"), -1, 0, false), //  16 OP_RECEIVE_SMS
    op(Some("android.permission.RECEIVE_EMERGENCY_BROADCAST"), 16, 0, false), //  17 OP_RECEIVE_EMERGECY_SMS
    op(Some("android.permission.RECEIVE_MMS"), -1, 0, false), //  18 OP_RECEIVE_MMS
    op(Some("android.permission.RECEIVE_WAP_PUSH"), -1, 0, false), //  19 OP_RECEIVE_WAP_PUSH
    op(Some("android.permission.SEND_SMS"), -1, 0, false), //  20 OP_SEND_SMS
    op(Some("android.permission.READ_SMS"), 14, 0, false), //  21 OP_READ_ICC_SMS
    op(None, 15, 0, false), //  22 OP_WRITE_ICC_SMS
    op(Some("android.permission.WRITE_SETTINGS"), -1, 3, false), //  23 OP_WRITE_SETTINGS
    op(Some("android.permission.SYSTEM_ALERT_WINDOW"), -1, 3, false), //  24 OP_SYSTEM_ALERT_WINDOW
    op(Some("android.permission.ACCESS_NOTIFICATIONS"), -1, 0, false), //  25 OP_ACCESS_NOTIFICATIONS
    op(Some("android.permission.CAMERA"), -1, 0, false), //  26 OP_CAMERA
    op(Some("android.permission.RECORD_AUDIO"), -1, 0, false), //  27 OP_RECORD_AUDIO
    op(None, -1, 0, false), //  28 OP_PLAY_AUDIO
    op(None, -1, 0, false), //  29 OP_READ_CLIPBOARD
    op(None, -1, 0, false), //  30 OP_WRITE_CLIPBOARD
    op(None, -1, 0, false), //  31 OP_TAKE_MEDIA_BUTTONS
    op(None, -1, 0, false), //  32 OP_TAKE_AUDIO_FOCUS
    op(None, -1, 0, false), //  33 OP_AUDIO_MASTER_VOLUME
    op(None, -1, 0, false), //  34 OP_AUDIO_VOICE_VOLUME
    op(None, -1, 0, false), //  35 OP_AUDIO_RING_VOLUME
    op(None, -1, 0, false), //  36 OP_AUDIO_MEDIA_VOLUME
    op(None, -1, 0, false), //  37 OP_AUDIO_ALARM_VOLUME
    op(None, -1, 0, false), //  38 OP_AUDIO_NOTIFICATION_VOLUME
    op(None, -1, 0, false), //  39 OP_AUDIO_BLUETOOTH_VOLUME
    op(Some("android.permission.WAKE_LOCK"), -1, 0, false), //  40 OP_WAKE_LOCK
    op(None, 0, 0, false), //  41 OP_MONITOR_LOCATION
    op(None, 0, 0, false), //  42 OP_MONITOR_HIGH_POWER_LOCATION
    op(Some("android.permission.PACKAGE_USAGE_STATS"), -1, 3, false), //  43 OP_GET_USAGE_STATS
    op(None, -1, 0, false), //  44 OP_MUTE_MICROPHONE
    op(None, -1, 0, false), //  45 OP_TOAST_WINDOW
    op(None, -1, 1, false), //  46 OP_PROJECT_MEDIA
    op(None, -1, 1, false), //  47 OP_ACTIVATE_VPN
    op(None, -1, 0, false), //  48 OP_WRITE_WALLPAPER
    op(None, -1, 0, false), //  49 OP_ASSIST_STRUCTURE
    op(None, -1, 0, false), //  50 OP_ASSIST_SCREENSHOT
    op(Some("android.permission.READ_PHONE_STATE"), -1, 0, false), //  51 OP_READ_PHONE_STATE
    op(Some("com.android.voicemail.permission.ADD_VOICEMAIL"), -1, 0, false), //  52 OP_ADD_VOICEMAIL
    op(Some("android.permission.USE_SIP"), -1, 0, false), //  53 OP_USE_SIP
    op(Some("android.permission.PROCESS_OUTGOING_CALLS"), -1, 0, false), //  54 OP_PROCESS_OUTGOING_CALLS
    op(Some("android.permission.USE_FINGERPRINT"), -1, 0, false), //  55 OP_USE_FINGERPRINT
    op(Some("android.permission.BODY_SENSORS"), -1, 0, false), //  56 OP_BODY_SENSORS
    op(Some("android.permission.READ_CELL_BROADCASTS"), -1, 0, false), //  57 OP_READ_CELL_BROADCASTS
    op(None, -1, 2, false), //  58 OP_MOCK_LOCATION
    op(Some("android.permission.READ_EXTERNAL_STORAGE"), -1, 0, false), //  59 OP_READ_EXTERNAL_STORAGE
    op(Some("android.permission.WRITE_EXTERNAL_STORAGE"), -1, 0, false), //  60 OP_WRITE_EXTERNAL_STORAGE
    op(Some("android.permission.TURN_SCREEN_ON"), -1, 3, false), //  61 OP_TURN_SCREEN_ON
    op(Some("android.permission.GET_ACCOUNTS"), -1, 0, false), //  62 OP_GET_ACCOUNTS
    op(None, -1, 0, false), //  63 OP_RUN_IN_BACKGROUND
    op(None, -1, 0, false), //  64 OP_AUDIO_ACCESSIBILITY_VOLUME
    op(Some("android.permission.READ_PHONE_NUMBERS"), -1, 0, false), //  65 OP_READ_PHONE_NUMBERS
    op(Some("android.permission.REQUEST_INSTALL_PACKAGES"), -1, 3, false), //  66 OP_REQUEST_INSTALL_PACKAGES
    op(None, -1, 0, false), //  67 OP_PICTURE_IN_PICTURE
    op(Some("android.permission.INSTANT_APP_FOREGROUND_SERVICE"), -1, 3, false), //  68 OP_INSTANT_APP_START_FOREGROUND
    op(Some("android.permission.ANSWER_PHONE_CALLS"), -1, 0, false), //  69 OP_ANSWER_PHONE_CALLS
    op(None, -1, 0, false), //  70 OP_RUN_ANY_IN_BACKGROUND
    op(Some("android.permission.CHANGE_WIFI_STATE"), -1, 0, false), //  71 OP_CHANGE_WIFI_STATE
    op(Some("android.permission.REQUEST_DELETE_PACKAGES"), -1, 0, false), //  72 OP_REQUEST_DELETE_PACKAGES
    op(Some("android.permission.BIND_ACCESSIBILITY_SERVICE"), -1, 0, false), //  73 OP_BIND_ACCESSIBILITY_SERVICE
    op(Some("android.permission.ACCEPT_HANDOVER"), -1, 0, false), //  74 OP_ACCEPT_HANDOVER
    op(Some("android.permission.MANAGE_IPSEC_TUNNELS"), -1, 2, false), //  75 OP_MANAGE_IPSEC_TUNNELS
    op(Some("android.permission.FOREGROUND_SERVICE"), -1, 0, false), //  76 OP_START_FOREGROUND
    op(Some("android.permission.BLUETOOTH_SCAN"), -1, 0, false), //  77 OP_BLUETOOTH_SCAN
    op(Some("android.permission.USE_BIOMETRIC"), -1, 0, false), //  78 OP_USE_BIOMETRIC
    op(Some("android.permission.ACTIVITY_RECOGNITION"), -1, 0, false), //  79 OP_ACTIVITY_RECOGNITION
    op(Some("android.permission.SMS_FINANCIAL_TRANSACTIONS"), -1, 3, false), //  80 OP_SMS_FINANCIAL_TRANSACTIONS
    op(Some("android.permission.READ_MEDIA_AUDIO"), -1, 0, false), //  81 OP_READ_MEDIA_AUDIO
    op(None, -1, 2, false), //  82 OP_WRITE_MEDIA_AUDIO
    op(Some("android.permission.READ_MEDIA_VIDEO"), -1, 0, false), //  83 OP_READ_MEDIA_VIDEO
    op(None, -1, 2, false), //  84 OP_WRITE_MEDIA_VIDEO
    op(Some("android.permission.READ_MEDIA_IMAGES"), -1, 0, false), //  85 OP_READ_MEDIA_IMAGES
    op(None, -1, 2, false), //  86 OP_WRITE_MEDIA_IMAGES
    op(None, -1, 3, false), //  87 OP_LEGACY_STORAGE
    op(None, -1, 0, false), //  88 OP_ACCESS_ACCESSIBILITY
    op(None, -1, 2, false), //  89 OP_READ_DEVICE_IDENTIFIERS
    op(Some("android.permission.ACCESS_MEDIA_LOCATION"), -1, 0, false), //  90 OP_ACCESS_MEDIA_LOCATION
    op(None, -1, 3, false), //  91 OP_QUERY_ALL_PACKAGES
    op(Some("android.permission.MANAGE_EXTERNAL_STORAGE"), -1, 3, false), //  92 OP_MANAGE_EXTERNAL_STORAGE
    op(Some("android.permission.INTERACT_ACROSS_PROFILES"), -1, 3, false), //  93 OP_INTERACT_ACROSS_PROFILES
    op(None, -1, 1, false), //  94 OP_ACTIVATE_PLATFORM_VPN
    op(Some("android.permission.LOADER_USAGE_STATS"), -1, 3, false), //  95 OP_LOADER_USAGE_STATS
    op(None, -1, 1, false), //  96 OP_NONE
    op(None, -1, 3, false), //  97 OP_AUTO_REVOKE_PERMISSIONS_IF_UNUSED
    op(None, -1, 0, false), //  98 OP_AUTO_REVOKE_MANAGED_BY_INSTALLER
    op(None, -1, 2, false), //  99 OP_NO_ISOLATED_STORAGE
    op(None, -1, 0, false), // 100 OP_PHONE_CALL_MICROPHONE
    op(None, -1, 0, false), // 101 OP_PHONE_CALL_CAMERA
    op(None, -1, 0, false), // 102 OP_RECORD_AUDIO_HOTWORD
    op(Some("android.permission.MANAGE_ONGOING_CALLS"), -1, 3, false), // 103 OP_MANAGE_ONGOING_CALLS
    op(None, -1, 3, false), // 104 OP_MANAGE_CREDENTIALS
    op(Some("android.permission.USE_ICC_AUTH_WITH_DEVICE_IDENTIFIER"), -1, 3, false), // 105 OP_USE_ICC_AUTH_WITH_DEVICE_IDENTIFIER
    op(None, -1, 0, false), // 106 OP_RECORD_AUDIO_OUTPUT
    op(Some("android.permission.SCHEDULE_EXACT_ALARM"), -1, 3, false), // 107 OP_SCHEDULE_EXACT_ALARM
    op(None, 1, 0, false), // 108 OP_FINE_LOCATION_SOURCE
    op(None, 0, 0, false), // 109 OP_COARSE_LOCATION_SOURCE
    op(Some("android.permission.MANAGE_MEDIA"), -1, 3, false), // 110 OP_MANAGE_MEDIA
    op(Some("android.permission.BLUETOOTH_CONNECT"), -1, 0, false), // 111 OP_BLUETOOTH_CONNECT
    op(Some("android.permission.UWB_RANGING"), -1, 0, false), // 112 OP_UWB_RANGING
    op(None, 79, 0, false), // 113 OP_ACTIVITY_RECOGNITION_SOURCE
    op(Some("android.permission.BLUETOOTH_ADVERTISE"), -1, 0, false), // 114 OP_BLUETOOTH_ADVERTISE
    op(None, -1, 0, false), // 115 OP_RECORD_INCOMING_PHONE_AUDIO
    op(Some("android.permission.NEARBY_WIFI_DEVICES"), -1, 0, false), // 116 OP_NEARBY_WIFI_DEVICES
    op(None, -1, 0, false), // 117 OP_ESTABLISH_VPN_SERVICE
    op(None, -1, 0, false), // 118 OP_ESTABLISH_VPN_MANAGER
    op(None, -1, 0, false), // 119 OP_ACCESS_RESTRICTED_SETTINGS
    op(None, -1, 0, true), // 120 OP_RECEIVE_AMBIENT_TRIGGER_AUDIO
    op(None, -1, 0, false), // 121 OP_RECEIVE_EXPLICIT_USER_INTERACTION_AUDIO
    op(None, -1, 0, false), // 122 OP_RUN_USER_INITIATED_JOBS
    op(Some("android.permission.READ_MEDIA_VISUAL_USER_SELECTED"), -1, 0, false), // 123 OP_READ_MEDIA_VISUAL_USER_SELECTED
    op(None, -1, 3, false), // 124 OP_SYSTEM_EXEMPT_FROM_SUSPENSION
    op(None, -1, 3, false), // 125 OP_SYSTEM_EXEMPT_FROM_DISMISSIBLE_NOTIFICATIONS
    op(None, -1, 0, false), // 126 OP_READ_WRITE_HEALTH_DATA
    op(Some("android.permission.FOREGROUND_SERVICE_SPECIAL_USE"), -1, 3, false), // 127 OP_FOREGROUND_SERVICE_SPECIAL_USE
    op(None, -1, 3, false), // 128 OP_SYSTEM_EXEMPT_FROM_POWER_RESTRICTIONS
    op(None, -1, 3, false), // 129 OP_SYSTEM_EXEMPT_FROM_HIBERNATION
    op(None, -1, 3, false), // 130 OP_SYSTEM_EXEMPT_FROM_ACTIVITY_BG_START_RESTRICTION
    op(Some("android.permission.CAPTURE_CONSENTLESS_BUGREPORT_ON_USERDEBUG_BUILD"), -1, 3, false), // 131 OP_CAPTURE_CONSENTLESS_BUGREPORT_ON_USERDEBUG_BUILD
    op(None, -1, 1, false), // 132 OP_DEPRECATED_2
    op(Some("android.permission.USE_FULL_SCREEN_INTENT"), -1, 3, false), // 133 OP_USE_FULL_SCREEN_INTENT
    op(None, -1, 0, false), // 134 OP_CAMERA_SANDBOXED
    op(None, -1, 0, false), // 135 OP_RECORD_AUDIO_SANDBOXED
    op(Some("android.permission.RECEIVE_SANDBOX_TRIGGER_AUDIO"), -1, 3, false), // 136 OP_RECEIVE_SANDBOX_TRIGGER_AUDIO
    op(Some("android.permission.RECEIVE_SANDBOXED_DETECTION_TRAINING_DATA"), -1, 3, false), // 137 OP_RECEIVE_SANDBOXED_DETECTION_TRAINING_DATA
    op(None, -1, 0, false), // 138 OP_CREATE_ACCESSIBILITY_OVERLAY
    op(Some("android.permission.MEDIA_ROUTING_CONTROL"), -1, 3, false), // 139 OP_MEDIA_ROUTING_CONTROL
    op(None, -1, 0, false), // 140 OP_ENABLE_MOBILE_DATA_BY_USER
    op(None, -1, 0, false), // 141 OP_RESERVED_FOR_TESTING
    op(None, -1, 0, false), // 142 OP_RAPID_CLEAR_NOTIFICATIONS_BY_LISTENER
    op(None, -1, 3, false), // 143 OP_READ_SYSTEM_GRAMMATICAL_GENDER
    op(Some("android.permission.RUN_BACKUP_JOBS"), -1, 3, false), // 144 OP_RUN_BACKUP_JOBS
    op(None, -1, 0, false), // 145 OP_ARCHIVE_ICON_OVERLAY
    op(None, -1, 0, false), // 146 OP_UNARCHIVAL_CONFIRMATION
    op(Some("android.permission.LOCATION_BYPASS"), -1, 3, false), // 147 OP_EMERGENCY_LOCATION
];

const APP_OP_SIMPLE_NAMES: [&str; 148] = [
    "COARSE_LOCATION", "FINE_LOCATION", "GPS", "VIBRATE",
    "READ_CONTACTS", "WRITE_CONTACTS", "READ_CALL_LOG", "WRITE_CALL_LOG",
    "READ_CALENDAR", "WRITE_CALENDAR", "WIFI_SCAN", "POST_NOTIFICATION",
    "NEIGHBORING_CELLS", "CALL_PHONE", "READ_SMS", "WRITE_SMS",
    "RECEIVE_SMS", "RECEIVE_EMERGENCY_BROADCAST", "RECEIVE_MMS", "RECEIVE_WAP_PUSH",
    "SEND_SMS", "READ_ICC_SMS", "WRITE_ICC_SMS", "WRITE_SETTINGS",
    "SYSTEM_ALERT_WINDOW", "ACCESS_NOTIFICATIONS", "CAMERA", "RECORD_AUDIO",
    "PLAY_AUDIO", "READ_CLIPBOARD", "WRITE_CLIPBOARD", "TAKE_MEDIA_BUTTONS",
    "TAKE_AUDIO_FOCUS", "AUDIO_MASTER_VOLUME", "AUDIO_VOICE_VOLUME", "AUDIO_RING_VOLUME",
    "AUDIO_MEDIA_VOLUME", "AUDIO_ALARM_VOLUME", "AUDIO_NOTIFICATION_VOLUME", "AUDIO_BLUETOOTH_VOLUME",
    "WAKE_LOCK", "MONITOR_LOCATION", "MONITOR_HIGH_POWER_LOCATION", "GET_USAGE_STATS",
    "MUTE_MICROPHONE", "TOAST_WINDOW", "PROJECT_MEDIA", "ACTIVATE_VPN",
    "WRITE_WALLPAPER", "ASSIST_STRUCTURE", "ASSIST_SCREENSHOT", "READ_PHONE_STATE",
    "ADD_VOICEMAIL", "USE_SIP", "PROCESS_OUTGOING_CALLS", "USE_FINGERPRINT",
    "BODY_SENSORS", "READ_CELL_BROADCASTS", "MOCK_LOCATION", "READ_EXTERNAL_STORAGE",
    "WRITE_EXTERNAL_STORAGE", "TURN_SCREEN_ON", "GET_ACCOUNTS", "RUN_IN_BACKGROUND",
    "AUDIO_ACCESSIBILITY_VOLUME", "READ_PHONE_NUMBERS", "REQUEST_INSTALL_PACKAGES", "PICTURE_IN_PICTURE",
    "INSTANT_APP_START_FOREGROUND", "ANSWER_PHONE_CALLS", "RUN_ANY_IN_BACKGROUND", "CHANGE_WIFI_STATE",
    "REQUEST_DELETE_PACKAGES", "BIND_ACCESSIBILITY_SERVICE", "ACCEPT_HANDOVER", "MANAGE_IPSEC_TUNNELS",
    "START_FOREGROUND", "BLUETOOTH_SCAN", "USE_BIOMETRIC", "ACTIVITY_RECOGNITION",
    "SMS_FINANCIAL_TRANSACTIONS", "READ_MEDIA_AUDIO", "WRITE_MEDIA_AUDIO", "READ_MEDIA_VIDEO",
    "WRITE_MEDIA_VIDEO", "READ_MEDIA_IMAGES", "WRITE_MEDIA_IMAGES", "LEGACY_STORAGE",
    "ACCESS_ACCESSIBILITY", "READ_DEVICE_IDENTIFIERS", "ACCESS_MEDIA_LOCATION", "QUERY_ALL_PACKAGES",
    "MANAGE_EXTERNAL_STORAGE", "INTERACT_ACROSS_PROFILES", "ACTIVATE_PLATFORM_VPN", "LOADER_USAGE_STATS",
    "", "AUTO_REVOKE_PERMISSIONS_IF_UNUSED", "AUTO_REVOKE_MANAGED_BY_INSTALLER", "NO_ISOLATED_STORAGE",
    "PHONE_CALL_MICROPHONE", "PHONE_CALL_CAMERA", "RECORD_AUDIO_HOTWORD", "MANAGE_ONGOING_CALLS",
    "MANAGE_CREDENTIALS", "USE_ICC_AUTH_WITH_DEVICE_IDENTIFIER", "RECORD_AUDIO_OUTPUT", "SCHEDULE_EXACT_ALARM",
    "FINE_LOCATION_SOURCE", "COARSE_LOCATION_SOURCE", "MANAGE_MEDIA", "BLUETOOTH_CONNECT",
    "UWB_RANGING", "ACTIVITY_RECOGNITION_SOURCE", "BLUETOOTH_ADVERTISE", "RECORD_INCOMING_PHONE_AUDIO",
    "NEARBY_WIFI_DEVICES", "ESTABLISH_VPN_SERVICE", "ESTABLISH_VPN_MANAGER", "ACCESS_RESTRICTED_SETTINGS",
    "RECEIVE_SOUNDTRIGGER_AUDIO", "RECEIVE_EXPLICIT_USER_INTERACTION_AUDIO", "RUN_USER_INITIATED_JOBS", "READ_MEDIA_VISUAL_USER_SELECTED",
    "SYSTEM_EXEMPT_FROM_SUSPENSION", "SYSTEM_EXEMPT_FROM_DISMISSIBLE_NOTIFICATIONS", "READ_WRITE_HEALTH_DATA", "FOREGROUND_SERVICE_SPECIAL_USE",
    "SYSTEM_EXEMPT_FROM_POWER_RESTRICTIONS", "SYSTEM_EXEMPT_FROM_HIBERNATION", "SYSTEM_EXEMPT_FROM_ACTIVITY_BG_START_RESTRICTION", "CAPTURE_CONSENTLESS_BUGREPORT_ON_USERDEBUG_BUILD",
    "DEPRECATED_2", "USE_FULL_SCREEN_INTENT", "CAMERA_SANDBOXED", "RECORD_AUDIO_SANDBOXED",
    "RECEIVE_SANDBOX_TRIGGER_AUDIO", "RECEIVE_SANDBOXED_DETECTION_TRAINING_DATA", "CREATE_ACCESSIBILITY_OVERLAY", "MEDIA_ROUTING_CONTROL",
    "ENABLE_MOBILE_DATA_BY_USER", "OP_RESERVED_FOR_TESTING", "RAPID_CLEAR_NOTIFICATIONS_BY_LISTENER", "READ_SYSTEM_GRAMMATICAL_GENDER",
    "RUN_BACKUP_JOBS", "ARCHIVE_ICON_OVERLAY", "UNARCHIVAL_CONFIRMATION", "EMERGENCY_LOCATION",
];

const APP_OP_STR_NAMES: [&str; 148] = [
    "android:coarse_location", "android:fine_location", "android:gps", "android:vibrate",
    "android:read_contacts", "android:write_contacts", "android:read_call_log", "android:write_call_log",
    "android:read_calendar", "android:write_calendar", "android:wifi_scan", "android:post_notification",
    "android:neighboring_cells", "android:call_phone", "android:read_sms", "android:write_sms",
    "android:receive_sms", "android:receive_emergency_broadcast", "android:receive_mms", "android:receive_wap_push",
    "android:send_sms", "android:read_icc_sms", "android:write_icc_sms", "android:write_settings",
    "android:system_alert_window", "android:access_notifications", "android:camera", "android:record_audio",
    "android:play_audio", "android:read_clipboard", "android:write_clipboard", "android:take_media_buttons",
    "android:take_audio_focus", "android:audio_master_volume", "android:audio_voice_volume", "android:audio_ring_volume",
    "android:audio_media_volume", "android:audio_alarm_volume", "android:audio_notification_volume", "android:audio_bluetooth_volume",
    "android:wake_lock", "android:monitor_location", "android:monitor_location_high_power", "android:get_usage_stats",
    "android:mute_microphone", "android:toast_window", "android:project_media", "android:activate_vpn",
    "android:write_wallpaper", "android:assist_structure", "android:assist_screenshot", "android:read_phone_state",
    "android:add_voicemail", "android:use_sip", "android:process_outgoing_calls", "android:use_fingerprint",
    "android:body_sensors", "android:read_cell_broadcasts", "android:mock_location", "android:read_external_storage",
    "android:write_external_storage", "android:turn_screen_on", "android:get_accounts", "android:run_in_background",
    "android:audio_accessibility_volume", "android:read_phone_numbers", "android:request_install_packages", "android:picture_in_picture",
    "android:instant_app_start_foreground", "android:answer_phone_calls", "android:run_any_in_background", "android:change_wifi_state",
    "android:request_delete_packages", "android:bind_accessibility_service", "android:accept_handover", "android:manage_ipsec_tunnels",
    "android:start_foreground", "android:bluetooth_scan", "android:use_biometric", "android:activity_recognition",
    "android:sms_financial_transactions", "android:read_media_audio", "android:write_media_audio", "android:read_media_video",
    "android:write_media_video", "android:read_media_images", "android:write_media_images", "android:legacy_storage",
    "android:access_accessibility", "android:read_device_identifiers", "android:access_media_location", "android:query_all_packages",
    "android:manage_external_storage", "android:interact_across_profiles", "android:activate_platform_vpn", "android:loader_usage_stats",
    "", "android:auto_revoke_permissions_if_unused", "android:auto_revoke_managed_by_installer", "android:no_isolated_storage",
    "android:phone_call_microphone", "android:phone_call_camera", "android:record_audio_hotword", "android:manage_ongoing_calls",
    "android:manage_credentials", "android:use_icc_auth_with_device_identifier", "android:record_audio_output", "android:schedule_exact_alarm",
    "android:fine_location_source", "android:coarse_location_source", "android:manage_media", "android:bluetooth_connect",
    "android:uwb_ranging", "android:activity_recognition_source", "android:bluetooth_advertise", "android:record_incoming_phone_audio",
    "android:nearby_wifi_devices", "android:establish_vpn_service", "android:establish_vpn_manager", "android:access_restricted_settings",
    "android:receive_ambient_trigger_audio", "android:receive_explicit_user_interaction_audio", "android:run_user_initiated_jobs", "android:read_media_visual_user_selected",
    "android:system_exempt_from_suspension", "android:system_exempt_from_dismissible_notifications", "android:read_write_health_data", "android:foreground_service_special_use",
    "android:system_exempt_from_power_restrictions", "android:system_exempt_from_hibernation", "android:system_exempt_from_activity_bg_start_restriction", "android:capture_consentless_bugreport_on_userdebug_build",
    "android:deprecated_2", "android:use_full_screen_intent", "android:camera_sandboxed", "android:record_audio_sandboxed",
    "android:receive_sandbox_trigger_audio", "android:RECEIVE_SANDBOXED_DETECTION_TRAINING_DATA", "android:create_accessibility_overlay", "android:media_routing_control",
    "android:enable_mobile_data_by_user", "android:reserved_for_testing", "android:rapid_clear_notifications_by_listener", "android:read_system_grammatical_gender",
    "android:run_backup_jobs", "android:archive_icon_overlay", "android:unarchival_support", "android:emergency_location",
];

/// Resolve an AppOps operation name, `android:` op string, or numeric code.
#[must_use]
pub fn appops_op_code(name: &str) -> Option<i32> {
    if let Ok(code) = name.parse::<i32>() {
        return (0..OP_COUNT).contains(&code).then_some(code);
    }
    if let Some(index) = APP_OP_SIMPLE_NAMES
        .iter()
        .position(|candidate| !candidate.is_empty() && *candidate == name)
    {
        return i32::try_from(index).ok();
    }
    APP_OP_STR_NAMES
        .iter()
        .position(|candidate| !candidate.is_empty() && *candidate == name)
        .and_then(|index| i32::try_from(index).ok())
}

/// The simple operation name for `cmd appops`.
#[must_use]
pub fn appops_op_name(code: i32) -> String {
    if code == 96 {
        return "NONE".to_string();
    }
    if !(0..OP_COUNT).contains(&code) {
        return format!("Unknown({code})");
    }
    let name = APP_OP_SIMPLE_NAMES[code as usize];
    if name.is_empty() {
        format!("Unknown({code})")
    } else {
        name.to_string()
    }
}

/// The mode name for `cmd appops`.
#[must_use]
pub fn appops_mode_name(mode: i32) -> String {
    match mode {
        MODE_ALLOWED => "allow".to_string(),
        MODE_IGNORED => "ignore".to_string(),
        MODE_ERRORED => "deny".to_string(),
        MODE_DEFAULT => "default".to_string(),
        MODE_FOREGROUND => "foreground".to_string(),
        other => format!("mode={other}"),
    }
}

/// Parse a mode name or integer for `cmd appops`.
#[must_use]
pub fn appops_mode_code(name: &str) -> Option<i32> {
    match name {
        "allow" => Some(MODE_ALLOWED),
        "ignore" => Some(MODE_IGNORED),
        "deny" => Some(MODE_ERRORED),
        "default" => Some(MODE_DEFAULT),
        "foreground" => Some(MODE_FOREGROUND),
        other => other.parse::<i32>().ok(),
    }
}

/// The default mode of an AppOps operation.
#[must_use]
pub fn appops_default_mode(code: i32) -> Option<i32> {
    (0..OP_COUNT)
        .contains(&code)
        .then(|| APP_OPS[code as usize].default_mode)
}

fn check_operation_range(code: i32) -> Result<()> {
    if (0..OP_COUNT).contains(&code) {
        Ok(())
    } else {
        Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Bad operation #{code}"),
        ))
    }
}

/// The pinned Android 14 r75 `AppOpsService.shouldCollectNotes` decision.
///
/// Validates the op, honors `forceCollectNotes`, returns false for an absent
/// permission mapping or missing permission metadata, and otherwise true for
/// dangerous protection or `PROTECTION_FLAG_APPOP`. The caller supplies the
/// metadata lookup so the decision is independent of permission grants and
/// asynchronous callback delivery.
pub fn should_collect_notes_with<F>(code: i32, protection_level: F) -> Result<bool>
where
    F: FnOnce(&str) -> Option<i32>,
{
    if !(0..OP_COUNT).contains(&code) {
        return Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Bad opCode {code}"),
        ));
    }
    let meta = &APP_OPS[code as usize];
    if meta.force_collect_notes {
        return Ok(true);
    }
    let Some(permission) = meta.permission else {
        return Ok(false);
    };
    let Some(level) = protection_level(permission) else {
        return Ok(false);
    };
    Ok((level & 0x0f) == 0x01 || (level & 0x40) != 0)
}

// `AppOpsManager.ATTRIBUTION_FLAG_*` and `ATTRIBUTION_CHAIN_ID_NONE` (API 34).
const ATTRIBUTION_FLAG_ACCESSOR: i32 = 0x1;
const ATTRIBUTION_FLAG_INTERMEDIARY: i32 = 0x2;
const ATTRIBUTION_FLAG_RECEIVER: i32 = 0x4;
const ATTRIBUTION_FLAG_TRUSTED: i32 = 0x8;
const ATTRIBUTION_FLAGS_ALL: i32 = ATTRIBUTION_FLAG_ACCESSOR
    | ATTRIBUTION_FLAG_INTERMEDIARY
    | ATTRIBUTION_FLAG_RECEIVER
    | ATTRIBUTION_FLAG_TRUSTED;
const ATTRIBUTION_CHAIN_ID_NONE: i32 = -1;
const UPDATE_APP_OPS_STATS: &str = "android.permission.UPDATE_APP_OPS_STATS";

/// Return the single proxied hop of a proxy `AttributionSource` chain.
/// Raydo models only the two-actor proxy/proxied chain used by the framework
/// proxy APIs; a missing hop or a longer chain is an explicit bad request.
fn proxy_chain_hop<'a>(
    source: &'a crate::parcelable::AttributionSourceData,
    interface: &str,
    method: &MethodInfo,
) -> Result<&'a crate::parcelable::AttributionSourceData> {
    match source.next.as_deref() {
        Some(next) if next.next.is_none() => Ok(next),
        Some(_) => Err(ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.name.clone(),
            detail: "unsupported attribution chain: more than one proxied hop".to_string(),
        }),
        None => Err(ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.name.clone(),
            detail: "missing proxied AttributionSource hop".to_string(),
        }),
    }
}

fn validate_attribution_flags(
    flags: i32,
    name: &str,
    interface: &str,
    method: &MethodInfo,
) -> Result<()> {
    if flags < 0 || flags & !ATTRIBUTION_FLAGS_ALL != 0 {
        return Err(ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.name.clone(),
            detail: format!("{name} has unsupported attribution flags {flags:#x}"),
        });
    }
    Ok(())
}

fn validate_attribution_chain_id(
    chain_id: i32,
    interface: &str,
    method: &MethodInfo,
) -> Result<()> {
    if chain_id < ATTRIBUTION_CHAIN_ID_NONE {
        return Err(ServiceError::BadRequest {
            interface: interface.to_string(),
            method: method.name.clone(),
            detail: format!("unsupported attribution chain id {chain_id}"),
        });
    }
    Ok(())
}

fn should_start_for_mode(mode: i32, start_if_mode_default: bool) -> bool {
    mode == MODE_ALLOWED || (mode == MODE_DEFAULT && start_if_mode_default)
}

fn caller_has_update_app_ops_stats(
    store: Option<&crate::permissions::PermissionStore>,
) -> bool {
    let caller = raydo_parcel::calling_uid();
    let app_id = caller % 100_000;
    if app_id == 0 || app_id == 1000 {
        return true;
    }
    store.is_some_and(|store| {
        store.check_uid_permission(caller, UPDATE_APP_OPS_STATS)
            == crate::permissions::PERMISSION_GRANTED
    })
}

/// Raydo has no `PermissionManager.registerAttributionSource` registry yet, so
/// a parceled attribution token cannot prove its creator. Callers therefore
/// prove delegated authority with `UPDATE_APP_OPS_STATS` or a matching UID.
fn attribution_source_trusted(_source: &crate::parcelable::AttributionSourceData) -> bool {
    false
}

/// True when the kernel's `/proc/<pid>/status` has exactly one complete
/// `NSpid:` line whose first positive token is `calling_pid` (the outer PID)
/// and which also lists `source_pid`. Malformed, multiple, empty or non-positive
/// lists fail closed.
#[must_use]
pub fn proc_status_has_nspid(status: &str, calling_pid: i32, source_pid: i32) -> bool {
    if calling_pid <= 0 || source_pid <= 0 {
        return false;
    }
    let mut lines = status
        .lines()
        .filter_map(|line| line.strip_prefix("NSpid:"));
    let Some(rest) = lines.next() else {
        return false;
    };
    if lines.next().is_some() {
        return false;
    }
    let mut first = true;
    let mut saw_source = false;
    for token in rest.split_whitespace() {
        let Ok(pid) = token.parse::<i32>() else {
            return false;
        };
        if pid <= 0 {
            return false;
        }
        if first {
            if pid != calling_pid {
                return false;
            }
            first = false;
        }
        if pid == source_pid {
            saw_source = true;
        }
    }
    !first && saw_source
}

/// Whether `source_pid` names the caller process inside one of its nested PID
/// namespaces (a `bwrap --unshare-pid` / container guest reports its inner PID
/// to the framework, while the binder peer reports the host PID).
fn calling_pid_has_inner_namespace_pid(calling_pid: i32, source_pid: i32) -> bool {
    if calling_pid <= 0 || source_pid <= 0 {
        return false;
    }
    let Ok(status) = std::fs::read_to_string(format!("/proc/{calling_pid}/status")) else {
        return false;
    };
    proc_status_has_nspid(&status, calling_pid, source_pid)
}

/// Android 14 r75 `AttributionSource(Parcel)` outer PID validation
/// (`core/java/android/content/AttributionSource.java:193-213,395-401`):
/// - a one-way binder call reports `getCallingPid() == 0`, so the source PID
///   is normalized to `Process.INVALID_PID` and is accepted;
/// - `Process.INVALID_PID` (`-1`) means the caller supplied no PID and is
///   accepted;
/// - otherwise the source PID must match the calling PID exactly, including
///   for system/root callers, or be the calling process's PID in a nested PID
///   namespace (`NSpid:`).
fn verify_incoming_proxy_pid(
    source: &crate::parcelable::AttributionSourceData,
) -> Result<()> {
    const INVALID_PID: i32 = -1;
    let calling_pid = raydo_parcel::calling_pid();
    let source_pid = if calling_pid == 0 {
        INVALID_PID
    } else {
        source.pid
    };
    if source_pid != INVALID_PID
        && calling_pid != source_pid
        && !calling_pid_has_inner_namespace_pid(calling_pid, source_pid)
    {
        return Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!(
                "Calling pid: {calling_pid} doesn't match source pid: {}",
                source.pid
            ),
        ));
    }
    Ok(())
}

/// Android 14 r75 `AppOpsService.verifyIncomingProxyUid` (`:4189-4208`): the
/// proxy UID must match the caller, the service process, a trusted source, or
/// a caller holding `UPDATE_APP_OPS_STATS`.
fn verify_incoming_proxy_uid(
    source: &crate::parcelable::AttributionSourceData,
    store: Option<&crate::permissions::PermissionStore>,
) -> Result<()> {
    let caller_uid = raydo_parcel::calling_uid();
    if i64::from(source.uid) == i64::from(caller_uid) {
        return Ok(());
    }
    if raydo_parcel::calling_pid() == raydo_parcel::process_identity().pid {
        return Ok(());
    }
    if attribution_source_trusted(source) {
        return Ok(());
    }
    if caller_has_update_app_ops_stats(store) {
        return Ok(());
    }
    Err(ServiceError::android(
        crate::exception::EX_SECURITY,
        format!(
            "Calling uid: {caller_uid} doesn't match proxy source uid: {}",
            source.uid
        ),
    ))
}

/// Android 14 r75 `AppOpsService.isCallerAndAttributionTrusted` (`:4288-4296`).
fn is_caller_and_attribution_trusted(
    source: &crate::parcelable::AttributionSourceData,
    store: Option<&crate::permissions::PermissionStore>,
) -> bool {
    let caller_uid = raydo_parcel::calling_uid();
    if i64::from(source.uid) != i64::from(caller_uid) && attribution_source_trusted(source) {
        return true;
    }
    caller_has_update_app_ops_stats(store)
}

/// Only a caller trusted for attribution may ask to skip the proxy actor.
/// AOSP silently clears the flag; MG4 rejects the request with
/// `SecurityException` so an untrusted caller cannot probe the skip path.
fn resolve_skip_proxy_operation(
    requested: bool,
    source: &crate::parcelable::AttributionSourceData,
    store: Option<&crate::permissions::PermissionStore>,
) -> Result<bool> {
    if !requested {
        return Ok(false);
    }
    if is_caller_and_attribution_trusted(source, store) {
        Ok(true)
    } else {
        Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            "skipProxyOperation requires a trusted attribution caller",
        ))
    }
}

fn proxy_actor_package_valid(
    store: Option<&crate::permissions::PermissionStore>,
    uid: i32,
    package: Option<&str>,
) -> bool {
    let Some(package) = package else {
        return false;
    };
    match store {
        Some(store) => package_valid_for_uid(store, uid, package),
        None => !package.is_empty(),
    }
}

fn remove_matching_start(
    starts: &mut Vec<AppOpStart>,
    token: BinderId,
    code: i32,
    uid: i32,
    package: &str,
    attribution_tag: Option<&str>,
) {
    if let Some(index) = starts.iter().rposition(|open| {
        open.token == token
            && open.code == code
            && open.uid == uid
            && open.package == package
            && open.attribution_tag.as_deref() == attribution_tag
    }) {
        starts.remove(index);
    }
}

/// One allowed `startOperation` call awaiting a matching `finishOperation`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppOpStart {
    /// Binder token supplied by the caller.
    pub token: BinderId,
    /// App-op code.
    pub code: i32,
    /// Owner UID.
    pub uid: i32,
    /// Owner package.
    pub package: String,
    /// Optional attribution tag.
    pub attribution_tag: Option<String>,
}

/// `IAppOpsService` state: the recorded app-op calls, per `(uid, op, package)`.
#[derive(Debug, Default)]
pub struct AppOpsState {
    /// `checkOperation` calls: `(code, uid, package)`.
    pub checks: Vec<(i32, i32, String)>,
    /// `noteOperation`/`startOperation` calls (recorded, not applied).
    pub notes: Vec<(i32, i32, String)>,
    /// Allowed starts still open, keyed by owner and binder token on finish.
    pub active_starts: Vec<AppOpStart>,
    /// Explicit `setMode`/`setUidMode` requests.
    pub mode_changes: Vec<(i32, i32, i32, String)>,
    /// UID app-op mode overrides keyed by `(uid, switch op)`.
    pub uid_modes: BTreeMap<(i32, i32), i32>,
    /// Package app-op mode overrides keyed by `(uid, package, switch op)`.
    pub package_modes: BTreeMap<(i32, String, i32), i32>,
    /// Legacy standalone grant list. The standard registry attaches the live
    /// [`crate::permissions::PermissionStore`] with [`AppOpsService::with_store`]
    /// and never reads this list; it remains only for direct standalone
    /// construction (unit tests and harnesses without a session).
    pub granted_permissions: Vec<String>,
}

impl AppOpsState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn legacy_granted(&self, permission: &str) -> bool {
        self.granted_permissions.iter().any(|p| p == permission)
    }

    /// Resolve the effective `AppOpsManager.MODE_*` for `(code, uid, package)`.
    #[must_use]
    pub fn op_mode(
        &self,
        code: i32,
        uid: i32,
        package: &str,
        store: Option<&crate::permissions::PermissionStore>,
    ) -> i32 {
        mode_for_with_state(self, code, uid, package, store)
    }
}

fn mode_for_with_state(
    state: &AppOpsState,
    code: i32,
    uid: i32,
    package: &str,
    store: Option<&crate::permissions::PermissionStore>,
) -> i32 {
    let switch = AppOpsService::effective_switch(code);
    let stored = state
        .uid_modes
        .get(&(uid, switch))
        .or_else(|| {
            state
                .package_modes
                .get(&(uid, package.to_string(), switch))
        })
        .copied()
        .filter(|mode| *mode != MODE_DEFAULT);
    if matches!(switch, OP_LEGACY_STORAGE | OP_MANAGE_EXTERNAL_STORAGE) {
        if let Some(mode) = stored {
            return if mode == MODE_ALLOWED {
                MODE_ALLOWED
            } else {
                MODE_ERRORED
            };
        }
        let granted = match store {
            Some(store) => {
                let caller = crate::shared_storage::StorageCaller::for_uid(store, uid as u32);
                if switch == OP_LEGACY_STORAGE {
                    caller.legacy
                } else {
                    caller.all_files
                }
            }
            None => {
                switch == OP_MANAGE_EXTERNAL_STORAGE
                    && state.legacy_granted(crate::permissions::MANAGE_EXTERNAL_STORAGE)
            }
        };
        return match (granted, switch) {
            (true, _) => MODE_ALLOWED,
            (false, OP_LEGACY_STORAGE) => MODE_IGNORED,
            (false, _) => MODE_ERRORED,
        };
    }
    if let Some(mode) = stored {
        return match mode {
            MODE_FOREGROUND => MODE_ALLOWED,
            other => other,
        };
    }
    let meta = &APP_OPS[switch as usize];
    if let Some(permission) = meta.permission {
        let granted = match store {
            Some(store) => {
                store.check_uid_permission(uid as u32, permission)
                    == crate::permissions::PERMISSION_GRANTED
            }
            None => state.legacy_granted(permission),
        };
        return if granted { MODE_ALLOWED } else { MODE_ERRORED };
    }
    match meta.default_mode {
        MODE_IGNORED => MODE_IGNORED,
        MODE_ERRORED => MODE_ERRORED,
        _ => MODE_ALLOWED,
    }
}

fn check_app_op_mode_value(mode: i32) -> Result<()> {
    if (0..=MODE_FOREGROUND).contains(&mode) {
        Ok(())
    } else {
        Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Bad mode {mode}"),
        ))
    }
}

/// The effective app-op mode for one `(uid, package, code)`, using the
/// session's stored overrides and permission table exactly as
/// `IAppOpsService` checks do.
pub fn app_op_mode(
    state: &AppOpsState,
    code: i32,
    uid: i32,
    package: &str,
    store: Option<&crate::permissions::PermissionStore>,
) -> i32 {
    if code < 0 || code as usize >= APP_OPS.len() {
        return MODE_ERRORED;
    }
    mode_for_with_state(state, code, uid, package, store)
}

/// Whether a broadcast receiver is allowed `code` for `uid`/`package`.
#[must_use]
pub fn receiver_app_op_allowed(
    state: &AppOpsState,
    code: i32,
    uid: u32,
    package: &str,
    store: Option<&crate::permissions::PermissionStore>,
) -> bool {
    let Ok(uid) = i32::try_from(uid) else {
        return false;
    };
    mode_for_with_state(state, code, uid, package, store) == MODE_ALLOWED
}

fn enforce_manage_app_ops_modes(
    store: Option<&crate::permissions::PermissionStore>,
) -> Result<()> {
    let caller = raydo_parcel::calling_uid();
    let allowed = match store {
        Some(store) => may_manage_modes(caller, store),
        None => matches!(caller % 100_000, 0 | 1000 | 2000),
    };
    if allowed {
        Ok(())
    } else {
        Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("uid {caller} does not have android.permission.MANAGE_APP_OPS_MODES."),
        ))
    }
}

fn caller_has_get_app_ops_stats(
    store: Option<&crate::permissions::PermissionStore>,
) -> bool {
    let caller = raydo_parcel::calling_uid();
    if matches!(caller % 100_000, 0 | 1000 | 2000) {
        return true;
    }
    match store {
        Some(store) => {
            store.check_uid_permission(caller, "android.permission.GET_APP_OPS_STATS")
                == crate::permissions::PERMISSION_GRANTED
                || store.check_uid_permission(caller, UPDATE_APP_OPS_STATS)
                    == crate::permissions::PERMISSION_GRANTED
                || may_manage_modes(caller, store)
        }
        None => true,
    }
}

fn app_ops_security_error(caller: u32, permission: &str) -> ServiceError {
    ServiceError::android(
        crate::exception::EX_SECURITY,
        format!("uid {caller} does not have {permission}."),
    )
}

fn query_int_array_arg(args: &[Value], index: usize) -> Option<Vec<i32>> {
    match args.get(index) {
        Some(Value::IntArray(Some(values))) => Some(values.clone()),
        _ => None,
    }
}

fn ops_filter_permits(ops: Option<&[i32]>, code: i32) -> bool {
    ops.map_or(true, |ops| ops.contains(&code))
}

struct AppOpsWatcher {
    binder: BinderId,
    op: i32,
    package: Option<String>,
    pid: i32,
}

/// `IAppOpsService` handler.
pub struct AppOpsService {
    state: Arc<Mutex<AppOpsState>>,
    store: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    watchers: Vec<AppOpsWatcher>,
    retained: Vec<BinderId>,
    released: Vec<BinderId>,
}

impl AppOpsService {
    /// Wrap shared state without a session permission table.
    #[must_use]
    pub fn new(state: Arc<Mutex<AppOpsState>>) -> Self {
        Self {
            state,
            store: None,
            watchers: Vec::new(),
            retained: Vec::new(),
            released: Vec::new(),
        }
    }

    /// Wrap shared state with the session's live permission table.
    #[must_use]
    pub fn with_store(
        state: Arc<Mutex<AppOpsState>>,
        store: Arc<Mutex<crate::permissions::PermissionStore>>,
    ) -> Self {
        Self {
            state,
            store: Some(store),
            watchers: Vec::new(),
            retained: Vec::new(),
            released: Vec::new(),
        }
    }

    /// Record a manifest/install permission grant for the legacy standalone
    /// service (no attached `PermissionStore`).
    pub fn grant_permission(&mut self, permission: impl Into<String>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .granted_permissions
            .push(permission.into());
    }

    /// The current legacy grant set, exposed so the boot report and tests can
    /// inspect the decision input instead of assuming a default allow.
    #[must_use]
    pub fn granted_permissions(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .granted_permissions
            .clone()
    }

    fn record_check(&self, code: i32, uid: i32, package: &str) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .checks
            .push((code, uid, package.to_string()));
    }

    fn effective_switch(code: i32) -> i32 {
        let switch = APP_OPS[code as usize].switch_code;
        if switch < 0 {
            code
        } else {
            i32::from(switch)
        }
    }

    fn mode_for(
        &self,
        code: i32,
        uid: i32,
        package: &str,
        store: Option<&crate::permissions::PermissionStore>,
    ) -> i32 {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        mode_for_with_state(&state, code, uid, package, store)
    }

    /// The mode of one app op for `IPermissionChecker.checkOp`, which runs in the
    /// system server and so does not test who the caller is.
    pub(crate) fn mode_for_checker(
        store: &crate::permissions::PermissionStore,
        state: Option<&AppOpsState>,
        code: i32,
        uid: i32,
        package: &str,
    ) -> Result<i32> {
        check_operation_range(code)?;
        if !package_valid_for_uid(store, uid, package) {
            return Ok(MODE_ERRORED);
        }
        Ok(match state {
            Some(state) => mode_for_with_state(state, code, uid, package, Some(store)),
            None => {
                let empty = AppOpsState::new();
                mode_for_with_state(&empty, code, uid, package, Some(store))
            }
        })
    }

    fn check_mode(&self, code: i32, uid: i32, package: &str) -> i32 {
        let guard = self
            .store
            .as_ref()
            .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let store = guard.as_deref();
        if let Some(store) = store {
            let may_ask = caller_may_act_for(uid, store)
                || may_manage_modes(raydo_parcel::calling_uid(), store);
            if !may_ask || !package_valid_for_uid(store, uid, package) {
                return MODE_ERRORED;
            }
        }
        self.mode_for(code, uid, package, store)
    }

    fn check_package(&self, uid: i32, package: &str) -> i32 {
        let Some(store) = self.store.as_ref() else {
            return MODE_ERRORED;
        };
        let store = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !caller_may_act_for(uid, &store) || !package_valid_for_uid(&store, uid, package) {
            return MODE_ERRORED;
        }
        MODE_ALLOWED
    }
}

/// The binder caller may ask about `uid` only for itself or with the privileged
/// app-op stats permission (root/system are the session's service identities).
fn caller_may_act_for(uid: i32, store: &crate::permissions::PermissionStore) -> bool {
    let caller = raydo_parcel::calling_uid();
    if caller == uid as u32 {
        return true;
    }
    let caller_app_id = caller % 100_000;
    if caller_app_id == 0 || caller_app_id == 1000 {
        return true;
    }
    store.check_uid_permission(caller, "android.permission.UPDATE_APP_OPS_STATS")
        == crate::permissions::PERMISSION_GRANTED
}

/// `MANAGE_APP_OPS_MODES` is a signature permission: the system, the shell and
/// the Settings app hold it. An app cannot give itself all-files access.
fn may_manage_modes(caller: u32, store: &crate::permissions::PermissionStore) -> bool {
    matches!(caller % 100_000, 0 | 1000 | 2000)
        || store.package_for_uid(caller).as_deref() == Some("com.android.settings")
        || store.check_uid_permission(caller, "android.permission.MANAGE_APP_OPS_MODES")
            == crate::permissions::PERMISSION_GRANTED
}

/// Validate the requested package against the published UID table. Root and
/// system keep their AOSP special package names; an app must name a package the
/// package manager assigned to that uid.
fn package_valid_for_uid(
    store: &crate::permissions::PermissionStore,
    uid: i32,
    package: &str,
) -> bool {
    if package.is_empty() {
        return false;
    }
    let Ok(uid) = u32::try_from(uid) else {
        return false;
    };
    let app_id = uid % 100_000;
    if app_id == 0 {
        return package == "root"
            || package == "android"
            || store.package_belongs_to_uid(uid, package);
    }
    if app_id == 1000 {
        return package == "android"
            || package == "system"
            || store.package_belongs_to_uid(uid, package);
    }
    store.package_belongs_to_uid(uid, package)
}

impl AppOpsService {
    fn app_op_changed(
        &self,
        code: i32,
        affected_uid: i32,
        package: &str,
    ) -> Vec<PendingDelivery> {
        let switch = Self::effective_switch(code);
        let mut out = Vec::new();
        for watcher in &self.watchers {
            if watcher.op != -1 && watcher.op != code && watcher.op != switch {
                continue;
            }
            if watcher
                .package
                .as_deref()
                .is_some_and(|watched| watched != package)
            {
                continue;
            }
            let mut data = Parcel::new();
            if data
                .write_interface_token("com.android.internal.app.IAppOpsCallback")
                .is_err()
            {
                continue;
            }
            data.write_int32(watcher.op.max(code));
            let _ = data.write_int32(affected_uid);
            let _ = data.write_string16(package);
            out.push(PendingDelivery {
                target: watcher.binder,
                interface: "com.android.internal.app.IAppOpsCallback".to_string(),
                code: 1,
                method: "opChanged".to_string(),
                data,
            });
        }
        out
    }
}

impl ServiceObject for AppOpsService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "com.android.internal.app.IAppOpsService" {
            return Err(unsupported(interface, method));
        }
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            "checkOperation" | "checkOperationRaw" => {
                let code = int_arg(args, 0);
                let uid = int_arg(args, 1);
                let package = str_arg(args, 2);
                check_operation_range(code)?;
                self.record_check(code, uid, &package);
                vec![Value::Int(self.check_mode(code, uid, &package))]
            }
            "checkAudioOperation" => {
                let code = int_arg(args, 0);
                let uid = int_arg(args, 2);
                let package = str_arg(args, 3);
                check_operation_range(code)?;
                self.record_check(code, uid, &package);
                vec![Value::Int(self.check_mode(code, uid, &package))]
            }
            "checkPackage" => {
                let uid = int_arg(args, 0);
                let package = str_arg(args, 1);
                vec![Value::Int(self.check_package(uid, &package))]
            }
            "shouldCollectNotes" => {
                let code = int_arg(args, 0);
                let collect = if let Some(store) = &self.store {
                    let store = store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    should_collect_notes_with(code, |permission| {
                        store.permission_protection_level(permission)
                    })?
                } else {
                    should_collect_notes_with(
                        code,
                        crate::permission_catalog::platform_protection_level,
                    )?
                };
                vec![Value::Bool(collect)]
            }
            // Direct note/start answer with SyncNotedAppOp. Proxy calls
            // resolve both actors; mode mutation remains unsupported.
            "noteOperation" => {
                let code = direct_int_arg(args, 0, interface, method)?;
                let uid = direct_int_arg(args, 1, interface, method)?;
                let package = direct_nullable_str_arg(args, 2, interface, method)?;
                let attribution_tag = direct_nullable_str_arg(args, 3, interface, method)?;
                check_operation_range(code)?;
                let mode = self.check_mode(code, uid, package.as_deref().unwrap_or(""));
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .notes
                    .push((code, uid, package.clone().unwrap_or_default()));
                vec![Value::TypedObject(crate::parcelable::sync_noted_app_op(
                    mode,
                    code,
                    attribution_tag.as_deref(),
                    package.as_deref(),
                ))]
            }
            "startOperation" => {
                let token = direct_token_arg(args, 0, interface, method)?;
                let code = direct_int_arg(args, 1, interface, method)?;
                let uid = direct_int_arg(args, 2, interface, method)?;
                let package = direct_nullable_str_arg(args, 3, interface, method)?;
                let attribution_tag = direct_nullable_str_arg(args, 4, interface, method)?;
                check_operation_range(code)?;
                let mode = self.check_mode(code, uid, package.as_deref().unwrap_or(""));
                {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.notes
                        .push((code, uid, package.clone().unwrap_or_default()));
                    if mode == MODE_ALLOWED {
                        st.active_starts.push(AppOpStart {
                            token,
                            code,
                            uid,
                            package: package.clone().unwrap_or_default(),
                            attribution_tag: attribution_tag.clone(),
                        });
                    }
                }
                vec![Value::TypedObject(crate::parcelable::sync_noted_app_op(
                    mode,
                    code,
                    attribution_tag.as_deref(),
                    package.as_deref(),
                ))]
            }
            "finishOperation" => {
                let token = direct_token_arg(args, 0, interface, method)?;
                let code = direct_int_arg(args, 1, interface, method)?;
                let uid = direct_int_arg(args, 2, interface, method)?;
                let package = direct_nullable_str_arg(args, 3, interface, method)?;
                let attribution_tag = direct_nullable_str_arg(args, 4, interface, method)?;
                check_operation_range(code)?;
                let package_key = package.clone().unwrap_or_default();
                let authorized = if let Some(store) = &self.store {
                    let store = store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    caller_may_act_for(uid, &store)
                        && package_valid_for_uid(&store, uid, &package_key)
                } else {
                    true
                };
                if authorized {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(index) = st.active_starts.iter().rposition(|open| {
                        open.token == token
                            && open.code == code
                            && open.uid == uid
                            && open.package == package_key
                            && open.attribution_tag == attribution_tag
                    }) {
                        st.active_starts.remove(index);
                    }
                }
                Vec::new()
            }
            "noteProxyOperation" => {
                let code = direct_int_arg(args, 0, interface, method)?;
                let source = direct_attribution_source_arg(args, 1, interface, method)?;
                let _should_collect_async =
                    direct_bool_arg(args, 2, interface, method)?;
                let _message = direct_nullable_str_arg(args, 3, interface, method)?;
                let _should_collect_message =
                    direct_bool_arg(args, 4, interface, method)?;
                let skip_requested = direct_bool_arg(args, 5, interface, method)?;
                check_operation_range(code)?;
                let proxied = proxy_chain_hop(&source, interface, method)?;
                let proxied_tag = proxied.attribution_tag.clone();
                let proxied_package = proxied.package_name.clone();
                let plan = {
                    let guard = self
                        .store
                        .as_ref()
                        .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                    let store = guard.as_deref();
                    verify_incoming_proxy_uid(&source, store)?;
                    verify_incoming_proxy_pid(&source)?;
                    let skip =
                        resolve_skip_proxy_operation(skip_requested, &source, store)?;
                    if !proxy_actor_package_valid(
                        store,
                        source.uid,
                        source.package_name.as_deref(),
                    ) || !proxy_actor_package_valid(
                        store,
                        proxied.uid,
                        proxied.package_name.as_deref(),
                    ) {
                        None
                    } else {
                        let proxy_package =
                            source.package_name.clone().unwrap_or_default();
                        let proxied_package =
                            proxied.package_name.clone().unwrap_or_default();
                        let proxy_mode =
                            self.mode_for(code, source.uid, &proxy_package, store);
                        let proxied_mode =
                            self.mode_for(code, proxied.uid, &proxied_package, store);
                        if skip {
                            Some((
                                proxied_mode,
                                vec![(code, proxied.uid, proxied_package)],
                            ))
                        } else if proxy_mode != MODE_ALLOWED {
                            Some((
                                proxy_mode,
                                vec![(code, source.uid, proxy_package)],
                            ))
                        } else {
                            Some((
                                proxied_mode,
                                vec![
                                    (code, source.uid, proxy_package),
                                    (code, proxied.uid, proxied_package),
                                ],
                            ))
                        }
                    }
                };
                let (mode, notes) = match plan {
                    Some((mode, notes)) => (mode, notes),
                    None => (MODE_ERRORED, Vec::new()),
                };
                if !notes.is_empty() {
                    self.state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .notes
                        .extend(notes);
                }
                vec![Value::TypedObject(crate::parcelable::sync_noted_app_op(
                    mode,
                    code,
                    proxied_tag.as_deref(),
                    proxied_package.as_deref(),
                ))]
            }
            "startProxyOperation" => {
                let token = direct_token_arg(args, 0, interface, method)?;
                let code = direct_int_arg(args, 1, interface, method)?;
                let source = direct_attribution_source_arg(args, 2, interface, method)?;
                let start_if_mode_default =
                    direct_bool_arg(args, 3, interface, method)?;
                let _should_collect_async =
                    direct_bool_arg(args, 4, interface, method)?;
                let _message = direct_nullable_str_arg(args, 5, interface, method)?;
                let _should_collect_message =
                    direct_bool_arg(args, 6, interface, method)?;
                let skip_requested = direct_bool_arg(args, 7, interface, method)?;
                let proxy_flags = direct_int_arg(args, 8, interface, method)?;
                let proxied_flags = direct_int_arg(args, 9, interface, method)?;
                let chain_id = direct_int_arg(args, 10, interface, method)?;
                check_operation_range(code)?;
                validate_attribution_flags(proxy_flags, "proxyAttributionFlags", interface, method)?;
                validate_attribution_flags(
                    proxied_flags,
                    "proxiedAttributionFlags",
                    interface,
                    method,
                )?;
                validate_attribution_chain_id(chain_id, interface, method)?;
                let proxied = proxy_chain_hop(&source, interface, method)?;
                let proxied_tag = proxied.attribution_tag.clone();
                let proxied_package = proxied.package_name.clone();
                let proxy_tag = source.attribution_tag.clone();
                let proxy_package = source.package_name.clone();
                let plan: (
                    i32,
                    Option<String>,
                    Option<String>,
                    Vec<(i32, i32, String)>,
                    Vec<AppOpStart>,
                ) = {
                    let guard = self
                        .store
                        .as_ref()
                        .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                    let store = guard.as_deref();
                    verify_incoming_proxy_uid(&source, store)?;
                    verify_incoming_proxy_pid(&source)?;
                    let skip =
                        resolve_skip_proxy_operation(skip_requested, &source, store)?;
                    if !proxy_actor_package_valid(
                        store,
                        source.uid,
                        source.package_name.as_deref(),
                    ) || !proxy_actor_package_valid(
                        store,
                        proxied.uid,
                        proxied.package_name.as_deref(),
                    ) {
                        (
                            MODE_ERRORED,
                            proxied_tag.clone(),
                            proxied_package.clone(),
                            Vec::new(),
                            Vec::new(),
                        )
                    } else {
                        let proxy_package_key =
                            source.package_name.clone().unwrap_or_default();
                        let proxied_package_key =
                            proxied.package_name.clone().unwrap_or_default();
                        let proxy_mode = self.mode_for(
                            code,
                            source.uid,
                            &proxy_package_key,
                            store,
                        );
                        let proxied_mode = self.mode_for(
                            code,
                            proxied.uid,
                            &proxied_package_key,
                            store,
                        );
                        if skip {
                            let should_start = should_start_for_mode(
                                proxied_mode,
                                start_if_mode_default,
                            );
                            let notes = vec![(
                                code,
                                proxied.uid,
                                proxied_package_key.clone(),
                            )];
                            let starts = if should_start {
                                vec![AppOpStart {
                                    token,
                                    code,
                                    uid: proxied.uid,
                                    package: proxied_package_key.clone(),
                                    attribution_tag: proxied_tag.clone(),
                                }]
                            } else {
                                Vec::new()
                            };
                            (
                                proxied_mode,
                                proxied_tag.clone(),
                                Some(proxied_package_key.clone()),
                                notes,
                                starts,
                            )
                        } else if !should_start_for_mode(
                            proxied_mode,
                            start_if_mode_default,
                        ) {
                            (
                                proxied_mode,
                                proxied_tag.clone(),
                                Some(proxied_package_key.clone()),
                                Vec::new(),
                                Vec::new(),
                            )
                        } else if !should_start_for_mode(
                            proxy_mode,
                            start_if_mode_default,
                        ) {
                            (
                                proxy_mode,
                                proxy_tag.clone(),
                                Some(proxy_package_key.clone()),
                                Vec::new(),
                                Vec::new(),
                            )
                        } else {
                            let notes = vec![
                                (code, source.uid, proxy_package_key.clone()),
                                (code, proxied.uid, proxied_package_key.clone()),
                            ];
                            let starts = vec![
                                AppOpStart {
                                    token,
                                    code,
                                    uid: source.uid,
                                    package: proxy_package_key.clone(),
                                    attribution_tag: proxy_tag.clone(),
                                },
                                AppOpStart {
                                    token,
                                    code,
                                    uid: proxied.uid,
                                    package: proxied_package_key.clone(),
                                    attribution_tag: proxied_tag.clone(),
                                },
                            ];
                            (
                                proxied_mode,
                                proxied_tag.clone(),
                                Some(proxied_package_key.clone()),
                                notes,
                                starts,
                            )
                        }
                    }
                };
                let (mode, reply_tag, reply_package, notes, starts) = plan;
                if !notes.is_empty() || !starts.is_empty() {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.notes.extend(notes);
                    st.active_starts.extend(starts);
                }
                vec![Value::TypedObject(crate::parcelable::sync_noted_app_op(
                    mode,
                    code,
                    reply_tag.as_deref(),
                    reply_package.as_deref(),
                ))]
            }
            "finishProxyOperation" => {
                let token = direct_token_arg(args, 0, interface, method)?;
                let code = direct_int_arg(args, 1, interface, method)?;
                let source = direct_attribution_source_arg(args, 2, interface, method)?;
                let skip_requested = direct_bool_arg(args, 3, interface, method)?;
                check_operation_range(code)?;
                let proxied = proxy_chain_hop(&source, interface, method)?;
                let removal = {
                    let guard = self
                        .store
                        .as_ref()
                        .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                    let store = guard.as_deref();
                    verify_incoming_proxy_uid(&source, store)?;
                    verify_incoming_proxy_pid(&source)?;
                    let skip =
                        resolve_skip_proxy_operation(skip_requested, &source, store)?;
                    if !proxy_actor_package_valid(
                        store,
                        source.uid,
                        source.package_name.as_deref(),
                    ) || !proxy_actor_package_valid(
                        store,
                        proxied.uid,
                        proxied.package_name.as_deref(),
                    ) {
                        None
                    } else {
                        Some((
                            skip,
                            source.package_name.clone().unwrap_or_default(),
                            source.attribution_tag.clone(),
                            proxied.package_name.clone().unwrap_or_default(),
                            proxied.attribution_tag.clone(),
                        ))
                    }
                };
                if let Some((skip, proxy_package, proxy_tag, proxied_package, proxied_tag)) =
                    removal
                {
                    let mut st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !skip {
                        remove_matching_start(
                            &mut st.active_starts,
                            token,
                            code,
                            source.uid,
                            &proxy_package,
                            proxy_tag.as_deref(),
                        );
                    }
                    remove_matching_start(
                        &mut st.active_starts,
                        token,
                        code,
                        proxied.uid,
                        &proxied_package,
                        proxied_tag.as_deref(),
                    );
                }
                Vec::new()
            }
            "reportRuntimeAppOpAccessMessageAndGetConfig" => {
                let _package = direct_nullable_str_arg(args, 0, interface, method)?;
                let noted = args.get(1);
                let valid_note = matches!(
                    noted,
                    Some(Value::TypedObject(parcelable))
                        if parcelable.class()
                            == Some(crate::parcelable::SYNC_NOTED_APP_OP_CLASS)
                );
                if !valid_note {
                    return Err(direct_bad_arg(
                        interface,
                        method,
                        1,
                        "SyncNotedAppOp",
                        noted,
                    ));
                }
                let _stack_trace = direct_nullable_str_arg(args, 2, interface, method)?;
                // Raydo does not collect runtime app-op access messages. Return a
                // disabled sampling config (`OP_NONE`, no window, expiration
                // beyond any boot) so the framework stops asking.
                vec![Value::TypedObject(crate::value::Parcelable::ordered(
                    "com.android.internal.app.MessageSamplingConfig",
                    vec![
                        Value::Int(-1),
                        Value::Int(0),
                        Value::Long(i64::MAX),
                    ],
                ))]
            }
            "getUidOps" => {
                let uid = int_arg(args, 0);
                let ops = query_int_array_arg(args, 1);
                let guard = self
                    .store
                    .as_ref()
                    .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                let store = guard.as_deref();
                if !caller_has_get_app_ops_stats(store) {
                    return Err(app_ops_security_error(
                        raydo_parcel::calling_uid(),
                        "android.permission.GET_APP_OPS_STATS",
                    ));
                }
                let entries = {
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state
                        .uid_modes
                        .iter()
                        .filter(|((entry_uid, op), _)| {
                            *entry_uid == uid && ops_filter_permits(ops.as_deref(), *op)
                        })
                        .map(|((_, op), mode)| (*op, *mode))
                        .collect::<Vec<_>>()
                };
                if entries.is_empty() {
                    vec![Value::List(None)]
                } else {
                    vec![Value::List(Some(vec![Value::Parcelable(
                        crate::parcelable::app_ops_package_ops(None, uid, &entries),
                    )]))]
                }
            }
            "getOpsForPackage" => {
                let uid = int_arg(args, 0);
                let package = str_arg(args, 1);
                let ops = query_int_array_arg(args, 2);
                let guard = self
                    .store
                    .as_ref()
                    .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                let store = guard.as_deref();
                let caller = raydo_parcel::calling_uid();
                let own = caller == uid as u32
                    && match store {
                        Some(store) => package_valid_for_uid(store, uid, &package),
                        None => !package.is_empty(),
                    };
                if !own && !caller_has_get_app_ops_stats(store) {
                    return Err(app_ops_security_error(
                        caller,
                        "android.permission.GET_APP_OPS_STATS",
                    ));
                }
                let entries = {
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state
                        .package_modes
                        .iter()
                        .filter(|((entry_uid, entry_package, op), _)| {
                            *entry_uid == uid
                                && entry_package == &package
                                && ops_filter_permits(ops.as_deref(), *op)
                        })
                        .map(|((_, _, op), mode)| (*op, *mode))
                        .collect::<Vec<_>>()
                };
                if entries.is_empty() {
                    vec![Value::List(None)]
                } else {
                    vec![Value::List(Some(vec![Value::Parcelable(
                        crate::parcelable::app_ops_package_ops(Some(&package), uid, &entries),
                    )]))]
                }
            }
            "getPackagesForOps" => {
                let ops = query_int_array_arg(args, 0);
                let guard = self
                    .store
                    .as_ref()
                    .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                let store = guard.as_deref();
                let has_all = caller_has_get_app_ops_stats(store);
                let caller = raydo_parcel::calling_uid();
                let groups = {
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let mut grouped: BTreeMap<(i32, String), Vec<(i32, i32)>> = BTreeMap::new();
                    for ((uid, package, op), mode) in &state.package_modes {
                        if !has_all && *uid as u32 != caller {
                            continue;
                        }
                        if !ops_filter_permits(ops.as_deref(), *op) {
                            continue;
                        }
                        grouped
                            .entry((*uid, package.clone()))
                            .or_default()
                            .push((*op, *mode));
                    }
                    grouped
                        .into_iter()
                        .map(|((uid, package), entries)| {
                            Value::Parcelable(crate::parcelable::app_ops_package_ops(
                                Some(&package),
                                uid,
                                &entries,
                            ))
                        })
                        .collect::<Vec<_>>()
                };
                if groups.is_empty() {
                    vec![Value::List(None)]
                } else {
                    vec![Value::List(Some(groups))]
                }
            }
            "startWatchingMode" | "startWatchingModeWithFlags" => {
                let op = int_arg(args, 0);
                if op != -1 {
                    check_operation_range(op)?;
                }
                let package = args.get(1).and_then(Value::as_str).map(str::to_string);
                let flags = if method.name == "startWatchingModeWithFlags" {
                    int_arg(args, 2)
                } else {
                    0
                };
                let callback_index = if method.name == "startWatchingModeWithFlags" {
                    3
                } else {
                    2
                };
                let callback = args.get(callback_index).and_then(Value::as_binder);
                if let Some(binder) = callback {
                    let watch_op = if op == -1 {
                        -1
                    } else if (flags & 2) != 0 {
                        Self::effective_switch(op)
                    } else {
                        op
                    };
                    let pid = raydo_parcel::calling_pid();
                    let existing = self
                        .watchers
                        .iter()
                        .position(|watcher| watcher.binder == binder);
                    if let Some(index) = existing {
                        self.watchers.remove(index);
                    } else {
                        self.retained.push(binder);
                    }
                    self.watchers.push(AppOpsWatcher {
                        binder,
                        op: watch_op,
                        package,
                        pid,
                    });
                }
                Vec::new()
            }
            "stopWatchingMode" => {
                if let Some(binder) = args.first().and_then(Value::as_binder) {
                    if let Some(index) = self
                        .watchers
                        .iter()
                        .position(|watcher| watcher.binder == binder)
                    {
                        self.watchers.remove(index);
                        self.released.push(binder);
                    }
                }
                Vec::new()
            }
            "setMode" | "setUidMode" => {
                let code = int_arg(args, 0);
                let uid = int_arg(args, 1);
                let is_set_mode = method.name == "setMode";
                let (named, mode) = if is_set_mode {
                    (Some(str_arg(args, 2)), int_arg(args, 3))
                } else {
                    (None, int_arg(args, 2))
                };
                check_operation_range(code)?;
                check_app_op_mode_value(mode)?;
                let switch = Self::effective_switch(code);
                let mut guard = self.store.as_ref().map(|store| {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                });
                let package_for_record;
                let packages_for_uid;
                {
                    let store = guard.as_deref();
                    enforce_manage_app_ops_modes(store)?;
                    if is_set_mode {
                        let package = named.unwrap_or_default();
                        let valid = match store {
                            Some(store) => package_valid_for_uid(store, uid, &package),
                            None => !package.is_empty(),
                        };
                        if !valid {
                            return Err(ServiceError::android(
                                crate::exception::EX_SECURITY,
                                format!("Package {package} does not belong to {uid}"),
                            ));
                        }
                        package_for_record = package;
                        packages_for_uid = Vec::new();
                    } else {
                        let packages = store
                            .map(|store| store.packages_for_uid(uid as u32))
                            .unwrap_or_default();
                        let record = packages
                            .first()
                            .cloned()
                            .or_else(|| store.and_then(|store| store.package_for_uid(uid as u32)))
                            .unwrap_or_default();
                        package_for_record = record;
                        packages_for_uid = packages;
                    }
                }
                if switch == OP_MANAGE_EXTERNAL_STORAGE {
                    if let Some(store) = guard.as_deref_mut() {
                        if is_set_mode {
                            store
                                .set_all_files_access(&package_for_record, mode == MODE_ALLOWED);
                        } else if packages_for_uid.is_empty() {
                            if let Some(package) = store.package_for_uid(uid as u32) {
                                store.set_all_files_access(&package, mode == MODE_ALLOWED);
                            }
                        } else {
                            for package in &packages_for_uid {
                                store.set_all_files_access(package, mode == MODE_ALLOWED);
                            }
                        }
                    }
                }
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if is_set_mode {
                        let key = (uid, package_for_record.clone(), switch);
                        if mode == MODE_DEFAULT {
                            state.package_modes.remove(&key);
                        } else {
                            state.package_modes.insert(key, mode);
                        }
                    } else {
                        let key = (uid, switch);
                        if mode == MODE_DEFAULT {
                            state.uid_modes.remove(&key);
                        } else {
                            state.uid_modes.insert(key, mode);
                        }
                    }
                    state
                        .mode_changes
                        .push((code, uid, mode, package_for_record.clone()));
                }
                if !package_for_record.is_empty() {
                    deliveries = self.app_op_changed(code, uid, &package_for_record);
                }
                Vec::new()
            }
            "resetAllModes" => {
                let req_user = int_arg(args, 0);
                let req_package = match args.get(1) {
                    Some(Value::Str(opt)) | Some(Value::Str8(opt)) => opt.clone(),
                    _ => None,
                };
                if !matches!(req_user, -2 | -1 | 0) {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Bad user #{req_user}"),
                    ));
                }
                let package_filter = req_package.filter(|name| !name.is_empty());
                let user_filter = (req_user != -1).then_some(0);
                let mut guard = self.store.as_ref().map(|store| {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                });
                {
                    let store = guard.as_deref();
                    enforce_manage_app_ops_modes(store)?;
                }
                let uid_filter = package_filter
                    .as_deref()
                    .and_then(|package| {
                        guard
                            .as_deref()
                            .and_then(|store| store.uid_for_package(package))
                    })
                    .and_then(|uid| i32::try_from(uid).ok());
                if let Some(store) = guard.as_deref_mut() {
                    match package_filter.as_deref() {
                        Some(package) => {
                            if store.all_files_access(package) {
                                store.set_all_files_access(package, false);
                            }
                        }
                        None => store.clear_all_files_access(),
                    }
                }
                {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let user_matches = |uid: i32| {
                        user_filter.map_or(true, |user| uid.div_euclid(100_000) == user)
                    };
                    match package_filter.as_deref() {
                        Some(package) => {
                            state.package_modes.retain(|(uid, name, _), _| {
                                !(name == package && user_matches(*uid))
                            });
                            if let Some(uid) = uid_filter {
                                state.uid_modes.retain(|(entry_uid, _), _| *entry_uid != uid);
                            }
                        }
                        None => {
                            state.package_modes.retain(|(uid, _, _), _| !user_matches(*uid));
                            state.uid_modes.retain(|(uid, _), _| !user_matches(*uid));
                        }
                    }
                }
                Vec::new()
            }
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult { reply, deliveries })
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.retained)
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        std::mem::take(&mut self.released)
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.retained.clear();
        std::mem::take(&mut self.watchers)
            .into_iter()
            .map(|watcher| watcher.binder)
            .collect()
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        let (dead, live): (Vec<_>, Vec<_>) = std::mem::take(&mut self.watchers)
            .into_iter()
            .partition(|watcher| watcher.pid == pid);
        self.watchers = live;
        dead.into_iter().map(|watcher| watcher.binder).collect()
    }
}

// ---------------------------------------------------------------------------
// IPermissionManager
// ---------------------------------------------------------------------------

/// `IPermissionManager` state (nothing granted at runtime; manifest
/// permissions are answered by the PMS).
#[derive(Debug, Default)]
pub struct PermissionState {
    /// Recorded runtime-permission mutations.
    pub mutations: Vec<(String, String, i32)>,
    /// Registered attribution sources: `(token binder id, source identity)`.
    pub attribution_sources: Vec<(Option<u64>, String)>,
}

pub(crate) fn attribution_source_identity(
    source: &crate::parcelable::AttributionSourceData,
) -> String {
    let mut identity = format!(
        "{}|{}|{}|{}",
        source.pid,
        source.uid,
        source.package_name.as_deref().unwrap_or_default(),
        source.attribution_tag.as_deref().unwrap_or_default()
    );
    if let Some(next) = source.next.as_deref() {
        identity.push('>');
        identity.push_str(&attribution_source_identity(next));
    }
    identity
}

impl PermissionState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// `IPermissionManager` handler.
pub struct PermissionService {
    state: Arc<Mutex<PermissionState>>,
    /// The session's one permission table. `checkUidPermission` (the
    /// `Context.checkCallingPermission` path) is a *uid* question, and the grant
    /// table is where its answer lives (BINDERPID).
    store: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
}

impl PermissionService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<PermissionState>>) -> Self {
        Self { state, store: None }
    }

    /// [`Self::new`] with the session's shared permission table, so the
    /// per-uid check (`checkUidPermission`) answers from the same grants the
    /// package manager and the `system.permissions` module read.
    #[must_use]
    pub fn with_store(
        state: Arc<Mutex<PermissionState>>,
        store: Arc<Mutex<crate::permissions::PermissionStore>>,
    ) -> Self {
        Self {
            state,
            store: Some(store),
        }
    }
}

impl ServiceObject for PermissionService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.permission.IPermissionManager" {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            "getPermissionFlags" => vec![Value::Int(0)],
            "shouldShowRequestPermissionRationale" => vec![Value::Bool(false)],
            // `checkUidPermission(int uid, String permission, int deviceId)`:
            // `Context.checkCallingPermission`/`checkPermission` reach it via
            // `ActivityManager.checkComponentPermission`. Without the shared
            // table this host cannot answer a per-uid question at all, so it
            // says so instead of fabricating a grant.
            "checkUidPermission" => {
                let Some(store) = self.store.as_ref() else {
                    return Err(unsupported(interface, method));
                };
                let uid = int_arg(args, 0);
                let permission = str_arg(args, 1);
                let answer = store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .check_uid_permission(uid as u32, &permission);
                vec![Value::Int(answer)]
            }
            "registerAttributionSource" => {
                let Some(source) = args.first().map(|value| {
                    crate::parcelable::attribution_source_state_data(value).map_err(|detail| {
                        ServiceError::BadRequest {
                            interface: interface.to_string(),
                            method: method.name.clone(),
                            detail,
                        }
                    })
                }) else {
                    return Err(unsupported(interface, method));
                };
                let source = source?;
                let token = source.token.map(|binder| binder.0);
                let identity = attribution_source_identity(&source);
                if let Some(store) = self.store.as_ref() {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .register_attribution_source(token, identity);
                } else {
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.attribution_sources.retain(|(id, _)| *id != token);
                    state.attribution_sources.push((token, identity));
                }
                Vec::new()
            }
            "isRegisteredAttributionSource" => {
                let Some(source) = args.first().map(|value| {
                    crate::parcelable::attribution_source_state_data(value).map_err(|detail| {
                        ServiceError::BadRequest {
                            interface: interface.to_string(),
                            method: method.name.clone(),
                            detail,
                        }
                    })
                }) else {
                    return Err(unsupported(interface, method));
                };
                let source = source?;
                let token = source.token.map(|binder| binder.0);
                let identity = attribution_source_identity(&source);
                let registered = if let Some(store) = self.store.as_ref() {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_attribution_source_registered(token, &identity)
                } else {
                    self.state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .attribution_sources
                        .iter()
                        .any(|(id, known)| *id == token && *known == identity)
                };
                vec![Value::Bool(registered)]
            }
            "isPermissionRevokedByPolicy" => vec![Value::Bool(false)],
            "revokePostNotificationPermissionWithoutKillForTest" => {
                let package = str_arg(args, 0);
                if let Some(store) = self.store.as_ref() {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .revoke_post_notification_without_kill(&package);
                }
                Vec::new()
            }
            "getAllowlistedRestrictedPermissions" | "getSplitPermissions" => {
                vec![Value::List(Some(Vec::new()))]
            }
            "getAutoRevokeExemptionRequestedPackages"
            | "getAutoRevokeExemptionGrantedPackages"
            | "getEnabledNotificationListenerPackages" => vec![Value::List(Some(Vec::new()))],
            "isAutoRevokeExempted" => vec![Value::Bool(false)],
            "grantRuntimePermission" | "revokeRuntimePermission" => {
                let package = str_arg(args, 0);
                let permission = str_arg(args, 1);
                let user = int_arg(args, 2);
                self.state
                    .lock()
                    .unwrap()
                    .mutations
                    .push((package, permission, user));
                return Err(unsupported(interface, method));
            }
            "updatePermissionFlags" | "updatePermissionFlagsForAllApps" => {
                let package = str_arg(args, 0);
                let permission = str_arg(args, 1);
                let user = int_arg(args, 4);
                self.state
                    .lock()
                    .unwrap()
                    .mutations
                    .push((package, permission, user));
                return Err(unsupported(interface, method));
            }
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IUserManager
// ---------------------------------------------------------------------------

/// `IUserManager` state: exactly one user (id 0, `Raydo`).
#[derive(Debug)]
pub struct UserState {
    /// `UserInfo.id` of the only user (0 = `USER_SYSTEM`).
    pub user_id: i32,
    /// User name.
    pub name: String,
    /// Recorded create/remove/rename requests (all unsupported).
    pub mutations: Vec<String>,
}

impl UserState {
    /// The single-user Raydo state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            user_id: USER_SYSTEM,
            name: "Raydo".to_string(),
            mutations: Vec::new(),
        }
    }

    /// The single user's `UserInfo` parcelable value.
    pub(crate) fn user_info(&self) -> Value {
        // Single full system user: FLAG_PRIMARY | FLAG_ADMIN | FLAG_INITIALIZED
        // | FLAG_FULL | FLAG_SYSTEM | FLAG_MAIN, matching
        // `UserTypeFactory.getDefaultTypeFullSystem`.
        const USER_FLAGS: i32 = 0x0000_0001
            | 0x0000_0002
            | 0x0000_0010
            | 0x0000_0400
            | 0x0000_0800
            | 0x0000_4000;
        Value::TypedObject(crate::value::Parcelable::ordered(
            "android.content.pm.UserInfo",
            vec![
                Value::Int(self.user_id),
                Value::Str8(Some(self.name.clone())),
                Value::Str8(None),
                Value::Int(USER_FLAGS),
                Value::Str8(Some("android.os.usertype.full.SYSTEM".to_string())),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
                Value::Str8(None),
                Value::Bool(false),
                Value::Bool(false),
                Value::Int(-10000),
                Value::Bool(false),
                Value::Int(-10000),
                Value::Int(0),
            ],
        ))
    }
}

impl Default for UserState {
    fn default() -> Self {
        Self::new()
    }
}

/// `IUserManager` handler.
pub struct UserService {
    state: Arc<Mutex<UserState>>,
}

impl UserService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<UserState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for UserService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.os.IUserManager" {
            return Err(unsupported(interface, method));
        }
        let mut state = self.state.lock().unwrap();
        let reply = match method.name.as_str() {
            "getUserInfo" | "getProfileParent" | "getPrimaryUser" | "getProfileParentId" => {
                if method.name == "getProfileParentId" {
                    vec![Value::Int(state.user_id)]
                } else {
                    vec![state.user_info()]
                }
            }
            "getUsers" | "getProfiles" => vec![Value::List(Some(vec![state.user_info()]))],
            "getProfileIds" => {
                let user = int_arg(args, 0);
                if user == state.user_id {
                    vec![Value::IntArray(Some(vec![state.user_id]))]
                } else {
                    vec![Value::IntArray(Some(Vec::new()))]
                }
            }
            "getMainUserId" | "getBootUser" => {
                vec![Value::Int(state.user_id)]
            }
            "getVisibleUsers" => vec![Value::IntArray(Some(vec![state.user_id]))],
            "getUserName" => vec![Value::Str(Some(state.name.clone()))],
            // Only the one real user (id 0) is unlocked/running/foreground. An
            // unknown id must not be reported as a healthy user: Android
            // returns `false` (or throws) rather than a blanket `true`.
            "isUserUnlocked"
            | "isUserRunning"
            | "isUserForeground"
            | "isUserVisible"
            | "isUserUnlockingOrUnlocked"
            | "isUserNameSet"
            | "isDemoUser"
            | "isAdminUser" => {
                let user = int_arg(args, 0);
                vec![Value::Bool(user == state.user_id)]
            }
            "isSameProfileGroup" => {
                let a = int_arg(args, 0);
                let b = int_arg(args, 1);
                vec![Value::Bool(a == state.user_id && b == state.user_id)]
            }
            "isRestricted"
            | "canHaveRestrictedProfile"
            | "isHeadlessSystemUserMode"
            | "isUserSwitcherEnabled"
            | "hasRestrictedProfiles"
            | "hasBadge" => {
                vec![Value::Bool(false)]
            }
            "getUserRestrictions" | "getApplicationRestrictions" => {
                vec![Value::Bundle(None)]
            }
            "hasUserRestriction" | "hasBaseUserRestriction" | "hasUserRestrictionForUser" => {
                vec![Value::Bool(false)]
            }
            "getUserRestrictionSource" => vec![Value::Int(0)],
            "getUserRestrictionSources" => vec![Value::List(Some(Vec::new()))],
            "isUserOfType" => {
                let user = int_arg(args, 0);
                let user_type = str_arg(args, 1);
                vec![Value::Bool(
                    user == state.user_id && user_type == "android.os.usertype.full.SYSTEM",
                )]
            }
            "getUserSerialNumber" | "getUserHandle" | "getCredentialOwnerProfile" => {
                vec![Value::Int(state.user_id)]
            }
            "getUserCreationTime" | "getUserStartRealtime" | "getUserUnlockRealtime" => {
                vec![Value::Long(0)]
            }
            "getProfileType" => {
                let user = int_arg(args, 0);
                if user == state.user_id {
                    vec![Value::Str(Some(String::new()))]
                } else {
                    vec![Value::Str(None)]
                }
            }
            "createUserWithThrow"
            | "preCreateUserWithThrow"
            | "removeUser"
            | "setUserName"
            | "setUserIcon"
            | "setUserEnabled"
            | "setUserRestriction"
            | "markGuestForDeletion" => {
                state.mutations.push(method.name.clone());
                return Err(unsupported(interface, method));
            }
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IUiModeManager
// ---------------------------------------------------------------------------

pub const MODE_NIGHT_AUTO: i32 = 0;
pub const MODE_NIGHT_NO: i32 = 1;
pub const MODE_NIGHT_YES: i32 = 2;
pub const MODE_NIGHT_CUSTOM: i32 = 3;
pub const MODE_NIGHT_CUSTOM_TYPE_UNKNOWN: i32 = -1;
pub const MODE_NIGHT_CUSTOM_TYPE_SCHEDULE: i32 = 0;
pub const MODE_NIGHT_CUSTOM_TYPE_BEDTIME: i32 = 1;
pub const MODE_ATTENTION_THEME_OVERLAY_OFF: i32 = 1000;
pub const UI_MODE_TYPE_MASK: i32 = 0x0f;
pub const UI_MODE_TYPE_NORMAL: i32 = 1;
pub const UI_MODE_TYPE_CAR: i32 = 3;
pub const UI_MODE_NIGHT_MASK: i32 = 0x30;
pub const UI_MODE_NIGHT_UNDEFINED: i32 = 0x00;
pub const UI_MODE_NIGHT_NO: i32 = 0x10;
pub const UI_MODE_NIGHT_YES: i32 = 0x20;
const DEFAULT_PRIORITY: i32 = 0;
const DISABLE_CAR_MODE_ALL_PRIORITIES: i32 = 0x2;
const PROJECTION_TYPE_NONE: i32 = 0;
const PROJECTION_TYPE_AUTOMOTIVE: i32 = 1;
const DEFAULT_CUSTOM_START_US: i64 = 22 * 3600 * 1_000_000;
const DEFAULT_CUSTOM_END_US: i64 = 6 * 3600 * 1_000_000;
const DAY_US: i64 = 86_400 * 1_000_000;

#[must_use]
pub const fn ui_mode_for_night_mode(night_mode: i32) -> i32 {
    UI_MODE_TYPE_NORMAL
        | if night_mode == MODE_NIGHT_YES {
            UI_MODE_NIGHT_YES
        } else {
            UI_MODE_NIGHT_NO
        }
}

#[derive(Debug)]
pub struct UiModeState {
    pub night_mode: i32,
    pub custom_night_mode_type: i32,
    pub computed_night_mode: bool,
    pub last_bedtime_requested_night_mode: bool,
    pub override_night_mode_on: bool,
    pub override_night_mode_off: bool,
    pub custom_start_us: i64,
    pub custom_end_us: i64,
    pub car_mode_priorities: std::collections::BTreeMap<i32, String>,
    pub car_mode_enabled: bool,
    pub power_save: bool,
    pub cur_ui_mode: i32,
    pub projection_holders: std::collections::BTreeMap<i32, Vec<(String, BinderId)>>,
    pub projection_listeners: Vec<(BinderId, i32)>,
    pub contrast_callbacks: Vec<BinderId>,
    pub last_contrast: Option<f32>,
    pub app_night_modes: std::collections::BTreeMap<u32, i32>,
    pub pending_app_ui_mode: Option<(u32, i32)>,
    pub mutations: Vec<String>,
}

impl UiModeState {
    #[must_use]
    pub fn new() -> Self {
        Self::new_with_night_mode(MODE_NIGHT_NO)
    }

    #[must_use]
    pub fn new_with_night_mode(night_mode: i32) -> Self {
        let computed = night_mode == MODE_NIGHT_YES;
        Self {
            night_mode,
            custom_night_mode_type: MODE_NIGHT_CUSTOM_TYPE_UNKNOWN,
            computed_night_mode: computed,
            last_bedtime_requested_night_mode: false,
            override_night_mode_on: false,
            override_night_mode_off: false,
            custom_start_us: DEFAULT_CUSTOM_START_US,
            custom_end_us: DEFAULT_CUSTOM_END_US,
            car_mode_priorities: std::collections::BTreeMap::new(),
            car_mode_enabled: false,
            power_save: false,
            cur_ui_mode: ui_mode_for_night_mode(night_mode),
            projection_holders: std::collections::BTreeMap::new(),
            projection_listeners: Vec::new(),
            contrast_callbacks: Vec::new(),
            last_contrast: None,
            app_night_modes: std::collections::BTreeMap::new(),
            pending_app_ui_mode: None,
            mutations: Vec::new(),
        }
    }

    pub fn set_night_mode(&mut self, night_mode: i32) {
        self.night_mode = night_mode;
        self.custom_night_mode_type = if night_mode == MODE_NIGHT_CUSTOM {
            MODE_NIGHT_CUSTOM_TYPE_SCHEDULE
        } else {
            MODE_NIGHT_CUSTOM_TYPE_UNKNOWN
        };
        self.override_night_mode_on = false;
        self.override_night_mode_off = false;
        self.recompute_ui_mode();
    }

    fn recompute_ui_mode(&mut self) -> bool {
        let mode_type = if self.car_mode_enabled {
            UI_MODE_TYPE_CAR
        } else {
            UI_MODE_TYPE_NORMAL
        };
        let mut activate = match self.night_mode {
            MODE_NIGHT_YES => true,
            MODE_NIGHT_NO => false,
            MODE_NIGHT_CUSTOM => {
                if self.custom_night_mode_type == MODE_NIGHT_CUSTOM_TYPE_BEDTIME {
                    self.last_bedtime_requested_night_mode
                } else {
                    self.compute_custom_schedule_active()
                }
            }
            _ => self.computed_night_mode,
        };
        if self.night_mode != MODE_NIGHT_YES && self.night_mode != MODE_NIGHT_NO {
            if self.override_night_mode_on && !activate {
                activate = true;
            } else if self.override_night_mode_off && activate {
                activate = false;
            }
        }
        self.computed_night_mode = activate;
        let night_bits = if (self.power_save && !self.car_mode_enabled) || self.computed_night_mode {
            UI_MODE_NIGHT_YES
        } else {
            UI_MODE_NIGHT_NO
        };
        let next = mode_type | night_bits;
        let changed = next != self.cur_ui_mode;
        self.cur_ui_mode = next;
        changed
    }

    fn compute_custom_schedule_active(&self) -> bool {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() % 86_400);
        let now_us = (now_secs as i64) * 1_000_000;
        if self.custom_start_us < self.custom_end_us {
            now_us >= self.custom_start_us && now_us < self.custom_end_us
        } else if self.custom_start_us > self.custom_end_us {
            now_us >= self.custom_start_us || now_us < self.custom_end_us
        } else {
            false
        }
    }

    pub fn set_application_night_mode(&mut self, uid: u32, mode: i32) -> i32 {
        if matches!(mode, MODE_NIGHT_AUTO | MODE_NIGHT_CUSTOM) {
            self.app_night_modes.remove(&uid);
        } else {
            self.app_night_modes.insert(uid, mode);
        }
        let ui_mode = self.ui_mode_for_uid(uid);
        self.pending_app_ui_mode = Some((uid, ui_mode));
        ui_mode
    }

    #[must_use]
    pub fn effective_night_mode_for_uid(&self, uid: u32) -> i32 {
        self.app_night_modes
            .get(&uid)
            .copied()
            .unwrap_or(self.night_mode)
    }

    #[must_use]
    pub fn ui_mode_for_uid(&self, uid: u32) -> i32 {
        let mode_type = self.cur_ui_mode & UI_MODE_TYPE_MASK;
        match self.app_night_modes.get(&uid).copied() {
            Some(MODE_NIGHT_YES) => mode_type | UI_MODE_NIGHT_YES,
            Some(MODE_NIGHT_NO) => mode_type | UI_MODE_NIGHT_NO,
            _ => self.cur_ui_mode,
        }
    }

    pub fn take_pending_app_ui_mode(&mut self) -> Option<(u32, i32)> {
        self.pending_app_ui_mode.take()
    }

    #[must_use]
    pub const fn is_night_mode(&self) -> bool {
        (self.cur_ui_mode & UI_MODE_NIGHT_MASK) == UI_MODE_NIGHT_YES
    }

    #[must_use]
    pub const fn ui_mode(&self) -> i32 {
        self.cur_ui_mode
    }

    pub fn sync_contrast_deliveries(
        &mut self,
        settings: &crate::provider::SettingsState,
    ) -> Vec<crate::host::PendingDelivery> {
        if self.contrast_callbacks.is_empty() {
            return Vec::new();
        }
        let contrast = settings
            .get(crate::provider::Namespace::Secure, "contrast_level")
            .and_then(|s| s.parse::<f32>().ok())
            .unwrap_or(0.0);
        let prev = self.last_contrast.unwrap_or(f32::MAX);
        if (prev - contrast).abs() < 1e-10 {
            return Vec::new();
        }
        self.last_contrast = Some(contrast);
        self.contrast_callbacks
            .iter()
            .map(|&target| {
                let mut data = raydo_parcel::Parcel::new();
                let _ = data.write_interface_token("android.app.IUiModeManagerCallback");
                data.write_float(contrast);
                crate::host::PendingDelivery {
                    target,
                    interface: "android.app.IUiModeManagerCallback".into(),
                    code: 1,
                    method: "notifyContrastChanged".into(),
                    data,
                }
            })
            .collect()
    }

    pub fn sync_power_save(&mut self, settings: &crate::provider::SettingsState) -> Option<i32> {
        let low_power = settings
            .get(crate::provider::Namespace::Global, "low_power")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if self.power_save == low_power {
            return None;
        }
        self.power_save = low_power;
        self.recompute_ui_mode().then_some(self.cur_ui_mode)
    }

    fn active_projection_packages(&self, projection_type: i32) -> (i32, Vec<String>) {
        let mut active = PROJECTION_TYPE_NONE;
        let mut packages = Vec::new();
        for (&key, holders) in &self.projection_holders {
            if (projection_type & key) != 0 && !holders.is_empty() {
                active |= key;
                for (pkg, _) in holders {
                    packages.push(pkg.clone());
                }
            }
        }
        (active, packages)
    }

    fn projection_deliveries(&self, changed_type: i32) -> Vec<crate::host::PendingDelivery> {
        let mut out = Vec::new();
        for &(listener, listen_mask) in &self.projection_listeners {
            if (changed_type & listen_mask) != 0 {
                let (active, packages) = self.active_projection_packages(listen_mask);
                out.push(Self::projection_delivery(listener, active, &packages));
            }
        }
        out
    }

    fn projection_delivery(
        target: BinderId,
        active_types: i32,
        packages: &[String],
    ) -> crate::host::PendingDelivery {
        let mut data = raydo_parcel::Parcel::new();
        let _ = data.write_interface_token("android.app.IOnProjectionStateChangedListener");
        data.write_int32(active_types);
        data.write_int32(packages.len() as i32);
        for pkg in packages {
            let _ = data.write_string16(pkg);
        }
        crate::host::PendingDelivery {
            target,
            interface: "android.app.IOnProjectionStateChangedListener".into(),
            code: 1,
            method: "onProjectionStateChanged".into(),
            data,
        }
    }
}

pub struct UiModeService {
    state: Arc<Mutex<UiModeState>>,
    wms: Option<Arc<Mutex<crate::wms::WmsState>>>,
    atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
    pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    settings: Option<Arc<Mutex<crate::provider::SettingsState>>>,
}

impl UiModeService {
    #[must_use]
    pub fn new(state: Arc<Mutex<UiModeState>>) -> Self {
        Self {
            state,
            wms: None,
            atms: None,
            pms: None,
            permissions: None,
            settings: None,
        }
    }

    #[must_use]
    pub fn with_wms(mut self, wms: Arc<Mutex<crate::wms::WmsState>>) -> Self {
        self.wms = Some(wms);
        self
    }

    #[must_use]
    pub fn with_atms(mut self, atms: Arc<Mutex<crate::atms::AtmsState>>) -> Self {
        self.atms = Some(atms);
        self
    }

    #[must_use]
    pub fn with_pms(mut self, pms: Arc<Mutex<crate::pms::PmsState>>) -> Self {
        self.pms = Some(pms);
        self
    }

    #[must_use]
    pub fn with_permissions(
        mut self,
        permissions: Arc<Mutex<crate::permissions::PermissionStore>>,
    ) -> Self {
        self.permissions = Some(permissions);
        self
    }

    #[must_use]
    pub fn with_settings(mut self, settings: Arc<Mutex<crate::provider::SettingsState>>) -> Self {
        self.settings = Some(settings);
        self
    }

    fn has_permission(&self, permission: &str) -> bool {
        let caller = raydo_parcel::calling_uid();
        match &self.permissions {
            Some(store) => {
                store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .check_uid_permission(caller, permission)
                    == crate::permissions::PERMISSION_GRANTED
            }
            None => matches!(caller % 100_000, 0 | 1000 | 2000),
        }
    }

    fn enforce_permission(&self, permission: &str, method: &str) -> Result<()> {
        if self.has_permission(permission) {
            Ok(())
        } else {
            Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!(
                    "{method}: uid {} requires {permission}",
                    raydo_parcel::calling_uid()
                ),
            ))
        }
    }

    fn assert_legit(&self, package: Option<&str>) -> Result<()> {
        let caller = raydo_parcel::calling_uid();
        if matches!(caller % 100_000, 0 | 1000 | 2000) {
            return Ok(());
        }
        let Some(pms) = &self.pms else {
            return Ok(());
        };
        let Some(pkg) = package else {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                "Caller claimed bogus packageName: null.",
            ));
        };
        let ok = pms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lookup(Some(pkg))
            .is_some_and(|rec| rec.app.uid as u32 == caller);
        if ok {
            Ok(())
        } else {
            Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Caller claimed bogus packageName: {pkg}."),
            ))
        }
    }

    fn assert_single_projection_type(projection_type: i32) -> Result<()> {
        if projection_type == 0 || (projection_type & (projection_type - 1)) != 0 {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                "Must specify exactly one projection type.",
            ));
        }
        Ok(())
    }

    fn enforce_projection_permissions(&self, projection_type: i32, method: &str) -> Result<()> {
        if (projection_type & PROJECTION_TYPE_AUTOMOTIVE) != 0 {
            self.enforce_permission("android.permission.TOGGLE_AUTOMOTIVE_PROJECTION", method)?;
        }
        Ok(())
    }

    fn sync_wms(&self, ui_mode: i32) {
        if let Some(wms) = &self.wms {
            wms.lock()
                .unwrap_or_else(|e| e.into_inner())
                .wm
                .set_ui_mode(ui_mode);
        }
    }

    fn persist_night_mode(&self, state: &UiModeState) {
        if state.car_mode_enabled {
            return;
        }
        let Some(settings) = &self.settings else {
            return;
        };
        let mut settings = settings.lock().unwrap_or_else(|e| e.into_inner());
        settings.put(
            crate::provider::Namespace::Secure,
            "ui_night_mode",
            &state.night_mode.to_string(),
        );
        settings.put(
            crate::provider::Namespace::Secure,
            "ui_night_mode_custom_type",
            &state.custom_night_mode_type.to_string(),
        );
        settings.put(
            crate::provider::Namespace::Secure,
            "dark_theme_custom_start_time",
            &state.custom_start_us.to_string(),
        );
        settings.put(
            crate::provider::Namespace::Secure,
            "dark_theme_custom_end_time",
            &state.custom_end_us.to_string(),
        );
    }

    fn restore_night_mode_from_settings(&self, state: &mut UiModeState) {
        let Some(settings) = &self.settings else {
            return;
        };
        let settings = settings.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mode) = settings
            .get(crate::provider::Namespace::Secure, "ui_night_mode")
            .and_then(|v| v.parse::<i32>().ok())
        {
            state.night_mode = mode;
        }
        if let Some(ct) = settings
            .get(
                crate::provider::Namespace::Secure,
                "ui_night_mode_custom_type",
            )
            .and_then(|v| v.parse::<i32>().ok())
        {
            state.custom_night_mode_type = ct;
        } else {
            state.custom_night_mode_type = if state.night_mode == MODE_NIGHT_CUSTOM {
                MODE_NIGHT_CUSTOM_TYPE_SCHEDULE
            } else {
                MODE_NIGHT_CUSTOM_TYPE_UNKNOWN
            };
        }
        if let Some(start) = settings
            .get(
                crate::provider::Namespace::Secure,
                "dark_theme_custom_start_time",
            )
            .and_then(|v| v.parse::<i64>().ok())
        {
            state.custom_start_us = start;
        }
        if let Some(end) = settings
            .get(
                crate::provider::Namespace::Secure,
                "dark_theme_custom_end_time",
            )
            .and_then(|v| v.parse::<i64>().ok())
        {
            state.custom_end_us = end;
        }
        state.override_night_mode_on = false;
        state.override_night_mode_off = false;
    }

    fn config_deliveries_for_all(&self, state: &UiModeState) -> Vec<crate::host::PendingDelivery> {
        let Some(atms) = &self.atms else {
            return Vec::new();
        };
        let procs: Vec<(u32, u64)> = atms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .processes
            .iter()
            .filter_map(|p| p.app_thread.filter(|&t| t != 0).map(|t| (p.uid as u32, t)))
            .collect();
        let mut out = Vec::new();
        for (uid, thread) in procs {
            let ui_mode = state.ui_mode_for_uid(uid);
            match crate::client_transaction::configuration_change_delivery(BinderId(thread), ui_mode) {
                Ok(delivery) => out.push(delivery),
                Err(err) => eprintln!("raydo-services: configuration_change_delivery failed: {err}"),
            }
        }
        out
    }

    fn config_deliveries_for_uid(
        &self,
        uid: u32,
        ui_mode: i32,
    ) -> Vec<crate::host::PendingDelivery> {
        let Some(atms) = &self.atms else {
            return Vec::new();
        };
        let threads: Vec<u64> = atms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .processes
            .iter()
            .filter(|p| p.uid as u32 == uid)
            .filter_map(|p| p.app_thread.filter(|&t| t != 0))
            .collect();
        let mut out = Vec::new();
        for thread in threads {
            if let Ok(delivery) =
                crate::client_transaction::configuration_change_delivery(BinderId(thread), ui_mode)
            {
                out.push(delivery);
            }
        }
        out
    }

    fn set_night_mode_internal(
        &self,
        mode: i32,
        custom_type: i32,
        method_name: &str,
    ) -> Result<Vec<crate::host::PendingDelivery>> {
        match mode {
            MODE_NIGHT_NO | MODE_NIGHT_YES | MODE_NIGHT_AUTO => {}
            MODE_NIGHT_CUSTOM => {
                if !matches!(
                    custom_type,
                    MODE_NIGHT_CUSTOM_TYPE_SCHEDULE | MODE_NIGHT_CUSTOM_TYPE_BEDTIME
                ) {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Can't set the custom type to {custom_type}"),
                    ));
                }
            }
            other => {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    format!("Unknown mode: {other}"),
                ));
            }
        }
        let (ui_mode, deliveries) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.mutations.push(method_name.to_string());
            if let Some(settings) = &self.settings {
                let s = settings.lock().unwrap_or_else(|e| e.into_inner());
                state.power_save = s
                    .get(crate::provider::Namespace::Global, "low_power")
                    .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            }
            let effective_custom = if mode == MODE_NIGHT_CUSTOM {
                custom_type
            } else {
                MODE_NIGHT_CUSTOM_TYPE_UNKNOWN
            };
            let mut deliveries = Vec::new();
            if state.night_mode != mode || state.custom_night_mode_type != effective_custom {
                state.night_mode = mode;
                state.custom_night_mode_type = effective_custom;
                state.override_night_mode_on = false;
                state.override_night_mode_off = false;
                self.persist_night_mode(&state);
                let apply_now = !matches!(mode, MODE_NIGHT_AUTO | MODE_NIGHT_CUSTOM)
                    || effective_custom == MODE_NIGHT_CUSTOM_TYPE_BEDTIME
                    || state.car_mode_enabled;
                if apply_now && state.recompute_ui_mode() {
                    deliveries = self.config_deliveries_for_all(&state);
                }
            }
            (state.ui_mode(), deliveries)
        };
        self.sync_wms(ui_mode);
        Ok(deliveries)
    }

    fn set_night_mode_activated_internal(
        &self,
        custom_type: i32,
        active: bool,
        method_name: &str,
    ) -> (bool, Vec<crate::host::PendingDelivery>) {
        if !self.has_permission("android.permission.MODIFY_DAY_NIGHT_MODE") {
            return (false, Vec::new());
        }
        let (ok, ui_mode, deliveries) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.mutations.push(method_name.to_string());
            if custom_type == MODE_NIGHT_CUSTOM_TYPE_BEDTIME {
                state.last_bedtime_requested_night_mode = active;
            }
            if custom_type != state.custom_night_mode_type {
                return (false, Vec::new());
            }
            if matches!(state.night_mode, MODE_NIGHT_AUTO | MODE_NIGHT_CUSTOM) {
                state.override_night_mode_on = active;
                state.override_night_mode_off = !active;
            } else if state.night_mode == MODE_NIGHT_NO && active {
                state.night_mode = MODE_NIGHT_YES;
            } else if state.night_mode == MODE_NIGHT_YES && !active {
                state.night_mode = MODE_NIGHT_NO;
            }
            let changed = state.recompute_ui_mode();
            self.persist_night_mode(&state);
            let deliveries = if changed {
                self.config_deliveries_for_all(&state)
            } else {
                Vec::new()
            };
            (true, state.ui_mode(), deliveries)
        };
        self.sync_wms(ui_mode);
        (ok, deliveries)
    }
}

impl ServiceObject for UiModeService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[Value],
    ) -> Result<CallResult> {
        if interface != "android.app.IUiModeManager" {
            return Err(unsupported(interface, method));
        }
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            "addCallback" => {
                if let Some(cb) = args.first().and_then(Value::as_binder) {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.mutations.push(method.name.clone());
                    if !state.contrast_callbacks.contains(&cb) {
                        state.contrast_callbacks.push(cb);
                    }
                    if state.contrast_callbacks.len() == 1 {
                        let initial = self
                            .settings
                            .as_ref()
                            .and_then(|s| {
                                s.lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .get(crate::provider::Namespace::Secure, "contrast_level")
                            })
                            .and_then(|v| v.parse::<f32>().ok())
                            .unwrap_or(0.0);
                        state.last_contrast = Some(initial);
                    }
                }
                vec![]
            }
            "removeCallback" => {
                if let Some(cb) = args.first().and_then(Value::as_binder) {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.contrast_callbacks.retain(|&id| id != cb);
                }
                vec![]
            }
            "enableCarMode" => {
                let _flags = int_arg(args, 0);
                let priority = int_arg(args, 1);
                let calling_pkg = args.get(2).and_then(Value::as_str);
                if priority != DEFAULT_PRIORITY {
                    self.enforce_permission(
                        "android.permission.ENTER_CAR_MODE_PRIORITIZED",
                        "enableCarMode",
                    )?;
                }
                self.assert_legit(calling_pkg)?;
                let pkg = calling_pkg.unwrap_or("").to_string();
                let ui_mode = {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.mutations.push(method.name.clone());
                    if !state.car_mode_priorities.contains_key(&priority)
                        && !state.car_mode_priorities.values().any(|p| p == &pkg)
                    {
                        state.car_mode_priorities.insert(priority, pkg);
                    }
                    state.car_mode_enabled = !state.car_mode_priorities.is_empty();
                    if state.recompute_ui_mode() {
                        deliveries = self.config_deliveries_for_all(&state);
                    }
                    state.ui_mode()
                };
                self.sync_wms(ui_mode);
                vec![]
            }
            "disableCarMode" | "disableCarModeByCallingPackage" => {
                let flags = int_arg(args, 0);
                let calling_pkg = if method.name == "disableCarModeByCallingPackage" {
                    args.get(1).and_then(Value::as_str)
                } else {
                    None
                };
                let caller = raydo_parcel::calling_uid();
                let is_system = matches!(caller % 100_000, 0 | 1000);
                let is_shell = (caller % 100_000) == 2000;
                if !is_system && !is_shell {
                    self.assert_legit(calling_pkg)?;
                }
                let car_flags = if is_system {
                    flags
                } else {
                    flags & !DISABLE_CAR_MODE_ALL_PRIORITIES
                };
                let ui_mode = {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.mutations.push(method.name.clone());
                    let priority = calling_pkg
                        .and_then(|pkg| {
                            state
                                .car_mode_priorities
                                .iter()
                                .find_map(|(&prio, p)| (p == pkg).then_some(prio))
                        })
                        .unwrap_or(DEFAULT_PRIORITY);
                    let is_disable_all = (car_flags & DISABLE_CAR_MODE_ALL_PRIORITIES) != 0;
                    let is_default = priority == DEFAULT_PRIORITY;
                    let is_owner = calling_pkg.is_some_and(|pkg| {
                        state
                            .car_mode_priorities
                            .get(&priority)
                            .is_some_and(|owner| owner == pkg)
                    });
                    if is_default || is_owner || is_disable_all {
                        if is_disable_all {
                            state.car_mode_priorities.clear();
                        } else {
                            state.car_mode_priorities.remove(&priority);
                        }
                    }
                    let was_car = state.car_mode_enabled;
                    state.car_mode_enabled = !state.car_mode_priorities.is_empty();
                    if was_car && !state.car_mode_enabled {
                        self.restore_night_mode_from_settings(&mut state);
                    }
                    if state.recompute_ui_mode() {
                        deliveries = self.config_deliveries_for_all(&state);
                    }
                    state.ui_mode()
                };
                self.sync_wms(ui_mode);
                vec![]
            }
            "getCurrentModeType" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Int(state.cur_ui_mode & UI_MODE_TYPE_MASK)]
            }
            "getNightMode" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Int(state.night_mode)]
            }
            "setNightMode" | "setNightModeForUser" | "setNightModeForUserWithDisplay" => {
                let mode = int_arg(args, 0);
                let custom_type = if mode == MODE_NIGHT_CUSTOM {
                    MODE_NIGHT_CUSTOM_TYPE_SCHEDULE
                } else {
                    MODE_NIGHT_CUSTOM_TYPE_UNKNOWN
                };
                deliveries = self.set_night_mode_internal(mode, custom_type, &method.name)?;
                vec![]
            }
            "setNightModeCustomType" => {
                self.enforce_permission(
                    "android.permission.MODIFY_DAY_NIGHT_MODE",
                    "setNightModeCustomType",
                )?;
                let custom_type = int_arg(args, 0);
                deliveries =
                    self.set_night_mode_internal(MODE_NIGHT_CUSTOM, custom_type, &method.name)?;
                vec![]
            }
            "getNightModeCustomType" => {
                self.enforce_permission(
                    "android.permission.MODIFY_DAY_NIGHT_MODE",
                    "getNightModeCustomType",
                )?;
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Int(state.custom_night_mode_type)]
            }
            "getAttentionModeThemeOverlay" => {
                self.enforce_permission(
                    "android.permission.MODIFY_DAY_NIGHT_MODE",
                    "getAttentionModeThemeOverlay",
                )?;
                vec![Value::Int(MODE_ATTENTION_THEME_OVERLAY_OFF)]
            }
            "setNightModeActivated" => {
                let active = args.first().and_then(Value::as_bool).unwrap_or(false);
                let custom_type = self
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .custom_night_mode_type;
                let (ok, delivs) =
                    self.set_night_mode_activated_internal(custom_type, active, &method.name);
                deliveries = delivs;
                vec![Value::Bool(ok)]
            }
            "setNightModeActivatedForCustomMode" => {
                let custom_type = int_arg(args, 0);
                let active = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                let (ok, delivs) =
                    self.set_night_mode_activated_internal(custom_type, active, &method.name);
                deliveries = delivs;
                vec![Value::Bool(ok)]
            }
            "getCustomNightModeStart" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Long(state.custom_start_us)]
            }
            "setCustomNightModeStart" => {
                let time = args.first().and_then(Value::as_long).unwrap_or(-1);
                if (0..DAY_US).contains(&time) {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.mutations.push(method.name.clone());
                    state.custom_start_us = time;
                    self.persist_night_mode(&state);
                    if state.night_mode == MODE_NIGHT_CUSTOM && state.recompute_ui_mode() {
                        deliveries = self.config_deliveries_for_all(&state);
                    }
                }
                vec![]
            }
            "getCustomNightModeEnd" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Long(state.custom_end_us)]
            }
            "setCustomNightModeEnd" => {
                let time = args.first().and_then(Value::as_long).unwrap_or(-1);
                if (0..DAY_US).contains(&time) {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.mutations.push(method.name.clone());
                    state.custom_end_us = time;
                    self.persist_night_mode(&state);
                    if state.night_mode == MODE_NIGHT_CUSTOM && state.recompute_ui_mode() {
                        deliveries = self.config_deliveries_for_all(&state);
                    }
                }
                vec![]
            }
            "requestProjection" => {
                let binder = args.first().and_then(Value::as_binder).unwrap_or(BinderId::NULL);
                let projection_type = int_arg(args, 1);
                let calling_pkg = args.get(2).and_then(Value::as_str);
                self.assert_legit(calling_pkg)?;
                Self::assert_single_projection_type(projection_type)?;
                self.enforce_projection_permissions(projection_type, "requestProjection")?;
                let pkg = calling_pkg.unwrap_or("").to_string();
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.mutations.push(method.name.clone());
                let holders = state.projection_holders.entry(projection_type).or_default();
                if holders.iter().any(|(p, _)| p == &pkg) {
                    vec![Value::Bool(true)]
                } else if projection_type == PROJECTION_TYPE_AUTOMOTIVE && !holders.is_empty() {
                    vec![Value::Bool(false)]
                } else {
                    holders.push((pkg, binder));
                    deliveries = state.projection_deliveries(projection_type);
                    vec![Value::Bool(true)]
                }
            }
            "releaseProjection" => {
                let projection_type = int_arg(args, 0);
                let calling_pkg = args.get(1).and_then(Value::as_str);
                self.assert_legit(calling_pkg)?;
                Self::assert_single_projection_type(projection_type)?;
                self.enforce_projection_permissions(projection_type, "releaseProjection")?;
                let pkg = calling_pkg.unwrap_or("");
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.mutations.push(method.name.clone());
                let removed = if let Some(holders) = state.projection_holders.get_mut(&projection_type) {
                    let before = holders.len();
                    holders.retain(|(p, _)| p != pkg);
                    holders.len() != before
                } else {
                    false
                };
                if removed {
                    deliveries = state.projection_deliveries(projection_type);
                }
                vec![Value::Bool(removed)]
            }
            "addOnProjectionStateChangedListener" => {
                self.enforce_permission(
                    "android.permission.READ_PROJECTION_STATE",
                    "addOnProjectionStateChangedListener",
                )?;
                let listener = args.first().and_then(Value::as_binder);
                let projection_type = int_arg(args, 1);
                if let Some(listener) = listener {
                    if projection_type != PROJECTION_TYPE_NONE {
                        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        if !state
                            .projection_listeners
                            .iter()
                            .any(|&(l, p)| l == listener && p == projection_type)
                        {
                            state.projection_listeners.push((listener, projection_type));
                            let (active, packages) =
                                state.active_projection_packages(projection_type);
                            if !packages.is_empty() {
                                deliveries.push(UiModeState::projection_delivery(
                                    listener, active, &packages,
                                ));
                            }
                        }
                    }
                }
                vec![]
            }
            "removeOnProjectionStateChangedListener" => {
                self.enforce_permission(
                    "android.permission.READ_PROJECTION_STATE",
                    "removeOnProjectionStateChangedListener",
                )?;
                if let Some(listener) = args.first().and_then(Value::as_binder) {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.projection_listeners.retain(|&(l, _)| l != listener);
                }
                vec![]
            }
            "getProjectingPackages" => {
                self.enforce_permission(
                    "android.permission.READ_PROJECTION_STATE",
                    "getProjectingPackages",
                )?;
                let projection_type = int_arg(args, 0);
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let (_, packages) = state.active_projection_packages(projection_type);
                vec![Value::StringList(Some(
                    packages.into_iter().map(Some).collect(),
                ))]
            }
            "getActiveProjectionTypes" => {
                self.enforce_permission(
                    "android.permission.READ_PROJECTION_STATE",
                    "getActiveProjectionTypes",
                )?;
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let mut flag = PROJECTION_TYPE_NONE;
                for (&key, holders) in &state.projection_holders {
                    if !holders.is_empty() {
                        flag |= key;
                    }
                }
                vec![Value::Int(flag)]
            }
            "getContrast" => {
                let contrast = self
                    .settings
                    .as_ref()
                    .and_then(|s| {
                        s.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(crate::provider::Namespace::Secure, "contrast_level")
                    })
                    .and_then(|v| v.parse::<f32>().ok())
                    .unwrap_or(0.0);
                vec![Value::Float(contrast)]
            }
            "isNightModeLocked" | "isUiModeLocked" | "isUiModeLockedForUser" => {
                vec![Value::Bool(false)]
            }
            "setApplicationNightMode" => {
                let mode = int_arg(args, 0);
                match mode {
                    MODE_NIGHT_AUTO | MODE_NIGHT_NO | MODE_NIGHT_YES | MODE_NIGHT_CUSTOM => {
                        let uid = raydo_parcel::calling_uid();
                        let ui_mode = {
                            let mut state =
                                self.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.mutations.push(method.name.clone());
                            state.set_application_night_mode(uid, mode)
                        };
                        self.sync_wms(ui_mode);
                        deliveries = self.config_deliveries_for_uid(uid, ui_mode);
                        vec![]
                    }
                    other => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Unknown mode: {other}"),
                        ));
                    }
                }
            }
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult { reply, deliveries })
    }
}

// ---------------------------------------------------------------------------
// INotificationManager
// ---------------------------------------------------------------------------

/// One notification channel the app created (R2).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredNotificationChannel {
    /// Owning package.
    pub package: String,
    /// Channel id (`NotificationChannel.getId()`).
    pub id: String,
    /// Group id, when the channel names one.
    pub group: Option<String>,
    /// The channel payload in the exact `NotificationChannel.writeToParcel`
    /// field order, so reading it back is byte-faithful.
    pub payload: crate::value::Parcelable,
}

/// One notification channel group the app created (R2).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredNotificationChannelGroup {
    /// Owning package.
    pub package: String,
    /// Group id (`NotificationChannelGroup.getId()`).
    pub id: String,
    /// The group payload in `NotificationChannelGroup.writeToParcel` order.
    pub payload: crate::value::Parcelable,
}

const MAX_PACKAGE_TOASTS: usize = 5;
const SHORT_TOAST_MS: i64 = 2000;
const LONG_TOAST_MS: i64 = 3500;
const TOAST_RATE_LIMITS: [(usize, u64); 3] = [(3, 20_000), (5, 42_000), (6, 68_000)];
const POST_NOTIFICATIONS: &str = "android.permission.POST_NOTIFICATIONS";
const UNLIMITED_TOASTS: &str = "android.permission.UNLIMITED_TOASTS";
const MANAGE_TOAST_RATE_LIMITING: &str = "android.permission.MANAGE_TOAST_RATE_LIMITING";
const CHANGE_BACKGROUND_CUSTOM_TOAST_BLOCK_MIN_SDK: i32 = 30;

#[derive(Debug, Clone)]
enum ToastCallbackKind {
    Text(Option<BinderId>),
    Custom(BinderId),
}

#[derive(Debug, Clone)]
struct QueuedToast {
    package: String,
    uid: u32,
    token: BinderId,
    kind: ToastCallbackKind,
    raw_duration: i32,
    duration_ms: i64,
    text: String,
    is_text: bool,
    is_system: bool,
    is_app_rendered: bool,
    target_sdk: i32,
    hide_at: Option<std::time::Instant>,
}

#[derive(Debug, Clone, Default)]
struct ToastDeps {
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    atms: Option<std::sync::Weak<Mutex<crate::atms::AtmsState>>>,
    a11y: Option<std::sync::Weak<Mutex<crate::misc::A11yState>>>,
    pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
}

impl ToastDeps {
    fn target_sdk(&self, package: &str) -> i32 {
        self.pms
            .as_ref()
            .and_then(|pms| {
                pms.lock()
                    .ok()
                    .and_then(|state| state.lookup(Some(package)).map(|r| r.app.target_sdk))
            })
            .unwrap_or(34)
    }

    fn notifications_enabled(&self, package: &str, uid: u32) -> bool {
        if self.target_sdk(package) < 33 {
            return true;
        }
        let Some(permissions) = &self.permissions else {
            return true;
        };
        let permissions = permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        permissions.check_uid_permission(uid, POST_NOTIFICATIONS)
            == crate::permissions::PERMISSION_GRANTED
    }

    fn app_is_foreground(&self, uid: u32) -> bool {
        let Some(atms) = self.atms.as_ref().and_then(std::sync::Weak::upgrade) else {
            return true;
        };
        let foreground = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_uid_foreground(uid);
        foreground
    }

    fn package_in_foreground_for_toast(&self, uid: u32) -> bool {
        let Some(atms) = self.atms.as_ref().and_then(std::sync::Weak::upgrade) else {
            return true;
        };
        let foreground = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .has_resumed_activity(uid);
        foreground
    }

    fn exempt_from_rate_limiting(&self, package: &str, uid: u32) -> bool {
        if self.permissions.is_none() && self.pms.is_none() {
            return true;
        }
        if let Some(permissions) = &self.permissions {
            let permissions = permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if permissions.check_uid_permission(uid, UNLIMITED_TOASTS)
                == crate::permissions::PERMISSION_GRANTED
            {
                return true;
            }
        }
        if let Some(pms) = &self.pms {
            let pms = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if pms.check_permission_for(Some(package), UNLIMITED_TOASTS)
                == crate::permissions::PERMISSION_GRANTED
            {
                return true;
            }
        }
        false
    }

    fn toast_a11y_deliveries(&self, package: &str, text: &str) -> Vec<crate::host::PendingDelivery> {
        let Some(a11y) = self.a11y.as_ref().and_then(std::sync::Weak::upgrade) else {
            return Vec::new();
        };
        let mut state = a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.flags() & 1 == 0 {
            return Vec::new();
        }
        let verdict = crate::a11y_event::relay_toast(
            &mut state,
            package,
            text,
            crate::misc::A11yState::uptime_ms(),
        );
        verdict.delivery.into_iter().chain(verdict.automation).collect()
    }

    fn non_interactive_timeout_ms(&self) -> u32 {
        let Some(a11y) = self.a11y.as_ref().and_then(std::sync::Weak::upgrade) else {
            return 0;
        };
        let state = a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.ui_timeout_packed() & 0xffff_ffff) as u32
    }
}

/// `INotificationManager` state: recording only, nothing is ever posted.
#[derive(Debug, Default)]
pub struct NotificationState {
    /// Notifications that Android would have posted.
    pub posted: Vec<(String, i32)>,
    /// Toasts that Android would have shown (`(package, text)`).
    pub toasts: Vec<String>,
    /// Channels the app created, per package (R2).
    pub channels: Vec<StoredNotificationChannel>,
    /// Channel groups the app created, per package (R2).
    pub channel_groups: Vec<StoredNotificationChannelGroup>,
    /// `setNotificationDelegate(callingPkg, delegate)` per calling package; a
    /// null/empty delegate clears it (`NotificationManagerService`).
    pub delegates: std::collections::BTreeMap<String, String>,
    pub private_notifications_disallowed: bool,
    /// Every toast the framework asked the (in-process) system service to show,
    /// in order. This is the real `Toast.show()` -> `INotificationManager`
    /// request, with the text the framework serialised.
    pub shown_toasts: Vec<ToastRecord>,
    /// Toasts `cancelToast`/`hide` removed before their duration elapsed.
    pub cancelled_toasts: Vec<String>,
    toast_queue: std::collections::VecDeque<QueuedToast>,
    toast_deliveries: Vec<crate::host::PendingDelivery>,
    toast_deps: ToastDeps,
    is_current_toast_shown: bool,
    toast_rate_events: BTreeMap<(i32, String), Vec<std::time::Instant>>,
    toast_rate_limiting_disabled_uids: BTreeSet<u32>,
}

/// Attach the session state the toast checks read (permissions, activities,
/// accessibility and package targetSdk).
#[must_use]
pub fn notification_state_with_toast_dependencies(
    permissions: Arc<Mutex<crate::permissions::PermissionStore>>,
    atms: Arc<Mutex<crate::atms::AtmsState>>,
    a11y: Arc<Mutex<crate::misc::A11yState>>,
    pms: Arc<Mutex<crate::pms::PmsState>>,
) -> NotificationState {
    NotificationState {
        toast_deps: ToastDeps {
            permissions: Some(permissions),
            atms: Some(Arc::downgrade(&atms)),
            a11y: Some(Arc::downgrade(&a11y)),
            pms: Some(pms),
        },
        ..NotificationState::default()
    }
}

fn is_system_toast_caller(uid: u32, package: &str) -> bool {
    let app_id = uid % 100_000;
    app_id == 0
        || app_id == 1000
        || package == "android"
        || package == "com.android.systemui"
}

fn toast_duration_ms(raw: i32) -> i64 {
    match raw.max(0) {
        0 => SHORT_TOAST_MS,
        1 => LONG_TOAST_MS,
        ms => i64::from(ms),
    }
}

impl NotificationState {
    fn emit_toast_shown(
        deliveries: &mut Vec<crate::host::PendingDelivery>,
        toast: &QueuedToast,
    ) {
        match toast.kind {
            ToastCallbackKind::Text(Some(cb)) => {
                let mut data = raydo_parcel::Parcel::new();
                let _ = data.write_interface_token("android.app.ITransientNotificationCallback");
                deliveries.push(crate::host::PendingDelivery {
                    target: cb,
                    interface: "android.app.ITransientNotificationCallback".into(),
                    code: 1,
                    method: "onToastShown".into(),
                    data,
                });
            }
            ToastCallbackKind::Text(None) => {}
            ToastCallbackKind::Custom(cb) => {
                let mut data = raydo_parcel::Parcel::new();
                let _ = data.write_interface_token("android.app.ITransientNotification");
                data.write_strong_binder(toast.token);
                deliveries.push(crate::host::PendingDelivery {
                    target: cb,
                    interface: "android.app.ITransientNotification".into(),
                    code: 1,
                    method: "show".into(),
                    data,
                });
            }
        }
    }

    fn emit_toast_hidden(
        deliveries: &mut Vec<crate::host::PendingDelivery>,
        toast: &QueuedToast,
    ) {
        match toast.kind {
            ToastCallbackKind::Text(Some(cb)) => {
                let mut data = raydo_parcel::Parcel::new();
                let _ = data.write_interface_token("android.app.ITransientNotificationCallback");
                deliveries.push(crate::host::PendingDelivery {
                    target: cb,
                    interface: "android.app.ITransientNotificationCallback".into(),
                    code: 2,
                    method: "onToastHidden".into(),
                    data,
                });
            }
            ToastCallbackKind::Text(None) => {}
            ToastCallbackKind::Custom(cb) => {
                let mut data = raydo_parcel::Parcel::new();
                let _ = data.write_interface_token("android.app.ITransientNotification");
                deliveries.push(crate::host::PendingDelivery {
                    target: cb,
                    interface: "android.app.ITransientNotification".into(),
                    code: 2,
                    method: "hide".into(),
                    data,
                });
            }
        }
    }

    fn is_within_toast_quota(
        &self,
        uid: u32,
        package: &str,
        now: std::time::Instant,
    ) -> bool {
        let user_id = i32::try_from(uid / 100_000).unwrap_or(0);
        let Some(events) = self.toast_rate_events.get(&(user_id, package.to_string())) else {
            return true;
        };
        for (limit, window_ms) in TOAST_RATE_LIMITS {
            let window = std::time::Duration::from_millis(window_ms);
            let count = events
                .iter()
                .filter(|event| now.saturating_duration_since(**event) < window)
                .count();
            if count >= limit {
                return false;
            }
        }
        true
    }

    fn note_toast_event(&mut self, uid: u32, package: &str, now: std::time::Instant) {
        let user_id = i32::try_from(uid / 100_000).unwrap_or(0);
        let max_window = std::time::Duration::from_millis(TOAST_RATE_LIMITS[2].1);
        let events = self
            .toast_rate_events
            .entry((user_id, package.to_string()))
            .or_default();
        events.retain(|event| now.saturating_duration_since(*event) < max_window);
        events.push(now);
    }

    pub(crate) fn next_toast_deadline(&self) -> Option<std::time::Instant> {
        self.toast_queue.front().and_then(|t| t.hide_at)
    }

    pub(crate) fn drain_toast_deliveries(&mut self) -> Vec<crate::host::PendingDelivery> {
        std::mem::take(&mut self.toast_deliveries)
    }

    pub(crate) fn process_died(&mut self, tag: u32, owned_binders: &[BinderId]) -> bool {
        let dead = |binder: BinderId| {
            owned_binders.contains(&binder)
                || (binder.0 & crate::host::GUEST_BINDER_TAG != 0
                    && crate::atms::process_tag_of(binder.0) == tag)
        };
        let record_dead = |toast: &QueuedToast| {
            dead(toast.token)
                || match &toast.kind {
                    ToastCallbackKind::Text(Some(cb)) => dead(*cb),
                    ToastCallbackKind::Text(None) => false,
                    ToastCallbackKind::Custom(cb) => dead(*cb),
                }
        };
        let front_dead = self.toast_queue.front().is_some_and(record_dead);
        self.toast_queue.retain(|toast| !record_dead(toast));
        if front_dead {
            self.is_current_toast_shown = false;
        }
        front_dead
    }
}

/// Drive the toast queue the way `NotificationManagerService` does: hide due
/// toasts, try to show the next record, and skip records blocked by the
/// foreground or rate-limit checks.
pub(crate) fn drive_toasts(
    state: &Arc<Mutex<NotificationState>>,
    now: std::time::Instant,
    mut last_was_text: bool,
) {
    loop {
        let (candidate, deps) = {
            let mut st = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while let Some(front) = st.toast_queue.front() {
                if !front.hide_at.is_some_and(|deadline| now >= deadline) {
                    break;
                }
                let done = st.toast_queue.pop_front().expect("front");
                NotificationState::emit_toast_hidden(&mut st.toast_deliveries, &done);
                st.is_current_toast_shown = false;
                last_was_text = done.is_text;
            }
            if st.is_current_toast_shown {
                return;
            }
            let Some(front) = st.toast_queue.front().cloned() else {
                return;
            };
            if front.hide_at.is_some() {
                return;
            }
            (front, st.toast_deps.clone())
        };
        let foreground_for_toast = deps.package_in_foreground_for_toast(candidate.uid);
        let exempt = deps.exempt_from_rate_limiting(&candidate.package, candidate.uid);
        let timeout_ms = deps.non_interactive_timeout_ms();
        let a11y_deliveries = if candidate.is_text {
            deps.toast_a11y_deliveries(&candidate.package, &candidate.text)
        } else {
            Vec::new()
        };
        let shown = {
            let mut st = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let front_matches = st.toast_queue.front().is_some_and(|front| {
                front.package == candidate.package
                    && front.token == candidate.token
                    && front.hide_at.is_none()
            });
            if st.is_current_toast_shown || !front_matches {
                continue;
            }
            let rate_limiting_enabled = !st.toast_rate_limiting_disabled_uids.contains(&candidate.uid);
            let is_within_quota = st.is_within_toast_quota(candidate.uid, &candidate.package, now)
                || exempt;
            let quota_blocked =
                rate_limiting_enabled && !is_within_quota && !foreground_for_toast;
            let custom_blocked = candidate.is_app_rendered
                && !candidate.is_system
                && !foreground_for_toast
                && candidate.target_sdk >= CHANGE_BACKGROUND_CUSTOM_TOAST_BLOCK_MIN_SDK;
            if quota_blocked || custom_blocked {
                st.toast_queue.pop_front();
                false
            } else {
                let base = match candidate.raw_duration.max(0) {
                    0 => SHORT_TOAST_MS,
                    1 => LONG_TOAST_MS,
                    ms => i64::from(ms),
                };
                let mut delay = base.max(i64::from(timeout_ms));
                if last_was_text {
                    delay += 250;
                }
                if candidate.is_text {
                    delay += 333;
                }
                let hide_at = now
                    + std::time::Duration::from_millis(u64::try_from(delay.max(0)).unwrap_or(0));
                if let Some(front) = st.toast_queue.front_mut() {
                    front.hide_at = Some(hide_at);
                }
                st.is_current_toast_shown = true;
                st.toasts.push(candidate.package.clone());
                st.shown_toasts.push(ToastRecord {
                    package: candidate.package.clone(),
                    text: candidate.text.clone(),
                    duration_ms: candidate.duration_ms,
                    shown_at: std::time::SystemTime::now(),
                });
                st.toast_deliveries.extend(a11y_deliveries);
                NotificationState::emit_toast_shown(&mut st.toast_deliveries, &candidate);
                if rate_limiting_enabled && !foreground_for_toast {
                    st.note_toast_event(candidate.uid, &candidate.package, now);
                }
                true
            }
        };
        if shown {
            return;
        }
    }
}

/// One toast request the system service received.
///
/// Android's `NotificationManagerService` renders a text toast itself (in the
/// system process) for `duration` milliseconds. Raydo has no separate system
/// process, so the request is recorded here with its real text/duration and the
/// runtime renders it as the system overlay it is (see `view_tree::toast_nodes`
/// and the structured `RaydoToast` log event).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastRecord {
    /// Package that asked for the toast.
    pub package: String,
    /// The `CharSequence` the framework serialised (`Toast.getText()`).
    pub text: String,
    /// `Toast.LENGTH_SHORT` (2000 ms) or `LENGTH_LONG` (3500 ms).
    pub duration_ms: i64,
    /// When the request arrived.
    pub shown_at: std::time::SystemTime,
}

impl ToastRecord {
    /// Whether the toast is still on screen at `now`.
    #[must_use]
    pub fn is_visible_at(&self, now: std::time::SystemTime) -> bool {
        now.duration_since(self.shown_at)
            .map(|d| d.as_millis() as i64 <= self.duration_ms)
            .unwrap_or(false)
    }
}

impl NotificationState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// The channels/groups carried by a decoded `ParceledListSlice` argument.
fn parceled_channels(args: &[Value], index: usize) -> Vec<crate::value::Parcelable> {
    args.get(index)
        .and_then(Value::as_parcelable)
        .and_then(crate::parcelable::parceled_list_items)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_parcelable)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

/// A nullable string field in a `NotificationChannel`/Group payload.
fn byte_string_field(payload: &crate::value::Parcelable, index: usize) -> Option<String> {
    match payload.field(index) {
        Some(Value::Cond {
            present: true,
            values,
        }) => values.first().and_then(Value::as_str).map(str::to_string),
        _ => None,
    }
}

/// `INotificationManager` handler.
pub struct NotificationService {
    state: Arc<Mutex<NotificationState>>,
}

impl NotificationService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<NotificationState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for NotificationService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.app.INotificationManager" {
            return Err(unsupported(interface, method));
        }
        let reply = match method.name.as_str() {
            "areNotificationsEnabledForPackage" => vec![Value::Bool(false)],
            "areNotificationsEnabled" => vec![Value::Bool(false)],
            "canShowBadge" | "hasSentValidMsg" | "isInInvalidMsgState" => vec![Value::Bool(false)],
            "getPackageImportance" => vec![Value::Int(0)],
            "getActiveNotifications" | "getActiveNotificationsWithAttribution" => {
                vec![Value::List(Some(Vec::new()))]
            }
            "getHintsFromListenerNoToken" => vec![Value::Int(0)],
            "getZenMode" => vec![Value::Int(0)],
            "isNotificationListenerAccessGranted" | "isNotificationPolicyAccessGranted" => {
                vec![Value::Bool(false)]
            }
            "getEnabledNotificationListeners" => vec![Value::List(Some(Vec::new()))],
            // Android would post/clear/alter notification state. Raydo has no
            // status bar, so this is recorded and reported as unsupported.
            "enqueueNotificationWithTag" => {
                let package = str_arg(args, 0);
                let id = int_arg(args, 3);
                self.state.lock().unwrap().posted.push((package, id));
                Vec::new()
            }
            // A real NMS removes the notification and returns normally (it
            // does not throw when there is nothing to cancel). Raydo has no
            // status bar, so the removal is recorded and the call succeeds.
            "cancelNotificationWithTag" | "cancelAllNotifications" => {
                let package = str_arg(args, 0);
                self.state.lock().unwrap().posted.push((package, 0));
                Vec::new()
            }
            "enqueueToast" | "enqueueTextToast" => {
                let package = str_arg(args, 0);
                let token = args
                    .get(1)
                    .and_then(|v| match v {
                        Value::Binder(Some(id)) => Some(*id),
                        _ => None,
                    })
                    .unwrap_or(BinderId(0));
                let callback_arg = |index: usize| -> Option<BinderId> {
                    args.get(index).and_then(|v| match v {
                        Value::Binder(Some(id)) if id.0 != 0 => Some(*id),
                        _ => None,
                    })
                };
                let (text, kind, is_text) = if method.name == "enqueueTextToast" {
                    let Some(text) = char_sequence_arg(args, 2) else {
                        return Ok(CallResult {
                            reply: Vec::new(),
                            deliveries: Vec::new(),
                        });
                    };
                    (text, ToastCallbackKind::Text(callback_arg(6)), true)
                } else {
                    let Some(cb) = callback_arg(2) else {
                        return Ok(CallResult {
                            reply: Vec::new(),
                            deliveries: Vec::new(),
                        });
                    };
                    (String::new(), ToastCallbackKind::Custom(cb), false)
                };
                let raw_duration = int_arg(args, 3).max(0);
                let duration_ms = toast_duration_ms(raw_duration);
                let uid = raydo_parcel::calling_uid();
                let is_system = is_system_toast_caller(uid, &package);
                let is_app_rendered = !is_text;
                let deps = {
                    let st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.toast_deps.clone()
                };
                let target_sdk = deps.target_sdk(&package);
                let notifications_enabled = deps.notifications_enabled(&package, uid);
                let app_is_foreground = deps.app_is_foreground(uid);
                if !is_system && !notifications_enabled && !app_is_foreground {
                    return Ok(CallResult {
                        reply: Vec::new(),
                        deliveries: Vec::new(),
                    });
                }
                if is_app_rendered
                    && !is_system
                    && !deps.package_in_foreground_for_toast(uid)
                    && target_sdk >= CHANGE_BACKGROUND_CUSTOM_TOAST_BLOCK_MIN_SDK
                {
                    return Ok(CallResult {
                        reply: Vec::new(),
                        deliveries: Vec::new(),
                    });
                }
                let now = std::time::Instant::now();
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(index) = st
                    .toast_queue
                    .iter()
                    .position(|t| t.package == package && t.token == token)
                {
                    if let Some(record) = st.toast_queue.get_mut(index) {
                        record.raw_duration = raw_duration;
                        record.duration_ms = duration_ms;
                    }
                    let front = index == 0;
                    drop(st);
                    if front {
                        drive_toasts(&self.state, now, false);
                    }
                } else {
                    let count = st
                        .toast_queue
                        .iter()
                        .filter(|t| t.package == package)
                        .count();
                    if count >= MAX_PACKAGE_TOASTS {
                        return Ok(CallResult {
                            reply: Vec::new(),
                            deliveries: Vec::new(),
                        });
                    }
                    let record = QueuedToast {
                        package,
                        uid,
                        token,
                        kind,
                        raw_duration,
                        duration_ms,
                        text,
                        is_text,
                        is_system,
                        is_app_rendered,
                        target_sdk,
                        hide_at: None,
                    };
                    let index = if is_system {
                        let mut insert_at = 0;
                        while insert_at < st.toast_queue.len() {
                            let existing = &st.toast_queue[insert_at];
                            if insert_at == 0 && st.is_current_toast_shown {
                                insert_at += 1;
                                continue;
                            }
                            if !existing.is_system {
                                break;
                            }
                            insert_at += 1;
                        }
                        insert_at
                    } else {
                        st.toast_queue.len()
                    };
                    st.toast_queue.insert(index, record);
                    let front = index == 0;
                    drop(st);
                    if front {
                        drive_toasts(&self.state, now, false);
                    }
                }
                Vec::new()
            }
            "cancelToast" => {
                let package = str_arg(args, 0);
                let token = args
                    .get(1)
                    .and_then(|v| match v {
                        Value::Binder(Some(id)) => Some(*id),
                        _ => None,
                    })
                    .unwrap_or(BinderId(0));
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let index = st
                    .toast_queue
                    .iter()
                    .position(|t| t.package == package && t.token == token);
                let Some(index) = index else {
                    return Ok(CallResult {
                        reply: Vec::new(),
                        deliveries: Vec::new(),
                    });
                };
                st.cancelled_toasts.push(package);
                if index == 0 {
                    let done = st.toast_queue.pop_front().expect("front");
                    NotificationState::emit_toast_hidden(&mut st.toast_deliveries, &done);
                    st.is_current_toast_shown = false;
                    let last_was_text = done.is_text;
                    drop(st);
                    drive_toasts(&self.state, std::time::Instant::now(), last_was_text);
                } else {
                    st.toast_queue.remove(index);
                }
                Vec::new()
            }
            "finishToken" => Vec::new(),
            "createNotificationChannelGroups" => {
                let package = str_arg(args, 0);
                let groups = parceled_channels(args, 1);
                let mut st = self.state.lock().unwrap();
                for payload in groups {
                    let Some(id) = byte_string_field(&payload, 0) else {
                        continue;
                    };
                    st.channel_groups
                        .retain(|g| g.package != package || g.id != id);
                    st.channel_groups.push(StoredNotificationChannelGroup {
                        package: package.clone(),
                        id,
                        payload,
                    });
                }
                Vec::new()
            }
            "createNotificationChannels" | "createNotificationChannelsForPackage" => {
                // `createNotificationChannels(pkg, slice)` /
                // `createNotificationChannelsForPackage(pkg, uid, slice)`.
                let package = str_arg(args, 0);
                let slice_index = if method.name == "createNotificationChannels" {
                    1
                } else {
                    2
                };
                let channels = parceled_channels(args, slice_index);
                let mut st = self.state.lock().unwrap();
                for payload in channels {
                    let Some(id) = byte_string_field(&payload, 0) else {
                        continue;
                    };
                    let group = byte_string_field(&payload, 14);
                    st.channels.retain(|c| c.package != package || c.id != id);
                    st.channels.push(StoredNotificationChannel {
                        package: package.clone(),
                        id,
                        group,
                        payload,
                    });
                }
                Vec::new()
            }
            "updateNotificationChannelForPackage" => {
                let package = str_arg(args, 0);
                let payload = args.get(2).and_then(Value::as_parcelable).cloned();
                if let Some(payload) = payload {
                    if let Some(id) = byte_string_field(&payload, 0) {
                        let group = byte_string_field(&payload, 14);
                        let mut st = self.state.lock().unwrap();
                        st.channels.retain(|c| c.package != package || c.id != id);
                        st.channels.push(StoredNotificationChannel {
                            package,
                            id,
                            group,
                            payload,
                        });
                    }
                }
                Vec::new()
            }
            "updateNotificationChannelGroupForPackage" => {
                let package = str_arg(args, 0);
                let payload = args.get(2).and_then(Value::as_parcelable).cloned();
                if let Some(payload) = payload {
                    if let Some(id) = byte_string_field(&payload, 0) {
                        let mut st = self.state.lock().unwrap();
                        st.channel_groups
                            .retain(|g| g.package != package || g.id != id);
                        st.channel_groups.push(StoredNotificationChannelGroup {
                            package,
                            id,
                            payload,
                        });
                    }
                }
                Vec::new()
            }
            "getNotificationChannels" | "getNotificationChannelsForPackage" => {
                let package = str_arg(args, 0);
                let st = self.state.lock().unwrap();
                let items: Vec<Value> = st
                    .channels
                    .iter()
                    .filter(|c| c.package == package)
                    .map(|c| Value::Parcelable(c.payload.clone()))
                    .collect();
                vec![Value::TypedObject(crate::parcelable::parceled_list_of(
                    items,
                ))]
            }
            "getNotificationChannelsBypassingDnd"
            | "getNotificationChannelGroupsForPackage"
            | "getNotificationChannelGroups" => {
                // Groups and DND-bypassing channels are derived from stored
                // state. A group is returned only when the app created it; no
                // channels bypass DND on a device with no policy.
                let package = str_arg(args, 0);
                let st = self.state.lock().unwrap();
                let items: Vec<Value> = if method.name == "getNotificationChannelGroupsForPackage"
                    || method.name == "getNotificationChannelGroups"
                {
                    st.channel_groups
                        .iter()
                        .filter(|g| g.package == package)
                        .map(|g| Value::Parcelable(g.payload.clone()))
                        .collect()
                } else {
                    Vec::new()
                };
                vec![Value::TypedObject(crate::parcelable::parceled_list_of(
                    items,
                ))]
            }
            "getNotificationChannel" | "getNotificationChannelForPackage" => {
                // Args: package, uid, channelId, (featureId, includeDeleted).
                let package = str_arg(args, 0);
                let id = str_arg(args, 2);
                let st = self.state.lock().unwrap();
                let found = st
                    .channels
                    .iter()
                    .find(|c| c.package == package && c.id == id)
                    .map(|c| c.payload.clone());
                vec![Value::TypedObject(
                    found.unwrap_or(crate::value::Parcelable::Null),
                )]
            }
            "getConversationNotificationChannel" => {
                let package = str_arg(args, 0);
                let id = str_arg(args, 2);
                let st = self.state.lock().unwrap();
                let found = st
                    .channels
                    .iter()
                    .find(|c| c.package == package && c.id == id)
                    .map(|c| c.payload.clone());
                vec![Value::TypedObject(
                    found.unwrap_or(crate::value::Parcelable::Null),
                )]
            }
            "createConversationNotificationChannelForPackage" => {
                let package = str_arg(args, 0);
                let payload = args.get(2).and_then(Value::as_parcelable).cloned();
                if let Some(payload) = payload {
                    if let Some(id) = byte_string_field(&payload, 0) {
                        let group = byte_string_field(&payload, 14);
                        let mut st = self.state.lock().unwrap();
                        st.channels.retain(|c| c.package != package || c.id != id);
                        st.channels.push(StoredNotificationChannel {
                            package,
                            id,
                            group,
                            payload,
                        });
                    }
                }
                Vec::new()
            }
            "getNotificationChannelGroup"
            | "getNotificationChannelGroupForPackage"
            | "getPopulatedNotificationChannelGroupForPackage" => {
                let package = str_arg(args, 0);
                let id = if method.name == "getNotificationChannelGroup" {
                    str_arg(args, 1)
                } else if method.name == "getPopulatedNotificationChannelGroupForPackage" {
                    str_arg(args, 2)
                } else {
                    str_arg(args, 1)
                };
                let st = self.state.lock().unwrap();
                let found = st
                    .channel_groups
                    .iter()
                    .find(|g| g.package == package && g.id == id)
                    .map(|g| g.payload.clone());
                vec![Value::TypedObject(
                    found.unwrap_or(crate::value::Parcelable::Null),
                )]
            }
            "deleteNotificationChannel" => {
                let package = str_arg(args, 0);
                let id = str_arg(args, 1);
                self.state
                    .lock()
                    .unwrap()
                    .channels
                    .retain(|c| c.package != package || c.id != id);
                Vec::new()
            }
            "deleteNotificationChannelGroup" => {
                let package = str_arg(args, 0);
                let id = str_arg(args, 1);
                self.state
                    .lock()
                    .unwrap()
                    .channel_groups
                    .retain(|g| g.package != package || g.id != id);
                Vec::new()
            }
            "getNumNotificationChannelsForPackage" => {
                let package = str_arg(args, 0);
                let n = self
                    .state
                    .lock()
                    .unwrap()
                    .channels
                    .iter()
                    .filter(|c| c.package == package)
                    .count();
                vec![Value::Int(i32::try_from(n).unwrap_or(i32::MAX))]
            }
            "getBlockedChannelCount" | "getDeletedChannelCount" => vec![Value::Int(0)],
            "onlyHasDefaultChannel" => {
                let package = str_arg(args, 0);
                let st = self.state.lock().unwrap();
                let channels: Vec<_> = st
                    .channels
                    .iter()
                    .filter(|c| c.package == package)
                    .collect();
                vec![Value::Bool(
                    channels.is_empty()
                        || (channels.len() == 1 && channels[0].id == "miscellaneous"),
                )]
            }
            "areChannelsBypassingDnd" => vec![Value::Bool(false)],
            "getNotificationChannelGroupsFromPrivilegedListener"
            | "getNotificationChannelsFromPrivilegedListener"
            | "getAppActiveNotifications"
            | "getActiveNotificationsFromListener"
            | "getSnoozedNotificationsFromListener" => vec![Value::TypedObject(
                crate::parcelable::parceled_list_of(Vec::new()),
            )],
            "getConsolidatedNotificationPolicy"
            | "getZenModeConfig"
            | "getNotificationHistory"
            | "getAutomaticZenRule"
            | "getEffectsSuppressor" => {
                vec![Value::TypedObject(crate::value::Parcelable::Null)]
            }
            "getZenRules" => vec![Value::List(Some(Vec::new()))],
            // Android 14 `INotificationManager`:
            // `String getNotificationDelegate(String callingPkg)` and
            // `void setNotificationDelegate(String callingPkg, String delegate)`.
            "getNotificationDelegate" => {
                let package = str_arg(args, 0);
                let st = self.state.lock().unwrap();
                vec![Value::Str(st.delegates.get(&package).cloned())]
            }
            "setNotificationDelegate" => {
                let package = str_arg(args, 0);
                let delegate = args
                    .get(1)
                    .and_then(Value::as_str)
                    .filter(|d| !d.is_empty())
                    .map(str::to_string);
                let mut st = self.state.lock().unwrap();
                match delegate {
                    Some(delegate) => {
                        st.delegates.insert(package, delegate);
                    }
                    None => {
                        st.delegates.remove(&package);
                    }
                }
                Vec::new()
            }
            "setToastRateLimitingEnabled" => {
                let enable = args.first().and_then(Value::as_bool).unwrap_or(false);
                let caller = raydo_parcel::calling_uid();
                let deps = {
                    let st = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    st.toast_deps.clone()
                };
                if let Some(permissions) = &deps.permissions {
                    let allowed = permissions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .check_uid_permission(caller, MANAGE_TOAST_RATE_LIMITING)
                        == crate::permissions::PERMISSION_GRANTED;
                    if !allowed {
                        return Err(ServiceError::android(
                            crate::exception::EX_SECURITY,
                            format!("Requires permission {MANAGE_TOAST_RATE_LIMITING}"),
                        ));
                    }
                }
                let user_id = i32::try_from(caller / 100_000).unwrap_or(0);
                let packages = match &deps.permissions {
                    Some(permissions) => permissions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .packages_for_uid(caller),
                    None => Vec::new(),
                };
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if enable {
                    st.toast_rate_limiting_disabled_uids.remove(&caller);
                    for package in packages {
                        st.toast_rate_events.remove(&(user_id, package));
                    }
                } else {
                    st.toast_rate_limiting_disabled_uids.insert(caller);
                }
                Vec::new()
            }
            "setPrivateNotificationsAllowed" => {
                let allow = args.first().and_then(Value::as_bool).unwrap_or(true);
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.private_notifications_disallowed = !allow;
                Vec::new()
            }
            "getPrivateNotificationsAllowed" => {
                let st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                vec![Value::Bool(!st.private_notifications_disallowed)]
            }
            "setInterruptionFilter"
            | "clearRequestedListenerHints"
            | "requestHintsFromListener"
            | "silenceNotificationSound" => Vec::new(),
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// IStatusBarService
// ---------------------------------------------------------------------------

const TILE_ADD_REQUEST_ERROR_MISMATCHED_PACKAGE: i32 = 1000;
const TILE_ADD_REQUEST_ERROR_REQUEST_IN_PROGRESS: i32 = 1001;
const TILE_ADD_REQUEST_ERROR_BAD_COMPONENT: i32 = 1002;
const TILE_ADD_REQUEST_ERROR_NOT_CURRENT_USER: i32 = 1003;
const TILE_ADD_REQUEST_ERROR_APP_NOT_IN_FOREGROUND: i32 = 1004;

/// `IStatusBarService` state.
pub struct StatusBarState {
    /// Method names of the recorded calls, in order.
    pub calls: Vec<String>,
    /// `setImeWindowStatus` visibility values.
    pub ime_status: Vec<(BinderId, i32)>,
    /// Per-(user_id, token) disable flags `(what1, what2)`.
    pub disable_flags: std::collections::BTreeMap<(i32, BinderId), (i32, i32)>,
    pub nav_bar_mode: i32,
    pub last_system_key: i32,
    pub pending_tile_requests: std::collections::BTreeSet<String>,
    pub nearby_media_providers: Vec<BinderId>,
    /// SYSUI2: the system-UI action behind `expandNotificationsPanel`.
    expand_hook: Option<Arc<dyn Fn() -> Result<()> + Send + Sync>>,
}

impl std::fmt::Debug for StatusBarState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusBarState")
            .field("calls", &self.calls)
            .field("ime_status", &self.ime_status)
            .field("disable_flags", &self.disable_flags)
            .field("nav_bar_mode", &self.nav_bar_mode)
            .field("last_system_key", &self.last_system_key)
            .field("has_expand_hook", &self.expand_hook.is_some())
            .finish()
    }
}

impl Default for StatusBarState {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            ime_status: Vec::new(),
            disable_flags: std::collections::BTreeMap::new(),
            nav_bar_mode: 0,
            last_system_key: 0,
            pending_tile_requests: std::collections::BTreeSet::new(),
            nearby_media_providers: Vec::new(),
            expand_hook: None,
        }
    }
}

impl StatusBarState {
    /// New empty state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Install or clear the hook `expandNotificationsPanel` runs.
    pub fn set_expand_hook(&mut self, hook: Option<Arc<dyn Fn() -> Result<()> + Send + Sync>>) {
        self.expand_hook = hook;
    }

    /// The installed expand hook, if any.
    #[must_use]
    pub fn expand_hook(&self) -> Option<Arc<dyn Fn() -> Result<()> + Send + Sync>> {
        self.expand_hook.clone()
    }
}

/// `IStatusBarService` handler.
pub struct StatusBarService {
    state: Arc<Mutex<StatusBarState>>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    pms: Option<Arc<Mutex<crate::pms::PmsState>>>,
    atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
}

impl StatusBarService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<StatusBarState>>) -> Self {
        Self {
            state,
            permissions: None,
            pms: None,
            atms: None,
        }
    }

    #[must_use]
    pub fn with_permissions(
        mut self,
        permissions: Arc<Mutex<crate::permissions::PermissionStore>>,
    ) -> Self {
        self.permissions = Some(permissions);
        self
    }

    #[must_use]
    pub fn with_pms(mut self, pms: Arc<Mutex<crate::pms::PmsState>>) -> Self {
        self.pms = Some(pms);
        self
    }

    #[must_use]
    pub fn with_atms(mut self, atms: Arc<Mutex<crate::atms::AtmsState>>) -> Self {
        self.atms = Some(atms);
        self
    }

    fn enforce_permission(&self, permission: &str, method: &str) -> Result<()> {
        let caller = raydo_parcel::calling_uid();
        let allowed = match &self.permissions {
            Some(store) => {
                store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .check_uid_permission(caller, permission)
                    == crate::permissions::PERMISSION_GRANTED
            }
            None => matches!(caller % 100_000, 0 | 1000 | 2000),
        };
        if allowed {
            Ok(())
        } else {
            Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("{method}: uid {caller} requires {permission}"),
            ))
        }
    }

    fn tile_callback_delivery(callback: BinderId, result: i32) -> crate::host::PendingDelivery {
        let mut data = raydo_parcel::Parcel::new();
        let _ = data.write_interface_token("com.android.internal.statusbar.IAddTileResultCallback");
        data.write_int32(result);
        crate::host::PendingDelivery {
            target: callback,
            interface: "com.android.internal.statusbar.IAddTileResultCallback".into(),
            code: 1,
            method: "onTileRequest".into(),
            data,
        }
    }
}

impl ServiceObject for StatusBarService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "com.android.internal.statusbar.IStatusBarService" {
            return Err(unsupported(interface, method));
        }
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            "expandNotificationsPanel" => {
                let hook = {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.calls.push(method.name.clone());
                    state.expand_hook()
                };
                if let Some(hook) = hook {
                    hook()?;
                }
                Vec::new()
            }
            "collapsePanels" | "togglePanel" => {
                // LOCK_DOWN_COLLAPSE_STATUS_BAR is enabled after Android 11.
                let caller = raydo_parcel::calling_uid();
                let targets_12 = self.pms.as_ref().is_none_or(|pms| {
                    pms.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .packages
                        .iter()
                        .find(|package| package.app.uid as u32 == caller)
                        .is_none_or(|package| package.app.target_sdk > 30)
                });
                let permission = if targets_12 {
                    "android.permission.STATUS_BAR"
                } else {
                    "android.permission.EXPAND_STATUS_BAR"
                };
                self.enforce_permission(permission, &method.name)?;
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .calls
                    .push(method.name.clone());
                Vec::new()
            }
            "handleSystemKey" => {
                self.enforce_permission("android.permission.STATUS_BAR", &method.name)?;
                let key_code = args
                    .first()
                    .and_then(Value::as_parcelable)
                    .and_then(|p| p.field(7))
                    .and_then(Value::as_int)
                    .unwrap_or(0);
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.calls.push(method.name.clone());
                state.last_system_key = key_code;
                Vec::new()
            }
            "getLastSystemKey" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Int(state.last_system_key)]
            }
            "disable" | "disableForUser" | "disable2" | "disable2ForUser" => {
                let what = int_arg(args, 0);
                let token = args
                    .get(1)
                    .and_then(Value::as_binder)
                    .unwrap_or(BinderId::NULL);
                let user_id = if method.name.ends_with("ForUser") {
                    int_arg(args, 3)
                } else {
                    0
                };
                let is_two = method.name.starts_with("disable2");
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.calls.push(method.name.clone());
                let entry = state.disable_flags.entry((user_id, token)).or_insert((0, 0));
                if is_two {
                    entry.1 = what;
                } else {
                    entry.0 = what;
                }
                if *entry == (0, 0) {
                    state.disable_flags.remove(&(user_id, token));
                }
                Vec::new()
            }
            "getDisableFlags" => {
                let token = args
                    .first()
                    .and_then(Value::as_binder)
                    .unwrap_or(BinderId::NULL);
                let user_id = int_arg(args, 1);
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let (w1, w2) = if token != BinderId::NULL {
                    state
                        .disable_flags
                        .get(&(user_id, token))
                        .copied()
                        .unwrap_or((0, 0))
                } else {
                    state
                        .disable_flags
                        .iter()
                        .filter(|((u, _), _)| *u == user_id)
                        .fold((0, 0), |(a1, a2), (_, &(b1, b2))| (a1 | b1, a2 | b2))
                };
                vec![Value::IntArray(Some(vec![w1, w2]))]
            }
            "setNavBarMode" => {
                self.enforce_permission("android.permission.STATUS_BAR", &method.name)?;
                let mode = int_arg(args, 0);
                if mode != 0 && mode != 1 {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Invalid nav bar mode: {mode}"),
                    ));
                }
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.calls.push(method.name.clone());
                state.nav_bar_mode = mode;
                Vec::new()
            }
            "getNavBarMode" => {
                self.enforce_permission("android.permission.STATUS_BAR", &method.name)?;
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Int(state.nav_bar_mode)]
            }
            "requestAddTile" => {
                let comp = args.first().and_then(Value::as_parcelable);
                let pkg = comp
                    .and_then(|c| c.field(0))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let cls = comp
                    .and_then(|c| c.field(1))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let user_id = int_arg(args, 3);
                let callback = args.get(4).and_then(Value::as_binder);
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .calls
                    .push(method.name.clone());
                let caller = raydo_parcel::calling_uid();
                let mut error_code = None;
                if user_id != 0 {
                    error_code = Some(TILE_ADD_REQUEST_ERROR_NOT_CURRENT_USER);
                } else if let Some(pms) = &self.pms {
                    let pms = pms.lock().unwrap_or_else(|e| e.into_inner());
                    match pms.lookup(Some(&pkg)) {
                        None => {
                            error_code = Some(TILE_ADD_REQUEST_ERROR_MISMATCHED_PACKAGE);
                        }
                        Some(installed) => {
                            if !matches!(caller % 100_000, 0 | 1000 | 2000)
                                && installed.app.uid as u32 != caller
                            {
                                error_code = Some(TILE_ADD_REQUEST_ERROR_MISMATCHED_PACKAGE);
                            } else {
                                let svc = installed.services.iter().find(|s| s.name == cls);
                                let valid = svc.is_some_and(|s| {
                                    s.exported
                                        && pms.is_component_enabled(&pkg, &cls)
                                        && s.permission
                                            == "android.permission.BIND_QUICK_SETTINGS_TILE"
                                });
                                if !valid {
                                    error_code = Some(TILE_ADD_REQUEST_ERROR_BAD_COMPONENT);
                                }
                            }
                        }
                    }
                }
                if error_code.is_none() {
                    let in_foreground = self.atms.as_ref().is_none_or(|atms| {
                        atms.lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .has_resumed_activity(caller)
                    });
                    if !in_foreground {
                        error_code = Some(TILE_ADD_REQUEST_ERROR_APP_NOT_IN_FOREGROUND);
                    }
                }
                if error_code.is_none() {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if !state.pending_tile_requests.insert(pkg) {
                        error_code = Some(TILE_ADD_REQUEST_ERROR_REQUEST_IN_PROGRESS);
                    }
                }
                if let (Some(cb), Some(code)) = (callback, error_code) {
                    deliveries.push(Self::tile_callback_delivery(cb, code));
                }
                Vec::new()
            }
            "cancelRequestAddTile" => {
                let pkg = args.first().and_then(Value::as_str).unwrap_or("");
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.calls.push(method.name.clone());
                state.pending_tile_requests.remove(pkg);
                Vec::new()
            }
            "registerNearbyMediaDevicesProvider" => {
                self.enforce_permission(
                    "android.permission.MEDIA_CONTENT_CONTROL",
                    &method.name,
                )?;
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.calls.push(method.name.clone());
                if let Some(provider) = args.first().and_then(Value::as_binder) {
                    if !state.nearby_media_providers.contains(&provider) {
                        state.nearby_media_providers.push(provider);
                    }
                }
                Vec::new()
            }
            "unregisterNearbyMediaDevicesProvider" => {
                self.enforce_permission(
                    "android.permission.MEDIA_CONTENT_CONTROL",
                    &method.name,
                )?;
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.calls.push(method.name.clone());
                if let Some(provider) = args.first().and_then(Value::as_binder) {
                    state.nearby_media_providers.retain(|&p| p != provider);
                }
                Vec::new()
            }
            "updateMediaTapToTransferSenderDisplay"
            | "updateMediaTapToTransferReceiverDisplay" => {
                self.enforce_permission(
                    "android.permission.MEDIA_CONTENT_CONTROL",
                    &method.name,
                )?;
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .calls
                    .push(method.name.clone());
                Vec::new()
            }
            "expandSettingsPanel"
            | "setIcon"
            | "setIconVisibility"
            | "removeIcon"
            | "onPanelRevealed"
            | "onPanelHidden"
            | "clearNotificationEffects"
            | "showInattentiveSleepWarning"
            | "dismissInattentiveSleepWarning"
            | "startTracing"
            | "stopTracing"
            | "suppressAmbientDisplay"
            | "requestTileServiceListeningState" => {
                self.state.lock().unwrap().calls.push(method.name.clone());
                Vec::new()
            }
            "setImeWindowStatus" => {
                let token = args
                    .first()
                    .and_then(Value::as_binder)
                    .unwrap_or(BinderId(0));
                let visibility = int_arg(args, 1);
                self.state
                    .lock()
                    .unwrap()
                    .ime_status
                    .push((token, visibility));
                Vec::new()
            }
            "isTracing" => vec![Value::Bool(false)],
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult { reply, deliveries })
    }
}

#[cfg(test)]
mod toast_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn notification_method(name: &str) -> &'static MethodInfo {
        raydo_aidl::lookup_by_name("android.app.INotificationManager", name)
            .expect("INotificationManager method")
    }

    fn text_toast_args(
        package: &str,
        token: u64,
        text: &str,
        duration: i32,
        callback: Option<u64>,
    ) -> Vec<Value> {
        vec![
            Value::Str(Some(package.into())),
            Value::Binder(Some(BinderId(token))),
            Value::Cond {
                present: true,
                values: vec![Value::Cond {
                    present: true,
                    values: vec![Value::Str(Some(text.into()))],
                }],
            },
            Value::Int(duration),
            Value::Bool(false),
            Value::Int(0),
            callback.map_or(Value::Binder(None), |id| Value::Binder(Some(BinderId(id)))),
        ]
    }

    fn enqueue_text(
        service: &mut NotificationService,
        package: &str,
        token: u64,
        text: &str,
        duration: i32,
        callback: Option<u64>,
    ) {
        service
            .call(
                "android.app.INotificationManager",
                notification_method("enqueueTextToast"),
                &text_toast_args(package, token, text, duration, callback),
            )
            .expect("enqueueTextToast");
    }

    #[test]
    fn fifo_queue_uses_text_animation_delays_and_shows_one_toast_at_a_time() {
        let state = Arc::new(Mutex::new(NotificationState::new()));
        let mut service = NotificationService::new(Arc::clone(&state));
        enqueue_text(&mut service, "pkg", 101, "one", 0, Some(51));
        enqueue_text(&mut service, "pkg", 102, "two", 1, Some(52));

        let (first_hide, shows, deliveries) = {
            let mut st = state.lock().unwrap();
            let first_hide = st.toast_queue.front().and_then(|t| t.hide_at);
            let shown = st.shown_toasts.clone();
            let deliveries = st.drain_toast_deliveries();
            (first_hide, shown, deliveries)
        };
        let first_hide = first_hide.expect("first toast has a hide deadline");
        assert_eq!(shows.len(), 1);
        assert_eq!(shows[0].text, "one");
        assert_eq!(shows[0].duration_ms, 2000);
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].target, BinderId(51));
        assert_eq!(deliveries[0].code, 1);
        assert_eq!(deliveries[0].method, "onToastShown");
        {
            let st = state.lock().unwrap();
            assert_eq!(st.toast_queue.len(), 2);
            assert_eq!(st.toast_queue[1].hide_at, None);
        }

        drive_toasts(&state, first_hide, false);
        let (second_hide, remaining, shows, deliveries) = {
            let mut st = state.lock().unwrap();
            let second_hide = st.toast_queue.front().and_then(|t| t.hide_at);
            let shows = st.shown_toasts.clone();
            let deliveries = st.drain_toast_deliveries();
            let remaining = st.toast_queue.len();
            (second_hide, remaining, shows, deliveries)
        };
        assert_eq!(second_hide, Some(first_hide + Duration::from_millis(4083)));
        assert_eq!(remaining, 1);
        assert_eq!(shows.len(), 2);
        assert_eq!(shows[1].text, "two");
        assert_eq!(shows[1].duration_ms, 3500);
        assert_eq!(deliveries.len(), 2);
        assert_eq!((deliveries[0].target, deliveries[0].code), (BinderId(51), 2));
        assert_eq!((deliveries[1].target, deliveries[1].code), (BinderId(52), 1));
    }

    #[test]
    fn duplicate_enqueue_updates_duration_without_rescheduling_or_reshowing() {
        let state = Arc::new(Mutex::new(NotificationState::new()));
        let mut service = NotificationService::new(Arc::clone(&state));
        enqueue_text(&mut service, "pkg", 101, "one", 0, Some(51));
        let hide_at = {
            let mut st = state.lock().unwrap();
            let _ = st.drain_toast_deliveries();
            st.toast_queue.front().and_then(|t| t.hide_at)
        };
        enqueue_text(&mut service, "pkg", 101, "one", 1, Some(51));
        let st = state.lock().unwrap();
        assert_eq!(st.shown_toasts.len(), 1);
        assert_eq!(st.toast_queue.len(), 1);
        let front = st.toast_queue.front().unwrap();
        assert_eq!(front.raw_duration, 1);
        assert_eq!(front.duration_ms, 3500);
        assert_eq!(front.hide_at, hide_at);
        assert!(st.toast_deliveries.is_empty());
    }

    #[test]
    fn package_cannot_queue_more_than_five_toasts() {
        let state = Arc::new(Mutex::new(NotificationState::new()));
        let mut service = NotificationService::new(Arc::clone(&state));
        for token in 201..=206 {
            enqueue_text(&mut service, "pkg", token, "text", 0, None);
        }
        assert_eq!(state.lock().unwrap().toast_queue.len(), 5);
        loop {
            let deadline = state.lock().unwrap().next_toast_deadline();
            let Some(deadline) = deadline else {
                break;
            };
            drive_toasts(&state, deadline + Duration::from_millis(1), false);
        }
        let st = state.lock().unwrap();
        assert_eq!(st.shown_toasts.len(), 5);
        assert!(st.toast_queue.iter().all(|t| t.token != BinderId(206)));
    }

    #[test]
    fn rate_limiter_enforces_three_five_and_six_in_windows() {
        let mut state = NotificationState::new();
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(state.is_within_toast_quota(10001, "pkg", t0));
            state.note_toast_event(10001, "pkg", t0);
        }
        assert!(!state.is_within_toast_quota(10001, "pkg", t0 + Duration::from_millis(1)));
        let t20 = t0 + Duration::from_millis(20_000);
        assert!(state.is_within_toast_quota(10001, "pkg", t20));
        for _ in 0..2 {
            assert!(state.is_within_toast_quota(10001, "pkg", t20));
            state.note_toast_event(10001, "pkg", t20);
        }
        assert!(!state.is_within_toast_quota(10001, "pkg", t20 + Duration::from_millis(1)));
        let t42 = t0 + Duration::from_millis(42_000);
        assert!(state.is_within_toast_quota(10001, "pkg", t42));
        state.note_toast_event(10001, "pkg", t42);
        assert!(!state.is_within_toast_quota(10001, "pkg", t42 + Duration::from_millis(1)));
    }

    #[test]
    fn rate_limiting_toggle_requires_permission_and_clears_uid_events() {
        let state = Arc::new(Mutex::new(NotificationState::new()));
        {
            let mut st = state.lock().unwrap();
            let mut store = crate::permissions::PermissionStore::new();
            store.set_uid_grants(vec![(10123, "pkg".into(), Vec::new())]);
            st.toast_deps.permissions = Some(Arc::new(Mutex::new(store)));
        }
        let mut service = NotificationService::new(Arc::clone(&state));
        raydo_parcel::push_calling_identity(10123, 77);
        let denied = service.call(
            "android.app.INotificationManager",
            notification_method("setToastRateLimitingEnabled"),
            &[Value::Bool(false)],
        );
        assert!(denied.is_err());
        {
            let st = state.lock().unwrap();
            assert!(!st.toast_rate_limiting_disabled_uids.contains(&10123));
        }
        state
            .lock()
            .unwrap()
            .toast_deps
            .permissions
            .as_ref()
            .unwrap()
            .lock()
            .unwrap()
            .adopt_shell_identity(
                10123,
                "android.widget.cts".into(),
                Some(vec![MANAGE_TOAST_RATE_LIMITING.to_string()]),
            );
        service
            .call(
                "android.app.INotificationManager",
                notification_method("setToastRateLimitingEnabled"),
                &[Value::Bool(false)],
            )
            .expect("disable rate limiting");
        {
            let st = state.lock().unwrap();
            assert!(st.toast_rate_limiting_disabled_uids.contains(&10123));
        }
        state
            .lock()
            .unwrap()
            .toast_rate_events
            .insert((0, "pkg".into()), vec![Instant::now()]);
        service
            .call(
                "android.app.INotificationManager",
                notification_method("setToastRateLimitingEnabled"),
                &[Value::Bool(true)],
            )
            .expect("enable rate limiting");
        let st = state.lock().unwrap();
        assert!(!st.toast_rate_limiting_disabled_uids.contains(&10123));
        assert!(!st.toast_rate_events.contains_key(&(0, "pkg".into())));
        drop(st);
        raydo_parcel::registry::pop_calling_identity();
    }
}
