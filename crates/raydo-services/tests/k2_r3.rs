//! K2/R3: the read-only query replies added for the K1 corpus.
//!
//! Each reply is written with the same `WireOp` list the image's AIDL proxy
//! uses and read back with the matching parcelable spec, so a field-order
//! mistake fails here rather than in a 20-second corpus run.

use raydo_services::codec::{read_args, write_reply};
use raydo_services::parcelable::read_payload;
use raydo_services::pms::PmsState;
use raydo_services::value::{Parcelable, Value};
use raydo_services::{ServiceObject, Wiring};

fn method(interface: &str, name: &str) -> &'static raydo_aidl::MethodInfo {
    raydo_aidl::lookup_by_name(interface, name).expect("AIDL table entry")
}

fn round_trip(interface: &str, name: &str, reply: Vec<Value>) -> Vec<Value> {
    let mut parcel = raydo_parcel::Parcel::new();
    write_reply(
        &mut parcel,
        &method(interface, name).reply,
        &reply,
        interface,
        name,
    )
    .expect("reply encodes");
    parcel.set_data_position(0);
    read_args(&mut parcel, &method(interface, name).reply, interface, name).expect("reply decodes")
}

#[test]
fn memory_info_has_the_image_field_order() {
    let info = Parcelable::ordered(
        "android.app.ActivityManager$MemoryInfo",
        vec![
            Value::Long(1),
            Value::Long(2),
            Value::Long(3),
            Value::Long(4),
            Value::Int(0),
            Value::Long(5),
            Value::Long(6),
            Value::Long(7),
            Value::Long(8),
        ],
    );
    let reply = round_trip(
        "android.app.IActivityManager",
        "getMemoryInfo",
        vec![Value::Cond {
            present: true,
            values: vec![Value::Parcelable(info)],
        }],
    );
    let Value::Cond { present, values } = &reply[0] else {
        panic!("expected the out-parameter conditional");
    };
    assert!(*present);
    assert_eq!(
        values[0].as_parcelable().and_then(Parcelable::class),
        Some("android.app.ActivityManager$MemoryInfo")
    );
}

#[test]
fn running_app_process_info_has_the_image_field_order() {
    let info = Parcelable::ordered(
        "android.app.ActivityManager$RunningAppProcessInfo",
        vec![
            Value::Str(Some("com.example".into())),
            Value::Int(42),
            Value::Int(10_001),
            Value::StringArray(Some(vec![Some("com.example".into())])),
            Value::StringArray(None),
            Value::Int(5),
            Value::Int(0),
            Value::Int(100),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Parcelable(Parcelable::Null),
            Value::Int(0),
            Value::Int(2),
            Value::Int(1),
            Value::Long(0),
        ],
    );
    let reply = round_trip(
        "android.app.IActivityManager",
        "getMyMemoryState",
        vec![Value::Cond {
            present: true,
            values: vec![Value::Parcelable(info)],
        }],
    );
    let Value::Cond { present, values } = &reply[0] else {
        panic!("expected the out-parameter conditional");
    };
    assert!(*present);
    let decoded = values[0].as_parcelable().expect("parcelable");
    assert_eq!(
        decoded.class(),
        Some("android.app.ActivityManager$RunningAppProcessInfo")
    );
    let fields = decoded.fields().expect("ordered fields");
    assert_eq!(fields.len(), 16);
    assert_eq!(fields[1].as_int(), Some(42));
    assert_eq!(fields[2].as_int(), Some(10_001));
    assert_eq!(fields[7].as_int(), Some(100));
}

#[test]
fn running_app_process_info_round_trips_a_non_null_importance_component() {
    let component = Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some("com.example".into())),
            Value::Str(Some("com.example.Service".into())),
        ],
    );
    let info = Parcelable::ordered(
        "android.app.ActivityManager$RunningAppProcessInfo",
        vec![
            Value::Str(Some("com.example".into())),
            Value::Int(42),
            Value::Int(10_001),
            Value::StringArray(None),
            Value::StringArray(None),
            Value::Int(0),
            Value::Int(0),
            Value::Int(300),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            Value::Parcelable(component),
            Value::Int(0),
            Value::Int(10),
            Value::Int(0),
            Value::Long(77),
        ],
    );
    let reply = round_trip(
        "android.app.IActivityManager",
        "getMyMemoryState",
        vec![Value::Cond {
            present: true,
            values: vec![Value::Parcelable(info)],
        }],
    );
    let Value::Cond { values, .. } = &reply[0] else {
        panic!("expected the out-parameter conditional");
    };
    let fields = values[0]
        .as_parcelable()
        .and_then(Parcelable::fields)
        .expect("ordered fields");
    assert_eq!(fields.len(), 16, "a read never desyncs on the two-string form");
    assert_eq!(
        fields[11].as_parcelable().and_then(Parcelable::class),
        Some("android.content.ComponentName")
    );
    assert_eq!(fields[13].as_int(), Some(10));
    assert_eq!(fields[15], Value::Long(77));
}

#[test]
fn install_source_info_has_the_image_field_order() {
    let info = Parcelable::ordered(
        "android.content.pm.InstallSourceInfo",
        vec![
            Value::Str(None),
            Value::NamedParcelable(Parcelable::Null),
            Value::Str(None),
            Value::Str(None),
            Value::Str8(None),
            Value::Int(0),
        ],
    );
    let mut parcel = raydo_parcel::Parcel::new();
    write_reply(
        &mut parcel,
        &[raydo_aidl::WireOp::TypedObject {
            class: "android.content.pm.InstallSourceInfo".into(),
            nullable: true,
        }],
        &[Value::TypedObject(info)],
        "android.content.pm.IPackageManager",
        "getInstallSourceInfo",
    )
    .expect("encodes");
    parcel.set_data_position(0);
    assert_eq!(parcel.read_int32().expect("typed presence"), 1);
    let decoded =
        read_payload("android.content.pm.InstallSourceInfo", &mut parcel).expect("decodes");
    assert_eq!(
        decoded.class(),
        Some("android.content.pm.InstallSourceInfo")
    );
}

#[test]
fn permission_controller_name_is_the_aosp_module_package() {
    let state = std::sync::Arc::new(std::sync::Mutex::new(PmsState::hello_views()));
    let mut pms = raydo_services::pms::PmsService::new(state, Wiring::default());
    let reply = pms
        .call(
            "android.content.pm.IPackageManager",
            method(
                "android.content.pm.IPackageManager",
                "getPermissionControllerPackageName",
            ),
            &[],
        )
        .expect("supported")
        .reply;
    assert_eq!(reply[0].as_str(), Some("com.android.permissioncontroller"));
}
