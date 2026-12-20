//! Wire and lifecycle tests for `android.content.pm.IPackageInstaller`.
//!
//! Layout from `base/core/java/android/content/pm/IPackageInstaller.aidl:33-54`:
//! * code 1 `createSession(...)` (mutation — kept unsupported)
//! * code 8 `getMySessions(String installerPackageName, int userId) -> ParceledListSlice`
//! * code 10 `registerCallback(IPackageInstallerCallback callback, int userId) -> void`
//! * code 11 `unregisterCallback(IPackageInstallerCallback callback) -> void`
//!
//! `IPackageInstaller` is omitted from the generated `acos-aidl` tables, so it
//! is bound as a dynamic `ServiceObject` and dispatched through `raw_transact`.

use acos_parcel::registry::{pop_calling_identity, push_calling_identity};
use acos_parcel::{BinderId, Parcel};
use acos_services::exception::{EX_NULL_POINTER, EX_SECURITY, NO_EXCEPTION};
use acos_services::host::GUEST_BINDER_TAG;
use acos_services::pms::FIXTURE_UID;
use acos_services::{ServiceError, ServiceHost};

const IPACKAGE_MANAGER: &str = "android.content.pm.IPackageManager";
const IPACKAGE_INSTALLER: &str = "android.content.pm.IPackageInstaller";
const CODE_GET_PACKAGE_INSTALLER: u32 = 133;
const CODE_CREATE_SESSION: u32 = 1;
const CODE_UPDATE_SESSION_APP_ICON: u32 = 2;
const CODE_UPDATE_SESSION_APP_LABEL: u32 = 3;
const CODE_ABANDON_SESSION: u32 = 4;
const CODE_OPEN_SESSION: u32 = 5;
const CODE_GET_SESSION_INFO: u32 = 6;
const CODE_GET_ALL_SESSIONS: u32 = 7;
const CODE_GET_MY_SESSIONS: u32 = 8;
const CODE_GET_STAGED_SESSIONS: u32 = 9;
const CODE_REGISTER_CALLBACK: u32 = 10;
const CODE_UNREGISTER_CALLBACK: u32 = 11;
const OWN_PACKAGE: &str = "dev.acos.fixtures.helloviews";
const OTHER_PACKAGE: &str = "com.example.other";
const USER_SYSTEM: i32 = 0;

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

fn guest_binder(id: u64) -> BinderId {
    BinderId(GUEST_BINDER_TAG | id)
}

fn request(descriptor: &str, build: impl FnOnce(&mut Parcel)) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(descriptor).expect("token");
    build(&mut data);
    data.set_data_position(0);
    data
}

fn package_installer_binder(host: &mut ServiceHost) -> BinderId {
    let pms = host
        .binder_for_descriptor(IPACKAGE_MANAGER)
        .expect("IPackageManager node");
    let mut data = request(IPACKAGE_MANAGER, |_| {});
    let mut reply = Parcel::new();
    host.transact(pms, CODE_GET_PACKAGE_INSTALLER, &mut data, &mut reply, 0)
        .expect("getPackageInstaller");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
    let binder = reply
        .read_strong_binder()
        .expect("installer binder")
        .expect("non-null installer binder");
    assert_eq!(
        host.binder_for_descriptor(IPACKAGE_INSTALLER),
        Some(binder),
        "getPackageInstaller must return the bound IPackageInstaller node"
    );
    binder
}

fn call_get_my_sessions(
    host: &mut ServiceHost,
    installer: BinderId,
    uid: u32,
    pid: i32,
    package: Option<&str>,
    user_id: i32,
) -> std::result::Result<Parcel, ServiceError> {
    let _caller = CallingGuard::enter(uid, pid);
    let mut data = request(IPACKAGE_INSTALLER, |d| {
        match package {
            Some(name) => d.write_string16(name).expect("package"),
            None => d.write_int32(-1),
        }
        d.write_int32(user_id);
    });
    let mut reply = Parcel::new();
    host.transact(installer, CODE_GET_MY_SESSIONS, &mut data, &mut reply, 0)?;
    Ok(reply)
}

fn call_register_callback(
    host: &mut ServiceHost,
    installer: BinderId,
    uid: u32,
    pid: i32,
    callback: Option<BinderId>,
    user_id: i32,
) -> std::result::Result<Parcel, ServiceError> {
    let _caller = CallingGuard::enter(uid, pid);
    let mut data = request(IPACKAGE_INSTALLER, |d| {
        d.write_strong_binder_opt(callback);
        d.write_int32(user_id);
    });
    let mut reply = Parcel::new();
    host.transact(installer, CODE_REGISTER_CALLBACK, &mut data, &mut reply, 0)?;
    Ok(reply)
}

fn call_unregister_callback(
    host: &mut ServiceHost,
    installer: BinderId,
    uid: u32,
    pid: i32,
    callback: Option<BinderId>,
) -> std::result::Result<Parcel, ServiceError> {
    let _caller = CallingGuard::enter(uid, pid);
    let mut data = request(IPACKAGE_INSTALLER, |d| {
        d.write_strong_binder_opt(callback);
    });
    let mut reply = Parcel::new();
    host.transact(
        installer,
        CODE_UNREGISTER_CALLBACK,
        &mut data,
        &mut reply,
        0,
    )?;
    Ok(reply)
}

fn assert_empty_void_reply(reply: &mut Parcel) {
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
    assert_eq!(reply.data_avail(), 0, "void reply must have no payload");
}

#[test]
fn get_my_sessions_returns_exact_present_empty_parceled_list_slice() {
    let mut host = ServiceHost::standard();
    let installer = package_installer_binder(&mut host);

    let mut reply = call_get_my_sessions(
        &mut host,
        installer,
        FIXTURE_UID as u32,
        2,
        Some(OWN_PACKAGE),
        USER_SYSTEM,
    )
    .expect("getMySessions for owning uid");

    let byte_len = reply.data_size();
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
    assert_eq!(
        reply.read_int32().expect("TypedObject presence"),
        1,
        "empty ParceledListSlice must be present (non-null)"
    );
    assert_eq!(
        reply.read_int32().expect("ParceledListSlice count"),
        0,
        "ParceledListSlice must be empty"
    );
    assert_eq!(
        reply.data_avail(),
        0,
        "reply must be exact (no trailing bytes)"
    );
    assert_eq!(byte_len, 12);
}

#[test]
fn get_my_sessions_rejects_foreign_uid_wrong_package_null_and_cross_user() {
    let mut host = ServiceHost::standard();
    let installer = package_installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let foreign_uid = own_uid + 1;

    let cases = [
        (foreign_uid, Some(OWN_PACKAGE), USER_SYSTEM, "foreign app uid"),
        (0, Some(OWN_PACKAGE), USER_SYSTEM, "root uid"),
        (1000, Some(OWN_PACKAGE), USER_SYSTEM, "system uid"),
        (2000, Some(OWN_PACKAGE), USER_SYSTEM, "shell uid"),
        (own_uid, Some(OTHER_PACKAGE), USER_SYSTEM, "wrong package"),
        (own_uid, Some(""), USER_SYSTEM, "empty package"),
        (own_uid, None, USER_SYSTEM, "null package"),
        (own_uid, Some(OWN_PACKAGE), 1, "secondary user"),
        (own_uid, Some(OWN_PACKAGE), 10, "work profile user"),
        (own_uid, Some(OWN_PACKAGE), -1, "USER_ALL"),
        (100_000 + own_uid, Some(OWN_PACKAGE), USER_SYSTEM, "user 1 caller"),
    ];

    for (uid, pkg, user_id, label) in cases {
        let err = call_get_my_sessions(&mut host, installer, uid, 2, pkg, user_id)
            .expect_err(&format!("{label} must fail"));
        assert_eq!(
            err.exception_code(),
            EX_SECURITY,
            "{label}: expected EX_SECURITY, got {err:?}"
        );
    }
}

#[test]
fn register_callback_deduplicates_duplicate_registration_and_releases_on_unregister() {
    let mut host = ServiceHost::standard();
    let installer = package_installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let cb = guest_binder(0x101);

    let mut reply = call_register_callback(&mut host, installer, own_uid, 2, Some(cb), USER_SYSTEM)
        .expect("first registerCallback");
    assert_empty_void_reply(&mut reply);
    assert_eq!(host.held_refs(cb), 1);

    // Duplicate registration from the same caller and binder must not double-retain.
    let mut dup = call_register_callback(&mut host, installer, own_uid, 2, Some(cb), USER_SYSTEM)
        .expect("duplicate registerCallback");
    assert_empty_void_reply(&mut dup);
    assert_eq!(host.held_refs(cb), 1);
    assert!(host.take_released_binders().is_empty());

    let mut unreg = call_unregister_callback(&mut host, installer, own_uid, 2, Some(cb))
        .expect("unregisterCallback");
    assert_empty_void_reply(&mut unreg);
    assert_eq!(host.held_refs(cb), 0);
    assert_eq!(host.take_released_binders(), vec![cb]);

    // Repeating unregister is a no-op with no extra release.
    let mut again = call_unregister_callback(&mut host, installer, own_uid, 2, Some(cb))
        .expect("second unregisterCallback");
    assert_empty_void_reply(&mut again);
    assert_eq!(host.held_refs(cb), 0);
    assert!(host.take_released_binders().is_empty());
}

#[test]
fn register_and_unregister_isolate_foreign_caller_and_validate_inputs() {
    let mut host = ServiceHost::standard();
    let installer = package_installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let foreign_uid = own_uid + 1;
    let cb1 = guest_binder(0x201);
    let cb2 = guest_binder(0x202);

    let mut reply = call_register_callback(&mut host, installer, own_uid, 2, Some(cb1), USER_SYSTEM)
        .expect("owner registerCallback");
    assert_empty_void_reply(&mut reply);
    assert_eq!(host.held_refs(cb1), 1);

    // Foreign UID cannot claim or steal the owner's callback binder.
    let err = call_register_callback(&mut host, installer, foreign_uid, 3, Some(cb1), USER_SYSTEM)
        .expect_err("foreign uid must not rebind owner callback");
    assert_eq!(err.exception_code(), EX_SECURITY);
    assert_eq!(host.held_refs(cb1), 1);

    // Foreign UID unregister is a no-op and must not release owner's callback.
    let mut unreg_foreign =
        call_unregister_callback(&mut host, installer, foreign_uid, 3, Some(cb1))
            .expect("foreign unregisterCallback is a no-op");
    assert_empty_void_reply(&mut unreg_foreign);
    assert_eq!(host.held_refs(cb1), 1);
    assert!(host.take_released_binders().is_empty());

    // Different PID with the same UID also cannot unregister another process's callback.
    let mut unreg_other_pid =
        call_unregister_callback(&mut host, installer, own_uid, 99, Some(cb1))
            .expect("other pid unregisterCallback is a no-op");
    assert_empty_void_reply(&mut unreg_other_pid);
    assert_eq!(host.held_refs(cb1), 1);

    // Null callbacks and invalid users are rejected without retaining refs.
    let err = call_register_callback(&mut host, installer, own_uid, 2, None, USER_SYSTEM)
        .expect_err("null registerCallback");
    assert_eq!(err.exception_code(), EX_NULL_POINTER);

    let err = call_unregister_callback(&mut host, installer, own_uid, 2, None)
        .expect_err("null unregisterCallback");
    assert_eq!(err.exception_code(), EX_NULL_POINTER);

    for (uid, user_id) in [(own_uid, 10), (own_uid, -1), (100_000 + own_uid, USER_SYSTEM)] {
        let err = call_register_callback(&mut host, installer, uid, 2, Some(cb2), user_id)
            .expect_err("invalid user registerCallback");
        assert_eq!(err.exception_code(), EX_SECURITY);
        assert_eq!(host.held_refs(cb2), 0);
    }

    // Owner can still unregister cleanly.
    let mut unreg_owner = call_unregister_callback(&mut host, installer, own_uid, 2, Some(cb1))
        .expect("owner unregisterCallback");
    assert_empty_void_reply(&mut unreg_owner);
    assert_eq!(host.held_refs(cb1), 0);
    assert_eq!(host.take_released_binders(), vec![cb1]);
}

#[test]
fn process_death_releases_only_dead_process_callbacks() {
    let mut host = ServiceHost::standard();
    let installer = package_installer_binder(&mut host);
    let own_uid = FIXTURE_UID as u32;
    let other_uid = own_uid + 1;
    let cb_dead_1 = guest_binder(0x301);
    let cb_dead_2 = guest_binder(0x302);
    let cb_alive = guest_binder(0x303);

    call_register_callback(&mut host, installer, own_uid, 10, Some(cb_dead_1), USER_SYSTEM)
        .expect("cb_dead_1");
    call_register_callback(&mut host, installer, own_uid, 10, Some(cb_dead_2), USER_SYSTEM)
        .expect("cb_dead_2");
    call_register_callback(&mut host, installer, other_uid, 11, Some(cb_alive), USER_SYSTEM)
        .expect("cb_alive");

    assert_eq!(host.held_refs(cb_dead_1), 1);
    assert_eq!(host.held_refs(cb_dead_2), 1);
    assert_eq!(host.held_refs(cb_alive), 1);

    host.objects_process_died(10);

    assert_eq!(host.held_refs(cb_dead_1), 0);
    assert_eq!(host.held_refs(cb_dead_2), 0);
    assert_eq!(host.held_refs(cb_alive), 1);
    let released = host.take_released_binders();
    assert!(released.contains(&cb_dead_1));
    assert!(released.contains(&cb_dead_2));
    assert!(!released.contains(&cb_alive));

    // After death, the binder can be registered fresh again.
    call_register_callback(&mut host, installer, own_uid, 12, Some(cb_dead_1), USER_SYSTEM)
        .expect("re-register after death");
    assert_eq!(host.held_refs(cb_dead_1), 1);

    host.objects_process_died(11);
    assert_eq!(host.held_refs(cb_alive), 0);
    assert_eq!(host.take_released_binders(), vec![cb_alive]);
}

#[test]
fn mutations_and_unhandled_codes_remain_unsupported() {
    let mut host = ServiceHost::standard();
    let installer = package_installer_binder(&mut host);
    let _caller = CallingGuard::enter(FIXTURE_UID as u32, 2);

    for code in [
        CODE_CREATE_SESSION,
        CODE_UPDATE_SESSION_APP_ICON,
        CODE_UPDATE_SESSION_APP_LABEL,
        CODE_ABANDON_SESSION,
        CODE_OPEN_SESSION,
        CODE_GET_SESSION_INFO,
        CODE_GET_ALL_SESSIONS,
        CODE_GET_STAGED_SESSIONS,
    ] {
        let mut data = request(IPACKAGE_INSTALLER, |_| {});
        let mut reply = Parcel::new();
        let err = host
            .transact(installer, code, &mut data, &mut reply, 0)
            .expect_err(&format!("code {code} must remain unsupported"));
        assert!(
            matches!(
                err,
                ServiceError::UnsupportedAndroidApi {
                    ref interface,
                    code: actual_code,
                    ..
                } if interface == IPACKAGE_INSTALLER && actual_code == code
            ),
            "code {code}: expected UnsupportedAndroidApi, got {err:?}"
        );
    }

    // Wrong interface token must not dispatch to IPackageInstaller handlers.
    let mut wrong_token = request("android.content.pm.IFakeInstaller", |d| {
        d.write_string16(OWN_PACKAGE).expect("package");
        d.write_int32(USER_SYSTEM);
    });
    let mut reply = Parcel::new();
    let err = host
        .transact(installer, CODE_GET_MY_SESSIONS, &mut wrong_token, &mut reply, 0)
        .expect_err("wrong interface token must fail");
    assert!(
        matches!(err, ServiceError::UnsupportedAndroidApi { .. }),
        "expected UnsupportedAndroidApi for wrong interface token, got {err:?}"
    );
}

#[test]
fn malformed_wire_arguments_return_bad_request() {
    let mut host = ServiceHost::standard();
    let installer = package_installer_binder(&mut host);
    let _caller = CallingGuard::enter(FIXTURE_UID as u32, 2);

    // getMySessions with no arguments.
    let mut empty = request(IPACKAGE_INSTALLER, |_| {});
    let mut reply = Parcel::new();
    let err = host
        .transact(installer, CODE_GET_MY_SESSIONS, &mut empty, &mut reply, 0)
        .expect_err("empty getMySessions");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");

    // getMySessions missing userId.
    let mut missing_user = request(IPACKAGE_INSTALLER, |d| {
        d.write_string16(OWN_PACKAGE).expect("package");
    });
    let mut reply = Parcel::new();
    let err = host
        .transact(
            installer,
            CODE_GET_MY_SESSIONS,
            &mut missing_user,
            &mut reply,
            0,
        )
        .expect_err("getMySessions missing userId");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");

    // registerCallback missing userId.
    let mut reg_missing_user = request(IPACKAGE_INSTALLER, |d| {
        d.write_strong_binder(guest_binder(0x401));
    });
    let mut reply = Parcel::new();
    let err = host
        .transact(
            installer,
            CODE_REGISTER_CALLBACK,
            &mut reg_missing_user,
            &mut reply,
            0,
        )
        .expect_err("registerCallback missing userId");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");
}
