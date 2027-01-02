use std::sync::{Arc, Mutex};

use raydo_parcel::{BinderId, Parcel};
use raydo_services::host::ServiceHost;
use raydo_services::misc::{A11yService, A11yState};
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceError;

const AUTOFILL: &str = "android.view.autofill.IAutoFillManager";
const MANAGER: &str = "android.view.accessibility.IAccessibilityManager";
const PACKAGE: &str = "dev.acos.fixtures.a11yprobe";

fn java(wire: u32) -> u64 {
    1 << 32 | u64::from(wire)
}

fn decoded(
    host: &mut ServiceHost,
    service: &str,
    interface: &str,
    code: u32,
    args: Vec<Value>,
) -> std::result::Result<Parcel, ServiceError> {
    let method = raydo_aidl::lookup(interface, code).expect("table row");
    let mut data = raydo_services::codec::build_request(interface, method, &args).expect("request");
    let binder = host
        .check_service(service)
        .expect("lookup")
        .expect("binder");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    Ok(reply)
}

fn a11y_state(host: &mut ServiceHost) -> Arc<Mutex<A11yState>> {
    host.ensure(MANAGER)
        .expect("A11yService")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<A11yService>())
        .expect("A11yService")
        .state()
}

fn add_window(state: &Arc<Mutex<A11yState>>) {
    let wms = state
        .lock()
        .unwrap()
        .windows
        .clone()
        .expect("the host wires the LAYER1 window stack");
    let mut wms = wms.lock().unwrap();
    let session = wms.allocate_session();
    wms.wm
        .add_to_display_as_user(
            session,
            BinderId(0x1000),
            raydo_wm::codec::LayoutParams::application(PACKAGE, "Probe"),
            0,
        )
        .expect("window add");
}

fn connection_id(host: &mut ServiceHost) -> i32 {
    let window = 0x1000;
    let args = vec![
        Value::Binder(Some(BinderId(window))),
        Value::Binder(Some(BinderId(java(0x99)))),
        Value::Binder(Some(BinderId(java(0x51)))),
        Value::Str(Some(PACKAGE.to_string())),
        Value::Int(0),
    ];
    let mut reply = decoded(host, "accessibility", MANAGER, 7, args).expect("add connection");
    assert_eq!(reply.read_int32().unwrap(), 0);
    reply.read_int32().expect("window id")
}

fn attributes(title: &str, locales: &str) -> Value {
    Value::TypedObject(Parcelable::ordered(
        "android.view.accessibility.AccessibilityWindowAttributes",
        vec![
            Value::Str(Some(title.to_string())),
            Value::TypedObject(Parcelable::ordered(
                "android.os.LocaleList",
                vec![Value::Str8(Some(locales.to_string()))],
            )),
        ],
    ))
}

#[test]
fn set_has_callback_is_accepted_as_a_oneway_call() {
    let mut host = ServiceHost::standard();
    let reply = decoded(
        &mut host,
        "autofill",
        AUTOFILL,
        11,
        vec![Value::Int(i32::MAX), Value::Int(0), Value::Bool(true)],
    )
    .expect("setHasCallback");
    assert_eq!(reply.data_size(), 4, "oneway reply is the exception header only");

    let error = decoded(
        &mut host,
        "autofill",
        AUTOFILL,
        4,
        vec![Value::Binder(Some(BinderId(java(0x71))))],
    )
    .expect_err("getFillEventHistory stays unsupported");
    assert!(
        matches!(error, ServiceError::UnsupportedAndroidApi { ref method, .. } if method == "getFillEventHistory"),
        "{error:?}"
    );
}

#[test]
fn set_accessibility_window_attributes_updates_known_window_only() {
    let mut host = ServiceHost::standard();
    let state = a11y_state(&mut host);
    add_window(&state);
    let window_id = connection_id(&mut host);

    let reply = decoded(
        &mut host,
        "accessibility",
        MANAGER,
        31,
        vec![
            Value::Int(0),
            Value::Int(window_id),
            Value::Int(0),
            attributes("Main window", "en-US"),
        ],
    )
    .expect("setAccessibilityWindowAttributes");
    assert_eq!(reply.data_size(), 4, "oneway reply is the exception header only");
    let windows = state.lock().unwrap().window_snapshot();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].title.as_deref(), Some("Main window"));
    assert_eq!(windows[0].locales.as_deref(), Some("en-US"));

    let _ = decoded(
        &mut host,
        "accessibility",
        MANAGER,
        31,
        vec![
            Value::Int(0),
            Value::Int(4242),
            Value::Int(0),
            attributes("Unknown window", "fr-FR"),
        ],
    )
    .expect("unknown window attribute call");
    let windows = state.lock().unwrap().window_snapshot();
    assert_eq!(windows[0].title.as_deref(), Some("Main window"));
    assert_eq!(windows[0].locales.as_deref(), Some("en-US"));

    let error = decoded(
        &mut host,
        "accessibility",
        MANAGER,
        28,
        vec![Value::Bool(true), Value::Int(0)],
    )
    .expect_err("unhandled accessibility call stays unsupported");
    assert!(
        matches!(error, ServiceError::UnsupportedAndroidApi { code: 28, .. }),
        "{error:?}"
    );
}
