//! Wire and state tests for `android.content.pm.IShortcutService.disableShortcuts` (code 8).
//!
//! Layout from `crates/raydo-aidl/src/generated/tables.rs` (API-34 image):
//! * `disableShortcuts(String packageName, List<String> shortcutIds,
//!   CharSequence disabledMessage, int disabledMessageResId, int userId) -> void`
//!   (`args: [Str16, StringList, Cond(I32, [Cond(I32, [Str8])]), I32, I32]`)
//!
//! Covers AOSP `ShortcutService.java:2385-2425` validation and unpinned dynamic
//! shortcut removal while leaving `requestPinShortcut` (code 6) and
//! `createShortcutResultIntent` (code 7) unsupported.

use std::sync::{Arc, Mutex};

use raydo_aidl::lookup_by_name;
use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::{BinderId, Parcel};
use raydo_services::exception::{
    EX_ILLEGAL_ARGUMENT, EX_NULL_POINTER, EX_SECURITY, NO_EXCEPTION,
};
use raydo_services::extras::{ShortcutService, ShortcutState};
use raydo_services::host::ServiceObject;
use raydo_services::value::Value;
use raydo_services::{ServiceError, ServiceHost};

const ISHORTCUT_SERVICE: &str = "android.content.pm.IShortcutService";
const CODE_REQUEST_PIN_SHORTCUT: u32 = 6;
const CODE_CREATE_RESULT_INTENT: u32 = 7;
const CODE_DISABLE_SHORTCUTS: u32 = 8;
const OWN_PACKAGE: &str = "org.joinmastodon.android";
const OTHER_PACKAGE: &str = "com.example.other";
const UID_OWN: u32 = 10192;
const UID_OTHER: u32 = 10193;
const PID_OWN: i32 = 2;
const PID_OTHER: i32 = 3;

struct CallingGuard;

impl CallingGuard {
    fn enter(uid: u32, pid: i32) -> Self {
        push_calling_identity(uid, pid);
        Self
    }
}

impl Drop for CallingGuard {
    fn drop(&mut self) {
        let _ = pop_calling_identity();
    }
}

fn host_with_shortcuts(
    dynamic: &[(&str, &str)],
    immutable: &[(&str, &str)],
) -> (ServiceHost, BinderId, Arc<Mutex<ShortcutState>>) {
    let pms = pms_for_uids(&[
        (UID_OWN as i32, OWN_PACKAGE),
        (UID_OTHER as i32, OTHER_PACKAGE),
    ]);
    host_with_shortcuts_service(dynamic, immutable, Some(pms))
}

fn host_with_shortcuts_service(
    dynamic: &[(&str, &str)],
    immutable: &[(&str, &str)],
    pms: Option<Arc<Mutex<raydo_services::pms::PmsState>>>,
) -> (ServiceHost, BinderId, Arc<Mutex<ShortcutState>>) {
    let mut state = ShortcutState::new();
    for (pkg, id) in dynamic {
        state.shortcuts.push(((*pkg).into(), (*id).into()));
    }
    for (pkg, id) in immutable {
        state
            .immutable_shortcuts
            .push(((*pkg).into(), (*id).into()));
    }
    let state = Arc::new(Mutex::new(state));
    let mut host = ServiceHost::new();
    let shared = Arc::clone(&state);
    host.register("shortcut", ISHORTCUT_SERVICE, move |_w| {
        let service = match &pms {
            Some(pms) => ShortcutService::with_pms(Arc::clone(&shared), Arc::clone(pms)),
            None => ShortcutService::new(Arc::clone(&shared)),
        };
        Box::new(service) as Box<dyn ServiceObject>
    });
    let binder = host
        .binder_for_descriptor(ISHORTCUT_SERVICE)
        .expect("IShortcutService node");
    (host, binder, state)
}

fn remaining(state: &Arc<Mutex<ShortcutState>>) -> Vec<(String, String)> {
    state.lock().unwrap().shortcuts.clone()
}

fn disable_parcel(
    package: Option<&str>,
    ids: Option<&[Option<&str>]>,
    disabled_message: Option<&str>,
    disabled_message_res_id: i32,
    user_id: i32,
) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(ISHORTCUT_SERVICE)
        .expect("token");
    match package {
        Some(pkg) => data.write_string16(pkg).expect("package"),
        None => data.write_int32(-1),
    }
    data.write_string16_array_nullable(ids).expect("ids");
    match disabled_message {
        Some(msg) => {
            data.write_int32(1);
            data.write_int32(1);
            data.write_string8(msg).expect("message");
        }
        None => data.write_int32(0),
    }
    data.write_int32(disabled_message_res_id);
    data.write_int32(user_id);
    data.set_data_position(0);
    data
}

fn transact_disable(
    host: &mut ServiceHost,
    binder: BinderId,
    data: &mut Parcel,
) -> Result<(), ServiceError> {
    let mut reply = Parcel::new();
    host.transact(binder, CODE_DISABLE_SHORTCUTS, data, &mut reply, 0)?;
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
    assert_eq!(reply.data_avail(), 0, "disableShortcuts reply is void");
    Ok(())
}

#[test]
fn standard_host_accepts_disable_shortcuts_wire_call() {
    let mut host = ServiceHost::standard();
    {
        let object = host
            .ensure("android.content.pm.IPackageManager")
            .expect("package manager");
        let pms = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::pms::PmsService>())
            .expect("PmsService");
        pms.shared_state()
            .lock()
            .unwrap()
            .uid_packages
            .push((UID_OWN as i32, OWN_PACKAGE.to_string()));
    }
    let binder = host
        .binder_for_descriptor(ISHORTCUT_SERVICE)
        .expect("IShortcutService node");
    let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
    let mut data = disable_parcel(
        Some(OWN_PACKAGE),
        Some(&[Some("acct-1")]),
        Some("Disabled"),
        0,
        0,
    );
    transact_disable(&mut host, binder, &mut data).expect("disableShortcuts succeeds");
}

#[test]
fn disable_shortcuts_removes_existing_dynamic_entry_and_handles_repeat_empty_and_unknown() {
    let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
    let (mut host, binder, state) = host_with_shortcuts(
        &[(OWN_PACKAGE, "s1"), (OWN_PACKAGE, "s2")],
        &[],
    );

    // Empty ID list is a valid no-op.
    let mut data = disable_parcel(Some(OWN_PACKAGE), Some(&[]), None, 0, 0);
    transact_disable(&mut host, binder, &mut data).expect("empty ids ok");
    assert_eq!(
        remaining(&state),
        vec![
            (OWN_PACKAGE.into(), "s1".into()),
            (OWN_PACKAGE.into(), "s2".into()),
        ]
    );

    // Unknown ID is a valid no-op.
    let mut data = disable_parcel(
        Some(OWN_PACKAGE),
        Some(&[Some("missing")]),
        Some("Unavailable"),
        0x7f10_0001,
        0,
    );
    transact_disable(&mut host, binder, &mut data).expect("unknown id ok");
    assert_eq!(
        remaining(&state),
        vec![
            (OWN_PACKAGE.into(), "s1".into()),
            (OWN_PACKAGE.into(), "s2".into()),
        ]
    );

    // Remove existing dynamic entry "s1", leaving "s2".
    let mut data = disable_parcel(Some(OWN_PACKAGE), Some(&[Some("s1")]), Some(""), 0, 0);
    transact_disable(&mut host, binder, &mut data).expect("disable s1 ok");
    assert_eq!(remaining(&state), vec![(OWN_PACKAGE.into(), "s2".into())]);

    // Repeated disable of "s1" is a valid no-op and keeps "s2".
    let mut data = disable_parcel(Some(OWN_PACKAGE), Some(&[Some("s1")]), None, 0, 0);
    transact_disable(&mut host, binder, &mut data).expect("repeat disable ok");
    assert_eq!(remaining(&state), vec![(OWN_PACKAGE.into(), "s2".into())]);
}

#[test]
fn disable_shortcuts_scopes_removal_and_immutability_to_publisher_package() {
    let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
    let (mut host, binder, state) = host_with_shortcuts(
        &[
            (OWN_PACKAGE, "shared"),
            (OWN_PACKAGE, "keep"),
            (OTHER_PACKAGE, "shared"),
        ],
        &[(OTHER_PACKAGE, "shared")],
    );

    // OTHER_PACKAGE owns an immutable "shared", which must not block or alter
    // OWN_PACKAGE's dynamic "shared". OTHER_PACKAGE's entry stays intact.
    let mut data = disable_parcel(Some(OWN_PACKAGE), Some(&[Some("shared")]), None, 0, 0);
    transact_disable(&mut host, binder, &mut data).expect("own disable ok");
    assert_eq!(
        remaining(&state),
        vec![
            (OWN_PACKAGE.into(), "keep".into()),
            (OTHER_PACKAGE.into(), "shared".into()),
        ]
    );
}

#[test]
fn disable_shortcuts_rejects_immutable_manifest_id_and_preserves_state() {
    let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
    let (mut host, binder, state) = host_with_shortcuts(
        &[(OWN_PACKAGE, "dyn-1"), (OWN_PACKAGE, "dyn-2")],
        &[(OWN_PACKAGE, "manifest-1")],
    );
    let before = remaining(&state);

    // Mix valid dynamic ID before immutable ID to prove full rejection rollback.
    let mut data = disable_parcel(
        Some(OWN_PACKAGE),
        Some(&[Some("dyn-1"), Some("manifest-1")]),
        None,
        0,
        0,
    );
    let err = transact_disable(&mut host, binder, &mut data)
        .expect_err("immutable manifest shortcut must fail");
    assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert!(err.exception_message().contains("manifest-1"));
    assert_eq!(remaining(&state), before);
}

#[test]
fn disable_shortcuts_rejects_empty_string_and_missing_ids_separately_and_preserves_state() {
    let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
    let (mut host, binder, state) = host_with_shortcuts(
        &[(OWN_PACKAGE, "dyn-1"), (OWN_PACKAGE, "dyn-2")],
        &[],
    );
    let before = remaining(&state);

    // Empty string ID -> IllegalArgumentException, state preserved.
    let mut data = disable_parcel(
        Some(OWN_PACKAGE),
        Some(&[Some("dyn-1"), Some("")]),
        None,
        0,
        0,
    );
    let err = transact_disable(&mut host, binder, &mut data)
        .expect_err("empty string id must fail");
    assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert_eq!(remaining(&state), before);

    // Null ID element inside list -> IllegalArgumentException, state preserved.
    let mut data = disable_parcel(
        Some(OWN_PACKAGE),
        Some(&[Some("dyn-1"), None]),
        None,
        0,
        0,
    );
    let err = transact_disable(&mut host, binder, &mut data)
        .expect_err("null id element must fail");
    assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert_eq!(remaining(&state), before);

    // Null ID list on wire -> NullPointerException, state preserved.
    let mut data = disable_parcel(Some(OWN_PACKAGE), None, None, 0, 0);
    let err = transact_disable(&mut host, binder, &mut data)
        .expect_err("null id list must fail");
    assert_eq!(err.exception_code(), EX_NULL_POINTER);
    assert_eq!(remaining(&state), before);

    // Missing shortcutIds arg in direct ShortcutService::call -> BadRequest.
    let mut service = ShortcutService::new(Arc::clone(&state));
    let method = lookup_by_name(ISHORTCUT_SERVICE, "disableShortcuts").expect("method info");
    let err = service
        .call(ISHORTCUT_SERVICE, method, &[Value::Str(Some(OWN_PACKAGE.into()))])
        .expect_err("missing shortcutIds arg must fail");
    assert!(matches!(err, ServiceError::BadRequest { .. }));
    assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert_eq!(remaining(&state), before);
}

#[test]
fn disable_shortcuts_rejects_bad_package_user_spanned_message_and_truncated_parcel() {
    let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
    let (mut host, binder, state) = host_with_shortcuts(&[(OWN_PACKAGE, "dyn-1")], &[]);
    let before = remaining(&state);

    // Empty package name.
    let mut data = disable_parcel(Some(""), Some(&[Some("dyn-1")]), None, 0, 0);
    let err = transact_disable(&mut host, binder, &mut data).expect_err("empty pkg");
    assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert_eq!(remaining(&state), before);

    // Null package name.
    let mut data = disable_parcel(None, Some(&[Some("dyn-1")]), None, 0, 0);
    let err = transact_disable(&mut host, binder, &mut data).expect_err("null pkg");
    assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert_eq!(remaining(&state), before);

    // Non-system userId.
    let mut data = disable_parcel(Some(OWN_PACKAGE), Some(&[Some("dyn-1")]), None, 0, 10);
    let err = transact_disable(&mut host, binder, &mut data).expect_err("user 10");
    assert_eq!(err.exception_code(), EX_SECURITY);
    assert_eq!(remaining(&state), before);

    // Foreign-user calling UID with userId = 0.
    {
        let _guard = CallingGuard::enter(101_000, 42);
        let mut data = disable_parcel(Some(OWN_PACKAGE), Some(&[Some("dyn-1")]), None, 0, 0);
        let err = transact_disable(&mut host, binder, &mut data).expect_err("foreign uid");
        assert_eq!(err.exception_code(), EX_SECURITY);
        assert_eq!(remaining(&state), before);
    }

    // Spanned CharSequence (outer 1, inner 0) is rejected honestly.
    let pms = pms_for_uids(&[(UID_OWN as i32, OWN_PACKAGE)]);
    let mut service = ShortcutService::with_pms(Arc::clone(&state), pms);
    let method = lookup_by_name(ISHORTCUT_SERVICE, "disableShortcuts").expect("method info");
    let err = service
        .call(
            ISHORTCUT_SERVICE,
            method,
            &[
                Value::Str(Some(OWN_PACKAGE.into())),
                Value::StringList(Some(vec![Some("dyn-1".into())])),
                Value::Cond {
                    present: true,
                    values: vec![Value::Cond {
                        present: false,
                        values: Vec::new(),
                    }],
                },
                Value::Int(0),
                Value::Int(0),
            ],
        )
        .expect_err("spanned message must be unsupported");
    assert!(matches!(err, ServiceError::UnsupportedAndroidApi { code: 8, .. }));
    assert_eq!(remaining(&state), before);

    // Truncated parcel missing disabledMessageResId and userId.
    let mut data = Parcel::new();
    data.write_interface_token(ISHORTCUT_SERVICE)
        .expect("token");
    data.write_string16(OWN_PACKAGE).expect("pkg");
    data.write_string16_array_nullable(Some(&[Some("dyn-1")]))
        .expect("ids");
    data.write_int32(0); // null disabledMessage
    data.set_data_position(0);
    let err = transact_disable(&mut host, binder, &mut data).expect_err("truncated parcel");
    assert!(matches!(err, ServiceError::BadRequest { .. }));
    assert_eq!(remaining(&state), before);
}

#[test]
fn request_pin_shortcut_and_result_intent_stay_unsupported() {
    let mut host = ServiceHost::standard();
    let binder = host
        .binder_for_descriptor(ISHORTCUT_SERVICE)
        .expect("IShortcutService node");

    let mut pin = Parcel::new();
    pin.write_interface_token(ISHORTCUT_SERVICE).expect("token");
    pin.write_string16(OWN_PACKAGE).expect("pkg");
    pin.write_int32(0); // null ShortcutInfo
    pin.write_int32(0); // null IntentSender
    pin.write_int32(0); // userId
    pin.write_int32(0); // null AndroidFuture
    pin.set_data_position(0);
    let mut reply = Parcel::new();
    let err = host
        .transact(binder, CODE_REQUEST_PIN_SHORTCUT, &mut pin, &mut reply, 0)
        .expect_err("requestPinShortcut must stay unsupported");
    assert!(matches!(
        err,
        ServiceError::UnsupportedAndroidApi { code: 6, .. }
    ));

    let mut intent = Parcel::new();
    intent
        .write_interface_token(ISHORTCUT_SERVICE)
        .expect("token");
    intent.write_string16(OWN_PACKAGE).expect("pkg");
    intent.write_int32(0); // null ShortcutInfo
    intent.write_int32(0); // userId
    intent.write_int32(0); // null AndroidFuture
    intent.set_data_position(0);
    let mut reply = Parcel::new();
    let err = host
        .transact(binder, CODE_CREATE_RESULT_INTENT, &mut intent, &mut reply, 0)
        .expect_err("createShortcutResultIntent must stay unsupported");
    assert!(matches!(
        err,
        ServiceError::UnsupportedAndroidApi { code: 7, .. }
    ));
}

fn pms_for_uids(entries: &[(i32, &str)]) -> Arc<Mutex<raydo_services::pms::PmsState>> {
    let mut pms = raydo_services::pms::PmsState::new();
    pms.uid_packages = entries
        .iter()
        .map(|(uid, package)| (*uid, (*package).to_string()))
        .collect();
    Arc::new(Mutex::new(pms))
}

#[test]
fn disable_shortcuts_rejects_same_user_sibling_uid_and_preserves_state() {
    let pms = pms_for_uids(&[(UID_OWN as i32, OWN_PACKAGE), (UID_OTHER as i32, OTHER_PACKAGE)]);
    let (mut host, binder, state) = host_with_shortcuts_service(
        &[
            (OWN_PACKAGE, "a-1"),
            (OTHER_PACKAGE, "v-1"),
            (OTHER_PACKAGE, "v-2"),
        ],
        &[],
        Some(Arc::clone(&pms)),
    );
    let before = remaining(&state);

    // A same-user caller (UID_OWN in user 0) naming its sibling publisher
    // receives EX_SECURITY and cannot touch the sibling's dynamic shortcuts.
    {
        let _guard = CallingGuard::enter(UID_OWN, 2);
        let mut data = disable_parcel(
            Some(OTHER_PACKAGE),
            Some(&[Some("v-1")]),
            None,
            0,
            0,
        );
        let err = transact_disable(&mut host, binder, &mut data)
            .expect_err("cross-uid disableShortcuts must fail");
        assert_eq!(err.exception_code(), EX_SECURITY);
        assert_eq!(err.exception_message(), "caller is not authorized for shortcut package");
        assert_eq!(remaining(&state), before);
    }

    // The shared mutator surface enforces the same ownership check before
    // changing state.
    {
        let _guard = CallingGuard::enter(UID_OWN, 2);
        let mut service = ShortcutService::with_pms(Arc::clone(&state), Arc::clone(&pms));
        for (method_name, args) in [
            (
                "removeAllDynamicShortcuts",
                vec![Value::Str(Some(OTHER_PACKAGE.into())), Value::Int(0)],
            ),
            (
                "removeDynamicShortcuts",
                vec![
                    Value::Str(Some(OTHER_PACKAGE.into())),
                    Value::StringList(Some(vec![Some("v-1".into())])),
                    Value::Int(0),
                ],
            ),
            (
                "setDynamicShortcuts",
                vec![Value::Str(Some(OTHER_PACKAGE.into()))],
            ),
        ] {
            let method = lookup_by_name(ISHORTCUT_SERVICE, method_name).expect("method info");
            let err = service
                .call(ISHORTCUT_SERVICE, method, &args)
                .expect_err("cross-uid shortcut mutation must fail");
            assert_eq!(err.exception_code(), EX_SECURITY, "{method_name}");
            assert_eq!(remaining(&state), before, "{method_name}");
        }
    }

    // The publishing UID can still disable its own shortcut.
    {
        let _guard = CallingGuard::enter(UID_OWN, 2);
        let mut data = disable_parcel(Some(OWN_PACKAGE), Some(&[Some("a-1")]), None, 0, 0);
        transact_disable(&mut host, binder, &mut data).expect("own disable ok");
    }
    assert_eq!(
        remaining(&state),
        vec![
            (OTHER_PACKAGE.into(), "v-1".into()),
            (OTHER_PACKAGE.into(), "v-2".into()),
        ]
    );

    // The sibling UID likewise disables only its own shortcut.
    {
        let _guard = CallingGuard::enter(UID_OTHER, PID_OTHER);
        let mut data = disable_parcel(Some(OTHER_PACKAGE), Some(&[Some("v-1")]), None, 0, 0);
        transact_disable(&mut host, binder, &mut data).expect("sibling own disable ok");
    }
    assert_eq!(
        remaining(&state),
        vec![(OTHER_PACKAGE.into(), "v-2".into())]
    );
}

fn push_parcel(package: &str, id: &str, shortcut_package: &str, present: bool) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(ISHORTCUT_SERVICE).expect("token");
    data.write_string16(package).expect("package");
    if present {
        data.write_int32(1);
        data.write_int32(0); // ShortcutInfo.mUserId
        data.write_string8(id).expect("id");
        data.write_string8(shortcut_package)
            .expect("shortcut package");
        data.write_int32(0); // ShortcutInfo.mActivity (null)
    } else {
        data.write_int32(0);
    }
    data.write_int32(0); // userId argument
    data.set_data_position(0);
    data
}

#[test]
fn push_dynamic_shortcut_parses_and_stores_the_id() {
    let (mut host, binder, state) = host_with_shortcuts(&[], &[]);
    {
        let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
        let mut data = push_parcel(OWN_PACKAGE, "push-1", OWN_PACKAGE, true);
        let mut reply = Parcel::new();
        host.transact(binder, 24, &mut data, &mut reply, 0)
            .expect("pushDynamicShortcut accepted");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception"), NO_EXCEPTION);
        assert_eq!(reply.data_avail(), 0);
    }
    assert_eq!(remaining(&state), vec![(OWN_PACKAGE.into(), "push-1".into())]);

    {
        let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
        let mut data = push_parcel(OWN_PACKAGE, "push-1", OWN_PACKAGE, true);
        let mut reply = Parcel::new();
        host.transact(binder, 24, &mut data, &mut reply, 0)
            .expect("pushDynamicShortcut replaces the same id");
    }
    assert_eq!(remaining(&state), vec![(OWN_PACKAGE.into(), "push-1".into())]);

    {
        let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
        let mut data = push_parcel(OWN_PACKAGE, "push-2", OTHER_PACKAGE, true);
        let mut reply = Parcel::new();
        let err = host
            .transact(binder, 24, &mut data, &mut reply, 0)
            .expect_err("shortcut package mismatch rejected");
        assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    }
    assert_eq!(remaining(&state), vec![(OWN_PACKAGE.into(), "push-1".into())]);

    {
        let _guard = CallingGuard::enter(UID_OWN, PID_OWN);
        let mut data = push_parcel(OWN_PACKAGE, "push-3", OWN_PACKAGE, false);
        let mut reply = Parcel::new();
        let err = host
            .transact(binder, 24, &mut data, &mut reply, 0)
            .expect_err("null shortcut rejected");
        assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    }

    let mut truncated = Parcel::new();
    truncated
        .write_interface_token(ISHORTCUT_SERVICE)
        .expect("token");
    truncated.write_string16(OWN_PACKAGE).expect("package");
    truncated.write_int32(1);
    truncated.set_data_position(0);
    let mut reply = Parcel::new();
    let err = host
        .transact(binder, 24, &mut truncated, &mut reply, 0)
        .expect_err("truncated push rejected");
    assert!(matches!(
        err,
        ServiceError::BadRequest { .. } | ServiceError::Parcel(_)
    ));
}
