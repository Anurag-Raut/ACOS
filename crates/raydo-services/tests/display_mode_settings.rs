use raydo_aidl::MethodInfo;
use raydo_parcel::Parcel;
use raydo_services::display::DisplayMode;
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, EX_SECURITY};
use raydo_services::host::ServiceHost;
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceError;

const IFACE: &str = "android.hardware.display.IDisplayManager";
const APP_UID: u32 = 10_192;

struct IdentityGuard;

impl IdentityGuard {
    fn app() -> Self {
        raydo_parcel::push_calling_identity(APP_UID, 2000);
        Self
    }

    fn shell() -> Self {
        raydo_parcel::push_calling_identity(1000, 1000);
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

fn call(
    host: &mut ServiceHost,
    method_name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = host
        .check_service("display")
        .expect("service lookup")
        .expect("display is registered by the core registry");
    let m = method(method_name);
    let mut data = raydo_services::codec::build_request(IFACE, m, args).expect("request encodes");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, m.code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap_or(-1), 0);
    let mut values = Vec::new();
    for op in &m.reply {
        values.push(raydo_services::codec::read_op(&mut reply, op).expect("reply decodes"));
    }
    Ok(values)
}

fn mode_parcelable(mode: &DisplayMode) -> Parcelable {
    Parcelable::ordered(
        "android.view.Display$Mode",
        vec![
            Value::Int(mode.mode_id),
            Value::Int(mode.width),
            Value::Int(mode.height),
            Value::Float(mode.refresh_rate),
            Value::FloatArray(Some(mode.alternative_refresh_rates.clone())),
            Value::IntArray(Some(mode.supported_hdr_types.clone())),
        ],
    )
}

fn session() -> ServiceHost {
    ServiceHost::standard()
}

#[test]
fn refresh_rate_switching_type_round_trips_with_shell_identity() {
    let mut host = session();
    let initial = call(&mut host, "getRefreshRateSwitchingType", &[]).expect("get switching type");
    assert_eq!(initial, vec![Value::Int(1)]);
    {
        let _shell = IdentityGuard::shell();
        call(
            &mut host,
            "setRefreshRateSwitchingType",
            &[Value::Int(2)],
        )
        .expect("set switching type");
    }
    let updated = call(&mut host, "getRefreshRateSwitchingType", &[]).expect("get switching type");
    assert_eq!(updated, vec![Value::Int(2)]);
    {
        let _shell = IdentityGuard::shell();
        let bad = call(&mut host, "setRefreshRateSwitchingType", &[Value::Int(7)])
            .expect_err("out-of-range switching type is rejected");
        match bad {
            ServiceError::Android { code, .. } => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("unexpected error {other:?}"),
        }
        let low = call(&mut host, "setRefreshRateSwitchingType", &[Value::Int(-1)])
            .expect_err("negative switching type is rejected");
        match low {
            ServiceError::Android { code, .. } => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("unexpected error {other:?}"),
        }
    }
    assert_eq!(
        call(&mut host, "getRefreshRateSwitchingType", &[]).expect("get switching type"),
        vec![Value::Int(2)]
    );
}

#[test]
fn app_without_permission_cannot_change_display_mode_policy() {
    let mut host = session();
    let _app = IdentityGuard::app();
    let denied = call(&mut host, "setRefreshRateSwitchingType", &[Value::Int(0)])
        .expect_err("app lacks MODIFY_REFRESH_RATE_SWITCHING_TYPE");
    match denied {
        ServiceError::Android { code, .. } => assert_eq!(code, EX_SECURITY),
        other => panic!("unexpected error {other:?}"),
    }
    let denied = call(
        &mut host,
        "setShouldAlwaysRespectAppRequestedMode",
        &[Value::Bool(true)],
    )
    .expect_err("app lacks OVERRIDE_DISPLAY_MODE_REQUESTS");
    match denied {
        ServiceError::Android { code, .. } => assert_eq!(code, EX_SECURITY),
        other => panic!("unexpected error {other:?}"),
    }
    let denied = call(
        &mut host,
        "setUserPreferredDisplayMode",
        &[Value::Int(0), Value::TypedObject(Parcelable::Null)],
    )
    .expect_err("app lacks MODIFY_USER_PREFERRED_DISPLAY_MODE");
    match denied {
        ServiceError::Android { code, .. } => assert_eq!(code, EX_SECURITY),
        other => panic!("unexpected error {other:?}"),
    }
}

#[test]
fn preferred_display_mode_is_checked_against_the_supported_modes() {
    let mut host = session();
    let cleared = call(
        &mut host,
        "getUserPreferredDisplayMode",
        &[Value::Int(0)],
    )
    .expect("get user preferred mode");
    assert_eq!(cleared, vec![Value::TypedObject(Parcelable::Null)]);
    let system = call(&mut host, "getSystemPreferredDisplayMode", &[Value::Int(0)])
        .expect("get system preferred mode");
    assert_eq!(system, vec![Value::TypedObject(Parcelable::Null)]);

    let supported = DisplayMode::new(1, 1080, 2400, 60.0);
    {
        let _shell = IdentityGuard::shell();
        call(
            &mut host,
            "setUserPreferredDisplayMode",
            &[
                Value::Int(0),
                Value::TypedObject(mode_parcelable(&supported)),
            ],
        )
        .expect("set supported mode");
        let bad = call(
            &mut host,
            "setUserPreferredDisplayMode",
            &[
                Value::Int(0),
                Value::TypedObject(mode_parcelable(&DisplayMode::new(9, 640, 480, 30.0))),
            ],
        )
        .expect_err("unsupported mode is rejected");
        match bad {
            ServiceError::Android { code, .. } => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("unexpected error {other:?}"),
        }
        let bad_display = call(
            &mut host,
            "setUserPreferredDisplayMode",
            &[
                Value::Int(4),
                Value::TypedObject(mode_parcelable(&DisplayMode::new(1, 1080, 2400, 60.0))),
            ],
        )
        .expect_err("unknown display is rejected");
        match bad_display {
            ServiceError::Android { code, .. } => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("unexpected error {other:?}"),
        }
    }
    let stored = call(
        &mut host,
        "getUserPreferredDisplayMode",
        &[Value::Int(0)],
    )
    .expect("get user preferred mode");
    let Some(Value::TypedObject(Parcelable::Ordered { class, values })) = stored.first() else {
        panic!("expected Display.Mode parcelable, got {stored:?}");
    };
    assert_eq!(class, "android.view.Display$Mode");
    assert_eq!(values[0], Value::Int(1));
    assert_eq!(values[1], Value::Int(1080));
    assert_eq!(values[2], Value::Int(2400));

    {
        let _shell = IdentityGuard::shell();
        call(
            &mut host,
            "setUserPreferredDisplayMode",
            &[Value::Int(0), Value::TypedObject(Parcelable::Null)],
        )
        .expect("clear preferred mode");
        let bad = call(&mut host, "getUserPreferredDisplayMode", &[Value::Int(5)])
            .expect_err("unknown display is rejected on read");
        match bad {
            ServiceError::Android { code, .. } => assert_eq!(code, EX_ILLEGAL_ARGUMENT),
            other => panic!("unexpected error {other:?}"),
        }
        call(
            &mut host,
            "setShouldAlwaysRespectAppRequestedMode",
            &[Value::Bool(true)],
        )
        .expect("enable always respect");
    }
    assert_eq!(
        call(
            &mut host,
            "getUserPreferredDisplayMode",
            &[Value::Int(0)]
        )
        .expect("get cleared mode"),
        vec![Value::TypedObject(Parcelable::Null)]
    );
    assert_eq!(
        call(&mut host, "shouldAlwaysRespectAppRequestedMode", &[])
            .expect("read always respect"),
        vec![Value::Bool(true)]
    );
}
