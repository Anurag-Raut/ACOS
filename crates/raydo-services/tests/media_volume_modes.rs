use raydo_parcel::Parcel;
use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_services::ams::{Extra, IntentFacts};
use raydo_services::error::ServiceError;
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, NO_EXCEPTION};
use raydo_services::misc::{
    ALLOW_CAPTURE_BY_ALL, ALLOW_CAPTURE_BY_NONE, ALLOW_CAPTURE_BY_SYSTEM, MODE_CALL_SCREENING,
    MODE_CURRENT, MODE_IN_CALL, MODE_NORMAL, STREAM_MUSIC, USE_DEFAULT_STREAM_TYPE,
};
use raydo_services::module::{ModuleSpec, Profile, SessionModules};
use raydo_services::modules::media_session::MANAGER_DESCRIPTOR;
use raydo_services::parcelable;
use raydo_services::{ServiceHost, Value};

const AUDIO_DESC: &str = "android.media.IAudioService";
const ACTIVITY_DESC: &str = "android.app.IActivityManager";
const RECEIVER: u64 = 0x7301;
const CALLER: u64 = 0x7302;
const VOLUME_CHANGED: &str = "android.media.VOLUME_CHANGED_ACTION";

fn with_uid<T>(uid: u32, f: impl FnOnce() -> T) -> T {
    push_calling_identity(uid, 100);
    let out = f();
    pop_calling_identity();
    out
}

fn audio_call(
    host: &mut ServiceHost,
    name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = host.check_service("audio").expect("lookup").expect("audio");
    let method = host.method(AUDIO_DESC, name).unwrap_or_else(|| panic!("method {name}")).clone();
    let mut data = raydo_services::codec::build_request(AUDIO_DESC, &method, args)?;
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    raydo_services::codec::parse_reply(AUDIO_DESC, &method, &mut reply)
}

fn audio_int(host: &mut ServiceHost, name: &str, args: &[Value]) -> i32 {
    let values = audio_call(host, name, args).unwrap_or_else(|e| panic!("{name}: {e}"));
    match values.as_slice() {
        [Value::Int(value)] => *value,
        other => panic!("{name}: expected one int, got {other:?}"),
    }
}

fn stream_volume(host: &mut ServiceHost, stream: i32) -> i32 {
    audio_int(host, "getStreamVolume", &[Value::Int(stream)])
}

fn stream_muted(host: &mut ServiceHost, stream: i32) -> bool {
    match audio_call(host, "isStreamMute", &[Value::Int(stream)]).expect("isStreamMute").as_slice() {
        [Value::Bool(muted)] => *muted,
        other => panic!("isStreamMute: expected bool, got {other:?}"),
    }
}

fn adjust_stream(host: &mut ServiceHost, stream: i32, direction: i32) {
    audio_call(
        host,
        "adjustStreamVolume",
        &[
            Value::Int(stream),
            Value::Int(direction),
            Value::Int(0),
            Value::Str(Some("dev.raydo.test".into())),
        ],
    )
    .expect("adjustStreamVolume");
}

fn set_stream(host: &mut ServiceHost, stream: i32, index: i32) {
    audio_call(
        host,
        "setStreamVolume",
        &[
            Value::Int(stream),
            Value::Int(index),
            Value::Int(0),
            Value::Str(Some("dev.raydo.test".into())),
        ],
    )
    .expect("setStreamVolume");
}

fn token(descriptor: &str) -> Parcel {
    let mut parcel = Parcel::new();
    parcel.write_interface_token(descriptor).expect("token");
    parcel
}

fn write_key_event(data: &mut Parcel, action: i32, key_code: i32, repeat_count: i32) {
    data.write_int32(1);
    data.write_int32(2);
    for _ in 0..4 {
        data.write_int32(0);
    }
    data.write_byte_array(None).expect("hmac");
    data.write_int32(action);
    data.write_int32(key_code);
    data.write_int32(repeat_count);
    for _ in 0..3 {
        data.write_int32(0);
    }
    data.write_int64(0);
    data.write_int64(0);
    data.write_string16_opt(None).expect("characters");
}

fn volume_key_request(
    action: i32,
    key_code: i32,
    repeat_count: i32,
    stream: i32,
    music_only: bool,
) -> Parcel {
    let mut data = token(MANAGER_DESCRIPTOR);
    data.write_string16("dev.raydo.test").expect("package");
    data.write_string16("dev.raydo.test").expect("op package");
    data.write_bool(true);
    write_key_event(&mut data, action, key_code, repeat_count);
    data.write_int32(stream);
    data.write_bool(music_only);
    data.set_data_position(0);
    data
}

fn volume_key_to_session_request(
    action: i32,
    key_code: i32,
    token_present: bool,
) -> Parcel {
    let mut data = token(MANAGER_DESCRIPTOR);
    data.write_string16("dev.raydo.test").expect("package");
    data.write_string16("dev.raydo.test").expect("op package");
    write_key_event(&mut data, action, key_code, 0);
    if token_present {
        data.write_int32(1);
        data.write_int32(10_555);
        data.write_strong_binder_opt(Some(raydo_parcel::BinderId(0x9999)));
    } else {
        data.write_int32(0);
    }
    data.set_data_position(0);
    data
}

fn adjust_volume_request(suggested_stream: i32, delta: i32) -> Parcel {
    let mut data = token(MANAGER_DESCRIPTOR);
    data.write_string16("dev.raydo.test").expect("package");
    data.write_string16("dev.raydo.test").expect("op package");
    data.write_int32(suggested_stream);
    data.write_int32(delta);
    data.write_int32(0);
    data.set_data_position(0);
    data
}

fn transact_ok(host: &mut ServiceHost, binder: raydo_parcel::BinderId, code: u32, data: &mut Parcel) {
    let mut reply = Parcel::new();
    host.transact(binder, code, data, &mut reply, 0)
        .unwrap_or_else(|error| panic!("code {code}: {error}"));
    reply.set_data_position(0);
    assert_eq!(
        reply.read_int32().expect("exception header"),
        NO_EXCEPTION,
        "code {code} has no exception"
    );
}

fn manager_of(session: &mut SessionModules) -> raydo_parcel::BinderId {
    session
        .host_mut()
        .check_service("media_session")
        .expect("lookup")
        .expect("media_session binder")
}

fn write_action_filter(p: &mut Parcel) {
    p.write_int32(1);
    p.write_string16(VOLUME_CHANGED).expect("action");
    for _ in 0..5 {
        p.write_int32(0);
    }
    for _ in 0..3 {
        p.write_int32(0);
    }
    for _ in 0..6 {
        p.write_int32(0);
    }
    p.write_int32(0);
}

fn register_volume_receiver(host: &mut ServiceHost) {
    let am = host
        .check_service("activity")
        .expect("lookup")
        .expect("activity manager");
    let mut data = token(ACTIVITY_DESC);
    data.write_strong_binder_opt(Some(raydo_parcel::BinderId(CALLER)));
    data.write_string16("com.refapp").expect("package");
    data.write_strong_binder_opt(Some(raydo_parcel::BinderId(RECEIVER)));
    data.write_int32(1);
    write_action_filter(&mut data);
    data.write_string16("").expect("permission");
    data.write_int32(0);
    data.write_int32(4);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(am, 18, &mut data, &mut reply, 0)
        .expect("registerReceiver");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), NO_EXCEPTION);
    assert_eq!(reply.read_int32().expect("null intent"), 0);
}

fn received_intent(delivery: &raydo_services::PendingDelivery) -> IntentFacts {
    assert_eq!(delivery.interface, "android.content.IIntentReceiver");
    assert_eq!(delivery.code, 1);
    let mut p = delivery.data.clone();
    p.set_data_position(0);
    p.enforce_interface("android.content.IIntentReceiver")
        .expect("receiver token");
    assert_eq!(p.read_int32().expect("intent marker"), 1);
    let parcel = parcelable::read_payload("android.content.Intent", &mut p).expect("intent");
    IntentFacts::from_parcelable(&parcel)
}

fn take_volume_broadcasts(host: &mut ServiceHost) -> Vec<IntentFacts> {
    host.take_deliveries()
        .iter()
        .filter(|delivery| delivery.target.0 == RECEIVER)
        .map(received_intent)
        .collect()
}

#[test]
fn core_stream_volume_mutations_clamp_and_keep_a_single_state() {
    let mut host = ServiceHost::standard();
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 10);
    assert_eq!(audio_int(&mut host, "getStreamMinVolume", &[Value::Int(STREAM_MUSIC)]), 0);
    assert_eq!(audio_int(&mut host, "getStreamMaxVolume", &[Value::Int(STREAM_MUSIC)]), 15);

    adjust_stream(&mut host, STREAM_MUSIC, 1);
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 11);
    adjust_stream(&mut host, STREAM_MUSIC, -1);
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 10);
    adjust_stream(&mut host, STREAM_MUSIC, 0);
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 10);

    set_stream(&mut host, STREAM_MUSIC, 99);
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 15);
    adjust_stream(&mut host, STREAM_MUSIC, 1);
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 15);
    set_stream(&mut host, STREAM_MUSIC, -4);
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 0);
    adjust_stream(&mut host, STREAM_MUSIC, -1);
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 0);

    assert!(!stream_muted(&mut host, STREAM_MUSIC));
    adjust_stream(&mut host, STREAM_MUSIC, 101);
    assert!(stream_muted(&mut host, STREAM_MUSIC));
    adjust_stream(&mut host, STREAM_MUSIC, 101);
    assert!(!stream_muted(&mut host, STREAM_MUSIC));
    adjust_stream(&mut host, STREAM_MUSIC, -100);
    assert!(stream_muted(&mut host, STREAM_MUSIC));
    adjust_stream(&mut host, STREAM_MUSIC, 1);
    assert!(!stream_muted(&mut host, STREAM_MUSIC));
    assert_eq!(stream_volume(&mut host, STREAM_MUSIC), 1);

    let invalid_stream = audio_call(&mut host, "getStreamVolume", &[Value::Int(99)])
        .expect_err("unknown stream must refuse");
    assert!(matches!(invalid_stream, ServiceError::Android { code, .. } if code == EX_ILLEGAL_ARGUMENT));
    let invalid_direction = audio_call(
        &mut host,
        "adjustStreamVolume",
        &[
            Value::Int(STREAM_MUSIC),
            Value::Int(77),
            Value::Int(0),
            Value::Str(Some("dev.raydo.test".into())),
        ],
    )
    .expect_err("invalid direction must refuse");
    assert!(matches!(invalid_direction, ServiceError::Android { code, .. } if code == EX_ILLEGAL_ARGUMENT));
}

#[test]
fn audio_mode_requires_permissions_and_valid_modes() {
    let mut host = ServiceHost::standard();
    let callback = Value::Binder(Some(raydo_parcel::BinderId(0x7401)));

    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_NORMAL);
    with_uid(0, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_NORMAL + 1), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("root setMode");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_NORMAL + 1);

    with_uid(0, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_CURRENT), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("mode current");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_NORMAL + 1);

    with_uid(0, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_CALL_SCREENING), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("call screening no-op");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_NORMAL + 1);

    with_uid(0, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(7), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("invalid mode no-op");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_NORMAL + 1);

    with_uid(0, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_IN_CALL), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("root in-call mode");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_IN_CALL);

    with_uid(10_101, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_NORMAL), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("unprivileged no-op");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_IN_CALL);

    with_uid(0, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_NORMAL), Value::Binder(None), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("null callback no-op");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_IN_CALL);

    let store = host.permission_store().expect("permission store");
    store.lock().expect("lock").set_uid_grants(vec![(
        10_101,
        "dev.raydo.test".to_string(),
        vec!["android.permission.MODIFY_AUDIO_SETTINGS".to_string()],
    )]);
    with_uid(10_101, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_NORMAL), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("audio settings permission");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_NORMAL);

    with_uid(10_101, || {
        audio_call(
            &mut host,
            "setMode",
            &[Value::Int(MODE_IN_CALL), callback.clone(), Value::Str(Some("dev.raydo.test".into()))],
        )
        .expect("in-call needs phone state no-op");
    });
    assert_eq!(audio_int(&mut host, "getMode", &[]), MODE_NORMAL);
}

#[test]
fn capture_policy_is_per_uid_validated_and_defaults_by_all() {
    let mut host = ServiceHost::standard();
    let get_policy = |host: &mut ServiceHost| audio_int(host, "getAllowedCapturePolicy", &[]);
    let set_policy = |host: &mut ServiceHost, policy: i32| audio_call(
        host,
        "setAllowedCapturePolicy",
        &[Value::Int(policy)],
    );

    with_uid(10_201, || {
        assert_eq!(get_policy(&mut host), ALLOW_CAPTURE_BY_ALL);
        assert_eq!(set_policy(&mut host, ALLOW_CAPTURE_BY_SYSTEM).expect("set system"), vec![Value::Int(0)]);
        assert_eq!(get_policy(&mut host), ALLOW_CAPTURE_BY_SYSTEM);
    });
    with_uid(10_202, || {
        assert_eq!(get_policy(&mut host), ALLOW_CAPTURE_BY_ALL);
        assert_eq!(set_policy(&mut host, ALLOW_CAPTURE_BY_NONE).expect("set none"), vec![Value::Int(0)]);
        assert_eq!(get_policy(&mut host), ALLOW_CAPTURE_BY_NONE);
    });
    with_uid(10_201, || {
        assert_eq!(get_policy(&mut host), ALLOW_CAPTURE_BY_SYSTEM);
        let invalid = set_policy(&mut host, 4).expect_err("invalid policy");
        assert!(matches!(invalid, ServiceError::Android { code, .. } if code == EX_ILLEGAL_ARGUMENT));
        assert_eq!(get_policy(&mut host), ALLOW_CAPTURE_BY_SYSTEM);
        assert_eq!(set_policy(&mut host, ALLOW_CAPTURE_BY_ALL).expect("reset"), vec![Value::Int(0)]);
        assert_eq!(get_policy(&mut host), ALLOW_CAPTURE_BY_ALL);
    });
}

#[test]
fn media_session_off_tombstone_handles_volume_without_attaching() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("default session");
    let manager = manager_of(&mut session);
    assert!(session.host().has_first_use_hook(manager));
    assert_eq!(session.registry().profile("media.session"), Some(Profile::Off));

    register_volume_receiver(session.host_mut());
    let _ = session.host_mut().take_deliveries();
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 10);

    let mut down = volume_key_request(0, 25, 0, USE_DEFAULT_STREAM_TYPE, false);
    transact_ok(session.host_mut(), manager, 7, &mut down);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);
    let broadcasts = take_volume_broadcasts(session.host_mut());
    assert_eq!(broadcasts.len(), 1);
    let intent = &broadcasts[0];
    assert_eq!(intent.action.as_deref(), Some(VOLUME_CHANGED));
    assert_eq!(
        intent.flags & 0x0400_0000,
        0x0400_0000,
        "VOLUME_CHANGED_ACTION carries the stock flags"
    );
    assert_eq!(
        intent.extras.get("android.media.EXTRA_VOLUME_STREAM_TYPE"),
        Some(&Extra::Int(STREAM_MUSIC))
    );
    assert_eq!(
        intent.extras.get("android.media.EXTRA_VOLUME_STREAM_VALUE"),
        Some(&Extra::Int(9))
    );
    assert_eq!(
        intent.extras.get("android.media.EXTRA_PREV_VOLUME_STREAM_VALUE"),
        Some(&Extra::Int(10))
    );
    assert_eq!(
        intent.extras.get("android.media.EXTRA_VOLUME_STREAM_TYPE_ALIAS"),
        Some(&Extra::Int(STREAM_MUSIC))
    );

    let mut up = volume_key_request(1, 25, 0, USE_DEFAULT_STREAM_TYPE, false);
    transact_ok(session.host_mut(), manager, 7, &mut up);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);
    assert!(take_volume_broadcasts(session.host_mut()).is_empty());

    let mut raise = volume_key_to_session_request(0, 24, false);
    transact_ok(session.host_mut(), manager, 8, &mut raise);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 10);

    let mut adjust = adjust_volume_request(STREAM_MUSIC, -1);
    transact_ok(session.host_mut(), manager, 9, &mut adjust);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);

    let mut mute = volume_key_request(0, 164, 0, STREAM_MUSIC, false);
    transact_ok(session.host_mut(), manager, 7, &mut mute);
    assert!(stream_muted(session.host_mut(), STREAM_MUSIC));
    let mut repeat = volume_key_request(0, 164, 1, STREAM_MUSIC, false);
    transact_ok(session.host_mut(), manager, 7, &mut repeat);
    assert!(stream_muted(session.host_mut(), STREAM_MUSIC));
    let mut mute_up = volume_key_request(1, 164, 0, STREAM_MUSIC, false);
    transact_ok(session.host_mut(), manager, 7, &mut mute_up);
    assert!(stream_muted(session.host_mut(), STREAM_MUSIC));
    mute.set_data_position(0);
    transact_ok(session.host_mut(), manager, 7, &mut mute);
    assert!(!stream_muted(session.host_mut(), STREAM_MUSIC));

    assert_eq!(session.registry().profile("media.session"), Some(Profile::Off));
    assert!(session.host().has_first_use_hook(manager), "volume keys do not consume first-use");

    let mut unrelated = token(MANAGER_DESCRIPTOR);
    unrelated.set_data_position(0);
    let mut reply = Parcel::new();
    let error = session
        .host_mut()
        .transact(manager, 16, &mut unrelated, &mut reply, 0)
        .expect_err("unrelated code stays refused");
    assert!(matches!(error, ServiceError::ModuleUnavailable { .. }));
    assert_eq!(session.registry().profile("media.session"), Some(Profile::Off));
    assert!(session.host().has_first_use_hook(manager));
}

#[test]
fn explicit_off_still_refuses_create_session_but_volume_keys_work() {
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec::new("media.session", Profile::Off)])
        .expect("explicit off attaches");
    let manager = manager_of(&mut session);
    assert!(!session.host().has_first_use_hook(manager));
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 10);

    let mut down = volume_key_request(0, 25, 0, STREAM_MUSIC, false);
    transact_ok(session.host_mut(), manager, 7, &mut down);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);

    let mut create = token(MANAGER_DESCRIPTOR);
    create.write_string16("dev.raydo.test").expect("package");
    create.write_strong_binder_opt(Some(raydo_parcel::BinderId(0x7501)));
    create.write_string16("off").expect("tag");
    create.write_int32(0);
    create.write_int32(0);
    create.set_data_position(0);
    let mut reply = Parcel::new();
    let error = session
        .host_mut()
        .transact(manager, 1, &mut create, &mut reply, 0)
        .expect_err("explicit off createSession stays refused");
    assert!(matches!(error, ServiceError::ModuleUnavailable { .. }));
}

#[test]
fn attached_media_session_dispatches_volume_streams_and_music_only() {
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec::new("media.session", Profile::Scripted)])
        .expect("scripted media_session attaches");
    let manager = manager_of(&mut session);
    assert_eq!(session.registry().profile("media.session"), Some(Profile::Scripted));
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 10);

    let mut down = volume_key_to_session_request(0, 25, true);
    transact_ok(session.host_mut(), manager, 8, &mut down);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);

    let mut skipped = volume_key_request(0, 24, 0, STREAM_MUSIC, true);
    transact_ok(session.host_mut(), manager, 7, &mut skipped);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);

    let mut non_volume = volume_key_request(0, 4, 0, STREAM_MUSIC, false);
    transact_ok(session.host_mut(), manager, 7, &mut non_volume);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);

    set_stream(session.host_mut(), 0, 3);
    let mut voice = adjust_volume_request(0, 1);
    transact_ok(session.host_mut(), manager, 9, &mut voice);
    assert_eq!(stream_volume(session.host_mut(), 0), 4);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 9);

    let mut unknown_stream = adjust_volume_request(999, -1);
    transact_ok(session.host_mut(), manager, 9, &mut unknown_stream);
    assert_eq!(stream_volume(session.host_mut(), STREAM_MUSIC), 8);

    let mut invalid_delta = adjust_volume_request(STREAM_MUSIC, 77);
    let mut reply = Parcel::new();
    let error = session
        .host_mut()
        .transact(manager, 9, &mut invalid_delta, &mut reply, 0)
        .expect_err("invalid direction");
    assert!(matches!(error, ServiceError::Android { code, .. } if code == EX_ILLEGAL_ARGUMENT));
}
