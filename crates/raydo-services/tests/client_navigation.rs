//! `IActivityClientController` navigation queries and task placement.

use std::sync::{Arc, Mutex};

use raydo_parcel::BinderId;
use raydo_services::ams::{
    DeclaredComponent, IntentFacts, PackageRecord, START_SUCCESS,
};
use raydo_services::atms::{
    ActivityLifecycle, AtmsInterface, AtmsService, AtmsState,
};
use raydo_services::host::{CallResult, ServiceObject, Wiring};
use raydo_services::value::{Parcelable, Value};

const PKG: &str = "dev.raydo.navigation";
const MAIN: &str = "dev.raydo.navigation.MainActivity";
const SECOND: &str = "dev.raydo.navigation.SecondActivity";
const GUEST_TAG: u64 = 1 << 32;

fn attached() -> AtmsState {
    let mut atms = AtmsState::new();
    atms.set_primary_activity(PKG, MAIN);
    atms.attach_application(0x1000, 7, PKG);
    atms.finish_attach_application(7).expect("finish attach");
    atms
}

fn component(class: &str) -> DeclaredComponent {
    DeclaredComponent {
        package: PKG.into(),
        class: class.into(),
        exported: true,
        permission: None,
        launch_mode: 0,
        filters: Vec::new(),
    }
}

fn controller(state: &Arc<Mutex<AtmsState>>) -> AtmsService {
    AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(state),
        Wiring::default(),
    )
}

fn method(name: &str) -> raydo_aidl::MethodInfo {
    raydo_aidl::lookup_by_name("android.app.IActivityClientController", name)
        .unwrap_or_else(|| panic!("IActivityClientController.{name} is in the image tables"))
        .clone()
}

fn call(service: &mut AtmsService, name: &str, args: &[Value]) -> raydo_services::Result<CallResult> {
    service.call(
        "android.app.IActivityClientController",
        &method(name),
        args,
    )
}

fn binder(id: u64) -> Value {
    Value::Binder(Some(BinderId(id)))
}

fn two_activity_task() -> (Arc<Mutex<AtmsState>>, AtmsService, u64, u64) {
    let mut atms = attached();
    atms.ams.manifests.packages.push(PackageRecord {
        package: PKG.into(),
        uid: 10042,
        activities: vec![component(MAIN), component(SECOND)],
        ..PackageRecord::default()
    });
    let state = Arc::new(Mutex::new(atms));
    let mut service = controller(&state);
    let main = GUEST_TAG | 0x21;
    call(&mut service, "activityResumed", &[binder(main), Value::Bool(true)])
        .expect("primary activity adopts");
    let task_id = state.lock().unwrap().ams.tasks[0].id;
    let code = state
        .lock()
        .unwrap()
        .start_activity_in_task(task_id, &IntentFacts::explicit(PKG, SECOND))
        .expect("second activity starts in the same task");
    assert_eq!(code, START_SUCCESS);
    let second = GUEST_TAG | 0x22;
    let mut app = raydo_services::pms::AppInfo::hello_views_fallback("/data/app/base.apk".as_ref());
    app.package_name = PKG.into();
    let activity = raydo_services::pms::ActivityInfo {
        name: SECOND.into(),
        package_name: PKG.into(),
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
    state
        .lock()
        .unwrap()
        .take_launch_for_process(0, PKG, &app, &activity, BinderId(second))
        .expect("encode launch")
        .expect("the session sends the launch");
    call(&mut service, "activityResumed", &[binder(second), Value::Bool(true)])
        .expect("second activity adopts");
    (state, service, main, second)
}

#[test]
fn navigation_queries_answer_from_the_task_stack() {
    let (state, mut service, main, second) = two_activity_task();

    let reply = call(
        &mut service,
        "shouldUpRecreateTask",
        &[binder(second), Value::string(PKG)],
    )
    .expect("same affinity");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);
    let reply = call(
        &mut service,
        "shouldUpRecreateTask",
        &[binder(second), Value::string("dev.raydo.other")],
    )
    .expect("different affinity");
    assert_eq!(reply.reply, vec![Value::Bool(true)]);
    let reply = call(
        &mut service,
        "shouldUpRecreateTask",
        &[binder(GUEST_TAG | 0x29), Value::string(PKG)],
    )
    .expect("unknown token");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);

    let reply = call(&mut service, "isTopOfTask", &[binder(second)]).expect("top");
    assert_eq!(reply.reply, vec![Value::Bool(true)]);
    let reply = call(&mut service, "isTopOfTask", &[binder(main)]).expect("below top");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);

    let reply = call(&mut service, "willActivityBeVisible", &[binder(main)])
        .expect("visible below");
    assert_eq!(reply.reply, vec![Value::Bool(true)]);
    let reply = call(
        &mut service,
        "willActivityBeVisible",
        &[binder(GUEST_TAG | 0x29)],
    )
    .expect("unknown");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);

    let reply = call(
        &mut service,
        "moveActivityTaskToBack",
        &[binder(second), Value::Bool(false)],
    )
    .expect("non-root refused");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);
    let reply = call(
        &mut service,
        "moveActivityTaskToBack",
        &[binder(main), Value::Bool(false)],
    )
    .expect("root moves");
    assert_eq!(reply.reply, vec![Value::Bool(true)]);

    let dest = IntentFacts::explicit(PKG, MAIN).to_parcelable();
    let reply = call(
        &mut service,
        "navigateUpTo",
        &[
            binder(second),
            Value::TypedObject(dest),
            Value::Str(None),
            Value::Int(0),
            Value::TypedObject(Parcelable::Null),
        ],
    )
    .expect("navigate up to the activity below");
    assert_eq!(reply.reply, vec![Value::Bool(true)]);
    assert!(state
        .lock()
        .unwrap()
        .activities
        .iter()
        .any(|record| record.token == second && record.finished));
}

#[test]
fn release_activity_instance_destroys_a_stopped_activity() {
    let state = Arc::new(Mutex::new(attached()));
    let mut service = controller(&state);
    let token = GUEST_TAG | 0x31;
    call(&mut service, "activityResumed", &[binder(token), Value::Bool(true)])
        .expect("resume adopts");

    let reply = call(&mut service, "releaseActivityInstance", &[binder(token)])
        .expect("resumed is not destroyable");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);
    call(&mut service, "activityPaused", &[binder(token)]).expect("pause");
    let reply = call(&mut service, "releaseActivityInstance", &[binder(token)])
        .expect("paused is not destroyable");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);
    call(
        &mut service,
        "activityStopped",
        &[
            binder(token),
            Value::TypedObject(Parcelable::Null),
            Value::TypedObject(Parcelable::Null),
            Value::Str(None),
        ],
    )
    .expect("stop");
    assert_eq!(
        state.lock().unwrap().activities[0].lifecycle,
        ActivityLifecycle::Stopped
    );
    let reply = call(&mut service, "releaseActivityInstance", &[binder(token)])
        .expect("stopped activity is destroyable");
    assert_eq!(reply.reply, vec![Value::Bool(true)]);
    let reply = call(
        &mut service,
        "releaseActivityInstance",
        &[binder(GUEST_TAG | 0x39)],
    )
    .expect("unknown");
    assert_eq!(reply.reply, vec![Value::Bool(false)]);
}
