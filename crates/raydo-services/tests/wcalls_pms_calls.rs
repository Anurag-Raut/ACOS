//! W-CALLS item 6: the remaining `IPackageManager` calls seen in the app sweep.
//!
//! * `notifyPackageUse` (105) is oneway and records `(package, reason)`.
//! * `getReceiverInfo` (13) resolves a manifest receiver to `ActivityInfo`,
//!   honoring `MATCH_DISABLED_COMPONENTS`.
//! * `getModuleInfo` (179) replies a typed null for packages with no module
//!   metadata.
//! * `setComponentEnabledSettings` (84) decodes
//!   `List<PackageManager.ComponentEnabledSetting>` and applies the batch
//!   atomically.

use raydo_parcel::{BinderId, Parcel};
use raydo_services::ams::DeclaredComponent;
use raydo_services::exception::NO_EXCEPTION;
use raydo_services::value::Value;
use raydo_services::{ServiceError, ServiceHost};

const IPACKAGE_MANAGER: &str = "android.content.pm.IPackageManager";
const PACKAGE: &str = "dev.acos.fixtures.helloviews";
const ACTIVITY: &str = "dev.acos.fixtures.helloviews.MainActivity";
const RECEIVER: &str = "dev.acos.fixtures.helloviews.SmsReceiver";
const MATCH_DISABLED_COMPONENTS: i64 = 0x200;
const DEFAULT: i32 = 0;
const ENABLED: i32 = 1;
const DISABLED: i32 = 2;

fn pms_binder(host: &mut ServiceHost) -> BinderId {
    host.binder_for_descriptor(IPACKAGE_MANAGER)
        .expect("IPackageManager node")
}

fn transact(
    host: &mut ServiceHost,
    code: u32,
    data: &mut Parcel,
    flags: u32,
) -> std::result::Result<Parcel, ServiceError> {
    let binder = pms_binder(host);
    let mut reply = Parcel::new();
    host.transact(binder, code, data, &mut reply, flags)?;
    reply.set_data_position(0);
    Ok(reply)
}

fn no_exception(reply: &mut Parcel) {
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
}

fn request(build: impl FnOnce(&mut Parcel)) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(IPACKAGE_MANAGER).expect("token");
    build(&mut data);
    data.set_data_position(0);
    data
}

fn write_component(data: &mut Parcel, package: &str, class: &str) {
    data.write_int32(1);
    data.write_string16(package).expect("package");
    data.write_string16(class).expect("class");
}

fn write_setting(
    data: &mut Parcel,
    package: Option<&str>,
    component: Option<(&str, &str)>,
    state: i32,
    flags: i32,
) {
    let mut byte = 0u8;
    if package.is_some() {
        byte |= 0x1;
    }
    if component.is_some() {
        byte |= 0x2;
    }
    data.write_byte(byte as i8);
    if let Some(package) = package {
        data.write_string16(package).expect("setting package");
    }
    if let Some((package, class)) = component {
        data.write_int32(1);
        data.write_string16(package).expect("component package");
        data.write_string16(class).expect("component class");
    }
    data.write_int32(state);
    data.write_int32(flags);
}

fn batch_request(settings: &[(Option<&str>, Option<(&str, &str)>, i32, i32)]) -> Parcel {
    request(|data| {
        data.write_int32(i32::try_from(settings.len()).expect("count"));
        for (package, component, state, flags) in settings {
            data.write_int32(1);
            write_setting(data, *package, *component, *state, *flags);
        }
        data.write_int32(0);
        data.write_string16(PACKAGE).expect("caller");
    })
}

fn add_receiver(host: &mut ServiceHost) {
    let state = host.pms_state().expect("pms state");
    state
        .lock()
        .unwrap()
        .packages[0]
        .manifest
        .receivers
        .push(DeclaredComponent {
            package: PACKAGE.to_string(),
            class: RECEIVER.to_string(),
            exported: true,
            permission: Some("android.permission.SMS".to_string()),
            launch_mode: 0,
            filters: Vec::new(),
        });
}

fn component_setting(host: &mut ServiceHost, package: &str, class: &str) -> i32 {
    let mut data = request(|d| {
        write_component(d, package, class);
        d.write_int32(0);
    });
    let mut reply = transact(host, 85, &mut data, 0).expect("getComponentEnabledSetting");
    no_exception(&mut reply);
    let value = reply.read_int32().expect("setting");
    assert_eq!(reply.data_avail(), 0);
    value
}

#[test]
fn notify_package_use_accepts_well_formed_and_rejects_malformed_arguments() {
    let mut host = ServiceHost::standard();
    let mut data = request(|d| {
        d.write_string16(PACKAGE).expect("package");
        d.write_int32(0);
    });
    let binder = pms_binder(&mut host);
    let mut reply = Parcel::new();
    host.transact(binder, 105, &mut data, &mut reply, 1)
        .expect("oneway notifyPackageUse");
    assert_eq!(reply.data_size(), 0);
    let state = host.pms_state().expect("pms state");
    assert_eq!(
        state.lock().unwrap().package_uses,
        vec![(PACKAGE.to_string(), 0)]
    );

    let mut bad = request(|d| {
        d.write_int32(i32::MAX);
    });
    let err = transact(&mut host, 105, &mut bad, 1)
        .expect_err("hostile string length must fail");
    assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{err}");
}

#[test]
fn get_receiver_info_returns_declared_receiver_and_respects_disabled_flag() {
    let mut host = ServiceHost::standard();
    add_receiver(&mut host);
    let mut data = request(|d| {
        write_component(d, PACKAGE, RECEIVER);
        d.write_int64(0);
        d.write_int32(0);
    });
    let mut reply = transact(&mut host, 13, &mut data, 0).expect("getReceiverInfo");
    no_exception(&mut reply);
    assert_eq!(reply.read_int32().expect("typed presence"), 1);
    let info = raydo_services::parcelable::read_payload(
        "android.content.pm.ActivityInfo",
        &mut reply,
    )
    .expect("ActivityInfo payload");
    assert_eq!(info.field(0).and_then(Value::as_str), Some(RECEIVER));
    assert_eq!(info.field(1).and_then(Value::as_str), Some(PACKAGE));
    assert_eq!(info.field(14).and_then(Value::as_int), Some(1));
    assert_eq!(info.field(15).and_then(Value::as_int), Some(1));
    assert_eq!(reply.data_avail(), 0);

    let mut unknown = request(|d| {
        write_component(d, PACKAGE, "dev.acos.fixtures.helloviews.NoReceiver");
        d.write_int64(0);
        d.write_int32(0);
    });
    let mut reply = transact(&mut host, 13, &mut unknown, 0).expect("unknown receiver");
    no_exception(&mut reply);
    assert_eq!(reply.read_int32().expect("null typed object"), 0);
    assert_eq!(reply.data_avail(), 0);

    host.pms_state()
        .expect("pms state")
        .lock()
        .unwrap()
        .set_component_setting(PACKAGE, RECEIVER, DISABLED);
    let mut disabled = request(|d| {
        write_component(d, PACKAGE, RECEIVER);
        d.write_int64(0);
        d.write_int32(0);
    });
    let mut reply = transact(&mut host, 13, &mut disabled, 0).expect("disabled receiver");
    no_exception(&mut reply);
    assert_eq!(reply.read_int32().expect("disabled returns null"), 0);
    assert_eq!(reply.data_avail(), 0);

    let mut include = request(|d| {
        write_component(d, PACKAGE, RECEIVER);
        d.write_int64(MATCH_DISABLED_COMPONENTS);
        d.write_int32(0);
    });
    let mut reply = transact(&mut host, 13, &mut include, 0)
        .expect("disabled receiver with MATCH_DISABLED_COMPONENTS");
    no_exception(&mut reply);
    assert_eq!(reply.read_int32().expect("typed presence"), 1);
    let info = raydo_services::parcelable::read_payload(
        "android.content.pm.ActivityInfo",
        &mut reply,
    )
    .expect("ActivityInfo payload");
    assert_eq!(info.field(14).and_then(Value::as_int), Some(0));
    assert_eq!(reply.data_avail(), 0);
}

#[test]
fn get_module_info_answers_null_and_rejects_truncated_arguments() {
    for package in [PACKAGE, "com.example.not.a.module"] {
        let mut host = ServiceHost::standard();
        let mut data = request(|d| {
            d.write_string16(package).expect("package");
            d.write_int32(0);
        });
        let mut reply = transact(&mut host, 179, &mut data, 0).expect("getModuleInfo");
        no_exception(&mut reply);
        assert_eq!(reply.read_int32().expect("typed object presence"), 0);
        assert_eq!(reply.data_avail(), 0);
    }

    let mut host = ServiceHost::standard();
    let mut truncated = request(|d| {
        d.write_string16(PACKAGE).expect("package");
    });
    let err = transact(&mut host, 179, &mut truncated, 0)
        .expect_err("missing flags must fail");
    assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{err}");
}

#[test]
fn set_component_enabled_settings_applies_the_batch_and_validates_atomically() {
    let mut host = ServiceHost::standard();
    add_receiver(&mut host);
    assert_eq!(component_setting(&mut host, PACKAGE, ACTIVITY), DEFAULT);

    let mut data = batch_request(&[
        (None, Some((PACKAGE, ACTIVITY)), DISABLED, 1),
        (None, Some((PACKAGE, RECEIVER)), ENABLED, 1),
    ]);
    let mut reply = transact(&mut host, 84, &mut data, 0).expect("batch settings");
    no_exception(&mut reply);
    assert_eq!(reply.data_avail(), 0);
    assert_eq!(component_setting(&mut host, PACKAGE, ACTIVITY), DISABLED);
    assert_eq!(component_setting(&mut host, PACKAGE, RECEIVER), ENABLED);

    let mut invalid = batch_request(&[
        (None, Some((PACKAGE, ACTIVITY)), ENABLED, 1),
        (None, Some((PACKAGE, RECEIVER)), 9, 1),
    ]);
    let err = transact(&mut host, 84, &mut invalid, 0)
        .expect_err("invalid state must reject the batch");
    assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{err}");
    assert_eq!(
        component_setting(&mut host, PACKAGE, ACTIVITY),
        DISABLED,
        "the rejected batch must not partially apply"
    );
    assert_eq!(
        component_setting(&mut host, PACKAGE, RECEIVER),
        ENABLED,
        "the rejected batch must not partially apply"
    );

    let mut duplicate = batch_request(&[
        (None, Some((PACKAGE, ACTIVITY)), ENABLED, 0),
        (None, Some((PACKAGE, ACTIVITY)), DISABLED, 0),
    ]);
    let err = transact(&mut host, 84, &mut duplicate, 0)
        .expect_err("duplicate component must reject");
    assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{err}");

    let mut empty = batch_request(&[]);
    let err = transact(&mut host, 84, &mut empty, 0).expect_err("empty batch");
    assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{err}");

    let mut unknown = batch_request(&[(None, Some((PACKAGE, "no.such.Class")), ENABLED, 0)]);
    let err = transact(&mut host, 84, &mut unknown, 0).expect_err("unknown component");
    assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{err}");

    let mut truncated = request(|d| {
        d.write_int32(2);
        d.write_int32(1);
    });
    let err = transact(&mut host, 84, &mut truncated, 0).expect_err("truncated settings");
    assert_eq!(err.code(), "SERVICE_BAD_REQUEST", "{err}");
}

#[test]
fn set_component_enabled_settings_supports_package_level_entries() {
    let mut host = ServiceHost::standard();
    let mut data = batch_request(&[(Some(PACKAGE), None, DISABLED, 0)]);
    let mut reply = transact(&mut host, 84, &mut data, 0).expect("package-level batch");
    no_exception(&mut reply);
    assert_eq!(reply.data_avail(), 0);

    let mut query = request(|d| {
        d.write_string16(PACKAGE).expect("package");
        d.write_int32(0);
    });
    let mut reply = transact(&mut host, 87, &mut query, 0).expect("getApplicationEnabledSetting");
    no_exception(&mut reply);
    assert_eq!(reply.read_int32().expect("application setting"), DISABLED);
    assert_eq!(reply.data_avail(), 0);
    let state = host.pms_state().expect("pms state");
    assert!(!state.lock().unwrap().is_component_enabled(PACKAGE, ACTIVITY));
}
