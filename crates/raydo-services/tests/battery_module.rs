use raydo_parcel::{BinderId, Parcel};
use raydo_services::ams::{Extra, IntentFacts, ReceiverFilter};
use raydo_services::module::{ModuleConfig, ModuleRegistry, Profile, SessionModules};
use raydo_services::modules::battery::{
    next_battery_level_low, should_send_battery_low, ACTION_BATTERY_CHANGED, ACTION_BATTERY_LOW,
    ACTION_BATTERY_OKAY, ACTION_DEVICE_STORAGE_LOW, ACTION_DEVICE_STORAGE_OK,
    ACTION_POWER_CONNECTED, ACTION_POWER_DISCONNECTED, BATTERY_HEALTH_GOOD,
    BATTERY_LOW_CLOSE_WARNING_BUMP, BATTERY_LOW_CLOSE_WARNING_LEVEL, BATTERY_LOW_WARNING_LEVEL,
    BATTERY_PLUGGED_AC, BATTERY_PLUGGED_NONE, BATTERY_PROPERTIES_DESCRIPTOR,
    BATTERY_PROPERTIES_SERVICE, BATTERY_PROPERTY_CAPACITY, BATTERY_PROPERTY_CHARGE_COUNTER,
    BATTERY_PROPERTY_CURRENT_NOW, BATTERY_PROPERTY_STATUS, BATTERY_STATS_DESCRIPTOR,
    BATTERY_STATS_SERVICE, BATTERY_STATUS_CHARGING, BATTERY_STATUS_DISCHARGING,
    BATTERY_STATUS_FULL, BATTERY_STATUS_UNKNOWN, EXTRA_BATTERY_LOW, EXTRA_CHARGE_COUNTER,
    EXTRA_CHARGING_STATUS, EXTRA_CYCLE_COUNT, EXTRA_HEALTH, EXTRA_INVALID_CHARGER, EXTRA_LEVEL,
    EXTRA_MAX_CHARGING_CURRENT, EXTRA_MAX_CHARGING_VOLTAGE, EXTRA_PLUGGED, EXTRA_PRESENT,
    EXTRA_SCALE, EXTRA_STATUS, EXTRA_TEMPERATURE, EXTRA_VOLTAGE, MODULE_ID,
};

const STOCK_ZERO_EXTRAS: [&str; 6] = [
    EXTRA_INVALID_CHARGER,
    EXTRA_MAX_CHARGING_CURRENT,
    EXTRA_MAX_CHARGING_VOLTAGE,
    EXTRA_CHARGE_COUNTER,
    EXTRA_CYCLE_COUNT,
    EXTRA_CHARGING_STATUS,
];
use raydo_services::parcelable::read_payload;
use raydo_services::{ServiceError, ServiceHost};
use serde_json::json;

const IACTIVITY_MANAGER: &str = "android.app.IActivityManager";
const GUEST: u64 = raydo_services::host::GUEST_BINDER_TAG;

fn register_receiver_parcel(receiver: Option<BinderId>, actions: &[&str]) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(IACTIVITY_MANAGER).expect("token");
    data.write_strong_binder_opt(Some(BinderId(GUEST | 1)));
    data.write_string16("dev.raydo.test").expect("package");
    data.write_string16("").expect("featureId");
    data.write_string16("rec").expect("receiverId");
    data.write_strong_binder_opt(receiver);
    data.write_int32(1);
    data.write_int32(actions.len() as i32);
    for action in actions {
        data.write_string16(action).expect("action");
    }
    for _ in 0..5 {
        data.write_int32(0);
    }
    for _ in 0..3 {
        data.write_int32(0);
    }
    for _ in 0..6 {
        data.write_int32(0);
    }
    data.write_int32(0);
    data.write_string16("").expect("permission");
    data.write_int32(0);
    data.write_int32(0x4);
    data.set_data_position(0);
    data
}

fn call_register_receiver(
    host: &mut ServiceHost,
    receiver: Option<BinderId>,
    actions: &[&str],
) -> Option<IntentFacts> {
    let am = host
        .check_service("activity")
        .expect("lookup")
        .expect("activity");
    let mut data = register_receiver_parcel(receiver, actions);
    let mut reply = Parcel::new();
    host.transact(am, 19, &mut data, &mut reply, 0)
        .expect("registerReceiverWithFeature");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    let marker = reply.read_int32().expect("typed object marker");
    if marker == 0 {
        return None;
    }
    let parcelable = read_payload("android.content.Intent", &mut reply).expect("intent payload");
    Some(IntentFacts::from_parcelable(&parcelable))
}

fn query_battery_property(host: &mut ServiceHost, prop_id: i32) -> (i32, Option<i64>) {
    let binder = host
        .check_service(BATTERY_PROPERTIES_SERVICE)
        .expect("lookup")
        .expect("batteryproperties");
    let mut data = Parcel::new();
    data.write_interface_token(BATTERY_PROPERTIES_DESCRIPTOR)
        .expect("token");
    data.write_int32(prop_id);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, 1, &mut data, &mut reply, 0)
        .expect("getProperty");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    let status = reply.read_int32().expect("status");
    let present = reply.read_int32().expect("present");
    if present == 0 {
        (status, None)
    } else {
        (status, Some(reply.read_int64().expect("value")))
    }
}

fn query_battery_stats_is_charging(host: &mut ServiceHost) -> raydo_services::Result<bool> {
    let binder = host
        .check_service(BATTERY_STATS_SERVICE)
        .expect("lookup")
        .expect("batterystats");
    let mut data = Parcel::new();
    data.write_interface_token(BATTERY_STATS_DESCRIPTOR)
        .expect("token");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, 17, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    Ok(reply.read_bool().expect("isCharging"))
}

fn intent_from_perform_receive_delivery(delivery: &raydo_services::PendingDelivery) -> IntentFacts {
    assert_eq!(delivery.interface, "android.content.IIntentReceiver");
    let mut p = delivery.data.clone();
    p.set_data_position(0);
    p.enforce_interface("android.content.IIntentReceiver").expect("token");
    let present = p.read_int32().expect("intent marker");
    assert_eq!(present, 1);
    let parcelable = read_payload("android.content.Intent", &mut p).expect("intent");
    IntentFacts::from_parcelable(&parcelable)
}

fn sticky_word_of_perform_receive_delivery(delivery: &raydo_services::PendingDelivery) -> i32 {
    let mut p = delivery.data.clone();
    p.set_data_position(0);
    p.enforce_interface("android.content.IIntentReceiver").expect("token");
    assert_eq!(p.read_int32().expect("intent marker"), 1);
    read_payload("android.content.Intent", &mut p).expect("intent");
    p.read_int32().expect("resultCode");
    p.read_string16().expect("data");
    p.read_int32().expect("extras");
    p.read_int32().expect("ordered");
    p.read_int32().expect("sticky")
}

#[test]
fn sticky_store_replaces_by_filter_equals_matches_and_removes() {
    let mut ams = raydo_services::ams::AmsState::new();
    let filter = ReceiverFilter {
        actions: vec![ACTION_BATTERY_CHANGED.to_string()],
        ..ReceiverFilter::default()
    };
    assert!(ams.matching_sticky_broadcast(&filter).is_none());

    let mut first = IntentFacts::action(ACTION_BATTERY_CHANGED);
    first.categories = vec!["cat.a".to_string(), "cat.b".to_string()];
    first.extras.insert("level".to_string(), Extra::Int(40));
    ams.set_sticky_broadcast(first);

    let mut second = IntentFacts::action(ACTION_BATTERY_CHANGED);
    second.categories = vec!["cat.b".to_string(), "cat.a".to_string()];
    second.extras.insert("level".to_string(), Extra::Int(75));
    ams.set_sticky_broadcast(second);

    let cat_filter = ReceiverFilter {
        actions: vec![ACTION_BATTERY_CHANGED.to_string()],
        categories: vec!["cat.a".to_string(), "cat.b".to_string()],
        ..ReceiverFilter::default()
    };
    let matches = ams.matching_sticky_broadcasts(&cat_filter);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].extras.get("level"), Some(&Extra::Int(75)));

    let mut receiver_matched = 0;
    ams.register_receiver(0x42, "dev.raydo.test", vec![ACTION_BATTERY_CHANGED.to_string()], vec![], 0x4);
    let mut plain = IntentFacts::action(ACTION_BATTERY_CHANGED);
    plain.extras.insert("level".to_string(), Extra::Int(99));
    receiver_matched += ams.broadcast_to_receivers(&plain).expect("broadcast");
    assert_eq!(receiver_matched, 1);

    assert!(ams.remove_sticky_broadcast(ACTION_BATTERY_CHANGED));
    assert!(!ams.remove_sticky_broadcast(ACTION_BATTERY_CHANGED));
    assert!(ams.matching_sticky_broadcast(&cat_filter).is_none());
}

#[test]
fn off_by_default_publishes_missing_battery_sticky_intent() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let (mut host, mut registry) = session.into_parts();

    assert!(host.battery_state().is_none());
    let sticky = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("AOSP no-battery sticky ACTION_BATTERY_CHANGED when system.battery is off");
    assert_eq!(sticky.action.as_deref(), Some(ACTION_BATTERY_CHANGED));
    assert_eq!(sticky.extras.get(EXTRA_PRESENT), Some(&Extra::Bool(false)));
    assert_eq!(
        sticky.extras.get(EXTRA_STATUS),
        Some(&Extra::Int(raydo_services::modules::battery::BATTERY_STATUS_UNKNOWN))
    );
    assert_eq!(
        sticky.extras.get(EXTRA_HEALTH),
        Some(&Extra::Int(raydo_services::modules::battery::BATTERY_HEALTH_UNKNOWN))
    );
    assert_eq!(sticky.extras.get(EXTRA_LEVEL), Some(&Extra::Int(0)));
    assert_eq!(sticky.extras.get(EXTRA_SCALE), Some(&Extra::Int(100)));
    for key in STOCK_ZERO_EXTRAS {
        assert_eq!(
            sticky.extras.get(key),
            Some(&Extra::Int(0)),
            "stock BatteryService always puts {key}"
        );
    }
    assert!(
        host.receiver_registrations().is_empty(),
        "null receiver must not record a ReceiverRegistration"
    );
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_CAPACITY),
        (-22, None)
    );
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_CHARGE_COUNTER),
        (-22, None)
    );
    assert_eq!(query_battery_property(&mut host, 999), (-22, None));
    assert_eq!(query_battery_stats_is_charging(&mut host).expect("off batterystats is an off node"), false);
    let ctl_err = registry
        .control(&mut host, MODULE_ID, "status", &serde_json::Value::Null)
        .expect_err("control when off must fail");
    assert!(matches!(ctl_err, ServiceError::ModuleRejected { .. }));
}

#[test]
fn scripted_battery_publishes_sticky_intent_properties_and_transitions() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let (mut host, mut registry) = session.into_parts();

    registry
        .attach_live(&mut host, MODULE_ID, Profile::Scripted, &ModuleConfig::default())
        .expect("attach system.battery:scripted");

    assert!(host.battery_state().is_some());
    let sticky = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("sticky ACTION_BATTERY_CHANGED returned");
    assert_eq!(sticky.action.as_deref(), Some(ACTION_BATTERY_CHANGED));
    assert_eq!(
        sticky.extras.get(EXTRA_STATUS),
        Some(&Extra::Int(BATTERY_STATUS_DISCHARGING))
    );
    assert_eq!(
        sticky.extras.get(EXTRA_PLUGGED),
        Some(&Extra::Int(BATTERY_PLUGGED_NONE))
    );
    assert_eq!(sticky.extras.get(EXTRA_LEVEL), Some(&Extra::Int(80)));
    assert_eq!(sticky.extras.get(EXTRA_SCALE), Some(&Extra::Int(100)));
    assert_eq!(
        sticky.extras.get(EXTRA_BATTERY_LOW),
        Some(&Extra::Bool(false))
    );
    assert_eq!(sticky.extras.get(EXTRA_PRESENT), Some(&Extra::Bool(true)));
    assert_eq!(
        sticky.extras.get(EXTRA_HEALTH),
        Some(&Extra::Int(BATTERY_HEALTH_GOOD))
    );
    assert!(matches!(
        sticky.extras.get(EXTRA_VOLTAGE),
        Some(Extra::Int(v)) if *v > 0
    ));
    assert!(matches!(
        sticky.extras.get(EXTRA_TEMPERATURE),
        Some(Extra::Int(t)) if *t > 0
    ));
    for key in STOCK_ZERO_EXTRAS {
        assert_eq!(
            sticky.extras.get(key),
            Some(&Extra::Int(0)),
            "stock BatteryService always puts {key}"
        );
    }
    assert!(
        host.receiver_registrations().is_empty(),
        "registerReceiver(null, ...) must not add a registration"
    );

    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_CAPACITY),
        (0, Some(80))
    );
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_STATUS),
        (0, Some(i64::from(BATTERY_STATUS_DISCHARGING)))
    );
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_CHARGE_COUNTER),
        (0, Some(80 * 40_000))
    );
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_CURRENT_NOW),
        (0, Some(-500_000))
    );
    assert_eq!(query_battery_property(&mut host, 999), (-22, None));
    assert!(!query_battery_stats_is_charging(&mut host).expect("isCharging"));

    let receiver = BinderId(GUEST | 0x201);
    let sticky_for_real = call_register_receiver(
        &mut host,
        Some(receiver),
        &[
            ACTION_BATTERY_CHANGED,
            ACTION_POWER_CONNECTED,
            ACTION_POWER_DISCONNECTED,
            ACTION_BATTERY_LOW,
            ACTION_BATTERY_OKAY,
            ACTION_DEVICE_STORAGE_LOW,
            ACTION_DEVICE_STORAGE_OK,
        ],
    )
    .expect("sticky returned for real receiver too");
    assert_eq!(sticky_for_real.extras.get(EXTRA_LEVEL), Some(&Extra::Int(80)));
    let initial_deliveries = host.take_deliveries();
    assert_eq!(
        initial_deliveries.len(),
        1,
        "non-null receiver gets initial sticky performReceive"
    );
    assert_eq!(
        intent_from_perform_receive_delivery(&initial_deliveries[0])
            .action
            .as_deref(),
        Some(ACTION_BATTERY_CHANGED)
    );
    assert_eq!(sticky_word_of_perform_receive_delivery(&initial_deliveries[0]), 1);

    let set_charging = registry
        .control(
            &mut host,
            MODULE_ID,
            "set",
            &json!({"charging": true, "level": 100}),
        )
        .expect("set charging=true level=100");
    assert_eq!(set_charging["charging"], true);
    assert_eq!(set_charging["level"], 100);
    assert_eq!(set_charging["status"], BATTERY_STATUS_FULL);
    assert_eq!(
        set_charging["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED, ACTION_POWER_CONNECTED])
    );
    assert!(query_battery_stats_is_charging(&mut host).expect("isCharging"));
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_CURRENT_NOW),
        (0, Some(1_500_000))
    );
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_STATUS),
        (0, Some(i64::from(BATTERY_STATUS_FULL)))
    );

    let deliveries = host.take_deliveries();
    let actions: Vec<Option<String>> = deliveries
        .iter()
        .map(|d| intent_from_perform_receive_delivery(d).action)
        .collect();
    assert_eq!(
        actions,
        vec![
            Some(ACTION_BATTERY_CHANGED.to_string()),
            Some(ACTION_POWER_CONNECTED.to_string()),
        ]
    );
    assert!(deliveries
        .iter()
        .all(|d| sticky_word_of_perform_receive_delivery(d) == 0));

    let set_low = registry
        .control(
            &mut host,
            MODULE_ID,
            "set",
            &json!({"charging": false, "level": 10, "idle": true, "storage_low": true}),
        )
        .expect("set low battery & storage");
    assert_eq!(set_low["battery_low"], true);
    assert_eq!(set_low["idle"], true);
    assert_eq!(set_low["storage_low"], true);
    assert_eq!(
        set_low["broadcasts_dispatched"],
        json!([
            ACTION_BATTERY_CHANGED,
            ACTION_POWER_DISCONNECTED,
            ACTION_BATTERY_LOW,
            ACTION_DEVICE_STORAGE_LOW
        ])
    );
    let _ = host.take_deliveries();

    let sticky_low = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("updated sticky battery intent");
    assert_eq!(
        sticky_low.extras.get(EXTRA_STATUS),
        Some(&Extra::Int(BATTERY_STATUS_DISCHARGING))
    );
    assert_eq!(
        sticky_low.extras.get(EXTRA_PLUGGED),
        Some(&Extra::Int(BATTERY_PLUGGED_NONE))
    );
    assert_eq!(sticky_low.extras.get(EXTRA_LEVEL), Some(&Extra::Int(10)));
    assert_eq!(
        sticky_low.extras.get(EXTRA_BATTERY_LOW),
        Some(&Extra::Bool(true))
    );
    let sticky_storage = call_register_receiver(&mut host, None, &[ACTION_DEVICE_STORAGE_LOW])
        .expect("sticky storage low intent");
    assert_eq!(
        sticky_storage.action.as_deref(),
        Some(ACTION_DEVICE_STORAGE_LOW)
    );

    let status = registry
        .control(&mut host, MODULE_ID, "status", &serde_json::Value::Null)
        .expect("status");
    assert_eq!(status["charging"], false);
    assert_eq!(status["level"], 10);
    assert_eq!(status["idle"], true);
    assert_eq!(status["storage_low"], true);
    assert_eq!(status["sticky_published"], true);

    let shared = host.battery_state().expect("shared BatteryState");
    {
        let guard = shared.lock().unwrap();
        assert!(!guard.charging);
        assert_eq!(guard.level, 10);
        assert!(guard.idle);
        assert!(guard.storage_low);
    }

    let reset = registry
        .control(&mut host, MODULE_ID, "reset", &json!({}))
        .expect("reset");
    assert_eq!(reset["charging"], false);
    assert_eq!(reset["level"], 80);
    assert_eq!(reset["idle"], false);
    assert_eq!(reset["storage_low"], false);
    assert_eq!(
        reset["broadcasts_dispatched"],
        json!([
            ACTION_BATTERY_CHANGED,
            ACTION_BATTERY_OKAY,
            ACTION_DEVICE_STORAGE_OK
        ])
    );
    assert!(
        call_register_receiver(&mut host, None, &[ACTION_DEVICE_STORAGE_LOW]).is_none(),
        "reset removes ACTION_DEVICE_STORAGE_LOW sticky"
    );

    let set_charging_only = registry
        .control(&mut host, MODULE_ID, "set", &json!({"charging": true}))
        .expect("set charging");
    assert_eq!(set_charging_only["status"], BATTERY_STATUS_CHARGING);
    let sticky_chg = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED]).unwrap();
    assert_eq!(
        sticky_chg.extras.get(EXTRA_PLUGGED),
        Some(&Extra::Int(BATTERY_PLUGGED_AC))
    );

    registry
        .detach_live(&mut host, MODULE_ID)
        .expect("detach system.battery");
    assert!(host.battery_state().is_none());
    let sticky_after_detach = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("detach restores AOSP no-battery sticky ACTION_BATTERY_CHANGED");
    assert_eq!(
        sticky_after_detach.extras.get(EXTRA_PRESENT),
        Some(&Extra::Bool(false))
    );
    assert_eq!(
        sticky_after_detach.extras.get(EXTRA_LEVEL),
        Some(&Extra::Int(0))
    );
    assert_eq!(
        query_battery_property(&mut host, BATTERY_PROPERTY_CAPACITY),
        (-22, None)
    );
    assert_eq!(query_battery_stats_is_charging(&mut host).expect("off batterystats off node restored"), false);
}

#[test]
fn closed_schema_rejects_unknown_args_and_invalid_ranges() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let (mut host, mut registry) = session.into_parts();

    let bad_cfg = ModuleConfig::from_json(MODULE_ID, &json!({"unknown": 1})).unwrap();
    let cfg_err = registry
        .attach_live(&mut host, MODULE_ID, Profile::Scripted, &bad_cfg)
        .expect_err("unknown config field must be rejected");
    assert!(matches!(cfg_err, ServiceError::ModuleRejected { .. }));

    for profile in [Profile::Stub, Profile::Real] {
        let err = registry
            .attach_live(&mut host, MODULE_ID, profile, &ModuleConfig::default())
            .expect_err("unsupported profile must be rejected");
        assert!(matches!(err, ServiceError::ModuleRejected { .. }));
    }

    registry
        .attach_live(&mut host, MODULE_ID, Profile::Scripted, &ModuleConfig::default())
        .expect("attach scripted");

    for (op, args) in [
        ("status", json!({"extra": true})),
        ("reset", json!({"extra": true})),
        ("set", json!("not-an-object")),
        ("set", json!({"bogus": 1})),
        ("set", json!({"level": -1})),
        ("set", json!({"level": 101})),
        ("set", json!({"level": 50.5})),
        ("set", json!({"charging": "yes"})),
        ("set", json!({"idle": 1})),
        ("set", json!({"storage_low": "no"})),
        ("unknown_op", json!({})),
    ] {
        let err = registry
            .control(&mut host, MODULE_ID, op, &args)
            .expect_err("invalid op/args must be rejected");
        assert!(
            matches!(err, ServiceError::ModuleRejected { .. }),
            "expected ModuleRejected for ({op}, {args}), got {err:?}"
        );
    }

    let mut bare_host = ServiceHost::new();
    let mut reg = ModuleRegistry::standard();
    reg.attach(&mut bare_host, "core", Profile::Real, &ModuleConfig::default())
        .unwrap();
    reg.attach(&mut bare_host, MODULE_ID, Profile::Scripted, &ModuleConfig::default())
        .unwrap();
    reg.detach(&mut bare_host, MODULE_ID).unwrap();
}

fn attach_scripted(config: serde_json::Value) -> (ServiceHost, ModuleRegistry) {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let (mut host, mut registry) = session.into_parts();
    let cfg = ModuleConfig::from_json(MODULE_ID, &config).expect("battery config");
    registry
        .attach_live(&mut host, MODULE_ID, Profile::Scripted, &cfg)
        .expect("attach system.battery:scripted");
    (host, registry)
}

fn set_battery(
    host: &mut ServiceHost,
    registry: &mut ModuleRegistry,
    args: serde_json::Value,
) -> serde_json::Value {
    registry
        .control(host, MODULE_ID, "set", &args)
        .expect("set battery state")
}

#[test]
fn aosp_low_enters_only_unplugged_and_status_known_at_warning_level() {
    assert_eq!(BATTERY_LOW_WARNING_LEVEL, 20);
    assert_eq!(BATTERY_LOW_CLOSE_WARNING_BUMP, 5);
    assert_eq!(BATTERY_LOW_CLOSE_WARNING_LEVEL, 25);

    let (mut host, mut registry) = attach_scripted(json!({}));
    let at_warning = set_battery(&mut host, &mut registry, json!({"level": 20}));
    assert_eq!(at_warning["battery_low"], true);
    assert_eq!(at_warning["sent_low"], true);
    assert_eq!(
        at_warning["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED, ACTION_BATTERY_LOW])
    );
    let sticky = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("sticky low battery intent");
    assert_eq!(
        sticky.extras.get(EXTRA_BATTERY_LOW),
        Some(&Extra::Bool(true))
    );

    let (mut plugged_host, mut plugged_registry) =
        attach_scripted(json!({"charging": true, "level": 20}));
    let plugged_status = plugged_registry
        .control(&mut plugged_host, MODULE_ID, "status", &serde_json::Value::Null)
        .expect("status");
    assert_eq!(plugged_status["battery_low"], false);
    assert_eq!(plugged_status["sent_low"], false);

    let (mut high_host, mut high_registry) = attach_scripted(json!({}));
    let above_warning = set_battery(&mut high_host, &mut high_registry, json!({"level": 21}));
    assert_eq!(above_warning["battery_low"], false);
    assert_eq!(above_warning["sent_low"], false);
    assert_eq!(
        above_warning["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED])
    );
}

#[test]
fn aosp_hysteresis_keeps_low_and_withholds_okay_until_close_level() {
    let (mut host, mut registry) = attach_scripted(json!({}));
    let low = set_battery(&mut host, &mut registry, json!({"level": 20}));
    assert_eq!(low["battery_low"], true);
    assert_eq!(low["sent_low"], true);

    let at_warning_plus_one = set_battery(&mut host, &mut registry, json!({"level": 21}));
    assert_eq!(at_warning_plus_one["battery_low"], true);
    assert_eq!(at_warning_plus_one["sent_low"], true);
    assert_eq!(
        at_warning_plus_one["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED])
    );
    let sticky = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("sticky hysteresis intent");
    assert_eq!(
        sticky.extras.get(EXTRA_BATTERY_LOW),
        Some(&Extra::Bool(true))
    );

    let still_low = set_battery(&mut host, &mut registry, json!({"level": 24}));
    assert_eq!(still_low["battery_low"], true);
    assert_eq!(
        still_low["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED])
    );

    let closed = set_battery(&mut host, &mut registry, json!({"level": 25}));
    assert_eq!(closed["battery_low"], false);
    assert_eq!(closed["sent_low"], false);
    assert_eq!(
        closed["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED, ACTION_BATTERY_OKAY])
    );
    let sticky_closed = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("sticky closed low intent");
    assert_eq!(
        sticky_closed.extras.get(EXTRA_BATTERY_LOW),
        Some(&Extra::Bool(false))
    );
}

#[test]
fn aosp_okay_at_close_level_requires_a_previous_low() {
    let (mut host, mut registry) = attach_scripted(json!({}));
    let closed_without_low = set_battery(&mut host, &mut registry, json!({"level": 25}));
    assert_eq!(closed_without_low["battery_low"], false);
    assert_eq!(closed_without_low["sent_low"], false);
    assert_eq!(
        closed_without_low["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED])
    );

    let low = set_battery(&mut host, &mut registry, json!({"level": 10}));
    assert_eq!(low["battery_low"], true);
    assert_eq!(low["sent_low"], true);
    let closed_after_low = set_battery(&mut host, &mut registry, json!({"level": 25}));
    assert_eq!(closed_after_low["battery_low"], false);
    assert_eq!(closed_after_low["sent_low"], false);
    assert_eq!(
        closed_after_low["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED, ACTION_BATTERY_OKAY])
    );
}

#[test]
fn aosp_plug_clears_low_without_okay_and_keeps_sent_low_until_close() {
    let (mut host, mut registry) = attach_scripted(json!({}));
    let low = set_battery(&mut host, &mut registry, json!({"level": 20}));
    assert_eq!(low["battery_low"], true);
    assert_eq!(low["sent_low"], true);

    let plugged = set_battery(&mut host, &mut registry, json!({"charging": true}));
    assert_eq!(plugged["charging"], true);
    assert_eq!(plugged["level"], 20);
    assert_eq!(plugged["battery_low"], false);
    assert_eq!(plugged["sent_low"], true);
    assert_eq!(
        plugged["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED, ACTION_POWER_CONNECTED])
    );
    let sticky_plugged = call_register_receiver(&mut host, None, &[ACTION_BATTERY_CHANGED])
        .expect("sticky plugged intent");
    assert_eq!(
        sticky_plugged.extras.get(EXTRA_BATTERY_LOW),
        Some(&Extra::Bool(true))
    );

    let still_charging = set_battery(&mut host, &mut registry, json!({"level": 24}));
    assert_eq!(still_charging["battery_low"], false);
    assert_eq!(still_charging["sent_low"], true);
    assert_eq!(
        still_charging["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED])
    );

    let closed_charging = set_battery(&mut host, &mut registry, json!({"level": 25}));
    assert_eq!(closed_charging["battery_low"], false);
    assert_eq!(closed_charging["sent_low"], false);
    assert_eq!(
        closed_charging["broadcasts_dispatched"],
        json!([ACTION_BATTERY_CHANGED, ACTION_BATTERY_OKAY])
    );
}

#[test]
fn aosp_status_unknown_never_enters_low_or_sends_low() {
    assert!(!next_battery_level_low(
        false,
        false,
        BATTERY_STATUS_UNKNOWN,
        0,
        false
    ));
    assert!(!next_battery_level_low(
        false,
        false,
        BATTERY_STATUS_UNKNOWN,
        20,
        false
    ));
    assert!(!should_send_battery_low(
        false,
        BATTERY_STATUS_UNKNOWN,
        10,
        true,
        80
    ));
    assert!(next_battery_level_low(
        false,
        false,
        BATTERY_STATUS_DISCHARGING,
        20,
        false
    ));
}

#[test]
fn note_reset_video_requires_update_device_stats() {
    use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
    use raydo_services::exception::EX_SECURITY;

    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let (mut host, mut registry) = session.into_parts();
    registry
        .attach_live(
            &mut host,
            MODULE_ID,
            Profile::Scripted,
            &ModuleConfig::default(),
        )
        .expect("attach system.battery:scripted");
    let binder = host
        .check_service(BATTERY_STATS_SERVICE)
        .expect("lookup")
        .expect("batterystats");

    let mut data = Parcel::new();
    data.write_interface_token(BATTERY_STATS_DESCRIPTOR)
        .expect("token");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    push_calling_identity(10_042, 2000);
    let error = host
        .transact(binder, 7, &mut data, &mut reply, 0)
        .expect_err("ordinary app lacks UPDATE_DEVICE_STATS");
    pop_calling_identity();
    match error {
        ServiceError::Android { code, .. } => assert_eq!(code, EX_SECURITY),
        other => panic!("expected SecurityException, got {other:?}"),
    }

    data.set_data_position(0);
    reply = Parcel::new();
    push_calling_identity(1000, 2000);
    host.transact(binder, 7, &mut data, &mut reply, 0)
        .expect("system uid may reset video");
    pop_calling_identity();
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), 0);
}

#[test]
fn off_batterystats_answers_no_battery_state_and_permission_group() {
    use raydo_services::exception::EX_SECURITY;

    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let (mut host, _) = session.into_parts();
    let binder = host
        .check_service(BATTERY_STATS_SERVICE)
        .expect("lookup")
        .expect("batterystats off node");

    fn transact(
        host: &mut ServiceHost,
        binder: BinderId,
        code: u32,
        write: impl FnOnce(&mut Parcel),
        uid: (u32, i32),
    ) -> raydo_services::Result<Parcel> {
        use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
        let mut data = Parcel::new();
        data.write_interface_token(BATTERY_STATS_DESCRIPTOR)
            .expect("token");
        write(&mut data);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        push_calling_identity(uid.0, uid.1);
        let result = host.transact(binder, code, &mut data, &mut reply, 0);
        pop_calling_identity();
        result?;
        reply.set_data_position(0);
        Ok(reply)
    }

    let app = (10_042, 2000);
    let system = (1000, 2000);

    let err = transact(&mut host, binder, 7, |_| {}, app)
        .expect_err("app lacks UPDATE_DEVICE_STATS");
    match err {
        ServiceError::Android { code, .. } => assert_eq!(code, EX_SECURITY),
        other => panic!("expected SecurityException, got {other:?}"),
    }
    let mut reply = transact(&mut host, binder, 7, |_| {}, system)
        .expect("system uid answers noteResetVideo");
    assert_eq!(reply.read_int32().expect("exception header"), 0);

    let mut reply = transact(
        &mut host,
        binder,
        15,
        |data| {
            data.write_int64(123);
            data.write_int32(10_042);
            data.write_int32(1);
        },
        app,
    )
    .expect("noteWakeupSensorEvent needs no permission");
    assert_eq!(reply.read_int32().expect("exception header"), 0);

    let mut reply = transact(&mut host, binder, 18, |_| {}, app).expect("computeBatteryTimeRemaining");
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    assert_eq!(reply.read_int64().expect("time remaining"), -1);

    let mut reply = transact(&mut host, binder, 19, |_| {}, app).expect("computeChargeTimeRemaining");
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    assert_eq!(reply.read_int64().expect("charge remaining"), -1);

    let err = transact(&mut host, binder, 16, |_| {}, app)
        .expect_err("app lacks BATTERY_STATS");
    match err {
        ServiceError::Android { code, .. } => assert_eq!(code, EX_SECURITY),
        other => panic!("expected SecurityException, got {other:?}"),
    }
    let err = transact(&mut host, binder, 20, |_| {}, system)
        .expect_err("no tracked statistics exist off");
    assert_eq!(err.code(), "UNSUPPORTED_ANDROID_API");
}

#[test]
fn battery_module_syncs_ipower_manager_state() {
    let mut session = SessionModules::new();
    session.attach(&[]).expect("attach core");
    let (mut host, mut registry) = session.into_parts();
    let power = host.power_state().expect("IPowerManager shared state");
    let read = |power: &std::sync::Arc<
        std::sync::Mutex<raydo_services::extras::PowerState>,
    >| {
        let guard = power.lock().unwrap();
        (guard.battery_present, guard.charging)
    };
    assert_eq!(read(&power), (false, false));

    registry
        .attach_live(&mut host, MODULE_ID, Profile::Scripted, &ModuleConfig::default())
        .expect("attach system.battery:scripted");
    assert_eq!(read(&power), (true, false));

    registry
        .control(&mut host, MODULE_ID, "set", &json!({"charging": true}))
        .expect("set charging");
    assert_eq!(read(&power), (true, true));

    registry
        .control(&mut host, MODULE_ID, "set", &json!({"charging": false}))
        .expect("set discharging");
    assert_eq!(read(&power), (true, false));

    registry
        .control(&mut host, MODULE_ID, "set", &json!({"charging": true}))
        .expect("set charging again");
    {
        let mut guard = power.lock().unwrap();
        guard.discharge_prediction = Some((7200, 0));
        guard.discharge_prediction_personalized = true;
    }
    registry
        .control(&mut host, MODULE_ID, "reset", &json!({}))
        .expect("reset");
    assert_eq!(read(&power), (true, false));
    {
        let guard = power.lock().unwrap();
        assert_eq!(guard.discharge_prediction, Some((7200, 0)));
        assert!(guard.discharge_prediction_personalized);
    }

    registry
        .detach_live(&mut host, MODULE_ID)
        .expect("detach system.battery");
    assert_eq!(read(&power), (false, false));
    {
        let guard = power.lock().unwrap();
        assert_eq!(guard.discharge_prediction, None);
        assert!(!guard.discharge_prediction_personalized);
    }
}
