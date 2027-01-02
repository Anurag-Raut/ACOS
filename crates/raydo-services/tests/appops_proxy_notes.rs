//! MG4: `IAppOpsService` proxy operations with `AttributionSource` chains.
//!
//! These tests cover the Android 14 r75 proxy caller checks, one-hop chain
//! validation, delegated authority, both grant decisions, matching finish
//! cleanup, and the no-partial-start rule. The wire test round-trips a real
//! nested `AttributionSource` / `AttributionSourceState` parcel through
//! [`ServiceHost`].

use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::binder::BinderId;
use raydo_parcel::Parcel;
use raydo_services::declared::{
    AppOpStart, AppOpsService, AppOpsState, MODE_ALLOWED, MODE_ERRORED,
};
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, EX_SECURITY};
use raydo_services::host::{ServiceHost, ServiceObject};
use raydo_services::permissions::PermissionStore;
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceError;

const IFACE: &str = "com.android.internal.app.IAppOpsService";
const PROXY_UID: i32 = 10_192;
const PROXIED_UID: i32 = 10_193;
const PROXY_PKG: &str = "dev.acos.fixtures.proxy";
const PROXIED_PKG: &str = "dev.acos.fixtures.proxied";
const FINE: &str = "android.permission.ACCESS_FINE_LOCATION";
const WAKE_LOCK: &str = "android.permission.WAKE_LOCK";
const WAKE_LOCK_OP: i32 = 40;
const FINE_OP: i32 = 1;
const CALLER_PID: i32 = 2000;

struct IdentityGuard;

impl IdentityGuard {
    fn as_uid(uid: u32) -> Self {
        Self::as_identity(uid, CALLER_PID)
    }

    fn as_identity(uid: u32, pid: i32) -> Self {
        raydo_parcel::push_calling_identity(uid, pid);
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

fn hop_with_pid(
    class: &str,
    pid: i32,
    uid: i32,
    package: Option<&str>,
    tag: Option<&str>,
    next: Value,
) -> Parcelable {
    Parcelable::ordered(
        class,
        vec![
            Value::Int(0),
            Value::Int(pid),
            Value::Int(uid),
            Value::Str(package.map(str::to_string)),
            Value::Str(tag.map(str::to_string)),
            Value::Binder(None),
            Value::StringArray(None),
            next,
        ],
    )
}

fn hop(
    class: &str,
    uid: i32,
    package: Option<&str>,
    tag: Option<&str>,
    next: Value,
) -> Parcelable {
    hop_with_pid(class, CALLER_PID, uid, package, tag, next)
}

fn attribution_source_with_pid(
    pid: i32,
    uid: i32,
    package: Option<&str>,
    tag: Option<&str>,
    next: Option<(i32, Option<&str>, Option<&str>)>,
) -> Value {
    let next_value = match next {
        None => Value::List(None),
        Some((uid, package, tag)) => Value::List(Some(vec![Value::Parcelable(hop(
            "android.content.AttributionSourceState",
            uid,
            package,
            tag,
            Value::List(None),
        ))])),
    };
    Value::TypedObject(hop_with_pid(
        "android.content.AttributionSource",
        pid,
        uid,
        package,
        tag,
        next_value,
    ))
}

fn attribution_source(
    uid: i32,
    package: Option<&str>,
    tag: Option<&str>,
    next: Option<(i32, Option<&str>, Option<&str>)>,
) -> Value {
    attribution_source_with_pid(CALLER_PID, uid, package, tag, next)
}

fn valid_source() -> Value {
    attribution_source(
        PROXY_UID,
        Some(PROXY_PKG),
        Some("proxy-tag"),
        Some((PROXIED_UID, Some(PROXIED_PKG), Some("proxied-tag"))),
    )
}

fn note_proxy_args(code: i32, source: Value, skip: bool) -> Vec<Value> {
    vec![
        Value::Int(code),
        source,
        Value::Bool(false),
        Value::Str(None),
        Value::Bool(false),
        Value::Bool(skip),
    ]
}

fn start_proxy_args(
    token: u64,
    code: i32,
    source: Value,
    skip: bool,
    proxy_flags: i32,
    proxied_flags: i32,
    chain_id: i32,
) -> Vec<Value> {
    vec![
        Value::Binder(Some(BinderId(token))),
        Value::Int(code),
        source,
        Value::Bool(false),
        Value::Bool(false),
        Value::Str(None),
        Value::Bool(false),
        Value::Bool(skip),
        Value::Int(proxy_flags),
        Value::Int(proxied_flags),
        Value::Int(chain_id),
    ]
}

fn finish_proxy_args(token: u64, code: i32, source: Value, skip: bool) -> Vec<Value> {
    vec![
        Value::Binder(Some(BinderId(token))),
        Value::Int(code),
        source,
        Value::Bool(skip),
    ]
}

fn parse_noted_op(value: &Value) -> (u8, i32, i32, Option<String>, Option<String>) {
    let parcelable = value.as_parcelable().expect("typed parcelable value");
    assert_eq!(parcelable.class(), Some("android.app.SyncNotedAppOp"));
    let fields = parcelable.fields().expect("ordered fields");
    assert_eq!(fields.len(), 5, "SyncNotedAppOp field count");
    let Value::Byte(flags) = fields[0] else {
        panic!("flags field is {:?}", fields[0]);
    };
    let mode = fields[1].as_int().expect("mode field");
    let code = fields[2].as_int().expect("op code field");
    let string_field = |value: &Value| match value {
        Value::Str(text) => text.clone(),
        other => panic!("expected Str field, got {other:?}"),
    };
    (
        flags as u8,
        mode,
        code,
        string_field(&fields[3]),
        string_field(&fields[4]),
    )
}

fn live_store(
    primary_grants: &[&str],
    downstream_grants: &[&str],
) -> Arc<Mutex<PermissionStore>> {
    let mut store = PermissionStore::new();
    store.set_install_time(PROXY_PKG, &[]);
    store.set_uid_grants(vec![
        (PROXY_UID, PROXY_PKG.to_string(), Vec::new()),
        (
            PROXIED_UID,
            PROXIED_PKG.to_string(),
            downstream_grants.iter().map(|p| (*p).to_string()).collect(),
        ),
    ]);
    for permission in primary_grants {
        store.grant(permission);
    }
    Arc::new(Mutex::new(store))
}

fn service(
    primary_grants: &[&str],
    downstream_grants: &[&str],
) -> (Arc<Mutex<AppOpsState>>, AppOpsService, Arc<Mutex<PermissionStore>>) {
    let state = Arc::new(Mutex::new(AppOpsState::new()));
    let store = live_store(primary_grants, downstream_grants);
    let svc = AppOpsService::with_store(Arc::clone(&state), Arc::clone(&store));
    (state, svc, store)
}

fn direct_call(
    svc: &mut AppOpsService,
    name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    svc.call(IFACE, method(name), args).map(|result| result.reply)
}

fn wire_call(
    host: &mut ServiceHost,
    name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = host
        .check_service("appops")
        .expect("service lookup")
        .expect("appops is registered by the core registry");
    let m = method(name);
    let mut data = raydo_services::codec::build_request(IFACE, m, args).expect("request encodes");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, m.code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    let exception = reply.read_int32().unwrap_or(0);
    assert_eq!(exception, 0, "{IFACE}::{name} returned ok");
    let mut values = Vec::new();
    for op in &m.reply {
        values.push(raydo_services::codec::read_op(&mut reply, op).expect("reply decodes"));
    }
    Ok(values)
}

fn expect_android_error(result: Result<Vec<Value>, ServiceError>, expected: i32, context: &str) {
    match result {
        Err(ServiceError::Android { code, .. }) => assert_eq!(code, expected, "{context}"),
        other => panic!("{context}: expected Android exception {expected}, got {other:?}"),
    }
}

fn expect_bad_request(result: Result<Vec<Value>, ServiceError>, name: &str) {
    match result {
        Err(ServiceError::BadRequest {
            interface,
            method: rejected,
            ..
        }) => {
            assert_eq!(interface, IFACE);
            assert_eq!(rejected, name);
        }
        other => panic!("{name}: expected BadRequest, got {other:?}"),
    }
}

#[test]
fn valid_proxy_pair_notes_starts_both_actors_and_finishes_cleanup() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);

    let noted = direct_call(
        &mut svc,
        "noteProxyOperation",
        &note_proxy_args(WAKE_LOCK_OP, valid_source(), false),
    )
    .expect("noteProxyOperation replies");
    let (flags, mode, code, tag, package) = parse_noted_op(&noted[0]);
    assert_eq!(flags, 0x0c);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(code, WAKE_LOCK_OP);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some(PROXIED_PKG));

    let started = direct_call(
        &mut svc,
        "startProxyOperation",
        &start_proxy_args(0x41, WAKE_LOCK_OP, valid_source(), false, 0, 0, -1),
    )
    .expect("startProxyOperation replies");
    let (flags, mode, code, tag, package) = parse_noted_op(&started[0]);
    assert_eq!(flags, 0x0c);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(code, WAKE_LOCK_OP);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some(PROXIED_PKG));
    assert_eq!(
        state.lock().unwrap().active_starts,
        vec![
            AppOpStart {
                token: BinderId(0x41),
                code: WAKE_LOCK_OP,
                uid: PROXY_UID,
                package: PROXY_PKG.to_string(),
                attribution_tag: Some("proxy-tag".to_string()),
            },
            AppOpStart {
                token: BinderId(0x41),
                code: WAKE_LOCK_OP,
                uid: PROXIED_UID,
                package: PROXIED_PKG.to_string(),
                attribution_tag: Some("proxied-tag".to_string()),
            },
        ]
    );

    let finished = direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(0x41, WAKE_LOCK_OP, valid_source(), false),
    )
    .expect("finishProxyOperation replies");
    assert!(finished.is_empty());
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn proxy_operations_round_trip_through_service_host_wire() {
    let mut host = ServiceHost::new();
    raydo_services::registry::install(&mut host);
    {
        let store = host.permission_store().expect("session permission table");
        let mut store = store.lock().unwrap();
        store.set_install_time(PROXY_PKG, &[]);
        store.set_uid_grants(vec![
            (PROXY_UID, PROXY_PKG.to_string(), Vec::new()),
            (
                PROXIED_UID,
                PROXIED_PKG.to_string(),
                vec![WAKE_LOCK.to_string()],
            ),
        ]);
        store.grant(WAKE_LOCK);
    }
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);

    let noted = wire_call(
        &mut host,
        "noteProxyOperation",
        &note_proxy_args(WAKE_LOCK_OP, valid_source(), false),
    )
    .expect("noteProxyOperation wire reply");
    let (_, mode, code, tag, package) = parse_noted_op(&noted[0]);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(code, WAKE_LOCK_OP);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some(PROXIED_PKG));

    let started = wire_call(
        &mut host,
        "startProxyOperation",
        &start_proxy_args(0x52, WAKE_LOCK_OP, valid_source(), false, 0x1, 0x4, 7),
    )
    .expect("startProxyOperation wire reply");
    let (_, mode, _, tag, package) = parse_noted_op(&started[0]);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some(PROXIED_PKG));

    let finished = wire_call(
        &mut host,
        "finishProxyOperation",
        &finish_proxy_args(0x52, WAKE_LOCK_OP, valid_source(), false),
    )
    .expect("finishProxyOperation wire reply");
    assert!(finished.is_empty());

    let spoofed = attribution_source(
        PROXIED_UID,
        Some(PROXIED_PKG),
        Some("proxied-tag"),
        Some((PROXIED_UID, Some(PROXIED_PKG), Some("proxied-tag"))),
    );
    expect_android_error(
        wire_call(
            &mut host,
            "noteProxyOperation",
            &note_proxy_args(WAKE_LOCK_OP, spoofed, false),
        ),
        EX_SECURITY,
        "spoofed proxy UID on the wire",
    );
}

#[test]
fn spoofed_proxy_uid_is_rejected_before_any_state_change() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
    let spoofed = attribution_source(
        10_999,
        Some(PROXY_PKG),
        Some("proxy-tag"),
        Some((PROXIED_UID, Some(PROXIED_PKG), Some("proxied-tag"))),
    );

    for (name, args) in [
        (
            "noteProxyOperation",
            note_proxy_args(WAKE_LOCK_OP, spoofed.clone(), false),
        ),
        (
            "startProxyOperation",
            start_proxy_args(0x60, WAKE_LOCK_OP, spoofed.clone(), false, 0, 0, -1),
        ),
        (
            "finishProxyOperation",
            finish_proxy_args(0x60, WAKE_LOCK_OP, spoofed, false),
        ),
    ] {
        expect_android_error(
            direct_call(&mut svc, name, &args),
            EX_SECURITY,
            name,
        );
    }
    let state = state.lock().unwrap();
    assert!(state.notes.is_empty());
    assert!(state.active_starts.is_empty());
}

#[test]
fn denied_downstream_uid_returns_proxied_mode_and_never_partially_starts() {
    let (state, mut svc, store) = service(&[FINE], &[]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
    assert_eq!(
        store.lock().unwrap().check_uid_permission(PROXY_UID as u32, FINE),
        raydo_services::permissions::PERMISSION_GRANTED
    );
    assert_eq!(
        store.lock().unwrap().check_uid_permission(PROXIED_UID as u32, FINE),
        raydo_services::permissions::PERMISSION_DENIED
    );

    let noted = direct_call(
        &mut svc,
        "noteProxyOperation",
        &note_proxy_args(FINE_OP, valid_source(), false),
    )
    .expect("noteProxyOperation replies");
    let (_, mode, _, tag, package) = parse_noted_op(&noted[0]);
    assert_eq!(mode, MODE_ERRORED);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some(PROXIED_PKG));

    let started = direct_call(
        &mut svc,
        "startProxyOperation",
        &start_proxy_args(0x70, FINE_OP, valid_source(), false, 0, 0, -1),
    )
    .expect("startProxyOperation replies");
    let (_, mode, _, tag, package) = parse_noted_op(&started[0]);
    assert_eq!(mode, MODE_ERRORED);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some(PROXIED_PKG));
    assert!(
        state.lock().unwrap().active_starts.is_empty(),
        "proxy rejection after the dry run must not leave a proxy start"
    );

    let finished = direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(0x70, FINE_OP, valid_source(), false),
    )
    .expect("finishProxyOperation replies");
    assert!(finished.is_empty());
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn missing_and_unsupported_attribution_chains_are_bad_requests() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
    let missing = attribution_source(
        PROXY_UID,
        Some(PROXY_PKG),
        Some("proxy-tag"),
        None,
    );
    for (name, args) in [
        (
            "noteProxyOperation",
            note_proxy_args(WAKE_LOCK_OP, missing.clone(), false),
        ),
        (
            "startProxyOperation",
            start_proxy_args(0x80, WAKE_LOCK_OP, missing.clone(), false, 0, 0, -1),
        ),
        (
            "finishProxyOperation",
            finish_proxy_args(0x80, WAKE_LOCK_OP, missing, false),
        ),
    ] {
        expect_bad_request(direct_call(&mut svc, name, &args), name);
    }

    let third = hop(
        "android.content.AttributionSourceState",
        10_194,
        Some("dev.acos.fixtures.third"),
        None,
        Value::List(None),
    );
    let second = hop(
        "android.content.AttributionSourceState",
        PROXIED_UID,
        Some(PROXIED_PKG),
        Some("proxied-tag"),
        Value::List(Some(vec![Value::Parcelable(third)])),
    );
    let multi_hop = Value::TypedObject(hop(
        "android.content.AttributionSource",
        PROXY_UID,
        Some(PROXY_PKG),
        Some("proxy-tag"),
        Value::List(Some(vec![Value::Parcelable(second)])),
    ));
    expect_bad_request(
        direct_call(
            &mut svc,
            "noteProxyOperation",
            &note_proxy_args(WAKE_LOCK_OP, multi_hop, false),
        ),
        "noteProxyOperation",
    );
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn wrong_token_or_finish_mismatch_keeps_starts_open_until_matching_finish() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);

    direct_call(
        &mut svc,
        "startProxyOperation",
        &start_proxy_args(0x50, WAKE_LOCK_OP, valid_source(), false, 0, 0, -1),
    )
    .expect("startProxyOperation replies");
    assert_eq!(state.lock().unwrap().active_starts.len(), 2);

    for args in [
        finish_proxy_args(0x51, WAKE_LOCK_OP, valid_source(), false),
        finish_proxy_args(0x50, WAKE_LOCK_OP + 1, valid_source(), false),
        finish_proxy_args(
            0x50,
            WAKE_LOCK_OP,
            attribution_source(
                PROXY_UID,
                Some("dev.raydo.forged"),
                Some("proxy-tag"),
                Some((PROXIED_UID, Some(PROXIED_PKG), Some("proxied-tag"))),
            ),
            false,
        ),
    ] {
        let finished = direct_call(&mut svc, "finishProxyOperation", &args)
            .expect("finishProxyOperation replies");
        assert!(finished.is_empty());
        assert_eq!(
            state.lock().unwrap().active_starts.len(),
            2,
            "non-matching finish must keep both starts open: {args:?}"
        );
    }

    // A finish with the wrong proxied tag still closes the matching proxy
    // actor and leaves only the proxied start open.
    direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(
            0x50,
            WAKE_LOCK_OP,
            attribution_source(
                PROXY_UID,
                Some(PROXY_PKG),
                Some("proxy-tag"),
                Some((PROXIED_UID, Some(PROXIED_PKG), Some("wrong-tag"))),
            ),
            false,
        ),
    )
    .expect("mismatched proxied tag finish replies");
    let remaining = state.lock().unwrap().active_starts.clone();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].uid, PROXIED_UID);

    direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(0x50, WAKE_LOCK_OP, valid_source(), false),
    )
    .expect("matching finish replies");
    assert!(state.lock().unwrap().active_starts.is_empty());

    direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(0x50, WAKE_LOCK_OP, valid_source(), false),
    )
    .expect("repeated finish is a no-op");
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn untrusted_skip_is_rejected_and_trusted_skip_tracks_only_proxied() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    {
        let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
        for (name, args) in [
            (
                "noteProxyOperation",
                note_proxy_args(WAKE_LOCK_OP, valid_source(), true),
            ),
            (
                "startProxyOperation",
                start_proxy_args(0x90, WAKE_LOCK_OP, valid_source(), true, 0, 0, -1),
            ),
            (
                "finishProxyOperation",
                finish_proxy_args(0x90, WAKE_LOCK_OP, valid_source(), true),
            ),
        ] {
            expect_android_error(direct_call(&mut svc, name, &args), EX_SECURITY, name);
        }
        assert!(state.lock().unwrap().active_starts.is_empty());
    }

    let _system = IdentityGuard::as_uid(1000);
    let system_source = attribution_source(
        1000,
        Some("android"),
        None,
        Some((PROXIED_UID, Some(PROXIED_PKG), Some("proxied-tag"))),
    );
    let noted = direct_call(
        &mut svc,
        "noteProxyOperation",
        &note_proxy_args(WAKE_LOCK_OP, system_source.clone(), true),
    )
    .expect("trusted skip note replies");
    let (_, mode, _, tag, package) = parse_noted_op(&noted[0]);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some(PROXIED_PKG));

    direct_call(
        &mut svc,
        "startProxyOperation",
        &start_proxy_args(0x91, WAKE_LOCK_OP, system_source.clone(), true, 0, 0, -1),
    )
    .expect("trusted skip start replies");
    assert_eq!(
        state.lock().unwrap().active_starts,
        vec![AppOpStart {
            token: BinderId(0x91),
            code: WAKE_LOCK_OP,
            uid: PROXIED_UID,
            package: PROXIED_PKG.to_string(),
            attribution_tag: Some("proxied-tag".to_string()),
        }]
    );

    direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(0x91, WAKE_LOCK_OP, system_source, true),
    )
    .expect("trusted skip finish replies");
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn invalid_flags_chain_ids_and_malformed_arguments_are_rejected() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);

    for args in [
        start_proxy_args(0xa0, WAKE_LOCK_OP, valid_source(), false, 0x10, 0, -1),
        start_proxy_args(0xa0, WAKE_LOCK_OP, valid_source(), false, -1, 0, -1),
        start_proxy_args(0xa0, WAKE_LOCK_OP, valid_source(), false, 0, 0x10, -1),
        start_proxy_args(0xa0, WAKE_LOCK_OP, valid_source(), false, 0, 0, -2),
    ] {
        expect_bad_request(
            direct_call(&mut svc, "startProxyOperation", &args),
            "startProxyOperation",
        );
    }
    let valid = direct_call(
        &mut svc,
        "startProxyOperation",
        &start_proxy_args(0xa1, WAKE_LOCK_OP, valid_source(), false, 0x0f, 0x0f, 12),
    )
    .expect("valid flags and chain id are accepted");
    assert_eq!(parse_noted_op(&valid[0]).1, MODE_ALLOWED);
    direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(0xa1, WAKE_LOCK_OP, valid_source(), false),
    )
    .expect("finish replies");
    assert!(state.lock().unwrap().active_starts.is_empty());

    for (name, args) in [
        ("noteProxyOperation", vec![]),
        (
            "noteProxyOperation",
            vec![
                Value::Int(WAKE_LOCK_OP),
                Value::Int(7),
                Value::Bool(false),
                Value::Str(None),
                Value::Bool(false),
                Value::Bool(false),
            ],
        ),
        (
            "noteProxyOperation",
            vec![
                Value::Int(WAKE_LOCK_OP),
                valid_source(),
                Value::Int(1),
                Value::Str(None),
                Value::Bool(false),
                Value::Bool(false),
            ],
        ),
        (
            "startProxyOperation",
            vec![
                Value::Binder(None),
                Value::Int(WAKE_LOCK_OP),
                valid_source(),
                Value::Bool(false),
                Value::Bool(false),
                Value::Str(None),
                Value::Bool(false),
                Value::Bool(false),
                Value::Int(0),
                Value::Int(0),
                Value::Int(-1),
            ],
        ),
        (
            "finishProxyOperation",
            vec![
                Value::Binder(Some(BinderId(0xa2))),
                Value::Int(WAKE_LOCK_OP),
                valid_source(),
                Value::Str(None),
            ],
        ),
    ] {
        expect_bad_request(direct_call(&mut svc, name, &args), name);
    }

    for bad in [-1, 148, i32::MAX] {
        for (name, args) in [
            (
                "noteProxyOperation",
                note_proxy_args(bad, valid_source(), false),
            ),
            (
                "startProxyOperation",
                start_proxy_args(0xa3, bad, valid_source(), false, 0, 0, -1),
            ),
            (
                "finishProxyOperation",
                finish_proxy_args(0xa3, bad, valid_source(), false),
            ),
        ] {
            expect_android_error(
                direct_call(&mut svc, name, &args),
                EX_ILLEGAL_ARGUMENT,
                &format!("{name}({bad})"),
            );
        }
    }
}

#[test]
fn invalid_actor_package_returns_errored_and_tracks_nothing() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
    let forged = attribution_source(
        PROXY_UID,
        Some(PROXY_PKG),
        Some("proxy-tag"),
        Some((PROXIED_UID, Some("dev.raydo.forged"), Some("proxied-tag"))),
    );

    let noted = direct_call(
        &mut svc,
        "noteProxyOperation",
        &note_proxy_args(WAKE_LOCK_OP, forged.clone(), false),
    )
    .expect("noteProxyOperation replies");
    let (_, mode, _, tag, package) = parse_noted_op(&noted[0]);
    assert_eq!(mode, MODE_ERRORED);
    assert_eq!(tag.as_deref(), Some("proxied-tag"));
    assert_eq!(package.as_deref(), Some("dev.raydo.forged"));

    let started = direct_call(
        &mut svc,
        "startProxyOperation",
        &start_proxy_args(0xb0, WAKE_LOCK_OP, forged.clone(), false, 0, 0, -1),
    )
    .expect("startProxyOperation replies");
    let (_, mode, _, _, _) = parse_noted_op(&started[0]);
    assert_eq!(mode, MODE_ERRORED);
    assert!(state.lock().unwrap().active_starts.is_empty());

    let finished = direct_call(
        &mut svc,
        "finishProxyOperation",
        &finish_proxy_args(0xb0, WAKE_LOCK_OP, forged, false),
    )
    .expect("finishProxyOperation replies");
    assert!(finished.is_empty());
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn runtime_access_message_config_disables_collection_and_round_trips() {
    let mut host = ServiceHost::new();
    raydo_services::registry::install(&mut host);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
    let noted = Value::TypedObject(raydo_services::parcelable::sync_noted_app_op(
        MODE_ALLOWED,
        FINE_OP,
        Some("proxied-tag"),
        Some(PROXIED_PKG),
    ));
    let reply = wire_call(
        &mut host,
        "reportRuntimeAppOpAccessMessageAndGetConfig",
        &[
            Value::Str(Some(PROXY_PKG.to_string())),
            noted,
            Value::Str(Some("stack".to_string())),
        ],
    )
    .expect("reportRuntimeAppOpAccessMessageAndGetConfig replies");
    let parcelable = reply[0].as_parcelable().expect("typed config reply");
    assert_eq!(
        parcelable.class(),
        Some("com.android.internal.app.MessageSamplingConfig")
    );
    assert_eq!(
        parcelable.fields().expect("ordered config fields"),
        &[
            Value::Int(-1),
            Value::Int(0),
            Value::Long(i64::MAX),
        ]
    );
}

fn source_with_matching_proxied(pid: i32, uid: i32, package: Option<&str>, tag: Option<&str>) -> Value {
    attribution_source_with_pid(
        pid,
        uid,
        package,
        tag,
        Some((PROXIED_UID, Some(PROXIED_PKG), Some("proxied-tag"))),
    )
}

#[test]
fn proc_status_nspid_parser_accepts_only_one_complete_positive_list() {
    use raydo_services::declared::proc_status_has_nspid;
    let status = "Name:\tdalvikvm64\nPid:\t12345\nNSpid:\t12345\t2\t1\nPPid:\t1\n";
    assert!(proc_status_has_nspid(status, 12345, 12345));
    assert!(proc_status_has_nspid(status, 12345, 2));
    assert!(proc_status_has_nspid(status, 12345, 1));
    assert!(!proc_status_has_nspid(status, 12345, 3));
    assert!(!proc_status_has_nspid(status, 999, 2));
    assert!(!proc_status_has_nspid(status, 12345, 0));
    assert!(!proc_status_has_nspid(status, 12345, -1));
    assert!(!proc_status_has_nspid("Pid:\t99\n", 99, 99));
    assert!(!proc_status_has_nspid("NSpid:\t12345\n", 12345, 2345));
    assert!(!proc_status_has_nspid("nspid:\t12345\t2\n", 12345, 2));
    assert!(!proc_status_has_nspid("NSpid:\t12345\tbad\t2\n", 12345, 2));
    assert!(!proc_status_has_nspid("NSpid:\t12345\t0\t2\n", 12345, 2));
    assert!(!proc_status_has_nspid("NSpid:\t12345\t-2\t2\n", 12345, 2));
    assert!(!proc_status_has_nspid(
        "NSpid:\t12345\t2\nNSpid:\t12345\t2\n",
        12345,
        2
    ));
    assert!(!proc_status_has_nspid("NSpid:\t12345\t2\n", 0, 2));
}

#[test]
fn proxy_operations_accept_inner_namespace_pid_and_reject_forged_pid() {
    use raydo_services::declared::proc_status_has_nspid;
    use std::io::{BufRead, BufReader};

    let mut cmd = std::process::Command::new("unshare");
    cmd.args([
        "--user",
        "--map-root-user",
        "--pid",
        "--fork",
        "--",
        "sh",
        "-c",
        "while IFS= read -r line; do case \"$line\" in NSpid:*) printf '%s\\n' \"$line\"; break;; esac; done < /proc/self/status; exec sleep 30",
    ]);
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::null());
    let mut child = cmd
        .spawn()
        .expect("unshare must start for the inner namespace PID test");
    let line = {
        let stdout = child.stdout.take().expect("unshare stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let read = reader
            .read_line(&mut line)
            .expect("read NSpid line from unshare child");
        assert!(read > 0, "unshare child produced no NSpid line: {line:?}");
        line
    };
    let nspid = line
        .trim()
        .strip_prefix("NSpid:")
        .unwrap_or_else(|| panic!("unexpected unshare status line: {line:?}"));
    let mut parts = nspid.split_whitespace();
    let host_pid = parts
        .next()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or_else(|| panic!("missing outer NSpid: {line:?}"));
    let inner_pid = parts
        .next()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or_else(|| panic!("missing inner NSpid: {line:?}"));
    assert_ne!(host_pid, inner_pid, "NSpid must show two namespaces: {line:?}");
    let status = std::fs::read_to_string(format!("/proc/{host_pid}/status"))
        .unwrap_or_else(|e| panic!("read /proc/{host_pid}/status: {e}"));
    assert!(
        proc_status_has_nspid(&status, host_pid, inner_pid),
        "the nested process must expose its inner pid in NSpid: {line:?}"
    );

    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    {
        let _caller = IdentityGuard::as_identity(PROXY_UID as u32, host_pid);
        let inner = source_with_matching_proxied(
            inner_pid,
            PROXY_UID,
            Some(PROXY_PKG),
            Some("proxy-tag"),
        );
        let noted = direct_call(
            &mut svc,
            "noteProxyOperation",
            &note_proxy_args(WAKE_LOCK_OP, inner, false),
        )
        .expect("inner-namespace pid is the calling process");
        assert_eq!(parse_noted_op(&noted[0]).1, MODE_ALLOWED);
        assert_eq!(state.lock().unwrap().notes.len(), 2);

        let forged = source_with_matching_proxied(
            inner_pid + 1,
            PROXY_UID,
            Some(PROXY_PKG),
            Some("proxy-tag"),
        );
        expect_android_error(
            direct_call(
                &mut svc,
                "noteProxyOperation",
                &note_proxy_args(WAKE_LOCK_OP, forged, false),
            ),
            EX_SECURITY,
            "forged pid is rejected",
        );
        assert_eq!(state.lock().unwrap().notes.len(), 2);
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[test]
fn proxy_operations_reject_mismatched_outer_caller_pid_before_state_change() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
    direct_call(
        &mut svc,
        "startProxyOperation",
        &start_proxy_args(0xc0, WAKE_LOCK_OP, valid_source(), false, 0, 0, -1),
    )
    .expect("valid start seeds state");
    let notes_before = state.lock().unwrap().notes.clone();
    let starts_before = state.lock().unwrap().active_starts.clone();
    assert_eq!(starts_before.len(), 2);

    let wrong_pid = source_with_matching_proxied(
        CALLER_PID + 1,
        PROXY_UID,
        Some(PROXY_PKG),
        Some("proxy-tag"),
    );
    for (name, args) in [
        (
            "noteProxyOperation",
            note_proxy_args(WAKE_LOCK_OP, wrong_pid.clone(), false),
        ),
        (
            "startProxyOperation",
            start_proxy_args(0xc1, WAKE_LOCK_OP, wrong_pid.clone(), false, 0, 0, -1),
        ),
        (
            "finishProxyOperation",
            finish_proxy_args(0xc0, WAKE_LOCK_OP, wrong_pid, false),
        ),
    ] {
        expect_android_error(direct_call(&mut svc, name, &args), EX_SECURITY, name);
    }
    let state = state.lock().unwrap();
    assert_eq!(state.notes, notes_before);
    assert_eq!(state.active_starts, starts_before);
}

#[test]
fn proxy_operations_accept_invalid_pid_and_one_way_and_enforce_system_pid() {
    let (state, mut svc, _store) = service(&[WAKE_LOCK], &[WAKE_LOCK]);
    {
        let _caller = IdentityGuard::as_uid(PROXY_UID as u32);
        let invalid_pid = source_with_matching_proxied(
            -1,
            PROXY_UID,
            Some(PROXY_PKG),
            Some("proxy-tag"),
        );
        let noted = direct_call(
            &mut svc,
            "noteProxyOperation",
            &note_proxy_args(WAKE_LOCK_OP, invalid_pid.clone(), false),
        )
        .expect("invalid source pid is accepted");
        assert_eq!(parse_noted_op(&noted[0]).1, MODE_ALLOWED);
        direct_call(
            &mut svc,
            "startProxyOperation",
            &start_proxy_args(0xd0, WAKE_LOCK_OP, invalid_pid.clone(), false, 0, 0, -1),
        )
        .expect("start with invalid source pid is accepted");
        assert_eq!(state.lock().unwrap().active_starts.len(), 2);
        direct_call(
            &mut svc,
            "finishProxyOperation",
            &finish_proxy_args(0xd0, WAKE_LOCK_OP, invalid_pid, false),
        )
        .expect("finish with invalid source pid is accepted");
        assert!(state.lock().unwrap().active_starts.is_empty());
    }
    {
        let _caller = IdentityGuard::as_identity(PROXY_UID as u32, 0);
        let oneway = source_with_matching_proxied(
            CALLER_PID + 7,
            PROXY_UID,
            Some(PROXY_PKG),
            Some("proxy-tag"),
        );
        direct_call(
            &mut svc,
            "noteProxyOperation",
            &note_proxy_args(WAKE_LOCK_OP, oneway.clone(), false),
        )
        .expect("one-way call accepts the source pid");
        direct_call(
            &mut svc,
            "startProxyOperation",
            &start_proxy_args(0xd1, WAKE_LOCK_OP, oneway.clone(), false, 0, 0, -1),
        )
        .expect("one-way start accepts the source pid");
        assert_eq!(state.lock().unwrap().active_starts.len(), 2);
        direct_call(
            &mut svc,
            "finishProxyOperation",
            &finish_proxy_args(0xd1, WAKE_LOCK_OP, oneway, false),
        )
        .expect("one-way finish accepts the source pid");
        assert!(state.lock().unwrap().active_starts.is_empty());
    }
    {
        let _caller = IdentityGuard::as_uid(1000);
        let wrong_system_pid = source_with_matching_proxied(
            CALLER_PID + 1,
            1000,
            Some("android"),
            None,
        );
        expect_android_error(
            direct_call(
                &mut svc,
                "noteProxyOperation",
                &note_proxy_args(WAKE_LOCK_OP, wrong_system_pid.clone(), true),
            ),
            EX_SECURITY,
            "system caller still enforces pid",
        );
        let invalid_system_pid =
            source_with_matching_proxied(-1, 1000, Some("android"), None);
        let noted = direct_call(
            &mut svc,
            "noteProxyOperation",
            &note_proxy_args(WAKE_LOCK_OP, invalid_system_pid, true),
        )
        .expect("system caller with invalid pid is accepted");
        assert_eq!(parse_noted_op(&noted[0]).1, MODE_ALLOWED);
    }
}
