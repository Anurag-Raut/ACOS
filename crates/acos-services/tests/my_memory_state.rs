//! `IActivityManager.getMyMemoryState` answers the caller's own
//! `RunningAppProcessInfo` (AOSP `ActivityManagerService.getMyMemoryState`,
//! `ProcessList.fillInProcMemInfoLOSP`) instead of the structured
//! unsupported-API error. An app library (Google API client handler threads
//! call it) that gets the error dies on an uncaught exception, as it would on a
//! device whose AMS lacked the call.

use std::sync::{Arc, Mutex};

use acos_parcel::BinderId;
use acos_services::atms::{AtmsInterface, AtmsService, AtmsState};
use acos_services::host::{ServiceObject, Wiring};
use acos_services::value::Value;

const GUEST_TAG: u64 = 1 << 32;
const PACKAGE: &str = "dev.acos.fixtures.counter";

fn service() -> (Arc<Mutex<AtmsState>>, AtmsService) {
    let mut state = AtmsState::new();
    state.attach_application(0x1000, 7, PACKAGE);
    state.finish_attach_application(7).expect("finish attach");
    let state = Arc::new(Mutex::new(state));
    let service = AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    (state, service)
}

fn my_memory_state(service: &mut AtmsService) -> Vec<Value> {
    let method = acos_aidl::lookup_by_name("android.app.IActivityManager", "getMyMemoryState")
        .expect("getMyMemoryState is in the image tables")
        .clone();
    service
        .call("android.app.IActivityManager", &method, &[])
        .expect("getMyMemoryState is answered")
        .reply
}

fn info(reply: &[Value]) -> &[Value] {
    let Value::Cond { present, values } = &reply[0] else {
        panic!("expected the out-parameter conditional");
    };
    assert!(*present, "the caller's process is known");
    values[0]
        .as_parcelable()
        .and_then(|p| p.fields())
        .expect("ordered RunningAppProcessInfo fields")
}

#[test]
fn a_process_without_activities_is_a_service_process() {
    let (state, mut service) = service();
    state.lock().unwrap().activities.clear();
    let reply = my_memory_state(&mut service);
    let fields = info(&reply);
    assert_eq!(fields[0].as_str(), Some(PACKAGE));
    assert_eq!(fields[7].as_int(), Some(300), "IMPORTANCE_SERVICE");
    assert_eq!(fields[13].as_int(), Some(10), "PROCESS_STATE_SERVICE");
    assert_eq!(fields[14].as_int(), Some(0), "not focused");
}

#[test]
fn a_process_with_a_resumed_activity_is_foreground() {
    let (state, mut service) = service();
    let method = acos_aidl::lookup_by_name("android.app.IActivityClientController", "activityResumed")
        .expect("activityResumed is in the image tables")
        .clone();
    let mut controller = AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(&state),
        Wiring::default(),
    );
    controller
        .call(
            "android.app.IActivityClientController",
            &method,
            &[Value::Binder(Some(BinderId(GUEST_TAG | 0x123))), Value::Bool(true)],
        )
        .expect("activityResumed adopts a guest-tagged token");
    let reply = my_memory_state(&mut service);
    let fields = info(&reply);
    assert_eq!(fields[5].as_int(), Some(1 | 4), "FLAG_FOREGROUND | FLAG_HAS_ACTIVITIES");
    assert_eq!(fields[7].as_int(), Some(100), "IMPORTANCE_FOREGROUND");
    assert_eq!(fields[13].as_int(), Some(2), "PROCESS_STATE_TOP");
    assert_eq!(fields[14].as_int(), Some(1), "focused");
}
