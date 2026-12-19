use acos_parcel::{BinderId, Parcel};
use acos_services::ams::{Extra, IntentFacts, ReceiverFilter};
use acos_services::module::{ModuleConfig, ModuleRegistry, Profile, SessionModules};
use acos_services::modules::battery::{
    ACTION_BATTERY_CHANGED, ACTION_BATTERY_LOW, ACTION_BATTERY_OKAY, ACTION_DEVICE_STORAGE_LOW,
    ACTION_DEVICE_STORAGE_OK, ACTION_POWER_CONNECTED, ACTION_POWER_DISCONNECTED,
    BATTERY_HEALTH_GOOD, BATTERY_PLUGGED_AC, BATTERY_PLUGGED_NONE, BATTERY_PROPERTIES_DESCRIPTOR,
    BATTERY_PROPERTIES_SERVICE, BATTERY_PROPERTY_CAPACITY, BATTERY_PROPERTY_CHARGE_COUNTER,
    BATTERY_PROPERTY_CURRENT_NOW, BATTERY_PROPERTY_STATUS, BATTERY_STATS_DESCRIPTOR,
    BATTERY_STATS_SERVICE, BATTERY_STATUS_CHARGING, BATTERY_STATUS_DISCHARGING,
    BATTERY_STATUS_FULL, EXTRA_BATTERY_LOW, EXTRA_CHARGE_COUNTER, EXTRA_CHARGING_STATUS,
    EXTRA_CYCLE_COUNT, EXTRA_HEALTH, EXTRA_INVALID_CHARGER, EXTRA_LEVEL,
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
use acos_services::parcelable::read_payload;
use acos_services::{ServiceError, ServiceHost};
use serde_json::json;

const IACTIVITY_MANAGER: &str = "android.app.IActivityManager";
const GUEST: u64 = acos_services::host::GUEST_BINDER_TAG;

fn register_receiver_parcel(receiver: Option<BinderId>, actions: &[&str]) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(IACTIVITY_MANAGER).expect("token");
    data.write_strong_binder_opt(Some(BinderId(GUEST | 1)));
    data.write_string16("dev.acos.test").expect("package");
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

fn query_battery_stats_is_charging(host: &mut ServiceHost) -> acos_services::Result<bool> {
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

fn intent_from_perform_receive_delivery(delivery: &acos_services::PendingDelivery) -> IntentFacts {
    assert_eq!(delivery.interface, "android.content.IIntentReceiver");
    let mut p = delivery.data.clone();
    p.set_data_position(0);
    p.enforce_interface("android.content.IIntentReceiver").expect("token");
    let present = p.read_int32().expect("intent marker");
    assert_eq!(present, 1);
    let parcelable = read_payload("android.content.Intent", &mut p).expect("intent");
    IntentFacts::from_parcelable(&parcelable)
}

fn sticky_word_of_perform_receive_delivery(delivery: &acos_services::PendingDelivery) -> i32 {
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
    let mut ams = acos_services::ams::AmsState::new();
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
    ams.register_receiver(0x42, "dev.acos.test", vec![ACTION_BATTERY_CHANGED.to_string()], vec![], 0x4);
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
        Some(&Extra::Int(acos_services::modules::battery::BATTERY_STATUS_UNKNOWN))
    );
    assert_eq!(
        sticky.extras.get(EXTRA_HEALTH),
        Some(&Extra::Int(acos_services::modules::battery::BATTERY_HEALTH_UNKNOWN))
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
    let err = query_battery_stats_is_charging(&mut host).expect_err("batterystats is tombstoned");
    assert_eq!(err.code(), "UNSUPPORTED_ANDROID_API");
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
    let err = query_battery_stats_is_charging(&mut host).expect_err("batterystats tombstone back");
    assert_eq!(err.code(), "UNSUPPORTED_ANDROID_API");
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
