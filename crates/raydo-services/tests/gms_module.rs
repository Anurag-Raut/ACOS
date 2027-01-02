//! v0.10.0 G1: the optional synthetic `com.google.android.gms` package lifecycle.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use raydo_parcel::{BinderId, BinderKind, Parcel};
use raydo_services::ams::{
    BroadcastSender, DeclaredComponent, Extra, Filter, IntentFacts, PackageRecord,
    ReceiverFilter, RECEIVER_EXPORTED, RECEIVER_NOT_EXPORTED,
};
use raydo_services::host::PendingDelivery;
use raydo_services::module::{
    missing_system_apk, system_apks, validate_specs, Module, ModuleConfig, ModuleSpec, Profile,
    SessionModules,
};
use raydo_services::modules::gms::{
    microg_cache_dir, synthetic_manifest, GmsModule, ACTION_C2DM_RECEIVE, ACTION_C2DM_REGISTER,
    ERROR_SERVICE_NOT_AVAILABLE, FCM_SERVICE, GMS_VERSION_CODE, GMS_VERSION_NAME, IMESSENGER_SEND,
    MAX_PENDING_ACKS, MAX_PUSH_DATA_BYTES, MAX_PUSH_FROM_BYTES, MAX_PUSH_ID_BYTES, MAX_TOKEN_BYTES,
    MESSENGER_DESCRIPTOR, MODULE_ID, SEND_PERMISSION, SYNTHETIC_PACKAGE, VENDING_PACKAGE,
    WHAT_ACK_REQUEST, WHAT_TOKEN_REQUEST,
};
use raydo_services::parcelable;
use raydo_services::permissions::{
    PermissionStore, PERMISSION_DENIED, PERMISSION_GRANTED,
};
use raydo_services::service_bind::{BoundService, ServiceConnection, BIND_AUTO_CREATE};
use raydo_services::pms::{
    AppInfo, InstalledPackage, PmsState, ServiceInfo, FIXTURE_UID, GET_SIGNING_CERTIFICATES,
    LAST_APPLICATION_UID, SIGNATURE_FIRST_NOT_SIGNED, SIGNATURE_NEITHER_SIGNED,
    SIGNATURE_SECOND_NOT_SIGNED, SIGNATURE_UNKNOWN_PACKAGE,
};
use raydo_services::value::{Bundle, Parcelable, Value as WireValue};
use raydo_services::{ServiceError, ServiceHost};
use serde_json::{json, Value as JsonValue};

const COUNTER: &str = "fixtures/build/apps/counter.apk";
const PRIMARY_PACKAGE: &str = "dev.acos.fixtures.helloviews";
const COUNTER_PACKAGE: &str = "dev.acos.fixtures.counter";
const UNRELATED_AUX: &str = "test.gms_module.unrelated";
const CAMERA: &str = "android.permission.CAMERA";

fn fixture(rel: &str) -> PathBuf {
    let path = raydo_services::workspace_path(rel).unwrap_or_else(|| PathBuf::from(rel));
    assert!(
        path.is_file(),
        "{rel} is not built; run tools/build/build-apps.sh (fixtures/build is gitignored)"
    );
    path
}

fn counter_manifest() -> raydo_apk::manifest::Manifest {
    let path = fixture(COUNTER);
    raydo_apk::Apk::open(&path)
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

static CACHE_ENV_LOCK: Mutex<()> = Mutex::new(());
static CACHE_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

/// Isolate `RAYDO_CACHE` for one test and restore it on drop. The lock
/// serializes tests because the environment is process-wide.
struct CacheEnv {
    _lock: MutexGuard<'static, ()>,
    root: PathBuf,
    previous: Option<std::ffi::OsString>,
}

impl CacheEnv {
    fn new() -> Self {
        let lock = CACHE_ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = std::env::temp_dir().join(format!(
            "raydo-mg0b-{}-{}",
            std::process::id(),
            CACHE_DIR_SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&root).expect("create temp cache root");
        let previous = std::env::var_os("RAYDO_CACHE");
        std::env::set_var("RAYDO_CACHE", &root);
        CacheEnv {
            _lock: lock,
            root,
            previous,
        }
    }

    fn microg_dir(&self) -> PathBuf {
        self.root.join(".cache/microg")
    }

    fn stage_file(&self, name: &str) -> PathBuf {
        std::fs::create_dir_all(self.microg_dir()).expect("create microg cache dir");
        let path = self.microg_dir().join(name);
        std::fs::write(&path, b"").expect("write cache placeholder");
        path
    }
}

impl Drop for CacheEnv {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("RAYDO_CACHE", value),
            None => std::env::remove_var("RAYDO_CACHE"),
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn spec_from_json(value: JsonValue) -> ModuleSpec {
    ModuleSpec::from_json(&value).expect("one service spec object")
}

fn assert_no_microg_installed(session: &mut SessionModules) {
    with_pms(session, |state| {
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_none());
        assert!(state.lookup(Some(VENDING_PACKAGE)).is_none());
    });
    with_atms(session, |state| {
        assert!(state.ams.manifests.package(SYNTHETIC_PACKAGE).is_none());
        assert!(state.ams.manifests.package(VENDING_PACKAGE).is_none());
        assert!(!state
            .ams
            .manifests
            .synthetic_packages
            .contains(SYNTHETIC_PACKAGE));
    });
    with_store(session, |store| {
        assert!(store.entry(SEND_PERMISSION).is_none());
        assert!(!store.uid_grants.iter().any(|(_, package, grants)| {
            package == SYNTHETIC_PACKAGE
                || package == VENDING_PACKAGE
                || grants.iter().any(|grant| grant == SEND_PERMISSION)
        }));
    });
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

fn gms_report(session: &SessionModules) -> raydo_services::module::ModuleReport {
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
        attribution_tags: Default::default(),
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

fn with_atms<R>(session: &mut SessionModules, f: impl FnOnce(&mut raydo_services::atms::AtmsState) -> R) -> R {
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



const GMS_PROBE_APK: &str = "fixtures/build/apps/gms-probe.apk";
const GMS_PROBE_PACKAGE: &str = "dev.acos.fixtures.gmsprobe";
const GMS_PROBE_ECHO: &str = "dev.acos.fixtures.gmsprobe.EchoService";
const GMS_PROBE_ECHO_ACTION: &str = "dev.acos.fixtures.gmsprobe.ECHO";
const AM_DESCRIPTOR: &str = "android.app.IActivityManager";

fn guest_binder(tag: u32, wire: u32) -> BinderId {
    BinderId((1u64 << 32) | (u64::from(tag) << 34) | u64::from(wire))
}

fn activity_binder(host: &mut ServiceHost) -> BinderId {
    host.check_service("activity")
        .expect("activity lookup")
        .expect("activity service is registered")
}

fn warm_activity(session: &mut SessionModules) {
    let host = session.host_mut();
    let _ = activity_binder(host);
    let _ = host
        .ensure("android.app.IActivityTaskManager")
        .expect("activity task service");
    let _ = host.take_deliveries();
    let _ = host.take_released_binders();
}

fn invoke_activity(host: &mut ServiceHost, method: &str, args: &[WireValue]) -> Vec<WireValue> {
    let binder = activity_binder(host);
    host.invoke(binder, AM_DESCRIPTOR, method, args)
        .unwrap_or_else(|error| panic!("{method}: {error}"))
}

fn implicit_register_intent() -> WireValue {
    WireValue::NamedParcelable(raydo_services::client_transaction::intent_payload(
        Some(ACTION_C2DM_REGISTER),
        None,
        0,
        Some(SYNTHETIC_PACKAGE),
        None,
        &[],
        None,
    ))
}

fn explicit_fcm_intent() -> WireValue {
    WireValue::NamedParcelable(raydo_services::client_transaction::intent_payload(
        None,
        None,
        0,
        None,
        Some((SYNTHETIC_PACKAGE, FCM_SERVICE)),
        &[],
        None,
    ))
}

fn bind_args(
    method: &str,
    intent: WireValue,
    connection: Option<BinderId>,
    flags: i64,
) -> Vec<WireValue> {
    let mut args = vec![
        WireValue::Binder(Some(guest_binder(0, 1))),
        WireValue::Binder(None),
        intent,
        WireValue::Str(None),
        WireValue::Binder(connection),
        WireValue::Long(flags),
        WireValue::Str(Some(GMS_PROBE_PACKAGE.to_string())),
    ];
    if method == "bindServiceInstance" {
        args.push(WireValue::Str(None));
    }
    args.push(WireValue::Int(0));
    args
}

fn invoke_bind(
    host: &mut ServiceHost,
    method: &str,
    intent: WireValue,
    connection: Option<BinderId>,
    flags: i64,
) -> i32 {
    let reply = invoke_activity(host, method, &bind_args(method, intent, connection, flags));
    assert_eq!(reply.len(), 1, "{method} answers one int: {reply:?}");
    reply[0].as_int().expect("bind reply int")
}

fn invoke_unbind(host: &mut ServiceHost, connection: BinderId) -> bool {
    let reply = invoke_activity(
        host,
        "unbindService",
        &[WireValue::Binder(Some(connection))],
    );
    assert_eq!(reply.len(), 1, "unbindService answers one bool: {reply:?}");
    reply[0].as_bool().expect("unbind reply bool")
}

#[derive(Debug, PartialEq, Eq)]
struct ConnectedCallback {
    package: String,
    class: String,
    service: BinderId,
    dead: i32,
}

fn decode_connected(delivery: &raydo_services::host::PendingDelivery) -> ConnectedCallback {
    assert_eq!(delivery.interface, "android.app.IServiceConnection");
    assert_eq!(delivery.code, 1);
    assert_eq!(delivery.method, "connected");
    let mut parcel = delivery.data.clone();
    parcel.set_data_position(0);
    parcel
        .enforce_interface("android.app.IServiceConnection")
        .expect("connected interface token");
    assert_eq!(parcel.read_int32().expect("component presence"), 1);
    let package = parcel
        .read_string16()
        .expect("component package")
        .expect("non-null component package");
    let class = parcel
        .read_string16()
        .expect("component class")
        .expect("non-null component class");
    let service = parcel
        .read_strong_binder()
        .expect("service binder")
        .expect("non-null service binder");
    let dead = parcel.read_int32().expect("dead flag");
    assert_eq!(parcel.remaining(), 0, "connected payload has no trailing bytes");
    ConnectedCallback {
        package,
        class,
        service,
        dead,
    }
}

fn take_single_connected(host: &mut ServiceHost, connection: BinderId) -> ConnectedCallback {
    let deliveries = host.take_deliveries();
    assert_eq!(
        deliveries.len(),
        1,
        "expected one connected delivery to {connection:?}: {deliveries:?}"
    );
    let delivery = &deliveries[0];
    assert_eq!(delivery.target, connection);
    decode_connected(delivery)
}

fn host_owned_records(session: &mut SessionModules) -> Vec<BoundService> {
    with_atms(session, |state| {
        state
            .ams
            .host_services
            .services
            .iter()
            .filter(|record| record.host_owned)
            .cloned()
            .collect()
    })
}

fn assert_host_owned_record(
    session: &mut SessionModules,
    node: BinderId,
    connections: &[(u64, bool)],
) -> BoundService {
    let all = with_atms(session, |state| {
        state.ams.host_services.services.clone()
    });
    assert!(
        all.iter().all(|record| record.host_owned),
        "synthetic binding must not create guest service records: {all:?}"
    );
    assert_eq!(all.len(), 1, "one shared host-owned record: {all:?}");
    let record = all[0].clone();
    assert_eq!(record.package, SYNTHETIC_PACKAGE);
    assert_eq!(record.class, FCM_SERVICE);
    assert_eq!(record.token, 0);
    assert_eq!(record.owner_tag, None);
    assert_eq!(record.app_thread, 0);
    assert_eq!(record.bindings.len(), 1);
    let binding = &record.bindings[0];
    assert!(record.created && binding.requested && binding.received);
    assert_eq!(binding.binder, node.0);
    let expected: Vec<ServiceConnection> = connections
        .iter()
        .map(|(binder, auto_create)| ServiceConnection {
            binder: *binder,
            auto_create: *auto_create,
            binding: 0,
            include_capabilities: false,
            waive_priority: false,
        })
        .collect();
    assert_eq!(record.connections, expected);
    record
}

fn assert_zero_guest_work(session: &mut SessionModules) {
    assert!(
        session.host().pending_guest_commands().is_empty(),
        "synthetic binding queued a guest command"
    );
    assert_eq!(session.host().pending_notifications(), 0);
    let spawn = with_atms(session, |state| state.ams.take_spawn_requests());
    assert!(spawn.is_empty(), "synthetic binding requested a spawn: {spawn:?}");
    let (guest_services, pending_binds, pending_receivers, pending_manifest, processes, pending_calls, starts_idle, starts_events, retired) =
        with_atms(session, |state| {
            (
                state.ams.services.keys().cloned().collect::<Vec<_>>(),
                state.ams.pending_binds.len(),
                state.ams.pending_receivers.len(),
                state.ams.pending_manifest_receivers.len(),
                state.processes.len(),
                state.pending_app_thread_calls.len(),
                state.ams.host_services.starts.is_idle(),
                state.ams.host_services.starts.events().len(),
                state.ams.host_services.take_retired_tokens(),
            )
        });
    assert!(guest_services.is_empty(), "guest service records: {guest_services:?}");
    assert_eq!(pending_binds, 0, "pending guest binds");
    assert_eq!(pending_receivers, 0);
    assert_eq!(pending_manifest, 0);
    assert_eq!(processes, 0, "guest process records");
    assert_eq!(pending_calls, 0, "pending app-thread calls");
    assert!(starts_idle, "service start table is not idle");
    assert_eq!(starts_events, 0, "service start events");
    assert!(retired.is_empty(), "retired guest service tokens: {retired:?}");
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
    assert_eq!(
        manifest.profiles,
        &[Profile::Stub, Profile::Scripted, Profile::Microg]
    );
    assert_eq!(
        manifest.system_apps,
        &[SYNTHETIC_PACKAGE, VENDING_PACKAGE]
    );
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
        assert_eq!(report.controls, vec!["status", "set_token", "push"]);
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

    let error = expect_module_rejected(
        session.control(MODULE_ID, "unknown", &json!({"token": secret, "data": secret})),
        "unknown gms control op",
    );
    assert!(error.contains("unknown control op"), "{error}");
    assert!(!error.contains(secret), "error leaked token: {error}");
    assert_eq!(snapshot(session.host_mut()), baseline);

    let push_error = expect_module_rejected(
        session.control(MODULE_ID, "push", &json!({"token": secret, "data": secret})),
        "invalid push args",
    );
    assert!(push_error.contains("push"), "{push_error}");
    assert!(!push_error.contains(secret), "error leaked token: {push_error}");
    assert_eq!(snapshot(session.host_mut()), baseline);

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
    if std::env::var_os("RAYDO_GMS_CHILD").is_none() {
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
        .env("RAYDO_GMS_CHILD", "1")
        .output()
        .expect("spawn the quiet gms child");
    assert!(
        output.status.success(),
        "the gms two-cycle child failed:\n--- stdout ---\n{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
fn implicit_and_explicit_synthetic_binds_deliver_decoded_messenger_callbacks() {
    for host_side in [false, true] {
        let mut session = core_session();
        if host_side {
            session.host_mut().set_host_side_services(true);
        }
        let baseline_dynamic = session.host_mut().dynamic_objects();
        attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
            .expect("attach gms");
        let node = session
            .host_mut()
            .binder_for_descriptor(MESSENGER_DESCRIPTOR)
            .expect("messenger node registered");
        assert_eq!(
            session.host_mut().descriptor_of(node),
            Some(MESSENGER_DESCRIPTOR)
        );
        assert_eq!(
            session
                .host_mut()
                .check_service(MESSENGER_DESCRIPTOR)
                .expect("name lookup"),
            None,
            "messenger node has no ServiceManager name"
        );
        assert_eq!(
            session.host_mut().dynamic_objects(),
            baseline_dynamic + 1
        );

        let implicit_connection = guest_binder(3, 1);
        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                implicit_register_intent(),
                Some(implicit_connection),
                BIND_AUTO_CREATE,
            ),
            1
        );
        let callback = take_single_connected(session.host_mut(), implicit_connection);
        assert_eq!(callback.package, SYNTHETIC_PACKAGE);
        assert_eq!(callback.class, FCM_SERVICE);
        assert_eq!(callback.service, node);
        assert_eq!(callback.dead, 0);
        assert_eq!(session.host_mut().held_refs(implicit_connection), 1);
        assert!(session.host_mut().take_released_binders().is_empty());
        assert_host_owned_record(
            &mut session,
            node,
            &[(implicit_connection.0, true)],
        );
        assert_zero_guest_work(&mut session);

        let explicit_connection = guest_binder(4, 2);
        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                explicit_fcm_intent(),
                Some(explicit_connection),
                0,
            ),
            1
        );
        let callback = take_single_connected(session.host_mut(), explicit_connection);
        assert_eq!(callback.package, SYNTHETIC_PACKAGE);
        assert_eq!(callback.class, FCM_SERVICE);
        assert_eq!(callback.service, node);
        assert_eq!(callback.dead, 0);
        assert_eq!(session.host_mut().held_refs(implicit_connection), 1);
        assert_eq!(session.host_mut().held_refs(explicit_connection), 1);
        assert!(session.host_mut().take_released_binders().is_empty());
        assert_host_owned_record(
            &mut session,
            node,
            &[
                (implicit_connection.0, true),
                (explicit_connection.0, false),
            ],
        );
        assert_zero_guest_work(&mut session);

        assert!(invoke_unbind(session.host_mut(), explicit_connection));
        assert!(session.host_mut().take_deliveries().is_empty());
        assert_eq!(session.host_mut().held_refs(explicit_connection), 0);
        assert_eq!(session.host_mut().held_refs(implicit_connection), 1);
        assert_eq!(
            session.host_mut().take_released_binders(),
            vec![explicit_connection]
        );
        assert_host_owned_record(&mut session, node, &[(implicit_connection.0, true)]);
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);

        assert!(invoke_unbind(session.host_mut(), implicit_connection));
        assert!(session.host_mut().take_deliveries().is_empty());
        assert_eq!(session.host_mut().held_refs(implicit_connection), 0);
        assert_eq!(
            session.host_mut().take_released_binders(),
            vec![implicit_connection]
        );
        assert!(host_owned_records(&mut session).is_empty());
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);
    }
}

#[test]
fn bind_service_instance_and_repeated_binds_preserve_flags_without_double_retention() {
    let mut session = core_session();
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let node = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("messenger node");
    let connection = guest_binder(5, 3);

    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindServiceInstance",
            explicit_fcm_intent(),
            Some(connection),
            0,
        ),
        1
    );
    let callback = take_single_connected(session.host_mut(), connection);
    assert_eq!(callback.service, node);
    assert_eq!(callback.package, SYNTHETIC_PACKAGE);
    assert_eq!(callback.class, FCM_SERVICE);
    assert_eq!(session.host_mut().held_refs(connection), 1);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_host_owned_record(&mut session, node, &[(connection.0, false)]);
    assert_zero_guest_work(&mut session);

    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(connection),
            BIND_AUTO_CREATE,
        ),
        1
    );
    assert!(session.host_mut().take_deliveries().is_empty());
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_eq!(session.host_mut().held_refs(connection), 1);
    assert_host_owned_record(&mut session, node, &[(connection.0, true)]);
    assert_zero_guest_work(&mut session);

    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            explicit_fcm_intent(),
            Some(connection),
            0,
        ),
        1
    );
    assert!(session.host_mut().take_deliveries().is_empty());
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_eq!(session.host_mut().held_refs(connection), 1);
    assert_host_owned_record(&mut session, node, &[(connection.0, true)]);
    assert_zero_guest_work(&mut session);

    assert!(invoke_unbind(session.host_mut(), connection));
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(connection), 0);
    assert_eq!(
        session.host_mut().take_released_binders(),
        vec![connection]
    );
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        Some(node)
    );
    assert_zero_guest_work(&mut session);
}

#[test]
fn two_clients_share_one_record_and_unbind_drops_only_callers_callback_and_ref() {
    let mut session = core_session();
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let node = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("messenger node");
    let c1 = guest_binder(1, 7);
    let c2 = guest_binder(2, 8);

    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(c1),
            BIND_AUTO_CREATE,
        ),
        1
    );
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(c2),
            BIND_AUTO_CREATE,
        ),
        1
    );
    assert_eq!(session.host_mut().held_refs(c1), 1);
    assert_eq!(session.host_mut().held_refs(c2), 1);
    assert_host_owned_record(
        &mut session,
        node,
        &[(c1.0, true), (c2.0, true)],
    );

    assert!(invoke_unbind(session.host_mut(), c1));
    assert_eq!(session.host_mut().held_refs(c1), 0);
    assert_eq!(session.host_mut().held_refs(c2), 1);
    assert_eq!(session.host_mut().take_released_binders(), vec![c1]);
    let callback = take_single_connected(session.host_mut(), c2);
    assert_eq!(callback.package, SYNTHETIC_PACKAGE);
    assert_eq!(callback.class, FCM_SERVICE);
    assert_eq!(callback.service, node);
    assert_eq!(callback.dead, 0);
    assert_host_owned_record(&mut session, node, &[(c2.0, true)]);
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        Some(node)
    );
    assert_zero_guest_work(&mut session);

    let unknown = guest_binder(9, 9);
    assert!(!invoke_unbind(session.host_mut(), unknown));
    assert!(session.host_mut().take_deliveries().is_empty());
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_host_owned_record(&mut session, node, &[(c2.0, true)]);

    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            explicit_fcm_intent(),
            Some(c1),
            BIND_AUTO_CREATE,
        ),
        1
    );
    let callback = take_single_connected(session.host_mut(), c1);
    assert_eq!(callback.package, SYNTHETIC_PACKAGE);
    assert_eq!(callback.class, FCM_SERVICE);
    assert_eq!(callback.service, node);
    assert_eq!(callback.dead, 0);
    assert_eq!(session.host_mut().held_refs(c1), 1);
    assert_eq!(session.host_mut().held_refs(c2), 1);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_host_owned_record(
        &mut session,
        node,
        &[(c2.0, true), (c1.0, true)],
    );

    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(c2),
            BIND_AUTO_CREATE,
        ),
        1
    );
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(c2), 1);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_host_owned_record(
        &mut session,
        node,
        &[(c2.0, true), (c1.0, true)],
    );
    assert_zero_guest_work(&mut session);

    assert!(invoke_unbind(session.host_mut(), c2));
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(c2), 0);
    assert_eq!(session.host_mut().take_released_binders(), vec![c2]);
    assert_host_owned_record(&mut session, node, &[(c1.0, true)]);

    assert!(invoke_unbind(session.host_mut(), c1));
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(c1), 0);
    assert_eq!(session.host_mut().take_released_binders(), vec![c1]);
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        Some(node)
    );
    assert_zero_guest_work(&mut session);
}

#[test]
fn client_death_cleans_only_dead_clients_callbacks_and_refs() {
    for host_side in [false, true] {
        let mut session = core_session();
        attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
            .expect("attach gms");
        if host_side {
            session.host_mut().set_host_side_services(true);
        }
        let node = session
            .host_mut()
            .binder_for_descriptor(MESSENGER_DESCRIPTOR)
            .expect("messenger node");
        let tag_a = 5;
        let tag_b = 6;
        let c_a = guest_binder(tag_a, 10);
        let c_b = guest_binder(tag_b, 11);

        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                implicit_register_intent(),
                Some(c_a),
                BIND_AUTO_CREATE,
            ),
            1
        );
        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                explicit_fcm_intent(),
                Some(c_b),
                BIND_AUTO_CREATE,
            ),
            1
        );
        assert_eq!(session.host_mut().held_refs(c_a), 1);
        assert_eq!(session.host_mut().held_refs(c_b), 1);
        assert_host_owned_record(
            &mut session,
            node,
            &[(c_a.0, true), (c_b.0, true)],
        );

        session.host_mut().service_process_died(tag_a);
        assert_eq!(session.host_mut().held_refs(c_a), 0);
        assert_eq!(session.host_mut().held_refs(c_b), 1);
        assert_eq!(session.host_mut().take_released_binders(), vec![c_a]);
        let callback = take_single_connected(session.host_mut(), c_b);
        assert_eq!(callback.package, SYNTHETIC_PACKAGE);
        assert_eq!(callback.class, FCM_SERVICE);
        assert_eq!(callback.service, node);
        assert_eq!(callback.dead, 0);
        assert_host_owned_record(&mut session, node, &[(c_b.0, true)]);
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);

        let c_a2 = guest_binder(tag_a, 12);
        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                implicit_register_intent(),
                Some(c_a2),
                BIND_AUTO_CREATE,
            ),
            1
        );
        let callback = take_single_connected(session.host_mut(), c_a2);
        assert_eq!(callback.service, node);
        assert_eq!(session.host_mut().held_refs(c_a2), 1);
        assert_eq!(session.host_mut().held_refs(c_b), 1);
        assert_host_owned_record(
            &mut session,
            node,
            &[(c_b.0, true), (c_a2.0, true)],
        );

        session.host_mut().service_process_died(tag_b);
        assert_eq!(session.host_mut().held_refs(c_b), 0);
        assert_eq!(session.host_mut().held_refs(c_a2), 1);
        assert_eq!(session.host_mut().take_released_binders(), vec![c_b]);
        assert!(session.host_mut().take_deliveries().is_empty());
        assert_host_owned_record(&mut session, node, &[(c_a2.0, true)]);
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);

        assert!(invoke_unbind(session.host_mut(), c_a2));
        assert!(session.host_mut().take_deliveries().is_empty());
        assert_eq!(session.host_mut().held_refs(c_a2), 0);
        assert_eq!(session.host_mut().take_released_binders(), vec![c_a2]);
        assert!(host_owned_records(&mut session).is_empty());
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);
    }
}

#[test]
fn null_connection_and_absent_messenger_node_are_rejected_without_side_effects() {
    let mut session = core_session();
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let node = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("messenger node");

    let activity = activity_binder(session.host_mut());
    let error = session
        .host_mut()
        .invoke(
            activity,
            AM_DESCRIPTOR,
            "bindService",
            &bind_args(
                "bindService",
                implicit_register_intent(),
                None,
                BIND_AUTO_CREATE,
            ),
        )
        .expect_err("null connection is rejected");
    assert!(
        matches!(error, ServiceError::BadRequest { .. }),
        "unexpected error: {error:?}"
    );
    assert!(
        error.to_string().contains("null IServiceConnection"),
        "{error}"
    );
    assert!(session.host_mut().take_deliveries().is_empty());
    assert!(session.host_mut().take_released_binders().is_empty());
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        Some(node)
    );
    assert_zero_guest_work(&mut session);

    assert!(session.host_mut().drop_dynamic_node(node));
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        None
    );
    let connection = guest_binder(3, 4);
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(connection),
            BIND_AUTO_CREATE,
        ),
        0
    );
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(connection), 0);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert!(host_owned_records(&mut session).is_empty());
    assert_zero_guest_work(&mut session);
}

#[test]
fn bind_matches_only_live_synthetic_uid_and_exact_register_service() {
    {
        let mut session = core_session();
        attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
            .expect("attach gms");
        let node = session
            .host_mut()
            .binder_for_descriptor(MESSENGER_DESCRIPTOR)
            .expect("messenger node");
        with_atms(&mut session, |state| {
            state
                .ams
                .manifests
                .synthetic_packages
                .remove(SYNTHETIC_PACKAGE);
        });
        let connection = guest_binder(1, 1);
        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                implicit_register_intent(),
                Some(connection),
                BIND_AUTO_CREATE,
            ),
            0
        );
        assert!(session.host_mut().take_deliveries().is_empty());
        assert_eq!(session.host_mut().held_refs(connection), 0);
        assert!(session.host_mut().take_released_binders().is_empty());
        assert!(host_owned_records(&mut session).is_empty());
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);
    }

    {
        let mut session = core_session();
        attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
            .expect("attach gms");
        let node = session
            .host_mut()
            .binder_for_descriptor(MESSENGER_DESCRIPTOR)
            .expect("messenger node");
        with_pms(&mut session, |state| {
            let record = state
                .packages
                .iter_mut()
                .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
                .expect("synthetic package record");
            record.app.uid += 1;
        });
        let connection = guest_binder(1, 2);
        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                explicit_fcm_intent(),
                Some(connection),
                BIND_AUTO_CREATE,
            ),
            0
        );
        assert!(session.host_mut().take_deliveries().is_empty());
        assert_eq!(session.host_mut().held_refs(connection), 0);
        assert!(session.host_mut().take_released_binders().is_empty());
        assert!(host_owned_records(&mut session).is_empty());
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);
    }

    {
        let mut session = core_session();
        attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
            .expect("attach gms");
        let node = session
            .host_mut()
            .binder_for_descriptor(MESSENGER_DESCRIPTOR)
            .expect("messenger node");
        with_atms(&mut session, |state| {
            let record = state
                .ams
                .manifests
                .packages
                .iter_mut()
                .find(|record| record.package == SYNTHETIC_PACKAGE)
                .expect("synthetic manifest");
            record.services[0].filters.clear();
        });
        let connection = guest_binder(1, 3);
        assert_eq!(
            invoke_bind(
                session.host_mut(),
                "bindService",
                explicit_fcm_intent(),
                Some(connection),
                BIND_AUTO_CREATE,
            ),
            0
        );
        assert!(session.host_mut().take_deliveries().is_empty());
        assert_eq!(session.host_mut().held_refs(connection), 0);
        assert!(session.host_mut().take_released_binders().is_empty());
        assert!(host_owned_records(&mut session).is_empty());
        assert_eq!(
            session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
            Some(node)
        );
        assert_zero_guest_work(&mut session);
    }
}

#[test]
fn unrelated_service_keeps_the_normal_bind_path() {
    let mut session = core_session();
    let apk = fixture(GMS_PROBE_APK);
    let manifest = raydo_apk::Apk::open(&apk)
        .expect("open gms-probe.apk")
        .manifest()
        .expect("parse gms-probe manifest");
    session
        .host_mut()
        .install_package_from_apk_as(&apk, Some("/data/app/gms-probe.apk"))
        .expect("install gms-probe primary");
    with_atms(&mut session, |state| {
        state.ams.manifests.add_manifest(&manifest, FIXTURE_UID);
    });
    warm_activity(&mut session);
    assert!(session.host_mut().take_deliveries().is_empty());
    assert!(session.host_mut().take_released_binders().is_empty());
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let node = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("messenger node");
    let connection = guest_binder(1, 1);
    let intent = WireValue::NamedParcelable(raydo_services::client_transaction::intent_payload(
        Some(GMS_PROBE_ECHO_ACTION),
        None,
        0,
        Some(GMS_PROBE_PACKAGE),
        None,
        &[],
        None,
    ));
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            intent,
            Some(connection),
            BIND_AUTO_CREATE,
        ),
        1
    );
    assert!(
        session.host_mut().take_deliveries().is_empty(),
        "normal bind must not receive a host-owned callback"
    );
    assert_eq!(session.host_mut().held_refs(connection), 0);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        Some(node)
    );
    let spawn = with_atms(&mut session, |state| state.ams.take_spawn_requests());
    assert!(
        spawn
            .iter()
            .all(|request| request.package == GMS_PROBE_PACKAGE),
        "unexpected synthetic spawn: {spawn:?}"
    );
    assert_eq!(spawn.len(), 1);
    let (services, pending) = with_atms(&mut session, |state| {
        (
            state.ams.services.keys().cloned().collect::<Vec<_>>(),
            state.ams.pending_binds.clone(),
        )
    });
    assert_eq!(
        services,
        vec![format!("{GMS_PROBE_PACKAGE}/{GMS_PROBE_ECHO}")]
    );
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].package, GMS_PROBE_PACKAGE);
    assert_eq!(pending[0].class, GMS_PROBE_ECHO);
    assert_eq!(pending[0].connection, connection.0);
}

#[test]
fn detach_before_drain_clears_callbacks_refs_and_reattach_installs_a_new_node() {
    let mut session = core_session();
    warm_activity(&mut session);
    let baseline = snapshot(session.host_mut());
    let baseline_dynamic = session.host_mut().dynamic_objects();
    assert!(session.host_mut().take_deliveries().is_empty());
    assert!(session.host_mut().take_released_binders().is_empty());

    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let node1 = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("first messenger node");
    assert_eq!(session.host_mut().dynamic_objects(), baseline_dynamic + 1);
    let c1 = guest_binder(1, 1);
    let c2 = guest_binder(2, 2);
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(c1),
            BIND_AUTO_CREATE,
        ),
        1
    );
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            explicit_fcm_intent(),
            Some(c2),
            0,
        ),
        1
    );
    assert_eq!(session.host_mut().held_refs(c1), 1);
    assert_eq!(session.host_mut().held_refs(c2), 1);
    assert_host_owned_record(&mut session, node1, &[(c1.0, true), (c2.0, false)]);

    session.detach_live(MODULE_ID).expect("detach gms before drain");
    let deliveries = session.host_mut().take_deliveries();
    assert!(
        deliveries.is_empty(),
        "queued callbacks must not survive detach: {deliveries:?}"
    );
    assert_eq!(session.host_mut().held_refs(c1), 0);
    assert_eq!(session.host_mut().held_refs(c2), 0);
    assert_eq!(
        session.host_mut().take_released_binders(),
        vec![c1, c2]
    );
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        None
    );
    assert_eq!(session.host_mut().descriptor_of(node1), None);
    assert_zero_guest_work(&mut session);
    assert_eq!(snapshot(session.host_mut()), baseline);

    attach_gms(&mut session, Profile::Stub, &ModuleConfig::default())
        .expect("reattach gms");
    let node2 = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("reattached messenger node");
    assert_eq!(
        session.host_mut().descriptor_of(node2),
        Some(MESSENGER_DESCRIPTOR)
    );
    assert_eq!(session.host_mut().dynamic_objects(), baseline_dynamic + 1);
    let c3 = guest_binder(3, 3);
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(c3),
            BIND_AUTO_CREATE,
        ),
        1
    );
    let callback = take_single_connected(session.host_mut(), c3);
    assert_eq!(callback.package, SYNTHETIC_PACKAGE);
    assert_eq!(callback.class, FCM_SERVICE);
    assert_eq!(callback.service, node2);
    assert_eq!(callback.dead, 0);
    assert_eq!(session.host_mut().held_refs(c3), 1);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_host_owned_record(&mut session, node2, &[(c3.0, true)]);
    assert_zero_guest_work(&mut session);

    session.detach_live(MODULE_ID).expect("detach gms again");
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(c3), 0);
    assert_eq!(session.host_mut().take_released_binders(), vec![c3]);
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        None
    );
    assert_eq!(session.host_mut().descriptor_of(node2), None);
    assert_zero_guest_work(&mut session);
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn failed_reattach_clears_host_owned_records_callbacks_refs_and_node() {
    let mut session = core_session();
    warm_activity(&mut session);
    let baseline_dynamic = session.host_mut().dynamic_objects();
    assert!(session.host_mut().take_deliveries().is_empty());
    assert!(session.host_mut().take_released_binders().is_empty());
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("attach gms");
    let node = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("messenger node");
    let connection = guest_binder(1, 1);
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            implicit_register_intent(),
            Some(connection),
            BIND_AUTO_CREATE,
        ),
        1
    );
    assert_eq!(session.host_mut().held_refs(connection), 1);
    assert_host_owned_record(&mut session, node, &[(connection.0, true)]);

    with_pms(&mut session, |state| {
        let record = crafted_record("dev.acos.fixtures.collision", 10194);
        state.packages.push(record);
        state
            .uid_packages
            .push((10194, "dev.acos.fixtures.collision".to_string()));
    });
    let error = expect_module_rejected(
        attach_gms(&mut session, Profile::Scripted, &module_config(&json!({}))),
        "failed reattach",
    );
    assert!(!error.is_empty());
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    let deliveries = session.host_mut().take_deliveries();
    assert!(
        deliveries.is_empty(),
        "failed attach must drop queued callbacks: {deliveries:?}"
    );
    assert_eq!(session.host_mut().held_refs(connection), 0);
    assert_eq!(
        session.host_mut().take_released_binders(),
        vec![connection]
    );
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        None
    );
    assert_eq!(session.host_mut().descriptor_of(node), None);
    assert_eq!(session.host_mut().dynamic_objects(), baseline_dynamic);
    assert_zero_guest_work(&mut session);

    with_pms(&mut session, |state| {
        assert!(state.remove_package("dev.acos.fixtures.collision"));
    });
    attach_gms(&mut session, Profile::Scripted, &module_config(&json!({})))
        .expect("reattach after collision removed");
    let node2 = session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("new messenger node");
    assert_eq!(
        session.host_mut().descriptor_of(node2),
        Some(MESSENGER_DESCRIPTOR)
    );
    assert_eq!(
        invoke_bind(
            session.host_mut(),
            "bindService",
            explicit_fcm_intent(),
            Some(connection),
            BIND_AUTO_CREATE,
        ),
        1
    );
    let callback = take_single_connected(session.host_mut(), connection);
    assert_eq!(callback.service, node2);
    assert_eq!(callback.package, SYNTHETIC_PACKAGE);
    assert_eq!(callback.class, FCM_SERVICE);
    assert_eq!(callback.dead, 0);
    assert_eq!(session.host_mut().held_refs(connection), 1);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_host_owned_record(&mut session, node2, &[(connection.0, true)]);
    assert_zero_guest_work(&mut session);

    session.detach_live(MODULE_ID).expect("detach after reattach");
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(connection), 0);
    assert_eq!(
        session.host_mut().take_released_binders(),
        vec![connection]
    );
    assert!(host_owned_records(&mut session).is_empty());
    assert_eq!(
        session.host_mut().binder_for_descriptor(MESSENGER_DESCRIPTOR),
        None
    );
    assert_eq!(session.host_mut().dynamic_objects(), baseline_dynamic);
    assert_zero_guest_work(&mut session);
}

const MESSENGER_SEND: u32 = IMESSENGER_SEND;

fn messenger_node(session: &mut SessionModules) -> BinderId {
    session
        .host_mut()
        .binder_for_descriptor(MESSENGER_DESCRIPTOR)
        .expect("messenger node registered")
}

fn plain_request() -> Bundle {
    let mut request = Bundle::new();
    request.put("scope", WireValue::Str(Some("GCM".to_string())));
    request.put("sender", WireValue::Str(Some("probe".to_string())));
    request
}

fn request_with(key: &str, value: WireValue) -> Bundle {
    let mut request = plain_request();
    request.put(key, value);
    request
}

fn envelope_with_one_way(one_way: bool, package: &str, request: Bundle) -> Bundle {
    let mut envelope = Bundle::new();
    envelope.put("oneWay", WireValue::Bool(one_way));
    envelope.put("pkg", WireValue::Str(Some(package.to_string())));
    envelope.put("data", WireValue::Bundle(Some(request)));
    envelope
}

fn token_envelope(package: &str, request: Bundle) -> Bundle {
    envelope_with_one_way(false, package, request)
}

fn write_reply_to_and_uid(data: &mut Parcel, reply_to: Option<BinderId>, sending_uid: i32) {
    match reply_to {
        Some(id) => data.write_strong_binder(id),
        None => {
            data.write_strong_binder(BinderId(0));
            data.write_int32(0);
        }
    }
    data.write_int32(sending_uid);
    data.write_int32(0);
}

fn message_parcel_parts(
    token: &str,
    presence: i32,
    what: i32,
    arg1: i32,
    obj_presence: i32,
    envelope: Option<&Bundle>,
    tail: impl FnOnce(&mut Parcel),
) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(token).expect("interface token");
    data.write_int32(presence);
    data.write_int32(what);
    data.write_int32(arg1);
    data.write_int32(7);
    data.write_int32(obj_presence);
    data.write_int64(1234);
    parcelable::write_bundle(&mut data, envelope).expect("message bundle");
    tail(&mut data);
    data.set_wire_null_stability(true);
    data.set_data_position(0);
    data
}

fn message_parcel(
    what: i32,
    arg1: i32,
    envelope: &Bundle,
    reply_to: Option<BinderId>,
    sending_uid: i32,
) -> Parcel {
    message_parcel_parts(
        MESSENGER_DESCRIPTOR,
        1,
        what,
        arg1,
        0,
        Some(envelope),
        |data| write_reply_to_and_uid(data, reply_to, sending_uid),
    )
}

fn transact_messenger(
    host: &mut ServiceHost,
    caller_uid: u32,
    node: BinderId,
    code: u32,
    data: &mut Parcel,
) -> Result<(), ServiceError> {
    raydo_parcel::push_calling_identity(caller_uid, 4242);
    let mut reply = Parcel::new();
    let result = host.transact(node, code, data, &mut reply, 1);
    raydo_parcel::registry::pop_calling_identity();
    result
}

#[derive(Debug, PartialEq)]
struct DecodedReply {
    what: i32,
    arg1: i32,
    arg2: i32,
    when: i64,
    bundle: Bundle,
    size: usize,
}

fn decode_reply(parcel: &Parcel) -> DecodedReply {
    let mut p = parcel.clone();
    p.set_data_position(0);
    p.enforce_interface(MESSENGER_DESCRIPTOR)
        .expect("reply interface token");
    assert_eq!(p.read_int32().expect("message presence"), 1);
    let what = p.read_int32().expect("what");
    let arg1 = p.read_int32().expect("arg1");
    let arg2 = p.read_int32().expect("arg2");
    assert_eq!(p.read_int32().expect("obj presence"), 0);
    let when = p.read_int64().expect("when");
    let bundle = parcelable::read_bundle(&mut p)
        .expect("reply bundle")
        .expect("non-null reply bundle");
    assert!(
        p.read_strong_binder().expect("replyTo null").is_none(),
        "replyTo must be a null strong binder"
    );
    assert_eq!(p.read_int32().expect("sendingUid"), 0);
    assert_eq!(p.read_int32().expect("workSourceUid"), 0);
    assert_eq!(p.remaining(), 0, "reply image ends after workSourceUid");
    DecodedReply {
        what,
        arg1,
        arg2,
        when,
        bundle,
        size: parcel.data_size(),
    }
}

fn take_deliveries_decoded(host: &mut ServiceHost) -> Vec<(BinderId, DecodedReply)> {
    host.take_deliveries()
        .into_iter()
        .map(|delivery| {
            assert_eq!(delivery.interface, MESSENGER_DESCRIPTOR);
            assert_eq!(delivery.code, IMESSENGER_SEND);
            assert_eq!(delivery.method, "send");
            (delivery.target, decode_reply(&delivery.data))
        })
        .collect()
}

fn send_parcel_as(
    host: &mut ServiceHost,
    caller_uid: u32,
    node: BinderId,
    data: &mut Parcel,
) -> Result<(), ServiceError> {
    transact_messenger(host, caller_uid, node, MESSENGER_SEND, data)
}

fn reply_data(reply: &DecodedReply) -> &Bundle {
    assert_eq!(reply.bundle.entries.len(), 1, "reply has one data key");
    match reply.bundle.get("data") {
        Some(WireValue::Bundle(Some(data))) => data,
        other => panic!("reply data bundle missing: {other:?}"),
    }
}

fn reply_token(reply: &DecodedReply) -> &str {
    let data = reply_data(reply);
    assert_eq!(data.entries.len(), 1, "token reply has one entry");
    match data.get("registration_id") {
        Some(WireValue::Str(Some(token))) => token,
        other => panic!("registration_id missing: {other:?}"),
    }
}

fn reply_error(reply: &DecodedReply) -> &str {
    let data = reply_data(reply);
    assert_eq!(data.entries.len(), 1, "error reply has one entry");
    match data.get("error") {
        Some(WireValue::Str(Some(error))) => error,
        other => panic!("error missing: {other:?}"),
    }
}

fn assert_unsupported(reply: &DecodedReply) {
    assert_eq!(reply.bundle.entries.len(), 1, "unsupported reply has one key");
    assert_eq!(
        reply.bundle.get("unsupported"),
        Some(&WireValue::Bool(true))
    );
}

fn request_token_reply(
    session: &mut SessionModules,
    package: &str,
    caller_uid: u32,
    arg1: i32,
    reply_to: BinderId,
) -> DecodedReply {
    let node = messenger_node(session);
    let mut data = message_parcel(
        WHAT_TOKEN_REQUEST,
        arg1,
        &token_envelope(package, plain_request()),
        Some(reply_to),
        0,
    );
    send_parcel_as(session.host_mut(), caller_uid, node, &mut data).expect("send accepted");
    let mut deliveries = take_deliveries_decoded(session.host_mut());
    assert_eq!(deliveries.len(), 1, "expected one reply delivery");
    let (target, reply) = deliveries.remove(0);
    assert_eq!(target, reply_to);
    reply
}

#[test]
fn scripted_token_reply_round_trips_nested_data_with_exact_image_bytes() {
    let mut session = core_session();
    let token = "tok-123";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": token}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let reply_to = guest_binder(10, 1);
    let mut data = message_parcel(
        WHAT_TOKEN_REQUEST,
        101,
        &token_envelope(PRIMARY_PACKAGE, plain_request()),
        Some(reply_to),
        0,
    );
    send_parcel_as(
        session.host_mut(),
        FIXTURE_UID as u32,
        node,
        &mut data,
    )
    .expect("send accepted");
    let mut deliveries = take_deliveries_decoded(session.host_mut());
    assert_eq!(deliveries.len(), 1);
    let (target, reply) = deliveries.remove(0);
    assert_eq!(target, reply_to);
    assert_eq!(reply.what, WHAT_TOKEN_REQUEST);
    assert_eq!(reply.arg1, 101);
    assert_eq!(reply.arg2, 0);
    assert_eq!(reply.when, 0);
    assert_eq!(reply.size, 224, "exact API 34 Message reply byte count");
    assert_eq!(reply_token(&reply), token);
    let inner = reply_data(&reply);
    assert_eq!(inner.entries.len(), 1);
    assert_eq!(
        inner.get("registration_id"),
        Some(&WireValue::Str(Some(token.to_string())))
    );
    assert_eq!(session.host_mut().held_refs(reply_to), 0);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert!(session.host_mut().take_deliveries().is_empty());
}

#[test]
fn distinct_request_ids_and_targets_echo_what_and_arg1_once() {
    let mut session = core_session();
    let token = "distinct-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": token}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let first_target = guest_binder(11, 1);
    let second_target = guest_binder(11, 2);
    for (arg1, target) in [(101, first_target), (202, second_target)] {
        let mut data = message_parcel(
            WHAT_TOKEN_REQUEST,
            arg1,
            &token_envelope(PRIMARY_PACKAGE, plain_request()),
            Some(target),
            0,
        );
        send_parcel_as(session.host_mut(), FIXTURE_UID as u32, node, &mut data)
            .expect("send accepted");
    }
    let deliveries = take_deliveries_decoded(session.host_mut());
    assert_eq!(deliveries.len(), 2);
    assert_eq!(deliveries[0].0, first_target);
    assert_eq!(deliveries[0].1.what, WHAT_TOKEN_REQUEST);
    assert_eq!(deliveries[0].1.arg1, 101);
    assert_eq!(reply_token(&deliveries[0].1), token);
    assert_eq!(deliveries[1].0, second_target);
    assert_eq!(deliveries[1].1.what, WHAT_TOKEN_REQUEST);
    assert_eq!(deliveries[1].1.arg1, 202);
    assert_eq!(reply_token(&deliveries[1].1), token);
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(first_target), 0);
    assert_eq!(session.host_mut().held_refs(second_target), 0);
    assert!(session.host_mut().take_released_binders().is_empty());

    let third_target = guest_binder(11, 3);
    let reply = request_token_reply(
        &mut session,
        PRIMARY_PACKAGE,
        FIXTURE_UID as u32,
        303,
        third_target,
    );
    assert_eq!(reply.arg1, 303);
    assert_eq!(reply_token(&reply), token);
    assert!(session.host_mut().take_deliveries().is_empty());
}

#[test]
fn scripted_reply_uses_service_not_available_for_no_token_delete_topic_and_topic_scope() {
    let mut session = core_session();
    attach_gms_json(&mut session, Profile::Scripted, &json!({"fcm": {}})).expect("attach gms");
    let no_token = request_token_reply(
        &mut session,
        PRIMARY_PACKAGE,
        FIXTURE_UID as u32,
        111,
        guest_binder(12, 1),
    );
    assert_eq!(no_token.what, WHAT_TOKEN_REQUEST);
    assert_eq!(no_token.arg1, 111);
    assert_eq!(reply_error(&no_token), ERROR_SERVICE_NOT_AVAILABLE);
    assert!(!format!("{:?}", no_token.bundle).contains("registration_id"));

    let mut token_session = core_session();
    let secret = "topic-secret-token";
    attach_gms_json(
        &mut token_session,
        Profile::Scripted,
        &json!({"fcm": {"token": secret}}),
    )
    .expect("attach gms with token");
    let cases = [
        ("delete", request_with("delete", WireValue::Int(1))),
        (
            "gcm.topic",
            request_with(
                "gcm.topic",
                WireValue::Str(Some("/topics/news".to_string())),
            ),
        ),
        (
            "topic scope",
            request_with(
                "scope",
                WireValue::Str(Some("/topics/news".to_string())),
            ),
        ),
    ];
    for (index, (label, request)) in cases.into_iter().enumerate() {
        let node = messenger_node(&mut token_session);
        let reply_to = guest_binder(12, 10 + index as u32);
        let arg1 = 120 + index as i32;
        let mut data = message_parcel(
            WHAT_TOKEN_REQUEST,
            arg1,
            &token_envelope(PRIMARY_PACKAGE, request),
            Some(reply_to),
            0,
        );
        send_parcel_as(
            token_session.host_mut(),
            FIXTURE_UID as u32,
            node,
            &mut data,
        )
        .unwrap_or_else(|error| panic!("{label}: {error}"));
        let mut deliveries = take_deliveries_decoded(token_session.host_mut());
        assert_eq!(deliveries.len(), 1, "{label}: one reply");
        let (target, reply) = deliveries.remove(0);
        assert_eq!(target, reply_to, "{label}");
        assert_eq!(reply.what, WHAT_TOKEN_REQUEST, "{label}");
        assert_eq!(reply.arg1, arg1, "{label}");
        assert_eq!(reply_error(&reply), ERROR_SERVICE_NOT_AVAILABLE, "{label}");
        assert_eq!(reply_data(&reply).entries.len(), 1, "{label}");
        assert!(
            !format!("{:?}", reply.bundle).contains(secret),
            "{label}: error reply leaked token"
        );
        assert!(!format!("{:?}", reply).contains(secret), "{label}: leaked token");
        assert_eq!(token_session.host_mut().held_refs(reply_to), 0, "{label}");
        assert!(
            token_session.host_mut().take_released_binders().is_empty(),
            "{label}"
        );
    }
}

#[test]
fn unsupported_rpcs_and_stub_requests_return_top_level_unsupported() {
    let mut scripted = core_session();
    let secret = "unsupported-secret-token";
    attach_gms_json(
        &mut scripted,
        Profile::Scripted,
        &json!({"fcm": {"token": secret}}),
    )
    .expect("attach scripted gms");
    for (what, arg1, one_way) in [(3, 201, true), (4, 202, false), (5, 203, true), (99, 204, false)] {
        let node = messenger_node(&mut scripted);
        let reply_to = guest_binder(13, arg1 as u32);
        let envelope = envelope_with_one_way(one_way, PRIMARY_PACKAGE, plain_request());
        let mut data = message_parcel(what, arg1, &envelope, Some(reply_to), 0);
        send_parcel_as(
            scripted.host_mut(),
            FIXTURE_UID as u32,
            node,
            &mut data,
        )
        .expect("unsupported rpc accepted");
        let mut deliveries = take_deliveries_decoded(scripted.host_mut());
        assert_eq!(deliveries.len(), 1);
        let (target, reply) = deliveries.remove(0);
        assert_eq!(target, reply_to);
        assert_eq!(reply.what, what, "reply preserves request what");
        assert_eq!(reply.arg1, arg1, "reply echoes arg1");
        assert_unsupported(&reply);
        assert!(!format!("{:?}", reply.bundle).contains(secret));
        assert!(scripted.host_mut().take_deliveries().is_empty());
    }

    let mut stub = core_session();
    let stub_secret = "stub-secret-token";
    attach_gms_json(
        &mut stub,
        Profile::Stub,
        &json!({"fcm": {"token": stub_secret}}),
    )
    .expect("attach stub gms");
    for (what, arg1, one_way) in [(1, 301, false), (2, 302, true)] {
        let node = messenger_node(&mut stub);
        let reply_to = guest_binder(14, arg1 as u32);
        let envelope = envelope_with_one_way(one_way, PRIMARY_PACKAGE, plain_request());
        let mut data = message_parcel(what, arg1, &envelope, Some(reply_to), 0);
        send_parcel_as(stub.host_mut(), FIXTURE_UID as u32, node, &mut data)
            .expect("stub request accepted");
        let mut deliveries = take_deliveries_decoded(stub.host_mut());
        assert_eq!(deliveries.len(), 1);
        let (target, reply) = deliveries.remove(0);
        assert_eq!(target, reply_to);
        assert_eq!(reply.what, what);
        assert_eq!(reply.arg1, arg1);
        assert_unsupported(&reply);
        assert!(!format!("{:?}", reply.bundle).contains(stub_secret));
        assert!(stub.host_mut().take_deliveries().is_empty());
    }
}

#[test]
fn set_token_validates_args_updates_scripted_token_and_rejects_stub_without_mutation() {
    let mut session = core_session();
    let baseline = snapshot(session.host_mut());
    let first = "first-set-token";
    let second = "second-set-token";
    let secret = "rejected-secret-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": first}}),
    )
    .expect("attach gms");
    let before_control = snapshot(session.host_mut());
    let status = session
        .control(MODULE_ID, "set_token", &json!({"token": second}))
        .expect("set_token accepted");
    assert_eq!(status, expected_status(Profile::Scripted, true));
    assert!(!status.to_string().contains(first));
    assert!(!status.to_string().contains(second));
    assert_eq!(snapshot(session.host_mut()), before_control);
    let after_update = request_token_reply(
        &mut session,
        PRIMARY_PACKAGE,
        FIXTURE_UID as u32,
        101,
        guest_binder(15, 1),
    );
    assert_eq!(after_update.arg1, 101);
    assert_eq!(reply_token(&after_update), second);

    let oversized = "x".repeat(MAX_TOKEN_BYTES + 1);
    let invalid = [
        (json!(null), "object"),
        (json!("text"), "object"),
        (json!({}), "requires"),
        (json!({"token": ""}), "empty"),
        (json!({"token": secret, "extra": 1}), "unknown"),
        (json!({"token": 7}), "string"),
        (json!({"token": true}), "string"),
        (json!({"token": null}), "string"),
        (json!({"token": {"nested": secret}}), "string"),
        (json!({"token": oversized}), "4096"),
    ];
    for (args, needle) in invalid {
        let error = expect_module_rejected(
            session.control(MODULE_ID, "set_token", &args),
            "invalid set_token args",
        );
        assert!(error.contains(needle), "{args:?}: {error}");
        for forbidden in [first, second, secret, oversized.as_str()] {
            assert!(
                !error.contains(forbidden),
                "set_token error leaked token: {error}"
            );
        }
    }
    assert_eq!(snapshot(session.host_mut()), before_control);
    let still_second = request_token_reply(
        &mut session,
        PRIMARY_PACKAGE,
        FIXTURE_UID as u32,
        102,
        guest_binder(15, 2),
    );
    assert_eq!(still_second.arg1, 102);
    assert_eq!(reply_token(&still_second), second);

    session.detach_live(MODULE_ID).expect("detach gms");
    assert_eq!(snapshot(session.host_mut()), baseline);
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": first}}),
    )
    .expect("reattach gms");
    let reattached = request_token_reply(
        &mut session,
        PRIMARY_PACKAGE,
        FIXTURE_UID as u32,
        103,
        guest_binder(15, 3),
    );
    assert_eq!(reattached.arg1, 103);
    assert_eq!(reply_token(&reattached), first);

    session.detach_live(MODULE_ID).expect("detach gms before off check");
    assert_eq!(snapshot(session.host_mut()), baseline);
    let error = expect_module_rejected(
        session.control(MODULE_ID, "set_token", &json!({"token": secret})),
        "off module refuses set_token",
    );
    assert!(error.contains("off"));
    assert!(!error.contains(secret));

    attach_gms_json(&mut session, Profile::Stub, &json!({})).expect("attach stub");
    let stub_status = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("stub status");
    assert_eq!(stub_status, expected_status(Profile::Stub, false));
    let error = expect_module_rejected(
        session.control(MODULE_ID, "set_token", &json!({"token": secret})),
        "stub refuses set_token",
    );
    assert!(error.contains("stub"));
    assert!(!error.contains(secret));
    assert_eq!(
        session
            .control(MODULE_ID, "status", &JsonValue::Null)
            .expect("stub status after refusal"),
        stub_status
    );
    session.detach_live(MODULE_ID).expect("detach stub");
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn sender_mismatch_and_spoofed_identities_are_dropped_but_caller_package_is_accepted() {
    let mut session = core_session();
    let token = "caller-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": token}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let synthetic = synthetic_uid(&mut session);
    let before = snapshot(session.host_mut());
    let drops: Vec<(&str, BinderId, &str, u32, Option<&str>, i32)> = vec![
        (
            "wrong package for primary caller",
            guest_binder(20, 1),
            SYNTHETIC_PACKAGE,
            FIXTURE_UID as u32,
            None,
            0,
        ),
        (
            "wrong package for synthetic caller",
            guest_binder(20, 2),
            PRIMARY_PACKAGE,
            synthetic as u32,
            None,
            0,
        ),
        (
            "unknown caller uid",
            guest_binder(20, 3),
            PRIMARY_PACKAGE,
            424_242,
            None,
            0,
        ),
        (
            "forged message sendingUid",
            guest_binder(20, 4),
            PRIMARY_PACKAGE,
            synthetic as u32,
            None,
            FIXTURE_UID,
        ),
        (
            "forged bundle identity",
            guest_binder(20, 5),
            PRIMARY_PACKAGE,
            synthetic as u32,
            Some("identityUid"),
            FIXTURE_UID,
        ),
    ];
    for (label, reply_to, package, caller_uid, extra_key, sending_uid) in drops {
        let mut envelope = token_envelope(package, plain_request());
        if let Some(key) = extra_key {
            envelope.put(key, WireValue::Int(FIXTURE_UID));
        }
        let mut data = message_parcel(
            WHAT_TOKEN_REQUEST,
            401,
            &envelope,
            Some(reply_to),
            sending_uid,
        );
        send_parcel_as(session.host_mut(), caller_uid, node, &mut data)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert!(
            session.host_mut().take_deliveries().is_empty(),
            "{label}: mismatch produced a reply"
        );
        assert_eq!(session.host_mut().held_refs(reply_to), 0, "{label}");
        assert!(
            session.host_mut().take_released_binders().is_empty(),
            "{label}"
        );
        assert_eq!(snapshot(session.host_mut()), before, "{label}");
    }

    let spoofed_target = guest_binder(20, 6);
    let mut data = message_parcel(
        WHAT_TOKEN_REQUEST,
        402,
        &token_envelope(PRIMARY_PACKAGE, plain_request()),
        Some(spoofed_target),
        999_999,
    );
    send_parcel_as(
        session.host_mut(),
        FIXTURE_UID as u32,
        node,
        &mut data,
    )
    .expect("caller-owned package accepted");
    let mut deliveries = take_deliveries_decoded(session.host_mut());
    assert_eq!(deliveries.len(), 1);
    let (target, reply) = deliveries.remove(0);
    assert_eq!(target, spoofed_target);
    assert_eq!(reply.arg1, 402);
    assert_eq!(reply_token(&reply), token);
    assert_eq!(session.host_mut().held_refs(spoofed_target), 0);
    assert!(session.host_mut().take_released_binders().is_empty());
}

#[test]
fn malformed_messenger_parcels_are_dropped_without_panics_or_retained_binders() {
    let mut session = core_session();
    let secret = "malformed-secret-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": secret}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let reply_to = guest_binder(30, 1);
    let caller_uid = FIXTURE_UID as u32;
    let good = token_envelope(PRIMARY_PACKAGE, plain_request());
    let before = snapshot(session.host_mut());

    let mut missing_one_way = Bundle::new();
    missing_one_way.put("pkg", WireValue::Str(Some(PRIMARY_PACKAGE.to_string())));
    missing_one_way.put("data", WireValue::Bundle(Some(plain_request())));

    let mut wrong_one_way_type = Bundle::new();
    wrong_one_way_type.put("oneWay", WireValue::Str(Some("false".to_string())));
    wrong_one_way_type.put("pkg", WireValue::Str(Some(PRIMARY_PACKAGE.to_string())));
    wrong_one_way_type.put("data", WireValue::Bundle(Some(plain_request())));

    let mut missing_pkg = Bundle::new();
    missing_pkg.put("oneWay", WireValue::Bool(false));
    missing_pkg.put("data", WireValue::Bundle(Some(plain_request())));

    let mut empty_pkg = Bundle::new();
    empty_pkg.put("oneWay", WireValue::Bool(false));
    empty_pkg.put("pkg", WireValue::Str(Some(String::new())));
    empty_pkg.put("data", WireValue::Bundle(Some(plain_request())));

    let mut non_string_pkg = Bundle::new();
    non_string_pkg.put("oneWay", WireValue::Bool(false));
    non_string_pkg.put("pkg", WireValue::Int(7));
    non_string_pkg.put("data", WireValue::Bundle(Some(plain_request())));

    let mut missing_data = Bundle::new();
    missing_data.put("oneWay", WireValue::Bool(false));
    missing_data.put("pkg", WireValue::Str(Some(PRIMARY_PACKAGE.to_string())));

    let mut non_bundle_data = Bundle::new();
    non_bundle_data.put("oneWay", WireValue::Bool(false));
    non_bundle_data.put("pkg", WireValue::Str(Some(PRIMARY_PACKAGE.to_string())));
    non_bundle_data.put("data", WireValue::Str(Some("not-a-bundle".to_string())));

    let one_way_true = envelope_with_one_way(true, PRIMARY_PACKAGE, plain_request());
    let trailing = message_parcel_parts(
        MESSENGER_DESCRIPTOR,
        1,
        WHAT_TOKEN_REQUEST,
        501,
        0,
        Some(&good),
        |data| {
            write_reply_to_and_uid(data, Some(reply_to), 0);
            data.write_int32(0);
        },
    );
    let cases = [
        (
            "wrong AIDL presence",
            message_parcel_parts(
                MESSENGER_DESCRIPTOR,
                0,
                WHAT_TOKEN_REQUEST,
                501,
                0,
                Some(&good),
                |data| write_reply_to_and_uid(data, Some(reply_to), 0),
            ),
        ),
        (
            "non-null obj",
            message_parcel_parts(
                MESSENGER_DESCRIPTOR,
                1,
                WHAT_TOKEN_REQUEST,
                501,
                1,
                Some(&good),
                |data| write_reply_to_and_uid(data, Some(reply_to), 0),
            ),
        ),
        (
            "oneWay true for what=1",
            message_parcel(WHAT_TOKEN_REQUEST, 501, &one_way_true, Some(reply_to), 0),
        ),
        (
            "missing oneWay",
            message_parcel(WHAT_TOKEN_REQUEST, 501, &missing_one_way, Some(reply_to), 0),
        ),
        (
            "wrong oneWay type",
            message_parcel(
                WHAT_TOKEN_REQUEST,
                501,
                &wrong_one_way_type,
                Some(reply_to),
                0,
            ),
        ),
        (
            "missing pkg",
            message_parcel(WHAT_TOKEN_REQUEST, 501, &missing_pkg, Some(reply_to), 0),
        ),
        (
            "empty pkg",
            message_parcel(WHAT_TOKEN_REQUEST, 501, &empty_pkg, Some(reply_to), 0),
        ),
        (
            "non-string pkg",
            message_parcel(WHAT_TOKEN_REQUEST, 501, &non_string_pkg, Some(reply_to), 0),
        ),
        (
            "missing data",
            message_parcel(WHAT_TOKEN_REQUEST, 501, &missing_data, Some(reply_to), 0),
        ),
        (
            "non-bundle data",
            message_parcel(
                WHAT_TOKEN_REQUEST,
                501,
                &non_bundle_data,
                Some(reply_to),
                0,
            ),
        ),
        (
            "null envelope",
            message_parcel_parts(
                MESSENGER_DESCRIPTOR,
                1,
                WHAT_TOKEN_REQUEST,
                501,
                0,
                None,
                |data| write_reply_to_and_uid(data, Some(reply_to), 0),
            ),
        ),
        ("trailing bytes after workSourceUid", trailing),
    ];
    for (label, mut data) in cases {
        send_parcel_as(session.host_mut(), caller_uid, node, &mut data)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let deliveries = session.host_mut().take_deliveries();
        assert!(
            deliveries.is_empty(),
            "{label}: malformed request produced a reply"
        );
        assert_eq!(session.host_mut().held_refs(reply_to), 0, "{label}");
        assert!(
            session.host_mut().take_released_binders().is_empty(),
            "{label}"
        );
        assert_eq!(snapshot(session.host_mut()), before, "{label}");
    }
    assert!(!format!("{before:?}").contains(secret));
}

#[test]
fn null_or_invalid_reply_to_is_dropped_without_retained_binders() {
    let mut session = core_session();
    let secret = "reply-to-secret-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": secret}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let caller_uid = FIXTURE_UID as u32;
    let good = token_envelope(PRIMARY_PACKAGE, plain_request());
    let before = snapshot(session.host_mut());
    let cases = [
        (
            "null strong replyTo",
            message_parcel(WHAT_TOKEN_REQUEST, 601, &good, None, 0),
        ),
        (
            "four-byte null replyTo",
            message_parcel_parts(
                MESSENGER_DESCRIPTOR,
                1,
                WHAT_TOKEN_REQUEST,
                601,
                0,
                Some(&good),
                |data| {
                    data.write_int32(0);
                    data.write_int32(0);
                },
            ),
        ),
        (
            "non-binder replyTo object",
            message_parcel_parts(
                MESSENGER_DESCRIPTOR,
                1,
                WHAT_TOKEN_REQUEST,
                601,
                0,
                Some(&good),
                |data| {
                    for _ in 0..6 {
                        data.write_int32(0);
                    }
                    data.write_int32(0);
                },
            ),
        ),
    ];
    for (label, mut data) in cases {
        send_parcel_as(session.host_mut(), caller_uid, node, &mut data)
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        assert!(
            session.host_mut().take_deliveries().is_empty(),
            "{label}: invalid replyTo produced a reply"
        );
        assert!(session.host_mut().take_released_binders().is_empty(), "{label}");
        assert_eq!(snapshot(session.host_mut()), before, "{label}");
    }
}

#[test]
fn wrong_interface_and_wrong_code_report_unsupported_without_delivery() {
    let mut session = core_session();
    let secret = "interface-secret-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": secret}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let envelope = token_envelope(PRIMARY_PACKAGE, plain_request());
    let before = snapshot(session.host_mut());
    let reply_to = guest_binder(40, 1);
    let mut wrong_interface = message_parcel_parts(
        "android.os.IBogus",
        1,
        WHAT_TOKEN_REQUEST,
        701,
        0,
        Some(&envelope),
        |data| write_reply_to_and_uid(data, Some(reply_to), 0),
    );
    let error = send_parcel_as(
        session.host_mut(),
        FIXTURE_UID as u32,
        node,
        &mut wrong_interface,
    )
    .expect_err("wrong interface refused");
    match &error {
        ServiceError::UnsupportedAndroidApi {
            interface, code, ..
        } => {
            assert_eq!(interface, "android.os.IBogus");
            assert_eq!(*code, MESSENGER_SEND);
        }
        other => panic!("wrong interface: expected UnsupportedAndroidApi, got {other:?}"),
    }
    assert!(!error.to_string().contains(secret));
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(reply_to), 0);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_eq!(snapshot(session.host_mut()), before);

    let mut wrong_code = message_parcel(
        WHAT_TOKEN_REQUEST,
        702,
        &envelope,
        Some(guest_binder(40, 2)),
        0,
    );
    let error = transact_messenger(
        session.host_mut(),
        FIXTURE_UID as u32,
        node,
        2,
        &mut wrong_code,
    )
    .expect_err("wrong code refused");
    match &error {
        ServiceError::UnsupportedAndroidApi {
            interface, code, ..
        } => {
            assert_eq!(interface, MESSENGER_DESCRIPTOR);
            assert_eq!(*code, 2);
        }
        other => panic!("wrong code: expected UnsupportedAndroidApi, got {other:?}"),
    }
    assert!(!error.to_string().contains(secret));
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(guest_binder(40, 2)), 0);
    assert!(session.host_mut().take_released_binders().is_empty());
    assert_eq!(snapshot(session.host_mut()), before);
}

#[test]
fn truncated_messenger_parcels_are_rejected_without_panics_or_deliveries() {
    let mut session = core_session();
    let secret = "truncate-secret-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": secret}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let caller_uid = FIXTURE_UID as u32;
    let reply_to = guest_binder(50, 1);
    let full = message_parcel(
        WHAT_TOKEN_REQUEST,
        801,
        &token_envelope(PRIMARY_PACKAGE, plain_request()),
        Some(reply_to),
        0,
    );
    let bytes = full.marshall();
    let token_len = {
        let mut token_only = Parcel::new();
        token_only
            .write_interface_token(MESSENGER_DESCRIPTOR)
            .expect("token");
        token_only.data_size()
    };
    assert_eq!(token_len, 60);
    let before = snapshot(session.host_mut());
    for cut in 1..token_len {
        let mut truncated = Parcel::new();
        truncated.unmarshall(&bytes[..cut]);
        truncated.set_wire_null_stability(true);
        truncated.set_data_position(0);
        let result = send_parcel_as(session.host_mut(), caller_uid, node, &mut truncated);
        assert!(result.is_err(), "cut {cut} inside token must be refused");
        assert!(session.host_mut().take_deliveries().is_empty(), "cut {cut}");
        assert!(session.host_mut().take_released_binders().is_empty(), "cut {cut}");
    }
    for cut in token_len..bytes.len() {
        let mut truncated = Parcel::new();
        truncated.unmarshall(&bytes[..cut]);
        truncated.set_wire_null_stability(true);
        truncated.set_data_position(0);
        send_parcel_as(session.host_mut(), caller_uid, node, &mut truncated)
            .unwrap_or_else(|error| panic!("cut {cut} after token: {error}"));
        assert!(
            session.host_mut().take_deliveries().is_empty(),
            "cut {cut}: truncated request produced a reply"
        );
        assert_eq!(session.host_mut().held_refs(reply_to), 0, "cut {cut}");
        assert!(
            session.host_mut().take_released_binders().is_empty(),
            "cut {cut}"
        );
    }
    assert_eq!(snapshot(session.host_mut()), before);
}

#[test]
fn failed_request_leaves_no_pending_reply_and_next_reply_drains_once() {
    let mut session = core_session();
    let token = "recovery-token";
    attach_gms_json(
        &mut session,
        Profile::Scripted,
        &json!({"fcm": {"token": token}}),
    )
    .expect("attach gms");
    let node = messenger_node(&mut session);
    let caller_uid = FIXTURE_UID as u32;
    let first_target = guest_binder(60, 1);
    let envelope = token_envelope(PRIMARY_PACKAGE, plain_request());
    let mut malformed = message_parcel_parts(
        MESSENGER_DESCRIPTOR,
        1,
        WHAT_TOKEN_REQUEST,
        901,
        0,
        Some(&envelope),
        |data| {
            write_reply_to_and_uid(data, Some(first_target), 0);
            data.write_int32(0);
        },
    );
    send_parcel_as(session.host_mut(), caller_uid, node, &mut malformed)
        .expect("malformed request dropped");
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(session.host_mut().held_refs(first_target), 0);

    let mut valid = message_parcel(
        WHAT_TOKEN_REQUEST,
        902,
        &envelope,
        Some(first_target),
        0,
    );
    send_parcel_as(session.host_mut(), caller_uid, node, &mut valid).expect("valid request");
    let mut deliveries = take_deliveries_decoded(session.host_mut());
    assert_eq!(deliveries.len(), 1);
    let (target, reply) = deliveries.remove(0);
    assert_eq!(target, first_target);
    assert_eq!(reply.arg1, 902);
    assert_eq!(reply_token(&reply), token);
    assert!(session.host_mut().take_deliveries().is_empty());

    let second_target = guest_binder(60, 2);
    let mut next = message_parcel(
        WHAT_TOKEN_REQUEST,
        903,
        &envelope,
        Some(second_target),
        0,
    );
    send_parcel_as(session.host_mut(), caller_uid, node, &mut next).expect("next request");
    let mut next_deliveries = take_deliveries_decoded(session.host_mut());
    assert_eq!(next_deliveries.len(), 1);
    let (next_target, next_reply) = next_deliveries.remove(0);
    assert_eq!(next_target, second_target);
    assert_eq!(next_reply.arg1, 903);
    assert_eq!(reply_token(&next_reply), token);
    assert!(session.host_mut().take_deliveries().is_empty());
}

const EXTRA_RECEIVER_PERMISSION: &str = "dev.acos.fixtures.gmsfcm.permission.RECEIVE_PUSH";
const PRIMARY_APP_THREAD: BinderId = BinderId((1u64 << 32) | 0xBEEF);

fn receiver_component(class: &str, exported: bool, permission: Option<&str>) -> DeclaredComponent {
    DeclaredComponent {
        package: PRIMARY_PACKAGE.to_string(),
        class: format!("{PRIMARY_PACKAGE}.{class}"),
        exported,
        permission: permission.map(str::to_string),
        launch_mode: 0,
        filters: vec![Filter {
            actions: vec![ACTION_C2DM_RECEIVE.to_string()],
            ..Filter::default()
        }],
    }
}

fn push_session(
    receivers: Vec<DeclaredComponent>,
    attach_process: bool,
) -> SessionModules {
    let mut session = core_session();
    attach_gms_json(&mut session, Profile::Scripted, &json!({})).expect("attach gms");
    with_atms(&mut session, |state| {
        state
            .ams
            .manifests
            .packages
            .retain(|record| record.package != PRIMARY_PACKAGE);
        state.ams.manifests.packages.push(PackageRecord {
            package: PRIMARY_PACKAGE.to_string(),
            uid: FIXTURE_UID,
            target_sdk: Some(34),
            receivers,
            ..PackageRecord::default()
        });
    });
    assert!(session.host_mut().seed_primary_package(PRIMARY_PACKAGE));
    if attach_process {
        attach_primary_process(&mut session);
    }
    let _ = session.host_mut().take_deliveries();
    let _ = session.host_mut().take_released_binders();
    session
}

fn attach_primary_process(session: &mut SessionModules) {
    with_atms(session, |state| {
        if state.process(0).is_none() {
            state.process_started(0, PRIMARY_PACKAGE, FIXTURE_UID, 4242);
        }
        state.attach_application_for(
            0,
            PRIMARY_APP_THREAD.0,
            1,
            PRIMARY_PACKAGE,
        );
        if let Some(process) = state.process_mut(0) {
            process.attached = true;
            process.app_thread = Some(PRIMARY_APP_THREAD.0);
        }
    });
    let _ = session.host_mut().take_deliveries();
    let _ = session.host_mut().take_released_binders();
}

fn push_control(
    session: &mut SessionModules,
    args: JsonValue,
) -> Result<JsonValue, ServiceError> {
    session.control(MODULE_ID, "push", &args)
}

fn gms_status(session: &mut SessionModules) -> JsonValue {
    session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("gms status")
}

fn status_count(session: &mut SessionModules, key: &str) -> u64 {
    gms_status(session)
        .get(key)
        .and_then(JsonValue::as_u64)
        .unwrap_or_else(|| panic!("status has no {key}"))
}

fn schedule_receiver_intent(delivery: &PendingDelivery) -> IntentFacts {
    assert_eq!(delivery.interface, "android.app.IApplicationThread");
    assert_eq!(delivery.code, 1);
    assert_eq!(delivery.method, "scheduleReceiver");
    let mut parcel = delivery.data.clone();
    parcel.set_data_position(0);
    parcel
        .enforce_interface("android.app.IApplicationThread")
        .expect("scheduleReceiver interface token");
    assert_eq!(
        parcel.read_int32().expect("typed object presence"),
        1,
        "scheduleReceiver writes the Intent as a typed object"
    );
    let intent = parcelable::read_intent(&mut parcel).expect("scheduleReceiver intent");
    IntentFacts::from_parcelable(&intent)
}

/// Finish the running receiver of the app, as its `ActivityThread` does.
fn finish_receiver(session: &mut SessionModules) {
    with_atms(session, |state| {
        raydo_parcel::registry::push_calling_identity(FIXTURE_UID as u32, 1);
        state.ams.finish_receiver(0, 0, None, None, false);
        raydo_parcel::registry::pop_calling_identity();
    });
}

fn take_schedule_receiver_deliveries(
    session: &mut SessionModules,
) -> Vec<(BinderId, IntentFacts)> {
    let mut all = Vec::new();
    loop {
        let deliveries = session.host_mut().take_deliveries();
        if deliveries.is_empty() {
            return all;
        }
        for delivery in deliveries {
            all.push((delivery.target, schedule_receiver_intent(&delivery)));
            finish_receiver(session);
        }
    }
}

fn string_extra<'a>(intent: &'a IntentFacts, key: &str) -> Option<&'a str> {
    match intent.extras.get(key) {
        Some(Extra::String(value)) => Some(value.as_str()),
        _ => None,
    }
}

fn ack_envelope(package: &str, message_id: Option<&str>, one_way: bool) -> Bundle {
    let mut data = Bundle::new();
    if let Some(message_id) = message_id {
        data.put(
            "google.message_id",
            WireValue::Str(Some(message_id.to_string())),
        );
    }
    envelope_with_one_way(one_way, package, data)
}

fn send_ack_frame(
    session: &mut SessionModules,
    node: BinderId,
    caller_uid: u32,
    arg1: i32,
    envelope: Option<&Bundle>,
) -> Result<Vec<(BinderId, DecodedReply)>, ServiceError> {
    let reply_to = guest_binder(0, 0xAC00 + arg1 as u32);
    let mut data = message_parcel_parts(
        MESSENGER_DESCRIPTOR,
        1,
        WHAT_ACK_REQUEST,
        arg1,
        0,
        envelope,
        |data| write_reply_to_and_uid(data, Some(reply_to), 0),
    );
    send_parcel_as(session.host_mut(), caller_uid, node, &mut data)?;
    let deliveries = take_deliveries_decoded(session.host_mut());
    assert_eq!(deliveries.len(), 1, "expected one ack reply");
    assert_eq!(deliveries[0].0, reply_to);
    Ok(deliveries)
}

fn request_ack(
    session: &mut SessionModules,
    caller_uid: u32,
    package: &str,
    message_id: Option<&str>,
    arg1: i32,
    one_way: bool,
) -> DecodedReply {
    let node = messenger_node(session);
    let envelope = ack_envelope(package, message_id, one_way);
    let mut deliveries =
        send_ack_frame(session, node, caller_uid, arg1, Some(&envelope)).expect("ack sent");
    deliveries.remove(0).1
}

fn assert_ack_reply(reply: &DecodedReply, arg1: i32, expected: bool) {
    assert_eq!(reply.what, WHAT_ACK_REQUEST);
    assert_eq!(reply.arg1, arg1);
    assert_eq!(reply.bundle.entries.len(), 1, "ack reply is top-level only");
    assert_eq!(
        reply.bundle.get("ack"),
        Some(&WireValue::Bool(expected)),
        "unexpected ack reply: {:?}",
        reply.bundle
    );
    assert!(reply.bundle.get("data").is_none());
}

#[test]
fn push_rejects_malformed_args_before_dispatch_and_accepts_exact_caps() {
    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    let baseline = snapshot(session.host_mut());
    let secret = "push-secret-value";
    let oversized_data = "x".repeat(MAX_PUSH_DATA_BYTES);
    let oversized_from = "f".repeat(MAX_PUSH_FROM_BYTES + 1);
    let oversized_id = "i".repeat(MAX_PUSH_ID_BYTES + 1);
    let mut reserved = serde_json::Map::new();
    reserved.insert("google.message_id".to_string(), json!("forged"));
    let bad = [
        json!(null),
        json!({"data": {}}),
        json!({"data": {"k": 1}}),
        json!({"data": {"k": secret}, "extra": secret}),
        json!({"data": reserved}),
        json!({"data": {"k": oversized_data}}),
        json!({"data": {"k": "v"}, "from": oversized_from}),
        json!({"data": {"k": "v"}, "message_id": oversized_id}),
    ];
    for args in bad {
        let error = expect_module_rejected(push_control(&mut session, args.clone()), "bad push");
        assert!(!error.contains(secret), "push error leaked payload: {error}");
        assert!(!error.contains(&oversized_data));
        assert!(!error.contains(&oversized_from));
        assert_eq!(snapshot(session.host_mut()), baseline, "{args:?}");
        assert_eq!(status_count(&mut session, "pushes"), 0);
        assert_eq!(status_count(&mut session, "pending_acks"), 0);
        assert!(session.host_mut().take_deliveries().is_empty());
    }

    let data_value = "é".repeat((MAX_PUSH_DATA_BYTES - 2) / 2);
    assert_eq!(2 + data_value.len(), MAX_PUSH_DATA_BYTES);
    let max_from = "f".repeat(MAX_PUSH_FROM_BYTES);
    let max_id = "i".repeat(MAX_PUSH_ID_BYTES);
    let result = push_control(
        &mut session,
        json!({
            "data": {"kk": data_value},
            "from": max_from,
            "message_id": max_id
        }),
    )
    .expect("exact caps accepted");
    assert_eq!(
        result,
        json!({"matched": 1, "package": PRIMARY_PACKAGE, "message_id": max_id})
    );
    let deliveries = take_schedule_receiver_deliveries(&mut session);
    assert_eq!(deliveries.len(), 1);
    assert_eq!(string_extra(&deliveries[0].1, "from"), Some(max_from.as_str()));
    assert_eq!(
        string_extra(&deliveries[0].1, "google.message_id"),
        Some(max_id.as_str())
    );
    assert_eq!(
        string_extra(&deliveries[0].1, "kk"),
        Some(data_value.as_str())
    );
    assert_eq!(status_count(&mut session, "pushes"), 1);
    assert_eq!(status_count(&mut session, "pending_acks"), 1);
}

#[test]
fn push_delivers_one_protected_manifest_receiver_and_denies_private_and_missing_grant() {
    let receivers = vec![
        receiver_component("PushReceiver", true, Some(SEND_PERMISSION)),
        receiver_component("PrivateReceiver", false, None),
        receiver_component(
            "MissingGrantReceiver",
            true,
            Some(EXTRA_RECEIVER_PERMISSION),
        ),
    ];
    let mut session = push_session(receivers, true);
    let result = push_control(
        &mut session,
        json!({
            "data": {"alpha": "one", "beta": "two"},
            "from": "test-sender",
            "message_id": "push-msg-1"
        }),
    )
    .expect("push accepted");
    assert_eq!(
        result,
        json!({"matched": 1, "package": PRIMARY_PACKAGE, "message_id": "push-msg-1"})
    );
    let deliveries = take_schedule_receiver_deliveries(&mut session);
    assert_eq!(deliveries.len(), 1, "exactly one transaction queued");
    let (target, intent) = &deliveries[0];
    assert_eq!(*target, PRIMARY_APP_THREAD);
    assert_eq!(intent.action.as_deref(), Some(ACTION_C2DM_RECEIVE));
    assert_eq!(intent.package.as_deref(), Some(PRIMARY_PACKAGE));
    assert_eq!(
        intent.component,
        Some((
            PRIMARY_PACKAGE.to_string(),
            format!("{PRIMARY_PACKAGE}.PushReceiver")
        ))
    );
    assert_eq!(string_extra(intent, "from"), Some("test-sender"));
    assert_eq!(string_extra(intent, "google.message_id"), Some("push-msg-1"));
    assert_eq!(string_extra(intent, "alpha"), Some("one"));
    assert_eq!(string_extra(intent, "beta"), Some("two"));
    let mut extras: Vec<&str> = intent.extras.keys().map(String::as_str).collect();
    extras.sort_unstable();
    assert_eq!(extras, vec!["alpha", "beta", "from", "google.message_id"]);

    let (skips, pending_dynamic, pending_manifest) = with_atms(&mut session, |state| {
        (
            state.ams.broadcast_skips.clone(),
            state.ams.pending_receivers.len(),
            state.ams.pending_manifest_receivers.len(),
        )
    });
    assert_eq!(skips.len(), 2, "two denials recorded: {skips:?}");
    assert!(skips
        .iter()
        .any(|skip| skip.reason == "not exported" && skip.receiver_package == PRIMARY_PACKAGE));
    assert!(skips.iter().any(|skip| {
        skip.reason == format!("requires {EXTRA_RECEIVER_PERMISSION}")
            && skip.receiver_class.as_deref()
                == Some(format!("{PRIMARY_PACKAGE}.MissingGrantReceiver").as_str())
    }));
    assert_eq!(pending_dynamic, 0);
    assert_eq!(pending_manifest, 0);
    assert_eq!(status_count(&mut session, "pushes"), 1);
    assert_eq!(status_count(&mut session, "pending_acks"), 1);
    assert_eq!(status_count(&mut session, "rejected_acks"), 0);

    let error = expect_module_rejected(
        push_control(
            &mut session,
            json!({"data": {"alpha": "one"}, "message_id": "push-msg-1"}),
        ),
        "duplicate pending id",
    );
    assert!(error.contains("already pending"), "{error}");
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(status_count(&mut session, "pushes"), 1);
    assert_eq!(status_count(&mut session, "pending_acks"), 1);
}

#[test]
fn push_private_only_and_no_process_targets_queue_nothing_and_leave_no_pending_ack() {
    let private_receivers = vec![receiver_component("PrivateReceiver", false, None)];
    let mut private = push_session(private_receivers, true);
    for attempt in 0..2 {
        let result = push_control(
            &mut private,
            json!({"data": {"k": "v"}, "message_id": "private-only"}),
        )
        .expect("accepted push with no eligible receiver");
        assert_eq!(
            result,
            json!({"matched": 0, "package": PRIMARY_PACKAGE, "message_id": "private-only"})
        );
        assert!(private.host_mut().take_deliveries().is_empty());
        assert_eq!(status_count(&mut private, "pushes"), attempt + 1);
        assert_eq!(status_count(&mut private, "pending_acks"), 0);
    }
    let skips = with_atms(&mut private, |state| state.ams.broadcast_skips.clone());
    assert!(!skips.is_empty());
    assert!(skips.iter().all(|skip| skip.reason == "not exported"));

    let exported_receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut detached_process = push_session(exported_receivers, false);
    let result = push_control(
        &mut detached_process,
        json!({"data": {"k": "v"}, "message_id": "retry-id"}),
    )
    .expect("push with no running process");
    assert_eq!(
        result,
        json!({"matched": 0, "package": PRIMARY_PACKAGE, "message_id": "retry-id"})
    );
    assert!(detached_process.host_mut().take_deliveries().is_empty());
    assert_eq!(status_count(&mut detached_process, "pushes"), 1);
    assert_eq!(status_count(&mut detached_process, "pending_acks"), 0);

    attach_primary_process(&mut detached_process);
    let result = push_control(
        &mut detached_process,
        json!({"data": {"k": "v"}, "message_id": "retry-id"}),
    )
    .expect("push after process attaches");
    assert_eq!(
        result,
        json!({"matched": 1, "package": PRIMARY_PACKAGE, "message_id": "retry-id"})
    );
    let deliveries = take_schedule_receiver_deliveries(&mut detached_process);
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].0, PRIMARY_APP_THREAD);
    assert_eq!(status_count(&mut detached_process, "pushes"), 2);
    assert_eq!(status_count(&mut detached_process, "pending_acks"), 1);
}

#[test]
fn push_requires_primary_package_live_send_grant_and_current_module_uid() {
    let mut no_primary = core_session();
    attach_gms_json(&mut no_primary, Profile::Scripted, &json!({})).expect("attach gms");
    let error = expect_module_rejected(
        push_control(&mut no_primary, json!({"data": {"k": "v"}})),
        "push without primary package",
    );
    assert!(error.contains("primary"), "{error}");
    assert_eq!(status_count(&mut no_primary, "pushes"), 0);
    assert!(no_primary.host_mut().take_deliveries().is_empty());

    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    let synthetic = synthetic_uid(&mut session);
    let saved_package = with_pms(&mut session, |state| {
        state
            .lookup(Some(SYNTHETIC_PACKAGE))
            .cloned()
            .expect("synthetic package")
    });
    with_store(&mut session, |store| {
        let original = store.uid_grants.clone();
        let mut stripped = original.clone();
        for (_, _, grants) in &mut stripped {
            grants.retain(|grant| grant != SEND_PERMISSION);
        }
        store.set_uid_grants(stripped);
    });
    let error = expect_module_rejected(
        push_control(&mut session, json!({"data": {"k": "v"}})),
        "push without live SEND",
    );
    assert!(error.contains("SEND"), "{error}");
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(status_count(&mut session, "pushes"), 0);
    let grants = with_pms(&mut session, |state| state.uid_grants());
    with_store(&mut session, |store| store.set_uid_grants(grants));
    with_store(&mut session, |store| {
        assert_eq!(
            store.check_uid_permission(synthetic as u32, SEND_PERMISSION),
            PERMISSION_GRANTED
        );
    });

    with_pms(&mut session, |state| {
        let record = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("synthetic record");
        record
            .granted_permissions
            .retain(|permission| permission != SEND_PERMISSION);
    });
    let error = expect_module_rejected(
        push_control(&mut session, json!({"data": {"k": "v"}})),
        "push without package SEND",
    );
    assert!(error.contains("SEND"), "{error}");
    with_pms(&mut session, |state| {
        let record = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("synthetic record");
        *record = saved_package.clone();
    });

    let mut mismatched = saved_package.clone();
    mismatched.app.uid += 1;
    with_pms(&mut session, |state| {
        let record = state
            .packages
            .iter_mut()
            .find(|record| record.package.package_name == SYNTHETIC_PACKAGE)
            .expect("synthetic record");
        *record = mismatched;
    });
    let error = expect_module_rejected(
        push_control(&mut session, json!({"data": {"k": "v"}})),
        "push with mismatched module uid",
    );
    assert!(error.contains("uid"), "{error}");
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(status_count(&mut session, "pushes"), 0);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
}

#[test]
fn push_is_rejected_on_stub_and_off_without_dispatch_or_counters() {
    let mut session = core_session();
    attach_gms_json(&mut session, Profile::Stub, &json!({})).expect("attach stub");
    let error = expect_module_rejected(
        push_control(&mut session, json!({"data": {"k": "v"}})),
        "stub rejects push",
    );
    assert!(error.contains("stub"), "{error}");
    assert_eq!(status_count(&mut session, "pushes"), 0);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    assert!(session.host_mut().take_deliveries().is_empty());

    session.detach_live(MODULE_ID).expect("detach stub");
    let error = expect_module_rejected(
        push_control(&mut session, json!({"data": {"k": "v"}})),
        "off rejects push",
    );
    assert!(error.contains("off"), "{error}");
    assert!(session.host_mut().take_deliveries().is_empty());
}

#[test]
fn push_skips_unrelated_queue_traffic_and_dynamic_receivers_need_guest_binder_and_process() {
    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    let old_receiver = guest_binder(0, 0x2222);
    with_atms(&mut session, |state| {
        state
            .ams
            .install_dynamic_receiver(
                old_receiver.0,
                PRIMARY_PACKAGE,
                FIXTURE_UID as u32,
                None,
                ReceiverFilter {
                    actions: vec!["old.ACTION".to_string()],
                    ..ReceiverFilter::default()
                },
                RECEIVER_EXPORTED,
            )
            .expect("old receiver");
        assert_eq!(
            state
                .ams
                .broadcast(
                    &IntentFacts::action("old.ACTION"),
                    0,
                    0,
                    None,
                    &BroadcastSender::system(),
                )
                .expect("old broadcast"),
            1
        );
    });
    let old_delivery = PendingDelivery {
        target: guest_binder(1, 0x1234),
        interface: "test.Unrelated".to_string(),
        code: 9,
        method: "old".to_string(),
        data: Parcel::new(),
    };
    session.host_mut().queue_delivery(old_delivery);

    let result = push_control(
        &mut session,
        json!({"data": {"k": "v"}, "message_id": "new-msg"}),
    )
    .expect("new push");
    assert_eq!(result["matched"], json!(1));
    let (old_pending, pending_manifest) = with_atms(&mut session, |state| {
        (state.ams.pending_receivers.clone(), state.ams.pending_manifest_receivers.len())
    });
    assert_eq!(old_pending.len(), 1);
    assert_eq!(old_pending[0].intent.action.as_deref(), Some("old.ACTION"));
    assert_eq!(old_pending[0].receiver, old_receiver.0);
    assert_eq!(pending_manifest, 0);
    let deliveries = session.host_mut().take_deliveries();
    assert_eq!(
        deliveries.len(),
        3,
        "old delivery, one push delivery, and the earlier queued dynamic delivery"
    );
    assert_eq!(deliveries[0].interface, "test.Unrelated");
    assert_eq!(deliveries[0].target, guest_binder(1, 0x1234));
    assert_eq!(deliveries[1].interface, "android.app.IApplicationThread");
    assert_eq!(deliveries[1].target, PRIMARY_APP_THREAD);
    assert_eq!(
        schedule_receiver_intent(&deliveries[1]).action.as_deref(),
        Some(ACTION_C2DM_RECEIVE)
    );
    assert_eq!(deliveries[2].interface, "android.content.IIntentReceiver");
    assert_eq!(deliveries[2].target, old_receiver);
    assert_eq!(status_count(&mut session, "pushes"), 1);
    assert_eq!(status_count(&mut session, "pending_acks"), 1);

    finish_receiver(&mut session);
    let dynamic = guest_binder(0, 0x5001);
    let non_guest = BinderId(0x55);
    let denied_private = guest_binder(0, 0x5002);
    let missing_grant = guest_binder(0, 0x5003);
    with_atms(&mut session, |state| {
        for (binder, permission, flags) in [
            (dynamic.0, None, RECEIVER_EXPORTED),
            (non_guest.0, None, RECEIVER_EXPORTED),
            (denied_private.0, None, RECEIVER_NOT_EXPORTED),
            (
                missing_grant.0,
                Some(EXTRA_RECEIVER_PERMISSION.to_string()),
                RECEIVER_EXPORTED,
            ),
        ] {
            state
                .ams
                .install_dynamic_receiver(
                    binder,
                    PRIMARY_PACKAGE,
                    FIXTURE_UID as u32,
                    permission,
                    ReceiverFilter {
                        actions: vec![ACTION_C2DM_RECEIVE.to_string()],
                        ..ReceiverFilter::default()
                    },
                    flags,
                )
                .expect("dynamic receiver");
        }
    });
    let result = push_control(
        &mut session,
        json!({"data": {"k": "dynamic"}, "message_id": "dynamic-msg"}),
    )
    .expect("dynamic push");
    let matched_dynamic = result["matched"].as_i64().expect("matched");
    assert_eq!(matched_dynamic, 2, "one dynamic and one manifest receiver");
    let deliveries = session.host_mut().take_deliveries();
    assert_eq!(matched_dynamic as usize, deliveries.len());
    let dynamic_deliveries: Vec<&PendingDelivery> = deliveries
        .iter()
        .filter(|delivery| delivery.interface == "android.content.IIntentReceiver")
        .collect();
    let manifest_deliveries: Vec<&PendingDelivery> = deliveries
        .iter()
        .filter(|delivery| delivery.interface == "android.app.IApplicationThread")
        .collect();
    assert_eq!(dynamic_deliveries.len(), 1);
    assert!(dynamic_deliveries
        .iter()
        .any(|delivery| delivery.target == dynamic));
    assert!(!dynamic_deliveries
        .iter()
        .any(|delivery| delivery.target == denied_private));
    assert!(!dynamic_deliveries
        .iter()
        .any(|delivery| delivery.target == missing_grant));
    assert!(!deliveries
        .iter()
        .any(|delivery| delivery.target == non_guest));
    assert_eq!(manifest_deliveries.len(), 1);
    assert_eq!(manifest_deliveries[0].target, PRIMARY_APP_THREAD);
    assert_eq!(
        schedule_receiver_intent(manifest_deliveries[0]).action.as_deref(),
        Some(ACTION_C2DM_RECEIVE)
    );
}

#[test]
fn push_generates_distinct_ids_and_defaults_across_reattachments() {
    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    let first = push_control(&mut session, json!({"data": {"k": "one"}})).expect("first push");
    let first_id = first["message_id"].as_str().expect("message id").to_string();
    assert!(first_id.starts_with("raydo-msg-"), "{first_id}");
    assert_eq!(first["matched"], json!(1));
    let deliveries = take_schedule_receiver_deliveries(&mut session);
    assert_eq!(deliveries.len(), 1);
    assert_eq!(string_extra(&deliveries[0].1, "from"), Some("raydo-scripted"));
    assert_eq!(
        string_extra(&deliveries[0].1, "google.message_id"),
        Some(first_id.as_str())
    );
    let second = push_control(&mut session, json!({"data": {"k": "two"}})).expect("second push");
    let second_id = second["message_id"].as_str().expect("second id").to_string();
    assert_ne!(first_id, second_id);
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);

    let old_node = messenger_node(&mut session);
    session.detach_live(MODULE_ID).expect("detach gms");
    assert_eq!(
        session.host_mut().descriptor_of(old_node),
        None,
        "old messenger connection is gone"
    );
    attach_gms_json(&mut session, Profile::Scripted, &json!({})).expect("reattach gms");
    let new_node = messenger_node(&mut session);
    assert_ne!(new_node, old_node);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    let third = push_control(&mut session, json!({"data": {"k": "three"}})).expect("third push");
    let third_id = third["message_id"].as_str().expect("third id").to_string();
    assert_ne!(third_id, first_id);
    assert_ne!(third_id, second_id);
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);
    let ack = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some(&third_id),
        501,
        true,
    );
    assert_ack_reply(&ack, 501, true);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    assert_eq!(status_count(&mut session, "pushes"), 1);
}

#[test]
fn pending_ack_capacity_rejects_overflow_before_dispatch_then_accepts_after_consume() {
    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    for index in 0..MAX_PENDING_ACKS {
        let id = format!("cap-{index}");
        let result = push_control(
            &mut session,
            json!({"data": {"k": "v"}, "message_id": id}),
        )
        .expect("push inside capacity");
        assert_eq!(result["matched"], json!(1));
    }
    let deliveries = take_schedule_receiver_deliveries(&mut session);
    assert_eq!(deliveries.len(), MAX_PENDING_ACKS);
    assert_eq!(status_count(&mut session, "pending_acks"), MAX_PENDING_ACKS as u64);
    assert_eq!(status_count(&mut session, "pushes"), MAX_PENDING_ACKS as u64);

    let error = expect_module_rejected(
        push_control(
            &mut session,
            json!({"data": {"k": "v"}, "message_id": "cap-overflow"}),
        ),
        "overflow rejected before dispatch",
    );
    assert!(error.contains("limit"), "{error}");
    assert!(session.host_mut().take_deliveries().is_empty());
    assert_eq!(status_count(&mut session, "pushes"), MAX_PENDING_ACKS as u64);
    assert_eq!(status_count(&mut session, "pending_acks"), MAX_PENDING_ACKS as u64);

    let ack = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("cap-0"),
        601,
        true,
    );
    assert_ack_reply(&ack, 601, true);
    assert_eq!(status_count(&mut session, "pending_acks"), (MAX_PENDING_ACKS - 1) as u64);
    let result = push_control(
        &mut session,
        json!({"data": {"k": "v"}, "message_id": "cap-overflow"}),
    )
    .expect("capacity available after consume");
    assert_eq!(result["matched"], json!(1));
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);
    assert_eq!(status_count(&mut session, "pending_acks"), MAX_PENDING_ACKS as u64);
    assert_eq!(status_count(&mut session, "pushes"), (MAX_PENDING_ACKS + 1) as u64);
}

#[test]
fn ack_accepts_matching_pending_id_once_and_rejects_invalid_frames() {
    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    let result = push_control(
        &mut session,
        json!({"data": {"k": "v"}, "message_id": "ack-msg"}),
    )
    .expect("push");
    assert_eq!(result["matched"], json!(1));
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);
    let synthetic = synthetic_uid(&mut session);

    with_pms(&mut session, |state| {
        state
            .uid_packages
            .push((9999, PRIMARY_PACKAGE.to_string()));
    });
    let wrong_uid = request_ack(
        &mut session,
        9999,
        PRIMARY_PACKAGE,
        Some("ack-msg"),
        701,
        true,
    );
    assert_ack_reply(&wrong_uid, 701, false);
    with_pms(&mut session, |state| {
        state
            .uid_packages
            .retain(|(uid, package)| !(*uid == 9999 && package == PRIMARY_PACKAGE));
    });
    let wrong_caller = request_ack(
        &mut session,
        synthetic as u32,
        SYNTHETIC_PACKAGE,
        Some("ack-msg"),
        702,
        true,
    );
    assert_ack_reply(&wrong_caller, 702, false);
    let unknown = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("unknown-msg"),
        703,
        true,
    );
    assert_ack_reply(&unknown, 703, false);
    let not_one_way = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("ack-msg"),
        704,
        false,
    );
    assert_ack_reply(&not_one_way, 704, false);
    let missing_id = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        None,
        705,
        true,
    );
    assert_ack_reply(&missing_id, 705, false);
    let null_envelope = {
        let node = messenger_node(&mut session);
        let mut deliveries = send_ack_frame(
            &mut session,
            node,
            FIXTURE_UID as u32,
            706,
            None,
        )
        .expect("null envelope ack reply");
        deliveries.remove(0).1
    };
    assert_ack_reply(&null_envelope, 706, false);
    assert_eq!(status_count(&mut session, "pending_acks"), 1);
    assert_eq!(status_count(&mut session, "rejected_acks"), 6);

    let accepted = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("ack-msg"),
        707,
        true,
    );
    assert_ack_reply(&accepted, 707, true);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    assert_eq!(status_count(&mut session, "rejected_acks"), 6);
    let replay = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("ack-msg"),
        708,
        true,
    );
    assert_ack_reply(&replay, 708, false);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    assert_eq!(status_count(&mut session, "rejected_acks"), 7);
    assert_eq!(status_count(&mut session, "pushes"), 1);
}

#[test]
fn stale_node_is_rejected_after_reattach_and_detach_clears_pending_ack_state() {
    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    let old_node = messenger_node(&mut session);
    let result = push_control(
        &mut session,
        json!({"data": {"k": "v"}, "message_id": "stale-msg"}),
    )
    .expect("push");
    assert_eq!(result["matched"], json!(1));
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);
    session.detach_live(MODULE_ID).expect("detach gms");
    attach_gms_json(&mut session, Profile::Scripted, &json!({})).expect("reattach gms");
    let new_node = messenger_node(&mut session);
    let stale_envelope = ack_envelope(PRIMARY_PACKAGE, Some("stale-msg"), true);
    let error = send_ack_frame(
        &mut session,
        old_node,
        FIXTURE_UID as u32,
        801,
        Some(&stale_envelope),
    )
    .expect_err("stale connection rejected");
    assert!(!error.to_string().is_empty());
    assert!(session.host_mut().take_deliveries().is_empty());
    let ack = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("stale-msg"),
        802,
        true,
    );
    assert_ack_reply(&ack, 802, false);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    assert_eq!(status_count(&mut session, "rejected_acks"), 1);
    let result = push_control(
        &mut session,
        json!({"data": {"k": "v"}, "message_id": "fresh-msg"}),
    )
    .expect("fresh push");
    assert_eq!(result["matched"], json!(1));
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);
    let fresh = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("fresh-msg"),
        803,
        true,
    );
    assert_ack_reply(&fresh, 803, true);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    assert_eq!(status_count(&mut session, "rejected_acks"), 1);
    assert_eq!(new_node, messenger_node(&mut session));
}

#[test]
fn target_death_clears_pending_ack_state_for_service_and_objects_paths() {
    let receivers = vec![receiver_component("PushReceiver", true, Some(SEND_PERMISSION))];
    let mut session = push_session(receivers, true);
    let result = push_control(
        &mut session,
        json!({"data": {"k": "v"}, "message_id": "death-service"}),
    )
    .expect("push");
    assert_eq!(result["matched"], json!(1));
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);
    session.host_mut().service_process_died(7);
    assert_eq!(status_count(&mut session, "pending_acks"), 1);
    session.host_mut().service_process_died(0);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    let ack = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("death-service"),
        901,
        true,
    );
    assert_ack_reply(&ack, 901, false);
    assert_eq!(status_count(&mut session, "rejected_acks"), 1);

    let result = push_control(
        &mut session,
        json!({"data": {"k": "v"}, "message_id": "death-objects"}),
    )
    .expect("second push");
    assert_eq!(result["matched"], json!(1));
    assert_eq!(take_schedule_receiver_deliveries(&mut session).len(), 1);
    resource_objects_process_died(&mut session, 4242);
    assert_eq!(status_count(&mut session, "pending_acks"), 0);
    let ack = request_ack(
        &mut session,
        FIXTURE_UID as u32,
        PRIMARY_PACKAGE,
        Some("death-objects"),
        902,
        true,
    );
    assert_ack_reply(&ack, 902, false);
    assert_eq!(status_count(&mut session, "rejected_acks"), 2);
}

fn resource_objects_process_died(session: &mut SessionModules, pid: i32) {
    session.host_mut().objects_process_died(pid);
}

#[test]
fn microg_profile_is_explicit_and_never_the_default() {
    assert_eq!(Profile::parse("microg"), Some(Profile::Microg));
    assert_eq!(Profile::Microg.as_str(), "microg");
    assert_eq!(
        Profile::ALL,
        [
            Profile::Off,
            Profile::Stub,
            Profile::Scripted,
            Profile::Real,
            Profile::Microg
        ]
    );

    let registry = raydo_services::module::ModuleRegistry::standard();
    let manifest = registry.manifest(MODULE_ID).expect("gms manifest");
    assert_eq!(
        manifest.profiles,
        &[Profile::Stub, Profile::Scripted, Profile::Microg]
    );
    assert_eq!(
        manifest.system_apps,
        &[SYNTHETIC_PACKAGE, VENDING_PACKAGE]
    );
    assert_eq!(
        raydo_services::module::default_profile(manifest),
        Profile::Scripted
    );
    assert_ne!(
        raydo_services::module::default_profile(manifest),
        Profile::Microg
    );

    let spec = ModuleSpec::parse("gms:microg").expect("microg spec parses");
    assert_eq!(spec.id, MODULE_ID);
    assert_eq!(spec.profile, Profile::Microg);
    validate_specs(&[spec]).expect("valid microg spec");
    let empty_config = ModuleSpec::parse_list(&json!([{
        "id": MODULE_ID,
        "profile": "microg",
        "config": {},
    }]))
    .expect("microg empty config is valid");
    validate_specs(&empty_config).expect("microg empty config validates");
}

#[test]
fn microg_missing_pair_reports_script_hint_and_selects_highest_version() {
    let cache = CacheEnv::new();
    let specs = ModuleSpec::parse_list(&json!([{"id": MODULE_ID, "profile": "microg"}]))
        .expect("valid microg specs");
    assert_eq!(microg_cache_dir(), cache.microg_dir());
    assert!(!cache.microg_dir().exists());

    let missing = missing_system_apk(&specs).expect("missing gms APK");
    assert_eq!(missing.module, MODULE_ID);
    assert_eq!(missing.app, SYNTHETIC_PACKAGE);
    assert_eq!(
        missing.path,
        cache.microg_dir().join(format!("{SYNTHETIC_PACKAGE}.apk"))
    );
    assert!(missing.staging.contains("tools/gms/fetch-microg.sh"));
    assert!(
        missing.staging.contains(&missing.path.display().to_string()),
        "{}",
        missing.staging
    );
    assert!(
        !cache.microg_dir().exists(),
        "missing APK check must not create or stage cache files"
    );

    let expected_pair = vec![
        cache.microg_dir().join(format!("{SYNTHETIC_PACKAGE}.apk")),
        cache.microg_dir().join(format!("{VENDING_PACKAGE}.apk")),
    ];
    assert_eq!(system_apks(&specs), expected_pair);
    assert!(
        !cache.microg_dir().exists(),
        "resolving paths must not create or stage cache files"
    );

    cache.stage_file("com.google.android.gms-9.apk");
    let gms10 = cache.stage_file("com.google.android.gms-10.apk");
    let missing = missing_system_apk(&specs).expect("missing vending APK");
    assert_eq!(missing.app, VENDING_PACKAGE);
    assert_eq!(
        missing.path,
        cache.microg_dir().join(format!("{VENDING_PACKAGE}.apk"))
    );
    assert!(missing.staging.contains("tools/gms/fetch-microg.sh"));

    let vending9 = cache.stage_file("com.android.vending-9.apk");
    let vending10 = cache.stage_file("com.android.vending-10.apk");
    cache.stage_file("com.android.vending-bad.apk");
    assert_ne!(vending9, vending10);
    assert_eq!(system_apks(&specs), vec![gms10, vending10]);
    assert!(missing_system_apk(&specs).is_none());
}

#[test]
fn microg_rejects_fcm_config_bad_configs_and_token_leak_before_attach() {
    let cache = CacheEnv::new();
    let mut session = core_session();
    let baseline = snapshot(session.host_mut());
    let secret = "mg0b-secret-token";
    let bad_configs = [
        (json!({"fcm": {"token": secret}}), "profile microg has no FCM token"),
        (json!({"fcm": {}}), "profile microg has no FCM token"),
        (json!({"fcm": {"token": ""}}), "must not be empty"),
        (json!({"fcm": []}), "fcm config must be an object"),
        (json!({"unknown": true}), "unknown config key"),
    ];
    for (config, expected) in bad_configs {
        let value = json!([{
            "id": MODULE_ID,
            "profile": "microg",
            "config": config,
        }]);
        let error = ModuleSpec::parse_list(&value)
            .expect_err("parse_list rejects bad microg config")
            .to_string();
        assert!(error.contains(expected), "{config}: {error}");
        assert!(!error.contains(secret), "parse_list leaked token: {error}");

        let spec = spec_from_json(json!({
            "id": MODULE_ID,
            "profile": "microg",
            "config": config,
        }));
        let error = expect_module_rejected(
            session.attach(std::slice::from_ref(&spec)),
            "attach_session rejects bad microg config",
        );
        assert!(error.contains(expected), "{config}: {error}");
        assert!(!error.contains(secret), "attach leaked token: {error}");
        assert_eq!(
            snapshot(session.host_mut()),
            baseline,
            "bad microg config changed the host: {config}"
        );
    }

    let ordinary = ModuleSpec::parse_list(&json!([{
        "id": MODULE_ID,
        "profile": "scripted",
        "config": {"fcm": {"token": secret}},
    }]))
    .expect("ordinary scripted FCM config is accepted");
    validate_specs(&ordinary).expect("ordinary scripted FCM validates");
    let bad_scripted = ModuleSpec::parse_list(&json!([{
        "id": MODULE_ID,
        "profile": "scripted",
        "config": {"fcm": {"token": ""}},
    }]));
    assert!(bad_scripted.is_err(), "empty token is still rejected");
    assert!(!cache.microg_dir().exists());
    assert_no_microg_installed(&mut session);
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn microg_rejects_mixed_gms_orders_duplicates_and_network_before_staging() {
    let cache = CacheEnv::new();
    let gms_apk = cache.stage_file("com.google.android.gms-10.apk");
    let vending_apk = cache.stage_file("com.android.vending-10.apk");
    let mut session = core_session();
    let baseline = snapshot(session.host_mut());
    let cases = vec![
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": MODULE_ID, "profile": "scripted"}
            ]),
            "mutually exclusive",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "scripted"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "mutually exclusive",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": MODULE_ID, "profile": "stub"}
            ]),
            "mutually exclusive",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "stub"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "mutually exclusive",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "mutually exclusive",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": "network", "profile": "real"}
            ]),
            "offline Session",
        ),
        (
            json!([
                {"id": "network", "profile": "real"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "offline Session",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": "network"}
            ]),
            "offline Session",
        ),
        (
            json!([
                {"id": "network"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "offline Session",
        ),
        (
            json!([
                {"id": MODULE_ID, "profile": "microg"},
                {"id": "network", "profile": "microg"}
            ]),
            "profile microg is not implemented",
        ),
        (
            json!([
                {"id": "network", "profile": "microg"},
                {"id": MODULE_ID, "profile": "microg"}
            ]),
            "profile microg is not implemented",
        ),
    ];
    for (value, expected) in cases {
        let error = ModuleSpec::parse_list(&value)
            .expect_err("invalid spec list is rejected")
            .to_string();
        assert!(error.contains(expected), "{value}: {error}");

        let specs: Vec<ModuleSpec> = value
            .as_array()
            .expect("array")
            .iter()
            .cloned()
            .map(spec_from_json)
            .collect();
        let error = session
            .attach(&specs)
            .expect_err("attach_session rejects invalid combination")
            .to_string();
        assert!(error.contains(expected), "{value}: {error}");
        assert_eq!(
            snapshot(session.host_mut()),
            baseline,
            "rejected combination changed the host: {value}"
        );
    }

    let microg_specs = ModuleSpec::parse_list(&json!([{"id": MODULE_ID, "profile": "microg"}]))
        .expect("valid microg list");
    assert_eq!(system_apks(&microg_specs), vec![gms_apk, vending_apk]);
    assert_no_microg_installed(&mut session);
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn microg_attach_fails_closed_and_exposes_only_off_state() {
    let cache = CacheEnv::new();
    let gms_apk = cache.stage_file("com.google.android.gms-10.apk");
    let vending_apk = cache.stage_file("com.android.vending-10.apk");
    assert!(gms_apk.is_file() && vending_apk.is_file());
    let mut session = core_session();
    let baseline = snapshot(session.host_mut());

    let error = expect_module_rejected(
        session.attach_live(MODULE_ID, Profile::Microg, &ModuleConfig::default()),
        "microg live attach",
    );
    assert!(error.contains("open microG APK"), "{error}");
    assert!(error.contains(SYNTHETIC_PACKAGE), "{error}");
    assert_eq!(
        snapshot(session.host_mut()),
        baseline,
        "failed microg live attach changed the host"
    );
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));

    let specs = ModuleSpec::parse_list(&json!([{"id": MODULE_ID, "profile": "microg"}]))
        .expect("valid microg spec list");
    let error = expect_module_rejected(
        session.attach(&specs),
        "microg launch attach fails closed",
    );
    assert!(error.contains("open microG APK"), "{error}");
    assert!(error.contains(SYNTHETIC_PACKAGE), "{error}");
    assert_eq!(
        snapshot(session.host_mut()),
        baseline,
        "failed launch microg attach changed the host"
    );
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));

    for op in ["status", "set_token", "push"] {
        let error = expect_module_rejected(
            session.control(
                MODULE_ID,
                op,
                &json!({"token": "x", "data": {"k": "v"}}),
            ),
            "microg control refused",
        );
        assert!(error.contains("module is off"), "{op}: {error}");
    }

    let report = gms_report(&session);
    assert!(!report.attached);
    assert_eq!(report.profile, None);
    assert!(
        report
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("module is off")),
        "{:?}",
        report.reason
    );
    assert!(report.details.is_none());

    let row = session
        .registry()
        .verdict_modules()
        .into_iter()
        .find(|row| row.get("id") == Some(&json!(MODULE_ID)))
        .expect("gms verdict row");
    assert_eq!(row.get("state"), Some(&json!("off")));
    assert_eq!(row.get("profile"), Some(&json!("off")));
    assert_eq!(row.get("details"), Some(&JsonValue::Null));
    assert!(row.get("fidelity_label").is_none());
    assert!(!row.to_string().contains("microg"), "{row}");

    assert_no_microg_installed(&mut session);
    assert_eq!(snapshot(session.host_mut()), baseline);
}

#[test]
fn ordinary_scripted_fcm_is_unchanged_and_conflicts_with_microg_backend() {
    let cache = CacheEnv::new();
    let mut session = core_session();
    let spec = spec_from_json(json!({
        "id": MODULE_ID,
        "profile": "scripted",
        "config": {"fcm": {"token": "ordinary-token"}},
    }));
    session
        .attach(&[spec])
        .expect("ordinary scripted FCM attaches");
    assert_eq!(
        session.registry().profile(MODULE_ID),
        Some(Profile::Scripted)
    );
    assert_eq!(gms_report(&session).profile, Some(Profile::Scripted));

    let status = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("ordinary FCM status");
    assert_eq!(status, expected_status(Profile::Scripted, true));
    assert_eq!(status.get("spoofed_signature"), Some(&json!(false)));
    assert!(!status.to_string().contains("microg"));
    assert!(!status.to_string().contains("ordinary-token"));
    with_pms(&mut session, |state| {
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_some());
        assert!(state.lookup(Some(VENDING_PACKAGE)).is_none());
    });
    let before = snapshot(session.host_mut());

    for config in [
        ModuleConfig::default(),
        module_config(&json!({"fcm": {"token": "x"}})),
    ] {
        let error = expect_module_rejected(
            session.attach_live(MODULE_ID, Profile::Microg, &config),
            "microg over scripted is mutually exclusive",
        );
        assert!(error.contains("mutually exclusive"), "{error}");
        assert_eq!(
            snapshot(session.host_mut()),
            before,
            "failed microg switch changed the scripted host"
        );
    }

    let status = session
        .control(MODULE_ID, "status", &JsonValue::Null)
        .expect("scripted remains active");
    assert_eq!(status, expected_status(Profile::Scripted, true));
    let row = session
        .registry()
        .verdict_modules()
        .into_iter()
        .find(|row| row.get("id") == Some(&json!(MODULE_ID)))
        .expect("scripted gms verdict row");
    assert_eq!(row.get("state"), Some(&json!("attached")));
    assert_eq!(row.get("profile"), Some(&json!("scripted")));
    assert!(row.get("fidelity_label").is_none());
    assert!(!row.to_string().contains("microg"));
    assert!(
        !cache.microg_dir().exists(),
        "ordinary FCM did not touch the microg cache"
    );
}

#[test]
fn unused_gms_profiles_never_resolve_or_stage_the_microg_cache() {
    let cache = CacheEnv::new();
    let ordinary = ModuleSpec::parse_list(&json!([{
        "id": MODULE_ID,
        "profile": "scripted",
        "config": {"fcm": {"token": "ordinary"}},
    }]))
    .expect("ordinary gms spec parses");
    validate_specs(&ordinary).expect("ordinary specs valid");
    assert!(system_apks(&ordinary).is_empty());
    assert!(missing_system_apk(&ordinary).is_none());
    assert!(
        !cache.microg_dir().exists(),
        "unused profiles must not create or read the microg cache"
    );

    let mut session = core_session();
    session.attach(&ordinary).expect("ordinary specs attach");
    with_pms(&mut session, |state| {
        assert!(state.lookup(Some(SYNTHETIC_PACKAGE)).is_some());
        assert!(state.lookup(Some(VENDING_PACKAGE)).is_none());
    });
    assert!(!cache.microg_dir().exists());

    let microg = ModuleSpec::parse_list(&json!([{"id": MODULE_ID, "profile": "microg"}]))
        .expect("microg spec parses");
    validate_specs(&microg).expect("microg spec validates without cache access");
    assert!(
        !cache.microg_dir().exists(),
        "validation must not read or create the microg cache"
    );
    let _ = system_apks(&microg);
    let missing = missing_system_apk(&microg).expect("missing microg pair");
    assert!(missing.staging.contains("tools/gms/fetch-microg.sh"));
    assert!(
        !cache.microg_dir().exists(),
        "resolution must not stage or create the microg cache"
    );

    let gms_apk = cache.stage_file("com.google.android.gms-10.apk");
    let vending_apk = cache.stage_file("com.android.vending-10.apk");
    let before: Vec<_> = std::fs::read_dir(cache.microg_dir())
        .expect("microg cache dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert!(system_apks(&ordinary).is_empty());
    assert!(missing_system_apk(&ordinary).is_none());
    let after: Vec<_> = std::fs::read_dir(cache.microg_dir())
        .expect("microg cache dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(before, after);
    assert!(gms_apk.is_file() && vending_apk.is_file());
}
