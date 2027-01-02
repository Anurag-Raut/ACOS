//! W-CALLS item 2: `activityStopped` saved state survives process death and
//! reaches the relaunched activity.

use std::path::Path;
use std::sync::{Arc, Mutex};

use raydo_parcel::BinderId;
use raydo_services::ams::{
    DeclaredComponent, IntentFacts, LaunchOrigin, ManifestDb, PackageRecord, START_SUCCESS,
};
use raydo_services::atms::{AtmsInterface, AtmsService, AtmsState};
use raydo_services::host::{ServiceObject, Wiring};
use raydo_services::pms::{ActivityInfo, AppInfo};
use raydo_services::value::{Bundle, Parcelable, Value};

const CLIENT_CONTROLLER: &str = "android.app.IActivityClientController";
const PACKAGE_A: &str = "dev.acos.fixtures.proca";
const PACKAGE_B: &str = "dev.acos.fixtures.procb";
const ACTIVITY_A: &str = "dev.acos.fixtures.proca.ProcAActivity";
const ACTIVITY_A2: &str = "dev.acos.fixtures.proca.ProcAActivity2";
const ACTIVITY_B: &str = "dev.acos.fixtures.procb.ProcBActivity";

const TOKEN_A: u64 = 0x1000_0001;
const TOKEN_B: u64 = (1u64 << 34) | 0x51;
const TOKEN_A2: u64 = 0x1000_0009;
const TOKEN_B_RELAUNCH: u64 = (1u64 << 34) | 0x52;

fn declared(package: &str, class: &str) -> DeclaredComponent {
    DeclaredComponent {
        package: package.to_string(),
        class: class.to_string(),
        exported: true,
        permission: None,
        launch_mode: 0,
        filters: Vec::new(),
    }
}

fn seeded() -> AtmsState {
    let mut db = ManifestDb::new();
    db.packages.push(PackageRecord {
        package: PACKAGE_A.into(),
        uid: raydo_services::pms::FIXTURE_UID,
        activities: vec![
            declared(PACKAGE_A, ACTIVITY_A),
            declared(PACKAGE_A, ACTIVITY_A2),
        ],
        services: Vec::new(),
        receivers: Vec::new(),
        providers: Vec::new(),
        disabled: Default::default(),
        target_sdk: None,
        component_splits: Default::default(),
        component_attribution_tags: Default::default(),
    });
    db.packages.push(PackageRecord {
        package: PACKAGE_B.into(),
        uid: 10_200,
        activities: vec![declared(PACKAGE_B, ACTIVITY_B)],
        services: Vec::new(),
        receivers: Vec::new(),
        providers: Vec::new(),
        disabled: Default::default(),
        target_sdk: None,
        component_splits: Default::default(),
        component_attribution_tags: Default::default(),
    });
    let mut atms = AtmsState::new();
    atms.ams.manifests = db;
    atms.process_started(0, PACKAGE_A, raydo_services::pms::FIXTURE_UID, 0);
    atms.process_started(1, PACKAGE_B, 10_200, 0);
    atms
}

fn installed(package: &str, class: &str) -> (AppInfo, ActivityInfo) {
    let mut app = AppInfo::hello_views_fallback(Path::new("/data/app/base.apk"));
    app.package_name = package.to_string();
    app.class_name = format!("{package}.App");
    let activity = ActivityInfo {
        name: class.to_string(),
        package_name: package.to_string(),
        launch_mode: 0,
        document_launch_mode: 0,
        declared: Default::default(),
        max_recents: 0,
        flags: 0x200,
        theme: 0,
        label_res: 0,
        non_localized_label: None,
        exported: true,
        parent_activity_name: String::new(),
        meta_data: Vec::new(),
    };
    (app, activity)
}

fn stop_args(
    token: u64,
    state: Option<Bundle>,
    persistent: Option<Bundle>,
    description: Option<&str>,
) -> Vec<Value> {
    let typed = |class: &str, bundle: Option<Bundle>| match bundle {
        Some(bundle) => Value::TypedObject(Parcelable::ordered(
            class,
            vec![Value::Bundle(Some(bundle))],
        )),
        None => Value::TypedObject(Parcelable::Null),
    };
    let description = match description {
        Some(text) => Value::Cond {
            present: true,
            values: vec![Value::Cond {
                present: true,
                values: vec![Value::Str8(Some(text.to_string()))],
            }],
        },
        None => Value::Cond {
            present: false,
            values: Vec::new(),
        },
    };
    vec![
        Value::Binder(Some(BinderId(token))),
        typed("android.os.Bundle", state),
        typed("android.os.PersistableBundle", persistent),
        description,
    ]
}

fn dispatch_stop(
    service: &mut AtmsService,
    token: u64,
    state: Option<Bundle>,
    persistent: Option<Bundle>,
    description: Option<&str>,
) {
    let method = raydo_aidl::lookup_by_name(CLIENT_CONTROLLER, "activityStopped")
        .expect("activityStopped")
        .clone();
    let result = service
        .call(
            CLIENT_CONTROLLER,
            &method,
            &stop_args(token, state, persistent, description),
        )
        .expect("the stop report is accepted");
    assert!(result.reply.is_empty());
}

fn callbacks(tx: &Parcelable) -> Vec<Parcelable> {
    let Parcelable::Ordered { values, .. } = tx else {
        panic!("not a ClientTransaction");
    };
    let Some(Value::Cond { present, values }) = values.last() else {
        panic!("no callbacks presence flag");
    };
    if !present {
        return Vec::new();
    }
    let Some(Value::List(Some(items))) = values.first() else {
        panic!("no callback list");
    };
    items
        .iter()
        .map(|value| match value {
            Value::Parcelable(p) => p.clone(),
            other => panic!("callback is {other:?}"),
        })
        .collect()
}

fn state_bundle(state: i32) -> Bundle {
    let mut bundle = Bundle::default();
    bundle.put("state", Value::Int(state));
    bundle
}

#[test]
fn saved_state_survives_process_death_and_reaches_the_relaunched_activity() {
    let mut atms = seeded();
    let mut intent_a = IntentFacts::explicit(PACKAGE_A, ACTIVITY_A);
    intent_a.action = Some("android.intent.action.MAIN".into());
    assert_eq!(
        atms.ams.start_activity(&intent_a, 0, 0, 0).expect("start A"),
        START_SUCCESS
    );
    assert_eq!(
        atms.ams.adopt_launch_token(TOKEN_A).expect("adopt A").1,
        ACTIVITY_A
    );
    atms.ensure_activity(TOKEN_A, ACTIVITY_A);
    atms.activity_resumed(TOKEN_A, true).expect("resume A");

    let intent_b = IntentFacts::explicit(PACKAGE_B, ACTIVITY_B);
    assert_eq!(
        atms.ams.start_activity(&intent_b, 0, 0, 0).expect("start B"),
        START_SUCCESS
    );
    let (app_b, activity_b) = installed(PACKAGE_B, ACTIVITY_B);
    assert!(
        atms.take_launch_for_process(1, PACKAGE_B, &app_b, &activity_b, BinderId(TOKEN_B))
            .expect("encode B")
            .is_some(),
        "B's launch is delivered to its spawned process"
    );
    atms.activity_resumed(TOKEN_B, true).expect("resume B");
    atms.activity_paused(TOKEN_A).expect("pause A");
    atms.activity_stopped(TOKEN_A, None).expect("stop A");
    atms.activity_paused(TOKEN_B).expect("pause B");

    let state = state_bundle(1);
    let mut persistent = Bundle::default();
    persistent.put("persist", Value::Int(3));
    let saved_before = Arc::new(Mutex::new(atms));
    let service_state = Arc::clone(&saved_before);
    let mut service = AtmsService::new(
        AtmsInterface::ClientController,
        service_state,
        Wiring::default(),
    );
    dispatch_stop(
        &mut service,
        TOKEN_B,
        Some(state.clone()),
        Some(persistent.clone()),
        Some("B"),
    );
    drop(service);
    let mut atms = Arc::try_unwrap(saved_before)
        .unwrap_or_else(|_| panic!("unique state"))
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let saved = atms
        .saved_instance_states
        .get(&TOKEN_B)
        .expect("B reported its saved state");
    assert_eq!(saved.state, Some(state.clone()));
    assert_eq!(saved.persistent_state, Some(persistent.clone()));
    assert_eq!(saved.description.as_deref(), Some("B"));

    let (app_a, activity_a2) = installed(PACKAGE_A, ACTIVITY_A2);
    let intent_a2 = IntentFacts::explicit(PACKAGE_A, ACTIVITY_A2);
    assert_eq!(
        atms.ams
            .start_activity_origin_tagged(
                &intent_a2,
                0,
                0,
                0,
                None,
                LaunchOrigin::Guest,
                Some(1),
            )
            .expect("start A2"),
        START_SUCCESS
    );
    assert!(
        atms.take_launch_for_process(0, PACKAGE_A, &app_a, &activity_a2, BinderId(TOKEN_A2))
            .expect("encode A2")
            .is_some(),
        "A2's launch is delivered to the primary process"
    );
    atms.activity_resumed(TOKEN_A2, true).expect("resume A2");

    atms.process_died(1);

    atms.finish_activity(TOKEN_A2, 0, None).expect("finish A2");

    let launch = atms
        .ams
        .pending_launches
        .iter()
        .find(|launch| launch.token == TOKEN_B)
        .expect("B is queued for relaunch after its process died");
    assert_eq!(launch.package, PACKAGE_B);
    assert_eq!(launch.class, ACTIVITY_B);
    assert_eq!(launch.state, Some(state.clone()));
    assert_eq!(launch.persistent_state, Some(persistent.clone()));
    assert!(atms
        .ams
        .pending_launch_for_tag(1, PACKAGE_B)
        .is_some());
    assert!(atms.ams.spawn_requests.iter().any(|request| {
        request.package == PACKAGE_B && request.reason == "relaunchActivity"
    }));

    atms.process_started(1, PACKAGE_B, 10_200, 0);
    let transaction = atms
        .take_launch_for_process(1, PACKAGE_B, &app_b, &activity_b, BinderId(TOKEN_B_RELAUNCH))
        .expect("encode relaunch")
        .expect("relaunch transaction");
    let items = callbacks(&transaction);
    let launch_item = items
        .iter()
        .find(|item| item.class() == Some("android.app.servertransaction.LaunchActivityItem"))
        .expect("LaunchActivityItem");
    let Parcelable::Ordered { values, .. } = launch_item else {
        panic!("not an ordered LaunchActivityItem");
    };
    assert_eq!(values[9], Value::Bundle(Some(state)));
    assert_eq!(values[10], Value::Bundle(Some(persistent)));
}

#[test]
fn result_for_a_dead_caller_relaunches_it_with_saved_state() {
    let mut atms = seeded();
    let mut intent_a = IntentFacts::explicit(PACKAGE_A, ACTIVITY_A);
    intent_a.action = Some("android.intent.action.MAIN".into());
    assert_eq!(
        atms.ams.start_activity(&intent_a, 0, 0, 0).expect("start A"),
        START_SUCCESS
    );
    assert_eq!(
        atms.ams.adopt_launch_token(TOKEN_A).expect("adopt A").1,
        ACTIVITY_A
    );
    atms.ensure_activity(TOKEN_A, ACTIVITY_A);
    atms.activity_resumed(TOKEN_A, true).expect("resume A");

    let intent_b = IntentFacts::explicit(PACKAGE_B, ACTIVITY_B);
    assert_eq!(
        atms.ams.start_activity(&intent_b, 0, 0, 0).expect("start B"),
        START_SUCCESS
    );
    let (app_b, activity_b) = installed(PACKAGE_B, ACTIVITY_B);
    assert!(
        atms.take_launch_for_process(1, PACKAGE_B, &app_b, &activity_b, BinderId(TOKEN_B))
            .expect("encode B")
            .is_some(),
        "B's launch is delivered to its spawned process"
    );
    atms.activity_resumed(TOKEN_B, true).expect("resume B");
    atms.activity_paused(TOKEN_A).expect("pause A");
    atms.activity_stopped(TOKEN_A, None).expect("stop A");
    atms.activity_paused(TOKEN_B).expect("pause B");

    let state = state_bundle(1);
    let mut persistent = Bundle::default();
    persistent.put("persist", Value::Int(3));
    let arc = Arc::new(Mutex::new(atms));
    let service_state = Arc::clone(&arc);
    let mut service = AtmsService::new(
        AtmsInterface::ClientController,
        service_state,
        Wiring::default(),
    );
    dispatch_stop(
        &mut service,
        TOKEN_B,
        Some(state.clone()),
        Some(persistent.clone()),
        Some("B"),
    );
    drop(service);
    let mut atms = Arc::try_unwrap(arc)
        .unwrap_or_else(|_| panic!("unique state"))
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let (app_a, activity_a2) = installed(PACKAGE_A, ACTIVITY_A2);
    let intent_a2 = IntentFacts::explicit(PACKAGE_A, ACTIVITY_A2);
    // `Activity.startActivity` passes the caller's own token and request code
    // `-1`; the host records that route on the launched activity.
    assert_eq!(
        atms.ams
            .start_activity_origin_tagged(
                &intent_a2,
                0,
                TOKEN_B,
                -1,
                None,
                LaunchOrigin::Guest,
                Some(1),
            )
            .expect("start A2"),
        START_SUCCESS
    );
    assert!(
        atms.take_launch_for_process(0, PACKAGE_A, &app_a, &activity_a2, BinderId(TOKEN_A2))
            .expect("encode A2")
            .is_some(),
        "A2's launch is delivered to the primary process"
    );
    atms.activity_resumed(TOKEN_A2, true).expect("resume A2");
    let a2 = atms
        .activities
        .iter()
        .find(|a| a.token == TOKEN_A2)
        .expect("A2 record");
    assert_eq!(a2.result_to, TOKEN_B);
    assert_eq!(a2.request_code, -1);

    atms.process_died(1);
    atms.finish_activity(TOKEN_A2, 0, None).expect("finish A2");
    assert!(
        atms.ams
            .pending_launches
            .iter()
            .all(|launch| launch.token != TOKEN_B),
        "a result route defers the caller's relaunch until A2 is destroyed"
    );
    atms.activity_destroyed(TOKEN_A2).expect("destroy A2");

    let launches: Vec<_> = atms
        .ams
        .pending_launches
        .iter()
        .filter(|launch| launch.token == TOKEN_B)
        .collect();
    assert_eq!(
        launches.len(),
        1,
        "the dead caller is relaunched exactly once with its result pending"
    );
    assert_eq!(launches[0].package, PACKAGE_B);
    assert_eq!(launches[0].class, ACTIVITY_B);
    assert_eq!(launches[0].state, Some(state));
    assert_eq!(launches[0].persistent_state, Some(persistent));
    assert!(atms.ams.spawn_requests.iter().any(|request| {
        request.package == PACKAGE_B && request.reason == "relaunchActivity"
    }));
    assert!(
        atms.activities
            .iter()
            .find(|a| a.token == TOKEN_A2)
            .expect("A2 record")
            .result_delivered,
        "the dropped direct delivery does not repeat on destroy"
    );
}

#[test]
fn late_stop_unknown_token_and_resumed_activity_keep_no_saved_state() {
    let mut atms = seeded();
    atms.ensure_activity(TOKEN_A, ACTIVITY_A);
    atms.activity_resumed(TOKEN_A, true).expect("resume A");
    let arc = Arc::new(Mutex::new(atms));
    let service_state = Arc::clone(&arc);
    let mut service = AtmsService::new(
        AtmsInterface::ClientController,
        service_state,
        Wiring::default(),
    );

    dispatch_stop(&mut service, TOKEN_A, Some(state_bundle(5)), None, None);
    dispatch_stop(
        &mut service,
        0xdead_beef,
        Some(state_bundle(6)),
        None,
        None,
    );
    drop(service);
    let mut atms = Arc::try_unwrap(arc)
        .unwrap_or_else(|_| panic!("unique state"))
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        atms.saved_instance_states.is_empty(),
        "a stop for a resumed activity or an unknown token stores no state"
    );
    assert_eq!(
        atms.lifecycle_of(TOKEN_A),
        Some(raydo_services::atms::ActivityLifecycle::Resumed)
    );

    atms.activity_paused(TOKEN_A).expect("pause A");
    let arc = Arc::new(Mutex::new(atms));
    let service_state = Arc::clone(&arc);
    let mut service = AtmsService::new(
        AtmsInterface::ClientController,
        service_state,
        Wiring::default(),
    );
    dispatch_stop(&mut service, TOKEN_A, Some(state_bundle(7)), None, None);
    drop(service);
    let mut atms = Arc::try_unwrap(arc)
        .unwrap_or_else(|_| panic!("unique state"))
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(atms.saved_instance_states.contains_key(&TOKEN_A));
    atms.activity_resumed(TOKEN_A, true).expect("resume A again");
    assert!(
        atms.saved_instance_states.is_empty(),
        "an accepted resume clears the saved state"
    );
}
