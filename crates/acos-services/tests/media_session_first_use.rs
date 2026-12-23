//! `media.session` first-use attachment: one default detached tombstone
//! handle becomes `scripted` on the first valid `ISessionManager.createSession`
//! transaction, without launch scanning or work while unused.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use acos_parcel::registry::set_process_identity;
use acos_parcel::{BinderId, Parcel};
use acos_services::exception::{EX_ILLEGAL_ARGUMENT, EX_SECURITY};
use acos_services::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleRegistry,
    ModuleReport, ModuleSpec, Profile, SecurityClass, ServiceProvide, SessionModules,
};
use acos_services::modules::media_session::{
    MediaSessionModule, CONTROLLER_DESCRIPTOR, MANAGER_DESCRIPTOR, MANAGER_NAME, MODULE_ID,
    ROUTER_DESCRIPTOR, ROUTER_NAME, SESSION_DESCRIPTOR,
};
use acos_services::{parcelable, Bundle, CallResult, ServiceError, ServiceHost, ServiceObject, Value};
use serde_json::{json, Value as JsonValue};

const AUTO: &str = "first media.session transaction";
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

fn guest(wire: u64) -> BinderId {
    BinderId((1u64 << 32) | wire)
}

fn token(descriptor: &str) -> Parcel {
    let mut parcel = Parcel::new();
    parcel.write_interface_token(descriptor).expect("token");
    parcel
}

fn create_request_full(
    callback: BinderId,
    package: &str,
    tag: &str,
    user_id: i32,
    session_info: Option<&Bundle>,
) -> Parcel {
    create_request_package(Some(package), callback, tag, user_id, session_info)
}

fn create_request_package(
    package: Option<&str>,
    callback: BinderId,
    tag: &str,
    user_id: i32,
    session_info: Option<&Bundle>,
) -> Parcel {
    let mut data = token(MANAGER_DESCRIPTOR);
    match package {
        Some(package) => data.write_string16(package).expect("package"),
        None => data.write_string16_opt(None).expect("null package"),
    }
    data.write_strong_binder(callback);
    data.write_string16(tag).expect("tag");
    match session_info {
        Some(bundle) => {
            data.write_int32(1);
            parcelable::write_bundle(&mut data, Some(bundle)).expect("sessionInfo");
        }
        None => data.write_int32(0),
    }
    data.write_int32(user_id);
    data
}

fn create_request(callback: BinderId, tag: &str) -> Parcel {
    create_request_full(callback, PACKAGE, tag, 0, None)
}

fn transact(host: &mut ServiceHost, binder: BinderId, code: u32, mut data: Parcel) -> Parcel {
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .unwrap_or_else(|error| panic!("code {code} failed: {error}"));
    reply.set_data_position(0);
    assert_eq!(
        reply.read_int32().expect("exception header"),
        0,
        "no exception"
    );
    reply
}

fn transact_err(
    host: &mut ServiceHost,
    binder: BinderId,
    code: u32,
    mut data: Parcel,
) -> ServiceError {
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .expect_err("the call must fail")
}

fn start_default() -> SessionModules {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("default session attaches");
    bind_session_identity(&mut session);
    session
}

fn manager_of(session: &mut SessionModules) -> BinderId {
    session
        .host_mut()
        .check_service(MANAGER_NAME)
        .expect("lookup")
        .expect("media_session binder")
}

fn router_of(session: &mut SessionModules) -> BinderId {
    session
        .host_mut()
        .check_service(ROUTER_NAME)
        .expect("lookup")
        .expect("media_router binder")
}

fn create_session_on(host: &mut ServiceHost, manager: BinderId, callback: BinderId, tag: &str) -> BinderId {
    let mut reply = transact(host, manager, 1, create_request(callback, tag));
    let session = reply
        .read_strong_binder()
        .expect("read ISession")
        .expect("an ISession binder");
    assert_eq!(
        reply.data_position(),
        reply.data_size(),
        "the createSession reply carries exactly one ISession"
    );
    session
}

fn create_session(session: &mut SessionModules, callback: BinderId, tag: &str) -> BinderId {
    let manager = manager_of(session);
    create_session_on(session.host_mut(), manager, callback, tag)
}

fn controller_of(host: &mut ServiceHost, session: BinderId) -> BinderId {
    let mut reply = transact(host, session, 2, token(SESSION_DESCRIPTOR));
    let controller = reply
        .read_strong_binder()
        .expect("read controller")
        .expect("an ISessionController binder");
    assert_eq!(reply.data_position(), reply.data_size());
    controller
}

fn module_row<'a>(rows: &'a [JsonValue], id: &str) -> &'a JsonValue {
    rows.iter()
        .find(|row| row["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("no module row for {id}"))
}

fn status_module<'a>(status: &'a JsonValue, id: &str) -> &'a JsonValue {
    status["modules"]
        .as_array()
        .expect("modules array")
        .iter()
        .find(|row| row["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("no status module row for {id}"))
}

fn report_of(registry: &ModuleRegistry, id: &str) -> ModuleReport {
    registry
        .reports()
        .into_iter()
        .find(|report| report.id == id)
        .unwrap_or_else(|| panic!("no report for {id}"))
}

#[test]
fn first_valid_create_session_attaches_scripted_and_forwards_once() {
    let mut session = start_default();
    let music_uid = 10_402;
    set_process_identity(music_uid, PID);
    bind_packages(session.host_mut(), &[(music_uid, "dev.acos.fixtures.music")]);
    let manager = manager_of(&mut session);
    let router = router_of(&mut session);
    let dynamic_before = session.host().dynamic_objects();
    assert_eq!(
        session.host().descriptor_of(manager),
        Some(MANAGER_DESCRIPTOR)
    );
    assert_eq!(session.host().descriptor_of(router), Some(ROUTER_DESCRIPTOR));
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(session.host().has_first_use_hook(manager));

    let callback = guest(41);
    let session_binder = {
        let mut reply = transact(
            session.host_mut(),
            manager,
            1,
            create_request_full(
                callback,
                "dev.acos.fixtures.music",
                "acos-music",
                7,
                Some(&Bundle::new()),
            ),
        );
        let binder = reply
            .read_strong_binder()
            .expect("read ISession")
            .expect("an ISession binder");
        assert_eq!(reply.data_position(), reply.data_size());
        binder
    };

    assert_eq!(
        session.host().descriptor_of(session_binder),
        Some(SESSION_DESCRIPTOR)
    );
    let controller = controller_of(session.host_mut(), session_binder);
    assert_eq!(
        session.host().descriptor_of(controller),
        Some(CONTROLLER_DESCRIPTOR)
    );
    assert_eq!(
        session.host().dynamic_objects(),
        dynamic_before + 2,
        "the manager and router tombstones are replaced in place; only the returned session and controller are new nodes"
    );
    assert_eq!(manager_of(&mut session), manager, "the manager binder handle is stable");
    assert_eq!(router_of(&mut session), router, "the router binder handle is stable");
    assert!(!session.host().has_first_use_hook(manager));
    assert_eq!(
        session.host().held_refs(callback),
        1,
        "createSession is forwarded once and holds the callback"
    );

    assert_eq!(
        session.registry().profile(MODULE_ID),
        Some(Profile::Scripted)
    );
    assert!(session
        .registry()
        .attached()
        .contains(&(MODULE_ID, Profile::Scripted)));
    let rows = session.registry().verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["profile"], "scripted");
    assert_eq!(row["state"], "attached");
    assert_eq!(row["fidelity"], "scripted");
    assert_eq!(row["auto"], AUTO);
    let report = report_of(session.registry(), MODULE_ID);
    assert_eq!(report.profile, Some(Profile::Scripted));
    assert!(report.attached);
    assert!(report
        .reason
        .as_deref()
        .unwrap_or_default()
        .contains("1 session(s) so far"));
    let status = session.registry().status_json();
    let status_row = status_module(&status, MODULE_ID);
    assert_eq!(status_row["profile"], "scripted");
    assert_eq!(status_row["attached"], true);
    assert_eq!(status_row["auto"], AUTO);

    let state = session
        .control(MODULE_ID, "sessions", &json!({}))
        .expect("sessions control");
    let sessions = state["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "the original transaction ran exactly once");
    assert_eq!(sessions[0]["id"], 1);
    assert_eq!(sessions[0]["package"], "dev.acos.fixtures.music");
    assert_eq!(sessions[0]["tag"], "acos-music");
    assert_eq!(sessions[0]["user_id"], 7);
    assert_eq!(sessions[0]["active"], false);
    assert_eq!(sessions[0]["destroyed"], false);
    assert!(
        sessions[0]["playback"].is_null(),
        "first use never invents a playback state"
    );
    assert!(sessions[0]["metadata"].is_null());

    // A later structured failure keeps the exact first-use auto label.
    let error = transact_err(
        session.host_mut(),
        manager,
        2,
        token(MANAGER_DESCRIPTOR),
    );
    assert!(
        matches!(error, ServiceError::UnsupportedAndroidApi { .. }),
        "{error:?}"
    );
    let rows = session.registry().verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["auto"], AUTO);
    assert_eq!(row["state"], "attached");
    assert_eq!(row["profile"], "scripted");
    let status = session.registry().status_json();
    assert_eq!(status_module(&status, MODULE_ID)["auto"], AUTO);
}

#[test]
fn back_to_back_first_calls_attach_once_and_return_distinct_sessions() {
    set_process_identity(1000, PID);
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::new();
    registry
        .add(Box::new(CountingMediaSession {
            inner: MediaSessionModule::new(),
            attaches: Arc::clone(&attempts),
        }))
        .expect("test module is valid");
    registry.install_tombstones(&mut host);
    let manager = host
        .check_service(MANAGER_NAME)
        .expect("lookup")
        .expect("manager");
    assert!(host.has_first_use_hook(manager));

    // The peer thread serializes transactions, so two guest threads calling
    // createSession at the same time arrive as these back-to-back calls.
    let first = create_session_on(&mut host, manager, guest(51), "first");
    let second = create_session_on(&mut host, manager, guest(52), "second");
    assert_ne!(first, second);
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "one attach only");
    assert!(!host.has_first_use_hook(manager));
    assert_eq!(manager_of_host(&mut host), manager);

    let state = registry
        .control(&mut host, MODULE_ID, "sessions", &json!({}))
        .expect("sessions control");
    let sessions = state["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0]["id"], 1);
    assert_eq!(sessions[0]["tag"], "first");
    assert_eq!(sessions[1]["id"], 2);
    assert_eq!(sessions[1]["tag"], "second");
    let rows = registry.verdict_modules();
    assert_eq!(module_row(&rows, MODULE_ID)["auto"], AUTO);
}

fn manager_of_host(host: &mut ServiceHost) -> BinderId {
    host.check_service(MANAGER_NAME)
        .expect("lookup")
        .expect("manager")
}

#[test]
fn session_handles_keep_their_own_identity_and_callbacks() {
    let mut session = start_default();
    let callback_a = guest(61);
    let callback_b = guest(62);
    let session_a = create_session(&mut session, callback_a, "alpha");
    let session_b = create_session(&mut session, callback_b, "beta");
    assert_ne!(session_a, session_b);
    let controller_a = controller_of(session.host_mut(), session_a);
    let controller_b = controller_of(session.host_mut(), session_b);
    assert_ne!(controller_a, controller_b);

    for (controller, tag) in [(controller_a, "alpha"), (controller_b, "beta")] {
        let mut reply = transact(
            session.host_mut(),
            controller,
            6,
            token(CONTROLLER_DESCRIPTOR),
        );
        assert_eq!(
            reply.read_string16().expect("tag").as_deref(),
            Some(tag)
        );
    }

    let state = session
        .control(MODULE_ID, "sessions", &json!({}))
        .expect("sessions");
    let sessions = state["sessions"].as_array().expect("sessions");
    assert_eq!(sessions[0]["tag"], "alpha");
    assert_eq!(sessions[1]["tag"], "beta");
    assert_eq!(sessions[0]["id"], 1);
    assert_eq!(sessions[1]["id"], 2);

    // Destroying one session releases only its callback and leaves the other
    // session live and addressable by tag.
    transact(
        session.host_mut(),
        session_a,
        8,
        token(SESSION_DESCRIPTOR),
    );
    assert_eq!(session.host().held_refs(callback_a), 0);
    assert_eq!(session.host().held_refs(callback_b), 1);
    assert_eq!(
        session.host_mut().take_released_binders(),
        vec![callback_a]
    );
    // Beta's callback still receives an agent command.
    session
        .control(MODULE_ID, "play", &json!({"session": "beta"}))
        .expect("play beta");
    let deliveries = session.host_mut().take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, callback_b);
}

#[test]
fn destroy_and_detach_release_their_held_callback_references() {
    let mut first = start_default();
    let callback = guest(71);
    let manager = manager_of(&mut first);
    let created = create_session_on(first.host_mut(), manager, callback, "release");
    assert_eq!(first.host().held_refs(callback), 1);
    transact(first.host_mut(), created, 8, token(SESSION_DESCRIPTOR));
    assert_eq!(first.host().held_refs(callback), 0);
    assert_eq!(
        first.host_mut().take_released_binders(),
        vec![callback]
    );

    let mut second = start_default();
    let callback2 = guest(72);
    let manager2 = manager_of(&mut second);
    let _ = create_session_on(second.host_mut(), manager2, callback2, "detach");
    assert_eq!(second.host().held_refs(callback2), 1);
    second.detach_live(MODULE_ID).expect("detach");
    assert_eq!(second.host().held_refs(callback2), 0);
    assert_eq!(
        second.host_mut().take_released_binders(),
        vec![callback2]
    );
}

#[test]
fn destroy_and_detach_release_their_held_launch_pending_intent_references() {
    let mut first = start_default();
    let manager = manager_of(&mut first);
    let created = create_session_on(first.host_mut(), manager, guest(73), "destroy-launch");
    let pending = guest(93);
    let mut data = token(SESSION_DESCRIPTOR);
    data.write_int32(1);
    data.write_strong_binder(pending);
    transact(first.host_mut(), created, 7, data);
    assert_eq!(first.host().held_refs(pending), 1);
    transact(first.host_mut(), created, 8, token(SESSION_DESCRIPTOR));
    assert_eq!(first.host().held_refs(pending), 0);
    assert!(first.host_mut().take_released_binders().contains(&pending));

    let mut second = start_default();
    let manager2 = manager_of(&mut second);
    let created2 = create_session_on(second.host_mut(), manager2, guest(74), "detach-launch");
    let pending2 = guest(94);
    let mut data = token(SESSION_DESCRIPTOR);
    data.write_int32(1);
    data.write_strong_binder(pending2);
    transact(second.host_mut(), created2, 7, data);
    assert_eq!(second.host().held_refs(pending2), 1);
    second.detach_live(MODULE_ID).expect("detach");
    assert_eq!(second.host().held_refs(pending2), 0);
    assert!(second.host_mut().take_released_binders().contains(&pending2));
}

#[test]
fn failed_first_use_rolls_back_partial_state_and_keeps_structured_error() {
    set_process_identity(1000, PID);
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::new();
    registry
        .add(Box::new(FailingMediaSession {
            attempts: Arc::clone(&attempts),
        }))
        .expect("test module is valid");
    registry.install_tombstones(&mut host);
    let manager = manager_of_host(&mut host);
    let router = host
        .check_service(ROUTER_NAME)
        .expect("lookup")
        .expect("router");
    let dynamic_before = host.dynamic_objects();
    assert!(host.has_first_use_hook(manager));

    let error = transact_err(&mut host, manager, 1, create_request(guest(81), "boom"));
    assert!(
        matches!(
            error,
            ServiceError::ModuleRejected { module: MODULE_ID, ref detail }
                if detail == "first-use attach refused for rollback test"
        ),
        "structured attach error must be preserved: {error:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(host.dynamic_objects(), dynamic_before, "partial nodes rolled back");
    assert!(host.check_service("media_failure_leak").unwrap().is_none());
    assert_eq!(manager_of_host(&mut host), manager);
    assert_eq!(
        host.check_service(ROUTER_NAME).unwrap(),
        Some(router),
        "router binder handle is restored"
    );
    assert_eq!(host.descriptor_of(manager), Some(MANAGER_DESCRIPTOR));
    assert!(!host.has_first_use_hook(manager), "one attempt only");
    assert_eq!(registry.profile(MODULE_ID), Some(Profile::Off));
    let rows = registry.verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["profile"], "off");
    assert_eq!(row["state"], "off");
    assert_eq!(row["auto"], AUTO, "the refused first-use attempt is still labelled");
    let status = registry.status_json();
    assert_eq!(status_module(&status, MODULE_ID)["auto"], AUTO);

    // The restored tombstone answers subsequent traffic with the structured
    // module-unavailable error; the failed attach is never retried.
    let error = transact_err(&mut host, manager, 1, create_request(guest(82), "again"));
    assert!(
        matches!(
            error,
            ServiceError::ModuleUnavailable { module: MODULE_ID, ref service, .. }
                if service == MANAGER_NAME
        ),
        "{error:?}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    let error = transact_err(&mut host, router, 1, token(ROUTER_DESCRIPTOR));
    assert!(
        matches!(error, ServiceError::ModuleUnavailable { module: MODULE_ID, .. }),
        "{error:?}"
    );
}

#[test]
fn explicit_off_twin_stays_unsupported_with_no_hook_or_attach() {
    let mut session = SessionModules::new();
    session
        .attach(&[ModuleSpec::new(MODULE_ID, Profile::Off)])
        .expect("explicit off attaches");
    let manager = manager_of(&mut session);
    let router = router_of(&mut session);
    let dynamic_before = session.host().dynamic_objects();
    assert!(!session.host().has_first_use_hook(manager));
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(!session
        .registry()
        .attached()
        .iter()
        .any(|(id, _)| *id == MODULE_ID));

    let error = transact_err(
        session.host_mut(),
        manager,
        1,
        create_request(guest(91), "off"),
    );
    assert!(
        matches!(
            error,
            ServiceError::ModuleUnavailable { module: MODULE_ID, ref service, .. }
                if service == MANAGER_NAME
        ),
        "explicit off must keep the tombstone answer: {error:?}"
    );
    assert_eq!(session.host().dynamic_objects(), dynamic_before);
    assert_eq!(manager_of(&mut session), manager);
    assert_eq!(router_of(&mut session), router);
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    let rows = session.registry().verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["profile"], "off");
    assert_eq!(row["state"], "off");
    assert!(row["auto"].is_null());
    let error = session
        .control(MODULE_ID, "sessions", &json!({}))
        .expect_err("off module refuses control");
    assert!(error.to_string().contains("module is off"), "{error}");
}

#[test]
fn unrelated_and_malformed_transactions_keep_the_hook_off() {
    let mut session = start_default();
    let manager = manager_of(&mut session);
    let dynamic_before = session.host().dynamic_objects();
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(session.host().has_first_use_hook(manager));

    let assert_rejected = |session: &mut SessionModules, code: u32, data: Parcel| {
        let err = transact_err(session.host_mut(), manager, code, data);
        assert!(
            matches!(
                err,
                ServiceError::ModuleUnavailable { module: MODULE_ID, .. }
            ),
            "code {code}: {err:?}"
        );
        assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
        assert!(session.host().has_first_use_hook(manager));
        assert_eq!(session.host().dynamic_objects(), dynamic_before);
        let rows = session.registry().verdict_modules();
        assert!(module_row(&rows, MODULE_ID)["auto"].is_null());
    };

    // Unrelated manager method (isGlobalPriorityActive, code 16).
    assert_rejected(&mut session, 16, token(MANAGER_DESCRIPTOR));

    // Code 1 with only the interface token (the conformance kit's probe).
    assert_rejected(&mut session, 1, token(MANAGER_DESCRIPTOR));

    // Code 1 carrying the wrong interface token.
    let mut wrong_token = {
        let mut data = token(ROUTER_DESCRIPTOR);
        data.write_string16("dev.acos.fixtures.mediaprobe").unwrap();
        data.write_strong_binder(guest(101));
        data.write_string16("wrong").unwrap();
        data.write_int32(0);
        data.write_int32(0);
        data
    };
    wrong_token.set_data_position(0);
    assert_rejected(&mut session, 1, wrong_token);

    // Code 1 with a null callback binder.
    let mut null_callback = token(MANAGER_DESCRIPTOR);
    null_callback
        .write_string16("dev.acos.fixtures.mediaprobe")
        .unwrap();
    null_callback.write_strong_binder_opt(None);
    null_callback.write_string16("null-callback").unwrap();
    null_callback.write_int32(0);
    null_callback.write_int32(0);
    assert_rejected(&mut session, 1, null_callback);

    // Code 1 truncated before sessionInfo/userId.
    let mut truncated = token(MANAGER_DESCRIPTOR);
    truncated
        .write_string16("dev.acos.fixtures.mediaprobe")
        .unwrap();
    truncated.write_strong_binder(guest(102));
    truncated.write_string16("truncated").unwrap();
    assert_rejected(&mut session, 1, truncated);

    // Code 1 with an unknown Bundle presence marker.
    let mut bad_marker = token(MANAGER_DESCRIPTOR);
    bad_marker
        .write_string16("dev.acos.fixtures.mediaprobe")
        .unwrap();
    bad_marker.write_strong_binder(guest(103));
    bad_marker.write_string16("bad-marker").unwrap();
    bad_marker.write_int32(2);
    bad_marker.write_int32(0);
    assert_rejected(&mut session, 1, bad_marker);

    // Code 1 claiming a Bundle with a bad magic/body.
    let mut bad_bundle = token(MANAGER_DESCRIPTOR);
    bad_bundle
        .write_string16("dev.acos.fixtures.mediaprobe")
        .unwrap();
    bad_bundle.write_strong_binder(guest(104));
    bad_bundle.write_string16("bad-bundle").unwrap();
    bad_bundle.write_int32(1);
    bad_bundle.write_int32(16);
    bad_bundle.write_int32(0xdead_beefu32 as i32);
    bad_bundle.write_int32(0);
    assert_rejected(&mut session, 1, bad_bundle);

    // Code 1 with a valid body and extra trailing bytes.
    let mut trailing = create_request(guest(105), "trailing");
    trailing.write_int32(99);
    assert_rejected(&mut session, 1, trailing);

    // The hook survived every rejected transaction and still attaches on the
    // first valid createSession.
    let created = create_session(&mut session, guest(106), "valid-after-rejects");
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Scripted));
    assert_eq!(
        session.host().descriptor_of(created),
        Some(SESSION_DESCRIPTOR)
    );
    let rows = session.registry().verdict_modules();
    assert_eq!(module_row(&rows, MODULE_ID)["auto"], AUTO);
}

#[test]
fn unused_session_has_no_media_session_state_or_work() {
    let mut session = start_default();
    let manager = manager_of(&mut session);
    let dynamic_before = session.host().dynamic_objects();
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    let report = report_of(session.registry(), MODULE_ID);
    assert!(!report.attached);
    assert_eq!(report.profile, None);
    assert!(report.details.is_none(), "no work while off");
    assert!(report
        .reason
        .as_deref()
        .unwrap_or_default()
        .contains("module is off"));
    let rows = session.registry().verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["state"], "off");
    assert!(row["auto"].is_null());
    let status = session.registry().status_json();
    let status_row = status_module(&status, MODULE_ID);
    assert_eq!(status_row["attached"], false);
    assert!(status_row.get("auto").is_none());
    assert!(!session
        .registry()
        .attached()
        .iter()
        .any(|(id, _)| *id == MODULE_ID));

    // Looking the handle up and transacting on an unrelated call only keeps
    // the tombstone + hook; nothing is allocated for the module.
    assert!(session.host().has_first_use_hook(manager));
    let error = transact_err(
        session.host_mut(),
        manager,
        16,
        token(MANAGER_DESCRIPTOR),
    );
    assert!(matches!(error, ServiceError::ModuleUnavailable { .. }));
    // Volume-key dispatch through the off tombstone is a void success so the
    // framework key event does not throw; it does not auto-attach.
    for code in [7u32, 8, 9] {
        let reply = transact(session.host_mut(), manager, code, token(MANAGER_DESCRIPTOR));
        assert_eq!(reply.data_position(), reply.data_size(), "code {code}");
    }
    assert_eq!(session.host().dynamic_objects(), dynamic_before);
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(session.host().has_first_use_hook(manager));
}

#[test]
fn manual_profiles_are_preserved_and_suppress_first_use_auto() {
    // Explicit launch profile `stub`: no auto label, stub only records.
    let mut stub_session = SessionModules::new();
    stub_session
        .attach(&[ModuleSpec::new(MODULE_ID, Profile::Stub)])
        .expect("stub attaches");
    bind_session_identity(&mut stub_session);
    let manager = manager_of(&mut stub_session);
    assert!(!stub_session.host().has_first_use_hook(manager));
    let created = create_session(&mut stub_session, guest(111), "stub");
    assert_eq!(stub_session.registry().profile(MODULE_ID), Some(Profile::Stub));
    let rows = stub_session.registry().verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["profile"], "stub");
    assert_eq!(row["fidelity"], "stub");
    assert!(row["auto"].is_null());
    let error = stub_session
        .control(MODULE_ID, "play", &json!({}))
        .expect_err("stub does not drive");
    assert!(error.to_string().contains("scripted"), "{error}");
    let state = stub_session
        .control(MODULE_ID, "sessions", &json!({}))
        .expect("stub reads");
    assert_eq!(state["sessions"][0]["tag"], "stub");
    assert_eq!(
        stub_session.host().descriptor_of(created),
        Some(SESSION_DESCRIPTOR)
    );

    // Manual hot attach on the default detached session also suppresses auto.
    let mut hot_session = start_default();
    let hot_manager = manager_of(&mut hot_session);
    assert!(hot_session.host().has_first_use_hook(hot_manager));
    hot_session
        .attach_live(MODULE_ID, Profile::Scripted, &ModuleConfig::default())
        .expect("manual scripted attach");
    assert!(!hot_session.host().has_first_use_hook(hot_manager));
    let callback = guest(112);
    let _ = create_session(&mut hot_session, callback, "hot");
    let rows = hot_session.registry().verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["profile"], "scripted");
    assert_eq!(row["state"], "attached");
    assert!(row["auto"].is_null(), "manual attach has no auto label");
    hot_session
        .control(MODULE_ID, "play", &json!({}))
        .expect("manual scripted drives");
    let deliveries = hot_session.host_mut().take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, callback);
}

#[test]
fn explicit_detach_is_respected_before_and_after_first_use() {
    let mut before = start_default();
    let manager_before = manager_of(&mut before);
    before.detach_live(MODULE_ID).expect("explicit detach before use");
    assert!(!before.host().has_first_use_hook(manager_before));
    let error = transact_err(
        before.host_mut(),
        manager_before,
        1,
        create_request(guest(121), "detached-before"),
    );
    assert!(
        matches!(error, ServiceError::ModuleUnavailable { module: MODULE_ID, .. }),
        "{error:?}"
    );
    assert_eq!(before.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(module_row(&before.registry().verdict_modules(), MODULE_ID)["auto"].is_null());

    let mut after = start_default();
    let manager_after = manager_of(&mut after);
    let router_after = router_of(&mut after);
    let created = create_session_on(after.host_mut(), manager_after, guest(122), "auto");
    after.detach_live(MODULE_ID).expect("detach after auto attach");
    assert_eq!(manager_of(&mut after), manager_after);
    assert_eq!(router_of(&mut after), router_after);
    assert_eq!(
        after.host().descriptor_of(manager_after),
        Some(MANAGER_DESCRIPTOR)
    );
    assert!(!after.host().has_first_use_hook(manager_after));
    assert_eq!(after.registry().profile(MODULE_ID), Some(Profile::Off));
    let rows = after.registry().verdict_modules();
    let row = module_row(&rows, MODULE_ID);
    assert_eq!(row["state"], "off");
    assert_eq!(row["profile"], "off");
    assert!(row["auto"].is_null(), "detach clears the auto label");
    let error = transact_err(
        after.host_mut(),
        manager_after,
        1,
        create_request(guest(123), "detached-after"),
    );
    assert!(
        matches!(error, ServiceError::ModuleUnavailable { module: MODULE_ID, .. }),
        "{error:?}"
    );
    let error = transact_err(
        after.host_mut(),
        created,
        4,
        {
            let mut data = token(SESSION_DESCRIPTOR);
            data.write_bool(true);
            data
        },
    );
    assert!(
        matches!(
            error,
            ServiceError::ModuleUnavailable { .. } | ServiceError::UnknownBinder { .. }
        ),
        "{error:?}"
    );
}

#[test]
fn concurrent_first_use_across_sessions_is_isolated() {
    let barrier = Arc::new(Barrier::new(2));
    let mut threads = Vec::new();
    for index in 0..2u64 {
        let barrier = Arc::clone(&barrier);
        threads.push(std::thread::spawn(move || {
            let mut session = start_default();
            let manager = manager_of(&mut session);
            assert!(session.host().has_first_use_hook(manager));
            barrier.wait();
            let callback = guest(200 + index);
            let tag = format!("session-{index}");
            let created = create_session_on(session.host_mut(), manager, callback, &tag);
            assert_eq!(
                session.host().descriptor_of(created),
                Some(SESSION_DESCRIPTOR)
            );
            assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Scripted));
            assert_eq!(
                module_row(&session.registry().verdict_modules(), MODULE_ID)["auto"],
                AUTO
            );
            let state = session
                .control(MODULE_ID, "sessions", &json!({}))
                .expect("sessions");
            let sessions = state["sessions"].as_array().expect("sessions");
            assert_eq!(sessions.len(), 1);
            assert_eq!(sessions[0]["tag"], tag);
            assert_eq!(session.host().held_refs(callback), 1);
        }));
    }
    for thread in threads {
        thread.join().expect("session thread");
    }

    // A separate default session is not affected by another session attaching.
    let mut a = start_default();
    let manager_a = manager_of(&mut a);
    let _ = create_session_on(a.host_mut(), manager_a, guest(301), "a");
    let mut b = start_default();
    let manager_b = manager_of(&mut b);
    assert_eq!(b.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(b.host().has_first_use_hook(manager_b));
    assert_eq!(
        module_row(&b.registry().verdict_modules(), MODULE_ID)["state"],
        "off"
    );
    a.detach_live(MODULE_ID).expect("detach a");
    assert_eq!(a.registry().profile(MODULE_ID), Some(Profile::Off));
    assert_eq!(b.registry().profile(MODULE_ID), Some(Profile::Off));
    let _ = create_session_on(b.host_mut(), manager_b, guest(302), "b");
    assert_eq!(b.registry().profile(MODULE_ID), Some(Profile::Scripted));
    let state = b
        .control(MODULE_ID, "sessions", &json!({}))
        .expect("b sessions");
    assert_eq!(state["sessions"].as_array().expect("sessions").len(), 1);
    assert_eq!(state["sessions"][0]["tag"], "b");
}

struct CountingMediaSession {
    inner: MediaSessionModule,
    attaches: Arc<AtomicUsize>,
}

impl Module for CountingMediaSession {
    fn manifest(&self) -> &'static ModuleManifest {
        self.inner.manifest()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> acos_services::Result<()> {
        self.attaches.fetch_add(1, Ordering::SeqCst);
        Module::attach(&mut self.inner, host, profile, config)
    }

    fn detach(&mut self, host: &mut ServiceHost) -> acos_services::Result<()> {
        Module::detach(&mut self.inner, host)
    }

    fn control(
        &mut self,
        host: &mut ServiceHost,
        op: &str,
        args: &JsonValue,
    ) -> acos_services::Result<JsonValue> {
        Module::control(&mut self.inner, host, op, args)
    }

    fn report(&self) -> ModuleReport {
        Module::report(&self.inner)
    }
}

static FAILING_MANIFEST: ModuleManifest = ModuleManifest {
    id: MODULE_ID,
    version: "1.0.0",
    summary: "test-only failing media.session module for first-use rollback",
    services: &[
        ServiceProvide {
            name: MANAGER_NAME,
            descriptor: MANAGER_DESCRIPTOR,
        },
        ServiceProvide {
            name: ROUTER_NAME,
            descriptor: ROUTER_DESCRIPTOR,
        },
    ],
    replaces: &[],
    features: &[],
    process_initializers: &[],
    providers: &[],
    broadcasts: &[],
    windows: &[],
    system_apps: &[],
    requires: &[],
    requires_host_tools: &[],
    profiles: &[Profile::Scripted],
    budget: Budget {
        ram_mib: 1,
        startup_ms: 5,
    },
    attach: AttachMode::Hot,
    controls: &[ControlOp {
        name: "sessions",
        args: "none",
    }],
    security: SecurityClass::InProcess,
};

struct FailingMediaSession {
    attempts: Arc<AtomicUsize>,
}

impl Module for FailingMediaSession {
    fn manifest(&self) -> &'static ModuleManifest {
        &FAILING_MANIFEST
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        _profile: Profile,
        _config: &ModuleConfig,
    ) -> acos_services::Result<()> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        // Register nodes first so a rollback must remove/restore them.
        host.register_dynamic_named(MANAGER_NAME, MANAGER_DESCRIPTOR, Box::new(FailingNode));
        host.register_dynamic_named(ROUTER_NAME, ROUTER_DESCRIPTOR, Box::new(FailingNode));
        host.register_dynamic_named(
            "media_failure_leak",
            "android.test.IFailureLeak",
            Box::new(FailingNode),
        );
        Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: "first-use attach refused for rollback test".to_string(),
        })
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> acos_services::Result<()> {
        Ok(())
    }

    fn control(
        &mut self,
        _host: &mut ServiceHost,
        op: &str,
        _args: &JsonValue,
    ) -> acos_services::Result<JsonValue> {
        Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!("test module has no control op {op:?}"),
        })
    }

    fn report(&self) -> ModuleReport {
        ModuleReport::of(&FAILING_MANIFEST, Profile::Off)
    }
}

struct FailingNode;

impl ServiceObject for FailingNode {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
        _args: &[Value],
    ) -> acos_services::Result<CallResult> {
        Err(ServiceError::Internal(format!(
            "unexpected call {interface}::{}",
            method.name
        )))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut Parcel,
        _reply: &mut Parcel,
    ) -> acos_services::Result<bool> {
        Err(ServiceError::Internal(format!(
            "unexpected raw call {interface} code {code}"
        )))
    }
}

#[test]
fn invalid_package_claims_do_not_consume_the_hook_and_authentic_caller_attaches() {
    let mut session = start_default();
    let manager = manager_of(&mut session);
    let dynamic_before = session.host().dynamic_objects();
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Off));
    assert!(session.host().has_first_use_hook(manager));

    let assert_rejected = |session: &mut SessionModules, data: Parcel, expected: i32, label: &str| {
        let err = transact_err(session.host_mut(), manager, 1, data);
        assert_eq!(err.exception_code(), expected, "{label}: {err:?}");
        assert_eq!(
            session.registry().profile(MODULE_ID),
            Some(Profile::Off),
            "{label}: module must stay off"
        );
        assert!(
            session.host().has_first_use_hook(manager),
            "{label}: the one-shot hook must stay installed"
        );
        assert_eq!(
            session.host().dynamic_objects(),
            dynamic_before,
            "{label}: no session or attach nodes may be created"
        );
        let rows = session.registry().verdict_modules();
        assert!(
            module_row(&rows, MODULE_ID)["auto"].is_null(),
            "{label}: no auto label may be recorded"
        );
    };

    // Null and empty packageName.
    assert_rejected(
        &mut session,
        create_request_package(None, guest(201), "null-pkg", 0, None),
        EX_ILLEGAL_ARGUMENT,
        "null package",
    );
    assert_rejected(
        &mut session,
        create_request_package(Some(""), guest(202), "empty-pkg", 0, None),
        EX_ILLEGAL_ARGUMENT,
        "empty package",
    );

    // Foreign package: the caller's uid is mapped only to PACKAGE.
    assert_rejected(
        &mut session,
        create_request_package(Some("dev.acos.fixtures.other"), guest(203), "foreign-pkg", 0, None),
        EX_SECURITY,
        "foreign package",
    );

    // Shared-UID ambiguity: two packages under the same uid.
    bind_packages(
        session.host_mut(),
        &[(UID, PACKAGE), (UID, "dev.acos.fixtures.second")],
    );
    assert_rejected(
        &mut session,
        create_request_package(Some(PACKAGE), guest(204), "ambiguous-own", 0, None),
        EX_SECURITY,
        "ambiguous shared uid (own claim)",
    );
    assert_rejected(
        &mut session,
        create_request_package(
            Some("dev.acos.fixtures.second"),
            guest(205),
            "ambiguous-peer",
            0,
            None,
        ),
        EX_SECURITY,
        "ambiguous shared uid (peer claim)",
    );

    // Unauthenticated pid also fails without consuming the hook.
    set_process_identity(UID, 0);
    assert_rejected(
        &mut session,
        create_request_package(Some(PACKAGE), guest(206), "no-pid", 0, None),
        EX_SECURITY,
        "no pid",
    );
    set_process_identity(UID, PID);

    // Restore the single authenticated mapping: the hook is still live and the
    // next authentic caller triggers first-use activation cleanly.
    bind_packages(session.host_mut(), &[(UID, PACKAGE)]);
    let callback = guest(207);
    let created = create_session_on(session.host_mut(), manager, callback, "authentic");
    assert_eq!(session.host().descriptor_of(created), Some(SESSION_DESCRIPTOR));
    assert_eq!(session.registry().profile(MODULE_ID), Some(Profile::Scripted));
    assert!(!session.host().has_first_use_hook(manager));
    assert_eq!(module_row(&session.registry().verdict_modules(), MODULE_ID)["auto"], AUTO);
    let state = session
        .control(MODULE_ID, "sessions", &json!({}))
        .expect("sessions");
    let sessions = state["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1, "exactly the authentic request created a session");
    assert_eq!(sessions[0]["tag"], "authentic");
    assert_eq!(sessions[0]["package"], PACKAGE);
    assert_eq!(session.host().held_refs(callback), 1);
}
