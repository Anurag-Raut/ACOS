//! Slice 1: stock API-34 `IActivityClientController` PiP validation, errors
//! and lifecycle entry (`enterPictureInPictureMode` / `setPictureInPictureParams`).

use std::sync::{Arc, Mutex};

use acos_parcel::binder::BinderId;
use acos_services::atms::{ActivityLifecycle, AtmsInterface, AtmsService, AtmsState};
use acos_services::exception::{EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE};
use acos_services::host::{CallResult, ServiceObject, Wiring};
use acos_services::value::{Parcelable, Value};
use acos_services::ServiceError;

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
