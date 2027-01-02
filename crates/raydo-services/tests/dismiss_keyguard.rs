use std::sync::{Arc, Mutex};

use raydo_parcel::BinderId;
use raydo_services::atms::{AtmsInterface, AtmsService, AtmsState};
use raydo_services::host::{CallResult, ServiceObject, Wiring};
use raydo_services::value::Value;

const GUEST_TAG: u64 = 1 << 32;

fn attached() -> Arc<Mutex<AtmsState>> {
    let mut state = AtmsState::new();
    state.attach_application(0x1000, 7, "dev.acos.fixtures.counter");
    state.finish_attach_application(7).expect("finish attach");
    Arc::new(Mutex::new(state))
}

fn service(state: &Arc<Mutex<AtmsState>>) -> AtmsService {
    AtmsService::new(
        AtmsInterface::ClientController,
        Arc::clone(state),
        Wiring::default(),
    )
}

fn call(service: &mut AtmsService, name: &str, args: &[Value]) -> raydo_services::Result<CallResult> {
    let method = raydo_aidl::lookup_by_name("android.app.IActivityClientController", name)
        .unwrap_or_else(|| panic!("IActivityClientController.{name} is in the image tables"))
        .clone();
    service.call("android.app.IActivityClientController", &method, args)
}

fn binder(id: u64) -> Value {
    Value::Binder(Some(BinderId(id)))
}

fn dismiss(service: &mut AtmsService, token: u64, callback: u64) -> CallResult {
    call(
        service,
        "dismissKeyguard",
        &[
            binder(token),
            binder(callback),
            Value::Cond {
                present: false,
                values: Vec::new(),
            },
        ],
    )
    .expect("dismissKeyguard is handled")
}

#[test]
fn unlocked_device_succeeds_the_keyguard_callback() {
    let state = attached();
    let mut service = service(&state);
    let token = GUEST_TAG | 0x123;
    let callback = GUEST_TAG | 0x456;
    call(&mut service, "activityResumed", &[binder(token), Value::Bool(true)])
        .expect("activityResumed");

    let result = dismiss(&mut service, token, callback);
    assert!(result.reply.is_empty());
    assert_eq!(result.deliveries.len(), 1);
    let delivery = &result.deliveries[0];
    assert_eq!(delivery.target, BinderId(callback));
    assert_eq!(
        delivery.interface,
        "com.android.internal.policy.IKeyguardDismissCallback"
    );
    assert_eq!(delivery.method, "onDismissSucceeded");
    assert_eq!(delivery.code, 2);
    let info = raydo_aidl::lookup_by_name(
        "com.android.internal.policy.IKeyguardDismissCallback",
        "onDismissSucceeded",
    )
    .expect("interface is decoded");
    assert!(info.oneway);
    assert!(info.args.is_empty());
}

#[test]
fn unknown_token_reports_dismiss_error() {
    let state = attached();
    let mut service = service(&state);
    let callback = GUEST_TAG | 0x999;

    let result = dismiss(&mut service, GUEST_TAG | 0x777, callback);
    assert!(result.reply.is_empty());
    assert_eq!(result.deliveries.len(), 1);
    let delivery = &result.deliveries[0];
    assert_eq!(delivery.target, BinderId(callback));
    assert_eq!(delivery.method, "onDismissError");
    assert_eq!(delivery.code, 1);
}
