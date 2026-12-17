use std::sync::{Arc, Mutex};

use acos_aidl::MethodInfo;
use acos_parcel::{BinderId, Parcel};
use acos_services::atms::{
    ActivityLifecycle, AppTaskService, AtmsInterface, AtmsService, AtmsState, ClientTransactionItem,
};
use acos_services::exception::{
    read_exception, EX_ILLEGAL_ARGUMENT, EX_UNSUPPORTED_OPERATION, NO_EXCEPTION,
};
use acos_services::host::{ServiceObject, Wiring};
use acos_services::parcelable;
use acos_services::value::Value;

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
