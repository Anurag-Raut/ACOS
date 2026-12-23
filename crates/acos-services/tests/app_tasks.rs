use std::sync::{Arc, Mutex};

use acos_aidl::MethodInfo;
use acos_parcel::{BinderId, Parcel};
use acos_services::ams::{ActivityEntry, Task};
use acos_services::atms::{
    ActivityLifecycle, AppTaskService, AtmsInterface, AtmsService, AtmsState, ClientTransactionItem,
    Transition,
};
use acos_services::exception::{
    read_exception, EX_ILLEGAL_ARGUMENT, EX_UNSUPPORTED_OPERATION, NO_EXCEPTION,
};
use acos_services::host::{ServiceObject, Wiring};
use acos_services::parcelable;
use acos_services::value::{Parcelable, Value};

const GUEST_TAG: u64 = 1 << 32;
const TOKEN: u64 = GUEST_TAG | 0x41;
const PKG: &str = "dev.acos.fixtures.apptasks";
const CLASS: &str = "dev.acos.fixtures.apptasks.MainActivity";

fn lookup(interface: &str, name: &str) -> MethodInfo {
    acos_aidl::lookup_by_name(interface, name)
        .unwrap_or_else(|| panic!("{interface}.{name} is in the image tables"))
        .clone()
}

fn shared_state() -> Arc<Mutex<AtmsState>> {
    let mut state = AtmsState::new();
    state.set_primary_activity(PKG, CLASS);
    state.attach_application(0x1000, 7, PKG);
    state.finish_attach_application(7).expect("finish attach");
    let shared = Arc::new(Mutex::new(state));
    let mut controller = AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(&shared),
        Wiring::default(),
    );
    controller
        .call(
            "android.app.IActivityClientController",
            &lookup("android.app.IActivityClientController", "activityResumed"),
            &[Value::Binder(Some(BinderId(TOKEN))), Value::Bool(true)],
        )
        .expect("activityResumed adopts a guest-tagged token");
    shared
}

fn app_tasks(shared: &Arc<Mutex<AtmsState>>, package: &str) -> Vec<Value> {
    let mut service = AtmsService::new(
        AtmsInterface::ActivityTaskManager,
        Arc::clone(shared),
        Wiring::default(),
    );
    let out = service
        .call(
            "android.app.IActivityTaskManager",
            &lookup("android.app.IActivityTaskManager", "getAppTasks"),
            &[Value::Str(Some(package.into()))],
        )
        .expect("getAppTasks must answer");
    let Value::List(Some(tasks)) = &out.reply[0] else {
        panic!("getAppTasks must return a task list, got {:?}", out.reply);
    };
    tasks.clone()
}

#[test]
fn get_app_tasks_returns_the_callers_task_binders_only() {
    let shared = shared_state();
    let tasks = app_tasks(&shared, PKG);
    assert_eq!(tasks.len(), 1);
    let Value::Binder(Some(id)) = tasks[0] else {
        panic!("a real task is an IAppTask binder, got {:?}", tasks[0]);
    };
    assert_ne!(id.0, 0);
    assert_eq!(
        shared
            .lock()
            .unwrap()
            .activities
            .iter()
            .filter(|a| a.token == TOKEN && !a.finished)
            .count(),
        1
    );
    assert!(app_tasks(&shared, "com.example.unrelated").is_empty());
}

fn call_app_task(
    task: &mut AppTaskService,
    code: u32,
) -> (i32, Parcel) {
    let mut data = Parcel::new();
    let mut reply = Parcel::new();
    assert!(
        task.raw_transact("android.app.IAppTask", code, &mut data, &mut reply)
            .expect("IAppTask transact must answer")
    );
    reply.set_data_position(0);
    let exception = read_exception(&mut reply).expect("read exception header");
    (exception, reply)
}

#[test]
fn app_task_get_task_info_returns_a_decodable_recent_task_info() {
    let shared = shared_state();
    let task_id = shared
        .lock()
        .unwrap()
        .activities
        .iter()
        .find(|a| a.token == TOKEN)
        .expect("adopted activity")
        .task_id;
    assert!(task_id > 0);
    let mut task = AppTaskService::new(Arc::clone(&shared), task_id);
    let (exception, mut reply) = call_app_task(&mut task, 2);
    assert_eq!(exception, NO_EXCEPTION);
    assert_eq!(reply.read_int32().unwrap(), 1, "the out TaskInfo is present");
    let info = parcelable::read_payload(parcelable::RECENT_TASK_INFO_CLASS, &mut reply)
        .expect("RecentTaskInfo must decode");
    reply
        .enforce_no_data_avail()
        .expect("RecentTaskInfo consumes the whole payload");
    assert_eq!(info.class(), Some(parcelable::RECENT_TASK_INFO_CLASS));
    assert_eq!(info.field(0), Some(&Value::Int(task_id)));
    assert_eq!(info.field(7), Some(&Value::Int(task_id)));
    assert_eq!(info.field(9), Some(&Value::Bool(true)));
}

#[test]
fn app_task_finish_and_remove_task_and_missing_task_errors() {
    let shared = shared_state();
    let task_id = shared
        .lock()
        .unwrap()
        .activities
        .iter()
        .find(|a| a.token == TOKEN)
        .expect("adopted activity")
        .task_id;
    let mut task = AppTaskService::new(Arc::clone(&shared), task_id);
    let (exception, _) = call_app_task(&mut task, 1);
    assert_eq!(exception, NO_EXCEPTION);
    {
        let state = shared.lock().unwrap();
        assert!(state.pending_lifecycle_calls.iter().any(|call| {
            call.token == TOKEN
                && call.method == "scheduleTransaction"
                && call.item == (ClientTransactionItem::DestroyActivity { finished: true })
        }));
    }
    let mut service = AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(&shared),
        Wiring::default(),
    );
    let deliveries = service.take_lifecycle_deliveries();
    assert!(
        deliveries.iter().any(|d| d.method == "scheduleTransaction"
            && d.interface == "android.app.IApplicationThread"),
        "the destroy transaction is queued for the guest app thread"
    );
    shared
        .lock()
        .unwrap()
        .activity_destroyed(TOKEN)
        .expect("guest acknowledges destroy");
    assert_eq!(
        shared.lock().unwrap().lifecycle_of(TOKEN),
        Some(ActivityLifecycle::Destroyed)
    );
    assert!(app_tasks(&shared, PKG).is_empty());
    let (exception, _) = call_app_task(&mut task, 1);
    assert_eq!(exception, EX_ILLEGAL_ARGUMENT);
    let (exception, _) = call_app_task(&mut task, 2);
    assert_eq!(exception, EX_ILLEGAL_ARGUMENT);
    for code in [3, 4, 5] {
        let (exception, _) = call_app_task(&mut task, code);
        assert_eq!(exception, EX_UNSUPPORTED_OPERATION);
    }
}

fn token(tag: u32, wire: u64) -> u64 {
    GUEST_TAG | (u64::from(tag) << 34) | wire
}

fn process_state(tags: &[u32]) -> AtmsState {
    let mut atms = AtmsState::new();
    for &tag in tags {
        let package = "dev.acos.fixtures.apptasks";
        atms.process_started(tag, package, 10_000 + tag as i32, 0);
        let seq = 1 + i64::from(tag);
        atms.attach_application_for(tag, token(tag, 0x10), seq, package);
        atms.finish_attach_application_for(tag, seq)
            .expect("finish attach");
    }
    atms
}

fn resumed_in_task(atms: &mut AtmsState, tok: u64, class: &str, task_id: i32) {
    let package = "dev.acos.fixtures.apptasks";
    atms.ensure_activity(tok, class);
    atms.transition(tok, Transition::Create).expect("create");
    atms.transition(tok, Transition::Start).expect("start");
    atms.activity_resumed(tok, true).expect("resume");
    atms.activities
        .iter_mut()
        .find(|a| a.token == tok)
        .expect("record")
        .task_id = task_id;
    atms.ams.activities.push(ActivityEntry {
        token: tok,
        package: package.into(),
        class: class.into(),
        task_id,
        finished: false,
        reused: false,
    });
}

#[test]
fn remove_task_resumes_the_lower_task_in_the_same_process() {
    let mut atms = process_state(&[0]);
    let lower = token(0, 0xa1);
    let upper = token(0, 0xb1);
    resumed_in_task(&mut atms, lower, "MainActivity", 10);
    resumed_in_task(&mut atms, upper, "SecondActivity", 11);
    atms.ams.tasks.push(Task {
        id: 10,
        activities: vec![lower],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 11,
        activities: vec![upper],
        ..Task::default()
    });
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(11));
    let calls: Vec<(u32, u64, ClientTransactionItem)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(|call| (call.tag, call.token, call.item.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                0,
                upper,
                ClientTransactionItem::PauseActivity { finished: true, user_leaving: false, auto_entering_pip: false }
            ),
            (0, lower, ClientTransactionItem::ResumeActivity),
            (
                0,
                upper,
                ClientTransactionItem::DestroyActivity { finished: true }
            ),
        ],
        "pause the resumed top, resume the lower task, then destroy the top"
    );
    assert!(atms
        .activities
        .iter()
        .find(|a| a.token == upper)
        .expect("upper")
        .finished);
    assert!(!atms
        .activities
        .iter()
        .find(|a| a.token == lower)
        .expect("lower")
        .finished);
    assert_eq!(atms.tops.get(&0), Some(&lower));
}

#[test]
fn remove_task_destroys_a_multi_process_task_without_a_stray_resume() {
    let mut atms = process_state(&[0, 1]);
    let bottom = token(0, 0xa2);
    let top = token(1, 0xb2);
    resumed_in_task(&mut atms, bottom, "ProcAActivity", 20);
    resumed_in_task(&mut atms, top, "ProcBActivity", 20);
    atms.ams.tasks.push(Task {
        id: 20,
        activities: vec![bottom, top],
        ..Task::default()
    });
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(20));
    let calls: Vec<(u32, u64, ClientTransactionItem)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(|call| (call.tag, call.token, call.item.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                0,
                bottom,
                ClientTransactionItem::DestroyActivity { finished: true }
            ),
            (
                1,
                top,
                ClientTransactionItem::PauseActivity { finished: true, user_leaving: false, auto_entering_pip: false }
            ),
            (
                1,
                top,
                ClientTransactionItem::DestroyActivity { finished: true }
            ),
        ],
        "destroy non-resumed activities bottom-up, pause the resumed top, then destroy it"
    );
}

#[test]
fn remove_task_of_a_background_task_resumes_nothing() {
    let mut atms = process_state(&[0]);
    let background = token(0, 0xa4);
    let foreground = token(0, 0xb4);
    resumed_in_task(&mut atms, background, "BackgroundActivity", 40);
    atms.transition(background, Transition::Pause)
        .expect("pause background");
    atms.transition(background, Transition::Stop)
        .expect("stop background");
    resumed_in_task(&mut atms, foreground, "ForegroundActivity", 41);
    atms.ams.tasks.push(Task {
        id: 40,
        activities: vec![background],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 41,
        activities: vec![foreground],
        ..Task::default()
    });
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(40));
    let calls: Vec<(u32, u64, ClientTransactionItem)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(|call| (call.tag, call.token, call.item.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![(
            0,
            background,
            ClientTransactionItem::DestroyActivity { finished: true }
        )],
        "removing a background task must not pause or resume the foreground task"
    );
    assert_eq!(atms.tops.get(&0), Some(&foreground));
}

#[test]
fn remove_task_finds_a_live_activity_below_a_finished_top_entry() {
    let mut atms = process_state(&[0]);
    let lower = token(0, 0xa5);
    let dead = token(0, 0xd5);
    let upper = token(0, 0xb5);
    resumed_in_task(&mut atms, lower, "LowerActivity", 50);
    resumed_in_task(&mut atms, upper, "UpperActivity", 51);
    atms.ensure_activity(dead, "DeadActivity");
    atms.transition(dead, Transition::Create).expect("create dead");
    atms.transition(dead, Transition::Destroy).expect("destroy dead");
    {
        let record = atms
            .activities
            .iter_mut()
            .find(|a| a.token == dead)
            .expect("dead record");
        record.task_id = 50;
        record.finished = true;
    }
    atms.ams.activities.push(ActivityEntry {
        token: dead,
        package: "dev.acos.fixtures.apptasks".into(),
        class: "DeadActivity".into(),
        task_id: 50,
        finished: true,
        reused: false,
    });
    atms.ams.tasks.push(Task {
        id: 50,
        activities: vec![lower, dead],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 51,
        activities: vec![upper],
        ..Task::default()
    });
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(51));
    let calls: Vec<(u32, u64, ClientTransactionItem)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(|call| (call.tag, call.token, call.item.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                0,
                upper,
                ClientTransactionItem::PauseActivity { finished: true, user_leaving: false, auto_entering_pip: false }
            ),
            (0, lower, ClientTransactionItem::ResumeActivity),
            (
                0,
                upper,
                ClientTransactionItem::DestroyActivity { finished: true }
            ),
        ],
        "skip a finished top entry and resume the live activity beneath it"
    );
    assert_eq!(atms.tops.get(&0), Some(&lower));
}

#[test]
fn remove_task_clears_result_links_into_the_removed_task() {
    let mut atms = process_state(&[0, 1]);
    let caller = token(0, 0xa3);
    let callee = token(1, 0xb3);
    let other = token(0, 0xc3);
    resumed_in_task(&mut atms, caller, "CallerActivity", 30);
    resumed_in_task(&mut atms, callee, "CalleeActivity", 30);
    resumed_in_task(&mut atms, other, "OtherActivity", 31);
    atms.ams.tasks.push(Task {
        id: 30,
        activities: vec![caller, callee],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 31,
        activities: vec![other],
        ..Task::default()
    });
    {
        let record = atms
            .activities
            .iter_mut()
            .find(|a| a.token == callee)
            .expect("callee");
        record.result_to = caller;
        record.request_code = 5;
    }
    atms.activities
        .iter_mut()
        .find(|a| a.token == other)
        .expect("other")
        .result_to = caller;
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(30));
    for neighbor in [caller, callee, other] {
        assert_eq!(
            atms.activities
                .iter()
                .find(|a| a.token == neighbor)
                .expect("record")
                .result_to,
            0,
            "no result link may point into the removed task"
        );
    }
    atms.pending_lifecycle_calls.clear();
    atms.activity_destroyed(callee).expect("destroy callee");
    atms.activity_destroyed(caller).expect("destroy caller");
    assert!(
        atms.pending_lifecycle_calls.is_empty(),
        "a destroyed activity must not receive a result"
    );
}

fn collect_parcelable_codes(parcelable: &Parcelable, out: &mut Vec<i32>) {
    if let Parcelable::Ordered { class, values } = parcelable {
        if class == acos_services::client_transaction::RESULT_INFO {
            if let Some(Value::Int(code)) = values.get(2) {
                out.push(*code);
            }
        }
        for item in values {
            collect_result_codes(item, out);
        }
    }
}

fn collect_result_codes(value: &Value, out: &mut Vec<i32>) {
    match value {
        Value::TypedObject(parcelable)
        | Value::NamedParcelable(parcelable)
        | Value::Parcelable(parcelable) => collect_parcelable_codes(parcelable, out),
        Value::List(Some(items)) => {
            for item in items {
                collect_result_codes(item, out);
            }
        }
        Value::Cond { values, .. } => {
            for item in values {
                collect_result_codes(item, out);
            }
        }
        _ => {}
    }
}

#[test]
fn remove_task_cancels_a_cross_task_result() {
    let mut atms = process_state(&[0]);
    let caller = token(0, 0xa6);
    let child = token(0, 0xb6);
    resumed_in_task(&mut atms, caller, "CallerActivity", 60);
    resumed_in_task(&mut atms, child, "ChildActivity", 61);
    atms.ams.tasks.push(Task {
        id: 60,
        activities: vec![caller],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 61,
        activities: vec![child],
        ..Task::default()
    });
    {
        let record = atms
            .activities
            .iter_mut()
            .find(|a| a.token == child)
            .expect("child");
        record.result_to = caller;
        record.request_code = 5;
        record.result_code = -1;
    }
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(61));
    let calls: Vec<(u32, u64, ClientTransactionItem)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(|call| (call.tag, call.token, call.item.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![
            (
                0,
                child,
                ClientTransactionItem::PauseActivity { finished: true, user_leaving: false, auto_entering_pip: false }
            ),
            (0, caller, ClientTransactionItem::ResumeActivity),
            (
                0,
                child,
                ClientTransactionItem::DestroyActivity { finished: true }
            ),
        ],
        "the canceled result must ride the caller's single resume, not add a second one"
    );
    let caller_calls: Vec<_> = atms
        .pending_lifecycle_calls
        .iter()
        .filter(|call| call.token == caller)
        .collect();
    assert_eq!(caller_calls.len(), 1, "caller resumes exactly once");
    let mut codes = Vec::new();
    for arg in &caller_calls[0].args {
        collect_result_codes(arg, &mut codes);
    }
    assert_eq!(codes, vec![0], "cross-task result is RESULT_CANCELED");
    assert!(atms
        .activities
        .iter()
        .find(|a| a.token == child)
        .expect("child record")
        .result_delivered);
}

#[test]
fn remove_task_drops_a_background_cross_task_result_without_resuming_or_stealing_top() {
    let mut atms = process_state(&[0]);
    let caller = token(0, 0xa7);
    let child = token(0, 0xb7);
    let foreground = token(0, 0xc7);
    resumed_in_task(&mut atms, caller, "BackgroundCaller", 70);
    atms.transition(caller, Transition::Pause).expect("pause caller");
    atms.transition(caller, Transition::Stop).expect("stop caller");
    resumed_in_task(&mut atms, child, "BackgroundChild", 71);
    atms.transition(child, Transition::Pause).expect("pause child");
    atms.transition(child, Transition::Stop).expect("stop child");
    resumed_in_task(&mut atms, foreground, "ForegroundActivity", 72);
    atms.ams.tasks.push(Task {
        id: 70,
        activities: vec![caller],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 71,
        activities: vec![child],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 72,
        activities: vec![foreground],
        ..Task::default()
    });
    {
        let record = atms
            .activities
            .iter_mut()
            .find(|a| a.token == child)
            .expect("child");
        record.result_to = caller;
        record.request_code = 5;
        record.result_code = -1;
    }
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(71));
    let calls: Vec<(u32, u64, ClientTransactionItem)> = atms
        .pending_lifecycle_calls
        .iter()
        .map(|call| (call.tag, call.token, call.item.clone()))
        .collect();
    assert_eq!(
        calls,
        vec![(
            0,
            child,
            ClientTransactionItem::DestroyActivity { finished: true }
        )],
        "background removal must not resume the background caller"
    );
    assert_eq!(atms.tops.get(&0), Some(&foreground));
    let caller_record = atms
        .activities
        .iter()
        .find(|a| a.token == caller)
        .expect("caller");
    assert!(!caller_record.resumed);
    assert_eq!(caller_record.lifecycle, ActivityLifecycle::Stopped);
    let child_record = atms
        .activities
        .iter()
        .find(|a| a.token == child)
        .expect("child");
    assert_eq!(child_record.result_to, 0, "no late background result delivery");
    assert!(!child_record.result_delivered);
}

#[test]
fn remove_task_never_resumes_a_destroyed_cross_task_caller() {
    let mut atms = process_state(&[0]);
    let caller = token(0, 0xa8);
    let child = token(0, 0xb8);
    let foreground = token(0, 0xc8);
    resumed_in_task(&mut atms, caller, "DeadCaller", 80);
    atms.transition(caller, Transition::Pause).expect("pause caller");
    atms.transition(caller, Transition::Stop).expect("stop caller");
    atms.transition(caller, Transition::Destroy)
        .expect("destroy caller");
    {
        let record = atms
            .activities
            .iter_mut()
            .find(|a| a.token == caller)
            .expect("caller");
        record.finished = true;
    }
    resumed_in_task(&mut atms, child, "ChildActivity", 81);
    resumed_in_task(&mut atms, foreground, "ForegroundActivity", 82);
    atms.ams.tasks.push(Task {
        id: 80,
        activities: vec![caller],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 81,
        activities: vec![child],
        ..Task::default()
    });
    atms.ams.tasks.push(Task {
        id: 82,
        activities: vec![foreground],
        ..Task::default()
    });
    {
        let record = atms
            .activities
            .iter_mut()
            .find(|a| a.token == child)
            .expect("child");
        record.result_to = caller;
        record.request_code = 5;
    }
    atms.pending_lifecycle_calls.clear();

    assert!(atms.remove_task(81));
    assert!(
        atms.pending_lifecycle_calls
            .iter()
            .all(|call| call.token != caller),
        "a destroyed caller must never be resumed"
    );
    assert_eq!(atms.tops.get(&0), Some(&foreground));
    let child_record = atms
        .activities
        .iter()
        .find(|a| a.token == child)
        .expect("child");
    assert_eq!(child_record.result_to, 0);
    assert!(!child_record.result_delivered);
}
