//! Wire tests for `android.app.IActivityClientController.getCallingPackage`
//! (API 34 transaction code 26).
//!
//! Mirrors AOSP `ActivityClientController.getCallingPackage`:
//! - resolves `token` to a live activity record owned by the caller;
//! - follows `result_to` to the live calling activity record;
//! - returns the caller's package name (nullable UTF-16 string);
//! - never substitutes the callee package or any caller-supplied value.

use std::sync::{Arc, Mutex};

use raydo_parcel::binder::BinderId;
use raydo_parcel::registry::pop_calling_identity;
use raydo_parcel::{push_calling_identity, Parcel};
use raydo_services::atms::{
    ActivityLifecycle, AtmsInterface, AtmsService, AtmsState, PRIMARY_PROCESS_TAG,
};
use raydo_services::host::{ServiceObject, Wiring};
use raydo_services::ServiceHost;

const CLIENT_CONTROLLER: &str = "android.app.IActivityClientController";
const GET_CALLING_PACKAGE: u32 = 26;

const GUEST_TAG: u64 = 1 << 32;
const PROC_SHIFT: u32 = 34;

const PKG_CALLER: &str = "com.example.caller";
const PKG_CALLEE: &str = "com.example.callee";
const PKG_OTHER: &str = "com.example.other";
const PKG_LAUNCH_RECORD: &str = "com.example.launchrecord";

const UID_CALLER: i32 = 10_192;
const PID_CALLER: i32 = 4101;
const UID_CALLEE: i32 = 10_193;
const PID_CALLEE: i32 = 4102;
const UID_OTHER: i32 = 10_194;
const PID_OTHER: i32 = 4103;

const TAG_CALLER: u32 = PRIMARY_PROCESS_TAG;
const TAG_CALLEE: u32 = 1;
const TAG_OTHER: u32 = 2;

const TOKEN_CALLER: u64 = GUEST_TAG | ((TAG_CALLER as u64) << PROC_SHIFT) | 0x10;
const TOKEN_CALLEE: u64 = GUEST_TAG | ((TAG_CALLEE as u64) << PROC_SHIFT) | 0x20;
const TOKEN_OTHER: u64 = GUEST_TAG | ((TAG_OTHER as u64) << PROC_SHIFT) | 0x30;

struct IdentityGuard;

impl IdentityGuard {
    fn push(uid: i32, pid: i32) -> Self {
        push_calling_identity(uid as u32, pid);
        Self
    }
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        pop_calling_identity();
    }
}

fn setup_host() -> (ServiceHost, Arc<Mutex<AtmsState>>, BinderId) {
    let mut host = ServiceHost::new();
    raydo_services::registry::install(&mut host);
    let controller_binder = host
        .aux(CLIENT_CONTROLLER)
        .expect("IActivityClientController registered");
    let state = {
        let obj = host
            .ensure("android.app.IActivityTaskManager")
            .expect("IActivityTaskManager registered");
        obj.as_any_mut()
            .and_then(|any| any.downcast_mut::<AtmsService>())
            .expect("AtmsService")
            .shared_state()
    };
    {
        let mut s = state.lock().unwrap();
        s.set_primary_package(PKG_CALLER);
        s.process_started(TAG_CALLER, PKG_CALLER, UID_CALLER, PID_CALLER);
        s.process_started(TAG_CALLEE, PKG_CALLEE, UID_CALLEE, PID_CALLEE);
        s.process_started(TAG_OTHER, PKG_OTHER, UID_OTHER, PID_OTHER);

        s.ensure_activity(TOKEN_CALLER, "com.example.caller.MainActivity");
        s.ams.register_adopted_activity(
            TOKEN_CALLER,
            PKG_CALLER,
            "com.example.caller.MainActivity",
        );

        s.ensure_activity(TOKEN_CALLEE, "com.example.callee.TargetActivity");
        s.ams.register_adopted_activity(
            TOKEN_CALLEE,
            PKG_CALLEE,
            "com.example.callee.TargetActivity",
        );
        s.note_result_route(TOKEN_CALLEE, TOKEN_CALLER, 7, None);

        s.ensure_activity(TOKEN_OTHER, "com.example.other.OtherActivity");
        s.ams.register_adopted_activity(
            TOKEN_OTHER,
            PKG_OTHER,
            "com.example.other.OtherActivity",
        );
    }
    (host, state, controller_binder)
}

fn call_get_calling_package_wire(
    host: &mut ServiceHost,
    controller: BinderId,
    uid: i32,
    pid: i32,
    token: Option<u64>,
    trailing_forged_pkg: Option<&str>,
) -> Option<String> {
    let _guard = IdentityGuard::push(uid, pid);
    let mut data = Parcel::new();
    data.write_interface_token(CLIENT_CONTROLLER).expect("token");
    data.write_strong_binder_opt(token.map(BinderId));
    if let Some(forged) = trailing_forged_pkg {
        data.write_string16_opt(Some(forged)).expect("forged");
    }
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(controller, GET_CALLING_PACKAGE, &mut data, &mut reply, 0)
        .expect("getCallingPackage wire call must succeed");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception header"), 0);
    reply.read_string16().expect("nullable calling package")
}

#[test]
fn aidl_table_maps_code_26_to_get_calling_package() {
    let method = raydo_aidl::lookup_by_name(CLIENT_CONTROLLER, "getCallingPackage")
        .expect("getCallingPackage must exist in AIDL table");
    assert_eq!(method.code, GET_CALLING_PACKAGE);
}

#[test]
fn for_result_caller_across_packages_returns_caller_not_callee() {
    let (mut host, state, controller) = setup_host();

    let got = call_get_calling_package_wire(
        &mut host,
        controller,
        UID_CALLEE,
        PID_CALLEE,
        Some(TOKEN_CALLEE),
        Some("com.evil.spoofed"),
    );
    assert_eq!(got.as_deref(), Some(PKG_CALLER));

    // When the caller's AMS activity entry names a different package than its
    // process record, the activity record's package wins.
    {
        let mut s = state.lock().unwrap();
        s.ams
            .activities
            .iter_mut()
            .find(|a| a.token == TOKEN_CALLER)
            .unwrap()
            .package = PKG_LAUNCH_RECORD.to_string();
    }
    let got = call_get_calling_package_wire(
        &mut host,
        controller,
        UID_CALLEE,
        PID_CALLEE,
        Some(TOKEN_CALLEE),
        None,
    );
    assert_eq!(got.as_deref(), Some(PKG_LAUNCH_RECORD));

    // Reverse direction: secondary package calls primary package for result.
    {
        let mut s = state.lock().unwrap();
        s.note_result_route(TOKEN_CALLER, TOKEN_OTHER, 9, None);
    }
    let got = call_get_calling_package_wire(
        &mut host,
        controller,
        UID_CALLER,
        PID_CALLER,
        Some(TOKEN_CALLER),
        None,
    );
    assert_eq!(got.as_deref(), Some(PKG_OTHER));
}

#[test]
fn ordinary_launch_and_self_reference_return_null() {
    let (mut host, state, controller) = setup_host();

    // Ordinary launch (result_to == 0).
    let got = call_get_calling_package_wire(
        &mut host,
        controller,
        UID_OTHER,
        PID_OTHER,
        Some(TOKEN_OTHER),
        Some(PKG_OTHER),
    );
    assert_eq!(got, None);

    // Self-reference (result_to == token) never reports the callee as its own caller.
    {
        let mut s = state.lock().unwrap();
        s.note_result_route(TOKEN_OTHER, TOKEN_OTHER, 1, None);
    }
    let got = call_get_calling_package_wire(
        &mut host,
        controller,
        UID_OTHER,
        PID_OTHER,
        Some(TOKEN_OTHER),
        None,
    );
    assert_eq!(got, None);
}

#[test]
fn missing_null_finished_and_destroyed_tokens_return_null() {
    let (mut host, state, controller) = setup_host();

    // Null binder.
    assert_eq!(
        call_get_calling_package_wire(&mut host, controller, UID_CALLEE, PID_CALLEE, None, None),
        None
    );

    // Unknown token in caller's own process tag.
    let unknown = GUEST_TAG | ((TAG_CALLEE as u64) << PROC_SHIFT) | 0x999;
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(unknown),
            None
        ),
        None
    );

    // Finished callee token.
    {
        let mut s = state.lock().unwrap();
        s.activities
            .iter_mut()
            .find(|a| a.token == TOKEN_CALLEE)
            .unwrap()
            .finished = true;
    }
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Destroyed callee token.
    {
        let mut s = state.lock().unwrap();
        let rec = s
            .activities
            .iter_mut()
            .find(|a| a.token == TOKEN_CALLEE)
            .unwrap();
        rec.finished = false;
        rec.lifecycle = ActivityLifecycle::Destroyed;
    }
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );
}

#[test]
fn removed_caller_returns_null_without_leaking_ams_history() {
    // Case 1: caller removed from ATMS activities while AMS history still has it.
    let (mut host, state, controller) = setup_host();
    state
        .lock()
        .unwrap()
        .activities
        .retain(|a| a.token != TOKEN_CALLER);
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Case 2: caller marked finished.
    let (mut host, state, controller) = setup_host();
    state
        .lock()
        .unwrap()
        .activities
        .iter_mut()
        .find(|a| a.token == TOKEN_CALLER)
        .unwrap()
        .finished = true;
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Case 3: caller marked destroyed.
    let (mut host, state, controller) = setup_host();
    state
        .lock()
        .unwrap()
        .activities
        .iter_mut()
        .find(|a| a.token == TOKEN_CALLER)
        .unwrap()
        .lifecycle = ActivityLifecycle::Destroyed;
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Case 4: caller process died (AMS history still retains the record).
    let (mut host, state, controller) = setup_host();
    state.lock().unwrap().process_died(TAG_CALLER);
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Case 5: caller task removed.
    let (mut host, state, controller) = setup_host();
    let caller_task_id = state.lock().unwrap().task_for_token(TOKEN_CALLER);
    assert!(caller_task_id >= 0);
    {
        let mut s = state.lock().unwrap();
        let callee = s
            .activities
            .iter_mut()
            .find(|a| a.token == TOKEN_CALLEE)
            .unwrap();
        callee.task_id = caller_task_id + 1;
        assert!(s.remove_task(caller_task_id));
    }
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Case 6: caller activity exists but has no package metadata.
    let mut state = AtmsState::new();
    state.process_started(TAG_CALLEE, PKG_CALLEE, UID_CALLEE, PID_CALLEE);
    state.process_started(TAG_OTHER, "", UID_OTHER, PID_OTHER);
    state.ensure_activity(TOKEN_OTHER, "UnknownCaller");
    state.ensure_activity(TOKEN_CALLEE, "TargetActivity");
    state.note_result_route(TOKEN_CALLEE, TOKEN_OTHER, 1, None);
    let state = Arc::new(Mutex::new(state));
    let mut service = AtmsService::new(AtmsInterface::ClientController, state, Wiring::default());
    let method = raydo_aidl::lookup_by_name(CLIENT_CONTROLLER, "getCallingPackage")
        .unwrap()
        .clone();
    let _guard = IdentityGuard::push(UID_CALLEE, PID_CALLEE);
    let result = service
        .call(
            CLIENT_CONTROLLER,
            &method,
            &[raydo_services::value::Value::Binder(Some(BinderId(TOKEN_CALLEE)))],
        )
        .expect("call succeeds");
    assert_eq!(result.reply, vec![raydo_services::value::Value::Str(None)]);
}

#[test]
fn inaccessible_token_does_not_disclose_caller_identity() {
    let (mut host, state, controller) = setup_host();

    // Unrelated third app querying callee's token.
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_OTHER,
            PID_OTHER,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Caller app itself querying callee's token.
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLER,
            PID_CALLER,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Same UID, different PID.
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_OTHER,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Different UID, same PID.
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_OTHER,
            PID_CALLEE,
            Some(TOKEN_CALLEE),
            None
        ),
        None
    );

    // Token belonging to an unknown process tag.
    let unknown_tag_token = GUEST_TAG | (9u64 << PROC_SHIFT) | 0x44;
    {
        let mut s = state.lock().unwrap();
        s.ensure_activity(unknown_tag_token, "ForeignActivity");
        s.note_result_route(unknown_tag_token, TOKEN_CALLER, 3, None);
    }
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(unknown_tag_token),
            None
        ),
        None
    );

    // Unattributed process record (uid=0, pid=0) rejects a non-zero caller.
    let unattributed_token = GUEST_TAG | (4u64 << PROC_SHIFT) | 0x55;
    {
        let mut s = state.lock().unwrap();
        s.process_started(4, "com.example.unattributed", 0, 0);
        s.ensure_activity(unattributed_token, "UnattributedActivity");
        s.note_result_route(unattributed_token, TOKEN_CALLER, 4, None);
    }
    assert_eq!(
        call_get_calling_package_wire(
            &mut host,
            controller,
            UID_CALLEE,
            PID_CALLEE,
            Some(unattributed_token),
            None
        ),
        None
    );
}
