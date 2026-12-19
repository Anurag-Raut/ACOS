//! v0.10.0 G1: the optional synthetic `com.google.android.gms` package lifecycle.

use std::path::PathBuf;

use acos_parcel::{BinderId, BinderKind};
use acos_services::ams::{IntentFacts, PackageRecord};
use acos_services::module::{Module, ModuleConfig, Profile, SessionModules};
use acos_services::modules::gms::{
    synthetic_manifest, GmsModule, ACTION_C2DM_RECEIVE, ACTION_C2DM_REGISTER, FCM_SERVICE,
    GMS_VERSION_CODE, GMS_VERSION_NAME, MAX_TOKEN_BYTES, MODULE_ID, SEND_PERMISSION,
    SYNTHETIC_PACKAGE,
};
use acos_services::parcelable;
use acos_services::permissions::{
    PermissionStore, PERMISSION_DENIED, PERMISSION_GRANTED,
};
use acos_services::pms::{
    AppInfo, InstalledPackage, PmsState, ServiceInfo, FIXTURE_UID, GET_SIGNING_CERTIFICATES,
    LAST_APPLICATION_UID, SIGNATURE_FIRST_NOT_SIGNED, SIGNATURE_NEITHER_SIGNED,
    SIGNATURE_SECOND_NOT_SIGNED, SIGNATURE_UNKNOWN_PACKAGE,
};
use acos_services::value::{Parcelable, Value as WireValue};
use acos_services::{ServiceError, ServiceHost};
use serde_json::{json, Value as JsonValue};

const COUNTER: &str = "fixtures/build/apps/counter.apk";
const PRIMARY_PACKAGE: &str = "dev.acos.fixtures.helloviews";
const COUNTER_PACKAGE: &str = "dev.acos.fixtures.counter";
const UNRELATED_AUX: &str = "test.gms_module.unrelated";
const CAMERA: &str = "android.permission.CAMERA";

fn fixture(rel: &str) -> PathBuf {
    let path = acos_services::workspace_path(rel).unwrap_or_else(|| PathBuf::from(rel));
    assert!(
        path.is_file(),
        "{rel} is not built; run tools/build/build-apps.sh (fixtures/build is gitignored)"
    );
    path
}

fn counter_manifest() -> acos_apk::manifest::Manifest {
    let path = fixture(COUNTER);
    acos_apk::Apk::open(&path)
        .expect("open counter.apk")
        .manifest()
        .expect("parse counter manifest")
}

fn core_session() -> SessionModules {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("core attaches");
    let _ = session.host_mut().pms_state().expect("package service");
    session
}

fn attach_gms(
    session: &mut SessionModules,
    profile: Profile,
    config: &ModuleConfig,
) -> Result<(), ServiceError> {
    session.attach_live(MODULE_ID, profile, config)
}

fn attach_gms_json(
    session: &mut SessionModules,
    profile: Profile,
    config: &JsonValue,
) -> Result<(), ServiceError> {
    let config = ModuleConfig::from_json(MODULE_ID, config)?;
    attach_gms(session, profile, &config)
}

fn module_config(value: &JsonValue) -> ModuleConfig {
    ModuleConfig::from_json(MODULE_ID, value).expect("config object or null")
}

fn expected_status(profile: Profile, token_set: bool) -> JsonValue {
    json!({
        "module": MODULE_ID,
        "profile": profile.as_str(),
        "label": format!("gms:{}(fcm)", profile.as_str()),
        "synthetic_package": SYNTHETIC_PACKAGE,
        "version_code": GMS_VERSION_CODE,
        "version_name": GMS_VERSION_NAME,
        "service": FCM_SERVICE,
        "fcm": {
            "token_set": token_set,
        },
        "pushes": 0,
        "pending_acks": 0,
        "rejected_acks": 0,
        "spoofed_signature": false,
    })
}

fn gms_report(session: &SessionModules) -> acos_services::module::ModuleReport {
    session
        .registry()
        .reports()
        .into_iter()
        .find(|report| report.id == MODULE_ID)
        .expect("gms is in the standard registry")
}

fn expect_module_rejected(result: Result<impl std::fmt::Debug, ServiceError>, context: &str) -> String {
    let error = result.expect_err(context);
    match &error {
        ServiceError::ModuleRejected { module, .. } => {
            assert_eq!(*module, MODULE_ID, "{context}: {error}");
        }
        other => panic!("{context}: expected ModuleRejected, got {other:?}"),
    }
    error.to_string()
}

fn intent_parcelable(action: &str, package: Option<&str>) -> Parcelable {
    let mut intent = IntentFacts::action(action);
    intent.package = package.map(str::to_string);
    intent.to_parcelable()
}

fn query_args(action: &str, package: Option<&str>) -> Vec<WireValue> {
    vec![
        WireValue::Parcelable(intent_parcelable(action, package)),
        WireValue::Str(None),
        WireValue::Long(0),
        WireValue::Int(0),
    ]
}

fn component_parcelable(package: &str, class: &str) -> Parcelable {
    Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            WireValue::Str(Some(package.to_string())),
            WireValue::Str(Some(class.to_string())),
        ],
    )
}

fn package_service(host: &mut ServiceHost) -> BinderId {
    host.check_service("package")
        .expect("package lookup")
        .expect("package service is registered")
}

fn invoke_package(host: &mut ServiceHost, method: &str, args: &[WireValue]) -> Vec<WireValue> {
    let binder = package_service(host);
    host.invoke(binder, "android.content.pm.IPackageManager", method, args)
        .expect("IPackageManager method")
}

fn slice_items(value: &WireValue) -> &[WireValue] {
    let WireValue::TypedObject(slice) = value else {
        panic!("expected a typed ParceledListSlice, got {value:?}");
    };
    parcelable::parceled_list_items(slice).expect("a ParceledListSlice")
}

fn resolve_component(value: &WireValue) -> &Parcelable {
    let resolve_info = match value {
        WireValue::Parcelable(p) | WireValue::TypedObject(p) => p,
        _ => panic!("ResolveInfo expected, got {value:?}"),
    };
    assert_eq!(resolve_info.class(), Some("android.content.pm.ResolveInfo"));
    let Some(WireValue::Cond {
        present: true,
        values,
    }) = resolve_info.field(0)
    else {
        panic!("ResolveInfo carries no component: {resolve_info:?}");
    };
    let Some(WireValue::Parcelable(component)) = values.first() else {
        panic!("component body missing: {values:?}");
    };
    component
}

fn expected_service_info() -> ServiceInfo {
    ServiceInfo {
        name: FCM_SERVICE.to_string(),
        package_name: SYNTHETIC_PACKAGE.to_string(),
        process_name: SYNTHETIC_PACKAGE.to_string(),
        permission: String::new(),
        exported: true,
        enabled: true,
        flags: 0,
        foreground_service_type: 0,
        meta_data: Vec::new(),
    }
}

fn synthetic_uid(session: &mut SessionModules) -> i32 {
    let pms = session.host_mut().pms_state().expect("package service");
    let guard = pms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard
        .lookup(Some(SYNTHETIC_PACKAGE))
        .expect("synthetic package installed")
        .app
        .uid
}

fn with_pms<R>(session: &mut SessionModules, f: impl FnOnce(&mut PmsState) -> R) -> R {
    let pms = session.host_mut().pms_state().expect("package service");
    let mut guard = pms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

fn with_store<R>(
    session: &mut SessionModules,
    f: impl FnOnce(&mut PermissionStore) -> R,
) -> R {
    let store = session
        .host_mut()
        .permission_store()
        .expect("permission store published");
    let mut guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

fn with_atms<R>(session: &mut SessionModules, f: impl FnOnce(&mut acos_services::atms::AtmsState) -> R) -> R {
    let atms = session.host_mut().atms().expect("activity task manager state");
    let mut guard = atms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut guard)
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    pms: String,
    atms: String,
    store: String,
    store_json: JsonValue,
    descriptors: Vec<&'static str>,
    service_names: Vec<&'static str>,
    declared_names: Vec<&'static str>,
    binder_layout: Vec<(u64, String, BinderKind)>,
    constructions: u64,
    dynamic_objects: usize,
    pending_notifications: usize,
    pending_guest_commands: usize,
    has_timer: bool,
    held_refs: Vec<BinderId>,
    prompt_cursor: u64,
}

fn snapshot(host: &mut ServiceHost) -> Snapshot {
    let pms = host.pms_state().expect("package service");
    let pms = format!(
        "{:?}",
        pms.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    );
    let atms = host.atms().expect("activity task manager state");
    let atms = format!(
        "{:?}",
        atms.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    );
    let store = host.permission_store().expect("permission store");
    let (store_json, store_debug) = {
        let guard = store.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.to_json(), format!("{:?}", *guard))
    };
    let prompt_cursor = {
        let prompts = host.capability_prompts().expect("prompt state");
        let guard = prompts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.cursor()
    };
    Snapshot {
        pms,
        atms,
        store: store_debug,
        store_json,
        descriptors: host.descriptors(),
        service_names: host.service_names(),
        declared_names: host.declared_names(),
        binder_layout: host.export_binder_layout(),
        constructions: host.constructions(),
        dynamic_objects: host.dynamic_objects(),
        pending_notifications: host.pending_notifications(),
        pending_guest_commands: host.pending_guest_commands().len(),
        has_timer: host.next_timed_deadline().is_some(),
        held_refs: host.held_ref_ids(),
        prompt_cursor,
    }
}

#[derive(Debug, PartialEq)]
struct ProcCounts {
    threads: usize,
    fds: usize,
}

fn proc_counts() -> ProcCounts {
    fn count(path: &str) -> usize {
        std::fs::read_dir(path)
            .map(|entries| entries.filter_map(Result::ok).count())
            .unwrap_or(0)
    }
    ProcCounts {
        threads: count("/proc/self/task"),
        fds: count("/proc/self/fd"),
    }
}

#[test]
fn off_module_adds_nothing_and_only_adds_a_catalog_row() {
    let mut session = core_session();
    let baseline = snapshot(session.host_mut());
    let manifest = session
        .registry()
        .manifest(MODULE_ID)
        .expect("gms catalog row");
    assert_eq!(manifest.id, MODULE_ID);
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.profiles, &[Profile::Stub, Profile::Scripted]);
    assert_eq!(
        manifest.broadcasts,
        &[ACTION_C2DM_RECEIVE],
        "the FCM receive broadcast is declared"
    );
    assert!(manifest.services.is_empty(), "gms owns no ServiceManager name");
    assert!(manifest.controls.iter().any(|op| op.name == "status"));
    let row = session
        .status_json()
        .get("modules")
        .and_then(JsonValue::as_array)
        .and_then(|rows| rows.iter().find(|row| row.get("id") == Some(&json!("gms"))))
        .cloned()
        .expect("gms appears in the capability catalog");
    assert_eq!(row.get("attached"), Some(&json!(false)));
    assert_eq!(row.get("profile"), Some(&json!("off")));
    assert_eq!(row.get("default_profile"), Some(&json!("scripted")));
    assert!(row.get("details").is_none());

    let report = gms_report(&session);
    assert!(!report.attached);
    assert_eq!(report.profile, None);
    assert!(report.reason.as_deref().is_some_and(|r| !r.is_empty()));
    assert!(report.details.is_none());
    assert!(report.services.is_empty());

    attach_gms(&mut session, Profile::Off, &ModuleConfig::default()).expect("off attach is a no-op");
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert_eq!(snapshot(session.host_mut()), baseline);
    let error = expect_module_rejected(
        session.control(MODULE_ID, "status", &JsonValue::Null),
        "off status refused",
    );
    assert!(error.contains("off"));

    with_pms(&mut session, |state| {
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
        assert!(!state
            .uid_packages
            .iter()
            .any(|(_, name)| name == SYNTHETIC_PACKAGE));
    });
    with_atms(&mut session, |state| {
        assert!(state.ams.manifests.package(SYNTHETIC_PACKAGE).is_none());
        assert!(!state
            .ams
            .manifests
            .synthetic_packages
            .contains(SYNTHETIC_PACKAGE));
    });
    with_store(&mut session, |store| {
        assert!(store.entry(SEND_PERMISSION).is_none());
        assert!(!store
            .uid_grants
            .iter()
            .any(|(_, package, grants)| package == SYNTHETIC_PACKAGE
                || grants.iter().any(|grant| grant == SEND_PERMISSION)));
    });
}

#[test]
fn both_profiles_install_the_synthetic_package_and_report_exact_status() {
    for (profile, config) in [
        (Profile::Stub, module_config(&JsonValue::Null)),
        (Profile::Scripted, module_config(&json!({}))),
    ] {
        let mut session = core_session();
        attach_gms(&mut session, profile, &config).expect("gms attaches");
        assert_eq!(session.registry().profile(MODULE_ID), Some(profile));

        let status = session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .expect("status answers");
        assert_eq!(status, expected_status(profile, false));
        assert_eq!(
            session
                .control(MODULE_ID, "status", &json!({}))
                .expect("empty object args accepted"),
            status
        );

        let report = gms_report(&session);
        assert!(report.attached);
        assert_eq!(report.profile, Some(profile));
        assert!(report.reason.as_deref().is_some_and(|r| !r.is_empty()));
        assert_eq!(report.details, Some(status.clone()));
        assert!(report.services.is_empty());
        assert_eq!(report.controls, vec!["status"]);
        assert_eq!(report.budget.ram_mib, 1);
        assert_eq!(report.budget.startup_ms, 5);

        let verdict_row = session
            .registry()
            .verdict_modules()
            .into_iter()
            .find(|row| row.get("id") == Some(&json!("gms")))
            .expect("gms verdict row");
        assert_eq!(verdict_row.get("state"), Some(&json!("attached")));
        assert_eq!(verdict_row.get("profile"), Some(&json!(profile.as_str())));
        assert_eq!(verdict_row.get("details"), Some(&status));

        let uid = synthetic_uid(&mut session);
        assert_ne!(uid, FIXTURE_UID);
        assert!(uid > FIXTURE_UID && uid <= LAST_APPLICATION_UID as i32);

        let manifest = synthetic_manifest();
        let expected_record = PackageRecord::from_manifest(&manifest, uid);
        with_atms(&mut session, |state| {
            assert!(state
                .ams
                .manifests
                .synthetic_packages
                .contains(SYNTHETIC_PACKAGE));
            let record = state
                .ams
                .manifests
                .package(SYNTHETIC_PACKAGE)
                .expect("synthetic ATMS manifest");
            assert_eq!(record, &expected_record);
            assert_eq!(record.uid, uid);
            assert_eq!(record.target_sdk, Some(34));
            assert!(record.activities.is_empty());
            assert!(record.receivers.is_empty());
            assert!(record.providers.is_empty());
            assert_eq!(record.services.len(), 1);
            let service = &record.services[0];
            assert_eq!(service.package, SYNTHETIC_PACKAGE);
            assert_eq!(service.class, FCM_SERVICE);
            assert!(service.exported);
            assert_eq!(service.permission, None);
            assert_eq!(service.launch_mode, 0);
            assert_eq!(service.filters.len(), 1);
            assert_eq!(
                service.filters[0].actions,
                vec![ACTION_C2DM_REGISTER.to_string()]
            );
            assert!(service.filters[0].categories.is_empty());
            assert!(service.filters[0].schemes.is_empty());
            assert!(service.filters[0].mime_types.is_empty());
        });

        with_pms(&mut session, |state| {
            let record = state
                .lookup(Some(SYNTHETIC_PACKAGE))
                .expect("synthetic PMS record");
            assert_eq!(record.app.package_name, SYNTHETIC_PACKAGE);
            assert_eq!(record.app.uid, uid);
            assert_eq!(record.app.target_sdk, 34);
            assert!(record.app.source_dir.is_empty());
            assert!(record.app.public_source_dir.is_empty());
            assert!(record.package.package_name == SYNTHETIC_PACKAGE);
            assert_eq!(record.package.version_code, GMS_VERSION_CODE);
            assert_eq!(record.package.version_name, GMS_VERSION_NAME);
            assert!(record.package.signatures.is_empty());
            assert_eq!(record.package.signature_scheme, 0);
            assert!(record.package.activities.is_empty());
            assert!(record.apk_path.as_os_str().is_empty());
            assert_eq!(
                record.package.requested_permissions,
                vec![SEND_PERMISSION.to_string()]
            );
            assert_eq!(
                record.granted_permissions,
                vec![SEND_PERMISSION.to_string()]
            );
            assert_eq!(record.declared_permissions.len(), 1);
            assert_eq!(record.declared_permissions[0].name, SEND_PERMISSION);
            assert_eq!(
                record.declared_permissions[0].protection_level.as_deref(),
                Some("normal")
            );
            assert_eq!(record.services, vec![expected_service_info()]);
            assert!(record.providers.is_empty());
            assert_eq!(record.manifest, expected_record);
            assert_eq!(
                state.uid_packages.iter().filter(|(_, name)| name == SYNTHETIC_PACKAGE).count(),
                1
            );
            assert_eq!(
                state
                    .uid_packages
                    .iter()
                    .find(|(_, name)| name == SYNTHETIC_PACKAGE)
                    .map(|(entry_uid, _)| *entry_uid),
                Some(uid)
            );
        });

        with_store(&mut session, |store| {
            assert!(store
                .uid_grants
                .iter()
                .any(|(entry_uid, package, grants)| *entry_uid == uid
                    && package == SYNTHETIC_PACKAGE
                    && grants.iter().any(|permission| permission == SEND_PERMISSION)));
        });
    }
}

#[test]
fn status_is_read_only_and_rejects_bad_args_and_unknown_ops() {
    let mut session = core_session();
    let secret = "status-secret-token-value";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": secret}}),
    )
    .expect("attach with token");
    let baseline = snapshot(session.host_mut());

    let first = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("status");
    let second = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("status again");
    assert_eq!(first, second);
    assert_eq!(first, expected_status(Profile::Scripted, true));
    assert!(!first.to_string().contains(secret));
    assert_eq!(snapshot(session.host_mut()), baseline);

    for bad_args in [json!({"x": 1}), json!({"token": secret}), json!([1]), json!("x"), json!(1)] {
        let error = expect_module_rejected(
            session.control(MODULE_ID, "status", &bad_args),
            "non-empty status args",
        );
        assert!(error.contains("status takes no arguments"), "{error}");
        assert!(!error.contains(secret), "error leaked token: {error}");
        assert_eq!(snapshot(session.host_mut()), baseline);
    }

    for op in ["set_token", "push", "unknown"] {
        let args = json!({"token": secret, "data": secret});
        let error = expect_module_rejected(
            session.control(MODULE_ID, op, &args),
            "unknown gms control op",
        );
        assert!(error.contains("unknown control op"), "{error}");
        assert!(!error.contains(secret), "error leaked token: {error}");
        assert_eq!(snapshot(session.host_mut()), baseline);
    }

    let report = gms_report(&session);
    assert!(!report.to_json().to_string().contains(secret));
    assert!(!report.reason.as_deref().unwrap_or_default().contains(secret));
    assert!(!report.details.as_ref().unwrap().to_string().contains(secret));
    assert!(!session.status_json().to_string().contains(secret));
    assert!(!serde_json::to_string(&session.verdict_modules()).unwrap().contains(secret));
}

#[test]
fn config_validation_rejects_bad_shapes_without_leaking_tokens_or_mutating() {
    let mut session = core_session();
    let baseline = snapshot(session.host_mut());
    let secret = "config-secret-token-value";
    let oversized = "x".repeat(MAX_TOKEN_BYTES + 1);
    let multibyte_oversized = "é".repeat(MAX_TOKEN_BYTES / 2 + 1);
    assert!(multibyte_oversized.len() > MAX_TOKEN_BYTES);

    let invalid = [
        json!({"token": secret}),
        json!({"fcm": {"other": secret}}),
        json!({"fcm": "not-an-object"}),
        json!({"fcm": null}),
        json!({"fcm": []}),
        json!({"fcm": {"token": null}}),
        json!({"fcm": {"token": 123}}),
        json!({"fcm": {"token": true}}),
        json!({"fcm": {"token": ""}}),
        json!({"fcm": {"token": oversized}}),
        json!({"fcm": {"token": multibyte_oversized}}),
        json!({"fcm": {"token": secret, "extra": 1}}),
    ];
    for config in &invalid {
        let error = expect_module_rejected(
            attach_gms_json(&mut session, Profile::Scripted, config),
            "invalid gms config",
        );
        assert!(!error.contains(secret), "error leaked token: {error}");
        assert!(!error.contains(&oversized), "error echoed oversized token");
        assert!(!error.contains(&multibyte_oversized), "error echoed oversized token");
        assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
        let report = gms_report(&session);
        assert!(!report.attached);
        assert!(report.details.is_none());
        assert_eq!(snapshot(session.host_mut()), baseline);
    }

    for non_object in [json!("not-an-object"), json!([]), json!(1), json!(true)] {
        let error = ModuleConfig::from_json(MODULE_ID, &non_object)
            .expect_err("non-object config rejected");
        assert!(matches!(error, ServiceError::ModuleRejected { .. }));
        assert_eq!(snapshot(session.host_mut()), baseline);
    }

    let error = expect_module_rejected(
        attach_gms(&mut session, Profile::Real, &ModuleConfig::default()),
        "real gms profile refused",
    );
    assert!(error.contains("profile"), "{error}");
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert_eq!(snapshot(session.host_mut()), baseline);

    attach_gms_json(&mut session, Profile::Scripted, &json!({"fcm": {}}))
        .expect("empty fcm object accepted");
    assert_eq!(
        session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .expect("status"),
        expected_status(Profile::Scripted, false)
    );
    session.detach_live(MODULE_ID).expect("detach");
    assert_eq!(snapshot(session.host_mut()), baseline);

    let max_token = "z".repeat(MAX_TOKEN_BYTES);
    attach_gms_json(
        &mut session,
        Profile::Stub,
        &json!({"fcm": {"token": max_token}}),
    )
    .expect("max UTF-8 token accepted");
    let status = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("status");
    assert_eq!(status, expected_status(Profile::Stub, true));
    assert!(!status.to_string().contains(&max_token));
    session.detach_live(MODULE_ID).expect("detach max token");
    assert_eq!(snapshot(session.host_mut()), baseline);

    let multibyte_token = "é".repeat(MAX_TOKEN_BYTES / 2);
    assert_eq!(multibyte_token.len(), MAX_TOKEN_BYTES);
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": multibyte_token}}),
    )
    .expect("exactly 4096 UTF-8 bytes accepted");
    assert_eq!(
        session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .expect("status")
            .get("fcm"),
        Some(&json!({"token_set": true}))
    );
}

#[test]
fn synthetic_package_resolves_on_wire_with_empty_signatures_and_manifest_service() {
    let mut session = core_session();
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let uid = synthetic_uid(&mut session);

    let host = session.host_mut();
    let package_reply = invoke_package(
        host,
        "getPackageInfo",
        &[
            WireValue::Str(Some(SYNTHETIC_PACKAGE.to_string())),
            WireValue::Long(0),
            WireValue::Int(0),
        ],
    );
    let WireValue::TypedObject(info) = &package_reply[0] else {
        panic!("PackageInfo expected, got {:?}", package_reply[0]);
    };
    assert_eq!(info.class(), Some("android.content.pm.PackageInfo"));
    assert_eq!(info.field(0).and_then(WireValue::as_str), Some(SYNTHETIC_PACKAGE));
    assert_eq!(info.field(2).and_then(WireValue::as_int), Some(GMS_VERSION_CODE));
    assert_eq!(info.field(4).and_then(WireValue::as_str), Some(GMS_VERSION_NAME));
    let Some(WireValue::Cond { present: true, values }) = info.field(9) else {
        panic!("PackageInfo.applicationInfo missing");
    };
    let Some(WireValue::Parcelable(app_payload)) = values.first() else {
        panic!("ApplicationInfo payload missing");
    };
    let app = AppInfo::from_parcelable(app_payload).expect("decode ApplicationInfo");
    assert_eq!(app.package_name, SYNTHETIC_PACKAGE);
    assert_eq!(app.uid, uid);
    assert_eq!(app.target_sdk, 34);
    assert!(app.source_dir.is_empty());
    assert!(app.public_source_dir.is_empty());
    assert_eq!(
        info.field(19),
        Some(&WireValue::StringArray(Some(vec![Some(
            SEND_PERMISSION.to_string()
        )])))
    );
    assert_eq!(info.field(21), Some(&WireValue::List(Some(Vec::new()))));
    assert!(matches!(
        info.field(38),
        Some(WireValue::Cond { present: false, .. })
    ));

    let flagged = invoke_package(
        host,
        "getPackageInfo",
        &[
            WireValue::Str(Some(SYNTHETIC_PACKAGE.to_string())),
            WireValue::Long(GET_SIGNING_CERTIFICATES),
            WireValue::Int(0),
        ],
    );
    let WireValue::TypedObject(flagged_info) = &flagged[0] else {
        panic!("flagged PackageInfo expected");
    };
    assert_eq!(
        flagged_info.field(21),
        Some(&WireValue::List(Some(Vec::new())))
    );
    assert!(matches!(
        flagged_info.field(38),
        Some(WireValue::Cond { present: false, .. })
    ));

    let app_reply = invoke_package(
        host,
        "getApplicationInfo",
        &[
            WireValue::Str(Some(SYNTHETIC_PACKAGE.to_string())),
            WireValue::Long(0),
            WireValue::Int(0),
        ],
    );
    let WireValue::TypedObject(app_payload) = &app_reply[0] else {
        panic!("ApplicationInfo expected");
    };
    let app = AppInfo::from_parcelable(app_payload).expect("decode ApplicationInfo");
    assert_eq!(app.uid, uid);
    assert_eq!(app.target_sdk, 34);
    assert!(app.source_dir.is_empty());
    assert_eq!(app.package_name, SYNTHETIC_PACKAGE);

    let service_reply = invoke_package(
        host,
        "getServiceInfo",
        &[
            WireValue::Parcelable(component_parcelable(SYNTHETIC_PACKAGE, FCM_SERVICE)),
            WireValue::Long(0),
            WireValue::Int(0),
        ],
    );
    let WireValue::TypedObject(service_payload) = &service_reply[0] else {
        panic!("ServiceInfo expected");
    };
    assert_eq!(service_payload.class(), Some("android.content.pm.ServiceInfo"));
    assert_eq!(
        ServiceInfo::from_parcelable(service_payload).expect("decode ServiceInfo"),
        expected_service_info()
    );

    let missing_service = invoke_package(
        host,
        "getServiceInfo",
        &[
            WireValue::Parcelable(component_parcelable(SYNTHETIC_PACKAGE, "no.such.Service")),
            WireValue::Long(0),
            WireValue::Int(0),
        ],
    );
    assert_eq!(
        missing_service[0],
        WireValue::TypedObject(Parcelable::Null)
    );

    for package in [Some(SYNTHETIC_PACKAGE), None] {
        let resolved = invoke_package(
            host,
            "resolveService",
            &query_args(ACTION_C2DM_REGISTER, package),
        );
        let component = resolve_component(&resolved[0]);
        assert_eq!(component.class(), Some("android.content.pm.ServiceInfo"));
        assert_eq!(
            ServiceInfo::from_parcelable(component).expect("decode resolved service"),
            expected_service_info()
        );
    }

    let services = invoke_package(
        host,
        "queryIntentServices",
        &query_args(ACTION_C2DM_REGISTER, Some(SYNTHETIC_PACKAGE)),
    );
    let items = slice_items(&services[0]);
    assert_eq!(items.len(), 1);
    let component = resolve_component(&items[0]);
    assert_eq!(
        ServiceInfo::from_parcelable(component).expect("decode queried service"),
        expected_service_info()
    );

    let none = invoke_package(
        host,
        "resolveService",
        &query_args(ACTION_C2DM_RECEIVE, Some(SYNTHETIC_PACKAGE)),
    );
    assert_eq!(none[0], WireValue::TypedObject(Parcelable::Null));
    let empty = invoke_package(
        host,
        "queryIntentServices",
        &query_args(ACTION_C2DM_REGISTER, Some(PRIMARY_PACKAGE)),
    );
    assert!(slice_items(&empty[0]).is_empty());

    let check_signatures = |host: &mut ServiceHost, first: &str, second: &str| {
        let reply = invoke_package(
            host,
            "checkSignatures",
            &[
                WireValue::Str(Some(first.to_string())),
                WireValue::Str(Some(second.to_string())),
                WireValue::Int(0),
            ],
        );
        reply[0].as_int().expect("checkSignatures int")
    };
    assert_eq!(
        check_signatures(host, SYNTHETIC_PACKAGE, SYNTHETIC_PACKAGE),
        SIGNATURE_NEITHER_SIGNED
    );
    assert_eq!(
        check_signatures(host, SYNTHETIC_PACKAGE, PRIMARY_PACKAGE),
        SIGNATURE_FIRST_NOT_SIGNED
    );
    assert_eq!(
        check_signatures(host, PRIMARY_PACKAGE, SYNTHETIC_PACKAGE),
        SIGNATURE_SECOND_NOT_SIGNED
    );
    assert_eq!(
        check_signatures(host, SYNTHETIC_PACKAGE, "no.such.package"),
        SIGNATURE_UNKNOWN_PACKAGE
    );

    let package_uid = invoke_package(
        host,
        "getPackageUid",
        &[
            WireValue::Str(Some(SYNTHETIC_PACKAGE.to_string())),
            WireValue::Long(0),
            WireValue::Int(0),
        ],
    );
    assert_eq!(package_uid[0].as_int(), Some(uid));
    let packages_for_uid = invoke_package(host, "getPackagesForUid", &[WireValue::Int(uid)]);
    assert_eq!(
        packages_for_uid[0],
        WireValue::StringArray(Some(vec![Some(SYNTHETIC_PACKAGE.to_string())]))
    );
    let name_for_uid = invoke_package(host, "getNameForUid", &[WireValue::Int(uid)]);
    assert_eq!(
        name_for_uid[0].as_str(),
        Some(SYNTHETIC_PACKAGE)
    );

    let pms_send = invoke_package(
        host,
        "checkUidPermission",
        &[WireValue::Str(Some(SEND_PERMISSION.to_string())), WireValue::Int(uid)],
    );
    assert_eq!(pms_send[0].as_int(), Some(PERMISSION_GRANTED));
    let pms_send_other = invoke_package(
        host,
        "checkUidPermission",
        &[
            WireValue::Str(Some(SEND_PERMISSION.to_string())),
            WireValue::Int(FIXTURE_UID),
        ],
    );
    assert_eq!(pms_send_other[0].as_int(), Some(PERMISSION_DENIED));

    let check_package = invoke_package(
        host,
        "checkPermission",
        &[
            WireValue::Str(Some(SEND_PERMISSION.to_string())),
            WireValue::Str(Some(SYNTHETIC_PACKAGE.to_string())),
            WireValue::Int(0),
        ],
    );
    assert_eq!(check_package[0].as_int(), Some(PERMISSION_GRANTED));
    let check_primary = invoke_package(
        host,
        "checkPermission",
        &[
            WireValue::Str(Some(SEND_PERMISSION.to_string())),
            WireValue::Str(Some(PRIMARY_PACKAGE.to_string())),
            WireValue::Int(0),
        ],
    );
    assert_eq!(check_primary[0].as_int(), Some(PERMISSION_DENIED));

    let prompts = session
        .host_mut()
        .capability_prompts()
        .expect("prompt state");
    let prompts = prompts.lock().unwrap();
    let probes = prompts.gms_probes();
    assert_eq!(
        probes.total, 1,
        "only the unmatched query aimed at the primary package is an absent probe"
    );
    assert_eq!(
        probes.actions.get(ACTION_C2DM_REGISTER),
        Some(&1),
        "successful synthetic package queries are not absent probes"
    );
    assert!(probes.packages.is_empty());
    assert!(probes.apis.is_empty());
}

#[test]
fn send_permission_is_isolated_to_the_synthetic_owner() {
    assert!(!PermissionStore::is_install_time_grantable_with_declared(
        SEND_PERMISSION,
        &[]
    ));
    let manifest = synthetic_manifest();
    assert!(!PermissionStore::is_install_time_grantable_with_declared(
        SEND_PERMISSION,
        &manifest.permissions
    ));

    let mut session = core_session();
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let uid = synthetic_uid(&mut session);

    with_pms(&mut session, |state| {
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), SEND_PERMISSION),
            PERMISSION_GRANTED
        );
        assert_eq!(
            state.check_permission_for(Some(PRIMARY_PACKAGE), SEND_PERMISSION),
            PERMISSION_DENIED
        );
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), "android.permission.INTERNET"),
            PERMISSION_DENIED
        );
        assert_eq!(
            state.check_permission_for(Some(PRIMARY_PACKAGE), "android.permission.INTERNET"),
            PERMISSION_GRANTED
        );

        let mut forged_manifest = synthetic_manifest();
        forged_manifest.package = "dev.acos.fixtures.forged".to_string();
        let forged = InstalledPackage::from_synthetic_manifest(&forged_manifest, 10195)
            .expect("forged non-synthetic record");
        assert!(forged
            .declared_permissions
            .iter()
            .any(|declared| declared.name == SEND_PERMISSION));
        assert!(forged
            .granted_permissions
            .iter()
            .any(|granted| granted == SEND_PERMISSION));
        state.packages.push(forged);
        state
            .uid_packages
            .push((10195, "dev.acos.fixtures.forged".to_string()));
        assert_eq!(
            state.check_permission_for(Some("dev.acos.fixtures.forged"), SEND_PERMISSION),
            PERMISSION_DENIED,
            "a crafted non-synthetic record never gets SEND"
        );
    });

    with_store(&mut session, |store| {
        assert_eq!(
            store.check_uid_permission(uid as u32, SEND_PERMISSION),
            PERMISSION_GRANTED
        );
        assert_eq!(
            store.check_uid_permission(FIXTURE_UID as u32, SEND_PERMISSION),
            PERMISSION_DENIED
        );
        let mut forged_grants = store.uid_grants.clone();
        forged_grants.push((
            10195,
            "dev.acos.fixtures.forged".to_string(),
            vec![SEND_PERMISSION.to_string()],
        ));
        store.set_uid_grants(forged_grants);
        assert_eq!(
            store.check_uid_permission(10195, SEND_PERMISSION),
            PERMISSION_DENIED,
            "SEND requires the synthetic package owner, not just a uid grant entry"
        );
    });
}

fn crafted_record(package: &str, uid: i32) -> InstalledPackage {
    let mut manifest = synthetic_manifest();
    manifest.package = package.to_string();
    InstalledPackage::from_synthetic_manifest(&manifest, uid).expect("crafted installed record")
}

fn assert_attach_refused_unchanged(mut session: SessionModules, reason: &str) {
    let baseline = snapshot(session.host_mut());
    let error = expect_module_rejected(
        attach_gms(&mut session, Profile::Scripted, &module_config(&json!({}))),
        reason,
    );
    assert!(!error.is_empty());
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    let report = gms_report(&session);
    assert!(!report.attached);
    assert!(report.details.is_none());
    assert_eq!(
        snapshot(session.host_mut()),
        baseline,
        "{reason}: failed attach mutated the session"
    );
    with_pms(&mut session, |state| {
        assert!(
            state
                .lookup(Some(SYNTHETIC_PACKAGE))
                .map_or(true, |record| record.app.uid != FIXTURE_UID + 1),
            "{reason}: partial synthetic install"
        );
    });
}

#[test]
fn other_then_synthetic_collisions_are_refused_before_mutation() {
    let mut session = core_session();
    with_pms(&mut session, |state| {
        let record = crafted_record(SYNTHETIC_PACKAGE, 10194);
        state.packages.push(record);
        state
            .uid_packages
            .push((10194, SYNTHETIC_PACKAGE.to_string()));
    });
    assert_attach_refused_unchanged(session, "existing package name collision");

    let mut session = core_session();
    with_pms(&mut session, |state| {
        let record = crafted_record("dev.acos.fixtures.declarer", 10194);
        state.packages.push(record);
        state
            .uid_packages
            .push((10194, "dev.acos.fixtures.declarer".to_string()));
    });
    assert_attach_refused_unchanged(session, "existing SEND declarer");

    let mut session = core_session();
    with_pms(&mut session, |state| {
        let mut record = crafted_record("dev.acos.fixtures.grantee", 10194);
        record.declared_permissions.clear();
        assert!(record
            .granted_permissions
            .iter()
            .any(|granted| granted == SEND_PERMISSION));
        state.packages.push(record);
        state
            .uid_packages
            .push((10194, "dev.acos.fixtures.grantee".to_string()));
    });
    assert_attach_refused_unchanged(session, "existing unauthorized SEND grant");

    let mut session = core_session();
    with_store(&mut session, |store| store.grant(SEND_PERMISSION));
    assert_attach_refused_unchanged(session, "runtime store SEND grant entry");

    let mut session = core_session();
    with_store(&mut session, |store| {
        store.set_uid_grants(vec![(
            10194,
            "dev.acos.fixtures.grantee".to_string(),
            vec![SEND_PERMISSION.to_string()],
        )]);
    });
    assert_attach_refused_unchanged(session, "uid grant table SEND entry");

    let mut session = core_session();
    with_pms(&mut session, |state| {
        for uid in (FIXTURE_UID + 1)..=(LAST_APPLICATION_UID as i32) {
            state.uid_packages.push((uid, format!("occupied.{uid}")));
        }
    });
    assert_attach_refused_unchanged(session, "application uid range exhaustion");

    let mut session = core_session();
    with_atms(&mut session, |state| {
        state
            .ams
            .manifests
            .add_manifest(&synthetic_manifest(), 10193);
    });
    assert_attach_refused_unchanged(session, "ATMS-only package collision");

    let mut session = core_session();
    with_atms(&mut session, |state| {
        state
            .ams
            .manifests
            .add_manifest(&counter_manifest(), 10193);
    });
    assert_attach_refused_unchanged(session, "ATMS-only uid collision");

    let mut session = core_session();
    with_atms(&mut session, |state| {
        state
            .ams
            .manifests
            .synthetic_packages
            .insert(SYNTHETIC_PACKAGE.to_string());
    });
    assert_attach_refused_unchanged(session, "ATMS synthetic marker collision");
}

#[test]
fn synthetic_then_other_collisions_and_wrong_removals_preserve_the_live_record() {
    let mut session = core_session();
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let uid = synthetic_uid(&mut session);
    let baseline = snapshot(session.host_mut());
    let manifest = synthetic_manifest();

    let host = session.host_mut();
    expect_module_rejected(
        host.install_synthetic_package(&manifest),
        "duplicate host synthetic install",
    );
    assert_eq!(snapshot(host), baseline);

    with_pms(&mut session, |state| {
        let error = state
            .install_synthetic(&manifest)
            .expect_err("duplicate synthetic install refused");
        assert!(matches!(error, ServiceError::BadRequest { .. }));
        let error = state
            .install_synthetic_with_uid(&manifest, uid)
            .expect_err("duplicate synthetic uid install refused");
        assert!(matches!(error, ServiceError::BadRequest { .. }));
    });
    assert_eq!(snapshot(session.host_mut()), baseline);

    with_atms(&mut session, |state| {
        let error = state
            .ams
            .manifests
            .check_synthetic_manifest(&manifest, uid)
            .expect_err("ATMS refuses overwrite");
        assert!(matches!(error, ServiceError::BadRequest { .. }));
        state.ams.manifests.add_manifest(&manifest, uid + 10);
        let record = state
            .ams
            .manifests
            .package(SYNTHETIC_PACKAGE)
            .expect("synthetic manifest still present");
        assert_eq!(record.uid, uid, "add_manifest must not overwrite synthetic");
        let error = state
            .ams
            .manifests
            .add_synthetic_manifest(&manifest, uid + 10)
            .expect_err("duplicate synthetic manifest refused");
        assert!(matches!(error, ServiceError::BadRequest { .. }));
        assert!(!state
            .ams
            .manifests
            .remove_package_if_uid(SYNTHETIC_PACKAGE, uid + 1));
        assert!(!state
            .ams
            .manifests
            .remove_package_if_uid("another.package", uid));
        assert!(state
            .ams
            .manifests
            .synthetic_packages
            .contains(SYNTHETIC_PACKAGE));
    });
    assert_eq!(snapshot(session.host_mut()), baseline);

    with_pms(&mut session, |state| {
        assert!(!state.remove_synthetic("another.package", uid));
        assert!(!state.remove_synthetic(SYNTHETIC_PACKAGE, uid + 1));
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_some());
    });
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn pms_synthetic_uid_bounds_collisions_and_owned_removal() {
    let mut session = core_session();
    let baseline = snapshot(session.host_mut());
    let manifest = synthetic_manifest();

    with_pms(&mut session, |state| {
        for (uid, label) in [
            (FIXTURE_UID - 1, "below range"),
            (LAST_APPLICATION_UID as i32 + 1, "above range"),
            (FIXTURE_UID, "occupied primary uid"),
            (FIXTURE_UID + 1, "valid fresh uid"),
        ] {
            let result = state.install_synthetic_with_uid(&manifest, uid);
            if label == "valid fresh uid" {
                assert_eq!(result.expect("fresh uid installs"), uid);
                assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_some());
            } else {
                let error = result.expect_err(label);
                assert!(matches!(error, ServiceError::BadRequest { .. }), "{label}: {error:?}");
                assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
            }
        }
        assert!(!state.remove_synthetic("another.package", FIXTURE_UID + 1));
        assert!(!state.remove_synthetic(SYNTHETIC_PACKAGE, FIXTURE_UID + 2));
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_some());
        assert!(state.remove_synthetic(SYNTHETIC_PACKAGE, FIXTURE_UID + 1));
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
    });
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn missing_core_services_fail_honestly_without_mutation() {
    let mut host = ServiceHost::new();
    let before = (
        host.descriptors(),
        host.service_names(),
        host.export_binder_layout(),
    );
    let error = expect_module_rejected(
        host.install_synthetic_package(&synthetic_manifest()),
        "no core services",
    );
    assert!(error.contains("requires"), "{error}");
    assert_eq!(
        before,
        (
            host.descriptors(),
            host.service_names(),
            host.export_binder_layout()
        )
    );

    let mut module = GmsModule::new();
    let error = expect_module_rejected(
        module.attach(&mut host, Profile::Scripted, &ModuleConfig::default()),
        "direct attach without core",
    );
    assert!(error.contains("requires"), "{error}");
    let report = module.report();
    assert!(!report.attached);
    assert!(report.details.is_none());
    assert!(module.control(&mut host, "status", &JsonValue::Null).is_err());
}

#[test]
fn primary_apk_replacement_preserves_synthetic_in_both_orders() {
    #[derive(Debug, PartialEq)]
    struct LaunchSnapshot {
        packages: Vec<InstalledPackage>,
        primary: usize,
        uid_packages: Vec<(i32, String)>,
        uid_grants: Vec<(i32, String, Vec<String>)>,
        store: String,
        store_json: JsonValue,
        status: JsonValue,
        atms_records: std::collections::BTreeMap<String, PackageRecord>,
        synthetic_marked: bool,
    }

    fn normalized(session: &mut SessionModules) -> LaunchSnapshot {
        let status = session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .expect("status");
        let (packages, primary, uid_packages, pms_grants) = with_pms(session, |state| {
            (
                state.packages.clone(),
                state.primary,
                state.uid_packages.clone(),
                state.uid_grants(),
            )
        });
        let (store, store_json, store_grants) = with_store(session, |store| {
            (format!("{:?}", *store), store.to_json(), store.uid_grants.clone())
        });
        assert_eq!(pms_grants, store_grants);
        let (atms_records, synthetic_marked) = with_atms(session, |state| {
            let records = state
                .ams
                .manifests
                .packages
                .iter()
                .map(|record| (record.package.clone(), record.clone()))
                .collect();
            (
                records,
                state
                    .ams
                    .manifests
                    .synthetic_packages
                    .contains(SYNTHETIC_PACKAGE),
            )
        });
        LaunchSnapshot {
            packages,
            primary,
            uid_packages,
            uid_grants: pms_grants,
            store,
            store_json,
            status,
            atms_records,
            synthetic_marked,
        }
    }

    let counter_apk = fixture(COUNTER);
    let counter_manifest = counter_manifest();
    let config = module_config(&json!({"fcm": {"token": "order-token"}}));

    let mut gms_first = core_session();
    attach_gms(&mut gms_first, Profile::Scripted, &config).expect("attach gms first");
    let gms_first_uid = synthetic_uid(&mut gms_first);
    gms_first
        .host_mut()
        .install_package_from_apk_as(&counter_apk, Some("/data/app/counter.apk"))
        .expect("replace primary after gms");
    with_atms(&mut gms_first, |state| {
        state
            .ams
            .manifests
            .add_manifest(&counter_manifest, FIXTURE_UID);
    });

    let mut primary_first = core_session();
    primary_first
        .host_mut()
        .install_package_from_apk_as(&counter_apk, Some("/data/app/counter.apk"))
        .expect("install primary before gms");
    with_atms(&mut primary_first, |state| {
        state
            .ams
            .manifests
            .add_manifest(&counter_manifest, FIXTURE_UID);
    });
    attach_gms(&mut primary_first, Profile::Scripted, &config).expect("attach gms after primary");

    let first = normalized(&mut gms_first);
    let second = normalized(&mut primary_first);
    assert_eq!(first, second, "both launch orders converge to one state");
    assert_eq!(first.primary, 0);
    assert_eq!(first.packages.len(), 2);
    assert_eq!(first.packages[0].package.package_name, COUNTER_PACKAGE);
    assert_eq!(first.packages[0].app.uid, FIXTURE_UID);
    assert_eq!(first.packages[0].app.source_dir, "/data/app/counter.apk");
    assert_eq!(first.packages[1].package.package_name, SYNTHETIC_PACKAGE);
    assert_eq!(first.packages[1].app.uid, gms_first_uid);
    assert_ne!(first.packages[1].app.uid, first.packages[0].app.uid);
    assert!(first.synthetic_marked);
    assert_eq!(
        first.atms_records.get(SYNTHETIC_PACKAGE).map(|r| r.uid),
        Some(gms_first_uid)
    );
    assert_eq!(
        first.atms_records.get(COUNTER_PACKAGE).map(|r| r.uid),
        Some(FIXTURE_UID)
    );
    assert_eq!(first.status, expected_status(Profile::Scripted, true));
    assert_eq!(
        first
            .uid_grants
            .iter()
            .filter(|(_, _, grants)| grants.iter().any(|grant| grant == SEND_PERMISSION))
            .map(|(_, package, _)| package.as_str())
            .collect::<Vec<_>>(),
        vec![SYNTHETIC_PACKAGE]
    );

    for session in [&mut gms_first, &mut primary_first] {
        with_pms(session, |state| {
            assert_eq!(
                state.check_permission_for(Some(SYNTHETIC_PACKAGE), SEND_PERMISSION),
                PERMISSION_GRANTED
            );
            assert_eq!(
                state.check_permission_for(Some(COUNTER_PACKAGE), SEND_PERMISSION),
                PERMISSION_DENIED
            );
        });
        with_store(session, |store| {
            assert_eq!(
                store.check_uid_permission(gms_first_uid as u32, SEND_PERMISSION),
                PERMISSION_GRANTED
            );
            assert_eq!(
                store.check_uid_permission(FIXTURE_UID as u32, SEND_PERMISSION),
                PERMISSION_DENIED
            );
            assert_eq!(
                store.check_uid_permission(gms_first_uid as u32, "android.permission.INTERNET"),
                PERMISSION_DENIED
            );
        });
    }
}

#[test]
fn detach_preserves_unrelated_package_binding_and_runtime_grant() {
    let mut session = core_session();
    let counter_apk = fixture(COUNTER);
    let counter_manifest = counter_manifest();
    let counter_uid = session
        .host_mut()
        .install_extra_package_from_apk_as(
            &counter_apk,
            Some("/data/app/counter.apk"),
            Some("/data/app-lib-extra/dev.acos.fixtures.counter/x86_64"),
        )
        .expect("extra counter installs");
    assert_ne!(counter_uid, FIXTURE_UID);
    with_atms(&mut session, |state| {
        state
            .ams
            .manifests
            .add_manifest(&counter_manifest, counter_uid);
    });
    let aux = session.host_mut().register_aux(UNRELATED_AUX);
    with_store(&mut session, |store| store.grant(CAMERA));
    let baseline = snapshot(session.host_mut());

    let config = module_config(&json!({"fcm": {"token": "detach-token"}}));
    attach_gms(&mut session, Profile::Scripted, &config).expect("attach gms");
    let synthetic = synthetic_uid(&mut session);
    assert_ne!(synthetic, counter_uid);
    with_pms(&mut session, |state| {
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_some());
        assert!(state.lookup(Some(COUNTER_PACKAGE)).is_some());
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), SEND_PERMISSION),
            PERMISSION_GRANTED
        );
        assert_eq!(
            state.check_permission_for(None, CAMERA),
            PERMISSION_GRANTED
        );
    });
    assert_eq!(
        session.host().aux(UNRELATED_AUX),
        Some(aux),
        "unrelated auxiliary binder survives attach"
    );
    assert_eq!(
        session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .expect("status"),
        expected_status(Profile::Scripted, true)
    );

    session.detach_live(MODULE_ID).expect("detach gms");
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert_eq!(
        snapshot(session.host_mut()),
        baseline,
        "detach restores PMS/ATMS/permission/binder baseline"
    );
    with_pms(&mut session, |state| {
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
        let counter = state
            .lookup(Some(COUNTER_PACKAGE))
            .expect("extra counter package preserved");
        assert_eq!(counter.app.uid, counter_uid);
        assert_eq!(counter.app.source_dir, "/data/app/counter.apk");
        assert_eq!(state.check_permission_for(None, CAMERA), PERMISSION_GRANTED);
        assert_eq!(
            state.check_permission_for(Some(SYNTHETIC_PACKAGE), SEND_PERMISSION),
            PERMISSION_DENIED
        );
    });
    with_atms(&mut session, |state| {
        assert!(state.ams.manifests.package(SYNTHETIC_PACKAGE).is_none());
        assert!(state.ams.manifests.package(COUNTER_PACKAGE).is_some());
        assert_eq!(
            state
                .ams
                .manifests
                .package(COUNTER_PACKAGE)
                .map(|record| record.uid),
            Some(counter_uid)
        );
    });
    with_store(&mut session, |store| {
        assert_eq!(store.check_uid_permission(synthetic as u32, SEND_PERMISSION), PERMISSION_DENIED);
        assert!(store
            .uid_grants
            .iter()
            .all(|(_, package, grants)| package != SYNTHETIC_PACKAGE
                && !grants.iter().any(|grant| grant == SEND_PERMISSION)));
        assert_eq!(store.check(CAMERA), PERMISSION_GRANTED);
    });
    assert_eq!(session.host().aux(UNRELATED_AUX), Some(aux));

    attach_gms(&mut session, Profile::Stub, &ModuleConfig::default()).expect("reattach stub");
    let second_uid = synthetic_uid(&mut session);
    assert_ne!(second_uid, counter_uid);
    assert_eq!(
        session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .expect("status"),
        expected_status(Profile::Stub, false)
    );
    session.detach_live(MODULE_ID).expect("detach second cycle");
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn gms_two_cycle_child() {
    if std::env::var_os("ACOS_GMS_CHILD").is_none() {
        return;
    }
    let mut session = core_session();
    let baseline_proc = proc_counts();
    let baseline = snapshot(session.host_mut());

    attach_gms(&mut session, Profile::Off, &ModuleConfig::default())
        .expect("off attach is a no-op");
    assert_eq!(snapshot(session.host_mut()), baseline);
    assert_eq!(proc_counts(), baseline_proc);

    let token_config = module_config(&json!({"fcm": {"token": "cycle-secret"}}));
    let cases = [
        (Profile::Scripted, &token_config, true),
        (Profile::Stub, &ModuleConfig::default(), false),
    ];
    for (profile, config, token_set) in cases {
        attach_gms(&mut session, profile, config).expect("attach gms");
        assert_eq!(session.registry().profile(MODULE_ID), Some(profile));
        assert_eq!(
            session
                .control(MODULE_ID, "status", &JsonValue::Null)
                .expect("status"),
            expected_status(profile, token_set)
        );
        let uid = synthetic_uid(&mut session);
        with_pms(&mut session, |state| {
            assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_some());
            assert_eq!(
                state.check_permission_for(Some(SYNTHETIC_PACKAGE), SEND_PERMISSION),
                PERMISSION_GRANTED
            );
            assert_eq!(
                state.check_permission_for(Some(PRIMARY_PACKAGE), SEND_PERMISSION),
                PERMISSION_DENIED
            );
        });
        with_atms(&mut session, |state| {
            assert!(state
                .ams
                .manifests
                .synthetic_packages
                .contains(SYNTHETIC_PACKAGE));
            assert_eq!(
                state
                    .ams
                    .manifests
                    .package(SYNTHETIC_PACKAGE)
                    .map(|record| record.uid),
                Some(uid)
            );
        });
        with_store(&mut session, |store| {
            assert_eq!(
                store.check_uid_permission(uid as u32, SEND_PERMISSION),
                PERMISSION_GRANTED
            );
            assert_eq!(
                store.check_uid_permission(FIXTURE_UID as u32, SEND_PERMISSION),
                PERMISSION_DENIED
            );
        });
        session.detach_live(MODULE_ID).expect("detach gms");
        assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
        assert_eq!(
            snapshot(session.host_mut()),
            baseline,
            "cycle {profile} did not restore the baseline snapshot"
        );
        assert_eq!(
            proc_counts(),
            baseline_proc,
            "cycle {profile} leaked threads or file descriptors"
        );
    }
}

#[test]
fn gms_two_cycle_returns_to_baseline_in_a_quiet_process() {
    let exe = std::env::current_exe().expect("test executable");
    let output = std::process::Command::new(exe)
        .args([
            "--exact",
            "gms_two_cycle_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("ACOS_GMS_CHILD", "1")
        .output()
        .expect("spawn the quiet gms child");
    assert!(
        output.status.success(),
        "the gms two-cycle child failed:\n--- stdout ---\n{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
