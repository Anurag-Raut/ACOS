//! Direct wire tests for `IAudioService` player tracking (`trackPlayer`,
//! `playerAttributes`, `playerEvent`, `releasePlayer`, `playerSessionId`) on
//! both core `AudioService` and the attached `media.playback` module.

use raydo_parcel::{BinderId, Parcel};
use raydo_services::error::ServiceError;
use raydo_services::host::ServiceHost;
use raydo_services::module::{ModuleConfig, ModuleRegistry, Profile};
use serde_json::json;

const AUDIO_DESC: &str = "android.media.IAudioService";
const TX_TRACK_PLAYER: u32 = 1;
const TX_PLAYER_ATTRIBUTES: u32 = 2;
const TX_PLAYER_EVENT: u32 = 3;
const TX_RELEASE_PLAYER: u32 = 4;
const TX_PLAYER_SESSION_ID: u32 = 8;
const TX_PORT_EVENT: u32 = 9;

const PLAYER_TYPE_JAM_MEDIAPLAYER: i32 = 2;
const PLAYER_TYPE_JAM_SOUNDPOOL: i32 = 3;

const PLAYER_STATE_STARTED: i32 = 2;
const PLAYER_STATE_PAUSED: i32 = 3;
const PLAYER_UPDATE_DEVICE_ID: i32 = 5;
const PLAYER_UPDATE_PORT_ID: i32 = 6;

const AUDIO_ATTR_FLATTEN_TAGS: i32 = 0x1;
const AUDIO_ATTR_NULL_BUNDLE: i32 = -1977;

struct IdentityGuard;

impl IdentityGuard {
    fn push(uid: u32, pid: i32) -> Self {
        raydo_parcel::push_calling_identity(uid, pid);
        Self
    }
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        raydo_parcel::registry::pop_calling_identity();
    }
}

fn audio_service_binder(host: &mut ServiceHost) -> BinderId {
    host.check_service("audio")
        .expect("lookup succeeds")
        .expect("audio service is registered")
}

fn attached_host(profile: Profile) -> (ModuleRegistry, ServiceHost) {
    let mut host = ServiceHost::standard();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "media.playback", profile, &ModuleConfig::default())
        .expect("attach media.playback");
    (registry, host)
}

fn write_audio_attributes(p: &mut Parcel, usage: i32, content_type: i32, flattened: bool) {
    p.write_int32(usage);
    p.write_int32(content_type);
    p.write_int32(-1); // source = AUDIO_SOURCE_INVALID
    p.write_int32(0); // flags
    if flattened {
        p.write_int32(AUDIO_ATTR_FLATTEN_TAGS);
        p.write_string16("tag=test").unwrap();
    } else {
        p.write_int32(0);
        p.write_string16_array(Some(&[])).unwrap();
    }
    p.write_int32(AUDIO_ATTR_NULL_BUNDLE);
}

fn request_with_interface(descriptor: &str) -> Parcel {
    let mut p = Parcel::new();
    p.write_interface_token(descriptor).unwrap();
    p
}

fn build_track_player(
    player_type: i32,
    usage: i32,
    content_type: i32,
    flattened: bool,
    binder: Option<BinderId>,
    session_id: i32,
) -> Parcel {
    let mut p = request_with_interface(AUDIO_DESC);
    p.write_int32(1); // TypedObject non-null marker
    p.write_int32(player_type);
    write_audio_attributes(&mut p, usage, content_type, flattened);
    p.write_strong_binder_opt(binder);
    p.write_int32(session_id);
    p.set_data_position(0);
    p
}

fn build_player_attributes(piid: i32, present: Option<(i32, i32, bool)>) -> Parcel {
    let mut p = request_with_interface(AUDIO_DESC);
    p.write_int32(piid);
    match present {
        Some((usage, content_type, flattened)) => {
            p.write_int32(1);
            write_audio_attributes(&mut p, usage, content_type, flattened);
        }
        None => p.write_int32(0),
    }
    p.set_data_position(0);
    p
}

fn build_player_event(piid: i32, event: i32, event_id: i32) -> Parcel {
    let mut p = request_with_interface(AUDIO_DESC);
    p.write_int32(piid);
    p.write_int32(event);
    p.write_int32(event_id);
    p.set_data_position(0);
    p
}

fn build_release_player(piid: i32) -> Parcel {
    let mut p = request_with_interface(AUDIO_DESC);
    p.write_int32(piid);
    p.set_data_position(0);
    p
}

fn build_player_session_id(piid: i32, session_id: i32) -> Parcel {
    let mut p = request_with_interface(AUDIO_DESC);
    p.write_int32(piid);
    p.write_int32(session_id);
    p.set_data_position(0);
    p
}

fn transact_track_player(host: &mut ServiceHost, binder: BinderId, data: &mut Parcel) -> i32 {
    let mut reply = Parcel::new();
    host.transact(binder, TX_TRACK_PLAYER, data, &mut reply, 0)
        .expect("trackPlayer succeeds");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "NO_EXCEPTION");
    reply.read_int32().unwrap()
}

fn transact_oneway(
    host: &mut ServiceHost,
    binder: BinderId,
    code: u32,
    data: &mut Parcel,
) -> raydo_services::error::Result<()> {
    let mut reply = Parcel::new();
    host.transact(binder, code, data, &mut reply, 1)
}

fn is_music_active(host: &mut ServiceHost, binder: BinderId) -> bool {
    let method = host
        .method(AUDIO_DESC, "isMusicActive")
        .expect("isMusicActive method")
        .clone();
    let mut data = raydo_services::codec::build_request(
        AUDIO_DESC,
        &method,
        &[raydo_services::value::Value::Bool(false)],
    )
    .expect("build isMusicActive");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0)
        .expect("isMusicActive succeeds");
    reply.set_data_position(0);
    let decoded = raydo_services::codec::parse_reply(AUDIO_DESC, &method, &mut reply)
        .expect("parse isMusicActive reply");
    matches!(decoded.as_slice(), [raydo_services::value::Value::Bool(true)])
}

#[test]
fn core_tracks_two_players_updates_and_releases() {
    let mut host = ServiceHost::standard();
    let binder = audio_service_binder(&mut host);
    let _owner = IdentityGuard::push(10_192, 2001);

    let mut req1 = build_track_player(
        PLAYER_TYPE_JAM_MEDIAPLAYER,
        1,
        2,
        false,
        Some(BinderId(0x101)),
        10,
    );
    let piid1 = transact_track_player(&mut host, binder, &mut req1);

    let mut req2 = build_track_player(
        PLAYER_TYPE_JAM_SOUNDPOOL,
        13,
        4,
        true,
        Some(BinderId(0x102)),
        0,
    );
    let piid2 = transact_track_player(&mut host, binder, &mut req2);

    assert!(piid1 > 0);
    assert!(piid2 > 0);
    assert_ne!(piid1, piid2);

    // Owner updates attributes, session ID, state, and device ID.
    let mut attr_upd = build_player_attributes(piid1, Some((1, 1, true)));
    transact_oneway(&mut host, binder, TX_PLAYER_ATTRIBUTES, &mut attr_upd).unwrap();

    let mut sess_upd = build_player_session_id(piid1, 42);
    transact_oneway(&mut host, binder, TX_PLAYER_SESSION_ID, &mut sess_upd).unwrap();

    let mut started = build_player_event(piid1, PLAYER_STATE_STARTED, 7);
    transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut started).unwrap();

    let mut device = build_player_event(piid1, PLAYER_UPDATE_DEVICE_ID, 9);
    transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut device).unwrap();

    let mut port_upd = build_player_event(piid2, PLAYER_UPDATE_PORT_ID, 12);
    transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut port_upd).unwrap();
    let mut muted_upd = build_player_event(piid2, 7, 16);
    transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut muted_upd).unwrap();
    let mut format_upd = build_player_event(piid2, 8, 0);
    transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut format_upd).unwrap();

    // Core silent service must not fake active playback after PLAYER_STATE_STARTED.
    assert!(!is_music_active(&mut host, binder));

    // Releasing player 1 rejects further updates on player 1 while keeping player 2 alive.
    let mut rel1 = build_release_player(piid1);
    transact_oneway(&mut host, binder, TX_RELEASE_PLAYER, &mut rel1).unwrap();

    let mut after_release = build_player_event(piid1, PLAYER_STATE_PAUSED, 0);
    let err = transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut after_release)
        .expect_err("released player cannot be updated");
    assert!(matches!(err, ServiceError::BadRequest { .. }));

    let mut rel2 = build_release_player(piid2);
    transact_oneway(&mut host, binder, TX_RELEASE_PLAYER, &mut rel2).unwrap();
}

#[test]
fn core_rejects_invalid_and_truncated_player_id_cards() {
    let mut host = ServiceHost::standard();
    let binder = audio_service_binder(&mut host);
    let _owner = IdentityGuard::push(10_192, 2002);

    // Null card (marker 0).
    let mut null_card = request_with_interface(AUDIO_DESC);
    null_card.write_int32(0);
    null_card.set_data_position(0);

    // Invalid marker (marker 2).
    let mut bad_marker = request_with_interface(AUDIO_DESC);
    bad_marker.write_int32(2);
    bad_marker.set_data_position(0);

    // Invalid player type (0).
    let mut bad_type = build_track_player(0, 1, 2, false, Some(BinderId(0x201)), 1);

    // Truncated right after player type.
    let mut trunc_attrs = request_with_interface(AUDIO_DESC);
    trunc_attrs.write_int32(1);
    trunc_attrs.write_int32(PLAYER_TYPE_JAM_MEDIAPLAYER);
    trunc_attrs.write_int32(1);
    trunc_attrs.set_data_position(0);

    // Invalid bundle sentinel inside inline AudioAttributes.
    let mut bad_bundle = request_with_interface(AUDIO_DESC);
    bad_bundle.write_int32(1);
    bad_bundle.write_int32(PLAYER_TYPE_JAM_MEDIAPLAYER);
    bad_bundle.write_int32(1);
    bad_bundle.write_int32(2);
    bad_bundle.write_int32(-1);
    bad_bundle.write_int32(0);
    bad_bundle.write_int32(0);
    bad_bundle.write_string16_array(Some(&[])).unwrap();
    bad_bundle.write_int32(1234); // invalid bundle marker
    bad_bundle.write_strong_binder(BinderId(0x202));
    bad_bundle.write_int32(1);
    bad_bundle.set_data_position(0);

    // Null IPlayer binder.
    let mut null_binder = build_track_player(PLAYER_TYPE_JAM_MEDIAPLAYER, 1, 2, false, None, 1);

    // Truncated before session ID.
    let mut trunc_session = request_with_interface(AUDIO_DESC);
    trunc_session.write_int32(1);
    trunc_session.write_int32(PLAYER_TYPE_JAM_MEDIAPLAYER);
    write_audio_attributes(&mut trunc_session, 1, 2, false);
    trunc_session.write_strong_binder(BinderId(0x203));
    trunc_session.set_data_position(0);

    // Negative session ID.
    let mut neg_session =
        build_track_player(PLAYER_TYPE_JAM_MEDIAPLAYER, 1, 2, false, Some(BinderId(0x204)), -5);

    // Trailing unexpected bytes.
    let mut trailing =
        build_track_player(PLAYER_TYPE_JAM_MEDIAPLAYER, 1, 2, false, Some(BinderId(0x205)), 3);
    trailing.set_data_position(trailing.data_size());
    trailing.write_int32(0xDEAD);
    trailing.set_data_position(0);

    let cases: [(&str, &mut Parcel); 9] = [
        ("null_card", &mut null_card),
        ("bad_marker", &mut bad_marker),
        ("bad_type", &mut bad_type),
        ("trunc_attrs", &mut trunc_attrs),
        ("bad_bundle", &mut bad_bundle),
        ("null_binder", &mut null_binder),
        ("trunc_session", &mut trunc_session),
        ("neg_session", &mut neg_session),
        ("trailing", &mut trailing),
    ];
    for (name, parcel) in cases {
        let mut reply = Parcel::new();
        let err = host
            .transact(binder, TX_TRACK_PLAYER, parcel, &mut reply, 0)
            .expect_err(&format!("{name} must be rejected"));
        assert!(
            matches!(err, ServiceError::BadRequest { .. }),
            "{name}: expected BadRequest, got {err:?}"
        );
    }
}

#[test]
fn core_rejects_foreign_owner_updates_and_release() {
    let mut host = ServiceHost::standard();
    let binder = audio_service_binder(&mut host);

    let piid = {
        let _owner = IdentityGuard::push(10_100, 3001);
        let mut req = build_track_player(
            PLAYER_TYPE_JAM_MEDIAPLAYER,
            1,
            2,
            false,
            Some(BinderId(0x301)),
            5,
        );
        transact_track_player(&mut host, binder, &mut req)
    };

    // Foreign UID and PID.
    {
        let _foreign = IdentityGuard::push(10_101, 3002);
        let mut attr = build_player_attributes(piid, Some((1, 1, false)));
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_PLAYER_ATTRIBUTES, &mut attr),
            Err(ServiceError::BadRequest { .. })
        ));
        let mut evt = build_player_event(piid, PLAYER_STATE_STARTED, 0);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut evt),
            Err(ServiceError::BadRequest { .. })
        ));
        let mut sess = build_player_session_id(piid, 77);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_PLAYER_SESSION_ID, &mut sess),
            Err(ServiceError::BadRequest { .. })
        ));
        let mut rel = build_release_player(piid);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_RELEASE_PLAYER, &mut rel),
            Err(ServiceError::BadRequest { .. })
        ));
    }

    // Same UID, different PID.
    {
        let _same_uid_diff_pid = IdentityGuard::push(10_100, 3003);
        let mut rel = build_release_player(piid);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_RELEASE_PLAYER, &mut rel),
            Err(ServiceError::BadRequest { .. })
        ));
    }

    // Unknown ID.
    {
        let _owner = IdentityGuard::push(10_100, 3001);
        let mut rel = build_release_player(9999);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_RELEASE_PLAYER, &mut rel),
            Err(ServiceError::BadRequest { .. })
        ));
    }

    // Process death removes the owner's tracked player.
    host.objects_process_died(3001);
    {
        let _owner = IdentityGuard::push(10_100, 3001);
        let mut evt = build_player_event(piid, PLAYER_STATE_PAUSED, 0);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut evt),
            Err(ServiceError::BadRequest { .. })
        ));
    }
}

#[test]
fn attached_media_playback_uses_shared_player_decoder_and_tracks_by_owner() {
    let (mut registry, mut host) = attached_host(Profile::Stub);
    let binder = audio_service_binder(&mut host);

    // Truncated PlayerIdCard must fail even with media.playback attached.
    {
        let _owner = IdentityGuard::push(10_200, 4001);
        let mut trunc = request_with_interface(AUDIO_DESC);
        trunc.write_int32(1);
        trunc.write_int32(PLAYER_TYPE_JAM_MEDIAPLAYER);
        trunc.set_data_position(0);
        let mut reply = Parcel::new();
        let err = host
            .transact(binder, TX_TRACK_PLAYER, &mut trunc, &mut reply, 0)
            .expect_err("attached audio service must validate PlayerIdCard");
        assert!(matches!(err, ServiceError::BadRequest { .. }));
    }

    let (piid1, piid2) = {
        let _owner = IdentityGuard::push(10_200, 4001);
        let mut r1 = build_track_player(
            PLAYER_TYPE_JAM_MEDIAPLAYER,
            1,
            2,
            false,
            Some(BinderId(0x401)),
            1,
        );
        let mut r2 = build_track_player(
            PLAYER_TYPE_JAM_SOUNDPOOL,
            13,
            4,
            true,
            Some(BinderId(0x402)),
            0,
        );
        (
            transact_track_player(&mut host, binder, &mut r1),
            transact_track_player(&mut host, binder, &mut r2),
        )
    };
    assert!(piid1 > 0 && piid2 > 0 && piid1 != piid2);

    // Foreign process cannot touch piid1.
    {
        let _foreign = IdentityGuard::push(10_201, 4002);
        let mut rel = build_release_player(piid1);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_RELEASE_PLAYER, &mut rel),
            Err(ServiceError::BadRequest { .. })
        ));
    }

    // Owner updates piid1, hits unsupported port update, and confirms no fake playback.
    {
        let _owner = IdentityGuard::push(10_200, 4001);
        let mut started = build_player_event(piid1, PLAYER_STATE_STARTED, 3);
        transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut started).unwrap();
        let mut sess = build_player_session_id(piid1, 15);
        transact_oneway(&mut host, binder, TX_PLAYER_SESSION_ID, &mut sess).unwrap();
        let mut attr = build_player_attributes(piid1, Some((1, 2, false)));
        transact_oneway(&mut host, binder, TX_PLAYER_ATTRIBUTES, &mut attr).unwrap();
        let mut null_attr = build_player_attributes(piid1, None);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_PLAYER_ATTRIBUTES, &mut null_attr),
            Err(ServiceError::BadRequest { .. })
        ));
        let mut port_upd = build_player_event(piid1, PLAYER_UPDATE_PORT_ID, 2);
        transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut port_upd).unwrap();
    }

    // Attached playback must not report music active solely from playerEvent.
    assert!(!is_music_active(&mut host, binder));

    // Existing portEvent raw path remains intact.
    {
        let mut port_evt = request_with_interface(AUDIO_DESC);
        port_evt.write_int32(1);
        port_evt.write_int32(1);
        port_evt.write_int32(0); // null PersistableBundle
        port_evt.set_data_position(0);
        transact_oneway(&mut host, binder, TX_PORT_EVENT, &mut port_evt).unwrap();
    }

    // Process death reclaims both remaining players.
    host.objects_process_died(4001);
    {
        let _owner = IdentityGuard::push(10_200, 4001);
        let mut evt = build_player_event(piid2, PLAYER_STATE_PAUSED, 0);
        assert!(matches!(
            transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut evt),
            Err(ServiceError::BadRequest { .. })
        ));
    }

    let status = registry
        .control(&mut host, "media.playback", "status", &json!({}))
        .unwrap();
    assert_eq!(status["fidelity"], "stub");
}


fn transact_call(
    host: &mut ServiceHost,
    binder: BinderId,
    name: &str,
    args: &[raydo_services::value::Value],
) -> Result<Vec<raydo_services::value::Value>, ServiceError> {
    let method = host.method(AUDIO_DESC, name).expect("method").clone();
    let mut data =
        raydo_services::codec::build_request(AUDIO_DESC, &method, args).expect("build request");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    raydo_services::codec::parse_reply(AUDIO_DESC, &method, &mut reply)
}

fn attributes_value(usage: i32, content_type: i32, flags: i32) -> raydo_services::value::Value {
    use raydo_services::value::{Parcelable, Value};
    Value::TypedObject(Parcelable::ordered(
        "android.media.AudioAttributes",
        vec![
            Value::Int(usage),
            Value::Int(content_type),
            Value::Int(-1),
            Value::Int(flags),
            Value::Int(0),
            Value::StringArray(Some(Vec::new())),
            Value::Cond {
                present: false,
                values: Vec::new(),
            },
        ],
    ))
}

#[test]
fn core_reports_tracked_playback_configurations_by_privilege() {
    use raydo_services::value::{Parcelable, Value};

    let mut host = ServiceHost::standard();
    let binder = audio_service_binder(&mut host);
    let (piid1, piid2) = {
        let _owner = IdentityGuard::push(10_192, 2001);
        let mut req1 = build_track_player(
            PLAYER_TYPE_JAM_MEDIAPLAYER,
            1,
            2,
            false,
            Some(BinderId(0x511)),
            42,
        );
        let piid1 = transact_track_player(&mut host, binder, &mut req1);
        let mut req2 = build_track_player(
            PLAYER_TYPE_JAM_SOUNDPOOL,
            13,
            4,
            true,
            Some(BinderId(0x512)),
            0,
        );
        let piid2 = transact_track_player(&mut host, binder, &mut req2);
        let mut started = build_player_event(piid1, PLAYER_STATE_STARTED, 7);
        transact_oneway(&mut host, binder, TX_PLAYER_EVENT, &mut started).unwrap();
        (piid1, piid2)
    };

    let unprivileged = {
        let _caller = IdentityGuard::push(10_500, 5001);
        transact_call(&mut host, binder, "getActivePlaybackConfigurations", &[]).unwrap()
    };
    let Value::List(Some(items)) = &unprivileged[0] else {
        panic!("expected typed list, got {:?}", unprivileged);
    };
    assert_eq!(items.len(), 1, "only the started player is public");
    let Value::Parcelable(Parcelable::Ordered { values, .. }) = &items[0] else {
        panic!("expected AudioPlaybackConfiguration payload");
    };
    assert_eq!(values[0], Value::Int(piid1));
    assert_eq!(values[1], Value::Int(0));
    assert_eq!(values[2], Value::Int(0));
    assert_eq!(values[3], Value::Int(-1));
    assert_eq!(values[4], Value::Int(-1));
    assert_eq!(values[5], Value::Int(-1));
    assert_eq!(values[6], Value::Int(PLAYER_STATE_STARTED));
    let Value::Parcelable(Parcelable::Ordered { values: attrs, .. }) = &values[7] else {
        panic!("expected AudioAttributes");
    };
    assert_eq!(attrs[0], Value::Int(1));
    assert_eq!(attrs[1], Value::Int(2));
    assert_eq!(attrs[2], Value::Int(-1));
    assert_eq!(attrs[3], Value::Int(0x800));
    assert_eq!(attrs[4], Value::Int(0));
    assert_eq!(attrs[5], Value::StringArray(Some(Vec::new())));
    assert!(matches!(attrs[6], Value::Cond { present: false, .. }));
    assert_eq!(values[8], Value::Binder(None));
    assert_eq!(values[9], Value::Int(0));
    assert_eq!(values[10], Value::Bool(false));
    assert_eq!(values[11], Value::Int(0));
    assert_eq!(values[12], Value::Int(0));

    let privileged = {
        let _caller = IdentityGuard::push(1000, 5002);
        transact_call(&mut host, binder, "getActivePlaybackConfigurations", &[]).unwrap()
    };
    let Value::List(Some(items)) = &privileged[0] else {
        panic!("expected typed list, got {:?}", privileged);
    };
    assert_eq!(items.len(), 2, "privileged callers see every player");
    let Value::Parcelable(Parcelable::Ordered { values, .. }) = &items[0] else {
        panic!("expected AudioPlaybackConfiguration payload");
    };
    assert_eq!(values[0], Value::Int(piid1));
    assert_eq!(values[1], Value::Int(7));
    assert_eq!(values[2], Value::Int(0));
    assert_eq!(values[3], Value::Int(PLAYER_TYPE_JAM_MEDIAPLAYER));
    assert_eq!(values[4], Value::Int(10_192));
    assert_eq!(values[5], Value::Int(2001));
    assert_eq!(values[6], Value::Int(PLAYER_STATE_STARTED));
    assert_eq!(values[8], Value::Binder(Some(BinderId(0x511))));
    assert_eq!(values[9], Value::Int(42));
    let Value::Parcelable(Parcelable::Ordered { values, .. }) = &items[1] else {
        panic!("expected AudioPlaybackConfiguration payload");
    };
    assert_eq!(values[0], Value::Int(piid2));
    assert_eq!(values[6], Value::Int(1));
}

#[test]
fn core_audio_queries_return_typed_lists_and_enforce_permissions() {
    use raydo_services::value::Value;

    let mut host = ServiceHost::standard();
    let binder = audio_service_binder(&mut host);

    {
        let _caller = IdentityGuard::push(10_500, 5003);
        let reply = transact_call(&mut host, binder, "getActiveRecordingConfigurations", &[])
            .expect("recording configurations");
        assert_eq!(reply, vec![Value::List(Some(Vec::new()))]);
    }

    let attrs = attributes_value(1, 2, 0);
    {
        let _caller = IdentityGuard::push(10_500, 5004);
        let error = transact_call(&mut host, binder, "getDevicesForAttributes", &[attrs.clone()])
            .expect_err("missing audio routing permissions");
        assert!(
            matches!(error, ServiceError::Android { code: -1, ref message } if message == "Missing MODIFY_AUDIO_ROUTING or QUERY_AUDIO_STATE permissions"),
            "{error:?}"
        );
        let reply = transact_call(
            &mut host,
            binder,
            "getDevicesForAttributesUnprotected",
            &[attrs.clone()],
        )
        .expect("unprotected query");
        assert_eq!(reply, vec![Value::List(Some(Vec::new()))]);
        let error = transact_call(
            &mut host,
            binder,
            "getDevicesForAttributesUnprotected",
            &[Value::TypedObject(raydo_services::value::Parcelable::Null)],
        )
        .expect_err("null attributes");
        assert_eq!(
            error.exception_code(),
            raydo_services::exception::EX_NULL_POINTER
        );
    }
    {
        let _caller = IdentityGuard::push(1000, 5005);
        let reply = transact_call(&mut host, binder, "getDevicesForAttributes", &[attrs])
            .expect("privileged query");
        assert_eq!(reply, vec![Value::List(Some(Vec::new()))]);
        let error = transact_call(
            &mut host,
            binder,
            "getDevicesForAttributes",
            &[Value::TypedObject(raydo_services::value::Parcelable::Null)],
        )
        .expect_err("null attributes");
        assert_eq!(
            error.exception_code(),
            raydo_services::exception::EX_NULL_POINTER
        );
    }
}
