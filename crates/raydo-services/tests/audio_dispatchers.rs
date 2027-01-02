//! Wire tests for the `IAudioService` dispatcher registrations: what the host
//! holds and releases on the guest's callback binders.

use raydo_parcel::{BinderId, Parcel};
use raydo_services::error::ServiceError;
use raydo_services::host::ServiceHost;
use raydo_services::value::Value;

const AUDIO_DESC: &str = "android.media.IAudioService";
/// `raydo-binder-peer` tags every guest-owned binder with this bit.
const GUEST: u64 = 1 << 32;

/// `(suffix, register code, unregister code, null binder is ignored)`.
const FAMILIES: [(&str, u32, u32, bool); 5] = [
    ("RecordingCallback", 113, 114, true),
    ("PlaybackCallback", 116, 117, true),
    ("AudioServerStateDispatcher", 124, 125, false),
    ("CommunicationDeviceDispatcher", 166, 167, true),
    ("ModeDispatcher", 178, 179, false),
];

fn guest(wire: u64) -> BinderId {
    BinderId(GUEST | wire)
}

fn transact(
    host: &mut ServiceHost,
    pid: i32,
    code: u32,
    data: &mut Parcel,
) -> Result<Parcel, ServiceError> {
    let audio = host.check_service("audio").unwrap().expect("audio service");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    raydo_parcel::push_calling_identity(10_100, pid);
    let result = host.transact(audio, code, data, &mut reply, 0);
    raydo_parcel::registry::pop_calling_identity();
    reply.set_data_position(0);
    result.map(|_| reply)
}

fn dispatcher(
    host: &mut ServiceHost,
    pid: i32,
    code: u32,
    binder: Option<BinderId>,
) -> Result<Parcel, ServiceError> {
    let method = raydo_aidl::lookup(AUDIO_DESC, code).expect("table row");
    let mut data =
        raydo_services::codec::build_request(AUDIO_DESC, method, &[Value::Binder(binder)]).unwrap();
    transact(host, pid, code, &mut data)
}

/// Register `binder` as an `IPlayer` and return its player id.
fn track_player(host: &mut ServiceHost, pid: i32, binder: BinderId) -> i32 {
    let mut data = Parcel::new();
    data.write_interface_token(AUDIO_DESC).unwrap();
    data.write_int32(1); // PlayerIdCard present
    data.write_int32(2); // playerType
    for value in [1, 2, -1, 0, 0] {
        data.write_int32(value); // usage, contentType, source, flags, tag form
    }
    data.write_string16_array(Some(&[])).unwrap();
    data.write_int32(-1977); // null Bundle
    data.write_strong_binder_opt(Some(binder));
    data.write_int32(0); // sessionId
    let mut reply = transact(host, pid, 1, &mut data).expect("trackPlayer");
    assert_eq!(reply.read_int32().unwrap(), 0);
    reply.read_int32().unwrap()
}

#[test]
fn every_family_registers_and_unregisters_on_the_wire() {
    let mut host = ServiceHost::standard();
    for (index, (suffix, register, unregister, _)) in FAMILIES.into_iter().enumerate() {
        for (code, prefix, oneway) in [(register, "register", false), (unregister, "unregister", true)] {
            let method = raydo_aidl::lookup(AUDIO_DESC, code).expect("table row");
            assert_eq!(method.name, format!("{prefix}{suffix}"));
            assert_eq!(method.oneway, oneway, "{}", method.name);
        }
        let binder = guest(0x100 + index as u64);

        let mut reply = dispatcher(&mut host, 100, register, Some(binder)).unwrap();
        assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
        assert_eq!(reply.data_position(), reply.data_size(), "void reply");
        assert_eq!(host.held_refs(binder), 1, "{suffix}");
        assert!(host.take_released_binders().is_empty(), "{suffix}");

        dispatcher(&mut host, 100, unregister, Some(binder)).unwrap();
        assert_eq!(host.held_refs(binder), 0, "{suffix}");
        assert_eq!(host.take_released_binders(), vec![binder], "{suffix}");

        // An unknown binder is ignored, as `RemoteCallbackList.unregister` does.
        dispatcher(&mut host, 100, unregister, Some(binder)).unwrap();
        assert!(host.take_released_binders().is_empty(), "{suffix}");
    }
}

#[test]
fn duplicate_registration_is_one_registration() {
    let mut host = ServiceHost::standard();
    let binder = guest(0x200);
    for (suffix, register, unregister, _) in FAMILIES {
        dispatcher(&mut host, 100, register, Some(binder)).unwrap();
        dispatcher(&mut host, 100, register, Some(binder)).unwrap();
        assert_eq!(host.held_refs(binder), 1, "{suffix}");
        dispatcher(&mut host, 100, unregister, Some(binder)).unwrap();
        assert_eq!(host.held_refs(binder), 0, "{suffix}");
    }
}

#[test]
fn shared_binder_is_held_until_the_last_family_unregisters() {
    let mut host = ServiceHost::standard();
    let binder = guest(0x300);
    for (_, register, _, _) in FAMILIES {
        dispatcher(&mut host, 100, register, Some(binder)).unwrap();
    }
    for (index, (suffix, _, unregister, _)) in FAMILIES.into_iter().enumerate() {
        assert_eq!(host.held_refs(binder), 1, "before {suffix}");
        assert!(host.take_released_binders().is_empty(), "before {suffix}");
        dispatcher(&mut host, 100, unregister, Some(binder)).unwrap();
        assert_eq!(host.held_refs(binder), u32::from(index + 1 < FAMILIES.len()));
    }
    assert_eq!(host.take_released_binders(), vec![binder]);
}

#[test]
fn binder_shared_with_a_player_is_held_until_both_are_gone() {
    let mut host = ServiceHost::standard();
    let binder = guest(0x400);
    let release_player = |host: &mut ServiceHost, piid: i32| {
        let mut data = Parcel::new();
        data.write_interface_token(AUDIO_DESC).unwrap();
        data.write_int32(piid);
        transact(host, 100, 4, &mut data).expect("releasePlayer");
    };

    // Player first, then dispatcher.
    let piid = track_player(&mut host, 100, binder);
    dispatcher(&mut host, 100, 178, Some(binder)).unwrap();
    release_player(&mut host, piid);
    assert_eq!(host.held_refs(binder), 1);
    assert!(host.take_released_binders().is_empty());
    dispatcher(&mut host, 100, 179, Some(binder)).unwrap();
    assert_eq!(host.take_released_binders(), vec![binder]);

    // Dispatcher first, then player.
    let piid = track_player(&mut host, 100, binder);
    dispatcher(&mut host, 100, 178, Some(binder)).unwrap();
    dispatcher(&mut host, 100, 179, Some(binder)).unwrap();
    assert_eq!(host.held_refs(binder), 1);
    release_player(&mut host, piid);
    assert_eq!(host.take_released_binders(), vec![binder]);

    // The player's process dies, the dispatcher belongs to a live one.
    track_player(&mut host, 200, binder);
    dispatcher(&mut host, 100, 178, Some(binder)).unwrap();
    host.objects_process_died(200);
    assert_eq!(host.held_refs(binder), 1);
    assert!(host.take_released_binders().is_empty());
    host.objects_process_died(100);
    assert_eq!(host.take_released_binders(), vec![binder]);
}

#[test]
fn process_death_releases_only_the_dead_process_dispatchers() {
    let mut host = ServiceHost::standard();
    let (dead, live, shared) = (guest(0x500), guest(0x501), guest(0x502));
    for (_, register, _, _) in FAMILIES {
        dispatcher(&mut host, 100, register, Some(dead)).unwrap();
        dispatcher(&mut host, 200, register, Some(live)).unwrap();
    }
    dispatcher(&mut host, 100, 178, Some(shared)).unwrap();
    dispatcher(&mut host, 200, 166, Some(shared)).unwrap();

    host.objects_process_died(100);
    assert_eq!(host.held_refs(dead), 0);
    assert_eq!(host.held_refs(live), 1);
    assert_eq!(host.held_refs(shared), 1);
    assert_eq!(host.take_released_binders(), vec![dead]);

    // The dead entries are gone: a second death releases nothing.
    host.objects_process_died(100);
    assert!(host.take_released_binders().is_empty());

    host.objects_process_died(200);
    assert_eq!(host.held_refs(live), 0);
    assert_eq!(host.held_refs(shared), 0);
}

#[test]
fn teardown_releases_every_dispatcher_once() {
    let mut host = ServiceHost::standard();
    let binder = guest(0x600);
    dispatcher(&mut host, 100, 178, Some(binder)).unwrap();
    dispatcher(&mut host, 100, 113, Some(binder)).unwrap();
    host.release_all_refs();
    assert_eq!(host.held_refs(binder), 0);
    assert_eq!(host.take_released_binders(), vec![binder]);

    // A registration after the teardown takes a fresh reference.
    dispatcher(&mut host, 100, 178, Some(binder)).unwrap();
    assert_eq!(host.held_refs(binder), 1);
}

#[test]
fn null_dispatcher_follows_aosp() {
    let mut host = ServiceHost::standard();
    for (suffix, register, unregister, ignored) in FAMILIES {
        for code in [register, unregister] {
            match dispatcher(&mut host, 100, code, None) {
                Ok(_) => assert!(ignored, "{suffix} code {code} must reject null"),
                Err(error) => {
                    assert!(!ignored, "{suffix} code {code}: {error}");
                    assert!(matches!(error, ServiceError::BadRequest { .. }), "{error}");
                }
            }
        }
    }
    assert!(host.take_released_binders().is_empty());
}

/// Negative twin: the dispatcher arms must not swallow other methods.
#[test]
fn unimplemented_audio_methods_stay_unsupported() {
    let mut host = ServiceHost::standard();
    for name in [
        "setSpeakerphoneOn",
        "setMicrophoneMute",
        "registerStreamAliasingDispatcher",
        "registerSpatializerCallback",
        "unregisterSpatializerCallback",
        "registerMuteAwaitConnectionDispatcher",
        "registerStrategyPreferredDevicesDispatcher",
        "registerPreferredMixerAttributesDispatcher",
    ] {
        let method = host
            .method(AUDIO_DESC, name)
            .unwrap_or_else(|| panic!("no table row for {name}"))
            .clone();
        let error = raydo_services::host::ServiceObject::call(
            &mut raydo_services::misc::AudioService::new(Default::default()),
            AUDIO_DESC,
            &method,
            &[],
        )
        .expect_err(name);
        assert_eq!(error.code(), "UNSUPPORTED_ANDROID_API", "{name}");
    }

    // The same answer through the wire path for a method the core still lacks.
    let method = raydo_aidl::lookup(AUDIO_DESC, 62).expect("setSpeakerphoneOn");
    assert_eq!(method.name, "setSpeakerphoneOn");
    let mut data = raydo_services::codec::build_request(
        AUDIO_DESC,
        method,
        &[
            Value::Binder(Some(guest(0x700))),
            Value::Bool(false),
        ],
    )
    .unwrap();
    let error = transact(&mut host, 100, 62, &mut data).expect_err("setSpeakerphoneOn");
    assert_eq!(error.code(), "UNSUPPORTED_ANDROID_API");
}

#[test]
fn playback_callbacks_hear_about_started_players_only() {
    let mut host = ServiceHost::standard();
    let callback = guest(0x500);
    dispatcher(&mut host, 100, 116, Some(callback)).unwrap();
    let piid = track_player(&mut host, 200, guest(0x501));
    host.take_deliveries();

    let mut player_call = |code: u32, args: &[i32]| -> Vec<(i32, Option<i32>, i32)> {
        let mut data = Parcel::new();
        data.write_interface_token(AUDIO_DESC).unwrap();
        for arg in args {
            data.write_int32(*arg);
        }
        transact(&mut host, 200, code, &mut data).unwrap();
        host.take_deliveries()
            .into_iter()
            .map(|mut sent| {
                assert_eq!(sent.target, callback);
                assert_eq!(sent.interface, "android.media.IPlaybackConfigDispatcher");
                assert_eq!(sent.code, 1);
                sent.data.set_data_position(0);
                sent.data
                    .enforce_interface("android.media.IPlaybackConfigDispatcher")
                    .unwrap();
                let count = sent.data.read_int32().unwrap();
                let first = (count > 0).then(|| {
                    assert_eq!(sent.data.read_int32().unwrap(), 1);
                    sent.data.read_int32().unwrap()
                });
                sent.data.set_data_position(sent.data.data_size() - 4);
                (count, first, sent.data.read_int32().unwrap())
            })
            .collect()
    };

    let started = 2;
    let paused = 3;
    assert_eq!(player_call(3, &[piid, started, 1]), [(1, Some(piid), 0)]);
    assert_eq!(player_call(3, &[piid, started, 1]), [], "nothing changed");
    assert_eq!(player_call(3, &[piid, paused, 0]), [(0, None, 0)]);
    assert_eq!(player_call(4, &[piid]), [(0, None, 0)], "a public callback never flushes");
}
