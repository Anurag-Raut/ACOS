//! First-use attach of `media.playback` and the one owner of volume, mode and
//! focus across that attach.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use raydo_parcel::{BinderId, Parcel};
use raydo_services::error::ServiceError;
use raydo_services::module::{ModuleConfig, ModuleSpec, Profile, SessionModules};
use raydo_services::modules::auto_attach::PLAYBACK_FIRST_USE_AUTO;
use raydo_services::modules::media_playback::{
    AUDIO_FLINGER_DESCRIPTOR, AUDIO_FLINGER_NAME, AUDIO_POLICY_DESCRIPTOR, AUDIO_POLICY_NAME,
    AUDIO_SERVICE_DESCRIPTOR, AUDIO_SERVICE_NAME, MEDIA_PLAYER_DESCRIPTOR, MEDIA_PLAYER_NAME,
    MODULE_ID, SERVICES,
};
use serde_json::json;

const STREAM_MUSIC: i32 = 3;
const TX_AF_REGISTER_CLIENT: u32 = 23;
const TX_AF_NEW_AUDIO_UNIQUE_ID: u32 = 35;

fn session(specs: &[ModuleSpec], bridge: Result<(), String>) -> (SessionModules, Arc<AtomicUsize>) {
    let mut session = SessionModules::new();
    let staged = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&staged);
    session.set_media_bridge(Box::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        bridge.clone()
    }));
    session.attach(specs).expect("attach");
    (session, staged)
}

fn call(
    session: &mut SessionModules,
    binder: BinderId,
    descriptor: &str,
    code: u32,
    args: impl FnOnce(&mut Parcel),
) -> Result<Parcel, ServiceError> {
    let mut data = Parcel::new();
    data.write_interface_token(descriptor).expect("token");
    args(&mut data);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    session.host_mut().transact(binder, code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("status"), 0);
    Ok(reply)
}

fn binder(session: &mut SessionModules, name: &str) -> BinderId {
    session.host_mut().check_service(name).expect("lookup").expect(name)
}

fn audio_code(method: &str) -> u32 {
    (1..400)
        .find(|code| {
            raydo_aidl::lookup(AUDIO_SERVICE_DESCRIPTOR, *code)
                .is_some_and(|info| info.name == method)
        })
        .expect(method)
}

fn music_volume(session: &mut SessionModules, audio: BinderId) -> i32 {
    call(session, audio, AUDIO_SERVICE_DESCRIPTOR, audio_code("getStreamVolume"), |p| {
        p.write_int32(STREAM_MUSIC)
    })
    .expect("getStreamVolume")
    .read_int32()
    .expect("volume")
}

fn lower_music(session: &mut SessionModules, audio: BinderId) {
    call(session, audio, AUDIO_SERVICE_DESCRIPTOR, audio_code("adjustStreamVolume"), |p| {
        p.write_int32(STREAM_MUSIC);
        p.write_int32(-1);
        p.write_int32(0);
        p.write_string16("dev.raydo.test").expect("package");
    })
    .expect("adjustStreamVolume");
}

fn row(session: &SessionModules) -> serde_json::Value {
    session.registry().status_json()["modules"]
        .as_array()
        .expect("modules")
        .iter()
        .find(|row| row["id"] == MODULE_ID)
        .expect("media.playback row")
        .clone()
}

#[test]
fn first_audio_flinger_call_attaches_real_and_keeps_every_cached_binder() {
    let (mut session, staged) = session(&[], Ok(()));
    let cached: Vec<BinderId> = SERVICES
        .iter()
        .map(|service| binder(&mut session, service.name))
        .collect();
    assert_eq!(row(&session)["profile"], "off");
    assert_eq!(staged.load(Ordering::SeqCst), 0, "nothing is staged before use");

    let flinger = binder(&mut session, AUDIO_FLINGER_NAME);
    call(&mut session, flinger, AUDIO_FLINGER_DESCRIPTOR, TX_AF_REGISTER_CLIENT, |p| {
        p.write_strong_binder_opt(None)
    })
    .expect("registerClient attaches");
    let row = row(&session);
    assert_eq!(row["profile"], "real");
    assert_eq!(row["auto"], PLAYBACK_FIRST_USE_AUTO);
    assert_eq!(staged.load(Ordering::SeqCst), 1);

    for (service, old) in SERVICES.iter().zip(&cached) {
        if service.name != AUDIO_SERVICE_NAME {
            assert_eq!(binder(&mut session, service.name), *old, "{}", service.name);
        }
        assert!(!session.host().has_first_use_hook(*old), "{}", service.name);
    }
    let id = call(&mut session, flinger, AUDIO_FLINGER_DESCRIPTOR, TX_AF_NEW_AUDIO_UNIQUE_ID, |p| {
        p.write_int32(1)
    })
    .expect("the cached binder reaches the module")
    .read_int32()
    .expect("id");
    assert!(id > 0);
    let policy = binder(&mut session, AUDIO_POLICY_NAME);
    call(&mut session, policy, AUDIO_POLICY_DESCRIPTOR, 50, |p| {
        p.write_strong_binder_opt(None)
    })
    .expect("policy registerClient");
}

#[test]
fn a_session_has_two_control_only_effects_and_rejects_bad_record_requests() {
    let (mut session, _) = session(&[], Ok(()));
    let flinger = binder(&mut session, AUDIO_FLINGER_NAME);
    let effects = call(&mut session, flinger, AUDIO_FLINGER_DESCRIPTOR, 38, |_| {})
        .expect("queryNumberEffects")
        .read_int32()
        .expect("count");
    assert_eq!(effects, 2);
    let bytes = call(&mut session, flinger, AUDIO_FLINGER_DESCRIPTOR, 24, |_| {})
        .expect("getInputBufferSize")
        .read_int64()
        .expect("bytes");
    assert_eq!(bytes, 0);
    let error = call(&mut session, flinger, AUDIO_FLINGER_DESCRIPTOR, 41, |p| {
        p.write_parcelable_marker(false);
    })
    .expect_err("createEffect");
    assert!(
        matches!(&error, ServiceError::UnsupportedAndroidApi { method, .. } if method.starts_with("createEffect")),
        "{error:?}"
    );
    let mut data = Parcel::new();
    data.write_interface_token(AUDIO_FLINGER_DESCRIPTOR).expect("token");
    data.write_parcelable_marker(false);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    session
        .host_mut()
        .transact(flinger, 2, &mut data, &mut reply, 0)
        .expect("createRecord answers with a status");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("status"), -8);
    let message = reply.read_string16().expect("message").unwrap_or_default();
    assert!(message.contains("createRecord"), "{message}");
    assert_eq!(reply.read_int32().expect("empty"), 0);
    assert_eq!(reply.read_int32().expect("error"), -22);
    let policy = binder(&mut session, AUDIO_POLICY_NAME);
    let mut patches = call(&mut session, policy, AUDIO_POLICY_DESCRIPTOR, 48, |p| {
        p.write_int32(0);
    })
    .expect("listAudioPatches");
    patches.read_int32().expect("generation");
    assert!(patches.read_parcelable_marker().expect("count marker"));
    assert_eq!(patches.read_int32().expect("size"), 8);
    assert_eq!(patches.read_int32().expect("count"), 0);
    assert_eq!(patches.read_int32().expect("patches"), 0);
}

#[test]
fn volume_and_mode_have_one_owner_before_and_after_the_attach() {
    let (mut session, _) = session(&[], Ok(()));
    let cached_audio = binder(&mut session, AUDIO_SERVICE_NAME);
    lower_music(&mut session, cached_audio);
    assert_eq!(row(&session)["profile"], "off", "volume never attaches the module");

    let focus = call(
        &mut session,
        cached_audio,
        AUDIO_SERVICE_DESCRIPTOR,
        audio_code("requestAudioFocus"),
        |p| {
            p.write_parcelable_marker(false);
            p.write_int32(1);
            p.write_strong_binder_opt(None);
            p.write_strong_binder_opt(None);
            p.write_string16("client").expect("client");
            p.write_string16("dev.raydo.test").expect("package");
            p.write_string16("").expect("attribution");
            p.write_int32(0);
            p.write_strong_binder_opt(None);
            p.write_int32(34);
        },
    )
    .expect("requestAudioFocus")
    .read_int32()
    .expect("result");
    assert_eq!(focus, 1);
    assert_eq!(row(&session)["profile"], "real");

    let new_audio = binder(&mut session, AUDIO_SERVICE_NAME);
    assert_eq!(music_volume(&mut session, cached_audio), 9);
    assert_eq!(music_volume(&mut session, new_audio), 9);
    lower_music(&mut session, cached_audio);
    assert_eq!(music_volume(&mut session, new_audio), 8);

    let shared = session.host().audio_state().expect("shared audio state");
    shared.lock().expect("lock").dispatch_volume_key(24, 0, 0, STREAM_MUSIC, false);
    shared.lock().expect("lock").set_mode_value(3);
    let status = session.control(MODULE_ID, "status", &json!({})).expect("status");
    assert_eq!(status["stream_volumes"][3], 9);
    assert_eq!(status["mode"], 3);
    assert_eq!(status["focus_stack_len"], 1);
    session.control(MODULE_ID, "set_volume", &json!({"stream": 3, "index": 4})).expect("set");
    assert_eq!(shared.lock().expect("lock").stream_volume(3).expect("volume"), 4);
}

#[test]
fn explicit_off_keeps_the_named_refusal_and_stages_nothing() {
    let (mut session, staged) = session(&[ModuleSpec::new(MODULE_ID, Profile::Off)], Ok(()));
    let flinger = binder(&mut session, AUDIO_FLINGER_NAME);
    let error = call(&mut session, flinger, AUDIO_FLINGER_DESCRIPTOR, TX_AF_REGISTER_CLIENT, |p| {
        p.write_strong_binder_opt(None)
    })
    .expect_err("off refuses");
    assert!(
        matches!(&error, ServiceError::ModuleUnavailable { module, .. } if *module == MODULE_ID),
        "{error:?}"
    );
    let row = row(&session);
    assert_eq!(row["profile"], "off");
    assert!(row.get("auto").is_none());
    assert_eq!(staged.load(Ordering::SeqCst), 0);
}

#[test]
fn a_launch_path_without_a_bridge_never_attaches_on_first_use() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach");
    let player = binder(&mut session, MEDIA_PLAYER_NAME);
    call(&mut session, player, MEDIA_PLAYER_DESCRIPTOR, 1, |_| {}).expect_err("refused");
    assert_eq!(row(&session)["profile"], "off");
}

#[test]
fn a_failed_bridge_is_a_named_refusal_and_is_tried_once() {
    let (mut session, staged) = session(&[], Err("no NDK".into()));
    let flinger = binder(&mut session, AUDIO_FLINGER_NAME);
    for expected in ["no NDK", MODULE_ID] {
        let error =
            call(&mut session, flinger, AUDIO_FLINGER_DESCRIPTOR, TX_AF_REGISTER_CLIENT, |p| {
                p.write_strong_binder_opt(None)
            })
            .expect_err("refused");
        assert!(error.to_string().contains(expected), "{error}");
    }
    assert_eq!(staged.load(Ordering::SeqCst), 1);
    let row = row(&session);
    assert_eq!(row["profile"], "off");
    assert_eq!(row["auto"], PLAYBACK_FIRST_USE_AUTO);
}

#[test]
fn every_first_use_audio_method_is_answered_by_the_attached_module() {
    let (mut session, _) = session(
        &[{
            let mut spec = ModuleSpec::new(MODULE_ID, Profile::Real);
            spec.config = ModuleConfig::default();
            spec
        }],
        Ok(()),
    );
    let audio = binder(&mut session, AUDIO_SERVICE_NAME);
    let codes: Vec<u32> = (1..400)
        .filter(|code| {
            raydo_services::modules::media_playback::is_first_use_op(AUDIO_SERVICE_DESCRIPTOR, *code)
        })
        .collect();
    assert!(codes.len() > 30, "{codes:?}");
    for code in codes {
        let result = call(&mut session, audio, AUDIO_SERVICE_DESCRIPTOR, code, |_| {});
        assert!(
            !matches!(result, Err(ServiceError::UnsupportedAndroidApi { .. })),
            "code {code}: {result:?}"
        );
    }
}

#[test]
fn the_audio_route_is_the_built_in_speaker_and_attaches_nothing() {
    let (mut session, _) = session(&[], Ok(()));
    let audio = binder(&mut session, AUDIO_SERVICE_NAME);
    let mut reply = call(
        &mut session,
        audio,
        AUDIO_SERVICE_DESCRIPTOR,
        audio_code("startWatchingRoutes"),
        |p| p.write_strong_binder_opt(None),
    )
    .expect("startWatchingRoutes");
    assert!(reply.read_parcelable_marker().expect("AudioRoutesInfo marker"));
    assert_eq!(reply.read_int32().expect("CharSequence kind"), 1);
    assert_eq!(reply.read_string8().expect("bluetoothName"), None);
    assert_eq!(reply.read_int32().expect("mainType"), 0);
    assert_eq!(reply.data_position(), reply.data_size());
    assert_eq!(row(&session)["profile"], "off");
}
