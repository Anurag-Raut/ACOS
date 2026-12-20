//! Wire and service tests for `IPackageManager.isInstantApp` (code 146).
//!
//! Layout from `crates/acos-aidl/src/generated/tables.rs` (API-34 image):
//! * code 146 `isInstantApp(String packageName, int userId) -> boolean`
//!   (`args: [Str16, I32]`, `reply: [Bool]`)
//!
//! ACOS supports only user `0` (`UserHandle.USER_SYSTEM`) and installs no
//! ephemeral/instant apps, so a valid query for the primary package, an unknown
//! package, or a null package name in user `0` returns `false`. Invalid user
//! IDs and malformed arguments return `ServiceError::BadRequest`, and unrelated
//! `notifyPackageUse` (code 105) remains `UNSUPPORTED_ANDROID_API`.

use std::sync::{Arc, Mutex};

use acos_aidl::{MethodInfo, WireOp};
use acos_parcel::{BinderId, Parcel};
use acos_services::exception::{EX_ILLEGAL_ARGUMENT, NO_EXCEPTION};
use acos_services::host::{ServiceObject, Wiring};
use acos_services::pms::{PmsService, PmsState};
use acos_services::value::Value;
use acos_services::{ServiceError, ServiceHost};

const IPACKAGE_MANAGER: &str = "android.content.pm.IPackageManager";
const CODE_NOTIFY_PACKAGE_USE: u32 = 105;
const CODE_IS_INSTANT_APP: u32 = 146;
const OWN_PACKAGE: &str = "dev.acos.fixtures.hello";
const UNKNOWN_PACKAGE: &str = "com.example.does.not.exist";

fn pms_binder(host: &mut ServiceHost) -> BinderId {
    host.binder_for_descriptor(IPACKAGE_MANAGER)
        .expect("IPackageManager node")
}

fn request(build: impl FnOnce(&mut Parcel)) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(IPACKAGE_MANAGER).expect("token");
    build(&mut data);
    data.set_data_position(0);
    data
}

fn call_is_instant_app(
    host: &mut ServiceHost,
    package: Option<&str>,
    user_id: i32,
) -> std::result::Result<bool, ServiceError> {
    let binder = pms_binder(host);
    let mut data = request(|d| {
        match package {
            Some(name) => d.write_string16(name).expect("package"),
            None => d.write_int32(-1),
        }
        d.write_int32(user_id);
    });
    let mut reply = Parcel::new();
    host.transact(binder, CODE_IS_INSTANT_APP, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
    let value = reply.read_bool().expect("isInstantApp bool");
    assert_eq!(reply.data_avail(), 0, "reply must be exactly one bool");
    Ok(value)
}

fn is_instant_app_method() -> MethodInfo {
    MethodInfo {
        name: "isInstantApp".to_string(),
        signature: "(Ljava/lang/String;I)Z".to_string(),
        return_type: "Z".to_string(),
        code: CODE_IS_INSTANT_APP,
        oneway: false,
        args: vec![WireOp::Str16, WireOp::I32],
        reply: vec![WireOp::Bool],
        incomplete: None,
    }
}

#[test]
fn is_instant_app_returns_false_for_own_unknown_and_null_package_in_user_0() {
    let mut host = ServiceHost::standard();
    assert_eq!(call_is_instant_app(&mut host, Some(OWN_PACKAGE), 0), Ok(false));
    assert_eq!(
        call_is_instant_app(&mut host, Some(UNKNOWN_PACKAGE), 0),
        Ok(false)
    );
    assert_eq!(call_is_instant_app(&mut host, None, 0), Ok(false));
}

#[test]
fn is_instant_app_rejects_invalid_and_unsupported_user_ids() {
    let mut host = ServiceHost::standard();
    for user_id in [-1, -2, -10000, 1, 10, 99] {
        let err = call_is_instant_app(&mut host, Some(OWN_PACKAGE), user_id)
            .expect_err("non-system user must be rejected");
        assert!(
            matches!(err, ServiceError::BadRequest { ref interface, ref method, .. }
                if interface == IPACKAGE_MANAGER && method == "isInstantApp"),
            "user_id={user_id}: expected BadRequest for isInstantApp, got {err:?}"
        );
        assert_eq!(err.exception_code(), EX_ILLEGAL_ARGUMENT);
    }
}

#[test]
fn is_instant_app_rejects_malformed_wire_and_direct_arguments() {
    let mut host = ServiceHost::standard();
    let binder = pms_binder(&mut host);

    // Only interface token (missing packageName and userId).
    let mut empty = request(|_| {});
    let mut reply = Parcel::new();
    let err = host
        .transact(binder, CODE_IS_INSTANT_APP, &mut empty, &mut reply, 0)
        .expect_err("empty request must fail");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");

    // Missing userId after packageName.
    let mut missing_user = request(|d| {
        d.write_string16(OWN_PACKAGE).expect("package");
    });
    let mut reply = Parcel::new();
    let err = host
        .transact(binder, CODE_IS_INSTANT_APP, &mut missing_user, &mut reply, 0)
        .expect_err("missing userId must fail");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");

    // Hostile Str16 length.
    let mut hostile_len = request(|d| {
        d.write_int32(i32::MAX);
    });
    let mut reply = Parcel::new();
    let err = host
        .transact(binder, CODE_IS_INSTANT_APP, &mut hostile_len, &mut reply, 0)
        .expect_err("hostile string length must fail");
    assert!(matches!(err, ServiceError::BadRequest { .. }), "{err:?}");

    // Direct ServiceObject::call arity/type validation.
    let mut service = PmsService::new(
        Arc::new(Mutex::new(PmsState::hello_views())),
        Wiring::default(),
    );
    let method = is_instant_app_method();
    for bad_args in [
        vec![],
        vec![Value::Str(Some(OWN_PACKAGE.to_string()))],
        vec![
            Value::Str(Some(OWN_PACKAGE.to_string())),
            Value::Int(0),
            Value::Int(0),
        ],
        vec![Value::Int(123), Value::Int(0)],
        vec![Value::Str(Some(OWN_PACKAGE.to_string())), Value::Bool(false)],
    ] {
        let err = service
            .call(IPACKAGE_MANAGER, &method, &bad_args)
            .expect_err("malformed direct args must fail");
        assert!(
            matches!(err, ServiceError::BadRequest { ref interface, ref method, .. }
                if interface == IPACKAGE_MANAGER && method == "isInstantApp"),
            "bad_args={bad_args:?}: expected BadRequest, got {err:?}"
        );
    }
}

#[test]
fn notify_package_use_remains_unsupported() {
    let mut host = ServiceHost::standard();
    let binder = pms_binder(&mut host);
    let mut data = request(|d| {
        d.write_string16(OWN_PACKAGE).expect("package");
        d.write_int32(0);
    });
    let mut reply = Parcel::new();
    let err = host
        .transact(binder, CODE_NOTIFY_PACKAGE_USE, &mut data, &mut reply, 0)
        .expect_err("notifyPackageUse must remain unsupported");
    assert!(
        matches!(
            err,
            ServiceError::UnsupportedAndroidApi {
                ref interface,
                code: CODE_NOTIFY_PACKAGE_USE,
                ref method,
            } if interface == IPACKAGE_MANAGER && method == "notifyPackageUse"
        ),
        "expected UnsupportedAndroidApi for notifyPackageUse (105), got {err:?}"
    );
}
