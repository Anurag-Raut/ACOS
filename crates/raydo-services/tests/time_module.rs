use raydo_services::ams::{Extra, IntentFacts};
use raydo_services::host::{GuestCommand, ServiceHost};
use raydo_services::module::{
    ModuleConfig, ModuleRegistry, ModuleSpec, Profile, SessionModules,
};
use raydo_services::modules::time::{
    ABORT_TIME_OP, ACTION_TIME_CHANGED, ACTION_TIMEZONE_CHANGED, COMMIT_TIME_OP, EXTRA_TIME_ZONE,
    MODULE_ID,
};
use raydo_services::parcelable;
use raydo_services::provider::Namespace;
use raydo_services::ServiceError;
use serde_json::{json, Value};

fn session_with_time() -> SessionModules {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    session
        .attach_live(MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("attach system.time");
    session
}

fn register_receivers(session: &mut SessionModules) -> u64 {
    let receiver = 0x7e51;
    let atms = session.host().atms().expect("session atms");
    atms.lock().unwrap().ams.register_receiver(
        receiver,
        "dev.raydo.test",
        vec![
            ACTION_TIMEZONE_CHANGED.to_string(),
            ACTION_TIME_CHANGED.to_string(),
        ],
        vec![],
        0x4,
    );
    receiver
}

fn intent_of(delivery: &raydo_services::PendingDelivery) -> IntentFacts {
    assert_eq!(delivery.interface, "android.content.IIntentReceiver");
    let mut parcel = delivery.data.clone();
    parcel.set_data_position(0);
    parcel
        .enforce_interface("android.content.IIntentReceiver")
        .expect("token");
    assert_eq!(parcel.read_int32().expect("intent marker"), 1);
    let payload = parcelable::read_payload("android.content.Intent", &mut parcel)
        .expect("intent");
    IntentFacts::from_parcelable(&payload)
}

#[test]
fn time_module_is_off_by_default_and_validates_attach() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let err = session
        .control(MODULE_ID, "status", &Value::Null)
        .expect_err("off module refuses controls");
    assert_eq!(err.code(), "SERVICE_MODULE_REJECTED");
    assert!(matches!(err, ServiceError::ModuleRejected { .. }));

    let err = session
        .attach_live(MODULE_ID, Profile::Scripted, &ModuleConfig::default())
        .expect_err("only real profile is implemented");
    assert_eq!(err.code(), "SERVICE_MODULE_REJECTED");
    let err = session
        .attach_live(
            MODULE_ID,
            Profile::Real,
            &ModuleConfig::from_json(MODULE_ID, &json!({"tz": "Asia/Tokyo"}))
                .expect("config json"),
        )
        .expect_err("config is rejected");
    assert_eq!(err.code(), "SERVICE_MODULE_REJECTED");

    session
        .attach_live(MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("attach real");
    assert!(session.host().pending_guest_commands().is_empty());
    let status = session.control(MODULE_ID, "status", &json!({})).expect("status");
    assert_eq!(
        status,
        json!({
            "module": MODULE_ID,
            "profile": "real",
            "timezone": null,
            "offset_ms": 0,
            "pending": null,
        })
    );
    let err = session
        .control(MODULE_ID, "status", &json!({"unexpected": true}))
        .expect_err("status takes no arguments");
    assert_eq!(err.code(), "SERVICE_MODULE_REJECTED");
    let err = session
        .control(MODULE_ID, "unknown_op", &Value::Null)
        .expect_err("unknown control op");
    assert_eq!(err.code(), "SERVICE_MODULE_REJECTED");
}

#[test]
fn timezone_pending_commit_sets_property_state_settings_and_broadcast() {
    let mut session = session_with_time();
    let receiver = register_receivers(&mut session);

    let pending = session
        .control(MODULE_ID, "set_timezone", &json!({"tz": "Asia/Tokyo"}))
        .expect("set_timezone");
    assert_eq!(
        pending,
        json!({
            "pending": true,
            "op": "set_timezone",
            "tz": "Asia/Tokyo",
            "timezone": null,
            "offset_ms": 0,
        })
    );
    let commands = session.host_mut().drain_guest_commands();
    assert_eq!(
        commands,
        vec![GuestCommand::SetTimezone {
            process: 0,
            tz: "Asia/Tokyo".to_string(),
        }]
    );
    assert!(commands[0].is_time());
    assert_eq!(commands[0].control_line(), "TIMEZONE Asia/Tokyo");
    assert_eq!(commands[0].process(), 0);

    let before = session
        .control(MODULE_ID, "status", &Value::Null)
        .expect("status");
    assert_eq!(before["timezone"], Value::Null);
    assert_eq!(
        before["pending"],
        json!({"op": "set_timezone", "tz": "Asia/Tokyo"})
    );

    let err = session
        .control(MODULE_ID, "set_time", &json!({"offset_ms": 1000}))
        .expect_err("second pending control");
    assert_eq!(err.code(), "SERVICE_ILLEGAL_STATE");
    assert!(matches!(err, ServiceError::IllegalState { .. }));

    let committed = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect("commit timezone");
    assert_eq!(
        committed,
        json!({
            "timezone": "Asia/Tokyo",
            "offset_ms": 0,
            "auto_time_zone": 0,
            "broadcasts_dispatched": [ACTION_TIMEZONE_CHANGED],
            "matched_receivers": 1,
        })
    );
    let settings = session.host().settings().expect("settings state");
    assert_eq!(
        settings.lock().unwrap().get(Namespace::Global, "auto_time_zone"),
        Some("0".to_string())
    );
    assert!(session.host().pending_guest_commands().is_empty());

    let deliveries = session.host_mut().take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target.0, receiver);
    assert_eq!(deliveries[0].method, "performReceive");
    let intent = intent_of(&deliveries[0]);
    assert_eq!(intent.action.as_deref(), Some(ACTION_TIMEZONE_CHANGED));
    assert_eq!(
        intent.extras.get(EXTRA_TIME_ZONE),
        Some(&Extra::String("Asia/Tokyo".to_string()))
    );

    let status = session
        .control(MODULE_ID, "status", &Value::Null)
        .expect("status");
    assert_eq!(
        status,
        json!({
            "module": MODULE_ID,
            "profile": "real",
            "timezone": "Asia/Tokyo",
            "offset_ms": 0,
            "pending": null,
        })
    );
    let err = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect_err("nothing pending");
    assert_eq!(err.code(), "SERVICE_ILLEGAL_STATE");
}

#[test]
fn set_time_pending_commit_sets_offset_settings_and_broadcast() {
    let mut session = session_with_time();
    let receiver = register_receivers(&mut session);

    let pending = session
        .control(MODULE_ID, "set_time", &json!({"offset_ms": 3_600_000}))
        .expect("set_time offset");
    assert_eq!(
        pending,
        json!({
            "pending": true,
            "op": "set_time",
            "offset_ms": 3_600_000,
            "timezone": null,
        })
    );
    let commands = session.host_mut().drain_guest_commands();
    assert_eq!(
        commands,
        vec![GuestCommand::SetTime {
            process: 0,
            offset_ms: 3_600_000,
        }]
    );
    assert_eq!(commands[0].control_line(), "TIME 3600000");
    assert!(commands[0].is_time());

    let clock_offset = std::sync::Arc::clone(session.host().guest_clock_offset_ms());
    let clock_offset = || clock_offset.load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(clock_offset(), 0, "a pending control shifts nothing");

    let committed = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect("commit time");
    assert_eq!(clock_offset(), 3_600_000, "host services follow the guest");
    assert_eq!(
        committed,
        json!({
            "timezone": null,
            "offset_ms": 3_600_000,
            "auto_time": 0,
            "broadcasts_dispatched": [ACTION_TIME_CHANGED],
            "matched_receivers": 1,
        })
    );
    let settings = session.host().settings().expect("settings state");
    assert_eq!(
        settings.lock().unwrap().get(Namespace::Global, "auto_time"),
        Some("0".to_string())
    );
    let deliveries = session.host_mut().take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target.0, receiver);
    let intent = intent_of(&deliveries[0]);
    assert_eq!(intent.action.as_deref(), Some(ACTION_TIME_CHANGED));
    assert!(intent.extras.is_empty());

    let timestamp = 2_065_523_696_000i64;
    let pending = session
        .control(
            MODULE_ID,
            "set_time",
            &json!({"timestamp_ms": timestamp}),
        )
        .expect("set_time timestamp");
    let offset = pending["offset_ms"].as_i64().expect("offset");
    let committed = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect("commit timestamp");
    assert_eq!(committed["offset_ms"], offset);
    assert_eq!(committed["timezone"], Value::Null);
    assert_eq!(clock_offset(), offset);

    // The guest keeps its shifted clock across a detach, so the host does too.
    session.detach_live(MODULE_ID).expect("detach");
    assert_eq!(clock_offset(), offset);
}

#[test]
fn abort_and_detach_clear_pending_without_touching_applied_state() {
    let mut session = session_with_time();
    let _ = register_receivers(&mut session);
    session
        .control(MODULE_ID, "set_timezone", &json!({"tz": "Europe/Paris"}))
        .expect("set timezone");
    let _ = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect("commit timezone");
    session
        .control(MODULE_ID, "set_time", &json!({"offset_ms": -3_600_000}))
        .expect("set time");
    let _ = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect("commit time");
    let _ = session.host_mut().take_deliveries();
    let settings_before = {
        let settings = session.host().settings().expect("settings");
        let settings = settings.lock().unwrap();
        (
            settings.get(Namespace::Global, "auto_time_zone"),
            settings.get(Namespace::Global, "auto_time"),
        )
    };

    session
        .control(MODULE_ID, "set_time", &json!({"offset_ms": 1234}))
        .expect("pending set_time");
    let _ = session.host_mut().drain_guest_commands();
    let aborted = session
        .control(MODULE_ID, ABORT_TIME_OP, &Value::Null)
        .expect("abort");
    assert_eq!(
        aborted,
        json!({
            "aborted": true,
            "timezone": "Europe/Paris",
            "offset_ms": -3_600_000,
        })
    );
    assert!(session.host_mut().take_deliveries().is_empty());
    let settings_after = {
        let settings = session.host().settings().expect("settings");
        let settings = settings.lock().unwrap();
        (
            settings.get(Namespace::Global, "auto_time_zone"),
            settings.get(Namespace::Global, "auto_time"),
        )
    };
    assert_eq!(settings_before, settings_after);
    let again = session
        .control(MODULE_ID, ABORT_TIME_OP, &Value::Null)
        .expect("abort when idle");
    assert_eq!(again["aborted"], false);

    session
        .control(MODULE_ID, "set_timezone", &json!({"tz": "Asia/Tokyo"}))
        .expect("pending timezone");
    session
        .detach_live(MODULE_ID)
        .expect("detach clears pending");
    let err = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect_err("detached");
    assert_eq!(err.code(), "SERVICE_MODULE_REJECTED");
    let reports = session.registry().reports();
    let report = reports
        .iter()
        .find(|report| report.id == MODULE_ID)
        .expect("time report");
    assert!(!report.attached);
    assert!(report.details.is_none());

    session
        .attach_live(MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("reattach");
    let status = session
        .control(MODULE_ID, "status", &Value::Null)
        .expect("status");
    assert_eq!(status["timezone"], "Europe/Paris");
    assert_eq!(status["offset_ms"], -3_600_000);
    assert_eq!(status["pending"], Value::Null);
    let err = session
        .control(MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect_err("detach dropped pending");
    assert_eq!(err.code(), "SERVICE_ILLEGAL_STATE");
}

#[test]
fn time_control_arguments_are_strictly_validated() {
    let mut session = session_with_time();
    for (op, args) in [
        ("set_timezone", Value::Null),
        ("set_timezone", json!({})),
        ("set_timezone", json!({"tz": 5})),
        ("set_timezone", json!({"tz": ""})),
        ("set_timezone", json!({"tz": "Asia Tokyo"})),
        ("set_timezone", json!({"tz": "Asia/Tokyo", "extra": true})),
        ("set_timezone", json!({"tz": "A".repeat(65)})),
        ("set_time", Value::Null),
        ("set_time", json!({})),
        ("set_time", json!({"offset_ms": 1, "timestamp_ms": 2})),
        ("set_time", json!({"offset_ms": "1"})),
        ("set_time", json!({"offset_ms": 1.5})),
        ("set_time", json!({"timestamp_ms": 1.5})),
        ("set_time", json!({"timestamp_ms": 1, "extra": 2})),
        ("set_time", json!({"offset_ms": i64::MAX})),
        ("set_time", json!({"timestamp_ms": i64::MIN})),
    ] {
        let err = session
            .control(MODULE_ID, op, &args)
            .expect_err("invalid arguments must be rejected");
        assert_eq!(err.code(), "SERVICE_MODULE_REJECTED", "{op} {args}");
        let status = session
            .control(MODULE_ID, "status", &Value::Null)
            .expect("status");
        assert_eq!(status["pending"], Value::Null, "{op} {args}");
        assert!(session.host().pending_guest_commands().is_empty());
    }
}

#[test]
fn commit_without_settings_state_is_an_honest_illegal_state() {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
        .expect("attach without core");
    assert!(host.settings().is_none());
    registry
        .control(&mut host, MODULE_ID, "set_timezone", &json!({"tz": "UTC"}))
        .expect("queue");
    let err = registry
        .control(&mut host, MODULE_ID, COMMIT_TIME_OP, &Value::Null)
        .expect_err("commit needs settings");
    assert_eq!(err.code(), "SERVICE_ILLEGAL_STATE");
    let status = registry
        .control(&mut host, MODULE_ID, "status", &Value::Null)
        .expect("status");
    assert_eq!(status["timezone"], Value::Null);
    assert_eq!(
        status["pending"],
        json!({"op": "set_timezone", "tz": "UTC"})
    );
}

#[test]
fn module_spec_parses_system_time() {
    let spec = ModuleSpec::parse("system.time:real").expect("spec");
    assert_eq!(spec.id, MODULE_ID);
    assert_eq!(spec.profile, Profile::Real);
}
