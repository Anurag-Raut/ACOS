//! MG2: `IAppOpsService` checks use the live permission table and API-34 op
//! metadata.
//!
//! These are full AIDL round trips through [`ServiceHost`] and the standard
//! registry, so they exercise the same live `PermissionStore` wiring a Session
//! uses. `shouldCollectNotes` follows Android 14 r75 `AppOpsService` policy; it
//! is metadata policy and is distinct from grants and callback delivery.

use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::Parcel;
use raydo_services::declared::{
    should_collect_notes_with, AppOpsService, AppOpsState, MODE_ALLOWED, MODE_DEFAULT,
    MODE_ERRORED, MODE_IGNORED,
};
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, EX_SECURITY};
use raydo_services::host::{ServiceHost, ServiceObject, GUEST_BINDER_TAG};
use raydo_services::permissions::PermissionStore;
use raydo_services::value::Value;
use raydo_services::ServiceError;

const IFACE: &str = "com.android.internal.app.IAppOpsService";
const APP_UID: i32 = 10_192;
const PKG: &str = "dev.acos.fixtures.helloviews";

const COARSE: &str = "android.permission.ACCESS_COARSE_LOCATION";
const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
const BODY_SENSORS: &str = "android.permission.BODY_SENSORS";
const CAMERA: &str = "android.permission.CAMERA";
const READ_PHONE_STATE: &str = "android.permission.READ_PHONE_STATE";
const GET_ACCOUNTS: &str = "android.permission.GET_ACCOUNTS";
const READ_MEDIA_IMAGES: &str = "android.permission.READ_MEDIA_IMAGES";
const LOCATION_BYPASS: &str = "android.permission.LOCATION_BYPASS";

struct IdentityGuard;

impl IdentityGuard {
    fn app() -> Self {
        raydo_parcel::push_calling_identity(APP_UID as u32, 2000);
        Self
    }

    fn system() -> Self {
        raydo_parcel::push_calling_identity(1000, 1000);
        Self
    }
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        raydo_parcel::registry::pop_calling_identity();
    }
}

fn method(name: &str) -> &'static MethodInfo {
    raydo_aidl::lookup_by_name(IFACE, name)
        .unwrap_or_else(|| panic!("{IFACE}::{name} is in the image table"))
}

fn store_of(host: &ServiceHost) -> Arc<Mutex<PermissionStore>> {
    host.permission_store()
        .expect("registry publishes the session permission table")
}

fn session() -> ServiceHost {
    let mut host = ServiceHost::new();
    raydo_services::registry::install(&mut host);
    {
        let store = store_of(&host);
        let mut store = store.lock().unwrap();
        store.set_install_time(PKG, &[]);
        store.set_uid_grants(vec![(APP_UID, PKG.to_string(), Vec::new())]);
    }
    host
}

fn call(
    host: &mut ServiceHost,
    method_name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = host
        .check_service("appops")
        .expect("service lookup")
        .expect("appops is registered by the core registry");
    let m = method(method_name);
    let mut data =
        raydo_services::codec::build_request(IFACE, m, args).expect("request encodes");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, m.code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    let exception = reply.read_int32().unwrap_or(0);
    assert_eq!(exception, 0, "{IFACE}::{method_name} returned ok");
    let mut values = Vec::new();
    for op in &m.reply {
        values.push(raydo_services::codec::read_op(&mut reply, op).expect("reply decodes"));
    }
    Ok(values)
}

fn check_mode(host: &mut ServiceHost, code: i32, uid: i32, package: &str) -> i32 {
    let reply = call(
        host,
        "checkOperation",
        &[
            Value::Int(code),
            Value::Int(uid),
            Value::Str(Some(package.to_string())),
        ],
    )
    .expect("checkOperation replies");
    match reply.first() {
        Some(Value::Int(mode)) => *mode,
        other => panic!("checkOperation reply was {other:?}"),
    }
}

fn collect_notes(host: &mut ServiceHost, code: i32) -> bool {
    let reply = call(host, "shouldCollectNotes", &[Value::Int(code)])
        .expect("shouldCollectNotes replies");
    match reply.first() {
        Some(Value::Bool(value)) => *value,
        other => panic!("shouldCollectNotes reply was {other:?}"),
    }
}

fn set_grant(host: &ServiceHost, permission: &str, granted: bool) {
    let store = store_of(host);
    let mut store = store.lock().unwrap();
    if granted {
        store.grant(permission);
    } else {
        store.revoke(permission);
    }
}

#[test]
fn grants_and_revocation_use_the_live_permission_store() {
    let mut host = session();
    let _caller = IdentityGuard::app();

    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ERRORED);
    set_grant(&host, CAMERA, true);
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ALLOWED);
    set_grant(&host, CAMERA, false);
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ERRORED);
    set_grant(&host, CAMERA, true);
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ALLOWED);
}

#[test]
fn coarse_fine_sensors_and_location_switches_use_real_grants() {
    let mut host = session();
    let _caller = IdentityGuard::app();

    // No grants: nothing location- or sensor-gated is allowed.
    for code in [0, 1, 41, 42, 56] {
        assert_eq!(
            check_mode(&mut host, code, APP_UID, PKG),
            MODE_ERRORED,
            "op {code} without grants"
        );
    }

    // Coarse grant allows OP_COARSE_LOCATION and the two location monitor
    // switches (41, 42), but not fine location or body sensors.
    set_grant(&host, COARSE, true);
    assert_eq!(check_mode(&mut host, 0, APP_UID, PKG), MODE_ALLOWED);
    assert_eq!(check_mode(&mut host, 41, APP_UID, PKG), MODE_ALLOWED);
    assert_eq!(check_mode(&mut host, 42, APP_UID, PKG), MODE_ALLOWED);
    assert_eq!(check_mode(&mut host, 1, APP_UID, PKG), MODE_ERRORED);
    assert_eq!(check_mode(&mut host, 56, APP_UID, PKG), MODE_ERRORED);

    // Body sensors is its own grant and has no relation to location ops.
    set_grant(&host, BODY_SENSORS, true);
    assert_eq!(check_mode(&mut host, 56, APP_UID, PKG), MODE_ALLOWED);
    assert_eq!(check_mode(&mut host, 41, APP_UID, PKG), MODE_ALLOWED);

    // Fine location does not substitute for coarse location, and revoking
    // coarse withdraws the switched ops.
    set_grant(&host, FINE, true);
    assert_eq!(check_mode(&mut host, 1, APP_UID, PKG), MODE_ALLOWED);
    set_grant(&host, COARSE, false);
    assert_eq!(check_mode(&mut host, 0, APP_UID, PKG), MODE_ERRORED);
    assert_eq!(check_mode(&mut host, 41, APP_UID, PKG), MODE_ERRORED);
    assert_eq!(check_mode(&mut host, 42, APP_UID, PKG), MODE_ERRORED);
    assert_eq!(check_mode(&mut host, 1, APP_UID, PKG), MODE_ALLOWED);

    // Revocation of body sensors is visible immediately.
    set_grant(&host, BODY_SENSORS, false);
    assert_eq!(check_mode(&mut host, 56, APP_UID, PKG), MODE_ERRORED);
}

#[test]
fn forged_package_and_uid_are_rejected_for_checks_and_check_package() {
    let mut host = session();
    set_grant(&host, CAMERA, true);
    let _caller = IdentityGuard::app();

    // The live caller may check its own package.
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ALLOWED);
    let valid = call(
        &mut host,
        "checkPackage",
        &[Value::Int(APP_UID), Value::Str(Some(PKG.to_string()))],
    )
    .expect("checkPackage replies");
    assert_eq!(valid, vec![Value::Int(MODE_ALLOWED)]);

    // A forged package name for the same uid is not allowed, even when the
    // permission grant is present.
    assert_eq!(
        check_mode(&mut host, 26, APP_UID, "com.example.forged"),
        MODE_ERRORED
    );
    let forged_package = call(
        &mut host,
        "checkPackage",
        &[
            Value::Int(APP_UID),
            Value::Str(Some("com.example.forged".to_string())),
        ],
    )
    .expect("checkPackage replies");
    assert_eq!(forged_package, vec![Value::Int(MODE_ERRORED)]);

    // An authenticated app caller cannot ask for another uid.
    assert_eq!(
        check_mode(&mut host, 26, APP_UID + 1, PKG),
        MODE_ERRORED
    );
    let forged_uid = call(
        &mut host,
        "checkPackage",
        &[Value::Int(APP_UID + 1), Value::Str(Some(PKG.to_string()))],
    )
    .expect("checkPackage replies");
    assert_eq!(forged_uid, vec![Value::Int(MODE_ERRORED)]);

    // Missing package names fail closed for checkPackage and checks.
    let missing_package = call(
        &mut host,
        "checkPackage",
        &[Value::Int(APP_UID), Value::Str(None)],
    )
    .expect("checkPackage replies");
    assert_eq!(missing_package, vec![Value::Int(MODE_ERRORED)]);
    assert_eq!(check_mode(&mut host, 26, APP_UID, ""), MODE_ERRORED);
}

#[test]
fn unmodelled_sensitive_operations_do_not_fall_back_to_allowed() {
    let mut host = session();
    let _caller = IdentityGuard::app();

    // These ops were absent or mis-mapped by the old hand-written table. Each
    // must use its real API-34 permission.
    for code in [51, 62, 85, 147] {
        assert_eq!(
            check_mode(&mut host, code, APP_UID, PKG),
            MODE_ERRORED,
            "sensitive op {code} must not be allowed without its grant"
        );
    }

    // Granting READ_PHONE_STATE must not allow GET_ACCOUNTS (op 62), which is a
    // different permission in API 34.
    set_grant(&host, READ_PHONE_STATE, true);
    assert_eq!(check_mode(&mut host, 51, APP_UID, PKG), MODE_ALLOWED);
    assert_eq!(check_mode(&mut host, 62, APP_UID, PKG), MODE_ERRORED);

    set_grant(&host, GET_ACCOUNTS, true);
    assert_eq!(check_mode(&mut host, 62, APP_UID, PKG), MODE_ALLOWED);

    set_grant(&host, READ_MEDIA_IMAGES, true);
    assert_eq!(check_mode(&mut host, 85, APP_UID, PKG), MODE_ALLOWED);

    set_grant(&host, LOCATION_BYPASS, true);
    assert_eq!(check_mode(&mut host, 147, APP_UID, PKG), MODE_ALLOWED);

    // OP_NONE (the reserved slot at index 96) is ignored, not allowed.
    assert_eq!(check_mode(&mut host, 96, APP_UID, PKG), MODE_IGNORED);
}

#[test]
fn all_files_access_is_controlled_by_op_92() {
    const ALL_FILES: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";
    let mut host = session();
    let _caller = IdentityGuard::app();

    assert_eq!(check_mode(&mut host, 92, APP_UID, PKG), MODE_ERRORED);
    let allow = [
        Value::Int(92),
        Value::Int(APP_UID),
        Value::Str(Some(PKG.to_string())),
        Value::Int(MODE_ALLOWED),
    ];
    call(&mut host, "setMode", &allow).expect_err("an app cannot grant itself op 92");
    assert_eq!(check_mode(&mut host, 92, APP_UID, PKG), MODE_ERRORED);
    {
        let _system = IdentityGuard::system();
        call(&mut host, "setMode", &allow).expect("setMode op 92 replies");
    }
    assert_eq!(check_mode(&mut host, 92, APP_UID, PKG), MODE_ALLOWED);
    {
        let store = store_of(&host);
        let store = store.lock().unwrap();
        assert!(store.entry(ALL_FILES).is_some_and(|entry| entry.granted));
        assert!(
            store.pending_kills().is_empty(),
            "allowing op 92 must not request a process kill"
        );
    }

    {
        let _system = IdentityGuard::system();
        call(
            &mut host,
            "setUidMode",
            &[Value::Int(92), Value::Int(APP_UID), Value::Int(MODE_IGNORED)],
        )
        .expect("setUidMode op 92 replies");
    }
    assert_eq!(check_mode(&mut host, 92, APP_UID, PKG), MODE_ERRORED);
    {
        let store = store_of(&host);
        let mut store = store.lock().unwrap();
        assert!(!store.entry(ALL_FILES).is_some_and(|entry| entry.granted));
        let kills = store.take_pending_kills();
        assert_eq!(kills.len(), 1, "revoking op 92 requests one process kill");
        assert_eq!(kills[0].package, PKG);
        assert_eq!(
            kills[0].reason,
            raydo_services::permissions::KILL_REASON_MANAGE_EXTERNAL_STORAGE
        );
    }

    let mut legacy = AppOpsService::new(Arc::new(Mutex::new(AppOpsState::new())));
    let denied = legacy
        .call(
            IFACE,
            method("checkOperation"),
            &[
                Value::Int(92),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
            ],
        )
        .expect("legacy op 92 replies");
    assert_eq!(denied.reply, vec![Value::Int(MODE_ERRORED)]);
    legacy.grant_permission(ALL_FILES);
    let granted = legacy
        .call(
            IFACE,
            method("checkOperation"),
            &[
                Value::Int(92),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
            ],
        )
        .expect("legacy op 92 replies after grant");
    assert_eq!(granted.reply, vec![Value::Int(MODE_ALLOWED)]);
}

#[test]
fn should_collect_notes_follows_android_14_r75_policy() {
    let mut host = session();
    let _caller = IdentityGuard::app();

    // Force-collect op 120 is true even with no permission mapping or grant.
    assert!(collect_notes(&mut host, 120));

    // Dangerous protection: CAMERA is dangerous even while its runtime grant is
    // denied. Collection policy is distinct from grants.
    set_grant(&host, CAMERA, false);
    assert!(collect_notes(&mut host, 26));
    set_grant(&host, CAMERA, true);
    assert!(collect_notes(&mut host, 26));
    set_grant(&host, CAMERA, false);

    // PROTECTION_FLAG_APPOP: ACCESS_NOTIFICATIONS has protection level 0x52
    // (signature|privileged|appop), so it is collected without a grant.
    assert!(collect_notes(&mut host, 25));

    // Absent permission mapping (OP_PLAY_AUDIO = 28, no permission) is false.
    assert!(!collect_notes(&mut host, 28));

    // Normal/signature metadata without dangerous or appop flags is false.
    assert!(!collect_notes(&mut host, 40));
    assert!(!collect_notes(&mut host, 91));

    // The forced and switched location checks are separate from collection.
    assert!(!collect_notes(&mut host, 41));
    assert!(!collect_notes(&mut host, 42));
}

#[test]
fn malformed_operation_codes_raise_illegal_argument() {
    let mut host = session();
    let _caller = IdentityGuard::app();

    for bad in [-1, 148, i32::MAX] {
        let result = call(
            &mut host,
            "checkOperation",
            &[
                Value::Int(bad),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
            ],
        );
        match result {
            Err(ServiceError::Android { code, .. }) => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("checkOperation({bad}) was {other:?}"),
        }

        let raw = call(
            &mut host,
            "checkOperationRaw",
            &[
                Value::Int(bad),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
                Value::Str(None),
            ],
        );
        match raw {
            Err(ServiceError::Android { code, .. }) => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("checkOperationRaw({bad}) was {other:?}"),
        }

        let audio = call(
            &mut host,
            "checkAudioOperation",
            &[
                Value::Int(bad),
                Value::Int(0),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
            ],
        );
        match audio {
            Err(ServiceError::Android { code, .. }) => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("checkAudioOperation({bad}) was {other:?}"),
        }

        let notes = call(&mut host, "shouldCollectNotes", &[Value::Int(bad)]);
        match notes {
            Err(ServiceError::Android { code, .. }) => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("shouldCollectNotes({bad}) was {other:?}"),
        }
    }
}

#[test]
fn unsupported_operations_are_rejected_explicitly() {
    let mut svc = AppOpsService::new(Arc::new(Mutex::new(AppOpsState::new())));
    for name in [
        "startWatchingNoted",
        "startWatchingAsyncNoted",
        "getHistoricalOps",
        "collectRuntimeAppOpAccessMessage",
    ] {
        let err = svc
            .call(IFACE, method(name), &[])
            .err()
            .unwrap_or_else(|| panic!("{name} must be rejected"));
        match err {
            ServiceError::UnsupportedAndroidApi {
                interface, method: ref rejected, ..
            } => {
                assert_eq!(interface, IFACE);
                assert_eq!(rejected, name);
            }
            other => panic!("{name} returned {other:?}"),
        }
    }

    // The implemented queries are not rejected.
    let reply = svc
        .call(IFACE, method("shouldCollectNotes"), &[Value::Int(26)])
        .expect("shouldCollectNotes is implemented");
    assert_eq!(reply.reply, vec![Value::Bool(true)]);
}

#[test]
fn watching_mode_retains_callback_and_reports_set_mode() {
    let state = Arc::new(Mutex::new(AppOpsState::new()));
    let mut svc = AppOpsService::new(Arc::clone(&state));
    let callback = raydo_parcel::BinderId(GUEST_BINDER_TAG | 0x77);
    let start = svc
        .call(
            IFACE,
            method("startWatchingModeWithFlags"),
            &[
                Value::Int(66),
                Value::Str(Some(PKG.to_string())),
                Value::Int(2),
                Value::Binder(Some(callback)),
            ],
        )
        .expect("startWatchingModeWithFlags answers");
    assert!(start.reply.is_empty());
    assert_eq!(svc.drain_retained(), vec![callback]);
    assert!(svc.drain_retained().is_empty());

    let set = svc
        .call(
            IFACE,
            method("setMode"),
            &[
                Value::Int(66),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
                Value::Int(0),
            ],
        )
        .expect("setMode answers");
    assert_eq!(set.deliveries.len(), 1);
    let delivery = &set.deliveries[0];
    assert_eq!(delivery.target, callback);
    assert_eq!(delivery.interface, "com.android.internal.app.IAppOpsCallback");
    assert_eq!(delivery.code, 1);
    assert_eq!(delivery.method, "opChanged");
    let mut data = delivery.data.clone();
    data.set_data_position(0);
    data.enforce_interface("com.android.internal.app.IAppOpsCallback")
        .expect("callback interface token");
    assert_eq!(data.read_int32().unwrap(), 66);
    assert_eq!(data.read_int32().unwrap(), APP_UID);
    assert_eq!(data.read_string16().unwrap().as_deref(), Some(PKG));

    let other_package = svc
        .call(
            IFACE,
            method("setMode"),
            &[
                Value::Int(66),
                Value::Int(APP_UID),
                Value::Str(Some("other.package".to_string())),
                Value::Int(0),
            ],
        )
        .expect("setMode other package answers");
    assert!(other_package.deliveries.is_empty());

    let stop = svc
        .call(
            IFACE,
            method("stopWatchingMode"),
            &[Value::Binder(Some(callback))],
        )
        .expect("stopWatchingMode answers");
    assert!(stop.reply.is_empty());
    assert_eq!(svc.drain_released(), vec![callback]);
}

#[test]
fn permission_metadata_lookup_reports_platform_and_catalog_levels() {
    let host = session();
    let store = store_of(&host);
    let store = store.lock().unwrap();

    // Dangerous catalog entry (CAMERA = 0x1001: dangerous flag bit 1 plus a
    // non-dangerous flag bit 12).
    assert_eq!(store.permission_protection_level(CAMERA), Some(0x1001));
    // PROTECTION_FLAG_APPOP platform entry (0x52).
    assert_eq!(
        store.permission_protection_level("android.permission.ACCESS_NOTIFICATIONS"),
        Some(0x52)
    );
    // Normal/signature platform entry without dangerous or appop flags.
    assert_eq!(
        store.permission_protection_level("android.permission.WAKE_LOCK"),
        Some(0x1000)
    );
    // Unknown permission has no metadata.
    assert_eq!(
        store.permission_protection_level("com.example.NOT_DECLARED"),
        None
    );
}

#[test]
fn missing_permission_metadata_collects_no_notes_and_invalid_codes_fail() {
    // Op 26 has a permission mapping, but a missing metadata lookup must
    // return false just like Android's NameNotFoundException path.
    assert_eq!(should_collect_notes_with(26, |_| None), Ok(false));

    for bad in [-1, 148] {
        match should_collect_notes_with(bad, |_| Some(0x1)) {
            Err(ServiceError::Android { code, .. }) => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("shouldCollectNotes({bad}) was {other:?}"),
        }
    }
}

#[test]
fn explicit_modes_override_permission_checks_and_queries() {
    let mut host = session();
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ERRORED);
    {
        let _system = IdentityGuard::system();
        call(
            &mut host,
            "setMode",
            &[
                Value::Int(26),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
                Value::Int(MODE_IGNORED),
            ],
        )
        .expect("setMode replies");
    }
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_IGNORED);
    {
        let _system = IdentityGuard::system();
        call(
            &mut host,
            "setUidMode",
            &[Value::Int(26), Value::Int(APP_UID), Value::Int(MODE_ALLOWED)],
        )
        .expect("setUidMode replies");
    }
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ALLOWED);

    let package_ops = call(
        &mut host,
        "getOpsForPackage",
        &[
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
            Value::IntArray(Some(vec![26])),
        ],
    )
    .expect("getOpsForPackage replies");
    let Some(Value::List(Some(items))) = package_ops.first() else {
        panic!("getOpsForPackage must return a list: {package_ops:?}");
    };
    assert_eq!(items.len(), 1);
    let Some(raydo_services::value::Parcelable::Ordered { values, .. }) = items[0].as_parcelable()
    else {
        panic!("expected PackageOps parcelable");
    };
    assert_eq!(values[0], Value::Str(Some(PKG.to_string())));
    let Value::List(Some(entries)) = &values[2] else {
        panic!("expected entries");
    };
    assert_eq!(entries.len(), 1);
    let Some(raydo_services::value::Parcelable::Ordered { values, .. }) = entries[0].as_parcelable()
    else {
        panic!("expected OpEntry parcelable");
    };
    assert_eq!(values[0], Value::Int(26));
    assert_eq!(values[1], Value::Int(MODE_IGNORED));

    let uid_ops = call(
        &mut host,
        "getUidOps",
        &[Value::Int(APP_UID), Value::IntArray(Some(vec![26]))],
    )
    .expect("getUidOps replies");
    let Some(Value::List(Some(items))) = uid_ops.first() else {
        panic!("getUidOps must return a list: {uid_ops:?}");
    };
    let Some(raydo_services::value::Parcelable::Ordered { values, .. }) = items[0].as_parcelable()
    else {
        panic!("expected uid PackageOps");
    };
    assert_eq!(values[0], Value::Str(None));

    let packages = call(
        &mut host,
        "getPackagesForOps",
        &[Value::IntArray(Some(vec![26]))],
    )
    .expect("getPackagesForOps replies");
    let Some(Value::List(Some(items))) = packages.first() else {
        panic!("getPackagesForOps must return a list: {packages:?}");
    };
    assert_eq!(items.len(), 1);

    {
        let _system = IdentityGuard::system();
        call(
            &mut host,
            "resetAllModes",
            &[Value::Int(0), Value::Str(Some(PKG.to_string()))],
        )
        .expect("resetAllModes replies");
    }
    assert_eq!(check_mode(&mut host, 26, APP_UID, PKG), MODE_ERRORED);
    let cleared = call(
        &mut host,
        "getOpsForPackage",
        &[
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
            Value::IntArray(None),
        ],
    )
    .expect("getOpsForPackage after reset");
    assert_eq!(cleared, vec![Value::List(None)]);
}

#[test]
fn explicit_modes_reject_unprivileged_callers_and_bad_arguments() {
    let mut host = session();
    let _app = IdentityGuard::app();
    let denied = call(
        &mut host,
        "setMode",
        &[
            Value::Int(26),
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
            Value::Int(MODE_IGNORED),
        ],
    )
    .expect_err("an app cannot set an app-op mode");
    match denied {
        ServiceError::Android { code, .. } => assert_eq!(code, EX_SECURITY),
        other => panic!("unexpected error {other:?}"),
    }
    {
        let _system = IdentityGuard::system();
        let bad_mode = call(
            &mut host,
            "setUidMode",
            &[Value::Int(26), Value::Int(APP_UID), Value::Int(9)],
        )
        .expect_err("bad mode is rejected");
        match bad_mode {
            ServiceError::Android { code, .. } => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("unexpected error {other:?}"),
        }
        let bad_op = call(
            &mut host,
            "setMode",
            &[
                Value::Int(200),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
                Value::Int(MODE_DEFAULT),
            ],
        )
        .expect_err("bad op is rejected");
        match bad_op {
            ServiceError::Android { code, .. } => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("unexpected error {other:?}"),
        }
    }
}

#[test]
fn shell_appops_drives_set_get_query_and_reset() {
    let mut host = session();
    let set = host
        .shell_appops(&serde_json::json!({
            "action": "set", "target": PKG, "uid_mode": false, "code": 26, "mode": MODE_IGNORED,
        }))
        .expect("shell appops set");
    assert_eq!(set["ok"], true);
    host.shell_appops(&serde_json::json!({
        "action": "set", "target": PKG, "uid_mode": true, "code": 26, "mode": MODE_ALLOWED,
    }))
    .expect("shell appops set uid");
    let get = host
        .shell_appops(&serde_json::json!({
            "action": "get", "target": PKG, "code": 26,
        }))
        .expect("shell appops get");
    let ops = get["ops"].as_array().expect("ops array");
    assert!(ops.iter().any(|entry| entry["package"] == PKG));
    assert!(ops.iter().any(|entry| entry["package"].is_null()));
    let query = host
        .shell_appops(&serde_json::json!({
            "action": "query-op", "code": 26, "mode": MODE_IGNORED,
        }))
        .expect("shell appops query-op");
    assert_eq!(query["ops"][0]["package"], PKG);
    host.shell_appops(&serde_json::json!({
        "action": "reset", "user": 0, "package": PKG,
    }))
    .expect("shell appops reset");
    let get = host
        .shell_appops(&serde_json::json!({
            "action": "get", "target": PKG, "code": 26,
        }))
        .expect("shell appops get after reset");
    assert!(get["ops"].as_array().is_some_and(|ops| ops.is_empty()));
}

#[test]
fn reset_all_modes_revokes_all_files_access_with_one_kill() {
    let mut host = session();
    const ALL_FILES: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";
    {
        let _system = IdentityGuard::system();
        call(
            &mut host,
            "setMode",
            &[
                Value::Int(92),
                Value::Int(APP_UID),
                Value::Str(Some(PKG.to_string())),
                Value::Int(MODE_ALLOWED),
            ],
        )
        .expect("grant all files");
        call(
            &mut host,
            "resetAllModes",
            &[Value::Int(0), Value::Str(None)],
        )
        .expect("reset all modes");
    }
    assert_eq!(check_mode(&mut host, 92, APP_UID, PKG), MODE_ERRORED);
    let store = store_of(&host);
    let mut store = store.lock().unwrap();
    assert!(!store.entry(ALL_FILES).is_some_and(|entry| entry.granted));
    let kills = store.take_pending_kills();
    assert_eq!(kills.len(), 1);
    assert_eq!(kills[0].package, PKG);
}
