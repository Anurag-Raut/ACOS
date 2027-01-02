//! AOSP behaviour of `FLAG_ACTIVITY_REORDER_TO_FRONT`, `FLAG_ACTIVITY_NO_HISTORY`
//! and `FLAG_ACTIVITY_FORWARD_RESULT`: task order and lifecycle order.

use std::sync::{Arc, Mutex};

use raydo_aidl::lookup_by_name;
use raydo_parcel::BinderId;
use raydo_services::ams::{
    AmsState, DeclaredComponent, IntentFacts, LaunchOrigin, PackageRecord, PendingLaunch,
    START_DELIVERED_TO_TOP, START_FORWARD_AND_REQUEST_CONFLICT, START_SUCCESS,
};
use raydo_services::atms::{
    ActivityLifecycle, AtmsInterface, AtmsService, AtmsState, ClientTransactionItem,
    PendingLifecycleCall, Transition,
};
use raydo_services::host::{ServiceObject, Wiring};
use raydo_services::value::Value;

const REORDER_TO_FRONT: i32 = 0x0002_0000;
const FORWARD_RESULT: i32 = 0x0200_0000;
const NO_HISTORY: i32 = 0x4000_0000;
const NEW_TASK: i32 = 0x1000_0000;
const MULTIPLE_TASK: i32 = 0x0800_0000;

const PKG: &str = "dev.raydo.flags";
const MAIN: &str = "dev.raydo.flags.MainActivity";
const STANDARD: &str = "dev.raydo.flags.StandardActivity";
const SINGLE_TOP_ACT: &str = "dev.raydo.flags.SingleTopActivity";

const GUEST_TAG: u64 = 1 << 32;

fn token(tag: u32, wire: u64) -> u64 {
    GUEST_TAG | (u64::from(tag) << 34) | wire
}

fn flags_ams() -> AmsState {
    let mut ams = AmsState::new();
    ams.manifests.packages.push(PackageRecord {
        package: PKG.into(),
        uid: 10_042,
        activities: vec![
            DeclaredComponent {
                package: PKG.into(),
                class: MAIN.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: STANDARD.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: SINGLE_TOP_ACT.into(),
                exported: true,
                launch_mode: 1,
                filters: Vec::new(),
                permission: None,
            },
        ],
        ..PackageRecord::default()
    });
    ams
}

fn component_intent(class: &str, flags: i32) -> IntentFacts {
    IntentFacts {
        component: Some((PKG.into(), class.into())),
        flags,
        ..IntentFacts::default()
    }
}

/// The front activity, which is the source of an app's own start (`0`: none).
fn front_activity(ams: &AmsState) -> u64 {
    ams.tasks
        .iter()
        .rev()
        .flat_map(|task| task.activities.iter().rev())
        .copied()
        .find(|token| ams.activities.iter().any(|a| a.token == *token && !a.finished))
        .unwrap_or(0)
}

fn start(ams: &mut AmsState, class: &str, flags: i32) -> i32 {
    let source = front_activity(ams);
    ams.start_activity_origin_tagged(
        &component_intent(class, flags),
        0,
        source,
        -1,
        None,
        LaunchOrigin::Guest,
        Some(0),
    )
    .expect("start")
}

fn start_for_result(
    ams: &mut AmsState,
    class: &str,
    flags: i32,
    result_to: u64,
    request_code: i32,
    result_who: Option<&str>,
) -> i32 {
    ams.start_activity_origin_tagged(
        &component_intent(class, flags),
        0,
        result_to,
        request_code,
        result_who.map(str::to_string),
        LaunchOrigin::Guest,
        Some(0),
    )
    .expect("start")
}

fn materialise(ams: &mut AmsState, token: u64) {
    let launch = ams.take_launch(token).expect("pending launch");
    ams.remember_materialised_launch(&launch, token);
}

fn seed_ams_task(atms: &mut AtmsState) {
    atms.ams.manifests.packages.push(PackageRecord {
        package: PKG.into(),
        uid: 10_042,
        activities: vec![
            DeclaredComponent {
                package: PKG.into(),
                class: MAIN.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: STANDARD.into(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            },
            DeclaredComponent {
                package: PKG.into(),
                class: SINGLE_TOP_ACT.into(),
                exported: true,
                launch_mode: 1,
                filters: Vec::new(),
                permission: None,
            },
        ],
        ..PackageRecord::default()
    });
}

fn start_then_adopt(
    atms: &mut AtmsState,
    intent: &IntentFacts,
    result_to: u64,
    request_code: i32,
    result_who: Option<String>,
    real: u64,
) -> u64 {
    assert_eq!(
        atms.ams
            .start_activity_origin_tagged(
                intent,
                0,
                result_to,
                request_code,
                result_who,
                LaunchOrigin::Guest,
                Some(0),
            )
            .expect("start"),
        START_SUCCESS
    );
    atms.activity_resumed(real, true).expect("resume");
    real
}

fn item_name(call: &PendingLifecycleCall) -> (&'static str, u64) {
    let item = match call.item {
        ClientTransactionItem::PauseActivity { .. } => "Pause",
        ClientTransactionItem::StopActivity { .. } => "Stop",
        ClientTransactionItem::DestroyActivity { .. } => "Destroy",
        ClientTransactionItem::ResumeActivity => "Resume",
        _ => "Other",
    };
    (item, call.token)
}

#[test]
fn reorder_to_front_moves_existing_instance_to_top_and_delivers_new_intent() {
    let mut ams = flags_ams();
    start(&mut ams, MAIN, 0);
    start(&mut ams, STANDARD, 0);
    let a = ams.activities[0].token;
    let b = ams.activities[1].token;
    let _ = ams.take_pending_launches();
    ams.new_intents.clear();
    ams.pending_new_intents.clear();

    // [A, B] + REORDER A -> [B, A], no finish, no second launch.
    assert_eq!(
        start(&mut ams, MAIN, REORDER_TO_FRONT),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(ams.tasks[0].activities, vec![b, a]);
    assert!(ams.activities.iter().all(|activity| !activity.finished));
    assert!(ams.pending_launches.is_empty());
    assert!(ams.pending_finishes.is_empty());
    assert_eq!(ams.new_intents.len(), 1);
    assert_eq!(ams.new_intents[0].0, a);
    assert_eq!(ams.pending_new_intents[0].0, a);

    // Reordering the activity that is already top still delivers onNewIntent
    // and leaves the task order unchanged.
    assert_eq!(
        start(&mut ams, MAIN, REORDER_TO_FRONT),
        START_DELIVERED_TO_TOP
    );
    assert_eq!(ams.tasks[0].activities, vec![b, a]);
    assert_eq!(ams.new_intents.len(), 2);
    assert_eq!(ams.new_intents[1].0, a);
    assert!(ams.pending_launches.is_empty());
}

#[test]
fn reorder_to_front_without_a_history_match_creates_a_new_instance() {
    let mut ams = flags_ams();
    start(&mut ams, STANDARD, 0);
    let b = ams.activities[0].token;
    let _ = ams.take_pending_launches();
    ams.new_intents.clear();
    ams.pending_new_intents.clear();

    assert_eq!(start(&mut ams, MAIN, REORDER_TO_FRONT), START_SUCCESS);
    assert_eq!(ams.tasks[0].activities.len(), 2);
    assert_eq!(ams.tasks[0].activities[0], b);
    let new_a = ams.tasks[0].activities[1];
    assert_eq!(ams.activities.len(), 2);
    assert_eq!(ams.pending_launches.len(), 1);
    assert_eq!(ams.pending_launches[0].token, new_a);
    assert_eq!(ams.pending_launches[0].class, MAIN);
    assert!(ams.new_intents.is_empty());
}

#[test]
fn no_history_activity_is_removed_from_the_back_stack_when_another_starts() {
    let mut ams = flags_ams();
    start(&mut ams, MAIN, 0);
    let a = ams.activities[0].token;
    assert_eq!(start(&mut ams, STANDARD, NO_HISTORY), START_SUCCESS);
    let b = ams.activities[1].token;
    materialise(&mut ams, b);
    assert_eq!(ams.tasks[0].activities, vec![a, b]);
    assert!(ams.take_pending_finishes().is_empty(), "top no-history stays");

    // C replaces B on top: B leaves the task and is queued for teardown.
    assert_eq!(start(&mut ams, MAIN, 0), START_SUCCESS);
    let c = ams.activities[2].token;
    assert_eq!(ams.tasks[0].activities, vec![a, c]);
    assert!(ams.activities[1].finished);
    assert_eq!(ams.take_pending_finishes(), vec![b]);

    // Back from C returns to A, never to finished B.
    assert!(ams.finish_activity(c));
    assert_eq!(ams.tasks[0].activities, vec![a]);
    assert!(ams.activities.iter().find(|act| act.token == b).unwrap().finished);
}

#[test]
fn manifest_no_history_follows_the_same_rule() {
    let mut ams = flags_ams();
    ams.manifests
        .activity_no_history
        .insert((PKG.into(), STANDARD.into()));
    start(&mut ams, MAIN, 0);
    let a = ams.activities[0].token;
    // STANDARD has no intent flag; the manifest attribute finishes it.
    start(&mut ams, STANDARD, 0);
    let b = ams.activities[1].token;
    materialise(&mut ams, b);
    start(&mut ams, MAIN, 0);
    assert_eq!(ams.tasks[0].activities.len(), 2);
    assert_eq!(ams.tasks[0].activities[0], a);
    assert!(ams.take_pending_finishes().contains(&b));
}

#[test]
fn no_history_activity_in_a_background_task_finishes_when_another_task_comes_front() {
    let mut ams = flags_ams();
    start(&mut ams, STANDARD, NO_HISTORY);
    let b = ams.activities[0].token;
    materialise(&mut ams, b);
    start(&mut ams, MAIN, NEW_TASK);
    assert!(ams.activities.iter().find(|act| act.token == b).unwrap().finished);
    assert_eq!(ams.take_pending_finishes(), vec![b]);
    assert_eq!(ams.tasks.len(), 1, "the empty no-history task is gone");
}

#[test]
fn forward_result_transfers_the_result_route_and_clears_the_trampoline() {
    let mut ams = flags_ams();
    ams.register_adopted_activity(token(0, 0xa1), PKG, MAIN);
    let caller = token(0, 0xa1);

    assert_eq!(
        start_for_result(
            &mut ams,
            STANDARD,
            0,
            caller,
            7,
            Some("@android:requestPermissions:"),
        ),
        START_SUCCESS
    );
    let trampoline = ams.pending_launches[0].token;
    assert_eq!(
        ams.result_route_for(trampoline),
        Some(raydo_services::ams::ResultRoute {
            result_to: caller,
            request_code: 7,
            result_who: Some("@android:requestPermissions:".into()),
        })
    );

    // The trampoline forwards its result target to the next activity.
    assert_eq!(
        start_for_result(
            &mut ams,
            SINGLE_TOP_ACT,
            FORWARD_RESULT,
            trampoline,
            -1,
            None,
        ),
        START_SUCCESS
    );
    let next = ams.pending_launches[1].token;
    let launch = &ams.pending_launches[1];
    assert_eq!(launch.result_to, caller);
    assert_eq!(launch.request_code, 7);
    assert_eq!(
        launch.result_who.as_deref(),
        Some("@android:requestPermissions:")
    );
    assert_eq!(
        ams.result_route_for(trampoline).map(|route| route.result_to),
        Some(0),
        "the trampoline's result link was cleared"
    );
    assert_eq!(ams.result_route_for(next).unwrap().result_to, caller);

    // `FORWARD_RESULT` together with a request code is a start conflict and
    // changes nothing.
    let before = (ams.activities.clone(), ams.tasks.clone(), ams.pending_launches.clone());
    assert_eq!(
        start_for_result(
            &mut ams,
            MAIN,
            FORWARD_RESULT,
            caller,
            3,
            None,
        ),
        START_FORWARD_AND_REQUEST_CONFLICT
    );
    assert_eq!(
        (ams.activities.clone(), ams.tasks.clone(), ams.pending_launches.clone()),
        before
    );

    // Without a source record the flag is ignored: the result target stays 0.
    let mut plain = flags_ams();
    assert_eq!(
        start_for_result(&mut plain, MAIN, FORWARD_RESULT, 0, -1, None),
        START_SUCCESS
    );
    assert_eq!(plain.pending_launches[0].result_to, 0);
    assert_eq!(plain.pending_launches[0].request_code, -1);
}

#[test]
fn reorder_to_front_pauses_and_stops_the_previous_top_in_the_other_process() {
    let mut atms = AtmsState::new();
    seed_ams_task(&mut atms);
    atms.process_started(0, PKG, 10_042, 0);
    atms.process_started(1, PKG, 10_043, 0);
    atms.attach_application_for(0, token(0, 0x10), 1, PKG);
    atms.attach_application_for(1, token(1, 0x10), 2, PKG);

    let a = token(1, 0xa1);
    let b = token(0, 0xb1);
    // Put B in a task, then add A below B in history.
    atms.ams.register_adopted_activity(b, PKG, STANDARD);
    let task_id = atms.ams.tasks[0].id;
    atms.ams
        .tasks
        .iter_mut()
        .find(|task| task.id == task_id)
        .unwrap()
        .activities = vec![a, b];
    atms.ams.activities.insert(
        0,
        raydo_services::ams::ActivityEntry {
            token: a,
            package: PKG.into(),
            class: MAIN.into(),
            task_id,
            finished: false,
            reused: false,
        },
    );
    atms.ensure_activity(a, MAIN);
    atms.transition(a, Transition::Create).expect("create A");
    atms.transition(a, Transition::Start).expect("start A");
    atms.ensure_activity(b, STANDARD);
    atms.transition(b, Transition::Create).expect("create B");
    atms.transition(b, Transition::Start).expect("start B");
    atms.activity_resumed(b, true).expect("resume B");
    atms.pending_lifecycle_calls.clear();

    assert_eq!(
        atms.ams
            .start_activity_origin_tagged(
                &component_intent(MAIN, REORDER_TO_FRONT),
                0,
                0,
                -1,
                None,
                LaunchOrigin::Guest,
                Some(0),
            )
            .expect("reorder"),
        START_DELIVERED_TO_TOP
    );
    let on_top = atms
        .ams
        .tasks
        .iter()
        .find(|task| task.id == task_id)
        .unwrap()
        .activities
        .clone();
    assert_eq!(on_top, vec![b, a]);

    // The moved activity resumes (NewIntentItem resume=true reports a resume).
    atms.activity_resumed(a, true).expect("resume A");
    let items: Vec<(&str, u64)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(item_name)
        .collect();
    assert_eq!(items, vec![("Pause", b), ("Stop", b)]);
    assert_eq!(atms.tops.get(&1), Some(&a));
}

#[test]
fn no_history_lifecycle_order_and_back_stack_are_aosp_shaped() {
    let mut atms = AtmsState::new();
    seed_ams_task(&mut atms);
    atms.process_started(0, PKG, 10_042, 0);
    atms.process_started(1, PKG, 10_043, 0);
    atms.attach_application_for(0, token(0, 0x10), 1, PKG);
    atms.attach_application_for(1, token(1, 0x10), 2, PKG);
    atms.finish_attach_application_for(0, 1).expect("attach tag 0");
    atms.finish_attach_application_for(1, 2).expect("attach tag 1");

    let a = token(0, 0xa1);
    let b = token(1, 0xb1);
    // Seed the task with A (primary) and launch A in AMS.
    atms.ams.register_adopted_activity(a, PKG, MAIN);
    atms.ensure_activity(a, MAIN);
    atms.transition(a, Transition::Create).expect("create A");
    atms.transition(a, Transition::Start).expect("start A");
    atms.activity_resumed(a, true).expect("resume A");
    atms.pending_lifecycle_calls.clear();

    // B is no-history. It becomes the top in the other process.
    start_then_adopt(
        &mut atms,
        &component_intent(STANDARD, NO_HISTORY),
        0,
        -1,
        None,
        b,
    );
    let after_b: Vec<(&str, u64)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(item_name)
        .collect();
    assert_eq!(
        after_b,
        vec![("Pause", a), ("Stop", a)],
        "B displaces A: A pauses, then stops"
    );
    atms.pending_lifecycle_calls.clear();

    // C starts on top of B: B (no-history) is finished and destroyed.
    let c_token = token(0, 0xc1);
    let c = start_then_adopt(
        &mut atms,
        &component_intent(MAIN, 0),
        0,
        -1,
        None,
        c_token,
    );
    let after_c: Vec<(&str, u64)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(item_name)
        .collect();
    assert_eq!(
        after_c,
        vec![("Pause", b), ("Destroy", b)],
        "no-history B finishes when C takes the top"
    );
    let tasks: Vec<Vec<u64>> = atms
        .ams
        .tasks
        .iter()
        .map(|task| task.activities.clone())
        .collect();
    assert!(tasks.iter().any(|activities| activities == &vec![a, c]));
    assert!(
        tasks.iter().all(|activities| !activities.contains(&b)),
        "no-history B left the back stack: {tasks:?}"
    );
    assert!(atms
        .activities
        .iter()
        .find(|activity| activity.token == b)
        .is_some_and(|activity| activity.finished));

    // Finishing C returns to A, not to finished B.
    atms.finish_activity(c, 0, None).expect("finish C");
    atms.activity_destroyed(c).expect("destroy C");
    let remaining: Vec<u64> = atms.ams.tasks[0].activities.clone();
    assert_eq!(remaining, vec![a]);
}

#[test]
fn forward_result_returns_the_result_to_the_original_caller() {
    let mut state = Box::new(AtmsState::new());
    seed_ams_task(&mut state);
    state.process_started(0, PKG, 10_042, 0);
    state.attach_application_for(0, token(0, 0x10), 1, PKG);
    state.finish_attach_application_for(0, 1).expect("attach");

    let caller = token(0, 0xa1);
    let trampoline = token(0, 0xb1);
    let target = token(0, 0xc1);
    state.ams.register_adopted_activity(caller, PKG, MAIN);
    state.ensure_activity(caller, MAIN);
    state.transition(caller, Transition::Create).expect("create caller");
    state.transition(caller, Transition::Start).expect("start caller");
    state.activity_resumed(caller, true).expect("resume caller");

    start_then_adopt(
        &mut state,
        &component_intent(STANDARD, 0),
        caller,
        7,
        Some("@android:requestPermissions:".into()),
        trampoline,
    );
    assert_eq!(
        state
            .activities
            .iter()
            .find(|activity| activity.token == trampoline)
            .unwrap()
            .result_to,
        caller,
        "the trampoline was started for result"
    );

    // The trampoline starts the target with FORWARD_RESULT through the real
    // IActivityTaskManager.startActivity dispatch.
    let shared = Arc::new(Mutex::new(*state));
    let iface = "android.app.IActivityTaskManager";
    let method = lookup_by_name(iface, "startActivity").expect("startActivity");
    let intent = component_intent(SINGLE_TOP_ACT, FORWARD_RESULT);
    let args = vec![
        Value::Binder(None),
        Value::Str(Some(PKG.into())),
        Value::Str(None),
        Value::Parcelable(intent.to_parcelable()),
        Value::Str(None),
        Value::Binder(Some(BinderId(trampoline))),
        Value::Str(None),
        Value::Int(-1),
        Value::Int(0),
    ];
    let result = AtmsService::new(AtmsInterface::ActivityTaskManager, Arc::clone(&shared), Wiring::default())
        .call(iface, method, &args)
        .expect("start via ATMS");
    assert_eq!(result.reply, vec![Value::Int(START_SUCCESS)]);
    let mut state = Arc::try_unwrap(shared).unwrap().into_inner().unwrap();

    let trampoline_route = state
        .activities
        .iter()
        .find(|activity| activity.token == trampoline)
        .unwrap()
        .result_to;
    assert_eq!(trampoline_route, 0, "the trampoline no longer waits for a result");
    let launch = state.ams.pending_launches.last().unwrap().clone();
    assert_eq!(launch.result_to, caller);
    assert_eq!(launch.request_code, 7);
    assert_eq!(launch.result_who.as_deref(), Some("@android:requestPermissions:"));
    assert_eq!(launch.class, SINGLE_TOP_ACT);

    state.activity_resumed(target, true).expect("resume target");
    let target_record = state
        .activities
        .iter()
        .find(|activity| activity.token == target)
        .unwrap();
    assert_eq!(target_record.result_to, caller);
    assert_eq!(target_record.request_code, 7);

    // The trampoline finishes right after forwarding, as the permission
    // dialog trampoline does; only then is the caller directly below.
    state.finish_activity(trampoline, 0, None).expect("finish trampoline");
    state.activity_destroyed(trampoline).expect("destroy trampoline");

    // The target answers and finishes: the result goes to the original caller.
    state
        .finish_activity(target, -1, Some(component_intent(SINGLE_TOP_ACT, 0)))
        .expect("finish target");
    state.activity_destroyed(target).expect("destroy target");
    let delivered = state.pending_lifecycle_calls.iter().any(|call| {
        call.token == caller
            && call.item == ClientTransactionItem::ResumeActivity
            && call.args.iter().any(|arg| {
                matches!(
                    arg,
                    Value::TypedObject(parcelable)
                        if raydo_services::client_transaction::encode(parcelable)
                            .map(|bytes| !bytes.is_empty())
                            .unwrap_or(false)
                )
            })
    });
    assert!(delivered, "the original caller receives the forwarded result");
    assert!(
        state
            .ams
            .pending_launches
            .iter()
            .all(|launch: &PendingLaunch| launch.token != target)
    );
}

#[test]
fn plain_start_activity_in_an_other_task_delivers_no_result_on_finish() {
    let mut state = Box::new(AtmsState::new());
    seed_ams_task(&mut state);
    state.process_started(0, PKG, 10_042, 0);
    state.attach_application_for(0, token(0, 0x10), 1, PKG);
    state.finish_attach_application_for(0, 1).expect("attach");

    let caller = token(0, 0xa1);
    let target = token(0, 0xb1);
    state.ams.register_adopted_activity(caller, PKG, MAIN);
    state.ensure_activity(caller, MAIN);
    state.transition(caller, Transition::Create).expect("create caller");
    state.transition(caller, Transition::Start).expect("start caller");
    state.activity_resumed(caller, true).expect("resume caller");

    // A plain startActivity passes the caller token with requestCode -1.
    start_then_adopt(
        &mut state,
        &component_intent(STANDARD, NEW_TASK | MULTIPLE_TASK),
        caller,
        -1,
        None,
        target,
    );
    assert_ne!(
        state
            .ams
            .tasks
            .iter()
            .find(|task| task.activities.contains(&target))
            .unwrap()
            .id,
        state
            .ams
            .tasks
            .iter()
            .find(|task| task.activities.contains(&caller))
            .unwrap()
            .id,
        "the target lives in its own task"
    );
    state.pending_lifecycle_calls.clear();

    state.finish_activity(target, 0, None).expect("finish target");
    state.activity_destroyed(target).expect("destroy target");
    assert!(
        state.pending_lifecycle_calls
            .iter()
            .all(|call| call.token != caller),
        "a plain startActivity owes no result and must not resume the caller: {:?}",
        state.pending_lifecycle_calls
    );
    let target_record = state
        .activities
        .iter()
        .find(|activity| activity.token == target)
        .unwrap();
    assert!(!target_record.result_delivered);
}

#[test]
fn forward_result_conflict_through_dispatch_changes_nothing() {
    let mut state = Box::new(AtmsState::new());
    seed_ams_task(&mut state);
    state.process_started(0, PKG, 10_042, 0);
    state.attach_application_for(0, token(0, 0x10), 1, PKG);
    state.finish_attach_application_for(0, 1).expect("attach");

    let caller = token(0, 0xa1);
    let source = token(0, 0xb1);
    state.ams.register_adopted_activity(caller, PKG, MAIN);
    state.ensure_activity(caller, MAIN);
    state.transition(caller, Transition::Create).expect("create caller");
    state.transition(caller, Transition::Start).expect("start caller");
    state.activity_resumed(caller, true).expect("resume caller");
    start_then_adopt(
        &mut state,
        &component_intent(STANDARD, 0),
        caller,
        -1,
        None,
        source,
    );

    let shared = Arc::new(Mutex::new(*state));
    let iface = "android.app.IActivityTaskManager";
    let method = lookup_by_name(iface, "startActivity").expect("startActivity");
    let intent = component_intent(SINGLE_TOP_ACT, FORWARD_RESULT);
    let args = vec![
        Value::Binder(None),
        Value::Str(Some(PKG.into())),
        Value::Str(None),
        Value::Parcelable(intent.to_parcelable()),
        Value::Str(None),
        Value::Binder(Some(BinderId(source))),
        Value::Str(None),
        Value::Int(4),
        Value::Int(0),
    ];
    let result = AtmsService::new(AtmsInterface::ActivityTaskManager, Arc::clone(&shared), Wiring::default())
        .call(iface, method, &args)
        .expect("conflict start");
    assert_eq!(
        result.reply,
        vec![Value::Int(START_FORWARD_AND_REQUEST_CONFLICT)]
    );
    let state = Arc::try_unwrap(shared).unwrap().into_inner().unwrap();
    assert_eq!(
        state
            .activities
            .iter()
            .find(|activity| activity.token == source)
            .unwrap()
            .result_to,
        caller,
        "a conflict does not clear the source's result route"
    );
    assert_eq!(state.ams.pending_launches.len(), 0);
}

#[test]
fn duplicate_pause_report_is_ignored_like_aosp() {
    let mut atms = Box::new(AtmsState::new());
    seed_ams_task(&mut atms);
    atms.process_started(0, PKG, 10_042, 0);
    atms.attach_application_for(0, token(0, 0x10), 1, PKG);
    atms.finish_attach_application_for(0, 1).expect("attach");

    let a = token(0, 0xa1);
    atms.ams.register_adopted_activity(a, PKG, MAIN);
    atms.ensure_activity(a, MAIN);
    atms.transition(a, Transition::Create).expect("create");
    atms.transition(a, Transition::Start).expect("start");
    atms.activity_resumed(a, true).expect("resume");
    atms.activity_paused(a).expect("first pause");
    atms.activity_paused(a).expect("a duplicate pause report is ignored");
    assert_eq!(atms.lifecycle_of(a), Some(ActivityLifecycle::Paused));
}
