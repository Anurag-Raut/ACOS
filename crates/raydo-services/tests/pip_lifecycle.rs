//! Slice 1: stock API-34 `IActivityClientController` PiP validation, errors
//! and lifecycle entry (`enterPictureInPictureMode` / `setPictureInPictureParams`).

#[path = "support/c1_rig.rs"]
mod c1_rig;

use std::sync::{Arc, Mutex};

use raydo_parcel::binder::BinderId;
use raydo_services::ams::{DeclaredComponent, Filter, PackageRecord, START_SUCCESS};
use raydo_services::atms::{
    ActivityLifecycle, AtmsInterface, AtmsService, AtmsState, ClientTransactionItem, PipAction,
    PipParams, PIP_DEFAULT_ASPECT_RATIO,
};
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE};
use raydo_services::host::{CallResult, ServiceObject, Wiring};
use raydo_services::pip_bounds::{
    adjusted_bounds, default_bounds, default_size, entry_bounds, inset_bounds, max_size,
    min_size, valid_source_hint,
};
use raydo_services::value::{Parcelable, Value};
use raydo_services::wms::{InsetsMode, WmsState};
use raydo_services::{GuestCommand, ServiceError};
use raydo_wm::codec::LayoutParams;
use raydo_wm::{DisplaySpec, RectI, WINDOWING_MODE_FREEFORM, WINDOWING_MODE_PINNED};

const CLIENT: &str = "android.app.IActivityClientController";
const PKG: &str = "dev.acos.fixtures.pip";
const ACTIVITY: &str = "dev.acos.fixtures.pip.PipActivity";
const PLAIN_ACTIVITY: &str = "dev.acos.fixtures.pip.PlainActivity";
const GUEST_TAG: u64 = 1 << 32;
const TOKEN: u64 = GUEST_TAG | 0x41;

fn method(name: &str) -> raydo_aidl::MethodInfo {
    raydo_aidl::lookup_by_name(CLIENT, name)
        .unwrap_or_else(|| panic!("{CLIENT}.{name} is in the image tables"))
        .clone()
}

fn controller(state: &Arc<Mutex<AtmsState>>) -> AtmsService {
    AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(state),
        Wiring::default(),
    )
}

fn call(service: &mut AtmsService, name: &str, args: &[Value]) -> Result<CallResult, ServiceError> {
    service.call(CLIENT, &method(name), args)
}

fn cond(present: bool, values: Vec<Value>) -> Value {
    Value::Cond { present, values }
}

#[allow(clippy::too_many_arguments)]
fn pip_params(
    ratio: Option<(i32, i32)>,
    actions: Option<Vec<Value>>,
    source_rect: Option<(i32, i32, i32, i32)>,
    auto_enter: Option<bool>,
    seamless_resize: Option<bool>,
) -> Value {
    let mut fields = vec![
        cond(
            ratio.is_some(),
            ratio.map_or_else(Vec::new, |(n, d)| vec![Value::Int(n), Value::Int(d)]),
        ),
        cond(false, Vec::new()),
        cond(actions.is_some(), {
            actions.map_or_else(Vec::new, |list| vec![Value::List(Some(list))])
        }),
        Value::TypedObject(Parcelable::Null),
        cond(source_rect.is_some(), {
            source_rect.map_or_else(Vec::new, |(l, t, r, b)| {
                vec![Value::Parcelable(Parcelable::ordered(
                    "android.graphics.Rect",
                    vec![Value::Int(l), Value::Int(t), Value::Int(r), Value::Int(b)],
                ))]
            })
        }),
        cond(auto_enter.is_some(), {
            auto_enter.map_or_else(Vec::new, |v| vec![Value::Bool(v)])
        }),
        cond(seamless_resize.is_some(), {
            seamless_resize.map_or_else(Vec::new, |v| vec![Value::Bool(v)])
        }),
        cond(false, Vec::new()),
        cond(false, Vec::new()),
        cond(false, Vec::new()),
    ];
    fields.truncate(10);
    Value::Parcelable(Parcelable::ordered(
        "android.app.PictureInPictureParams",
        fields,
    ))
}

fn remote_action(title: &str, pending_intent: u64, enabled: bool) -> Value {
    Value::Parcelable(Parcelable::ordered(
        "android.app.RemoteAction",
        vec![
            Value::Parcelable(Parcelable::ordered(
                "android.graphics.drawable.Icon",
                vec![Value::Int(0)],
            )),
            Value::Str(Some(title.to_string())),
            Value::Str(Some(format!("{title} description"))),
            Value::Parcelable(Parcelable::ordered(
                "android.app.PendingIntent",
                vec![Value::Binder(Some(BinderId(pending_intent)))],
            )),
            Value::Bool(enabled),
            Value::Bool(true),
        ],
    ))
}

fn state_with_activity(activity: &str) -> Arc<Mutex<AtmsState>> {
    let mut state = AtmsState::new();
    state.set_primary_activity(PKG, activity);
    state.attach_application(0x1000, 7, PKG);
    state.finish_attach_application(7).expect("finish attach");
    state.supports_picture_in_picture = true;
    state
        .ams
        .manifests
        .picture_in_picture_activities
        .insert((PKG.to_string(), ACTIVITY.to_string()));
    let shared = Arc::new(Mutex::new(state));
    let mut service = controller(&shared);
    call(
        &mut service,
        "activityResumed",
        &[
            Value::Binder(Some(BinderId(TOKEN))),
            Value::Bool(true),
        ],
    )
    .expect("adopt and resume token");
    shared
}

fn token_value() -> Value {
    Value::Binder(Some(BinderId(TOKEN)))
}

#[test]
fn invalid_or_extreme_aspect_ratio_is_illegal_argument() {
    let shared = state_with_activity(ACTIVITY);
    let mut service = controller(&shared);
    let err = call(
        &mut service,
        "setPictureInPictureParams",
        &[
            token_value(),
            pip_params(Some((9, 1)), None, None, None, None),
        ],
    )
    .expect_err("aspect ratio 9:1 is too extreme");
    match err {
        ServiceError::Android { code, message } => {
            assert_eq!(code, EX_ILLEGAL_ARGUMENT);
            assert_eq!(
                message,
                "setPictureInPictureParams: Aspect ratio is too extreme (must be between 0.418410 and 2.390000)."
            );
        }
        other => panic!("expected android exception, got {other:?}"),
    }

    let err = call(
        &mut service,
        "enterPictureInPictureMode",
        &[token_value(), Value::TypedObject(Parcelable::Null)],
    )
    .expect_err("null params are refused");
    match err {
        ServiceError::Android { code, message } => {
            assert_eq!(code, EX_ILLEGAL_ARGUMENT);
            assert_eq!(message, "Expected non-null picture-in-picture params");
        }
        other => panic!("expected android exception, got {other:?}"),
    }
}

#[test]
fn non_pip_activity_and_missing_feature_are_illegal_state() {
    let shared = state_with_activity(PLAIN_ACTIVITY);
    let mut service = controller(&shared);
    let err = call(
        &mut service,
        "enterPictureInPictureMode",
        &[token_value(), pip_params(None, None, None, None, None)],
    )
    .expect_err("activity without supportsPictureInPicture is refused");
    match err {
        ServiceError::Android { code, message } => {
            assert_eq!(code, EX_ILLEGAL_STATE);
            assert_eq!(
                message,
                "enterPictureInPictureMode: Current activity does not support picture-in-picture."
            );
        }
        other => panic!("expected android exception, got {other:?}"),
    }

    shared.lock().unwrap().supports_picture_in_picture = false;
    let err = call(
        &mut service,
        "setPictureInPictureParams",
        &[token_value(), pip_params(None, None, None, None, None)],
    )
    .expect_err("device without the feature is refused");
    match err {
        ServiceError::Android { code, message } => {
            assert_eq!(code, EX_ILLEGAL_STATE);
            assert_eq!(
                message,
                "setPictureInPictureParams: Device doesn't support picture-in-picture mode."
            );
        }
        other => panic!("expected android exception, got {other:?}"),
    }
}

#[test]
fn params_merge_actions_truncate_and_entry_schedules_pip_pause() {
    let shared = state_with_activity(ACTIVITY);
    let mut service = controller(&shared);

    // `setPictureInPictureParams` stores only set fields; 4 actions become 3
    // (`config_pictureInPictureMaxNumberOfActions`) and the source hint is
    // offset by the task bounds.
    let actions = vec![
        remote_action("One", 0x11, true),
        remote_action("Two", 0x12, true),
        remote_action("Three", 0x13, false),
        remote_action("Four", 0x14, true),
    ];
    call(
        &mut service,
        "setPictureInPictureParams",
        &[
            token_value(),
            pip_params(Some((16, 9)), Some(actions), Some((10, 20, 100, 80)), Some(true), None),
        ],
    )
    .expect("valid params");

    let state = shared.lock().unwrap();
    let stored = state.pip.params.get(&TOKEN).expect("params stored");
    assert_eq!(stored.aspect_ratio, Some((16, 9)));
    assert_eq!(stored.actions.len(), 3, "stock truncates to 3 actions");
    assert!(stored.is_auto_enter_enabled());
    assert!(stored.is_seamless_resize_enabled(), "default true");
    assert_eq!(stored.source_rect_hint, Some((10, 20, 100, 80)));
    drop(state);

    // Entry merges only-set params and queues PauseActivity(autoEnteringPip=true).
    let entered = call(
        &mut service,
        "enterPictureInPictureMode",
        &[
            token_value(),
            pip_params(Some((16, 9)), None, None, None, Some(false)),
        ],
    )
    .expect("enter PiP");
    assert_eq!(entered.reply, vec![Value::Bool(true)]);
    let state = shared.lock().unwrap();
    let pinned = state.pip.pinned.as_ref().expect("pinned record");
    assert_eq!(pinned.token, TOKEN);
    assert_eq!(pinned.activity, ACTIVITY);
    assert_eq!(pinned.action_count, 3);
    assert!(!state.pip.params[&TOKEN].is_seamless_resize_enabled());
    // The queued transaction carries the stock autoEnteringPip flag.
    assert!(state.protocol_events.iter().any(|event| matches!(
        &event.body,
        raydo_protocol::EventBody::Log { message, .. }
            if message.contains(
                "PauseActivity { finished: false, user_leaving: false, auto_entering_pip: true }"
            )
    )));
    drop(state);

    call(
        &mut service,
        "activityPaused",
        &[Value::Binder(Some(BinderId(TOKEN)))],
    )
    .expect("guest reports the PiP pause");
    assert_eq!(
        shared
            .lock()
            .unwrap()
            .activities
            .iter()
            .find(|a| a.token == TOKEN)
            .unwrap()
            .lifecycle,
        ActivityLifecycle::Paused,
        "PiP entry pauses the activity"
    );
}

fn attach_wms(shared: &Arc<Mutex<AtmsState>>) -> Arc<Mutex<WmsState>> {
    let wms = Arc::new(Mutex::new(WmsState::new_with_insets(InsetsMode::Report)));
    shared.lock().unwrap().wms = Some(Arc::clone(&wms));
    wms
}

#[test]
fn pinned_entry_sets_stock_bounds_and_raises_the_pip_layer() {
    let shared = state_with_activity(ACTIVITY);
    let wms = attach_wms(&shared);
    let (a, b) = {
        let mut guard = wms.lock().unwrap();
        let params = LayoutParams::application(PKG, ACTIVITY);
        let a = guard
            .add_to_display_as_user(BinderId(0x9001), params.clone(), 0)
            .unwrap()
            .window;
        guard.relayout(a, params, 1).unwrap();
        let other_params = LayoutParams::application(PKG, PLAIN_ACTIVITY);
        let b = guard
            .add_to_display_as_user(BinderId(0x9002), other_params.clone(), 0)
            .unwrap()
            .window;
        guard.relayout(b, other_params, 2).unwrap();
        // The other app belongs to its own task, so raising task 10 must not
        // raise it too.
        guard.bind_task_activity(11, PLAIN_ACTIVITY);
        let a_z = guard.wm.windows.get(&a).unwrap().z;
        let b_z = guard.wm.windows.get(&b).unwrap().z;
        assert!(b_z > a_z, "the later app window starts on top");
        (a, b)
    };

    let mut service = controller(&shared);
    let entered = call(
        &mut service,
        "enterPictureInPictureMode",
        &[
            token_value(),
            pip_params(Some((16, 9)), None, None, None, None),
        ],
    )
    .expect("enter PiP");
    assert_eq!(entered.reply, vec![Value::Bool(true)]);

    let expected = RectI::new(440, 1959, 1038, 2295);
    let task_id = shared.lock().unwrap().pip.pinned.as_ref().unwrap().task_id;
    {
        let mut guard = wms.lock().unwrap();
        let task = guard.task_bounds(task_id).expect("pinned task bounds");
        assert_eq!(task.windowing_mode, WINDOWING_MODE_PINNED);
        assert_eq!(task.bounds, expected);
        assert_eq!(guard.task_activity(task_id).as_deref(), Some(ACTIVITY));
        assert!(
            guard.wm.windows.get(&a).unwrap().z > guard.wm.windows.get(&b).unwrap().z,
            "the pinned window is above the other app"
        );
        let session = guard.current;
        let relayout = guard.wm.relayout(
            session,
            a,
            LayoutParams::application(PKG, ACTIVITY),
            3,
        );
        assert_eq!(relayout.unwrap().frames.frame, expected);
    }
    let state = shared.lock().unwrap();
    let pinned = state.pip.pinned.as_ref().expect("pinned");
    assert_eq!(pinned.bounds, [440, 1959, 1038, 2295]);
    let commands = state.pip.commands.lock().unwrap().clone();
    assert_eq!(commands.len(), 1);
    assert_eq!(
        commands[0].control_line(),
        format!("PIPWINDOW 440 1959 1038 2295 440 1959 1038 2295 {ACTIVITY}")
    );
    assert!(matches!(commands[0], GuestCommand::PipWindow { task, process: 0, .. } if task == task_id));
    drop(state);

    // A params update while pinned resizes to the new stock aspect bounds and
    // queues another pinned-window update.
    call(
        &mut service,
        "setPictureInPictureParams",
        &[
            token_value(),
            pip_params(Some((1, 1)), None, None, None, None),
        ],
    )
    .expect("resize pinned PiP to 1:1");
    {
        let guard = wms.lock().unwrap();
        let task = guard.task_bounds(task_id).unwrap();
        assert_eq!(task.bounds, RectI::new(571, 1828, 1038, 2295));
        assert_eq!(task.windowing_mode, WINDOWING_MODE_PINNED);
    }
    let state = shared.lock().unwrap();
    assert_eq!(
        state.pip.pinned.as_ref().unwrap().bounds,
        [571, 1828, 1038, 2295]
    );
    let commands = state.pip.commands.lock().unwrap().clone();
    assert_eq!(
        commands.back().unwrap().control_line(),
        format!("PIPWINDOW 571 1828 1038 2295 571 1828 1038 2295 {ACTIVITY}")
    );
    drop(state);

    // Detaching the feature clears the pinned task bounds.
    shared.lock().unwrap().clear_picture_in_picture_state();
    assert!(wms.lock().unwrap().task_bounds(task_id).is_none());
}

#[test]
fn source_hint_offsets_against_task_bounds_and_validates_destination() {
    let shared = state_with_activity(ACTIVITY);
    let wms = attach_wms(&shared);
    let task_id = shared
        .lock()
        .unwrap()
        .activities
        .iter()
        .find(|a| a.activity == ACTIVITY)
        .unwrap()
        .task_id;
    wms.lock()
        .unwrap()
        .set_task_bounds(
            task_id,
            RectI::new(100, 200, 1080, 2300),
            WINDOWING_MODE_FREEFORM,
        );
    let mut service = controller(&shared);
    call(
        &mut service,
        "enterPictureInPictureMode",
        &[
            token_value(),
            pip_params(Some((16, 9)), None, Some((10, 20, 700, 1000)), None, None),
        ],
    )
    .expect("enter PiP with source hint");
    let state = shared.lock().unwrap();
    assert_eq!(
        state.pip.params[&TOKEN].source_rect_hint,
        Some((110, 220, 800, 1200)),
        "source hint is offset by the task's current bounds"
    );
    let pinned = state.pip.pinned.as_ref().unwrap();
    assert_eq!(pinned.bounds, [440, 1959, 1038, 2295]);
    assert_eq!(
        pinned.source_rect_hint,
        Some([110, 220, 800, 1200]),
        "valid hint is contained by the old task bounds and larger than the destination"
    );
}

#[test]
fn pinned_entry_refreshes_compositor_layer_placement_z() {
    let rig = c1_rig::rig();
    let shared = state_with_activity(ACTIVITY);
    let wms = Arc::new(Mutex::new(WmsState::new_with_insets(InsetsMode::Report)));
    wms.lock().unwrap().set_compositor(Arc::clone(&rig.state));
    shared.lock().unwrap().wms = Some(Arc::clone(&wms));

    let (a, b, a_layer, b_layer) = {
        let mut guard = wms.lock().unwrap();
        let params_a = LayoutParams::application(PKG, ACTIVITY);
        let a = guard
            .add_to_display_as_user(BinderId(0x9101), params_a.clone(), 0)
            .unwrap()
            .window;
        let mut surface_a = guard.relayout(a, params_a, 1).unwrap().surface;
        let a_layer = guard
            .bind_surface_layer(&mut surface_a, &rig.state)
            .expect("layer a");
        guard.publish_layer_placement(a_layer, a, &rig.state);
        let params_b = LayoutParams::application(PKG, PLAIN_ACTIVITY);
        let b = guard
            .add_to_display_as_user(BinderId(0x9102), params_b.clone(), 0)
            .unwrap()
            .window;
        let mut surface_b = guard.relayout(b, params_b, 2).unwrap().surface;
        let b_layer = guard
            .bind_surface_layer(&mut surface_b, &rig.state)
            .expect("layer b");
        guard.publish_layer_placement(b_layer, b, &rig.state);
        guard.bind_task_activity(11, PLAIN_ACTIVITY);
        (a, b, a_layer, b_layer)
    };
    let placement_z = |binding: raydo_services::wms::SurfaceLayerBinding| {
        rig.state
            .lock()
            .unwrap()
            .layer(binding.handle)
            .and_then(|layer| layer.placement)
            .expect("published placement")
            .z
    };
    assert!(placement_z(b_layer) > placement_z(a_layer));

    let mut service = controller(&shared);
    call(
        &mut service,
        "enterPictureInPictureMode",
        &[
            token_value(),
            pip_params(Some((16, 9)), None, None, None, None),
        ],
    )
    .expect("enter PiP");
    assert!(
        placement_z(a_layer) > placement_z(b_layer),
        "raising the pinned task refreshes C1 layer z without a relayout"
    );
    let mut guard = wms.lock().unwrap();
    let relayout = guard
        .relayout(a, LayoutParams::application(PKG, ACTIVITY), 3)
        .unwrap();
    assert_eq!(relayout.frames.frame, RectI::new(440, 1959, 1038, 2295));
    let mut surface_a = relayout.surface;
    let rebound = guard
        .bind_surface_layer(&mut surface_a, &rig.state)
        .expect("same layer");
    assert_eq!(rebound.handle, a_layer.handle);
    guard.publish_layer_placement(rebound, a, &rig.state);
    let placed = rig
        .state
        .lock()
        .unwrap()
        .layer(rebound.handle)
        .and_then(|layer| layer.placement)
        .unwrap();
    assert_eq!(placed.z, placement_z(a_layer));
    let _ = b;
}

fn reference() -> DisplaySpec {
    DisplaySpec::reference_1080x2400()
}

#[test]
fn host_helpers_snapshot_expand_close_and_stale_command_cleanup() {
    let shared = state_with_activity(ACTIVITY);
    let wms = attach_wms(&shared);
    {
        let mut guard = shared.lock().unwrap();
        assert!(guard.picture_in_picture_snapshot().is_none());
        let err = guard
            .host_expand_picture_in_picture()
            .expect_err("expand without a pinned task fails");
        assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
        let err = guard
            .host_close_picture_in_picture()
            .expect_err("close without a pinned task fails");
        assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
        let err = guard
            .host_pip_action(0)
            .expect_err("action without a pinned task fails");
        assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    }

    let transition = shared
        .lock()
        .unwrap()
        .host_enter_picture_in_picture()
        .expect("host enter PiP");
    assert_eq!(transition.activity, ACTIVITY);
    assert_eq!(transition.process, 0);
    assert_eq!(transition.windowing_mode, WINDOWING_MODE_PINNED);
    assert_eq!(transition.bounds, RectI::new(440, 1959, 1038, 2295));
    assert_eq!(transition.app_bounds, transition.bounds);
    let task_id = transition.task_id;
    {
        let mut guard = shared.lock().unwrap();
        assert!(guard.pip.commands.lock().unwrap().is_empty());
        let pinned = guard.pip.pinned.as_ref().expect("pinned record");
        assert_eq!(pinned.token, TOKEN);
        assert_eq!(pinned.task_id, task_id);
        let snapshot = guard
            .picture_in_picture_snapshot()
            .expect("snapshot while pinned");
        assert_eq!(snapshot["mode"], "pinned");
        assert_eq!(snapshot["active"], true);
        assert_eq!(snapshot["task_id"], task_id);
        assert_eq!(snapshot["activity"], ACTIVITY);
        assert_eq!(snapshot["process"], 0);
        assert_eq!(snapshot["windowing_mode"], WINDOWING_MODE_PINNED);
        assert_eq!(snapshot["in_picture_in_picture_mode"], true);
        assert_eq!(snapshot["bounds"], serde_json::json!([440, 1959, 1038, 2295]));
        assert_eq!(snapshot["app_bounds"], serde_json::json!([440, 1959, 1038, 2295]));
        assert_eq!(snapshot["menu_open"], false);
        assert_eq!(snapshot["source_rect_hint"], serde_json::Value::Null);
        assert_eq!(snapshot["params"]["has_set_aspect_ratio"], false);
        assert_eq!(snapshot["params"]["actions"], serde_json::json!([]));
        assert_eq!(snapshot["params"]["seamless_resize_enabled"], true);
        let err = guard
            .host_enter_picture_in_picture()
            .expect_err("a second pinned task is refused");
        assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    }
    assert!(wms.lock().unwrap().task_bounds(task_id).is_some());

    // The guest reports the PiP pause; the pinned task has a stale queued
    // PIPWINDOW from before and the menu is open when the agent expands.
    {
        let mut guard = shared.lock().unwrap();
        let record = guard
            .activities
            .iter_mut()
            .find(|record| record.token == TOKEN)
            .expect("activity");
        record.lifecycle = ActivityLifecycle::Paused;
        guard.pip.menu_open = true;
        guard.pip.commands.lock().unwrap().push_back(GuestCommand::PipWindow {
            task: task_id,
            process: 0,
            rect: RectI::new(440, 1959, 1038, 2295),
            app_bounds: RectI::new(440, 1959, 1038, 2295),
            activity: Some(ACTIVITY.to_string()),
        });
    }
    let expanded = {
        let mut guard = shared.lock().unwrap();
        guard.host_expand_picture_in_picture().expect("expand PiP")
    };
    assert_eq!(expanded.task_id, task_id);
    assert_eq!(expanded.activity, ACTIVITY);
    assert_eq!(expanded.windowing_mode, raydo_wm::WINDOWING_MODE_FULLSCREEN);
    assert_eq!(expanded.bounds, RectI::new(0, 0, 1080, 2400));
    assert_eq!(expanded.app_bounds, RectI::new(0, 0, 1080, 2400));
    assert!(wms
        .lock()
        .unwrap()
        .task_bounds(task_id)
        .is_none());
    {
        let guard = shared.lock().unwrap();
        assert!(guard.pip.pinned.is_none());
        assert!(!guard.pip.menu_open);
        assert!(guard.pip.commands.lock().unwrap().is_empty());
        assert!(guard.picture_in_picture_snapshot().is_none());
        let record = guard
            .activities
            .iter()
            .find(|record| record.token == TOKEN)
            .unwrap();
        assert_eq!(record.lifecycle, ActivityLifecycle::Resumed);
        assert!(guard.pending_lifecycle_calls.iter().any(|call| {
            call.token == TOKEN && matches!(call.item, ClientTransactionItem::ResumeActivity)
        }));
    }

    // Re-enter, queue a stale PIPWINDOW, then close: the close finishes the
    // activity and drops the stale command.
    shared
        .lock()
        .unwrap()
        .host_enter_picture_in_picture()
        .expect("re-enter PiP");
    {
        let mut guard = shared.lock().unwrap();
        guard.pip.menu_open = true;
        guard.pip.commands.lock().unwrap().push_back(GuestCommand::PipWindow {
            task: task_id,
            process: 0,
            rect: RectI::new(440, 1959, 1038, 2295),
            app_bounds: RectI::new(440, 1959, 1038, 2295),
            activity: Some(ACTIVITY.to_string()),
        });
    }
    let closed = {
        let mut guard = shared.lock().unwrap();
        guard.host_close_picture_in_picture().expect("close PiP")
    };
    assert_eq!(closed.activity, ACTIVITY);
    assert_eq!(closed.task_id, task_id);
    assert!(wms
        .lock()
        .unwrap()
        .task_bounds(task_id)
        .is_none());
    {
        let guard = shared.lock().unwrap();
        assert!(guard.pip.pinned.is_none());
        assert!(!guard.pip.menu_open);
        assert!(guard.pip.commands.lock().unwrap().is_empty());
        assert!(guard
            .activities
            .iter()
            .find(|record| record.token == TOKEN)
            .unwrap()
            .finished);
    }
    let err = shared
        .lock()
        .unwrap()
        .host_close_picture_in_picture()
        .expect_err("second close fails");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
}

#[test]
fn host_enter_reports_stock_errors_without_a_foreground_activity() {
    let shared = state_with_activity(ACTIVITY);
    {
        let mut guard = shared.lock().unwrap();
        guard.supports_picture_in_picture = false;
        let err = guard
            .host_enter_picture_in_picture()
            .expect_err("feature off");
        match err {
            ServiceError::Android { code, message } => {
                assert_eq!(code, EX_ILLEGAL_STATE);
                assert_eq!(
                    message,
                    "enterPictureInPictureMode: Device doesn't support picture-in-picture mode."
                );
            }
            other => panic!("expected android exception, got {other:?}"),
        }
        guard.supports_picture_in_picture = true;
        guard
            .ams
            .manifests
            .picture_in_picture_activities
            .clear();
        let err = guard
            .host_enter_picture_in_picture()
            .expect_err("activity does not support PiP");
        match err {
            ServiceError::Android { code, message } => {
                assert_eq!(code, EX_ILLEGAL_STATE);
                assert_eq!(
                    message,
                    "enterPictureInPictureMode: Current activity does not support picture-in-picture."
                );
            }
            other => panic!("expected android exception, got {other:?}"),
        }
        guard
            .ams
            .manifests
            .picture_in_picture_activities
            .insert((PKG.to_string(), ACTIVITY.to_string()));
        let record = guard
            .activities
            .iter_mut()
            .find(|record| record.token == TOKEN)
            .unwrap();
        record.lifecycle = ActivityLifecycle::Stopped;
        record.resumed = false;
        let err = guard
            .host_enter_picture_in_picture()
            .expect_err("no resumed foreground activity");
        assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
        assert!(err.to_string().contains("no foreground activity"), "{err}");
        assert!(guard.pip.pinned.is_none());
    }
}

fn register_sender(state: &Arc<Mutex<AtmsState>>, binder: u64) -> u64 {
    let mut guard = state.lock().unwrap();
    guard.ams.intent_senders.bind_nodes(vec![binder]);
    let intent = raydo_services::ams::IntentFacts::explicit(PKG, ACTIVITY);
    guard
        .ams
        .intent_senders
        .get_intent_sender(
            raydo_services::pending_intent::TYPE_ACTIVITY,
            PKG,
            0,
            raydo_services::pending_intent::FLAG_IMMUTABLE,
            vec![intent],
            vec![None],
            None,
            raydo_services::ams::BroadcastSender::system(),
        )
        .expect("getIntentSender")
        .expect("sender binder")
}

#[test]
fn host_pip_action_fires_enabled_actions_and_refuses_disabled_missing_or_cancelled() {
    let shared = state_with_activity(ACTIVITY);
    {
        let mut guard = shared.lock().unwrap();
        guard.ams.manifests.packages.push(raydo_services::ams::PackageRecord {
            package: PKG.to_string(),
            uid: 0x1000,
            activities: vec![raydo_services::ams::DeclaredComponent {
                package: PKG.to_string(),
                class: ACTIVITY.to_string(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            }],
            ..Default::default()
        });
    }
    let sender = register_sender(&shared, 601);
    {
        let mut guard = shared.lock().unwrap();
        let mut params = PipParams::empty();
        params.actions_set = true;
        params.actions = vec![
            PipAction {
                title: Some("Pause".to_string()),
                description: Some("Pause playback".to_string()),
                enabled: true,
                should_show_icon: true,
                pending_intent: sender,
            },
            PipAction {
                title: Some("Disabled".to_string()),
                description: None,
                enabled: false,
                should_show_icon: true,
                pending_intent: sender,
            },
            PipAction {
                title: Some("Missing".to_string()),
                description: None,
                enabled: true,
                should_show_icon: true,
                pending_intent: 0x999,
            },
            PipAction {
                title: Some("No sender".to_string()),
                description: None,
                enabled: true,
                should_show_icon: true,
                pending_intent: 0,
            },
        ];
        guard.pip.params.insert(TOKEN, params);
        guard
            .host_enter_picture_in_picture()
            .expect("enter PiP with actions");
        guard.pip.menu_open = true;
    }

    let fired = shared
        .lock()
        .unwrap()
        .host_pip_action(0)
        .expect("enabled action fires");
    assert_eq!(fired.index, 0);
    assert_eq!(fired.title.as_deref(), Some("Pause"));
    assert_eq!(fired.sender, sender);
    assert!(fired.start_result >= 0, "{fired:?}");
    {
        let guard = shared.lock().unwrap();
        assert!(!guard.pip.menu_open);
        let record = guard.ams.intent_senders.record(sender).expect("sender record");
        assert_eq!(record.sends.len(), 1);
    }

    let disabled = shared
        .lock()
        .unwrap()
        .host_pip_action(1)
        .expect_err("disabled action is refused");
    assert!(matches!(disabled, ServiceError::IllegalState { .. }), "{disabled:?}");
    assert!(disabled.to_string().contains("disabled"), "{disabled}");

    let missing = shared
        .lock()
        .unwrap()
        .host_pip_action(2)
        .expect_err("missing sender is refused");
    assert!(matches!(missing, ServiceError::IllegalState { .. }), "{missing:?}");
    assert!(
        missing.to_string().contains("not a live pending-intent sender"),
        "{missing}"
    );

    let no_sender = shared
        .lock()
        .unwrap()
        .host_pip_action(3)
        .expect_err("zero sender is refused");
    assert!(matches!(no_sender, ServiceError::IllegalState { .. }), "{no_sender:?}");
    assert!(no_sender.to_string().contains("no PendingIntent"), "{no_sender}");

    let out_of_range = shared
        .lock()
        .unwrap()
        .host_pip_action(9)
        .expect_err("out-of-range action is refused");
    assert!(matches!(out_of_range, ServiceError::IllegalState { .. }), "{out_of_range:?}");

    shared
        .lock()
        .unwrap()
        .ams
        .intent_senders
        .cancel(sender);
    let cancelled = shared
        .lock()
        .unwrap()
        .host_pip_action(0)
        .expect_err("cancelled sender is refused");
    assert!(matches!(cancelled, ServiceError::IllegalState { .. }), "{cancelled:?}");
    assert!(cancelled.to_string().contains("cancelled"), "{cancelled}");
}

fn params_with_actions(
    shared: &Arc<Mutex<AtmsState>>,
    sender: u64,
    close_sender: Option<(u64, bool)>,
) {
    let mut guard = shared.lock().unwrap();
    let mut params = PipParams::empty();
    params.actions_set = true;
    params.actions = vec![
        PipAction {
            title: Some("Pause".to_string()),
            description: Some("Pause playback".to_string()),
            enabled: true,
            should_show_icon: true,
            pending_intent: sender,
        },
        PipAction {
            title: Some("Disabled".to_string()),
            description: None,
            enabled: false,
            should_show_icon: true,
            pending_intent: sender,
        },
    ];
    if let Some((close_sender, enabled)) = close_sender {
        params.close_action_set = true;
        params.close_action = Some(PipAction {
            title: Some("Close".to_string()),
            description: None,
            enabled,
            should_show_icon: true,
            pending_intent: close_sender,
        });
    }
    guard.pip.params.insert(TOKEN, params);
}

#[test]
fn host_pip_menu_tap_hit_tests_items_toggles_and_dismisses() {
    let shared = state_with_activity(ACTIVITY);
    let wms = attach_wms(&shared);
    let _ = wms;
    params_with_actions(&shared, 0, None);
    shared
        .lock()
        .unwrap()
        .host_enter_picture_in_picture()
        .expect("enter PiP");
    let tap = |x: i32, y: i32| {
        shared
            .lock()
            .unwrap()
            .host_pip_tap(x, y)
    };
    assert_eq!(tap(10, 10), raydo_services::atms::PipMenuTap::NotHandled);
    assert_eq!(
        tap(500, 2000),
        raydo_services::atms::PipMenuTap::Toggled { open: true }
    );
    let snapshot = shared
        .lock()
        .unwrap()
        .picture_in_picture_snapshot()
        .expect("pinned snapshot");
    assert_eq!(snapshot["menu_open"], true);
    assert_eq!(snapshot["menu"]["open"], true);
    let bounds = snapshot["bounds"].as_array().unwrap();
    assert_eq!(
        bounds.iter().map(|v| v.as_i64().unwrap()).collect::<Vec<_>>(),
        vec![440, 1959, 1038, 2295]
    );
    let menu_bounds = snapshot["menu"]["bounds"].as_array().unwrap();
    assert_eq!(
        menu_bounds.iter().map(|v| v.as_i64().unwrap()).collect::<Vec<_>>(),
        vec![440, 2169, 1038, 2295]
    );
    let items = snapshot["menu"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 4);
    assert_eq!(items[0]["kind"], "close");
    assert_eq!(items[0]["enabled"], true);
    assert_eq!(items[0]["bounds"], serde_json::json!([440, 2169, 589, 2295]));
    assert_eq!(items[1]["kind"], "action");
    assert_eq!(items[1]["index"], 0);
    assert_eq!(items[1]["title"], "Pause");
    assert_eq!(items[1]["enabled"], true);
    assert_eq!(items[2]["kind"], "action");
    assert_eq!(items[2]["index"], 1);
    assert_eq!(items[2]["title"], "Disabled");
    assert_eq!(items[2]["enabled"], false);
    assert_eq!(items[3]["kind"], "expand");
    assert_eq!(items[3]["bounds"], serde_json::json!([888, 2169, 1038, 2295]));
    let center = |item: &serde_json::Value| {
        let bounds = item["bounds"].as_array().unwrap();
        (
            (bounds[0].as_i64().unwrap() + bounds[2].as_i64().unwrap()) as i32 / 2,
            (bounds[1].as_i64().unwrap() + bounds[3].as_i64().unwrap()) as i32 / 2,
        )
    };
    let (x, y) = center(&items[2]);
    assert_eq!(
        tap(x, y),
        raydo_services::atms::PipMenuTap::Action {
            index: 1,
            enabled: false
        }
    );
    assert!(
        shared.lock().unwrap().pip.menu_open,
        "a disabled action leaves the menu open"
    );
    let (x, y) = center(&items[1]);
    assert_eq!(
        tap(x, y),
        raydo_services::atms::PipMenuTap::Action {
            index: 0,
            enabled: true
        }
    );
    let (x, y) = center(&items[0]);
    assert_eq!(tap(x, y), raydo_services::atms::PipMenuTap::Close);
    let (x, y) = center(&items[3]);
    assert_eq!(tap(x, y), raydo_services::atms::PipMenuTap::Expand);
    // A tap inside the pinned window but outside the menu strip closes the menu.
    assert_eq!(
        tap(500, 2000),
        raydo_services::atms::PipMenuTap::Toggled { open: false }
    );
    assert!(!shared.lock().unwrap().pip.menu_open);
    assert_eq!(
        tap(500, 2000),
        raydo_services::atms::PipMenuTap::Toggled { open: true }
    );
    assert_eq!(tap(10, 10), raydo_services::atms::PipMenuTap::Dismissed);
    assert!(!shared.lock().unwrap().pip.menu_open);
    assert_eq!(tap(10, 10), raydo_services::atms::PipMenuTap::NotHandled);
    shared
        .lock()
        .unwrap()
        .set_pip_menu(true)
        .expect("set_pip_menu while pinned");
    shared
        .lock()
        .unwrap()
        .host_close_picture_in_picture()
        .expect("close PiP");
    let err = shared
        .lock()
        .unwrap()
        .set_pip_menu(true)
        .expect_err("no pinned task");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
}

#[test]
fn host_close_fires_custom_close_action_before_finishing() {
    let shared = state_with_activity(ACTIVITY);
    {
        let mut guard = shared.lock().unwrap();
        guard.ams.manifests.packages.push(raydo_services::ams::PackageRecord {
            package: PKG.to_string(),
            uid: 0x1000,
            activities: vec![raydo_services::ams::DeclaredComponent {
                package: PKG.to_string(),
                class: ACTIVITY.to_string(),
                exported: true,
                launch_mode: 0,
                filters: Vec::new(),
                permission: None,
            }],
            ..Default::default()
        });
    }
    let sender = register_sender(&shared, 701);
    let _wms = attach_wms(&shared);
    params_with_actions(&shared, sender, Some((sender, true)));
    shared
        .lock()
        .unwrap()
        .host_enter_picture_in_picture()
        .expect("enter PiP");
    {
        let mut guard = shared.lock().unwrap();
        assert!(guard.host_pip_tap(500, 2000).eq(&raydo_services::atms::PipMenuTap::Toggled { open: true }));
    }
    let closed = shared
        .lock()
        .unwrap()
        .host_close_picture_in_picture()
        .expect("close PiP");
    assert_eq!(closed.activity, ACTIVITY);
    let guard = shared.lock().unwrap();
    let record = guard.ams.intent_senders.record(sender).expect("sender record");
    assert_eq!(
        record.sends.len(),
        1,
        "the custom close action is invoked before the default close"
    );
    assert!(guard.pip.pinned.is_none());
    assert!(!guard.pip.menu_open);
}

#[test]
fn host_pip_swipe_drags_snaps_and_queues_pip_window() {
    let shared = state_with_activity(ACTIVITY);
    let wms = attach_wms(&shared);
    params_with_actions(&shared, 0, None);
    let transition = shared
        .lock()
        .unwrap()
        .host_enter_picture_in_picture()
        .expect("enter PiP");
    let task_id = transition.task_id;
    {
        let mut guard = shared.lock().unwrap();
        assert_eq!(guard.host_pip_swipe((10, 10), (100, 100)), raydo_services::atms::PipSwipeOutcome::NotHandled);
        assert!(guard.host_pip_tap(500, 2000).eq(&raydo_services::atms::PipMenuTap::Toggled { open: true }));
    }
    assert_eq!(
        shared.lock().unwrap().host_pip_swipe((10, 10), (100, 100)),
        raydo_services::atms::PipSwipeOutcome::DismissedMenu
    );
    assert!(shared.lock().unwrap().host_pip_tap(500, 2000).eq(&raydo_services::atms::PipMenuTap::Toggled { open: true }));
    let outcome = shared
        .lock()
        .unwrap()
        .host_pip_swipe((700, 2100), (200, 2100));
    let raydo_services::atms::PipSwipeOutcome::Moved { transition, changed } = outcome else {
        panic!("expected a moved PiP window, got {outcome:?}");
    };
    assert!(changed);
    assert_eq!(transition.bounds, RectI::new(42, 1959, 640, 2295));
    assert_eq!(transition.app_bounds, RectI::new(42, 1959, 640, 2295));
    assert_eq!(transition.windowing_mode, WINDOWING_MODE_PINNED);
    {
        let guard = wms.lock().unwrap();
        let task = guard.task_bounds(task_id).expect("pinned bounds");
        assert_eq!(task.bounds, RectI::new(42, 1959, 640, 2295));
        assert_eq!(task.windowing_mode, WINDOWING_MODE_PINNED);
    }
    {
        let guard = shared.lock().unwrap();
        assert!(!guard.pip.menu_open);
        assert_eq!(
            guard.pip.pinned.as_ref().unwrap().bounds,
            [42, 1959, 640, 2295]
        );
        let commands = guard.pip.commands.lock().unwrap().clone();
        assert_eq!(commands.len(), 1);
        assert_eq!(
            commands[0].control_line(),
            format!("PIPWINDOW 42 1959 640 2295 42 1959 640 2295 {ACTIVITY}")
        );
    }
    let outcome = shared
        .lock()
        .unwrap()
        .host_pip_swipe((300, 2200), (300, 2200));
    let raydo_services::atms::PipSwipeOutcome::Moved { transition, changed } = outcome else {
        panic!("expected an unchanged PiP window, got {outcome:?}");
    };
    assert!(!changed);
    assert_eq!(transition.bounds, RectI::new(42, 1959, 640, 2295));
    assert_eq!(shared.lock().unwrap().pip.commands.lock().unwrap().len(), 1);
}

#[test]
fn host_pip_menu_overlay_is_a_c1_layer_and_clears_when_closed() {
    let rig = c1_rig::rig();
    let shared = state_with_activity(ACTIVITY);
    let wms = Arc::new(Mutex::new(WmsState::new_with_insets(InsetsMode::Report)));
    wms.lock()
        .unwrap()
        .set_compositor(Arc::clone(&rig.state));
    shared.lock().unwrap().wms = Some(Arc::clone(&wms));
    let base_pixels = vec![255u8; 4 * 4 * 4];
    rig.state
        .lock()
        .unwrap()
        .create_host_layer(
            "base",
            raydo_services::surface_client::LayerPlacement {
                x: 0,
                y: 0,
                z: 0,
                alpha: 1.0,
                dim_amount: 0.0,
                secure: false,
            },
            4,
            4,
            &base_pixels,
        )
        .expect("base host layer");
    let capture_hash = || {
        rig.state
            .lock()
            .unwrap()
            .capture_composite()
            .map(|frame| (frame.pixel_hash, frame.layers))
    };
    let (before_hash, before_layers) = capture_hash().expect("base capture");
    assert_eq!(before_layers, 1);
    shared
        .lock()
        .unwrap()
        .host_enter_picture_in_picture()
        .expect("enter PiP");
    assert_eq!(
        shared.lock().unwrap().host_pip_tap(500, 2000),
        raydo_services::atms::PipMenuTap::Toggled { open: true }
    );
    {
        let guard = shared.lock().unwrap();
        assert!(guard.pip.menu_layer.is_some(), "menu overlay layer created");
    }
    {
        let state = rig.state.lock().unwrap();
        assert!(
            state.layers().any(|layer| layer.name == "raydo-pip-menu"),
            "host menu layer exists in C1"
        );
    }
    let (menu_hash, menu_layers) = capture_hash().expect("menu capture");
    assert!(menu_layers >= 2, "menu layer composites above the window");
    assert_ne!(menu_hash, before_hash, "menu pixels reach the C1 frame");
    assert_eq!(
        shared.lock().unwrap().host_pip_tap(10, 10),
        raydo_services::atms::PipMenuTap::Dismissed
    );
    assert!(shared.lock().unwrap().pip.menu_layer.is_none());
    assert!(
        !rig.state
            .lock()
            .unwrap()
            .layers()
            .any(|layer| layer.name == "raydo-pip-menu"),
        "closing the menu destroys its layer"
    );
    let (closed_hash, closed_layers) = capture_hash().expect("closed capture");
    assert_eq!(closed_layers, 1);
    assert_eq!(closed_hash, before_hash);
    assert_eq!(
        shared.lock().unwrap().host_pip_tap(500, 2000),
        raydo_services::atms::PipMenuTap::Toggled { open: true }
    );
    shared
        .lock()
        .unwrap()
        .host_expand_picture_in_picture()
        .expect("expand PiP");
    assert!(shared.lock().unwrap().pip.menu_layer.is_none());
    assert!(!rig.state
        .lock()
        .unwrap()
        .layers()
        .any(|layer| layer.name == "raydo-pip-menu"));
}

const HOME_PKG: &str = "com.raydo.launcher";
const HOME_ACTIVITY: &str = "com.raydo.launcher.LauncherActivity";
const HOME_TAG: u32 = 1;
const HOME_TOKEN: u64 = GUEST_TAG | ((HOME_TAG as u64) << 34) | 0x51;

fn install_home(state: &mut AtmsState) {
    state.process_started(HOME_TAG, HOME_PKG, 0x1001, 0);
    state.ams.manifests.packages.push(PackageRecord {
        package: HOME_PKG.into(),
        uid: 0x1001,
        activities: vec![DeclaredComponent {
            package: HOME_PKG.into(),
            class: HOME_ACTIVITY.into(),
            exported: true,
            launch_mode: 2,
            filters: vec![Filter {
                actions: vec!["android.intent.action.MAIN".into()],
                categories: vec![
                    "android.intent.category.HOME".into(),
                    "android.intent.category.DEFAULT".into(),
                ],
                ..Default::default()
            }],
            permission: None,
        }],
        ..Default::default()
    });
}

fn home_resumed(state: &mut AtmsState) {
    state.ensure_activity(HOME_TOKEN, HOME_ACTIVITY);
    state.activity_resumed(HOME_TOKEN, true).expect("HOME resumes");
}

fn lifecycle_calls(state: &AtmsState) -> Vec<(u32, u64, ClientTransactionItem)> {
    state
        .pending_lifecycle_calls
        .iter()
        .map(|call| (call.tag, call.token, call.item.clone()))
        .collect()
}

#[test]
fn home_key_auto_enters_pip_before_showing_home() {
    let shared = state_with_activity(ACTIVITY);
    let mut service = controller(&shared);
    call(
        &mut service,
        "setPictureInPictureParams",
        &[
            token_value(),
            pip_params(Some((16, 9)), None, None, Some(true), None),
        ],
    )
    .expect("enable auto-enter");
    {
        let mut guard = shared.lock().unwrap();
        install_home(&mut guard);
        guard.pending_lifecycle_calls.clear();
        guard.pip.commands.lock().unwrap().clear();
    }

    let code = service.launch_home().expect("HOME launch");
    assert_eq!(code, START_SUCCESS);
    {
        let mut guard = shared.lock().unwrap();
        let pinned = guard.pip.pinned.as_ref().expect("HOME auto-entered PiP");
        assert_eq!(pinned.token, TOKEN);
        assert_eq!(pinned.activity, ACTIVITY);
        assert_eq!(guard.home_leave_target, None);
        assert_eq!(
            guard.pip.commands.lock().unwrap()[0].control_line(),
            format!("PIPWINDOW 440 1959 1038 2295 440 1959 1038 2295 {ACTIVITY}")
        );
        assert_eq!(
            lifecycle_calls(&guard),
            vec![(
                0,
                TOKEN,
                ClientTransactionItem::PauseActivity {
                    finished: false,
                    user_leaving: false,
                    auto_entering_pip: true,
                }
            )],
            "auto PiP pauses for the PiP transition before HOME shows"
        );

        home_resumed(&mut guard);
        assert!(
            lifecycle_calls(&guard).len() == 1
                && !lifecycle_calls(&guard).iter().any(|(_, _, item)| matches!(
                    item,
                    ClientTransactionItem::StopActivity { .. }
                )),
            "pinned activity is not paused or stopped again when HOME resumes"
        );
        assert_eq!(guard.tops.get(&HOME_TAG), Some(&HOME_TOKEN));
        assert_eq!(guard.tops.get(&0), None);
    }
}

#[test]
fn home_key_pauses_user_leaving_then_stops_without_pip_entry() {
    let shared = state_with_activity(ACTIVITY);
    let mut service = controller(&shared);
    {
        let mut guard = shared.lock().unwrap();
        install_home(&mut guard);
        guard.pending_lifecycle_calls.clear();
    }
    assert_eq!(service.launch_home().expect("HOME launch"), START_SUCCESS);
    {
        let mut guard = shared.lock().unwrap();
        assert!(guard.pip.pinned.is_none());
        assert_eq!(guard.home_leave_target, Some(TOKEN));
        assert!(guard.pending_lifecycle_calls.is_empty());

        home_resumed(&mut guard);
        assert_eq!(
            lifecycle_calls(&guard),
            vec![(
                0,
                TOKEN,
                ClientTransactionItem::PauseActivity {
                    finished: false,
                    user_leaving: true,
                    auto_entering_pip: false,
                }
            )],
            "HOME sends the stock user-leaving pause and defers the stop"
        );
        assert_eq!(guard.home_leave_paused, Some(TOKEN));

        guard.activity_paused(TOKEN).expect("guest pauses");
        assert_eq!(
            lifecycle_calls(&guard),
            vec![
                (
                    0,
                    TOKEN,
                    ClientTransactionItem::PauseActivity {
                        finished: false,
                        user_leaving: true,
                        auto_entering_pip: false,
                    }
                ),
                (
                    0,
                    TOKEN,
                    ClientTransactionItem::StopActivity { show_window: false }
                ),
            ],
            "without PiP entry the activity stops after it reports paused"
        );
        assert_eq!(guard.home_leave_paused, None);
    }
}

#[test]
fn legacy_on_user_leave_hint_entry_enters_pip_without_extra_pause_or_stop() {
    let shared = state_with_activity(ACTIVITY);
    let mut service = controller(&shared);
    {
        let mut guard = shared.lock().unwrap();
        install_home(&mut guard);
        guard.pending_lifecycle_calls.clear();
        guard.pip.commands.lock().unwrap().clear();
    }
    assert_eq!(service.launch_home().expect("HOME launch"), START_SUCCESS);
    {
        let mut guard = shared.lock().unwrap();
        home_resumed(&mut guard);
        assert_eq!(guard.home_leave_paused, Some(TOKEN));
        assert_eq!(guard.pending_lifecycle_calls.len(), 1);
    }

    let entered = call(
        &mut service,
        "enterPictureInPictureMode",
        &[
            token_value(),
            pip_params(Some((16, 9)), None, None, Some(false), None),
        ],
    )
    .expect("legacy entry inside onUserLeaveHint");
    assert_eq!(entered.reply, vec![Value::Bool(true)]);
    {
        let mut guard = shared.lock().unwrap();
        let pinned = guard.pip.pinned.as_ref().expect("pinned by legacy entry");
        assert_eq!(pinned.token, TOKEN);
        assert_eq!(guard.pip.commands.lock().unwrap().len(), 1);
        let messages: Vec<String> = guard
            .protocol_events
            .iter()
            .filter_map(|event| match &event.body {
                raydo_protocol::EventBody::Log { message, .. } => Some(message.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages
                .iter()
                .filter(|message| message.contains("user_leaving: true"))
                .count(),
            1,
            "the user-leaving pause was queued once"
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("auto_entering_pip: true")),
            "legacy entry does not add an autoEnteringPip pause"
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.contains("withdrew superseded")),
            "legacy entry keeps the in-flight user-leaving pause"
        );

        guard.activity_paused(TOKEN).expect("guest pauses");
        assert_eq!(guard.home_leave_paused, None);
        assert!(
            lifecycle_calls(&guard).is_empty(),
            "a pinned activity is not stopped after its HOME pause"
        );
        assert_eq!(
            guard
                .activities
                .iter()
                .find(|record| record.token == TOKEN)
                .unwrap()
                .lifecycle,
            ActivityLifecycle::Paused
        );
    }
}

#[test]
fn home_without_installed_launcher_fails_without_mutating_pip() {
    let shared = state_with_activity(ACTIVITY);
    let mut service = controller(&shared);
    shared.lock().unwrap().pending_lifecycle_calls.clear();
    let err = service.launch_home().expect_err("no HOME installed");
    assert!(matches!(err, ServiceError::IllegalState { .. }), "{err:?}");
    let guard = shared.lock().unwrap();
    assert!(guard.pip.pinned.is_none());
    assert_eq!(guard.home_leave_target, None);
    assert_eq!(guard.home_leave_paused, None);
    assert!(guard.pending_lifecycle_calls.is_empty());
}

#[test]
fn pinned_window_stays_above_new_fullscreen_home_window() {
    let shared = state_with_activity(ACTIVITY);
    let wms = attach_wms(&shared);
    {
        let mut guard = wms.lock().unwrap();
        let params = LayoutParams::application(PKG, ACTIVITY);
        let app = guard
            .add_to_display_as_user(BinderId(0x9301), params.clone(), 0)
            .unwrap()
            .window;
        guard.relayout(app, params, 1).unwrap();
    }
    shared
        .lock()
        .unwrap()
        .host_enter_picture_in_picture()
        .expect("enter PiP");
    let task_id = shared.lock().unwrap().pip.pinned.as_ref().unwrap().task_id;

    let mut guard = wms.lock().unwrap();
    assert_eq!(guard.task_activity(task_id).as_deref(), Some(ACTIVITY));
    let app = guard
        .wm
        .windows
        .iter()
        .find(|(_, window)| window.params.title.as_deref() == Some(ACTIVITY))
        .map(|(id, _)| *id)
        .expect("pinned window");
    let params = LayoutParams::application(HOME_PKG, HOME_ACTIVITY);
    let home = guard
        .add_to_display_as_user(BinderId(0x9302), params.clone(), 0)
        .unwrap()
        .window;
    let relayout = guard.relayout(home, params, 2).unwrap();
    assert_eq!(
        relayout.frames.frame,
        DisplaySpec::reference_1080x2400().frame,
        "HOME keeps fullscreen bounds, not the pinned task bounds"
    );
    assert!(
        guard.wm.windows.get(&app).unwrap().z > guard.wm.windows.get(&home).unwrap().z,
        "the pinned PiP window stays above the new fullscreen HOME window"
    );
}

#[test]
fn stock_bounds_match_api34_shell_resources() {
    let display = reference();
    assert_eq!(
        inset_bounds(&display),
        RectI::new(42, 170, 1038, 2295),
        "16dp edge insets around stable [0,128,0,63]"
    );
    assert_eq!(max_size(&display, PIP_DEFAULT_ASPECT_RATIO), (996, 560));
    assert_eq!(min_size(&display, PIP_DEFAULT_ASPECT_RATIO), (505, 284));
    assert_eq!(default_size(&display, PIP_DEFAULT_ASPECT_RATIO), (598, 336));
    assert_eq!(default_bounds(&display), RectI::new(440, 1959, 1038, 2295));
    assert_eq!(
        entry_bounds(&display, PIP_DEFAULT_ASPECT_RATIO),
        RectI::new(440, 1959, 1038, 2295)
    );
    assert_eq!(default_size(&display, 1.0), (467, 467));
    assert_eq!(entry_bounds(&display, 1.0), RectI::new(571, 1828, 1038, 2295));
    assert_eq!(default_size(&display, 0.5), (299, 598));
    let portrait = entry_bounds(&display, 0.5);
    assert_eq!(
        (portrait.right, portrait.bottom, portrait.width(), portrait.height()),
        (1038, 2295, 299, 598)
    );
    let default = entry_bounds(&display, PIP_DEFAULT_ASPECT_RATIO);
    let square = adjusted_bounds(&display, default, 1.0);
    assert_eq!(square, RectI::new(571, 1828, 1038, 2295));
    assert_eq!(
        adjusted_bounds(&display, square, PIP_DEFAULT_ASPECT_RATIO),
        default
    );
    assert_eq!(
        entry_bounds(&display, 9.0),
        default_bounds(&display),
        "invalid ratios do not transform bounds"
    );
    let task = RectI::new(0, 0, 1080, 2400);
    let hint = RectI::new(100, 200, 900, 1400);
    assert_eq!(valid_source_hint(Some(hint), task, default), Some(hint));
    assert_eq!(
        valid_source_hint(Some(RectI::new(100, 200, 500, 400)), task, default),
        None,
        "hint narrower than destination is rejected"
    );
    assert_eq!(
        valid_source_hint(Some(RectI::new(-1, 0, 800, 600)), task, default),
        None,
        "hint outside task bounds is rejected"
    );
}
