//! MG3: direct `IAppOpsService` notes and starts.
//!
//! The wire reply is `android.app.SyncNotedAppOp` (`DataClass` AIDL parcelable):
//! one typed-object presence marker from `writeTypedObject`, then a flag byte
//! (`0x4` tag, `0x8` package), mode, op code and the optional strings. These
//! tests exercise the real AIDL round trip through [`ServiceHost`] and the live
//! `PermissionStore`, plus the raw parcel bytes.

use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::binder::BinderId;
use raydo_parcel::Parcel;
use raydo_services::declared::{
    AppOpStart, AppOpsService, AppOpsState, MODE_ALLOWED, MODE_ERRORED, MODE_IGNORED,
    PERMISSION_DENIED,
};
use raydo_services::exception::EX_ILLEGAL_ARGUMENT;
use raydo_services::host::{ServiceHost, ServiceObject};
use raydo_services::parcelable;
use raydo_services::permissions::PermissionStore;
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceError;

const IFACE: &str = "com.android.internal.app.IAppOpsService";
const APP_UID: i32 = 10_192;
const PKG: &str = "dev.acos.fixtures.helloviews";
const CAMERA: &str = "android.permission.CAMERA";

struct IdentityGuard;

impl IdentityGuard {
    fn app() -> Self {
        Self::as_uid(APP_UID as u32)
    }

    fn as_uid(uid: u32) -> Self {
        raydo_parcel::push_calling_identity(uid, 2000);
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

fn set_grant(host: &ServiceHost, permission: &str, granted: bool) {
    let store = store_of(host);
    let mut store = store.lock().unwrap();
    if granted {
        store.grant(permission);
    } else {
        store.revoke(permission);
    }
}

fn wire_call(
    host: &mut ServiceHost,
    method_name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = host
        .check_service("appops")
        .expect("service lookup")
        .expect("appops is registered by the core registry");
    let m = method(method_name);
    let mut data = raydo_services::codec::build_request(IFACE, m, args).expect("request encodes");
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

fn note_args(
    code: i32,
    uid: i32,
    package: Option<&str>,
    attribution_tag: Option<&str>,
) -> Vec<Value> {
    vec![
        Value::Int(code),
        Value::Int(uid),
        Value::Str(package.map(str::to_string)),
        Value::Str(attribution_tag.map(str::to_string)),
        Value::Bool(false),
        Value::Str(None),
        Value::Bool(false),
    ]
}

fn start_args(
    token: u64,
    code: i32,
    uid: i32,
    package: Option<&str>,
    attribution_tag: Option<&str>,
) -> Vec<Value> {
    vec![
        Value::Binder(Some(BinderId(token))),
        Value::Int(code),
        Value::Int(uid),
        Value::Str(package.map(str::to_string)),
        Value::Str(attribution_tag.map(str::to_string)),
        Value::Bool(false),
        Value::Bool(false),
        Value::Str(None),
        Value::Bool(false),
        Value::Int(0),
        Value::Int(-1),
    ]
}

fn finish_args(
    token: u64,
    code: i32,
    uid: i32,
    package: Option<&str>,
    attribution_tag: Option<&str>,
) -> Vec<Value> {
    vec![
        Value::Binder(Some(BinderId(token))),
        Value::Int(code),
        Value::Int(uid),
        Value::Str(package.map(str::to_string)),
        Value::Str(attribution_tag.map(str::to_string)),
    ]
}

fn typed_fields(value: &Value) -> &[Value] {
    let parcelable = value.as_parcelable().expect("typed parcelable value");
    assert_eq!(parcelable.class(), Some("android.app.SyncNotedAppOp"));
    parcelable.fields().expect("ordered fields")
}

fn string_field(value: &Value) -> Option<String> {
    match value {
        Value::Str(text) => text.clone(),
        other => panic!("expected Str field, got {other:?}"),
    }
}

fn parse_noted_op(value: &Value) -> (u8, i32, i32, Option<String>, Option<String>) {
    let fields = typed_fields(value);
    assert_eq!(fields.len(), 5, "SyncNotedAppOp field count");
    let Value::Byte(flags) = fields[0] else {
        panic!("flags field is {:?}", fields[0]);
    };
    let mode = fields[1].as_int().expect("mode field");
    let code = fields[2].as_int().expect("op code field");
    (
        flags as u8,
        mode,
        code,
        string_field(&fields[3]),
        string_field(&fields[4]),
    )
}

fn parcel_bytes_sync_note(flags: u8, mode: i32, code: i32, tag: Option<&str>, pkg: Option<&str>) -> Vec<u8> {
    let mut parcel = Parcel::new();
    parcel.write_byte(flags as i8);
    parcel.write_int32(mode);
    parcel.write_int32(code);
    if let Some(tag) = tag {
        parcel.write_string16(tag).unwrap();
    }
    if let Some(pkg) = pkg {
        parcel.write_string16(pkg).unwrap();
    }
    parcel.marshall()
}

#[test]
fn sync_noted_app_op_round_trips_real_parcel_bytes() {
    for (flags, tag, pkg, mode, code) in [
        (0u8, None, None, MODE_ALLOWED, 41),
        (0x04, Some("location-tag"), None, MODE_ALLOWED, 41),
        (0x08, None, Some(PKG), MODE_IGNORED, 28),
        (0x0c, Some("camera-tag"), Some(PKG), MODE_ERRORED, 26),
    ] {
        let expected = parcel_bytes_sync_note(flags, mode, code, tag, pkg);
        let mut raw = Parcel::new();
        raw.unmarshall(&expected);
        raw.set_data_position(0);
        let decoded = parcelable::read_payload("android.app.SyncNotedAppOp", &mut raw)
            .unwrap_or_else(|err| panic!("flags 0x{flags:02x}: {err:?}"));
        raw.enforce_no_data_avail()
            .expect("the SyncNotedAppOp reader consumed the whole payload");
        assert_eq!(
            decoded,
            Parcelable::ordered(
                "android.app.SyncNotedAppOp",
                vec![
                    Value::Byte(flags as i8),
                    Value::Int(mode),
                    Value::Int(code),
                    Value::Str(tag.map(str::to_string)),
                    Value::Str(pkg.map(str::to_string)),
                ],
            )
        );
        let mut reencoded = Parcel::new();
        parcelable::write_payload(&mut reencoded, &decoded).expect("payload encodes");
        assert_eq!(reencoded.marshall(), expected, "flags 0x{flags:02x}");
    }
}

#[test]
fn typed_sync_noted_app_op_reply_has_one_presence_marker() {
    let op = raydo_aidl::WireOp::TypedObject {
        class: "android.app.SyncNotedAppOp".to_string(),
        nullable: true,
    };
    let payload = parcel_bytes_sync_note(0x0c, MODE_ALLOWED, 26, Some("camera-tag"), Some(PKG));
    let mut raw = Parcel::new();
    raw.write_int32(1); // writeTypedObject presence marker, written once
    raw.write_raw_bytes(&payload);
    let expected = raw.marshall();
    raw.set_data_position(0);
    let value = raydo_services::codec::read_op(&mut raw, &op).expect("typed reply decodes");
    raw.enforce_no_data_avail().expect("reply consumed");
    let (flags, mode, code, tag, pkg) = parse_noted_op(&value);
    assert_eq!(flags, 0x0c);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(code, 26);
    assert_eq!(tag.as_deref(), Some("camera-tag"));
    assert_eq!(pkg.as_deref(), Some(PKG));
    let mut reencoded = Parcel::new();
    raydo_services::codec::write_op(&mut reencoded, &op, &value).expect("typed reply encodes");
    assert_eq!(reencoded.marshall(), expected);
}

#[test]
fn direct_note_and_start_round_trip_through_service_host() {
    let mut host = session();
    let _caller = IdentityGuard::app();
    set_grant(&host, CAMERA, true);

    let reply = wire_call(
        &mut host,
        "noteOperation",
        &note_args(26, APP_UID, Some(PKG), Some("camera-tag")),
    )
    .expect("noteOperation replies");
    let (flags, mode, code, tag, pkg) = parse_noted_op(&reply[0]);
    assert_eq!(flags, 0x0c);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(code, 26);
    assert_eq!(tag.as_deref(), Some("camera-tag"));
    assert_eq!(pkg.as_deref(), Some(PKG));

    let started = wire_call(
        &mut host,
        "startOperation",
        &start_args(0x55, 26, APP_UID, Some(PKG), None),
    )
    .expect("startOperation replies");
    let (flags, mode, code, tag, pkg) = parse_noted_op(&started[0]);
    assert_eq!(flags, 0x08);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(code, 26);
    assert_eq!(tag, None);
    assert_eq!(pkg.as_deref(), Some(PKG));

    let finished = wire_call(
        &mut host,
        "finishOperation",
        &finish_args(0x55, 26, APP_UID, Some(PKG), None),
    )
    .expect("finishOperation replies");
    assert!(finished.is_empty());
}

#[test]
fn direct_note_and_start_deny_without_a_grant() {
    let mut host = session();
    let _caller = IdentityGuard::app();

    let reply = wire_call(
        &mut host,
        "noteOperation",
        &note_args(26, APP_UID, Some(PKG), Some("camera-tag")),
    )
    .expect("noteOperation replies");
    let (flags, mode, code, tag, pkg) = parse_noted_op(&reply[0]);
    assert_eq!(flags, 0x0c);
    assert_eq!(mode, MODE_ERRORED);
    assert_eq!(code, 26);
    assert_eq!(tag.as_deref(), Some("camera-tag"));
    assert_eq!(pkg.as_deref(), Some(PKG));

    let started = wire_call(
        &mut host,
        "startOperation",
        &start_args(0x56, 26, APP_UID, Some(PKG), None),
    )
    .expect("startOperation replies");
    let (_, mode, _, _, _) = parse_noted_op(&started[0]);
    assert_eq!(mode, MODE_ERRORED);

    let store = store_of(&host);
    let store = store.lock().unwrap();
    assert_eq!(
        store.check_uid_permission(APP_UID as u32, CAMERA),
        PERMISSION_DENIED,
        "denial must not grant the permission"
    );
    drop(store);
    let checked = wire_call(
        &mut host,
        "checkOperation",
        &[
            Value::Int(26),
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
        ],
    )
    .expect("checkOperation replies");
    assert_eq!(checked, vec![Value::Int(MODE_ERRORED)]);
}

#[test]
fn malformed_direct_operation_codes_raise_illegal_argument() {
    let mut host = session();
    let _caller = IdentityGuard::app();
    set_grant(&host, CAMERA, true);

    for bad in [-1, 148, i32::MAX] {
        for (name, args) in [
            (
                "noteOperation",
                note_args(bad, APP_UID, Some(PKG), None),
            ),
            (
                "startOperation",
                start_args(0x55, bad, APP_UID, Some(PKG), None),
            ),
            (
                "finishOperation",
                finish_args(0x55, bad, APP_UID, Some(PKG), None),
            ),
        ] {
            match wire_call(&mut host, name, &args) {
                Err(ServiceError::Android { code, .. }) => assert_eq!(
                    code, EX_ILLEGAL_ARGUMENT,
                    "{name}({bad}) must raise IllegalArgumentException"
                ),
                other => panic!("{name}({bad}) was {other:?}"),
            }
        }
    }
}

#[test]
fn wire_replies_preserve_absent_tag_and_package_strings() {
    let mut host = session();
    let _caller = IdentityGuard::app();
    set_grant(&host, CAMERA, true);

    let reply = wire_call(
        &mut host,
        "noteOperation",
        &note_args(26, APP_UID, Some(PKG), None),
    )
    .expect("noteOperation without a tag replies");
    let (flags, mode, code, tag, pkg) = parse_noted_op(&reply[0]);
    assert_eq!(flags, 0x08);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(code, 26);
    assert_eq!(tag, None);
    assert_eq!(pkg.as_deref(), Some(PKG));

    let reply = wire_call(
        &mut host,
        "noteOperation",
        &note_args(26, APP_UID, None, Some("camera-tag")),
    )
    .expect("noteOperation without a package replies");
    let (flags, mode, _, tag, pkg) = parse_noted_op(&reply[0]);
    assert_eq!(flags, 0x04);
    assert_eq!(mode, MODE_ERRORED);
    assert_eq!(tag.as_deref(), Some("camera-tag"));
    assert_eq!(pkg, None);

    let reply = wire_call(
        &mut host,
        "noteOperation",
        &note_args(26, APP_UID, None, None),
    )
    .expect("noteOperation without strings replies");
    let (flags, mode, _, tag, pkg) = parse_noted_op(&reply[0]);
    assert_eq!(flags, 0x00);
    assert_eq!(mode, MODE_ERRORED);
    assert_eq!(tag, None);
    assert_eq!(pkg, None);
}

fn live_store(grant_camera: bool) -> Arc<Mutex<PermissionStore>> {
    let mut store = PermissionStore::new();
    store.set_install_time(PKG, &[]);
    store.set_uid_grants(vec![(APP_UID, PKG.to_string(), Vec::new())]);
    if grant_camera {
        store.grant(CAMERA);
    }
    Arc::new(Mutex::new(store))
}

fn direct_reply(svc: &mut AppOpsService, name: &str, args: &[Value]) -> Vec<Value> {
    svc.call(IFACE, method(name), args)
        .unwrap_or_else(|err| panic!("{name} failed: {err:?}"))
        .reply
}

#[test]
fn allowed_starts_are_tracked_by_owner_and_token_through_finish() {
    let state = Arc::new(Mutex::new(AppOpsState::new()));
    let mut svc = AppOpsService::with_store(Arc::clone(&state), live_store(true));
    let _caller = IdentityGuard::app();

    let started = direct_reply(
        &mut svc,
        "startOperation",
        &start_args(0x77, 26, APP_UID, Some(PKG), Some("camera-tag")),
    );
    let (flags, mode, _, tag, pkg) = parse_noted_op(&started[0]);
    assert_eq!(flags, 0x0c);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(tag.as_deref(), Some("camera-tag"));
    assert_eq!(pkg.as_deref(), Some(PKG));
    assert_eq!(
        state.lock().unwrap().active_starts,
        vec![AppOpStart {
            token: BinderId(0x77),
            code: 26,
            uid: APP_UID,
            package: PKG.to_string(),
            attribution_tag: Some("camera-tag".to_string()),
        }]
    );

    let started = direct_reply(
        &mut svc,
        "startOperation",
        &start_args(0x78, 26, APP_UID, Some(PKG), None),
    );
    let (flags, mode, _, tag, pkg) = parse_noted_op(&started[0]);
    assert_eq!(flags, 0x08);
    assert_eq!(mode, MODE_ALLOWED);
    assert_eq!(tag, None);
    assert_eq!(pkg.as_deref(), Some(PKG));
    assert_eq!(state.lock().unwrap().active_starts.len(), 2);

    // Another app caller cannot finish this owner's start.
    {
        let _other = IdentityGuard::as_uid((APP_UID + 1) as u32);
        let finished = direct_reply(
            &mut svc,
            "finishOperation",
            &finish_args(0x77, 26, APP_UID, Some(PKG), Some("camera-tag")),
        );
        assert!(finished.is_empty());
    }
    assert_eq!(
        state.lock().unwrap().active_starts.len(),
        2,
        "wrong owner finish must not clear a start"
    );

    // Forged package, mismatched tag/code/token are all no-ops.
    for args in [
        finish_args(
            0x77,
            26,
            APP_UID,
            Some("com.example.forged"),
            Some("camera-tag"),
        ),
        finish_args(0x77, 26, APP_UID, Some(PKG), Some("other-tag")),
        finish_args(0x77, 28, APP_UID, Some(PKG), Some("camera-tag")),
        finish_args(0x99, 26, APP_UID, Some(PKG), Some("camera-tag")),
    ] {
        let finished = direct_reply(&mut svc, "finishOperation", &args);
        assert!(finished.is_empty());
        assert_eq!(
            state.lock().unwrap().active_starts.len(),
            2,
            "non-matching finish must keep starts open: {args:?}"
        );
    }

    let finished = direct_reply(
        &mut svc,
        "finishOperation",
        &finish_args(0x77, 26, APP_UID, Some(PKG), Some("camera-tag")),
    );
    assert!(finished.is_empty());
    let remaining = state.lock().unwrap().active_starts.clone();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].token, BinderId(0x78));

    // A repeated finish of the cleared token removes nothing.
    direct_reply(
        &mut svc,
        "finishOperation",
        &finish_args(0x77, 26, APP_UID, Some(PKG), Some("camera-tag")),
    );
    assert_eq!(state.lock().unwrap().active_starts.len(), 1);

    direct_reply(
        &mut svc,
        "finishOperation",
        &finish_args(0x78, 26, APP_UID, Some(PKG), None),
    );
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn denied_start_is_not_tracked_and_does_not_grant() {
    let state = Arc::new(Mutex::new(AppOpsState::new()));
    let store = live_store(false);
    let mut svc = AppOpsService::with_store(Arc::clone(&state), Arc::clone(&store));
    let _caller = IdentityGuard::app();

    let reply = direct_reply(
        &mut svc,
        "startOperation",
        &start_args(0x90, 26, APP_UID, Some(PKG), Some("camera-tag")),
    );
    let (flags, mode, code, tag, pkg) = parse_noted_op(&reply[0]);
    assert_eq!(flags, 0x0c);
    assert_eq!(mode, MODE_ERRORED);
    assert_eq!(code, 26);
    assert_eq!(tag.as_deref(), Some("camera-tag"));
    assert_eq!(pkg.as_deref(), Some(PKG));
    assert!(state.lock().unwrap().active_starts.is_empty());
    assert_eq!(
        store.lock().unwrap().check_uid_permission(APP_UID as u32, CAMERA),
        PERMISSION_DENIED
    );

    let finished = direct_reply(
        &mut svc,
        "finishOperation",
        &finish_args(0x90, 26, APP_UID, Some(PKG), Some("camera-tag")),
    );
    assert!(finished.is_empty());
    assert!(state.lock().unwrap().active_starts.is_empty());
}

#[test]
fn malformed_sync_noted_app_op_payloads_are_rejected() {
    let semantic_bad = [
        // Unknown flag bit.
        {
            let mut parcel = Parcel::new();
            parcel.write_byte(0x01);
            parcel.write_int32(MODE_ALLOWED);
            parcel.write_int32(26);
            parcel.marshall()
        },
        // Op code outside 0..147.
        {
            let mut parcel = Parcel::new();
            parcel.write_byte(0x00);
            parcel.write_int32(MODE_ALLOWED);
            parcel.write_int32(148);
            parcel.marshall()
        },
        // Tag flag set but the string is null.
        {
            let mut parcel = Parcel::new();
            parcel.write_byte(0x04);
            parcel.write_int32(MODE_ALLOWED);
            parcel.write_int32(26);
            parcel.write_string16_opt(None).unwrap();
            parcel.marshall()
        },
        // Package flag set but the string is null.
        {
            let mut parcel = Parcel::new();
            parcel.write_byte(0x08);
            parcel.write_int32(MODE_ALLOWED);
            parcel.write_int32(26);
            parcel.write_string16_opt(None).unwrap();
            parcel.marshall()
        },
    ];
    for bytes in semantic_bad {
        let mut raw = Parcel::new();
        raw.unmarshall(&bytes);
        raw.set_data_position(0);
        let err = parcelable::read_payload(parcelable::SYNC_NOTED_APP_OP_CLASS, &mut raw)
            .expect_err("malformed SyncNotedAppOp must fail");
        assert!(
            matches!(err, ServiceError::BadReply { .. }),
            "expected BadReply, got {err:?}"
        );
    }

    // Truncated payloads fail with the strict parcel error.
    for bytes in [
        Vec::new(),
        {
            let mut parcel = Parcel::new();
            parcel.write_byte(0x00);
            parcel.write_int32(MODE_ALLOWED);
            parcel.marshall()
        },
    ] {
        let mut raw = Parcel::new();
        raw.unmarshall(&bytes);
        raw.set_data_position(0);
        let err = parcelable::read_payload(parcelable::SYNC_NOTED_APP_OP_CLASS, &mut raw)
            .expect_err("truncated SyncNotedAppOp must fail");
        assert!(
            matches!(err, ServiceError::Parcel(_)),
            "expected Parcel error, got {err:?}"
        );
    }

    // The writer rejects unknown flags, inconsistent string presence and an
    // out-of-range op code.
    for value in [
        Parcelable::ordered(
            parcelable::SYNC_NOTED_APP_OP_CLASS,
            vec![
                Value::Byte(0x01),
                Value::Int(MODE_ALLOWED),
                Value::Int(26),
                Value::Str(None),
                Value::Str(None),
            ],
        ),
        Parcelable::ordered(
            parcelable::SYNC_NOTED_APP_OP_CLASS,
            vec![
                Value::Byte(0x0c),
                Value::Int(MODE_ALLOWED),
                Value::Int(26),
                Value::Str(None),
                Value::Str(Some(PKG.to_string())),
            ],
        ),
        Parcelable::ordered(
            parcelable::SYNC_NOTED_APP_OP_CLASS,
            vec![
                Value::Byte(0x00),
                Value::Int(MODE_ALLOWED),
                Value::Int(148),
                Value::Str(None),
                Value::Str(None),
            ],
        ),
    ] {
        let mut parcel = Parcel::new();
        let err = parcelable::write_payload(&mut parcel, &value)
            .expect_err("malformed SyncNotedAppOp must not encode");
        assert!(
            matches!(err, ServiceError::BadReply { .. }),
            "expected BadReply, got {err:?}"
        );
    }
}

#[test]
fn direct_note_and_start_reject_malformed_direct_arguments() {
    let state = Arc::new(Mutex::new(AppOpsState::new()));
    let mut svc = AppOpsService::new(Arc::clone(&state));
    let mut bogus = |name: &str, args: Vec<Value>| {
        let err = svc
            .call(IFACE, method(name), &args)
            .expect_err("malformed direct args must fail");
        assert!(
            matches!(err, ServiceError::BadRequest { ref interface, ref method, .. }
                if interface == IFACE && method == name),
            "{name}: expected BadRequest, got {err:?}"
        );
    };

    bogus("noteOperation", vec![]);
    bogus(
        "noteOperation",
        vec![
            Value::Str(Some("26".to_string())),
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
            Value::Str(None),
        ],
    );
    bogus(
        "noteOperation",
        vec![
            Value::Int(26),
            Value::Int(APP_UID),
            Value::Int(7),
            Value::Str(None),
        ],
    );
    bogus(
        "startOperation",
        vec![
            Value::Binder(None),
            Value::Int(26),
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
            Value::Str(None),
        ],
    );
    bogus(
        "startOperation",
        vec![
            Value::Int(1),
            Value::Int(26),
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
            Value::Str(None),
        ],
    );
    bogus(
        "finishOperation",
        vec![
            Value::Binder(None),
            Value::Int(26),
            Value::Int(APP_UID),
            Value::Str(Some(PKG.to_string())),
            Value::Str(None),
        ],
    );
}
