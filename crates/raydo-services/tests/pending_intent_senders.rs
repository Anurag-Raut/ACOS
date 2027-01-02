//! W-SENDERS: live `PendingIntent` senders are created on demand, with no
//! sixteen-node pool. The proof walks 200 mixed activity/broadcast/service
//! senders, then checks a cancelled and a one-shot sender free their nodes
//! when the guest releases the binder.

use std::sync::{Arc, Mutex};

use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::BinderId;
use raydo_services::ams::{IntentFacts, START_SUCCESS};
use raydo_services::atms::{AtmsInterface, AtmsService, AtmsState};
use raydo_services::host::{CallResult, ServiceHost, ServiceObject, Wiring};
use raydo_services::pending_intent::{
    DESCRIPTOR, FLAG_IMMUTABLE, FLAG_ONE_SHOT, TYPE_ACTIVITY, TYPE_BROADCAST, TYPE_SERVICE,
};
use raydo_services::value::{Parcelable, Value};

const IACTIVITY_MANAGER: &str = "android.app.IActivityManager";
const PACKAGE: &str = "app.one";
const UID: i32 = 10_120;
const PID: i32 = 91;

fn installed() -> (ServiceHost, Arc<Mutex<AtmsState>>) {
    let mut host = ServiceHost::new();
    raydo_services::registry::install(&mut host);
    host.permission_store()
        .expect("permission store")
        .lock()
        .expect("store")
        .set_uid_grants(vec![(UID, PACKAGE.to_string(), Vec::new())]);
    let state = {
        let object = host
            .ensure("android.app.IActivityTaskManager")
            .expect("atms service");
        object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<AtmsService>())
            .expect("AtmsService")
            .shared_state()
    };
    (host, state)
}

fn call(
    service: &mut AtmsService,
    name: &str,
    args: &[Value],
) -> raydo_services::error::Result<CallResult> {
    let method = raydo_aidl::lookup_by_name(IACTIVITY_MANAGER, name)
        .unwrap_or_else(|| panic!("{IACTIVITY_MANAGER}::{name} in the AIDL table"))
        .clone();
    push_calling_identity(UID as u32, PID);
    let result = service.call(IACTIVITY_MANAGER, &method, args);
    pop_calling_identity();
    result
}

fn get_sender_args(kind: i32, request: i32, flags: i32, facts: &IntentFacts) -> Vec<Value> {
    vec![
        Value::Int(kind),
        Value::Str(Some(PACKAGE.into())),
        Value::Binder(None),
        Value::Str(None),
        Value::Int(request),
        Value::List(Some(vec![Value::Parcelable(facts.to_parcelable())])),
        Value::StringArray(None),
        Value::Int(flags),
        Value::Bundle(None),
        Value::Int(0),
    ]
}

fn reply_binder(reply: &[Value]) -> u64 {
    match reply {
        [Value::Binder(Some(binder))] => binder.0,
        other => panic!("expected one sender binder, got {other:?}"),
    }
}

fn send_args(sender: u64, code: i32) -> Vec<Value> {
    vec![
        Value::Binder(None),
        Value::Binder(Some(BinderId(sender))),
        Value::Binder(None),
        Value::Int(code),
        Value::TypedObject(Parcelable::Null),
        Value::Str(None),
        Value::Binder(None),
        Value::Str(None),
        Value::Bundle(None),
    ]
}

#[test]
fn two_hundred_mixed_senders_are_created_on_demand_and_freed() {
    let (mut host, state) = installed();
    let mut service = AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    let mut binders = std::collections::BTreeSet::new();
    for i in 0..200 {
        let kind = match i % 3 {
            0 => TYPE_ACTIVITY,
            1 => TYPE_BROADCAST,
            _ => TYPE_SERVICE,
        };
        let facts = match kind {
            TYPE_ACTIVITY => IntentFacts::explicit(PACKAGE, "app.one.Main"),
            TYPE_BROADCAST => IntentFacts::action(format!("pi.ACTION.{i}")),
            _ => IntentFacts::explicit(PACKAGE, "app.one.Work"),
        };
        let args = get_sender_args(kind, i, FLAG_IMMUTABLE, &facts);
        let result = call(&mut service, "getIntentSender", &args).expect("getIntentSender");
        let binder = reply_binder(&result.reply);
        assert!(binders.insert(binder), "every sender has its own node");
        let guard = state.lock().expect("state");
        assert_eq!(guard.ams.intent_senders.list().len(), i as usize + 1);
        assert_eq!(
            guard.ams.intent_senders.record(binder).expect("record").kind,
            kind
        );
    }
    assert_eq!(host.install_pending_nodes(), 200);
    for binder in &binders {
        assert_eq!(
            host.descriptor_of(BinderId(*binder)),
            Some(DESCRIPTOR),
            "each sender binder routes to its IIntentSender node"
        );
    }

    let first = *binders.iter().next().expect("first sender");
    let cancel = call(
        &mut service,
        "cancelIntentSender",
        &[Value::Binder(Some(BinderId(first)))],
    )
    .expect("cancelIntentSender");
    assert!(cancel.reply.is_empty());
    assert_eq!(
        host.guest_released_node(BinderId(first)),
        1,
        "a cancelled sender frees its node when the guest releases the binder"
    );
    assert_eq!(host.descriptor_of(BinderId(first)), None);
    {
        let guard = state.lock().expect("state");
        assert!(guard.ams.intent_senders.record(first).is_none());
        assert_eq!(guard.ams.intent_senders.list().len(), 199);
    }

    let live = *binders.iter().nth(1).expect("second sender");
    assert_eq!(
        host.guest_released_node(BinderId(live)),
        0,
        "a live sender keeps its record and node"
    );
    assert!(state
        .lock()
        .expect("state")
        .ams
        .intent_senders
        .record(live)
        .is_some());
    assert_eq!(host.descriptor_of(BinderId(live)), Some(DESCRIPTOR));

    let one_shot_intent = IntentFacts::action("pi.ONE_SHOT");
    let args = get_sender_args(
        TYPE_BROADCAST,
        999,
        FLAG_IMMUTABLE | FLAG_ONE_SHOT,
        &one_shot_intent,
    );
    let result = call(&mut service, "getIntentSender", &args).expect("getIntentSender");
    let one_shot = reply_binder(&result.reply);
    assert_eq!(host.install_pending_nodes(), 1);
    let result = call(
        &mut service,
        "sendIntentSender",
        &send_args(one_shot, 0),
    )
    .expect("sendIntentSender");
    assert_eq!(result.reply, vec![Value::Int(START_SUCCESS)]);
    assert!(state
        .lock()
        .expect("state")
        .ams
        .intent_senders
        .record(one_shot)
        .expect("record")
        .cancelled);
    assert_eq!(
        host.guest_released_node(BinderId(one_shot)),
        1,
        "a one-shot sender frees its node after the send"
    );
    assert!(state
        .lock()
        .expect("state")
        .ams
        .intent_senders
        .record(one_shot)
        .is_none());
}
