//! Slice 1: stock API-34 `IActivityClientController` PiP validation, errors
//! and lifecycle entry (`enterPictureInPictureMode` / `setPictureInPictureParams`).

#[path = "support/c1_rig.rs"]
mod c1_rig;

use std::sync::{Arc, Mutex};

use acos_parcel::binder::BinderId;
use acos_services::atms::{
    ActivityLifecycle, AtmsInterface, AtmsService, AtmsState, PIP_DEFAULT_ASPECT_RATIO,
};
use acos_services::exception::{EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE};
use acos_services::host::{CallResult, ServiceObject, Wiring};
use acos_services::pip_bounds::{
    adjusted_bounds, default_bounds, default_size, entry_bounds, inset_bounds, max_size,
    min_size, valid_source_hint,
};
use acos_services::value::{Parcelable, Value};
use acos_services::wms::{InsetsMode, WmsState};
use acos_services::{GuestCommand, ServiceError};
use acos_wm::codec::LayoutParams;
use acos_wm::{DisplaySpec, RectI, WINDOWING_MODE_FREEFORM, WINDOWING_MODE_PINNED};

const CLIENT: &str = "android.app.IActivityClientController";
const PKG: &str = "dev.acos.fixtures.pip";
const ACTIVITY: &str = "dev.acos.fixtures.pip.PipActivity";
const PLAIN_ACTIVITY: &str = "dev.acos.fixtures.pip.PlainActivity";
const GUEST_TAG: u64 = 1 << 32;
const TOKEN: u64 = GUEST_TAG | 0x41;

fn method(name: &str) -> acos_aidl::MethodInfo {
    acos_aidl::lookup_by_name(CLIENT, name)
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
        acos_protocol::EventBody::Log { message, .. }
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
    let placement_z = |binding: acos_services::wms::SurfaceLayerBinding| {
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
