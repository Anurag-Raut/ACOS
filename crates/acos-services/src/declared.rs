//! The **declared** service set: interfaces an app can reach through
//! `ServiceManager` that the measured hello-views trace never calls.
//!
//! These exist because the launch trace is not the whole surface: the reference
//! apps only exercise the calls they make. Everything here is still answered
//! from the *mechanically decoded* `acos-aidl` tables (see
//! `acos_aidl::generate::DECLARED_INTERFACES`), never from a hand-typed code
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
//!   `set*`/watching/history calls stay rejected with
//!   [`ServiceError::UnsupportedAndroidApi`]; no callback is delivered.
//! * `IPermissionManager.getPermissionFlags` → 0, `shouldShowRequestPermission-
//!   Rationale` → false, and the runtime-permission mutators are **recorded**
//!   no-ops (they would change system state on Android, so they are reported as
//!   [`ServiceError::UnsupportedAndroidApi`] instead).
//! * `IUserManager` → the single ACOS user (`id = 0`, `UserHandle.USER_SYSTEM`,
//!   name `ACOS`). It is a real state machine: create/remove/rename are
//!   `UnsupportedAndroidApi`, not silent successes.
//! * `INotificationManager` → notifications are **not displayed** (there is no
//!   status bar). `enqueue*`/`cancel*` are recorded and report
//!   `UnsupportedAndroidApi`; the read-only queries answer "nothing enabled".
//! * `IStatusBarService` → minimal: panel/icon/session transactions are
//!   recorded no-ops, everything else is unsupported.
//! * `IConnectivityManager` lives in [`crate::connectivity`] (NET1): the
//!   default-network state machine and the `NetworkCallback` protocol.

use std::sync::{Arc, Mutex};

use acos_aidl::MethodInfo;
use acos_parcel::binder::BinderId;

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, ServiceObject};
use crate::value::Value;

const OP_LEGACY_STORAGE: i32 = 87;
const OP_MANAGE_EXTERNAL_STORAGE: i32 = 92;
/// `AppOpsManager.MODE_ALLOWED`.
pub const MODE_ALLOWED: i32 = 0;
/// `AppOpsManager.MODE_IGNORED`.
pub const MODE_IGNORED: i32 = 1;
/// `AppOpsManager.MODE_ERRORED`.
pub const MODE_ERRORED: i32 = 2;
/// `AppOpsManager.MODE_DEFAULT` (kept for `startIfModeDefault` semantics).
const MODE_DEFAULT: i32 = 3;

/// `PackageManager.PERMISSION_GRANTED`.
pub const PERMISSION_GRANTED: i32 = 0;
/// `PackageManager.PERMISSION_DENIED`.
pub const PERMISSION_DENIED: i32 = -1;

/// The ACOS user id (`UserHandle.USER_SYSTEM`).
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
/// The wire shape (see `acos_aidl::decode`) is `Cond { marker: I32, ops:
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
/// ACOS models only the two-actor proxy/proxied chain used by the framework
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
    let caller = acos_parcel::calling_uid();
    let app_id = caller % 100_000;
    if app_id == 0 || app_id == 1000 {
        return true;
    }
    store.is_some_and(|store| {
        store.check_uid_permission(caller, UPDATE_APP_OPS_STATS)
            == crate::permissions::PERMISSION_GRANTED
    })
}

/// ACOS has no `PermissionManager.registerAttributionSource` registry yet, so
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
    let calling_pid = acos_parcel::calling_pid();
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
    let caller_uid = acos_parcel::calling_uid();
    if i64::from(source.uid) == i64::from(caller_uid) {
        return Ok(());
    }
    if acos_parcel::calling_pid() == acos_parcel::process_identity().pid {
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
    let caller_uid = acos_parcel::calling_uid();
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
}

/// `IAppOpsService` handler.
pub struct AppOpsService {
    state: Arc<Mutex<AppOpsState>>,
    store: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
}

impl AppOpsService {
    /// Wrap shared state without a session permission table.
    #[must_use]
    pub fn new(state: Arc<Mutex<AppOpsState>>) -> Self {
        Self { state, store: None }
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
        store: Option<&crate::permissions::PermissionStore>,
    ) -> i32 {
        if matches!(code, OP_LEGACY_STORAGE | OP_MANAGE_EXTERNAL_STORAGE) {
            let granted = match store {
                Some(store) => {
                    let caller = crate::shared_storage::StorageCaller::for_uid(store, uid as u32);
                    if code == OP_LEGACY_STORAGE {
                        caller.legacy
                    } else {
                        caller.all_files
                    }
                }
                None => {
                    code == OP_MANAGE_EXTERNAL_STORAGE
                        && self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .legacy_granted(crate::permissions::MANAGE_EXTERNAL_STORAGE)
                }
            };
            return if granted { MODE_ALLOWED } else { MODE_ERRORED };
        }
        let meta = &APP_OPS[Self::effective_switch(code) as usize];
        if let Some(permission) = meta.permission {
            let granted = match store {
                Some(store) => {
                    store.check_uid_permission(uid as u32, permission)
                        == crate::permissions::PERMISSION_GRANTED
                }
                None => self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .legacy_granted(permission),
            };
            return if granted { MODE_ALLOWED } else { MODE_ERRORED };
        }
        match meta.default_mode {
            MODE_IGNORED => MODE_IGNORED,
            MODE_ERRORED => MODE_ERRORED,
            _ => MODE_ALLOWED,
        }
    }

    /// The mode of one app op for `IPermissionChecker.checkOp`, which runs in the
    /// system server and so does not test who the caller is.
    pub(crate) fn mode_for_checker(
        store: &crate::permissions::PermissionStore,
        code: i32,
        uid: i32,
        package: &str,
    ) -> Result<i32> {
        check_operation_range(code)?;
        if !package_valid_for_uid(store, uid, package) {
            return Ok(MODE_ERRORED);
        }
        Ok(Self::new(Arc::default()).mode_for(code, uid, Some(store)))
    }

    fn check_mode(&self, code: i32, uid: i32, package: &str) -> i32 {
        let guard = self
            .store
            .as_ref()
            .map(|store| store.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let store = guard.as_deref();
        if let Some(store) = store {
            let may_ask = caller_may_act_for(uid, store)
                || may_manage_modes(acos_parcel::calling_uid(), store);
            if !may_ask || !package_valid_for_uid(store, uid, package) {
                return MODE_ERRORED;
            }
        }
        self.mode_for(code, uid, store)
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
    let caller = acos_parcel::calling_uid();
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

impl ServiceObject for AppOpsService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "com.android.internal.app.IAppOpsService" {
            return Err(unsupported(interface, method));
        }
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
                        let proxy_mode = self.mode_for(code, source.uid, store);
                        let proxied_mode = self.mode_for(code, proxied.uid, store);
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
                        let proxy_mode = self.mode_for(code, source.uid, store);
                        let proxied_mode = self.mode_for(code, proxied.uid, store);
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
                // ACOS does not collect runtime app-op access messages. Return a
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
            "setMode" | "setUidMode" => {
                let code = int_arg(args, 0);
                let uid = int_arg(args, 1);
                let (named, mode) = if method.name == "setMode" {
                    (Some(str_arg(args, 2)), int_arg(args, 3))
                } else {
                    (None, int_arg(args, 2))
                };
                if code != OP_MANAGE_EXTERNAL_STORAGE {
                    return Err(unsupported(interface, method));
                }
                let Some(store) = &self.store else {
                    return Err(unsupported(interface, method));
                };
                let mut store = store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let caller = acos_parcel::calling_uid();
                if !may_manage_modes(caller, &store) {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!(
                            "uid {caller} does not have android.permission.MANAGE_APP_OPS_MODES."
                        ),
                    ));
                }
                let package = named
                    .or_else(|| store.package_for_uid(uid as u32))
                    .unwrap_or_default();
                if !package_valid_for_uid(&store, uid, &package) {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!("Package {package} does not belong to {uid}"),
                    ));
                }
                store.set_all_files_access(&package, mode == MODE_ALLOWED);
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .mode_changes
                    .push((code, uid, mode, package));
                Vec::new()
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
// IPermissionManager
// ---------------------------------------------------------------------------

/// `IPermissionManager` state (nothing granted at runtime; manifest
/// permissions are answered by the PMS).
#[derive(Debug, Default)]
pub struct PermissionState {
    /// Recorded runtime-permission mutations.
    pub mutations: Vec<(String, String, i32)>,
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
            "isPermissionRevokedByPolicy" => vec![Value::Bool(false)],
            "getAllowlistedRestrictedPermissions" => vec![Value::List(Some(Vec::new()))],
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

/// `IUserManager` state: exactly one user (id 0, `ACOS`).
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
    /// The single-user ACOS state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            user_id: USER_SYSTEM,
            name: "ACOS".to_string(),
            mutations: Vec::new(),
        }
    }

    fn user_info(&self) -> Value {
        // `android.content.pm.UserInfo.writeToParcel`: id, name, flags, iconPath,
        // (optional) userType, (optional) restricted profile parent.
        Value::TypedObject(crate::value::Parcelable::ordered(
            "android.content.pm.UserInfo",
            vec![
                Value::Int(self.user_id),
                Value::Str8(Some(self.name.clone())),
                Value::Int(0),
                Value::Str8(None),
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
            "hasUserRestriction" | "hasBaseUserRestriction" => vec![Value::Bool(false)],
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
pub const MODE_ATTENTION_THEME_OVERLAY_OFF: i32 = 1000;
pub const UI_MODE_TYPE_MASK: i32 = 0x0f;
pub const UI_MODE_TYPE_NORMAL: i32 = 1;
pub const UI_MODE_NIGHT_MASK: i32 = 0x30;
pub const UI_MODE_NIGHT_UNDEFINED: i32 = 0x00;
pub const UI_MODE_NIGHT_NO: i32 = 0x10;
pub const UI_MODE_NIGHT_YES: i32 = 0x20;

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
    pub app_night_modes: std::collections::BTreeMap<u32, i32>,
    pub pending_app_ui_mode: Option<(u32, i32)>,
    pub mutations: Vec<String>,
}

impl UiModeState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            night_mode: MODE_NIGHT_NO,
            custom_night_mode_type: MODE_NIGHT_CUSTOM_TYPE_UNKNOWN,
            app_night_modes: std::collections::BTreeMap::new(),
            pending_app_ui_mode: None,
            mutations: Vec::new(),
        }
    }

    #[must_use]
    pub fn new_with_night_mode(night_mode: i32) -> Self {
        Self {
            night_mode,
            custom_night_mode_type: MODE_NIGHT_CUSTOM_TYPE_UNKNOWN,
            app_night_modes: std::collections::BTreeMap::new(),
            pending_app_ui_mode: None,
            mutations: Vec::new(),
        }
    }

    pub fn set_night_mode(&mut self, night_mode: i32) {
        self.night_mode = night_mode;
        self.custom_night_mode_type = MODE_NIGHT_CUSTOM_TYPE_UNKNOWN;
    }

    pub fn set_application_night_mode(&mut self, uid: u32, mode: i32) -> i32 {
        if mode == MODE_NIGHT_AUTO {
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
        ui_mode_for_night_mode(self.effective_night_mode_for_uid(uid))
    }

    pub fn take_pending_app_ui_mode(&mut self) -> Option<(u32, i32)> {
        self.pending_app_ui_mode.take()
    }

    #[must_use]
    pub const fn is_night_mode(&self) -> bool {
        self.night_mode == MODE_NIGHT_YES
    }

    #[must_use]
    pub const fn ui_mode(&self) -> i32 {
        ui_mode_for_night_mode(self.night_mode)
    }
}

pub struct UiModeService {
    state: Arc<Mutex<UiModeState>>,
    wms: Option<Arc<Mutex<crate::wms::WmsState>>>,
}

impl UiModeService {
    #[must_use]
    pub fn new(state: Arc<Mutex<UiModeState>>) -> Self {
        Self { state, wms: None }
    }

    #[must_use]
    pub fn with_wms(mut self, wms: Arc<Mutex<crate::wms::WmsState>>) -> Self {
        self.wms = Some(wms);
        self
    }

    fn sync_wms(&self, ui_mode: i32) {
        if let Some(wms) = &self.wms {
            wms.lock()
                .unwrap_or_else(|e| e.into_inner())
                .wm
                .set_ui_mode(ui_mode);
        }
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
        let reply = match method.name.as_str() {
            "getCurrentModeType" => vec![Value::Int(UI_MODE_TYPE_NORMAL)],
            "getNightMode" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Int(state.night_mode)]
            }
            "setNightMode" | "setNightModeForUser" | "setNightModeForUserWithDisplay" => {
                let mode = int_arg(args, 0);
                match mode {
                    MODE_NIGHT_NO | MODE_NIGHT_YES => {
                        let ui_mode = {
                            let mut state =
                                self.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.set_night_mode(mode);
                            state.mutations.push(method.name.clone());
                            state.ui_mode()
                        };
                        self.sync_wms(ui_mode);
                        vec![]
                    }
                    MODE_NIGHT_AUTO | MODE_NIGHT_CUSTOM => {
                        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        state.mutations.push(method.name.clone());
                        return Err(unsupported(interface, method));
                    }
                    other => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Unknown mode: {other}"),
                        ));
                    }
                }
            }
            "setNightModeActivated" | "setNightModeActivatedForCustomMode" => {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let custom_type = if method.name == "setNightModeActivatedForCustomMode" {
                    int_arg(args, 0)
                } else {
                    state.custom_night_mode_type
                };
                if custom_type != state.custom_night_mode_type
                    || !matches!(state.night_mode, MODE_NIGHT_NO | MODE_NIGHT_YES)
                {
                    vec![Value::Bool(false)]
                } else {
                    let active = if method.name == "setNightModeActivatedForCustomMode" {
                        args.get(1).and_then(Value::as_bool).unwrap_or(false)
                    } else {
                        args.first().and_then(Value::as_bool).unwrap_or(false)
                    };
                    if active && state.night_mode == MODE_NIGHT_NO {
                        state.set_night_mode(MODE_NIGHT_YES);
                    } else if !active && state.night_mode == MODE_NIGHT_YES {
                        state.set_night_mode(MODE_NIGHT_NO);
                    }
                    let ui_mode = state.ui_mode();
                    drop(state);
                    self.sync_wms(ui_mode);
                    vec![Value::Bool(true)]
                }
            }
            "getNightModeCustomType" => {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                vec![Value::Int(state.custom_night_mode_type)]
            }
            "getAttentionModeThemeOverlay" => vec![Value::Int(MODE_ATTENTION_THEME_OVERLAY_OFF)],
            "getContrast" => vec![Value::Float(0.0)],
            "isNightModeLocked" | "isUiModeLocked" | "isUiModeLockedForUser" => {
                vec![Value::Bool(false)]
            }
            "addCallback" | "removeCallback" => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mutations
                    .push(method.name.clone());
                vec![]
            }
            "setApplicationNightMode" => {
                let mode = int_arg(args, 0);
                match mode {
                    MODE_NIGHT_AUTO | MODE_NIGHT_NO | MODE_NIGHT_YES => {
                        let uid = acos_parcel::calling_uid();
                        let ui_mode = {
                            let mut state =
                                self.state.lock().unwrap_or_else(|e| e.into_inner());
                            state.mutations.push(method.name.clone());
                            state.set_application_night_mode(uid, mode)
                        };
                        self.sync_wms(ui_mode);
                        vec![]
                    }
                    MODE_NIGHT_CUSTOM => {
                        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                        state.mutations.push(method.name.clone());
                        return Err(unsupported(interface, method));
                    }
                    other => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Unknown mode: {other}"),
                        ));
                    }
                }
            }
            "setNightModeCustomType"
            | "setAttentionModeThemeOverlay"
            | "enableCarMode"
            | "disableCarMode"
            | "disableCarModeByCallingPackage"
            | "setDesktopMode"
            | "setCarMode"
            | "addContrastChangeListener"
            | "removeContrastChangeListener"
            | "setCustomNightModeStart"
            | "setCustomNightModeEnd" => {
                self.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .mutations
                    .push(method.name.clone());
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
    /// Every toast the framework asked the (in-process) system service to show,
    /// in order. This is the real `Toast.show()` -> `INotificationManager`
    /// request, with the text the framework serialised.
    pub shown_toasts: Vec<ToastRecord>,
    /// Toasts `cancelToast`/`hide` removed before their duration elapsed.
    pub cancelled_toasts: Vec<String>,
}

/// One toast request the system service received.
///
/// Android's `NotificationManagerService` renders a text toast itself (in the
/// system process) for `duration` milliseconds. ACOS has no separate system
/// process, so the request is recorded here with its real text/duration and the
/// runtime renders it as the system overlay it is (see `view_tree::toast_nodes`
/// and the structured `AcosToast` log event).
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
            // Android would post/clear/alter notification state. ACOS has no
            // status bar, so this is recorded and reported as unsupported.
            "enqueueNotificationWithTag" => {
                let package = str_arg(args, 0);
                let id = int_arg(args, 3);
                self.state.lock().unwrap().posted.push((package, id));
                Vec::new()
            }
            // A real NMS removes the notification and returns normally (it
            // does not throw when there is nothing to cancel). ACOS has no
            // status bar, so the removal is recorded and the call succeeds.
            "cancelNotificationWithTag" | "cancelAllNotifications" => {
                let package = str_arg(args, 0);
                self.state.lock().unwrap().posted.push((package, 0));
                Vec::new()
            }
            "enqueueToast" | "enqueueTextToast" => {
                let package = str_arg(args, 0);
                // `enqueueTextToast(pkg, token, CharSequence text, int duration,
                // …)`: the text arrives as the AIDL nullable-CharSequence group
                // (`int32 present` + `int32 TextUtils flag` + string8).
                let text = char_sequence_arg(args, 2).unwrap_or_default();
                let duration_ms = int_arg(args, 3).max(0) as i64;
                let duration_ms = match duration_ms {
                    0 => 2000, // Toast.LENGTH_SHORT
                    1 => 3500, // Toast.LENGTH_LONG
                    ms => ms,
                };
                let mut st = self.state.lock().unwrap();
                st.toasts.push(package.clone());
                st.shown_toasts.push(ToastRecord {
                    package,
                    text,
                    duration_ms,
                    shown_at: std::time::SystemTime::now(),
                });
                // A real NMS answers `enqueueTextToast` with no exception: the
                // toast is now the system's to show, and the caller's
                // `Toast.show()` returns.
                vec![]
            }
            "cancelToast" => {
                let package = str_arg(args, 0);
                self.state.lock().unwrap().cancelled_toasts.push(package);
                vec![]
            }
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
            "setInterruptionFilter"
            | "setToastRateLimitingEnabled"
            | "setPrivateNotificationsAllowed"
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
// IStatusBarService (minimal)
// ---------------------------------------------------------------------------

/// `IStatusBarService` state: panels/IME/icon transactions are recorded no-ops.
pub struct StatusBarState {
    /// Method names of the recorded calls, in order.
    pub calls: Vec<String>,
    /// `setImeWindowStatus` visibility values.
    pub ime_status: Vec<(BinderId, i32)>,
    /// SYSUI2: the system-UI action behind `expandNotificationsPanel`.
    expand_hook: Option<Arc<dyn Fn() -> Result<()> + Send + Sync>>,
}

impl std::fmt::Debug for StatusBarState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StatusBarState")
            .field("calls", &self.calls)
            .field("ime_status", &self.ime_status)
            .field("has_expand_hook", &self.expand_hook.is_some())
            .finish()
    }
}

impl Default for StatusBarState {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            ime_status: Vec::new(),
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
}

impl StatusBarService {
    /// Wrap shared state.
    #[must_use]
    pub fn new(state: Arc<Mutex<StatusBarState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for StatusBarService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "com.android.internal.statusbar.IStatusBarService" {
            return Err(unsupported(interface, method));
        }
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
            "collapsePanels"
            | "togglePanel"
            | "expandSettingsPanel"
            | "setIcon"
            | "setIconVisibility"
            | "removeIcon"
            | "onPanelRevealed"
            | "onPanelHidden"
            | "clearNotificationEffects"
            | "disable"
            | "disableForUser"
            | "disable2"
            | "disable2ForUser"
            | "showInattentiveSleepWarning"
            | "dismissInattentiveSleepWarning"
            | "startTracing"
            | "stopTracing"
            | "suppressAmbientDisplay"
            | "requestTileServiceListeningState"
            | "cancelRequestAddTile"
            | "setNavBarMode" => {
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
            "getDisableFlags" => vec![Value::IntArray(Some(vec![0, 0]))],
            "isTracing" => vec![Value::Bool(false)],
            "getLastSystemKey" => vec![Value::Int(0)],
            "getNavBarMode" => vec![Value::Int(0)],
            // System-level effects (shutdown, reboot, biometric dialogs, tiles):
            // ACOS cannot perform them; report unsupported rather than success.
            _ => return Err(unsupported(interface, method)),
        };
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }
}
