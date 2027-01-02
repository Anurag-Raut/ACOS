//! `IActivityManager.getMyMemoryState` answers the caller's own
//! `RunningAppProcessInfo` (AOSP `ActivityManagerService.getMyMemoryState`,
//! `ProcessList.fillInProcMemInfoLOSP`) instead of the structured
//! unsupported-API error. An app library (Google API client handler threads
//! call it) that gets the error dies on an uncaught exception, as it would on a
//! device whose AMS lacked the call.

use std::sync::{Arc, Mutex};

use raydo_parcel::BinderId;
use raydo_services::atms::{ActivityLifecycle, AtmsInterface, AtmsService, AtmsState};
use raydo_services::host::{ServiceObject, Wiring};
use raydo_services::value::Value;

const GUEST_TAG: u64 = 1 << 32;
const PACKAGE: &str = "dev.acos.fixtures.counter";
const OTHER_PACKAGE: &str = "dev.acos.fixtures.other";
const PRIMARY_PID: i32 = 4001;
const OTHER_PID: i32 = 4002;
const OTHER_TAG: u64 = 1;

// ActivityManager.RunningAppProcessInfo.FLAG_*.
const FLAG_CANT_SAVE_STATE: i64 = 1 << 0;
const FLAG_HAS_ACTIVITIES: i64 = 1 << 2;

fn service() -> (Arc<Mutex<AtmsState>>, AtmsService) {
    let mut state = AtmsState::new();
    state.attach_application(0x1000, 7, PACKAGE);
    state.finish_attach_application(7).expect("finish attach");
    state.process_started(0, PACKAGE, 10_001, PRIMARY_PID);
    let state = Arc::new(Mutex::new(state));
    let service = AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    (state, service)
}

fn controller(state: &Arc<Mutex<AtmsState>>) -> AtmsService {
    AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(state),
        Wiring::default(),
    )
}

fn resume(state: &Arc<Mutex<AtmsState>>, token: u64) {
    let method = raydo_aidl::lookup_by_name("android.app.IActivityClientController", "activityResumed")
        .expect("activityResumed is in the image tables")
        .clone();
    controller(state)
        .call(
            "android.app.IActivityClientController",
            &method,
            &[Value::Binder(Some(BinderId(token))), Value::Bool(true)],
        )
        .expect("activityResumed adopts a guest-tagged token");
}

fn set_lifecycle(state: &Arc<Mutex<AtmsState>>, token: u64, lifecycle: ActivityLifecycle) {
    let mut state = state.lock().unwrap();
    let record = state
        .activities
        .iter_mut()
        .find(|a| a.token == token)
        .expect("the activity record");
    record.lifecycle = lifecycle;
}

fn my_memory_state(service: &mut AtmsService, pid: i32) -> Vec<Value> {
    let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", "getMyMemoryState")
        .expect("getMyMemoryState is in the image tables")
        .clone();
    if pid != 0 {
        raydo_parcel::set_process_identity(10_001, pid);
    }
    let reply = service
        .call("android.app.IActivityManager", &method, &[])
        .expect("getMyMemoryState is answered")
        .reply;
    if pid != 0 {
        raydo_parcel::set_process_identity(0, 0);
    }
    reply
}

fn int(fields: &[Value], i: usize) -> i64 {
    i64::from(fields[i].as_int().expect("int field"))
}

fn info(reply: &[Value]) -> &[Value] {
    let Value::Cond { present, values } = &reply[0] else {
        panic!("expected the out-parameter conditional");
    };
    assert!(*present, "the out parameter is always written back");
    values[0]
        .as_parcelable()
        .and_then(|p| p.fields())
        .expect("ordered RunningAppProcessInfo fields")
}

#[test]
fn a_process_without_activities_is_cached_empty() {
    let (_state, mut service) = service();
    let reply = my_memory_state(&mut service, 0);
    let fields = info(&reply);
    assert_eq!(fields[0].as_str(), Some(PACKAGE));
    assert_eq!(int(fields, 1), i64::from(PRIMARY_PID));
    assert_eq!(int(fields, 5), 0, "no flags: the synthetic fixture record is not an activity");
    assert_eq!(int(fields, 7), 400, "IMPORTANCE_CACHED");
    assert_eq!(int(fields, 13), 19, "PROCESS_STATE_CACHED_EMPTY");
    assert_eq!(int(fields, 14), 0, "not focused");
}

#[test]
fn a_resumed_process_is_top_focused_and_has_activities() {
    let (state, mut service) = service();
    resume(&state, GUEST_TAG | 0x123);
    let reply = my_memory_state(&mut service, PRIMARY_PID);
    let fields = info(&reply);
    assert_eq!(int(fields, 5), FLAG_HAS_ACTIVITIES, "only FLAG_HAS_ACTIVITIES, never FLAG_CANT_SAVE_STATE");
    assert_eq!(int(fields, 5) & FLAG_CANT_SAVE_STATE, 0);
    assert_eq!(int(fields, 7), 100, "IMPORTANCE_FOREGROUND");
    assert_eq!(int(fields, 13), 2, "PROCESS_STATE_TOP");
    assert_eq!(int(fields, 14), 1, "the top process is focused");
}

#[test]
fn a_backgrounded_process_is_cached_and_not_focused() {
    let (state, mut service) = service();
    let token = GUEST_TAG | 0x123;
    resume(&state, token);
    set_lifecycle(&state, token, ActivityLifecycle::Stopped);
    let reply = my_memory_state(&mut service, PRIMARY_PID);
    let fields = info(&reply);
    assert_eq!(int(fields, 5), FLAG_HAS_ACTIVITIES, "a stopped activity still counts");
    assert_eq!(int(fields, 7), 400, "IMPORTANCE_CACHED");
    assert_eq!(int(fields, 13), 16, "PROCESS_STATE_CACHED_ACTIVITY");
    assert_eq!(int(fields, 14), 0, "nothing is resumed");
}

#[test]
fn finished_and_destroyed_activities_are_not_counted() {
    let (state, mut service) = service();
    let token = GUEST_TAG | 0x123;
    resume(&state, token);
    {
        let mut state = state.lock().unwrap();
        state
            .activities
            .iter_mut()
            .find(|a| a.token == token)
            .expect("the activity record")
            .finished = true;
    }
    let reply = my_memory_state(&mut service, PRIMARY_PID);
    let fields = info(&reply);
    assert_eq!(int(fields, 5), 0);
    assert_eq!(int(fields, 7), 400);
    assert_eq!(int(fields, 13), 19);
    assert_eq!(int(fields, 14), 0);

    set_lifecycle(&state, token, ActivityLifecycle::Destroyed);
    state
        .lock()
        .unwrap()
        .activities
        .iter_mut()
        .find(|a| a.token == token)
        .expect("the activity record")
        .finished = false;
    let reply = my_memory_state(&mut service, PRIMARY_PID);
    assert_eq!(int(info(&reply), 5), 0, "a destroyed activity is gone");
}

#[test]
fn only_the_top_process_is_focused() {
    let (state, mut service) = service();
    state
        .lock()
        .unwrap()
        .process_started(OTHER_TAG as u32, OTHER_PACKAGE, 10_002, OTHER_PID);
    resume(&state, GUEST_TAG | 0x123);
    resume(&state, (OTHER_TAG << 34) | GUEST_TAG | 0x77);
    let other = my_memory_state(&mut service, OTHER_PID);
    assert_eq!(info(&other)[0].as_str(), Some(OTHER_PACKAGE));
    assert_eq!(int(info(&other), 14), 1, "the later-resumed process is the top app");
    let primary = my_memory_state(&mut service, PRIMARY_PID);
    assert_eq!(info(&primary)[0].as_str(), Some(PACKAGE));
    assert_eq!(int(info(&primary), 14), 0, "a non-top process is not focused");
}

#[test]
fn an_unknown_pid_gets_the_untouched_out_parameter() {
    let (state, mut service) = service();
    resume(&state, GUEST_TAG | 0x123);
    let reply = my_memory_state(&mut service, 9_999);
    let fields = info(&reply);
    assert!(fields[0].as_str().is_none(), "no process name: AOSP leaves outState untouched");
    assert_eq!(int(fields, 1), 0, "no pid");
    assert_eq!(int(fields, 5), 0, "no flags");
    assert_eq!(
        int(fields, 7),
        100,
        "RunningAppProcessInfo() defaults to IMPORTANCE_FOREGROUND"
    );
    assert_eq!(int(fields, 13), 6, "PROCESS_STATE_IMPORTANT_FOREGROUND");
    assert_eq!(int(fields, 14), 0, "never focused");
}

#[test]
fn get_running_app_processes_reports_the_live_process() {
    let (_state, mut service) = service();
    let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", "getRunningAppProcesses")
        .expect("getRunningAppProcesses is in the image tables")
        .clone();
    let reply = service
        .call("android.app.IActivityManager", &method, &[])
        .expect("getRunningAppProcesses is answered")
        .reply;
    let Value::List(Some(items)) = &reply[0] else {
        panic!("expected a list");
    };
    assert_eq!(items.len(), 1);
    let fields = items[0]
        .as_parcelable()
        .and_then(|p| p.fields())
        .expect("ordered RunningAppProcessInfo fields");
    assert_eq!(fields[0].as_str(), Some(PACKAGE));
    assert_eq!(int(fields, 1), i64::from(PRIMARY_PID));
    assert_eq!(int(fields, 7), 400);
    assert_eq!(int(fields, 13), 19);
}
