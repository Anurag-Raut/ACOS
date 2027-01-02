//! `media.session`: the wire formats against the image's own framework dex, and
//! the session lifecycle end to end at the service-host level.
//!
//! The app half (a real `MediaSession`, `MediaController` and
//! `MediaSession.Callback`) is proven on ART by `scenarios/modfill-media.yaml`.

use raydo_parcel::registry::set_process_identity;
use raydo_parcel::{BinderId, Parcel};
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, EX_SECURITY};
use raydo_services::module::{
    ModuleConfig, ModuleRegistry, ModuleSpec, Profile, SessionModules,
};
use raydo_services::parcelable::{self, Scanner};
use raydo_services::value::{Bundle, Parcelable, Value as PV};
use raydo_services::{ServiceError, ServiceHost};
use serde_json::json;

const MODULE: &str = "media.session";
const MANAGER: &str = "android.media.session.ISessionManager";
const SESSION: &str = "android.media.session.ISession";
const CONTROLLER: &str = "android.media.session.ISessionController";
const UID: u32 = 10_401;
const PID: i32 = 4_100;
const PACKAGE: &str = "dev.acos.fixtures.mediaprobe";

fn bind_packages(host: &mut ServiceHost, entries: &[(u32, &str)]) {
    let pms = host.pms_state().expect("pms state");
    let mut state = pms.lock().expect("lock pms");
    state.uid_packages = entries
        .iter()
        .map(|(uid, pkg)| (*uid as i32, (*pkg).to_string()))
        .collect();
}

fn bind_session_identity(session: &mut SessionModules) {
    set_process_identity(UID, PID);
    bind_packages(session.host_mut(), &[(UID, PACKAGE)]);
}

#[test]
fn the_media_parcelables_account_for_every_write_of_the_image_dex() {
    for class in [
        "android.media.MediaMetadata",
        "android.media.session.PlaybackState",
        "android.media.session.PlaybackState$CustomAction",
    ] {
        let spec = parcelable::spec_for(class).unwrap_or_else(|| panic!("no codec row for {class}"));
        let scanned = Scanner::write_to_parcel_boot(class)
            .unwrap_or_else(|error| panic!("{class} is not in the image's boot jars: {error}"));
        let verdict = parcelable::verify(spec, &scanned);
        assert!(
            verdict.is_full(),
            "{class}: the spec consumes {}/{} of the image's calls {:?}",
            verdict.matched_calls,
            verdict.real_calls,
            scanned.calls
        );
    }
}

fn playback_state(state: i32, position: i64, actions: i64) -> Parcelable {
    Parcelable::ordered(
        "android.media.session.PlaybackState",
        vec![
            PV::Int(state),
            PV::Long(position),
            PV::Float(1.0),
            PV::Long(1_000),
            PV::Long(0),
            PV::Long(actions),
            PV::List(Some(Vec::new())),
            PV::Long(-1),
            PV::Str(None),
            PV::Bundle(None),
        ],
    )
}

fn metadata(title: &str, artist: &str, duration: i64) -> Parcelable {
    let mut bundle = Bundle::new();
    bundle.put("android.media.metadata.TITLE", PV::Str(Some(title.to_string())));
    bundle.put(
        "android.media.metadata.ARTIST",
        PV::Str(Some(artist.to_string())),
    );
    bundle.put("android.media.metadata.DURATION", PV::Long(duration));
    Parcelable::ordered(
        "android.media.MediaMetadata",
        vec![PV::Bundle(Some(bundle)), PV::Int(1_048_576)],
    )
}

fn token(descriptor: &str) -> Parcel {
    let mut parcel = Parcel::new();
    parcel.write_interface_token(descriptor).expect("token");
    parcel
}

fn transact(host: &mut ServiceHost, binder: BinderId, code: u32, mut data: Parcel) -> Parcel {
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .unwrap_or_else(|error| panic!("code {code} failed: {error}"));
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), 0, "no exception");
    reply
}

fn transact_err(host: &mut ServiceHost, binder: BinderId, code: u32, mut data: Parcel) -> ServiceError {
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .expect_err("the call must fail")
}

fn start() -> (ServiceHost, ModuleRegistry) {
    set_process_identity(UID, PID);
    let mut host = ServiceHost::standard();
    bind_packages(&mut host, &[(UID, PACKAGE)]);
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, MODULE, Profile::Scripted, &ModuleConfig::default())
        .expect("media.session attaches");
    (host, registry)
}

/// The app's `ISessionCallback` binder (a guest node).
fn guest(wire: u64) -> BinderId {
    BinderId((1 << 32) | wire)
}

struct Created {
    session: BinderId,
}

fn create_session_request_package(
    package: Option<&str>,
    callback: BinderId,
    tag: &str,
    session_info: Option<&Bundle>,
) -> Parcel {
    let mut data = token(MANAGER);
    match package {
        Some(package) => data.write_string16(package).unwrap(),
        None => data.write_string16_opt(None).unwrap(),
    }
    data.write_strong_binder(callback);
    data.write_string16(tag).unwrap();
    match session_info {
        Some(info) => {
            data.write_int32(1);
            parcelable::write_bundle(&mut data, Some(info)).unwrap();
        }
        None => data.write_int32(0),
    }
    data.write_int32(0); // userId
    data
}

fn create_session_request(callback: BinderId, tag: &str, session_info: Option<&Bundle>) -> Parcel {
    create_session_request_package(Some(PACKAGE), callback, tag, session_info)
}

fn create_session_with_info(
    host: &mut ServiceHost,
    callback: BinderId,
    tag: &str,
    session_info: Option<&Bundle>,
) -> Created {
    let manager = host.check_service("media_session").unwrap().unwrap();
    let mut reply = transact(host, manager, 1, create_session_request(callback, tag, session_info));
    let session = reply.read_strong_binder().unwrap().expect("an ISession binder");
    Created { session }
}

fn create_session(host: &mut ServiceHost, callback: BinderId, tag: &str) -> Created {
    create_session_with_info(host, callback, tag, None)
}

fn controller_of(host: &mut ServiceHost, session: BinderId) -> BinderId {
    let mut reply = transact(host, session, 2, token(SESSION));
    reply.read_strong_binder().unwrap().expect("an ISessionController")
}

#[test]
fn a_session_publishes_state_and_a_controller_reads_the_frameworks_own_bytes_back() {
    let (mut host, mut registry) = start();
    let created = create_session(&mut host, guest(41), "raydo-music");
    let controller = controller_of(&mut host, created.session);

    let mut data = token(SESSION);
    data.write_bool(true);
    transact(&mut host, created.session, 4, data); // setActive(true)

    // setMetadata(MediaMetadata, long duration, String description)
    let mut data = token(SESSION);
    data.write_int32(1);
    parcelable::write_payload(&mut data, &metadata("Blue in Green", "Miles Davis", 337_000)).unwrap();
    data.write_int64(337_000);
    data.write_string16("desc").unwrap();
    transact(&mut host, created.session, 9, data);

    // setPlaybackState(PlaybackState)
    let state = playback_state(3, 12_000, 0x1 | 0x2 | 0x20 | 0x10);
    let mut data = token(SESSION);
    data.write_int32(1);
    parcelable::write_payload(&mut data, &state).unwrap();
    transact(&mut host, created.session, 10, data);

    // The agent reads what the app published.
    let sessions = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    let session = &sessions["sessions"][0];
    assert_eq!(session["tag"], "raydo-music");
    assert_eq!(session["package"], "dev.acos.fixtures.mediaprobe");
    assert_eq!(session["active"], true);
    assert_eq!(session["playback"]["state"], "PLAYING");
    assert_eq!(session["playback"]["position"], 12_000);
    assert_eq!(session["metadata"]["TITLE"], "Blue in Green");
    assert_eq!(session["metadata"]["ARTIST"], "Miles Davis");
    assert_eq!(session["metadata"]["DURATION"], 337_000);

    // A controller (any app) gets the app's bytes back unchanged.
    let mut reply = transact(&mut host, controller, 33, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1, "PlaybackState present");
    let back = parcelable::read_payload("android.media.session.PlaybackState", &mut reply).unwrap();
    assert_eq!(back, state);
    assert_eq!(reply.data_position(), reply.data_size());
    let mut reply = transact(&mut host, controller, 32, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1, "MediaMetadata present");
    let back = parcelable::read_payload("android.media.MediaMetadata", &mut reply).unwrap();
    // `BaseBundle` writes its `ArrayMap` in key order, so compare as a map.
    let sorted = |parcelable: &Parcelable| {
        let Parcelable::Ordered { values, .. } = parcelable else {
            panic!("not ordered")
        };
        let PV::Bundle(Some(bundle)) = &values[0] else {
            panic!("no bundle")
        };
        let mut entries = bundle.entries.clone();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        (entries, values[1].clone())
    };
    assert_eq!(
        sorted(&back),
        sorted(&metadata("Blue in Green", "Miles Davis", 337_000))
    );

    // getPackageName / getTag
    let mut reply = transact(&mut host, controller, 5, token(CONTROLLER));
    assert_eq!(
        reply.read_string16().unwrap().as_deref(),
        Some("dev.acos.fixtures.mediaprobe")
    );
    let mut reply = transact(&mut host, controller, 6, token(CONTROLLER));
    assert_eq!(reply.read_string16().unwrap().as_deref(), Some("raydo-music"));
}

#[test]
fn a_session_with_no_state_answers_null_not_an_invented_state() {
    let (mut host, _registry) = start();
    let created = create_session(&mut host, guest(41), "empty");
    let controller = controller_of(&mut host, created.session);
    for code in [32, 33] {
        let mut reply = transact(&mut host, controller, code, token(CONTROLLER));
        assert_eq!(reply.read_int32().unwrap(), 0, "code {code}: null");
    }
}

#[test]
fn agent_commands_reach_the_apps_session_callback_with_the_agent_as_caller() {
    let (mut host, mut registry) = start();
    let callback = guest(41);
    let created = create_session(&mut host, callback, "raydo-music");
    let _ = created;

    for (op, code, method) in [
        ("play", 8u32, "onPlay"),
        ("pause", 13, "onPause"),
        ("next", 15, "onNext"),
        ("previous", 16, "onPrevious"),
        ("stop", 14, "onStop"),
        ("fast_forward", 17, "onFastForward"),
        ("rewind", 18, "onRewind"),
    ] {
        let reply = registry
            .control(&mut host, MODULE, op, &json!({}))
            .unwrap_or_else(|error| panic!("{op}: {error}"));
        assert_eq!(reply["callback"], method);
        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 1, "{op}: one delivery");
        let delivery = &deliveries[0];
        assert_eq!(delivery.target, callback);
        assert_eq!(delivery.interface, "android.media.session.ISessionCallback");
        assert_eq!(delivery.code, code, "{op}: ISessionCallback code");
        let mut data = delivery.data.clone();
        data.set_data_position(0);
        data.enforce_interface("android.media.session.ISessionCallback")
            .unwrap();
        assert_eq!(
            data.read_string16().unwrap().as_deref(),
            Some("dev.raydo.agent"),
            "the caller package MediaSession.Callback sees"
        );
        assert_eq!(data.read_int32().unwrap(), 0, "pid");
        assert_eq!(data.read_int32().unwrap(), 2000, "uid");
        assert_eq!(data.data_position(), data.data_size(), "{op}: nothing else on the wire");
    }

    // seek / skip_to_item carry a long; custom_action a string and a null Bundle.
    registry
        .control(&mut host, MODULE, "seek", &json!({"position": 90_000}))
        .unwrap();
    let delivery = host.take_deliveries().remove(0);
    assert_eq!(delivery.code, 19);
    let mut data = delivery.data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionCallback")
        .unwrap();
    data.read_string16().unwrap();
    data.read_int32().unwrap();
    data.read_int32().unwrap();
    assert_eq!(data.read_int64().unwrap(), 90_000);
    assert_eq!(data.data_position(), data.data_size());

    registry
        .control(&mut host, MODULE, "custom_action", &json!({"action": "like"}))
        .unwrap();
    let delivery = host.take_deliveries().remove(0);
    assert_eq!(delivery.code, 22);
    let mut data = delivery.data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionCallback")
        .unwrap();
    data.read_string16().unwrap();
    data.read_int32().unwrap();
    data.read_int32().unwrap();
    assert_eq!(data.read_string16().unwrap().as_deref(), Some("like"));
    assert_eq!(data.read_int32().unwrap(), 0, "null Bundle");
    assert_eq!(data.data_position(), data.data_size());

    let sessions = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert_eq!(
        sessions["sessions"][0]["commands"].as_array().unwrap().len(),
        9,
        "every delivered command (7 transport + seek + custom_action) is on the record"
    );
}

#[test]
fn a_media_controller_in_another_app_reaches_the_same_callback() {
    let (mut host, _registry) = start();
    let callback = guest(41);
    let created = create_session(&mut host, callback, "raydo-music");
    let controller = controller_of(&mut host, created.session);
    let mut data = token(CONTROLLER);
    data.write_string16("com.other.app").unwrap();
    transact(&mut host, controller, 17, data); // play(packageName)
    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].code, 8);
    assert_eq!(deliveries[0].target, callback);
    // The caller MediaSession.Callback sees is the controller's package, not the
    // agent; pid/uid are unknown (-1), not invented.
    let mut data = deliveries[0].data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionCallback")
        .unwrap();
    assert_eq!(data.read_string16().unwrap().as_deref(), Some("com.other.app"));
    assert_eq!(data.read_int32().unwrap(), -1);
    assert_eq!(data.read_int32().unwrap(), -1);
}

#[test]
fn a_controller_callback_is_told_about_published_state() {
    let (mut host, _registry) = start();
    let created = create_session(&mut host, guest(41), "raydo-music");
    let controller = controller_of(&mut host, created.session);
    let listener = guest(77);
    let mut data = token(CONTROLLER);
    data.write_string16("com.other.app").unwrap();
    data.write_strong_binder(listener);
    transact(&mut host, controller, 3, data); // registerCallback

    let state = playback_state(2, 5_000, 0x4);
    let mut data = token(SESSION);
    data.write_int32(1);
    parcelable::write_payload(&mut data, &state).unwrap();
    transact(&mut host, created.session, 10, data);

    let deliveries = host.take_deliveries();
    let update = deliveries
        .iter()
        .find(|d| d.target == listener)
        .expect("onPlaybackStateChanged reaches the controller's callback");
    assert_eq!(update.interface, "android.media.session.ISessionControllerCallback");
    assert_eq!(update.code, 3);
    let mut data = update.data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionControllerCallback")
        .unwrap();
    assert_eq!(data.read_int32().unwrap(), 1);
    let back = parcelable::read_payload("android.media.session.PlaybackState", &mut data).unwrap();
    assert_eq!(back, state);
    assert_eq!(data.data_position(), data.data_size());

    // destroySession tells it too.
    transact(&mut host, created.session, 8, token(SESSION));
    let deliveries = host.take_deliveries();
    assert!(deliveries
        .iter()
        .any(|d| d.target == listener && d.code == 2 && d.method == "onSessionDestroyed"));
}

#[test]
fn a_destroyed_session_has_no_callback_to_reach() {
    let (mut host, mut registry) = start();
    let created = create_session(&mut host, guest(41), "raydo-music");
    transact(&mut host, created.session, 8, token(SESSION));
    let error = registry
        .control(&mut host, MODULE, "play", &json!({}))
        .expect_err("no live session");
    assert!(error.to_string().contains("no such live session"), "{error}");
}

#[test]
fn a_stub_records_but_does_not_drive_and_unknown_things_are_refused() {
    set_process_identity(UID, PID);
    let mut host = ServiceHost::standard();
    bind_packages(&mut host, &[(UID, PACKAGE)]);
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, MODULE, Profile::Stub, &ModuleConfig::default())
        .unwrap();
    create_session(&mut host, guest(41), "raydo-music");
    registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .expect("a stub reads");
    let error = registry
        .control(&mut host, MODULE, "play", &json!({}))
        .expect_err("a stub does not drive");
    assert!(error.to_string().contains("scripted"), "{error}");
    assert!(registry
        .control(&mut host, MODULE, "volume", &json!({}))
        .is_err());
    // `seek` needs its argument.
    let (mut host2, mut registry2) = start();
    create_session(&mut host2, guest(41), "x");
    assert!(registry2
        .control(&mut host2, MODULE, "seek", &json!({}))
        .is_err());
    // Config is refused rather than ignored.
    let mut host3 = ServiceHost::standard();
    let mut registry3 = ModuleRegistry::standard();
    let config = ModuleConfig::from_json(MODULE, &json!({"ssid": "x"})).unwrap();
    assert!(registry3
        .attach(&mut host3, MODULE, Profile::Scripted, &config)
        .is_err());
}

#[test]
fn unmodelled_calls_are_structured_unsupported() {
    let (mut host, mut registry) = start();
    let manager = host.check_service("media_session").unwrap().unwrap();
    // getSessions (2), dispatchMediaKeyEvent (5), addSessionsListener (10)
    for code in [2u32, 5, 10] {
        let error = transact_err(&mut host, manager, code, token(MANAGER));
        assert!(
            matches!(error, ServiceError::UnsupportedAndroidApi { .. }),
            "code {code}: {error:?}"
        );
    }
    let state = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert_eq!(state["unsupported"].as_array().unwrap().len(), 3);
}

#[test]
fn attached_bookkeeping_reports_profile_session_count_and_status_rows() {
    let (mut host, mut registry) = start();
    let row = |registry: &ModuleRegistry, field: &str| {
        registry
            .verdict_modules()
            .into_iter()
            .find(|row| row["id"] == MODULE)
            .expect("media.session row")[field]
            .clone()
    };
    let report = |registry: &ModuleRegistry| {
        registry
            .reports()
            .into_iter()
            .find(|report| report.id == MODULE)
            .expect("media.session report")
    };

    let initial = report(&registry);
    assert!(initial.attached);
    assert_eq!(initial.profile, Some(Profile::Scripted));
    let initial_reason = initial.reason.expect("attached report has a reason");
    assert!(initial_reason.contains("scripted profile"), "{initial_reason}");
    assert!(initial_reason.contains("0 session(s) so far"), "{initial_reason}");
    assert_eq!(row(&registry, "profile"), "scripted");
    assert_eq!(row(&registry, "state"), "attached");
    assert_eq!(row(&registry, "fidelity"), "scripted");
    assert!(row(&registry, "auto").is_null());
    assert!(row(&registry, "reason")
        .as_str()
        .unwrap_or_default()
        .contains("0 session(s) so far"));
    let status = registry.status_json();
    let module = status["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == MODULE)
        .unwrap();
    assert_eq!(module["attached"], true);
    assert_eq!(module["profile"], "scripted");
    assert!(module.get("auto").is_none());

    create_session(&mut host, guest(41), "raydo-music");
    let after_create = report(&registry);
    assert!(after_create
        .reason
        .as_deref()
        .unwrap_or_default()
        .contains("1 session(s) so far"));
    assert!(row(&registry, "reason")
        .as_str()
        .unwrap_or_default()
        .contains("1 session(s) so far"));

    registry.detach(&mut host, MODULE).expect("detach");
    let detached = report(&registry);
    assert!(!detached.attached);
    assert_eq!(detached.profile, None);
    assert!(detached
        .reason
        .as_deref()
        .unwrap_or_default()
        .contains("module is off"));
    assert_eq!(row(&registry, "profile"), "off");
    assert_eq!(row(&registry, "state"), "off");
    assert!(row(&registry, "auto").is_null());
    let status = registry.status_json();
    let module = status["modules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == MODULE)
        .unwrap();
    assert_eq!(module["attached"], false);
    assert_eq!(module["profile"], "off");
    let error = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .expect_err("detached control refuses");
    assert!(error.to_string().contains("module is off"), "{error}");
}

#[test]
fn controller_queue_title_extras_and_session_info_round_trip_and_notify_callbacks() {
    let (mut host, mut registry) = start();
    let info = {
        let mut bundle = Bundle::new();
        bundle.put("owner", PV::Str(Some("mediaprobe".into())));
        bundle.put("code", PV::Int(34));
        bundle
    };
    let created = create_session_with_info(&mut host, guest(41), "raydo-music", Some(&info));
    let controller = controller_of(&mut host, created.session);

    // Null query values use the AIDL presence marker, never an invented value.
    for code in [7u32, 8, 34, 35, 36] {
        let mut reply = transact(&mut host, controller, code, token(CONTROLLER));
        if code == 7 {
            assert_eq!(reply.read_int32().unwrap(), 1, "sessionInfo present");
            let back = parcelable::read_bundle(&mut reply).unwrap().unwrap();
            assert_eq!(back.get("owner"), Some(&PV::Str(Some("mediaprobe".into()))));
            assert_eq!(back.get("code"), Some(&PV::Int(34)));
            assert_eq!(reply.data_position(), reply.data_size());
        } else {
            assert_eq!(reply.read_int32().unwrap(), 0, "code {code}: null");
            assert_eq!(reply.data_position(), reply.data_size());
        }
    }

    // setQueueTitle(CharSequence) then getQueueTitle().
    let mut data = token(SESSION);
    data.write_int32(1); // AIDL nullable presence
    data.write_int32(1); // TextUtils: not Spanned
    data.write_string8("Up Next").unwrap();
    transact(&mut host, created.session, 13, data);
    let mut reply = transact(&mut host, controller, 35, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1, "queue title present");
    assert_eq!(reply.read_int32().unwrap(), 1, "plain CharSequence");
    assert_eq!(reply.read_string8().unwrap().as_deref(), Some("Up Next"));
    assert_eq!(reply.data_position(), reply.data_size());

    // A null CharSequence clears the title.
    let mut data = token(SESSION);
    data.write_int32(0);
    transact(&mut host, created.session, 13, data);
    let mut reply = transact(&mut host, controller, 35, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 0, "cleared queue title is null");
    assert_eq!(reply.data_position(), reply.data_size());

    // setExtras(Bundle) then getExtras().
    let extras = {
        let mut bundle = Bundle::new();
        bundle.put("dev.raydo.extra", PV::Str(Some("value".into())));
        bundle.put("count", PV::Int(7));
        bundle
    };
    let mut data = token(SESSION);
    data.write_int32(1);
    parcelable::write_bundle(&mut data, Some(&extras)).unwrap();
    transact(&mut host, created.session, 14, data);
    let mut reply = transact(&mut host, controller, 36, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1, "extras present");
    let back = parcelable::read_bundle(&mut reply).unwrap().unwrap();
    assert_eq!(back.get("dev.raydo.extra"), Some(&PV::Str(Some("value".into()))));
    assert_eq!(back.get("count"), Some(&PV::Int(7)));
    assert_eq!(reply.data_position(), reply.data_size());

    let state = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert!(state["sessions"][0]["queue_title"].is_null());
    assert_eq!(state["sessions"][0]["extras"]["count"], 7);
    assert_eq!(state["sessions"][0]["session_info"]["owner"], "mediaprobe");

    // Controller callbacks receive queue-title and extras updates.
    let listener = guest(77);
    let mut data = token(CONTROLLER);
    data.write_string16("com.other.app").unwrap();
    data.write_strong_binder(listener);
    transact(&mut host, controller, 3, data);

    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_int32(1);
    data.write_string8("Tracks").unwrap();
    transact(&mut host, created.session, 13, data);
    let mut data = token(SESSION);
    data.write_int32(1);
    parcelable::write_bundle(&mut data, Some(&extras)).unwrap();
    transact(&mut host, created.session, 14, data);

    let deliveries = host.take_deliveries();
    let title_update = deliveries
        .iter()
        .find(|d| d.target == listener && d.code == 6)
        .expect("onQueueTitleChanged reaches the controller callback");
    assert_eq!(
        title_update.interface,
        "android.media.session.ISessionControllerCallback"
    );
    assert_eq!(title_update.method, "onQueueTitleChanged");
    let mut data = title_update.data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionControllerCallback")
        .unwrap();
    assert_eq!(data.read_int32().unwrap(), 1);
    assert_eq!(data.read_int32().unwrap(), 1);
    assert_eq!(data.read_string8().unwrap().as_deref(), Some("Tracks"));
    assert_eq!(data.data_position(), data.data_size());

    let extras_update = deliveries
        .iter()
        .find(|d| d.target == listener && d.code == 7)
        .expect("onExtrasChanged reaches the controller callback");
    assert_eq!(
        extras_update.interface,
        "android.media.session.ISessionControllerCallback"
    );
    assert_eq!(extras_update.method, "onExtrasChanged");
    let mut data = extras_update.data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionControllerCallback")
        .unwrap();
    assert_eq!(data.read_int32().unwrap(), 1);
    let back = parcelable::read_bundle(&mut data).unwrap().unwrap();
    assert_eq!(back.get("count"), Some(&PV::Int(7)));
    assert_eq!(data.data_position(), data.data_size());

    // Clearing extras notifies the callback with a null presence marker.
    let mut data = token(SESSION);
    data.write_int32(0);
    transact(&mut host, created.session, 14, data);
    let deliveries = host.take_deliveries();
    let clear = deliveries
        .iter()
        .find(|d| d.target == listener && d.code == 7)
        .expect("cleared extras still notify");
    let mut data = clear.data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionControllerCallback")
        .unwrap();
    assert_eq!(data.read_int32().unwrap(), 0);
    assert_eq!(data.data_position(), data.data_size());

    let state = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert!(state["unsupported"].as_array().unwrap().is_empty());
}

#[test]
fn first_use_module_row_reports_exact_auto_label_and_no_false_playback() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("default session attaches");
    bind_session_identity(&mut session);
    let row = |session: &SessionModules| {
        session
            .registry()
            .verdict_modules()
            .into_iter()
            .find(|row| row["id"] == MODULE)
            .expect("media.session row")
    };
    let untouched = row(&session);
    assert_eq!(untouched["profile"], "off");
    assert_eq!(untouched["state"], "off");
    assert!(untouched["auto"].is_null());
    assert!(untouched["details"].is_null());

    let manager = session
        .host_mut()
        .check_service("media_session")
        .unwrap()
        .unwrap();
    let mut reply = transact(
        session.host_mut(),
        manager,
        1,
        create_session_request(guest(41), "raydo-music", None),
    );
    let created = reply.read_strong_binder().unwrap().expect("ISession");
    let auto = row(&session);
    assert_eq!(auto["profile"], "scripted");
    assert_eq!(auto["state"], "attached");
    assert_eq!(auto["fidelity"], "scripted");
    assert_eq!(auto["auto"], "first media.session transaction");
    assert!(auto["reason"]
        .as_str()
        .unwrap_or_default()
        .contains("1 session(s) so far"));
    let state = session
        .control(MODULE, "sessions", &json!({}))
        .expect("scripted can read");
    assert_eq!(state["sessions"][0]["tag"], "raydo-music");
    assert!(state["sessions"][0]["playback"].is_null());
    assert!(state["sessions"][0]["metadata"].is_null());
    assert!(state["sessions"][0]["queue_title"].is_null());
    assert!(state["sessions"][0]["commands"].as_array().unwrap().is_empty());
    assert_eq!(session.host().descriptor_of(created), Some(SESSION));

    // Explicit off keeps the refusal and records no auto label.
    let mut off = SessionModules::new();
    off.attach(&[ModuleSpec::new(MODULE, Profile::Off)])
        .expect("explicit off attaches");
    bind_session_identity(&mut off);
    let off_row = off
        .registry()
        .verdict_modules()
        .into_iter()
        .find(|row| row["id"] == MODULE)
        .expect("media.session row");
    assert_eq!(off_row["profile"], "off");
    assert_eq!(off_row["state"], "off");
    assert!(off_row["auto"].is_null());
    let manager = off
        .host_mut()
        .check_service("media_session")
        .unwrap()
        .unwrap();
    let mut data = create_session_request(guest(42), "off", None);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    let error = off
        .host_mut()
        .transact(manager, 1, &mut data, &mut reply, 0)
        .expect_err("explicit off refuses createSession");
    assert!(
        matches!(error, ServiceError::ModuleUnavailable { module: MODULE, .. }),
        "{error:?}"
    );

    // Explicit scripted is attached but carries no auto label.
    let mut scripted = SessionModules::new();
    scripted
        .attach(&[ModuleSpec::new(MODULE, Profile::Scripted)])
        .expect("scripted attaches");
    bind_session_identity(&mut scripted);
    let scripted_row = scripted
        .registry()
        .verdict_modules()
        .into_iter()
        .find(|row| row["id"] == MODULE)
        .expect("media.session row");
    assert_eq!(scripted_row["profile"], "scripted");
    assert_eq!(scripted_row["state"], "attached");
    assert!(scripted_row["auto"].is_null());
}

#[test]
fn detach_returns_the_tombstone_and_a_held_session_answers_module_off() {
    let (mut host, mut registry) = start();
    let created = create_session(&mut host, guest(41), "raydo-music");
    registry.detach(&mut host, MODULE).expect("detach");
    // `media_session` is a tombstone again (structured error, not null).
    let manager = host.check_service("media_session").unwrap().unwrap();
    let error = transact_err(&mut host, manager, 16, token(MANAGER));
    assert!(
        matches!(error, ServiceError::ModuleUnavailable { module: MODULE, .. }),
        "{error:?}"
    );
    // The app still holds its ISession: it answers the same structured error.
    let error = transact_err(&mut host, created.session, 4, {
        let mut data = token(SESSION);
        data.write_bool(true);
        data
    });
    assert!(
        matches!(
            error,
            ServiceError::ModuleUnavailable { .. } | ServiceError::UnknownBinder { .. }
        ),
        "{error:?}"
    );
}

#[test]
fn create_session_rejects_null_empty_foreign_and_shared_uid_claims() {
    let (mut host, mut registry) = start();
    let manager = host.check_service("media_session").unwrap().unwrap();
    let reject = |host: &mut ServiceHost, mut data: Parcel, expected: i32| {
        data.set_data_position(0);
        let mut reply = Parcel::new();
        let error = host
            .transact(manager, 1, &mut data, &mut reply, 0)
            .expect_err("unauthenticated createSession must fail");
        assert_eq!(error.exception_code(), expected, "{error:?}");
    };

    // Null and empty package names are malformed arguments.
    reject(
        &mut host,
        create_session_request_package(None, guest(51), "null", None),
        EX_ILLEGAL_ARGUMENT,
    );
    reject(
        &mut host,
        create_session_request_package(Some(""), guest(52), "empty", None),
        EX_ILLEGAL_ARGUMENT,
    );

    // A foreign package for this uid is a security refusal.
    reject(
        &mut host,
        create_session_request_package(Some("dev.acos.fixtures.other"), guest(53), "foreign", None),
        EX_SECURITY,
    );

    // A shared uid with two packages is ambiguous and must be refused.
    bind_packages(
        &mut host,
        &[(UID, PACKAGE), (UID, "dev.acos.fixtures.second")],
    );
    reject(
        &mut host,
        create_session_request_package(Some(PACKAGE), guest(54), "ambiguous", None),
        EX_SECURITY,
    );
    reject(
        &mut host,
        create_session_request_package(Some("dev.acos.fixtures.second"), guest(55), "ambiguous2", None),
        EX_SECURITY,
    );

    // No failed claim created or recorded a session.
    let state = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert!(state["sessions"].as_array().unwrap().is_empty());

    // The default process identity with pid 0 is refused too.
    bind_packages(&mut host, &[(UID, PACKAGE)]);
    set_process_identity(UID, 0);
    reject(
        &mut host,
        create_session_request_package(Some(PACKAGE), guest(56), "no-pid", None),
        EX_SECURITY,
    );
    set_process_identity(UID, PID);

    // Restoring the single authenticated package lets createSession succeed.
    let created = create_session(&mut host, guest(57), "authentic");
    assert_eq!(host.descriptor_of(created.session), Some(SESSION));
    let state = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert_eq!(state["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(state["sessions"][0]["tag"], "authentic");
}

#[test]
fn launch_pending_intent_round_trips_overwrites_and_clears() {
    let (mut host, mut registry) = start();
    let created = create_session(&mut host, guest(41), "raydo-music");
    let controller = controller_of(&mut host, created.session);
    let first = guest(58);
    let second = guest(59);

    // Initially unset: a null PendingIntent is one presence word.
    let mut reply = transact(&mut host, controller, 8, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 0, "initial launch intent is null");
    assert_eq!(reply.data_position(), reply.data_size());

    // A published PendingIntent round-trips its IIntentSender binder.
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(first);
    transact(&mut host, created.session, 7, data);
    assert_eq!(host.held_refs(first), 1);
    let mut reply = transact(&mut host, controller, 8, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1, "present marker");
    assert_eq!(reply.read_strong_binder().unwrap(), Some(first));
    assert_eq!(reply.data_position(), reply.data_size());

    // Re-setting the same sender does not drop and re-take the reference.
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(first);
    transact(&mut host, created.session, 7, data);
    assert_eq!(host.held_refs(first), 1);
    assert!(host.take_released_binders().is_empty());

    // Overwriting with a second sender releases the first reference.
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(second);
    transact(&mut host, created.session, 7, data);
    assert_eq!(host.held_refs(first), 0);
    assert_eq!(host.held_refs(second), 1);
    assert_eq!(host.take_released_binders(), vec![first]);
    let mut reply = transact(&mut host, controller, 8, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1);
    assert_eq!(reply.read_strong_binder().unwrap(), Some(second));

    // Null clears the stored sender and releases its reference.
    let mut data = token(SESSION);
    data.write_int32(0);
    transact(&mut host, created.session, 7, data);
    assert_eq!(host.held_refs(second), 0);
    assert_eq!(host.take_released_binders(), vec![second]);
    let mut reply = transact(&mut host, controller, 8, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 0);
    assert_eq!(reply.data_position(), reply.data_size());
    let state = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert!(
        state["sessions"][0]["ignored"]
            .as_array()
            .unwrap()
            .is_empty(),
        "setLaunchPendingIntent is a recorded write, not ignored: {state}"
    );
}

#[test]
fn launch_pending_intent_rejects_malformed_payloads_without_mutating_state() {
    let (mut host, _registry) = start();
    let created = create_session(&mut host, guest(41), "raydo-music");
    let controller = controller_of(&mut host, created.session);
    let stored = guest(58);
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(stored);
    transact(&mut host, created.session, 7, data);

    // present == 1 with a null IIntentSender binder is malformed.
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder_opt(None);
    let error = transact_err(&mut host, created.session, 7, data);
    assert!(
        matches!(
            error,
            ServiceError::BadRequest { interface: ref iface, ref method, .. }
                if iface == SESSION && method == "setLaunchPendingIntent"
        ),
        "{error:?}"
    );

    // Any presence marker other than 0 or 1 is malformed.
    let mut data = token(SESSION);
    data.write_int32(2);
    let error = transact_err(&mut host, created.session, 7, data);
    assert!(
        matches!(
            error,
            ServiceError::BadRequest { interface: ref iface, ref method, .. }
                if iface == SESSION && method == "setLaunchPendingIntent"
        ),
        "{error:?}"
    );

    // Neither refusal replaced or cleared the stored sender.
    let mut reply = transact(&mut host, controller, 8, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1);
    assert_eq!(reply.read_strong_binder().unwrap(), Some(stored));
}

#[test]
fn destroy_session_releases_and_clears_launch_pending_intent() {
    let (mut host, _registry) = start();
    let callback = guest(41);
    let created = create_session(&mut host, callback, "raydo-music");
    let controller = controller_of(&mut host, created.session);
    let pending = guest(58);
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(pending);
    transact(&mut host, created.session, 7, data);
    assert_eq!(host.held_refs(pending), 1);

    transact(&mut host, created.session, 8, token(SESSION));
    assert_eq!(host.held_refs(callback), 0);
    assert_eq!(host.held_refs(pending), 0);
    let released = host.take_released_binders();
    assert!(
        released.contains(&callback) && released.contains(&pending),
        "{released:?}"
    );
    let mut reply = transact(&mut host, controller, 8, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 0, "destroyed session has no launch intent");
    assert_eq!(reply.data_position(), reply.data_size());
}

#[test]
fn shared_launch_pending_intent_stays_held_until_last_session_releases() {
    let (mut host, _registry) = start();
    let session_a = create_session(&mut host, guest(41), "raydo-music-a");
    let session_b = create_session(&mut host, guest(42), "raydo-music-b");
    let ctrl_b = controller_of(&mut host, session_b.session);
    let shared = guest(58);
    let replacement = guest(59);

    for session in [session_a.session, session_b.session] {
        let mut data = token(SESSION);
        data.write_int32(1);
        data.write_strong_binder(shared);
        transact(&mut host, session, 7, data);
    }
    assert_eq!(host.held_refs(shared), 1);

    // Replacing A's sender must keep `shared` held while B still owns it.
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(replacement);
    transact(&mut host, session_a.session, 7, data);
    assert_eq!(host.held_refs(shared), 1);
    assert!(
        !host.take_released_binders().contains(&shared),
        "replacing A must not release B's shared launch PendingIntent"
    );

    // Re-bind A to `shared`, then clear A to null: B still keeps it held.
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(shared);
    transact(&mut host, session_a.session, 7, data);
    let mut data = token(SESSION);
    data.write_int32(0);
    transact(&mut host, session_a.session, 7, data);
    assert_eq!(host.held_refs(shared), 1);
    assert!(
        !host.take_released_binders().contains(&shared),
        "clearing A must not release B's shared launch PendingIntent"
    );

    // Re-bind A to `shared`, then destroy A: B still keeps it held and returns it.
    let mut data = token(SESSION);
    data.write_int32(1);
    data.write_strong_binder(shared);
    transact(&mut host, session_a.session, 7, data);
    transact(&mut host, session_a.session, 8, token(SESSION));
    assert_eq!(host.held_refs(shared), 1);
    assert!(
        !host.take_released_binders().contains(&shared),
        "destroying A must not release B's shared launch PendingIntent"
    );
    let mut reply = transact(&mut host, ctrl_b, 8, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 1);
    assert_eq!(reply.read_strong_binder().unwrap(), Some(shared));

    // Destroying B (the last live owner) finally releases `shared`.
    transact(&mut host, session_b.session, 8, token(SESSION));
    assert_eq!(host.held_refs(shared), 0);
    assert!(
        host.take_released_binders().contains(&shared),
        "destroying the last owner must release the shared launch PendingIntent"
    );
}

fn queue_item(title: &str, id: i64) -> Vec<u8> {
    let mut item = Parcel::new();
    item.write_string16("media-id").unwrap();
    item.write_int32(1);
    item.write_string8(title).unwrap();
    for _ in 0..2 {
        item.write_int32(1);
        item.write_string8_opt(None).unwrap();
    }
    item.write_string16_opt(None).unwrap();
    item.write_string16("android.net.Uri$StringUri").unwrap();
    item.write_int32(1);
    item.write_string8("content://media/external/audio/1").unwrap();
    parcelable::write_bundle(&mut item, None).unwrap();
    item.write_string16_opt(None).unwrap();
    item.write_int64(id);
    item.marshall()
}

fn tokenless(host: &mut ServiceHost, binder: BinderId, mut data: Parcel) -> Parcel {
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, 1, &mut data, &mut reply, 0)
        .unwrap_or_else(|error| panic!("list transaction: {error}"));
    reply.set_data_position(0);
    reply
}

/// `ParcelableListBinder.send` of `items`, split after `split` items.
fn set_queue(host: &mut ServiceHost, session: BinderId, items: &[Vec<u8>], split: usize) -> BinderId {
    let mut reply = transact(host, session, 12, token(SESSION));
    let receiver = reply.read_strong_binder().unwrap().expect("list binder");
    let parts: Vec<&[Vec<u8>]> = if split < items.len() {
        vec![&items[..split], &items[split..]]
    } else {
        vec![items]
    };
    let last = parts.len() - 1;
    for (index, part) in parts.into_iter().enumerate() {
        let mut data = Parcel::new();
        if index == 0 {
            data.write_int32(items.len() as i32);
        }
        for item in part {
            data.write_int32(1);
            data.write_string16("android.media.session.MediaSession$QueueItem").unwrap();
            data.write_raw_bytes(item);
        }
        if index < last {
            data.write_int32(0);
        }
        let reply = tokenless(host, receiver, data);
        assert_eq!(reply.data_size(), 0, "ParcelableListBinder writes no reply");
    }
    receiver
}

#[test]
fn a_play_queue_reaches_a_controller_unchanged_in_one_or_more_parts() {
    let (mut host, mut registry) = start();
    let session = create_session(&mut host, guest(41), "raydo-music").session;
    let controller = controller_of(&mut host, session);
    for (count, title) in [(0usize, "a"), (3, "a"), (400, "a long title that fills the slice")] {
        let items: Vec<Vec<u8>> = (0..count)
            .map(|index| queue_item(&format!("{title} {index}"), index as i64))
            .collect();
        let receiver = set_queue(&mut host, session, &items, 2);
        assert_eq!(host.descriptor_of(receiver), None, "the list binder ends with its list");
        let mut reply = transact(&mut host, controller, 34, token(CONTROLLER));
        assert_eq!(reply.read_int32().unwrap(), 1, "queue present");
        assert_eq!(reply.read_int32().unwrap(), count as i32);
        if count == 0 {
            assert_eq!(reply.data_position(), reply.data_size());
            continue;
        }
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("android.media.session.MediaSession$QueueItem")
        );
        let mut index = 0;
        let mut retriever = None;
        while index < count {
            if reply.read_int32().unwrap() == 0 {
                let binder = *retriever
                    .get_or_insert_with(|| reply.read_strong_binder().unwrap().expect("retriever"));
                let mut request = Parcel::new();
                request.write_int32(index as i32);
                reply = tokenless(&mut host, binder, request);
                assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
                continue;
            }
            let start = reply.data_position();
            let end = start + items[index].len();
            assert_eq!(reply.marshall()[start..end], items[index][..], "item {index}");
            reply.set_data_position(end);
            index += 1;
        }
        assert_eq!(retriever.is_some(), count == 400, "only the long queue needs the retriever");
        let state = registry.control(&mut host, MODULE, "sessions", &json!({})).unwrap();
        assert_eq!(state["sessions"][0]["queue"]["size"], count);
        assert_eq!(state["sessions"][0]["queue"]["titles"][1], format!("{title} 1"));
    }
    transact(&mut host, session, 11, token(SESSION));
    let mut reply = transact(&mut host, controller, 34, token(CONTROLLER));
    assert_eq!(reply.read_int32().unwrap(), 0, "resetQueue clears the queue");
}

#[test]
fn a_queue_the_host_cannot_read_is_refused_and_not_invented() {
    let (mut host, _registry) = start();
    let session = create_session(&mut host, guest(41), "raydo-music").session;
    let controller = controller_of(&mut host, session);
    let mut broken = queue_item("cut", 1);
    broken.truncate(24);
    set_queue(&mut host, session, &[broken], 9);
    let error = transact_err(&mut host, controller, 34, token(CONTROLLER));
    assert!(matches!(error, ServiceError::UnsupportedAndroidApi { .. }), "{error:?}");
}

/// Android puts the pixels of an artwork larger than 12 KiB in shared memory, so
/// the metadata holds a file descriptor that a controller must receive too.
#[test]
fn album_art_in_shared_memory_reaches_a_controller() {
    let (mut host, mut registry) = start();
    let created = create_session_with_info(&mut host, guest(41), "raydo-music", None);
    let controller = controller_of(&mut host, created.session);
    let mut data = token(CONTROLLER);
    data.write_string16("com.other.app").unwrap();
    data.write_strong_binder(guest(77));
    transact(&mut host, controller, 3, data);
    host.take_deliveries();

    let pixels: Vec<u8> = (0..64 * 64 * 4).map(|byte| (byte % 251) as u8).collect();
    let art = Parcelable::ordered(
        "android.graphics.Bitmap",
        vec![
            PV::Int(0),
            PV::Int(4),
            PV::Int(1),
            PV::ByteArray(None),
            PV::Int(64),
            PV::Int(64),
            PV::Int(256),
            PV::Int(420),
            PV::Int(1),
            PV::ByteArray(Some(pixels)),
            PV::Int(0),
        ],
    );
    let mut bundle = Bundle::new();
    bundle.put("android.media.metadata.ART", PV::Parcelable(art.clone()));
    bundle.put("android.media.metadata.TITLE", PV::Str(Some("So What".into())));
    let metadata = Parcelable::ordered(
        "android.media.MediaMetadata",
        vec![PV::Bundle(Some(bundle)), PV::Int(1_048_576)],
    );
    let mut data = token(SESSION);
    data.write_int32(1);
    parcelable::write_payload(&mut data, &metadata).unwrap();
    data.write_int64(1);
    data.write_string16_opt(None).unwrap();
    transact(&mut host, created.session, 9, data);

    let assert_art = |parcel: &mut Parcel| {
        assert_eq!(parcel.read_int32().unwrap(), 1, "metadata present");
        let back = parcelable::read_payload("android.media.MediaMetadata", parcel).unwrap();
        let PV::Bundle(Some(bundle)) = &back.fields().expect("ordered")[0] else {
            panic!("metadata without a bundle: {back:?}");
        };
        assert_eq!(
            bundle.get("android.media.metadata.ART"),
            Some(&PV::Parcelable(art.clone()))
        );
    };
    for _ in 0..2 {
        assert_art(&mut transact(&mut host, controller, 32, token(CONTROLLER)));
    }
    let delivery = host.take_deliveries().remove(0);
    assert_eq!(delivery.code, 4);
    let mut data = delivery.data;
    data.set_data_position(0);
    data.enforce_interface("android.media.session.ISessionControllerCallback").unwrap();
    assert_art(&mut data);

    let state = registry
        .control(&mut host, MODULE, "sessions", &json!({}))
        .unwrap();
    assert_eq!(state["sessions"][0]["metadata"]["TITLE"], "So What");
}
