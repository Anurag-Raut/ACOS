//! U1: real `IActivityClientController` requested-orientation state.
//!
//! API 34 transaction codes (verified against the decoded image table):
//! * 29 `setRequestedOrientation(IBinder token, int requestedOrientation)`
//! * 30 `getRequestedOrientation(IBinder token)` -> `int`
//!
//! These tests cover the named U1 behavior: immediate getter, unspecified
//! default, two tokens, invalid caller, stale token, lock, reverse, repeated
//! requests, focus/background handling, onCreate persistence, manifest
//! seeding (string, numeric, alias, resource), resolution against display and
//! user rotation state, AIDL codes 29/30, and wire positive/negative controls.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use acos_parcel::binder::BinderId;
use acos_parcel::registry::pop_calling_identity;
use acos_parcel::{push_calling_identity, Parcel};
use acos_services::ams::ManifestDb;
use acos_services::atms::{
    is_valid_requested_orientation, ActivityLifecycle, AtmsInterface, AtmsService, AtmsState,
    OrientationTarget,
};
use acos_services::atms::{
    PRIMARY_PROCESS_TAG, SCREEN_ORIENTATION_BEHIND, SCREEN_ORIENTATION_FULL_SENSOR,
    SCREEN_ORIENTATION_FULL_USER, SCREEN_ORIENTATION_LANDSCAPE, SCREEN_ORIENTATION_LOCKED,
    SCREEN_ORIENTATION_NOSENSOR, SCREEN_ORIENTATION_PORTRAIT,
    SCREEN_ORIENTATION_REVERSE_LANDSCAPE, SCREEN_ORIENTATION_REVERSE_PORTRAIT,
    SCREEN_ORIENTATION_SENSOR, SCREEN_ORIENTATION_SENSOR_LANDSCAPE,
    SCREEN_ORIENTATION_SENSOR_PORTRAIT, SCREEN_ORIENTATION_UNSPECIFIED, SCREEN_ORIENTATION_UNSET,
    SCREEN_ORIENTATION_USER, SCREEN_ORIENTATION_USER_LANDSCAPE,
    SCREEN_ORIENTATION_USER_PORTRAIT,
};
use acos_services::exception::{
    read_exception, EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE, EX_SECURITY, NO_EXCEPTION,
};
use acos_services::host::{CallResult, ServiceObject, Wiring};
use acos_services::value::Value;
use acos_services::{Result, ServiceError, ServiceHost};

const CLIENT_CONTROLLER: &str = "android.app.IActivityClientController";
const CODE_SET_REQUESTED_ORIENTATION: u32 = 29;
const CODE_GET_REQUESTED_ORIENTATION: u32 = 30;

const GUEST_TAG: u64 = 1 << 32;
const PROC_SHIFT: u32 = 34;

const PKG_A: &str = "dev.acos.fixtures.orienta";
const PKG_B: &str = "dev.acos.fixtures.orientb";
const TAG_A: u32 = 1;
const TAG_B: u32 = 2;
const UID_A: u32 = 10_210;
const UID_B: u32 = 10_211;
const PID_A: i32 = 4310;
const PID_B: i32 = 4311;

const CLASS_A: &str = "dev.acos.fixtures.orienta.MainActivity";
const CLASS_B: &str = "dev.acos.fixtures.orientb.MainActivity";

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

fn token(tag: u32, wire: u64) -> u64 {
    GUEST_TAG | (u64::from(tag) << PROC_SHIFT) | wire
}

fn method(name: &str) -> acos_aidl::MethodInfo {
    acos_aidl::lookup_by_name(CLIENT_CONTROLLER, name)
        .unwrap_or_else(|| panic!("{CLIENT_CONTROLLER}.{name} is in the image tables"))
        .clone()
}

fn binder(id: u64) -> Value {
    Value::Binder(Some(BinderId(id)))
}

fn attached_state() -> Arc<Mutex<AtmsState>> {
    let mut state = AtmsState::new();
    state.top_process = Some(Arc::new(AtomicU32::new(0)));
    state.process_started(TAG_A, PKG_A, UID_A as i32, PID_A);
    state.attach_application_for(TAG_A, token(TAG_A, 0x100), 7, PKG_A);
    state
        .finish_attach_application_for(TAG_A, 7)
        .expect("attach A");
    state.process_started(TAG_B, PKG_B, UID_B as i32, PID_B);
    state.attach_application_for(TAG_B, token(TAG_B, 0x200), 8, PKG_B);
    state
        .finish_attach_application_for(TAG_B, 8)
        .expect("attach B");
    Arc::new(Mutex::new(state))
}

fn controller(state: &Arc<Mutex<AtmsState>>) -> AtmsService {
    AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(state),
        Wiring::default(),
    )
}

fn controller_call(
    service: &mut AtmsService,
    name: &str,
    args: &[Value],
) -> Result<CallResult> {
    service.call(CLIENT_CONTROLLER, &method(name), args)
}

fn focus(service: &mut AtmsService, token: u64) {
    controller_call(
        service,
        "activityResumed",
        &[binder(token), Value::Bool(true)],
    )
    .expect("activityResumed");
}

fn set_orientation(
    service: &mut AtmsService,
    token: u64,
    orientation: i32,
    uid: u32,
    pid: i32,
) -> Result<CallResult> {
    let _identity = IdentityGuard::push(uid, pid);
    controller_call(
        service,
        "setRequestedOrientation",
        &[binder(token), Value::Int(orientation)],
    )
}

fn get_orientation(
    service: &mut AtmsService,
    token: u64,
    uid: u32,
    pid: i32,
) -> Result<i32> {
    let _identity = IdentityGuard::push(uid, pid);
    let result = controller_call(service, "getRequestedOrientation", &[binder(token)])?;
    match result.reply.as_slice() {
        [Value::Int(value)] => Ok(*value),
        other => panic!("unexpected getRequestedOrientation reply: {other:?}"),
    }
}

fn ensure_activity(state: &Arc<Mutex<AtmsState>>, tag: u32, wire: u64, class: &str) -> u64 {
    let token = token(tag, wire);
    state.lock().unwrap().ensure_activity(token, class);
    token
}

fn pending_is_empty(state: &Arc<Mutex<AtmsState>>) -> bool {
    state.lock().unwrap().pending_orientation_targets.is_empty()
}

fn take_targets(service: &AtmsService) -> Vec<OrientationTarget> {
    service
        .orientation_targets()
        .lock()
        .unwrap()
        .drain(..)
        .collect()
}

// ----------------------------------------------------------------------
// named behavior tests
// ----------------------------------------------------------------------

#[test]
fn immediate_get_requested_orientation_returns_saved_request() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x10, CLASS_A);
    focus(&mut service, activity);

    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("default getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );

    set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_PORTRAIT,
        UID_A,
        PID_A,
    )
    .expect("set portrait");
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("immediate getter"),
        SCREEN_ORIENTATION_PORTRAIT
    );

    set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_LANDSCAPE,
        UID_A,
        PID_A,
    )
    .expect("set landscape");
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("immediate getter"),
        SCREEN_ORIENTATION_LANDSCAPE
    );

    let targets = take_targets(&service);
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].process_tag, TAG_A);
    assert_eq!(targets[0].token, activity);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_PORTRAIT);
    assert_eq!(targets[0].rotation, 0);
    assert_eq!(targets[0].generation, 1);
    assert_eq!(targets[1].process_tag, TAG_A);
    assert_eq!(targets[1].token, activity);
    assert_eq!(targets[1].requested_orientation, SCREEN_ORIENTATION_LANDSCAPE);
    assert_eq!(targets[1].rotation, 1);
    assert_eq!(targets[1].generation, 2);
    assert!(pending_is_empty(&state));
}

#[test]
fn unspecified_default_for_null_unknown_and_manifestless_tokens() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x11, CLASS_A);

    assert_eq!(
        get_orientation(&mut service, 0, UID_A, PID_A).expect("null token getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );
    assert_eq!(
        get_orientation(&mut service, 0x5555, UID_A, PID_A).expect("unknown token getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("live default getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );

    // The getter does not manufacture a target on its own.
    assert!(take_targets(&service).is_empty());
}

#[test]
fn two_tokens_keep_independent_requested_orientations() {
    let state = attached_state();
    let mut service = controller(&state);
    let first = ensure_activity(&state, TAG_A, 0x12, CLASS_A);
    let second = ensure_activity(&state, TAG_A, 0x13, "dev.acos.fixtures.orienta.OtherActivity");
    focus(&mut service, first);

    set_orientation(&mut service, first, SCREEN_ORIENTATION_PORTRAIT, UID_A, PID_A)
        .expect("set first");
    focus(&mut service, second);
    set_orientation(
        &mut service,
        second,
        SCREEN_ORIENTATION_LANDSCAPE,
        UID_A,
        PID_A,
    )
    .expect("set second");

    assert_eq!(
        get_orientation(&mut service, first, UID_A, PID_A).expect("first getter"),
        SCREEN_ORIENTATION_PORTRAIT
    );
    assert_eq!(
        get_orientation(&mut service, second, UID_A, PID_A).expect("second getter"),
        SCREEN_ORIENTATION_LANDSCAPE
    );

    // Changing the background token stores its new value and leaves the
    // foreground token's value alone.
    set_orientation(
        &mut service,
        first,
        SCREEN_ORIENTATION_REVERSE_PORTRAIT,
        UID_A,
        PID_A,
    )
    .expect("update first in background");
    assert_eq!(
        get_orientation(&mut service, first, UID_A, PID_A).expect("first getter"),
        SCREEN_ORIENTATION_REVERSE_PORTRAIT
    );
    assert_eq!(
        get_orientation(&mut service, second, UID_A, PID_A).expect("second getter"),
        SCREEN_ORIENTATION_LANDSCAPE
    );
}

#[test]
fn invalid_caller_is_rejected_with_security_exception() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x14, CLASS_A);
    focus(&mut service, activity);

    let error = set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_PORTRAIT,
        UID_B,
        PID_B,
    )
    .expect_err("foreign caller must not set orientation");
    assert_eq!(error.exception_code(), EX_SECURITY);
    assert!(
        matches!(
            &error,
            ServiceError::Android { code, message }
                if *code == EX_SECURITY && message.contains("cannot access activity token")
        ),
        "unexpected error: {error:?}"
    );
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("owner getter"),
        SCREEN_ORIENTATION_UNSPECIFIED,
        "rejected setter must not save the request"
    );

    let error = get_orientation(&mut service, activity, UID_B, PID_B)
        .expect_err("foreign caller must not read orientation");
    assert_eq!(error.exception_code(), EX_SECURITY);
    assert!(
        matches!(
            &error,
            ServiceError::Android { code, message }
                if *code == EX_SECURITY && message.contains("cannot access activity token")
        ),
        "unexpected error: {error:?}"
    );

    // Unauthenticated (0, 0) and the u32::MAX sentinel are not implicit
    // system authority: both are rejected and the state is unchanged.
    for (uid, pid) in [(0, 0), (0, PID_A), (u32::MAX, PID_A)] {
        let error = set_orientation(
            &mut service,
            activity,
            SCREEN_ORIENTATION_PORTRAIT,
            uid,
            pid,
        )
        .expect_err("unauthenticated caller must not set orientation");
        assert_eq!(error.exception_code(), EX_SECURITY);
        assert!(
            matches!(
                &error,
                ServiceError::Android { code, message }
                    if *code == EX_SECURITY && message.contains("cannot access activity token")
            ),
            "unexpected error: {error:?}"
        );
    }
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("owner getter"),
        SCREEN_ORIENTATION_UNSPECIFIED,
        "rejected setters must not save the request"
    );
}

#[test]
fn stale_finished_destroyed_and_unknown_tokens_are_rejected() {
    let state = attached_state();
    let mut service = controller(&state);
    let finished = ensure_activity(&state, TAG_A, 0x15, CLASS_A);
    let destroyed = ensure_activity(&state, TAG_B, 0x16, CLASS_B);

    {
        let mut s = state.lock().unwrap();
        let record = s
            .activities
            .iter_mut()
            .find(|a| a.token == finished)
            .expect("finished record");
        record.finished = true;
        let record = s
            .activities
            .iter_mut()
            .find(|a| a.token == destroyed)
            .expect("destroyed record");
        record.finished = false;
        record.lifecycle = ActivityLifecycle::Destroyed;
    }

    let error = set_orientation(
        &mut service,
        finished,
        SCREEN_ORIENTATION_PORTRAIT,
        UID_A,
        PID_A,
    )
    .expect_err("finished token must be rejected");
    assert_eq!(error.exception_code(), EX_ILLEGAL_STATE);
    assert!(
        matches!(
            &error,
            ServiceError::IllegalState { component, detail }
                if *component == "atms" && detail.contains("is not live")
        ),
        "unexpected error: {error:?}"
    );
    assert_eq!(
        get_orientation(&mut service, finished, UID_A, PID_A).expect("finished getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );

    let error = set_orientation(
        &mut service,
        destroyed,
        SCREEN_ORIENTATION_LANDSCAPE,
        UID_B,
        PID_B,
    )
    .expect_err("destroyed token must be rejected");
    assert_eq!(error.exception_code(), EX_ILLEGAL_STATE);
    assert!(
        matches!(
            &error,
            ServiceError::IllegalState { component, detail }
                if *component == "atms" && detail.contains("is not live")
        ),
        "unexpected error: {error:?}"
    );
    assert_eq!(
        get_orientation(&mut service, destroyed, UID_B, PID_B).expect("destroyed getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );

    let error = set_orientation(
        &mut service,
        0x7777,
        SCREEN_ORIENTATION_PORTRAIT,
        UID_A,
        PID_A,
    )
    .expect_err("unknown token must be rejected");
    assert_eq!(error.exception_code(), EX_ILLEGAL_STATE);
    assert!(
        matches!(
            &error,
            ServiceError::IllegalState { component, detail }
                if *component == "atms" && detail.contains("no activity for token")
        ),
        "unexpected error: {error:?}"
    );
    assert_eq!(
        get_orientation(&mut service, 0x7777, UID_A, PID_A).expect("unknown getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );

    let error = set_orientation(
        &mut service,
        0,
        SCREEN_ORIENTATION_PORTRAIT,
        UID_A,
        PID_A,
    )
    .expect_err("null token must be rejected on set");
    assert_eq!(error.exception_code(), EX_ILLEGAL_STATE);
    assert!(
        matches!(
            &error,
            ServiceError::IllegalState { detail, .. } if detail.contains("no activity for token")
        ),
        "unexpected error: {error:?}"
    );
}

#[test]
fn invalid_orientation_constants_are_rejected_without_saving() {
    assert!(is_valid_requested_orientation(SCREEN_ORIENTATION_UNSPECIFIED));
    assert!(is_valid_requested_orientation(SCREEN_ORIENTATION_LANDSCAPE));
    assert!(is_valid_requested_orientation(SCREEN_ORIENTATION_PORTRAIT));
    assert!(is_valid_requested_orientation(SCREEN_ORIENTATION_LOCKED));
    assert!(!is_valid_requested_orientation(SCREEN_ORIENTATION_UNSET));
    assert!(!is_valid_requested_orientation(15));

    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x17, CLASS_A);
    focus(&mut service, activity);

    for invalid in [SCREEN_ORIENTATION_UNSET, 15, 100, -100] {
        let error = set_orientation(&mut service, activity, invalid, UID_A, PID_A)
            .expect_err("invalid orientation must be rejected");
        assert_eq!(error.exception_code(), EX_ILLEGAL_ARGUMENT);
        assert!(
            matches!(
                &error,
                ServiceError::Android { code, message }
                    if *code == EX_ILLEGAL_ARGUMENT
                        && message.contains("invalid requested orientation")
            ),
            "unexpected error for {invalid}: {error:?}"
        );
        assert_eq!(
            get_orientation(&mut service, activity, UID_A, PID_A).expect("getter after reject"),
            SCREEN_ORIENTATION_UNSPECIFIED
        );
    }
    assert!(take_targets(&service).is_empty());
}

#[test]
fn locked_orientation_keeps_the_last_display_rotation() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x18, CLASS_A);
    focus(&mut service, activity);
    state.lock().unwrap().display_rotation = 1;

    set_orientation(&mut service, activity, SCREEN_ORIENTATION_LOCKED, UID_A, PID_A)
        .expect("set locked");
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("locked getter"),
        SCREEN_ORIENTATION_LOCKED
    );
    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_LOCKED);
    assert_eq!(targets[0].rotation, 1, "locked follows display rotation 1");

    state.lock().unwrap().display_rotation = 2;
    set_orientation(&mut service, activity, SCREEN_ORIENTATION_LOCKED, UID_A, PID_A)
        .expect("set locked again");
    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].rotation, 2, "locked follows the new display rotation");
    assert_eq!(targets[0].generation, 2);
}

#[test]
fn reverse_orientations_resolve_to_upside_down_and_seascape() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x19, CLASS_A);
    focus(&mut service, activity);
    {
        let mut s = state.lock().unwrap();
        s.display_rotation = 1;
        s.user_rotation = 0;
        s.accelerometer_rotation = true;
        s.sensor_rotation = Some(0);
    }

    set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_REVERSE_PORTRAIT,
        UID_A,
        PID_A,
    )
    .expect("set reverse portrait");
    set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_REVERSE_LANDSCAPE,
        UID_A,
        PID_A,
    )
    .expect("set reverse landscape");

    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("reverse getter"),
        SCREEN_ORIENTATION_REVERSE_LANDSCAPE
    );
    let targets = take_targets(&service);
    assert_eq!(targets.len(), 2);
    assert_eq!(
        targets[0].requested_orientation,
        SCREEN_ORIENTATION_REVERSE_PORTRAIT
    );
    assert_eq!(targets[0].rotation, 2);
    assert_eq!(
        targets[1].requested_orientation,
        SCREEN_ORIENTATION_REVERSE_LANDSCAPE
    );
    assert_eq!(targets[1].rotation, 3);
}

#[test]
fn orientation_resolution_matrix_uses_display_user_accelerometer_and_sensor_state() {
    let mut state = AtmsState::new();

    // Free rotation: USER/UNSPECIFIED/SENSOR use the sensor proposal.
    state.display_rotation = 0;
    state.user_rotation = 1;
    state.accelerometer_rotation = true;
    state.sensor_rotation = Some(1);
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_PORTRAIT), 0);
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_LANDSCAPE), 1);
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_REVERSE_PORTRAIT),
        2
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_REVERSE_LANDSCAPE),
        3
    );
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_LOCKED), 0);
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_UNSPECIFIED),
        1
    );
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_USER), 1);
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_SENSOR), 1);
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_FULL_SENSOR),
        1
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_NOSENSOR),
        0
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_BEHIND),
        0
    );

    // A 180-degree sensor proposal is ignored for SENSOR/UNSPECIFIED unless
    // the request allows all rotations (FULL_SENSOR/FULL_USER).
    state.display_rotation = 1;
    state.sensor_rotation = Some(2);
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_SENSOR), 1);
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_UNSPECIFIED),
        1
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_FULL_SENSOR),
        2
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_FULL_USER),
        2
    );

    // Rotation locked: UNSPECIFIED/USER use user_rotation; SENSOR still uses
    // the sensor; NOSENSOR and fixed orientations keep their own answer.
    state.display_rotation = 1;
    state.user_rotation = 0;
    state.accelerometer_rotation = false;
    state.sensor_rotation = Some(3);
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_UNSPECIFIED),
        0
    );
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_USER), 0);
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_NOSENSOR),
        0
    );
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_SENSOR), 3);
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_SENSOR_LANDSCAPE),
        3
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_SENSOR_PORTRAIT),
        0
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_USER_LANDSCAPE),
        1
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_USER_PORTRAIT),
        0
    );
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_LOCKED), 1);
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_PORTRAIT), 0);
    assert_eq!(state.resolve_orientation_rotation(SCREEN_ORIENTATION_LANDSCAPE), 1);

    state.user_rotation = 2;
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_UNSPECIFIED),
        2
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_FULL_USER),
        2
    );
    assert_eq!(
        state.resolve_orientation_rotation(SCREEN_ORIENTATION_NOSENSOR),
        0
    );
}

#[test]
fn repeated_requests_increment_generation_and_publish_outside_state_lock() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x1a, CLASS_A);
    focus(&mut service, activity);

    for orientation in [
        SCREEN_ORIENTATION_PORTRAIT,
        SCREEN_ORIENTATION_PORTRAIT,
        SCREEN_ORIENTATION_LANDSCAPE,
    ] {
        set_orientation(&mut service, activity, orientation, UID_A, PID_A)
            .expect("repeated request");
        assert!(
            pending_is_empty(&state),
            "the wrapper drains staged targets and publishes them after unlocking"
        );
    }

    let targets = take_targets(&service);
    assert_eq!(targets.len(), 3);
    assert_eq!(targets.iter().map(|t| t.generation).collect::<Vec<_>>(), vec![1, 2, 3]);
    assert_eq!(
        targets
            .iter()
            .map(|t| t.requested_orientation)
            .collect::<Vec<_>>(),
        vec![
            SCREEN_ORIENTATION_PORTRAIT,
            SCREEN_ORIENTATION_PORTRAIT,
            SCREEN_ORIENTATION_LANDSCAPE
        ]
    );
    assert_eq!(
        targets.iter().map(|t| t.rotation).collect::<Vec<_>>(),
        vec![0, 0, 1]
    );
    assert!(targets.iter().all(|t| t.process_tag == TAG_A && t.token == activity));
    assert_eq!(state.lock().unwrap().orientation_generation, 3);

    // A failed request must not publish anything.
    let error = set_orientation(&mut service, activity, 15, UID_A, PID_A)
        .expect_err("invalid constant");
    assert_eq!(error.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert!(take_targets(&service).is_empty());
    assert!(pending_is_empty(&state));
}

#[test]
fn background_token_request_does_not_change_foreground_and_queues_on_focus() {
    let state = attached_state();
    let mut service = controller(&state);
    let foreground = ensure_activity(&state, TAG_A, 0x1b, CLASS_A);
    let background = ensure_activity(&state, TAG_B, 0x1c, CLASS_B);
    focus(&mut service, foreground);
    assert_eq!(
        state
            .lock()
            .unwrap()
            .top_process
            .as_ref()
            .unwrap()
            .load(Ordering::Relaxed),
        TAG_A
    );
    assert!(take_targets(&service).is_empty());

    // B is live but not the focused activity: storing its request must not
    // publish a target or move the foreground.
    set_orientation(
        &mut service,
        background,
        SCREEN_ORIENTATION_PORTRAIT,
        UID_B,
        PID_B,
    )
    .expect("background set");
    assert_eq!(
        get_orientation(&mut service, background, UID_B, PID_B).expect("background getter"),
        SCREEN_ORIENTATION_PORTRAIT
    );
    assert!(
        take_targets(&service).is_empty(),
        "a background token must not change the foreground"
    );
    {
        let s = state.lock().unwrap();
        assert_eq!(
            s.top_process.as_ref().unwrap().load(Ordering::Relaxed),
            TAG_A,
            "the foreground process tag stays A"
        );
        assert_eq!(s.tops.get(&TAG_A), Some(&foreground));
        assert_eq!(s.tops.get(&TAG_B), None);
    }

    // When B becomes the live top, its saved request is resolved and queued
    // with B's process tag.
    focus(&mut service, background);
    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].process_tag, TAG_B);
    assert_eq!(targets[0].token, background);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_PORTRAIT);
    assert_eq!(targets[0].rotation, 0);
    assert_eq!(targets[0].generation, 1);
    assert_eq!(
        state
            .lock()
            .unwrap()
            .top_process
            .as_ref()
            .unwrap()
            .load(Ordering::Relaxed),
        TAG_B
    );

    // Re-focus A, update B in the background, then return to B: the stored
    // request survives and is published on the next focus.
    focus(&mut service, foreground);
    assert!(take_targets(&service).is_empty());
    set_orientation(
        &mut service,
        background,
        SCREEN_ORIENTATION_REVERSE_PORTRAIT,
        UID_B,
        PID_B,
    )
    .expect("background update");
    assert!(take_targets(&service).is_empty());
    assert_eq!(
        get_orientation(&mut service, background, UID_B, PID_B).expect("background getter"),
        SCREEN_ORIENTATION_REVERSE_PORTRAIT
    );

    focus(&mut service, background);
    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].process_tag, TAG_B);
    assert_eq!(targets[0].token, background);
    assert_eq!(
        targets[0].requested_orientation,
        SCREEN_ORIENTATION_REVERSE_PORTRAIT
    );
    assert_eq!(targets[0].rotation, 2);
    assert_eq!(targets[0].generation, 2);
}

#[test]
fn on_create_request_survives_until_first_live_window() {
    let mut state = AtmsState::new();
    state.top_process = Some(Arc::new(AtomicU32::new(0)));
    state.set_primary_activity(PKG_A, CLASS_A);
    state.process_started(PRIMARY_PROCESS_TAG, PKG_A, UID_A as i32, PID_A);
    state.attach_application(0x1000, 7, PKG_A);
    state.finish_attach_application(7).expect("attach primary");
    let state = Arc::new(Mutex::new(state));
    let mut service = controller(&state);

    // `onCreate` runs before the first `activityResumed`: the guest token is
    // adopted by the setter, the request is saved, but no live window exists
    // yet, so nothing is queued or published.
    let activity = token(PRIMARY_PROCESS_TAG, 0x1234);
    set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_PORTRAIT,
        UID_A,
        PID_A,
    )
    .expect("onCreate setRequestedOrientation");
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("onCreate getter"),
        SCREEN_ORIENTATION_PORTRAIT
    );
    assert!(take_targets(&service).is_empty());
    assert!(state.lock().unwrap().activities.iter().any(|a| a.token == activity));

    // The first live window (activityResumed) flushes the saved request.
    focus(&mut service, activity);
    assert_eq!(
        get_orientation(&mut service, activity, UID_A, PID_A).expect("post-resume getter"),
        SCREEN_ORIENTATION_PORTRAIT
    );
    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].process_tag, PRIMARY_PROCESS_TAG);
    assert_eq!(targets[0].token, activity);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_PORTRAIT);
    assert_eq!(targets[0].rotation, 0);
    assert_eq!(targets[0].generation, 1);
}

// ----------------------------------------------------------------------
// manifest seeding
// ----------------------------------------------------------------------

fn xml_attr(name: &str, value: acos_apk::TypedValue) -> acos_apk::XmlAttribute {
    acos_apk::XmlAttribute {
        namespace: Some("http://schemas.android.com/apk/res/android".into()),
        name: name.into(),
        raw_value: None,
        value,
        resource_id: None,
        name_index: 0,
    }
}

fn xml_node(
    name: &str,
    attributes: Vec<acos_apk::XmlAttribute>,
    children: Vec<acos_apk::XmlNode>,
) -> acos_apk::XmlNode {
    acos_apk::XmlNode {
        namespace: None,
        name: name.into(),
        line: 0,
        attributes,
        children,
    }
}

fn activity_node(name: &str, orientation: Option<acos_apk::TypedValue>) -> acos_apk::XmlNode {
    let mut attrs = vec![xml_attr(
        "name",
        acos_apk::TypedValue::String(name.into()),
    )];
    if let Some(value) = orientation {
        attrs.push(xml_attr("screenOrientation", value));
    }
    xml_node("activity", attrs, Vec::new())
}

fn alias_node(name: &str, target: &str) -> acos_apk::XmlNode {
    xml_node(
        "activity-alias",
        vec![
            xml_attr("name", acos_apk::TypedValue::String(name.into())),
            xml_attr(
                "targetActivity",
                acos_apk::TypedValue::String(target.into()),
            ),
        ],
        Vec::new(),
    )
}

fn manifest_with_activities(
    package: &str,
    activities: Vec<acos_apk::XmlNode>,
) -> (acos_apk::XmlDocument, acos_apk::manifest::Manifest) {
    let document = acos_apk::XmlDocument {
        strings: Vec::new(),
        resource_ids: Vec::new(),
        root: xml_node(
            "manifest",
            vec![xml_attr(
                "package",
                acos_apk::TypedValue::String(package.into()),
            )],
            vec![xml_node("application", Vec::new(), activities)],
        ),
    };
    let manifest = acos_apk::manifest::Manifest::parse(&document).expect("manifest parses");
    (document, manifest)
}

fn resource_table(entries: Vec<(u32, acos_apk::ResValue)>) -> acos_apk::ResourceTable {
    let entries = entries
        .into_iter()
        .map(|(id, value)| acos_apk::ResourceEntry {
            id,
            type_id: ((id >> 16) & 0xff) as u8,
            entry_id: (id & 0xffff) as u16,
            type_name: "orientation".into(),
            key: "screen_orientation".into(),
            config: acos_apk::Config::default(),
            value,
        })
        .collect();
    acos_apk::ResourceTable {
        packages: vec![acos_apk::ResourcePackage {
            id: 0x7f,
            name: "test".into(),
            type_names: vec!["orientation".into()],
            key_names: vec!["screen_orientation".into()],
            type_specs: Vec::new(),
            entries,
        }],
        global_strings: Vec::new(),
    }
}

#[test]
fn manifest_string_and_numeric_orientation_seed_activity_and_alias_lookup() {
    let package = "dev.acos.fixtures.orientmanifest";
    let activities = vec![
        activity_node(
            ".Portrait",
            Some(acos_apk::TypedValue::String("portrait".into())),
        ),
        activity_node(
            ".Numeric",
            Some(acos_apk::TypedValue::IntDec(8)),
        ),
        activity_node(
            ".Target",
            Some(acos_apk::TypedValue::String("landscape".into())),
        ),
        alias_node(".Alias", ".Target"),
        activity_node(".Invalid", Some(acos_apk::TypedValue::IntDec(15))),
        activity_node(".Default", None),
    ];
    let (document, manifest) = manifest_with_activities(package, activities);
    let mut db = ManifestDb::new();
    db.add_manifest_dom(&manifest, &document, None, 10_300);

    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientmanifest.Portrait"),
        SCREEN_ORIENTATION_PORTRAIT
    );
    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientmanifest.Numeric"),
        SCREEN_ORIENTATION_REVERSE_LANDSCAPE
    );
    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientmanifest.Alias"),
        SCREEN_ORIENTATION_LANDSCAPE,
        "activity-alias inherits the target activity orientation"
    );
    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientmanifest.Invalid"),
        SCREEN_ORIENTATION_UNSPECIFIED,
        "an invalid manifest constant falls back to unspecified"
    );
    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientmanifest.Default"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );
    assert_eq!(
        db.activity_orientation_opt(package, "dev.acos.fixtures.orientmanifest.Unknown"),
        None
    );
    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientmanifest.Unknown"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );
}

#[test]
fn manifest_task_affinity_inherits_and_normalises() {
    let package = "dev.acos.fixtures.affinity";
    let named = |name: &str, affinity: &str| {
        let mut node = activity_node(name, None);
        node.attributes.push(xml_attr(
            "taskAffinity",
            acos_apk::TypedValue::String(affinity.into()),
        ));
        node
    };
    let activities = vec![
        activity_node(".Default", None),
        named(".Named", "com.example.other"),
        named(".Relative", ":settings"),
        named(".Empty", ""),
        alias_node(".Alias", ".Named"),
    ];
    let (document, manifest) = manifest_with_activities(package, activities);
    let mut db = ManifestDb::new();
    db.add_manifest_dom(&manifest, &document, None, 10_303);
    for (class, expected) in [
        ("Default", Some(package)),
        ("Named", Some("com.example.other")),
        ("Relative", Some("dev.acos.fixtures.affinity:settings")),
        ("Empty", None),
        ("Alias", Some("com.example.other")),
    ] {
        assert_eq!(
            db.activity_affinity(package, &format!("{package}.{class}")),
            expected,
            "{class}"
        );
    }
}

#[test]
fn manifest_resource_reference_resolves_screen_orientation() {
    let package = "dev.acos.fixtures.orientres";
    let activities = vec![
        activity_node(
            ".IntResource",
            Some(acos_apk::TypedValue::Reference(0x7f01_0001)),
        ),
        activity_node(
            ".StringResource",
            Some(acos_apk::TypedValue::Reference(0x7f01_0002)),
        ),
        activity_node(
            ".BadResource",
            Some(acos_apk::TypedValue::Reference(0x7f01_0003)),
        ),
    ];
    let (document, manifest) = manifest_with_activities(package, activities);
    let resources = resource_table(vec![
        (0x7f01_0001, acos_apk::ResValue::IntDec(9)),
        (
            0x7f01_0002,
            acos_apk::ResValue::String("reverseLandscape".into()),
        ),
        (
            0x7f01_0003,
            acos_apk::ResValue::String("notAnOrientation".into()),
        ),
    ]);
    let mut db = ManifestDb::new();
    db.add_manifest_dom(&manifest, &document, Some(&resources), 10_301);

    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientres.IntResource"),
        SCREEN_ORIENTATION_REVERSE_PORTRAIT
    );
    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientres.StringResource"),
        SCREEN_ORIENTATION_REVERSE_LANDSCAPE
    );
    assert_eq!(
        db.activity_orientation(package, "dev.acos.fixtures.orientres.BadResource"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );
}

#[test]
fn manifest_orientation_seeds_atms_record_and_queues_on_first_resume() {
    let package = PKG_A;
    let portrait_class = "dev.acos.fixtures.orienta.PortraitActivity";
    let alias_class = "dev.acos.fixtures.orienta.Alias";
    let activities = vec![
        activity_node(
            ".PortraitActivity",
            Some(acos_apk::TypedValue::String("portrait".into())),
        ),
        activity_node(
            ".Target",
            Some(acos_apk::TypedValue::String("sensorLandscape".into())),
        ),
        alias_node(".Alias", ".Target"),
    ];
    let (document, manifest) = manifest_with_activities(package, activities);

    let state = attached_state();
    state
        .lock()
        .unwrap()
        .ams
        .manifests
        .add_manifest_dom(&manifest, &document, None, 10_302);
    let mut service = controller(&state);

    let portrait = token(TAG_A, 0x21);
    let alias = token(TAG_A, 0x22);
    {
        let mut s = state.lock().unwrap();
        s.ensure_activity(portrait, portrait_class);
        s.ensure_activity(alias, alias_class);
        assert_eq!(
            s.requested_orientation(portrait, UID_A, PID_A)
                .expect("portrait getter"),
            SCREEN_ORIENTATION_PORTRAIT,
            "ensure_activity initializes from the manifest"
        );
        assert_eq!(
            s.requested_orientation(alias, UID_A, PID_A)
                .expect("alias getter"),
            SCREEN_ORIENTATION_SENSOR_LANDSCAPE,
            "the alias record inherits the target orientation"
        );
    }

    // The captured manifest request is resolved when the activity first
    // becomes live, just like an explicit onCreate request.
    assert!(take_targets(&service).is_empty());
    focus(&mut service, portrait);
    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].token, portrait);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_PORTRAIT);
    assert_eq!(targets[0].rotation, 0);
    assert_eq!(
        get_orientation(&mut service, portrait, UID_A, PID_A).expect("service getter"),
        SCREEN_ORIENTATION_PORTRAIT
    );
}

// ----------------------------------------------------------------------
// AIDL table and wire tests
// ----------------------------------------------------------------------

fn setup_host() -> (ServiceHost, Arc<Mutex<AtmsState>>, BinderId) {
    let mut host = ServiceHost::new();
    acos_services::registry::install(&mut host);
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
        s.process_started(TAG_A, PKG_A, UID_A as i32, PID_A);
        s.process_started(TAG_B, PKG_B, UID_B as i32, PID_B);
    }
    (host, state, controller_binder)
}

fn wire_set(
    host: &mut ServiceHost,
    controller_binder: BinderId,
    uid: u32,
    pid: i32,
    token: u64,
    orientation: i32,
) -> (Result<()>, Parcel) {
    let _identity = IdentityGuard::push(uid, pid);
    let mut data = Parcel::new();
    data.write_interface_token(CLIENT_CONTROLLER).expect("token");
    data.write_strong_binder_opt(Some(BinderId(token)));
    data.write_int32(orientation);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    let result =
        host.transact(controller_binder, CODE_SET_REQUESTED_ORIENTATION, &mut data, &mut reply, 0);
    (result, reply)
}

fn wire_get(
    host: &mut ServiceHost,
    controller_binder: BinderId,
    uid: u32,
    pid: i32,
    token: u64,
) -> (Result<i32>, Parcel) {
    let _identity = IdentityGuard::push(uid, pid);
    let mut data = Parcel::new();
    data.write_interface_token(CLIENT_CONTROLLER).expect("token");
    data.write_strong_binder_opt(Some(BinderId(token)));
    data.set_data_position(0);
    let mut reply = Parcel::new();
    let result = match host.transact(
        controller_binder,
        CODE_GET_REQUESTED_ORIENTATION,
        &mut data,
        &mut reply,
        0,
    ) {
        Ok(()) => {
            reply.set_data_position(0);
            assert_eq!(
                read_exception(&mut reply).expect("exception header"),
                NO_EXCEPTION
            );
            let value = reply.read_int32().expect("requested orientation");
            assert_eq!(reply.data_avail(), 0, "getRequestedOrientation reply is one int");
            Ok(value)
        }
        Err(error) => Err(error),
    };
    (result, reply)
}

fn reply_exception(reply: &mut Parcel) -> (i32, Option<String>) {
    reply.set_data_position(0);
    let code = read_exception(reply).expect("exception header");
    let message = if code == NO_EXCEPTION {
        None
    } else {
        let message = reply.read_string16().expect("exception message");
        let _stack = reply.read_int32().expect("stack payload size");
        message
    };
    (code, message)
}

#[test]
fn aidl_table_maps_codes_29_and_30_to_requested_orientation_methods() {
    let set = method("setRequestedOrientation");
    assert_eq!(set.code, CODE_SET_REQUESTED_ORIENTATION);
    assert_eq!(set.signature, "(Landroid/os/IBinder;I)V");
    let get = method("getRequestedOrientation");
    assert_eq!(get.code, CODE_GET_REQUESTED_ORIENTATION);
    assert_eq!(get.signature, "(Landroid/os/IBinder;)I");
    assert_eq!(
        acos_aidl::lookup(CLIENT_CONTROLLER, CODE_SET_REQUESTED_ORIENTATION)
            .expect("code 29")
            .name,
        "setRequestedOrientation"
    );
    assert_eq!(
        acos_aidl::lookup(CLIENT_CONTROLLER, CODE_GET_REQUESTED_ORIENTATION)
            .expect("code 30")
            .name,
        "getRequestedOrientation"
    );
}

#[test]
fn wire_set_and_get_requested_orientation_round_trip() {
    let (mut host, state, controller_binder) = setup_host();
    let activity = token(TAG_A, 0x31);
    {
        let mut s = state.lock().unwrap();
        s.ensure_activity(activity, CLASS_A);
        s.activity_resumed(activity, true).expect("resume");
    }
    assert!(state.lock().unwrap().orientation_targets.lock().unwrap().is_empty());

    let (result, mut reply) = wire_get(&mut host, controller_binder, UID_A, PID_A, activity);
    assert_eq!(result.expect("initial getter"), SCREEN_ORIENTATION_UNSPECIFIED);
    let (code, _) = reply_exception(&mut reply);
    assert_eq!(code, NO_EXCEPTION);

    let (result, mut reply) = wire_set(
        &mut host,
        controller_binder,
        UID_A,
        PID_A,
        activity,
        SCREEN_ORIENTATION_PORTRAIT,
    );
    result.expect("code 29 setRequestedOrientation");
    let (code, _) = reply_exception(&mut reply);
    assert_eq!(code, NO_EXCEPTION);
    assert_eq!(
        reply.data_avail(),
        0,
        "setRequestedOrientation has a void reply"
    );

    let (result, _) = wire_get(&mut host, controller_binder, UID_A, PID_A, activity);
    assert_eq!(result.expect("code 30 getRequestedOrientation"), SCREEN_ORIENTATION_PORTRAIT);

    let (result, mut reply) = wire_set(
        &mut host,
        controller_binder,
        UID_A,
        PID_A,
        activity,
        SCREEN_ORIENTATION_LANDSCAPE,
    );
    result.expect("second setRequestedOrientation");
    let (code, _) = reply_exception(&mut reply);
    assert_eq!(code, NO_EXCEPTION);
    let (result, _) = wire_get(&mut host, controller_binder, UID_A, PID_A, activity);
    assert_eq!(result.expect("second getRequestedOrientation"), SCREEN_ORIENTATION_LANDSCAPE);

    let targets: Vec<OrientationTarget> = {
        let s = state.lock().unwrap();
        let targets = s.orientation_targets.lock().unwrap().iter().copied().collect();
        targets
    };
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].process_tag, TAG_A);
    assert_eq!(targets[0].token, activity);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_PORTRAIT);
    assert_eq!(targets[0].rotation, 0);
    assert_eq!(targets[0].generation, 1);
    assert_eq!(targets[1].requested_orientation, SCREEN_ORIENTATION_LANDSCAPE);
    assert_eq!(targets[1].rotation, 1);
    assert_eq!(targets[1].generation, 2);
    assert!(state.lock().unwrap().pending_orientation_targets.is_empty());
}

#[test]
fn wire_requested_orientation_negative_controls_return_android_exceptions() {
    let (mut host, state, controller_binder) = setup_host();
    let activity = token(TAG_A, 0x32);
    {
        let mut s = state.lock().unwrap();
        s.ensure_activity(activity, CLASS_A);
        s.activity_resumed(activity, true).expect("resume");
    }

    // Invalid caller on set.
    let (result, mut reply) = wire_set(
        &mut host,
        controller_binder,
        UID_B,
        PID_B,
        activity,
        SCREEN_ORIENTATION_PORTRAIT,
    );
    let error = result.expect_err("foreign caller set must fail");
    assert_eq!(error.exception_code(), EX_SECURITY);
    let (code, message) = reply_exception(&mut reply);
    assert_eq!(code, EX_SECURITY);
    assert!(
        message
            .as_deref()
            .is_some_and(|m| m.contains("cannot access activity token")),
        "unexpected exception message: {message:?}"
    );

    // Invalid caller on get.
    let (result, mut reply) = wire_get(&mut host, controller_binder, UID_B, PID_B, activity);
    let error = result.expect_err("foreign caller get must fail");
    assert_eq!(error.exception_code(), EX_SECURITY);
    let (code, _) = reply_exception(&mut reply);
    assert_eq!(code, EX_SECURITY);

    // Invalid orientation constant.
    for invalid in [SCREEN_ORIENTATION_UNSET, 15] {
        let (result, mut reply) = wire_set(
            &mut host,
            controller_binder,
            UID_A,
            PID_A,
            activity,
            invalid,
        );
        let error = result.expect_err("invalid orientation must fail");
        assert_eq!(error.exception_code(), EX_ILLEGAL_ARGUMENT);
        let (code, message) = reply_exception(&mut reply);
        assert_eq!(code, EX_ILLEGAL_ARGUMENT);
        assert!(
            message
                .as_deref()
                .is_some_and(|m| m.contains("invalid requested orientation")),
            "unexpected exception message: {message:?}"
        );
    }

    // Stale (finished) token on set.
    state
        .lock()
        .unwrap()
        .activities
        .iter_mut()
        .find(|a| a.token == activity)
        .expect("activity record")
        .finished = true;
    let (result, mut reply) = wire_set(
        &mut host,
        controller_binder,
        UID_A,
        PID_A,
        activity,
        SCREEN_ORIENTATION_PORTRAIT,
    );
    let error = result.expect_err("finished token must fail");
    assert_eq!(error.exception_code(), EX_ILLEGAL_STATE);
    let (code, message) = reply_exception(&mut reply);
    assert_eq!(code, EX_ILLEGAL_STATE);
    assert!(
        message
            .as_deref()
            .is_some_and(|m| m.contains("is not live")),
        "unexpected exception message: {message:?}"
    );

    // Unknown token on set.
    let (result, mut reply) = wire_set(
        &mut host,
        controller_binder,
        UID_A,
        PID_A,
        0x6666,
        SCREEN_ORIENTATION_PORTRAIT,
    );
    let error = result.expect_err("unknown token must fail");
    assert_eq!(error.exception_code(), EX_ILLEGAL_STATE);
    let (code, message) = reply_exception(&mut reply);
    assert_eq!(code, EX_ILLEGAL_STATE);
    assert!(
        message
            .as_deref()
            .is_some_and(|m| m.contains("no activity for token")),
        "unexpected exception message: {message:?}"
    );

    // None of the rejected calls saved a request.
    let (result, _) = wire_get(&mut host, controller_binder, UID_A, PID_A, activity);
    assert_eq!(result.expect("finished getter returns default"), SCREEN_ORIENTATION_UNSPECIFIED);
    let saved = state.lock().unwrap().activity_orientations.get(&activity).copied();
    assert_eq!(saved, None);
    assert!(state.lock().unwrap().orientation_targets.lock().unwrap().is_empty());
}

// ----------------------------------------------------------------------
// U4: lifecycle restoration
// ----------------------------------------------------------------------

fn finish_token(service: &mut AtmsService, token: u64) {
    let result = controller_call(
        service,
        "finishActivity",
        &[
            binder(token),
            Value::Int(0),
            Value::TypedObject(acos_services::value::Parcelable::Null),
            Value::Int(0),
        ],
    )
    .expect("finishActivity");
    assert_eq!(result.reply, vec![Value::Bool(true)]);
}

#[test]
fn finish_restores_prior_portrait_request_and_discards_released_queue() {
    let state = attached_state();
    let mut service = controller(&state);
    let parent = ensure_activity(&state, TAG_A, 0x30, CLASS_A);
    focus(&mut service, parent);
    set_orientation(&mut service, parent, SCREEN_ORIENTATION_PORTRAIT, UID_A, PID_A)
        .expect("parent portrait");
    take_targets(&service);

    let secondary = ensure_activity(&state, TAG_B, 0x31, CLASS_B);
    focus(&mut service, secondary);
    set_orientation(
        &mut service,
        secondary,
        SCREEN_ORIENTATION_LANDSCAPE,
        UID_B,
        PID_B,
    )
    .expect("secondary landscape");
    state.lock().unwrap().display_rotation = 1;

    // The secondary's landscape target is still queued when it finishes: it
    // must be discarded and replaced by the parent's portrait restoration.
    finish_token(&mut service, secondary);

    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1, "only the parent restoration is published");
    assert_eq!(targets[0].token, parent);
    assert_eq!(targets[0].process_tag, TAG_A);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_PORTRAIT);
    assert_eq!(targets[0].rotation, 0);
    assert!(
        targets.iter().all(|target| target.token != secondary),
        "released token must have no queued work"
    );
    assert_eq!(
        state.lock().unwrap().tops.get(&TAG_A).copied(),
        Some(parent),
        "the finished secondary's parent is the top again"
    );
}

#[test]
fn process_death_restores_parent_request_and_discards_secondary_work() {
    let state = attached_state();
    let mut service = controller(&state);
    let parent = ensure_activity(&state, TAG_A, 0x32, CLASS_A);
    focus(&mut service, parent);
    set_orientation(&mut service, parent, SCREEN_ORIENTATION_PORTRAIT, UID_A, PID_A)
        .expect("parent portrait");
    take_targets(&service);

    let secondary = ensure_activity(&state, TAG_B, 0x33, CLASS_B);
    focus(&mut service, secondary);
    set_orientation(
        &mut service,
        secondary,
        SCREEN_ORIENTATION_LANDSCAPE,
        UID_B,
        PID_B,
    )
    .expect("secondary landscape");
    state.lock().unwrap().display_rotation = 1;
    take_targets(&service);

    state.lock().unwrap().process_died(TAG_B);

    let targets: Vec<OrientationTarget> = state
        .lock()
        .unwrap()
        .orientation_targets
        .lock()
        .unwrap()
        .drain(..)
        .collect();
    assert_eq!(targets.len(), 1, "process death publishes the restore");
    assert_eq!(targets[0].token, parent);
    assert_eq!(targets[0].process_tag, TAG_A);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_PORTRAIT);
    assert_eq!(targets[0].rotation, 0);
    assert!(targets.iter().all(|target| target.token != secondary));
    assert_eq!(
        state
            .lock()
            .unwrap()
            .top_process
            .as_ref()
            .unwrap()
            .load(Ordering::Relaxed),
        TAG_A
    );
}

#[test]
fn unspecified_unlock_restores_session_rotation() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x34, CLASS_A);
    focus(&mut service, activity);
    set_orientation(&mut service, activity, SCREEN_ORIENTATION_PORTRAIT, UID_A, PID_A)
        .expect("portrait");
    take_targets(&service);
    {
        let mut s = state.lock().unwrap();
        s.display_rotation = 1;
        s.user_rotation = 0;
        s.accelerometer_rotation = false;
        s.sensor_rotation = None;
    }

    set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_UNSPECIFIED,
        UID_A,
        PID_A,
    )
    .expect("unlock");

    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].token, activity);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_UNSPECIFIED);
    assert_eq!(targets[0].rotation, 0, "locked user rotation is the baseline");
}

#[test]
fn unspecified_with_free_rotation_keeps_last_display_rotation_across_launch() {
    let state = attached_state();
    let mut service = controller(&state);
    {
        let mut s = state.lock().unwrap();
        s.display_rotation = 1;
        s.user_rotation = 0;
        s.accelerometer_rotation = true;
        s.sensor_rotation = None;
    }
    let landscape = ensure_activity(&state, TAG_A, 0x35, CLASS_A);
    focus(&mut service, landscape);
    set_orientation(
        &mut service,
        landscape,
        SCREEN_ORIENTATION_LANDSCAPE,
        UID_A,
        PID_A,
    )
    .expect("landscape");
    take_targets(&service);

    // A new UNSPECIFIED Activity launches over the landscape Activity: free
    // rotation with no sensor proposal preserves the last display rotation and
    // must not stage a spurious portrait relaunch target.
    let launched = ensure_activity(&state, TAG_A, 0x36, CLASS_A);
    focus(&mut service, launched);
    assert_eq!(
        get_orientation(&mut service, launched, UID_A, PID_A).expect("unspecified getter"),
        SCREEN_ORIENTATION_UNSPECIFIED
    );
    assert!(
        take_targets(&service).is_empty(),
        "UNSPECIFIED must preserve last landscape rotation without a relaunch"
    );
}

#[test]
fn unspecified_with_free_rotation_and_sensor_proposal_restores_sensor_rotation() {
    let state = attached_state();
    let mut service = controller(&state);
    let activity = ensure_activity(&state, TAG_A, 0x37, CLASS_A);
    focus(&mut service, activity);
    {
        let mut s = state.lock().unwrap();
        s.display_rotation = 1;
        s.user_rotation = 0;
        s.accelerometer_rotation = true;
        s.sensor_rotation = Some(0);
    }

    set_orientation(
        &mut service,
        activity,
        SCREEN_ORIENTATION_UNSPECIFIED,
        UID_A,
        PID_A,
    )
    .expect("unspecified with sensor");

    let targets = take_targets(&service);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].token, activity);
    assert_eq!(targets[0].requested_orientation, SCREEN_ORIENTATION_UNSPECIFIED);
    assert_eq!(targets[0].rotation, 0, "sensor proposal drives free UNSPECIFIED");
}
