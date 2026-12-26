//! Wire tests for `IMediaRouterService`: the answers of a device whose only
//! output is the built-in speaker, as an ordinary app reads them.

use acos_parcel::registry::{pop_calling_identity, push_calling_identity};
use acos_parcel::{BinderId, Parcel};
use acos_services::error::ServiceError;
use acos_services::module::{ModuleSpec, Profile, SessionModules};
use acos_services::{codec, ServiceHost, Value};

const ROUTER: &str = "android.media.IMediaRouterService";
const UID: u32 = 10_401;
const PACKAGE: &str = "dev.acos.fixtures.router";
const CLIENT: Value = Value::Binder(Some(BinderId((1 << 32) | 41)));

fn call(host: &mut ServiceHost, name: &str, args: &[Value]) -> Result<Parcel, ServiceError> {
    let binder = host.check_service("media_router").expect("lookup").expect("media_router");
    let method = host.method(ROUTER, name).unwrap_or_else(|| panic!("method {name}")).clone();
    let mut data = codec::build_request(ROUTER, &method, args)?;
    data.set_data_position(0);
    let mut reply = Parcel::new();
    push_calling_identity(UID, 100);
    let result = host.transact(binder, method.code, &mut data, &mut reply, 0);
    pop_calling_identity();
    result?;
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception word"), 0, "{name}");
    Ok(reply)
}

fn string(value: &str) -> Value {
    Value::Str(Some(value.into()))
}

fn session(media_session: Profile) -> SessionModules {
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec::new("media.session", media_session)])
        .expect("attach");
    session.host_mut().pms_state().expect("pms").lock().expect("lock").uid_packages =
        [(UID as i32, PACKAGE.to_string())].into_iter().collect();
    session
}

#[test]
fn an_app_registers_selects_its_route_and_reads_no_global_state() {
    for profile in [Profile::Off, Profile::Scripted] {
        let mut session = session(profile);
        let host = session.host_mut();
        let register = [CLIENT, string(PACKAGE), Value::Int(0)];
        for (name, args) in [
            ("registerClientAsUser", register.as_slice()),
            ("setDiscoveryRequest", &[CLIENT, Value::Int(3), Value::Bool(true)]),
            ("setSelectedRoute", &[CLIENT, Value::Str(None), Value::Bool(false)]),
            ("unregisterClient", &[CLIENT]),
        ] {
            let reply = call(host, name, args).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(reply.data_position(), reply.data_size(), "{name} answers void");
        }
        let mut active = call(host, "isPlaybackActive", &[CLIENT]).expect("isPlaybackActive");
        assert!(!active.read_bool().expect("bool"), "no player is started");
        let mut state = call(host, "getState", &[CLIENT]).expect("getState");
        assert_eq!(state.read_int32().expect("presence"), 0, "an app without the permission reads null");
        assert_eq!(state.data_position(), state.data_size());
    }
}

#[test]
fn a_foreign_package_name_and_an_unmodelled_call_are_refused() {
    let mut session = session(Profile::Off);
    let host = session.host_mut();
    let error = call(
        host,
        "registerClientAsUser",
        &[CLIENT, string("dev.acos.fixtures.other"), Value::Int(0)],
    )
    .expect_err("another package");
    assert!(matches!(error, ServiceError::Android { code: -1, .. }), "{error:?}");
    let error = call(host, "requestSetVolume", &[CLIENT, string("route"), Value::Int(3)])
        .expect_err("no global route exists");
    assert!(
        matches!(error, ServiceError::UnsupportedAndroidApi { ref method, .. } if method == "requestSetVolume"),
        "{error:?}"
    );
}

/// `MediaRouter` reads the A2DP state from `IAudioService` when the app creates it,
/// also in a session without `media.playback`.
#[test]
fn the_core_audio_service_reports_no_a2dp_output() {
    let mut session = session(Profile::Off);
    let host = session.host_mut();
    let interface = "android.media.IAudioService";
    let binder = host.check_service("audio").expect("lookup").expect("audio");
    let method = host.method(interface, "isBluetoothA2dpOn").expect("method").clone();
    let mut data = codec::build_request(interface, &method, &[]).expect("request");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0).expect("isBluetoothA2dpOn");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception word"), 0);
    assert!(!reply.read_bool().expect("bool"));
}


#[test]
fn system_routes_report_the_builtin_speaker_route() {
    use acos_services::value::Parcelable;

    for uid in [UID, 1000] {
        let mut session = session(Profile::Off);
        let host = session.host_mut();
        let binder = host.check_service("media_router").expect("lookup").expect("media_router");
        let method = host.method(ROUTER, "getSystemRoutes").expect("method").clone();
        let mut data = codec::build_request(ROUTER, &method, &[]).expect("request");
        data.set_data_position(0);
        let mut reply = Parcel::new();
        push_calling_identity(uid, 100);
        let result = host.transact(binder, method.code, &mut data, &mut reply, 0);
        pop_calling_identity();
        result.expect("getSystemRoutes");
        reply.set_data_position(0);
        assert_eq!(reply.read_int32().expect("exception word"), 0);
        assert_eq!(reply.read_int32().expect("count"), 1);
        assert_eq!(reply.read_int32().expect("present"), 1);
        let route = acos_services::parcelable::read_payload("android.media.MediaRoute2Info", &mut reply)
            .expect("route payload");
        assert_eq!(reply.data_position(), reply.data_size(), "no trailing bytes");
        let Parcelable::Ordered { values, .. } = route else {
            panic!("expected ordered route");
        };
        assert_eq!(values[0], string("DEFAULT_ROUTE"));
        assert_eq!(values[1], string("Phone"));
        assert_eq!(
            values[2],
            Value::StringList(Some(vec![
                Some("android.media.route.feature.LIVE_AUDIO".into()),
                Some("android.media.route.feature.LIVE_VIDEO".into()),
                Some("android.media.route.feature.LOCAL_PLAYBACK".into()),
            ]))
        );
        assert_eq!(values[3], Value::Int(2));
        assert_eq!(values[4], Value::Bool(true));
        assert_eq!(values[5], Value::NamedParcelable(Parcelable::Null));
        assert_eq!(values[6], Value::Str(None));
        assert_eq!(values[7], Value::Int(2));
        assert_eq!(values[8], Value::Str(None));
        assert_eq!(values[9], Value::Str(None));
        assert_eq!(values[10], Value::Int(1));
        assert_eq!(values[11], Value::Int(15));
        assert_eq!(values[12], Value::Int(10));
        assert_eq!(values[13], Value::Str(None));
        assert_eq!(values[14], Value::StringArray(Some(Vec::new())));
        assert_eq!(values[15], Value::Bundle(None));
        assert_eq!(
            values[16],
            string("com.android.server.media/.SystemMediaRoute2Provider")
        );
        assert_eq!(values[17], Value::Bool(false));
        assert_eq!(values[18], Value::StringArray(Some(Vec::new())));
    }
}

#[test]
fn the_system_routing_session_selects_the_builtin_speaker() {
    use acos_services::value::Parcelable;

    for (method, args) in [
        ("getSystemSessionInfo", Vec::new()),
        ("getSystemSessionInfoForPackage", vec![CLIENT, string(PACKAGE)]),
    ] {
        let mut session = session(Profile::Off);
        let host = session.host_mut();
        let mut reply = call(host, method, &args).unwrap_or_else(|e| panic!("{method}: {e}"));
        assert_eq!(reply.read_int32().expect("present"), 1, "{method}");
        let payload = acos_services::parcelable::read_payload(
            "android.media.RoutingSessionInfo",
            &mut reply,
        )
        .unwrap_or_else(|e| panic!("{method}: {e}"));
        assert_eq!(reply.data_position(), reply.data_size(), "{method}: no trailing bytes");
        let Parcelable::Ordered { class, values } = payload else {
            panic!("{method}: expected ordered session");
        };
        assert_eq!(class, "android.media.RoutingSessionInfo");
        assert_eq!(values[0], string("SYSTEM_SESSION"));
        assert_eq!(values[1], string("Phone"));
        assert_eq!(values[2], Value::Str(None));
        assert_eq!(
            values[3],
            string(if method == "getSystemSessionInfo" { "" } else { PACKAGE })
        );
        assert_eq!(values[4], Value::Str(None));
        assert_eq!(values[5], Value::StringList(Some(vec![Some("DEFAULT_ROUTE".into())])));
        assert_eq!(values[6], Value::StringList(Some(vec![Some("DEFAULT_ROUTE".into())])));
        assert_eq!(values[7], Value::StringList(Some(Vec::new())));
        assert_eq!(values[8], Value::StringList(Some(Vec::new())));
        assert_eq!(values[9], Value::Int(1));
        assert_eq!(values[10], Value::Int(15));
        assert_eq!(values[11], Value::Int(10));
        assert_eq!(values[12], Value::Bundle(None));
        assert_eq!(values[13], Value::Bool(true));
        assert_eq!(values[14], Value::Int(0));
        assert_eq!(values[15], Value::Int(-1));
        assert_eq!(values[16], Value::Str(None));
    }
}

#[test]
fn a_router_registers_and_reads_no_remote_sessions() {
    use acos_services::value::Parcelable;

    let mut session = session(Profile::Off);
    let host = session.host_mut();
    let preference = Value::TypedObject(Parcelable::ordered(
        "android.media.RouteDiscoveryPreference",
        vec![
            Value::StringList(Some(vec![Some("android.media.route.feature.LIVE_AUDIO".into())])),
            Value::StringList(Some(Vec::new())),
            Value::StringList(Some(Vec::new())),
            Value::Bool(false),
            Value::Bundle(None),
        ],
    ));
    for (name, args) in [
        ("verifyPackageExists", vec![string(PACKAGE)]),
        ("registerRouter2", vec![CLIENT, string(PACKAGE)]),
        ("setDiscoveryRequestWithRouter2", vec![CLIENT, preference]),
        ("unregisterRouter2", vec![CLIENT]),
    ] {
        let reply = call(host, name, &args).unwrap_or_else(|e| panic!("{name}: {e}"));
        if name == "verifyPackageExists" {
            let mut reply = reply;
            assert!(reply.read_bool().expect("exists"), "{name}");
            assert_eq!(reply.data_position(), reply.data_size(), "{name}");
        } else {
            assert_eq!(reply.data_position(), reply.data_size(), "{name} answers void");
        }
    }
    let mut reply = call(host, "getRemoteSessions", &[CLIENT]).expect("getRemoteSessions");
    assert_eq!(reply.read_int32().expect("count"), 0, "no remote provider exists");
    assert_eq!(reply.data_position(), reply.data_size());

    let error = call(host, "registerRouter2", &[CLIENT, string("dev.acos.fixtures.other")])
        .expect_err("another package");
    assert!(matches!(error, ServiceError::Android { code: -1, .. }), "{error:?}");
}
