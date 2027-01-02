//! Round 2 CTS fixes: input permission and error behavior, multiwindow
//! fullscreen callbacks, lock task state, VR mode answers, and soft notes.

use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};

use raydo_parcel::registry::pop_calling_identity;
use raydo_parcel::{push_calling_identity, BinderId};
use raydo_services::ams::PackageRecord;
use raydo_services::atms::{AtmsInterface, AtmsService, AtmsState};
use raydo_services::exception::{
    EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_NULL_POINTER, EX_SECURITY,
    EX_UNSUPPORTED_OPERATION,
};
use raydo_services::host::{CallResult, PendingDelivery, ServiceObject, Wiring};
use raydo_services::input_channel::{InputMessage, LoopbackConsumer};
use raydo_services::misc::{InputService, InputState};
use raydo_services::permissions::PermissionStore;
use raydo_services::pms::PmsState;
use raydo_services::value::{Parcelable, Value};
use raydo_services::window_session::input_dispatch::InputDispatch;
use raydo_services::ServiceError;

const GUEST_TAG: u64 = 1 << 32;
const CLIENT_CONTROLLER: &str = "android.app.IActivityClientController";
const ACTIVITY_TASK_MANAGER: &str = "android.app.IActivityTaskManager";
const ACTIVITY_MANAGER: &str = "android.app.IActivityManager";
const INPUT_MANAGER: &str = "android.hardware.input.IInputManager";

const APP_UID: u32 = 10_123;
const APP_PID: i32 = 4_001;
const APP_PKG: &str = "dev.acos.fixtures.ctsround2";

const LOCK_PKG: &str = "dev.acos.fixtures.locktask";
const LOCK_CLASS: &str = "dev.acos.fixtures.locktask.MainActivity";
const LOCK_UID: u32 = 10_240;
const LOCK_PID: i32 = 4_400;

struct IdentityGuard;

impl IdentityGuard {
    fn push(uid: u32, pid: i32) -> Self {
        push_calling_identity(uid, pid);
        Self
    }
}

impl Drop for IdentityGuard {
    fn drop(&mut self) {
        let _ = pop_calling_identity();
    }
}

fn assert_android_error(result: raydo_services::Result<CallResult>, code: i32, needle: &str) {
    match result {
        Err(ServiceError::Android {
            code: got,
            message,
        }) => {
            assert_eq!(got, code, "message: {message}");
            assert!(
                message.contains(needle),
                "expected {needle:?} in {message:?}"
            );
        }
        other => panic!("expected Android({code}) containing {needle:?}, got {other:?}"),
    }
}

fn binder(id: u64) -> Value {
    Value::Binder(Some(BinderId(id)))
}

fn input_call(
    service: &mut InputService,
    name: &str,
    args: &[Value],
) -> raydo_services::Result<CallResult> {
    let method = raydo_aidl::lookup_by_name(INPUT_MANAGER, name)
        .unwrap_or_else(|| panic!("{INPUT_MANAGER}.{name} is in the image tables"))
        .clone();
    service.call(INPUT_MANAGER, &method, args)
}

fn input_with_permissions(grants: &[&str]) -> (Arc<Mutex<InputState>>, InputService) {
    let state = Arc::new(Mutex::new(InputState::new()));
    let mut store = PermissionStore::for_package(APP_PKG, &[]);
    for grant in grants {
        store.grant(grant);
    }
    let service = InputService::new(Arc::clone(&state))
        .with_permissions(Some(Arc::new(Mutex::new(store))));
    (state, service)
}

#[test]
fn input_permission_denials_match_android_messages() {
    let _identity = IdentityGuard::push(APP_UID, APP_PID);
    let (_, mut service) = input_with_permissions(&[]);
    assert_android_error(
        input_call(&mut service, "isInTabletMode", &[]),
        EX_SECURITY,
        "Requires TABLET_MODE permission",
    );
    assert_android_error(
        input_call(
            &mut service,
            "registerTabletModeChangedListener",
            &[binder(0x100)],
        ),
        EX_SECURITY,
        "Requires TABLET_MODE_LISTENER permission",
    );
    assert_android_error(
        input_call(&mut service, "tryPointerSpeed", &[Value::Int(1)]),
        EX_SECURITY,
        "Requires SET_POINTER_SPEED permission",
    );
    assert_android_error(
        input_call(&mut service, "cancelCurrentTouch", &[]),
        EX_SECURITY,
        "Requires MONITOR_INPUT permission",
    );
    assert_android_error(
        input_call(&mut service, "pilferPointers", &[binder(0x100)]),
        EX_SECURITY,
        "Requires MONITOR_INPUT permission",
    );
    for name in [
        "addPortAssociation",
        "removePortAssociation",
        "addUniqueIdAssociation",
        "removeUniqueIdAssociation",
    ] {
        assert_android_error(
            input_call(&mut service, name, &[Value::Str(Some("port".into()))]),
            EX_SECURITY,
            "Requires ASSOCIATE_INPUT_DEVICE_TO_DISPLAY permission",
        );
    }
}

#[test]
fn input_tablet_listener_validation_and_duplicate_pid() {
    let _identity = IdentityGuard::push(APP_UID, APP_PID);
    let (_, mut service) = input_with_permissions(&["android.permission.TABLET_MODE"]);
    let result = input_call(&mut service, "isInTabletMode", &[]).expect("tablet mode");
    assert_eq!(result.reply, vec![Value::Int(0)]);
    assert_android_error(
        input_call(&mut service, "registerTabletModeChangedListener", &[]),
        EX_NULL_POINTER,
        "event must not be null",
    );
    input_call(
        &mut service,
        "registerTabletModeChangedListener",
        &[binder(0x200)],
    )
    .expect("first listener");
    assert_android_error(
        input_call(
            &mut service,
            "registerTabletModeChangedListener",
            &[binder(0x201)],
        ),
        EX_ILLEGAL_STATE,
        "The calling process has already registered a TabletModeChangedListener.",
    );
    {
        let _other = IdentityGuard::push(APP_UID, APP_PID + 1);
        input_call(
            &mut service,
            "registerTabletModeChangedListener",
            &[binder(0x202)],
        )
        .expect("other pid listener");
    }
    assert_eq!(service.drain_unsupported(), Vec::new());
}

#[test]
fn input_pointer_speed_and_icon_validation() {
    let _identity = IdentityGuard::push(APP_UID, APP_PID);
    let (state, mut service) =
        input_with_permissions(&["android.permission.SET_POINTER_SPEED"]);
    assert_android_error(
        input_call(&mut service, "tryPointerSpeed", &[Value::Int(8)]),
        EX_ILLEGAL_ARGUMENT,
        "speed out of range",
    );
    assert_android_error(
        input_call(&mut service, "tryPointerSpeed", &[Value::Int(-8)]),
        EX_ILLEGAL_ARGUMENT,
        "speed out of range",
    );
    input_call(&mut service, "tryPointerSpeed", &[Value::Int(3)]).expect("speed 3");
    assert_eq!(state.lock().unwrap().pointer_speed, 3);
    let notes = service.drain_unsupported();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].method, "tryPointerSpeed");

    assert_android_error(
        input_call(&mut service, "setPointerIconType", &[Value::Int(-1)]),
        EX_ILLEGAL_ARGUMENT,
        "Use setCustomPointerIcon to set custom pointers",
    );
    input_call(&mut service, "setPointerIconType", &[Value::Int(1000)]).expect("icon type");
    assert_eq!(state.lock().unwrap().pointer_icon_type, 1000);
    assert_android_error(
        input_call(
            &mut service,
            "setCustomPointerIcon",
            &[Value::TypedObject(Parcelable::Null)],
        ),
        EX_NULL_POINTER,
        "icon must not be null",
    );
    input_call(
        &mut service,
        "setCustomPointerIcon",
        &[Value::TypedObject(Parcelable::ordered(
            "android.view.PointerIcon",
            vec![Value::Int(0)],
        ))],
    )
    .expect("custom icon");
    assert_eq!(state.lock().unwrap().pointer_icon_type, -1);
    assert_eq!(service.drain_unsupported().len(), 2);
}

#[test]
fn input_associations_store_and_require_permission() {
    let _identity = IdentityGuard::push(APP_UID, APP_PID);
    let (state, mut service) = input_with_permissions(&[
        "android.permission.ASSOCIATE_INPUT_DEVICE_TO_DISPLAY",
        "android.permission.MONITOR_INPUT",
    ]);
    assert_android_error(
        input_call(&mut service, "addPortAssociation", &[]),
        EX_NULL_POINTER,
        "inputPort must not be null",
    );
    input_call(
        &mut service,
        "addPortAssociation",
        &[Value::Str(Some("usb-1".into())), Value::Int(3)],
    )
    .expect("add port");
    assert_eq!(state.lock().unwrap().port_associations.get("usb-1"), Some(&3));
    input_call(
        &mut service,
        "removePortAssociation",
        &[Value::Str(Some("usb-1".into()))],
    )
    .expect("remove port");
    assert!(state.lock().unwrap().port_associations.is_empty());

    assert_android_error(
        input_call(
            &mut service,
            "addUniqueIdAssociation",
            &[Value::Str(Some("usb-1".into()))],
        ),
        EX_NULL_POINTER,
        "displayUniqueId must not be null",
    );
    input_call(
        &mut service,
        "addUniqueIdAssociation",
        &[
            Value::Str(Some("usb-1".into())),
            Value::Str(Some("display-7".into())),
        ],
    )
    .expect("add unique id");
    assert_eq!(
        state.lock().unwrap().unique_id_associations.get("usb-1"),
        Some(&"display-7".to_string())
    );
    input_call(
        &mut service,
        "removeUniqueIdAssociation",
        &[Value::Str(Some("usb-1".into()))],
    )
    .expect("remove unique id");
    assert!(state.lock().unwrap().unique_id_associations.is_empty());
    let association_notes = service.drain_unsupported();
    assert_eq!(
        association_notes
            .iter()
            .map(|note| note.method.as_str())
            .collect::<Vec<_>>(),
        vec![
            "addPortAssociation",
            "removePortAssociation",
            "addUniqueIdAssociation",
            "removeUniqueIdAssociation",
        ]
    );

    assert_android_error(
        input_call(&mut service, "pilferPointers", &[]),
        EX_NULL_POINTER,
        "inputChannelToken must not be null",
    );
    input_call(&mut service, "pilferPointers", &[binder(0x500)]).expect("pilfer");
    input_call(&mut service, "cancelCurrentTouch", &[]).expect("cancel");
    let notes = service.drain_unsupported();
    assert_eq!(
        notes
            .iter()
            .map(|note| note.method.as_str())
            .collect::<Vec<_>>(),
        vec!["pilferPointers", "cancelCurrentTouch"]
    );
}

#[test]
fn input_pointer_capture_publishes_capture_messages() {
    let _identity = IdentityGuard::push(APP_UID, APP_PID);
    let token_a = BinderId(0x7101);
    let token_b = BinderId(0x7102);
    let mut input = InputDispatch::new();
    input.register_window(token_a, "Surface(name=a)").expect("a");
    input.register_window(token_b, "Surface(name=b)").expect("b");
    let mut guest_a = LoopbackConsumer::new(input.duplicate_client_fd(token_a).expect("fd a"));
    let mut guest_b = LoopbackConsumer::new(input.duplicate_client_fd(token_b).expect("fd b"));
    for guest in [&mut guest_a, &mut guest_b] {
        match guest.recv().expect("recv").expect("message") {
            InputMessage::TouchMode {
                in_touch_mode: true,
                ..
            } => {}
            other => panic!("expected TOUCH_MODE(true), got {other:?}"),
        }
    }
    let input = Arc::new(Mutex::new(input));
    let mut service = InputService::new(Arc::new(Mutex::new(InputState::new())))
        .with_input(Arc::clone(&input));
    assert_android_error(
        input_call(
            &mut service,
            "requestPointerCapture",
            &[Value::Binder(None), Value::Bool(true)],
        ),
        EX_NULL_POINTER,
        "event must not be null",
    );
    input_call(
        &mut service,
        "requestPointerCapture",
        &[binder(token_a.0), Value::Bool(true)],
    )
    .expect("capture a");
    match guest_a.recv().expect("recv").expect("message") {
        InputMessage::Capture {
            pointer_capture_enabled: true,
            ..
        } => {}
        other => panic!("expected CAPTURE(true) for a, got {other:?}"),
    }
    input_call(
        &mut service,
        "requestPointerCapture",
        &[binder(token_b.0), Value::Bool(true)],
    )
    .expect("capture b");
    match guest_a.recv().expect("recv").expect("message") {
        InputMessage::Capture {
            pointer_capture_enabled: false,
            ..
        } => {}
        other => panic!("expected CAPTURE(false) for a, got {other:?}"),
    }
    match guest_b.recv().expect("recv").expect("message") {
        InputMessage::Capture {
            pointer_capture_enabled: true,
            ..
        } => {}
        other => panic!("expected CAPTURE(true) for b, got {other:?}"),
    }
    input_call(
        &mut service,
        "requestPointerCapture",
        &[binder(token_b.0), Value::Bool(false)],
    )
    .expect("release b");
    match guest_b.recv().expect("recv").expect("message") {
        InputMessage::Capture {
            pointer_capture_enabled: false,
            ..
        } => {}
        other => panic!("expected CAPTURE(false) for b, got {other:?}"),
    }
    assert_eq!(service.drain_unsupported(), Vec::new());
    input_call(
        &mut service,
        "requestPointerCapture",
        &[binder(0xDEAD), Value::Bool(true)],
    )
    .expect("unknown token");
    let notes = service.drain_unsupported();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].method, "requestPointerCapture");
}

fn atms_service(interface: AtmsInterface, state: &Arc<Mutex<AtmsState>>) -> AtmsService {
    AtmsService::new(interface, Arc::clone(state), Wiring::default())
}

fn atms_call(
    service: &mut AtmsService,
    descriptor: &str,
    name: &str,
    args: &[Value],
) -> raydo_services::Result<CallResult> {
    let method = raydo_aidl::lookup_by_name(descriptor, name)
        .unwrap_or_else(|| panic!("{descriptor}.{name} is in the image tables"))
        .clone();
    service.call(descriptor, &method, args)
}

fn lock_state(launch_mode: i32, allowlisted: bool) -> Arc<Mutex<AtmsState>> {
    let mut state = AtmsState::new();
    state.top_process = Some(Arc::new(AtomicU32::new(0)));
    state.set_primary_activity(LOCK_PKG, LOCK_CLASS);
    state.process_started(0, LOCK_PKG, LOCK_UID as i32, LOCK_PID);
    state.attach_application(0x1000, 7, LOCK_PKG);
    state.finish_attach_application(7).expect("finish attach");
    state.ams.manifests.packages.push(PackageRecord {
        package: LOCK_PKG.to_string(),
        uid: LOCK_UID as i32,
        ..Default::default()
    });
    state
        .ams
        .manifests
        .activity_lock_task_modes
        .insert((LOCK_PKG.to_string(), LOCK_CLASS.to_string()), launch_mode);
    if allowlisted {
        state.lock_task_packages.push(LOCK_PKG.to_string());
    }
    Arc::new(Mutex::new(state))
}

fn resume_primary(service: &mut AtmsService, token: u64) {
    atms_call(
        service,
        CLIENT_CONTROLLER,
        "activityResumed",
        &[binder(token), Value::Bool(true)],
    )
    .expect("activityResumed");
}

fn resume_result(service: &mut AtmsService, token: u64) -> CallResult {
    let mut result = atms_call(
        service,
        CLIENT_CONTROLLER,
        "activityResumed",
        &[binder(token), Value::Bool(true)],
    )
    .expect("activityResumed");
    result
        .deliveries
        .retain(|delivery| delivery.method != "scheduleTransaction");
    result
}

fn enter_animation_state() -> (
    Arc<Mutex<AtmsState>>,
    Arc<Mutex<raydo_services::wms::WmsState>>,
) {
    let mut state = AtmsState::new();
    state.top_process = Some(Arc::new(AtomicU32::new(0)));
    state.set_primary_activity(LOCK_PKG, LOCK_CLASS);
    state.process_started(0, LOCK_PKG, LOCK_UID as i32, LOCK_PID);
    state.attach_application(0x1000, 7, LOCK_PKG);
    state.finish_attach_application(7).expect("finish attach");
    let wms = Arc::new(Mutex::new(raydo_services::wms::WmsState::new_with_insets(
        raydo_services::wms::InsetsMode::Carve,
    )));
    state.wms = Some(Arc::clone(&wms));
    (Arc::new(Mutex::new(state)), wms)
}

fn assert_enter_animation_delivery(delivery: &PendingDelivery, token: u64) {
    assert_eq!(delivery.target, BinderId(0x1000));
    assert_eq!(delivery.interface, "android.app.IApplicationThread");
    assert_eq!(delivery.method, "scheduleEnterAnimationComplete");
    let mut data = delivery.data.clone();
    data.set_data_position(0);
    data.enforce_interface("android.app.IApplicationThread")
        .expect("delivery interface token");
    assert_eq!(
        data.read_strong_binder().expect("delivery token"),
        Some(BinderId(token))
    );
}

fn remote_callback_result(mut delivery: PendingDelivery) -> i32 {
    delivery.data.set_data_position(0);
    delivery
        .data
        .enforce_interface("android.os.IRemoteCallback")
        .expect("callback interface");
    assert_eq!(delivery.data.read_int32().expect("presence"), 1);
    let bundle = raydo_services::parcelable::read_bundle(&mut delivery.data)
        .expect("bundle")
        .expect("some bundle");
    match bundle.get("result") {
        Some(Value::Int(result)) => *result,
        other => panic!("expected int result, got {other:?}"),
    }
}

#[test]
fn request_multiwindow_fullscreen_callbacks_and_state() {
    let state = lock_state(0, false);
    let mut service = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x123;
    resume_primary(&mut service, token);
    let callback = GUEST_TAG | 0x900;

    let result = atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "requestMultiwindowFullscreen",
        &[binder(token), Value::Int(1), binder(callback)],
    )
    .expect("enter fullscreen");
    assert_eq!(result.deliveries.len(), 1);
    let delivery = result.deliveries.into_iter().next().unwrap();
    assert_eq!(delivery.target, BinderId(callback));
    assert_eq!(delivery.interface, "android.os.IRemoteCallback");
    assert_eq!(delivery.code, 1);
    assert_eq!(delivery.method, "sendResult");
    assert_eq!(remote_callback_result(delivery), 0);
    {
        let guard = state.lock().unwrap();
        assert_eq!(guard.activities[0].windowing_mode, 1);
        assert_eq!(guard.activities[0].restore_windowing_mode, 1);
    }

    let result = atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "requestMultiwindowFullscreen",
        &[binder(token), Value::Int(0), binder(callback)],
    )
    .expect("exit fullscreen");
    assert_eq!(result.deliveries.len(), 1);
    let delivery = result.deliveries.into_iter().next().unwrap();
    assert_eq!(remote_callback_result(delivery), 0);
    {
        let guard = state.lock().unwrap();
        assert_eq!(guard.activities[0].windowing_mode, 1);
        assert_eq!(guard.activities[0].restore_windowing_mode, -1);
    }

    let result = atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "requestMultiwindowFullscreen",
        &[binder(token), Value::Int(0), binder(callback)],
    )
    .expect("exit without history");
    assert_eq!(result.deliveries.len(), 1);
    let delivery = result.deliveries.into_iter().next().unwrap();
    assert_eq!(remote_callback_result(delivery), 1);

    {
        let mut guard = state.lock().unwrap();
        guard.activities[0].windowing_mode = 2;
    }
    let result = atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "requestMultiwindowFullscreen",
        &[binder(token), Value::Int(0), binder(callback)],
    )
    .expect("pinned approved");
    assert_eq!(result.deliveries.len(), 1);
    let delivery = result.deliveries.into_iter().next().unwrap();
    assert_eq!(remote_callback_result(delivery), 0);

    {
        let mut guard = state.lock().unwrap();
        guard.activities[0].windowing_mode = 1;
        guard.activities[0].restore_windowing_mode = 1;
    }
    resume_primary(&mut service, GUEST_TAG | 0x999);
    let result = atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "requestMultiwindowFullscreen",
        &[binder(token), Value::Int(0), binder(callback)],
    )
    .expect("not top focused");
    assert_eq!(result.deliveries.len(), 1);
    let delivery = result.deliveries.into_iter().next().unwrap();
    assert_eq!(remote_callback_result(delivery), 2);

    let result = atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "requestMultiwindowFullscreen",
        &[binder(GUEST_TAG | 0x777), Value::Int(1), binder(callback)],
    )
    .expect("unknown token");
    assert!(result.deliveries.is_empty());
}

#[test]
fn lock_task_allowlisted_app_starts_and_stops_locked_mode() {
    let _identity = IdentityGuard::push(LOCK_UID, LOCK_PID);
    let state = lock_state(0, true);
    let mut service = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x123;
    resume_primary(&mut service, token);
    let mut am = atms_service(AtmsInterface::ActivityManager, &state);

    assert_eq!(
        atms_call(&mut am, ACTIVITY_MANAGER, "getLockTaskModeState", &[])
            .unwrap()
            .reply,
        vec![Value::Int(0)]
    );
    atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "startLockTaskModeByToken",
        &[binder(token)],
    )
    .expect("start locked");
    assert_eq!(
        atms_call(&mut am, ACTIVITY_MANAGER, "getLockTaskModeState", &[])
            .unwrap()
            .reply,
        vec![Value::Int(1)]
    );
    assert_eq!(
        atms_call(&mut am, ACTIVITY_MANAGER, "isInLockTaskMode", &[])
            .unwrap()
            .reply,
        vec![Value::Bool(true)]
    );
    {
        let guard = state.lock().unwrap();
        assert_eq!(guard.lock_task_mode, 1);
        assert_eq!(guard.lock_task_uid, LOCK_UID as i32);
    }

    {
        let _other = IdentityGuard::push(LOCK_UID + 1, LOCK_PID + 1);
        assert_android_error(
            atms_call(
                &mut service,
                CLIENT_CONTROLLER,
                "stopLockTaskModeByToken",
                &[binder(token)],
            ),
            EX_SECURITY,
            "Invalid uid, expected",
        );
    }
    assert_android_error(
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "stopLockTaskModeByToken",
            &[Value::Binder(None)],
        ),
        EX_ILLEGAL_ARGUMENT,
        "can't stop LockTask for null task",
    );
    atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "stopLockTaskModeByToken",
        &[binder(token)],
    )
    .expect("stop locked");
    assert_eq!(
        atms_call(&mut am, ACTIVITY_MANAGER, "getLockTaskModeState", &[])
            .unwrap()
            .reply,
        vec![Value::Int(0)]
    );
    atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "stopLockTaskModeByToken",
        &[binder(token)],
    )
    .expect("stop while none");
    assert!(service.drain_unsupported().is_empty());
}

#[test]
fn lock_task_manifest_never_ignored_and_pinnable_asks_prompt() {
    let _identity = IdentityGuard::push(LOCK_UID, LOCK_PID);
    let never = lock_state(1, false);
    let mut never_client = atms_service(AtmsInterface::ClientController, &never);
    let mut never_am = atms_service(AtmsInterface::ActivityManager, &never);
    let token = GUEST_TAG | 0x123;
    resume_primary(&mut never_client, token);
    atms_call(
        &mut never_client,
        CLIENT_CONTROLLER,
        "startLockTaskModeByToken",
        &[binder(token)],
    )
    .expect("never mode");
    assert_eq!(
        atms_call(
            &mut never_am,
            ACTIVITY_MANAGER,
            "getLockTaskModeState",
            &[]
        )
        .unwrap()
        .reply,
        vec![Value::Int(0)]
    );
    assert!(never_client.drain_unsupported().is_empty());

    let pinnable = lock_state(0, false);
    let mut pinnable_client = atms_service(AtmsInterface::ClientController, &pinnable);
    let mut pinnable_am = atms_service(AtmsInterface::ActivityManager, &pinnable);
    resume_primary(&mut pinnable_client, token);
    atms_call(
        &mut pinnable_client,
        CLIENT_CONTROLLER,
        "startLockTaskModeByToken",
        &[binder(token)],
    )
    .expect("pinnable prompt");
    assert_eq!(
        atms_call(
            &mut pinnable_am,
            ACTIVITY_MANAGER,
            "getLockTaskModeState",
            &[]
        )
        .unwrap()
        .reply,
        vec![Value::Int(0)]
    );
    let notes = pinnable_client.drain_unsupported();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].method, "startLockTaskModeByToken");

    let always = lock_state(2, false);
    let mut always_client = atms_service(AtmsInterface::ClientController, &always);
    let mut always_am = atms_service(AtmsInterface::ActivityManager, &always);
    resume_primary(&mut always_client, token);
    atms_call(
        &mut always_client,
        CLIENT_CONTROLLER,
        "startLockTaskModeByToken",
        &[binder(token)],
    )
    .expect("always mode");
    assert_eq!(
        atms_call(
            &mut always_am,
            ACTIVITY_MANAGER,
            "getLockTaskModeState",
            &[]
        )
        .unwrap()
        .reply,
        vec![Value::Int(1)]
    );
}

#[test]
fn lock_task_system_caller_pins_and_permission_is_checked() {
    let _identity = IdentityGuard::push(LOCK_UID, LOCK_PID);
    let state = lock_state(0, true);
    let mut client = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x123;
    resume_primary(&mut client, token);
    let task_id = state.lock().unwrap().activities[0].task_id;
    let mut atms = atms_service(AtmsInterface::ActivityTaskManager, &state);
    assert_android_error(
        atms_call(
            &mut atms,
            ACTIVITY_TASK_MANAGER,
            "startSystemLockTaskMode",
            &[Value::Int(task_id)],
        ),
        EX_SECURITY,
        "MANAGE_ACTIVITY_TASKS",
    );
    state
        .lock()
        .unwrap()
        .granted_permissions
        .push("android.permission.MANAGE_ACTIVITY_TASKS".into());
    atms_call(
        &mut atms,
        ACTIVITY_TASK_MANAGER,
        "startSystemLockTaskMode",
        &[Value::Int(task_id)],
    )
    .expect("system pin");
    {
        let guard = state.lock().unwrap();
        assert_eq!(guard.lock_task_mode, 2);
        assert_eq!(guard.lock_task_uid, 0);
    }
    atms_call(
        &mut atms,
        ACTIVITY_TASK_MANAGER,
        "stopSystemLockTaskMode",
        &[],
    )
    .expect("system unpin");
    assert_eq!(
        atms_call(
            &mut atms,
            ACTIVITY_TASK_MANAGER,
            "getLockTaskModeState",
            &[]
        )
        .unwrap()
        .reply,
        vec![Value::Int(0)]
    );

    let _system = IdentityGuard::push(1_000, 100);
    atms_call(
        &mut client,
        CLIENT_CONTROLLER,
        "startLockTaskModeByToken",
        &[binder(token)],
    )
    .expect("app locked");
    assert_eq!(
        atms_call(&mut atms, ACTIVITY_TASK_MANAGER, "getLockTaskModeState", &[])
            .unwrap()
            .reply,
        vec![Value::Int(1)]
    );
    atms_call(
        &mut atms,
        ACTIVITY_TASK_MANAGER,
        "stopSystemLockTaskMode",
        &[],
    )
    .expect("stop system on locked");
    assert_eq!(
        atms_call(&mut atms, ACTIVITY_TASK_MANAGER, "getLockTaskModeState", &[])
            .unwrap()
            .reply,
        vec![Value::Int(1)]
    );
}

#[test]
fn lock_task_packages_update_permission_and_auto_lock() {
    let _identity = IdentityGuard::push(LOCK_UID, LOCK_PID);
    let state = lock_state(3, false);
    let mut client = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x123;
    resume_primary(&mut client, token);
    let mut atms = atms_service(AtmsInterface::ActivityTaskManager, &state);
    assert_android_error(
        atms_call(
            &mut atms,
            ACTIVITY_TASK_MANAGER,
            "updateLockTaskPackages",
            &[
                Value::Int(0),
                Value::StringArray(Some(vec![Some(LOCK_PKG.into())])),
            ],
        ),
        EX_SECURITY,
        "UPDATE_LOCK_TASK_PACKAGES",
    );
    assert_android_error(
        atms_call(
            &mut atms,
            ACTIVITY_TASK_MANAGER,
            "updateLockTaskFeatures",
            &[Value::Int(0), Value::Int(4)],
        ),
        EX_SECURITY,
        "UPDATE_LOCK_TASK_PACKAGES",
    );
    {
        let _system = IdentityGuard::push(1_000, 100);
        atms_call(
            &mut atms,
            ACTIVITY_TASK_MANAGER,
            "updateLockTaskPackages",
            &[
                Value::Int(0),
                Value::StringArray(Some(vec![Some(LOCK_PKG.into())])),
            ],
        )
        .expect("update packages");
        atms_call(
            &mut atms,
            ACTIVITY_TASK_MANAGER,
            "updateLockTaskFeatures",
            &[Value::Int(0), Value::Int(4)],
        )
        .expect("update features");
    }
    {
        let guard = state.lock().unwrap();
        assert_eq!(guard.lock_task_packages, vec![LOCK_PKG.to_string()]);
        assert_eq!(guard.lock_task_features, 4);
        assert_eq!(guard.lock_task_mode, 1);
    }
    {
        let _system = IdentityGuard::push(1_000, 100);
        atms_call(
            &mut atms,
            ACTIVITY_TASK_MANAGER,
            "updateLockTaskPackages",
            &[Value::Int(0), Value::StringArray(Some(Vec::new()))],
        )
        .expect("clear packages");
    }
    assert_eq!(state.lock().unwrap().lock_task_mode, 0);
}

fn vr_state() -> Arc<Mutex<AtmsState>> {
    let mut state = AtmsState::new();
    state.top_process = Some(Arc::new(AtomicU32::new(0)));
    state.set_primary_activity(LOCK_PKG, LOCK_CLASS);
    state.attach_application(0x1000, 7, LOCK_PKG);
    state.finish_attach_application(7).expect("finish attach");
    let mut pms = PmsState::new();
    pms.features.set("android.hardware.vr.high_performance", true);
    state.ams.pms = Some(Arc::new(Mutex::new(pms)));
    Arc::new(Mutex::new(state))
}

fn component(package: &str) -> Value {
    Value::TypedObject(Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some(package.to_string())),
            Value::Str(Some("MainActivity".into())),
        ],
    ))
}

#[test]
fn set_vr_mode_requires_feature_and_reports_package_errors() {
    let state = lock_state(0, false);
    let mut service = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x123;
    resume_primary(&mut service, token);
    assert_android_error(
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "setVrMode",
            &[binder(token), Value::Bool(true), component("com.example.vr")],
        ),
        EX_UNSUPPORTED_OPERATION,
        "VR mode not supported on this device!",
    );
    let mut am = atms_service(AtmsInterface::ActivityManager, &state);
    assert_android_error(
        atms_call(
            &mut am,
            ACTIVITY_MANAGER,
            "isVrModePackageEnabled",
            &[component("com.example.vr")],
        ),
        EX_UNSUPPORTED_OPERATION,
        "VR mode not supported on this device!",
    );

    let vr = vr_state();
    let mut client = atms_service(AtmsInterface::ClientController, &vr);
    resume_primary(&mut client, token);
    assert_android_error(
        atms_call(
            &mut client,
            CLIENT_CONTROLLER,
            "setVrMode",
            &[binder(GUEST_TAG | 0x999), Value::Bool(true), Value::TypedObject(Parcelable::Null)],
        ),
        EX_ILLEGAL_ARGUMENT,
        "Activity token is not in a root task",
    );
    let result = atms_call(
        &mut client,
        CLIENT_CONTROLLER,
        "setVrMode",
        &[binder(token), Value::Bool(true), component("com.example.vr")],
    )
    .expect("missing vr package");
    assert_eq!(result.reply, vec![Value::Int(-1)]);
    let result = atms_call(
        &mut client,
        CLIENT_CONTROLLER,
        "setVrMode",
        &[
            binder(token),
            Value::Bool(true),
            component("dev.acos.fixtures.helloviews"),
        ],
    )
    .expect("installed vr package");
    assert_eq!(result.reply, vec![Value::Int(-2)]);
    let result = atms_call(
        &mut client,
        CLIENT_CONTROLLER,
        "setVrMode",
        &[
            binder(token),
            Value::Bool(false),
            Value::TypedObject(Parcelable::Null),
        ],
    )
    .expect("disable vr");
    assert_eq!(result.reply, vec![Value::Int(0)]);
    let notes = client.drain_unsupported();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].method, "setVrMode");

    let mut am = atms_service(AtmsInterface::ActivityManager, &vr);
    assert_android_error(
        atms_call(
            &mut am,
            ACTIVITY_MANAGER,
            "isVrModePackageEnabled",
            &[Value::TypedObject(Parcelable::Null)],
        ),
        EX_ILLEGAL_ARGUMENT,
        "packageName must not be null",
    );
    let result = atms_call(
        &mut am,
        ACTIVITY_MANAGER,
        "isVrModePackageEnabled",
        &[component("dev.acos.fixtures.helloviews")],
    )
    .expect("vr package enabled");
    assert_eq!(result.reply, vec![Value::Bool(false)]);
}

#[test]
fn client_controller_noop_calls_record_soft_notes_and_checks_permissions() {
    let _identity = IdentityGuard::push(LOCK_UID, LOCK_PID);
    let state = lock_state(0, false);
    let mut service = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x123;
    resume_primary(&mut service, token);
    for name in [
        "setShouldDockBigOverlays",
        "reportActivityFullyDrawn",
        "overridePendingTransition",
        "splashScreenAttached",
        "requestCompatCameraControl",
    ] {
        let args: Vec<Value> = match name {
            "setShouldDockBigOverlays" => vec![binder(token), Value::Bool(true)],
            "overridePendingTransition" => vec![binder(token)],
            _ => vec![binder(token)],
        };
        atms_call(&mut service, CLIENT_CONTROLLER, name, &args)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    let notes = service.drain_unsupported();
    assert_eq!(
        notes
            .iter()
            .map(|note| note.method.as_str())
            .collect::<Vec<_>>(),
        vec![
            "setShouldDockBigOverlays",
            "reportActivityFullyDrawn",
            "overridePendingTransition",
            "splashScreenAttached",
            "requestCompatCameraControl",
        ]
    );
    atms_call(
        &mut service,
        CLIENT_CONTROLLER,
        "reportActivityFullyDrawn",
        &[binder(GUEST_TAG | 0x999)],
    )
    .expect("unknown token");
    assert!(service.drain_unsupported().is_empty());

    assert_android_error(
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "registerRemoteAnimations",
            &[binder(token), Value::TypedObject(Parcelable::Null)],
        ),
        EX_SECURITY,
        "CONTROL_REMOTE_APP_TRANSITION_ANIMATIONS",
    );
    assert_android_error(
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "unregisterRemoteAnimations",
            &[binder(token)],
        ),
        EX_SECURITY,
        "CONTROL_REMOTE_APP_TRANSITION_ANIMATIONS",
    );
    {
        let _system = IdentityGuard::push(1_000, 100);
        assert_android_error(
            atms_call(
                &mut service,
                CLIENT_CONTROLLER,
                "registerRemoteAnimations",
                &[binder(token), Value::TypedObject(Parcelable::Null)],
            ),
            EX_NULL_POINTER,
            "definition must not be null",
        );
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "registerRemoteAnimations",
            &[
                binder(token),
                Value::TypedObject(Parcelable::ordered("android.view.RemoteAnimationDefinition", vec![])),
            ],
        )
        .expect("register remote");
    }
    let notes = service.drain_unsupported();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].method, "registerRemoteAnimations");

    assert_android_error(
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "dismissKeyguard",
            &[
                binder(token),
                binder(0),
                Value::Cond {
                    present: true,
                    values: vec![Value::Int(1), Value::Str(Some("message".into()))],
                },
            ],
        ),
        EX_SECURITY,
        "SHOW_KEYGUARD_MESSAGE",
    );
    assert_android_error(
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "toggleFreeformWindowingMode",
            &[binder(GUEST_TAG | 0x999)],
        ),
        EX_ILLEGAL_ARGUMENT,
        "No activity record matching token",
    );
    state.lock().unwrap().activities[0].windowing_mode = 2;
    assert_android_error(
        atms_call(
            &mut service,
            CLIENT_CONTROLLER,
            "toggleFreeformWindowingMode",
            &[binder(token)],
        ),
        EX_ILLEGAL_STATE,
        "You can only toggle between fullscreen and freeform.",
    );
}

#[test]
fn enter_animation_complete_waits_for_first_draw_once_per_resume() {
    let (state, _wms) = enter_animation_state();
    let mut service = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x321;

    let first = resume_result(&mut service, token);
    assert!(first.deliveries.is_empty(), "the window has not drawn yet");
    let repeated = resume_result(&mut service, token);
    assert!(
        repeated.deliveries.is_empty(),
        "a repeated report must not arm a second delivery"
    );
    let delivered = state.lock().unwrap().activity_drawn(token);
    assert_eq!(delivered.len(), 1);
    assert_enter_animation_delivery(&delivered[0], token);
    assert!(
        state.lock().unwrap().activity_drawn(token).is_empty(),
        "only the first draw delivers for this resume"
    );

    atms_call(&mut service, CLIENT_CONTROLLER, "activityPaused", &[binder(token)]).expect("paused");
    let second_resume = resume_result(&mut service, token);
    assert!(second_resume.deliveries.is_empty(), "new resume waits for its draw");
    atms_call(&mut service, CLIENT_CONTROLLER, "activityPaused", &[binder(token)])
        .expect("paused before draw");
    assert!(
        state.lock().unwrap().activity_drawn(token).is_empty(),
        "a draw after pause must not deliver"
    );

    let third_resume = resume_result(&mut service, token);
    assert!(third_resume.deliveries.is_empty());
    let delivered = state.lock().unwrap().activity_drawn(token);
    assert_eq!(delivered.len(), 1);
    assert_enter_animation_delivery(&delivered[0], token);
}

#[test]
fn enter_animation_complete_delivers_at_resume_when_window_already_drawn() {
    let (state, wms) = enter_animation_state();
    let mut service = atms_service(AtmsInterface::ClientController, &state);
    let token = GUEST_TAG | 0x322;
    let mut params = raydo_wm::codec::LayoutParams::application(LOCK_PKG, LOCK_CLASS);
    params.token = Some(BinderId(token));
    let added = wms
        .lock()
        .unwrap()
        .add_to_display_as_user(BinderId(0x7001), params, 0)
        .expect("add activity window");
    wms.lock()
        .unwrap()
        .finish_drawing(added.window, 0)
        .expect("finish drawing");

    let result = resume_result(&mut service, token);
    assert_eq!(result.deliveries.len(), 1);
    assert_enter_animation_delivery(&result.deliveries[0], token);
}

#[test]
fn enter_animation_complete_waits_for_a_start_that_is_still_drawing() {
    let (state, wms) = enter_animation_state();
    let token = GUEST_TAG | 0x323;
    {
        let mut guard = state.lock().unwrap();
        guard.ensure_activity(token, LOCK_CLASS);
        let mut transaction = raydo_services::atms::ClientTransaction::default();
        transaction.push(raydo_services::atms::ClientTransactionItem::LaunchActivity {
            activity: LOCK_CLASS.into(),
        });
        transaction.push(raydo_services::atms::ClientTransactionItem::ResumeActivity);
        guard.schedule(token, transaction).expect("schedule launch");
        assert_eq!(
            guard.lifecycle_of(token),
            Some(raydo_services::atms::ActivityLifecycle::Resumed)
        );
    }
    let mut service = atms_service(AtmsInterface::ClientController, &state);
    let reported = resume_result(&mut service, token);
    assert!(
        reported.deliveries.is_empty(),
        "the start is still drawing when the resume report arrives"
    );

    let mut params = raydo_wm::codec::LayoutParams::application(LOCK_PKG, LOCK_CLASS);
    params.token = Some(BinderId(token));
    let added = wms
        .lock()
        .unwrap()
        .add_to_display_as_user(BinderId(0x7002), params, 0)
        .expect("add activity window");
    wms.lock()
        .unwrap()
        .finish_drawing(added.window, 0)
        .expect("finish drawing");
    let delivered = state.lock().unwrap().activity_drawn(token);
    assert_eq!(delivered.len(), 1);
    assert_enter_animation_delivery(&delivered[0], token);
}
