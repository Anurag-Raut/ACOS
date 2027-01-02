//! `Activity.createPendingResult` senders through the real AMS/ATMS wire:
//! live activity token validation, `PendingIntentRecord.Key` identity,
//! `ActivityResultItem` delivery when the activity resumes, and the cancelled
//! sender negative path.

use std::sync::{Arc, Mutex};

use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::BinderId;
use raydo_services::ams::{Extra, IntentFacts, START_CANCELED, START_SUCCESS};
use raydo_services::atms::{
    AtmsInterface, AtmsService, AtmsState, ClientTransactionItem,
};
use raydo_services::client_transaction::{
    ACTIVITY_RESULT_ITEM, CLIENT_TRANSACTION, RESULT_INFO,
};
use raydo_services::host::{CallResult, PendingDelivery, ServiceHost, ServiceObject, Wiring};
use raydo_services::pending_intent::{FLAG_IMMUTABLE, TYPE_ACTIVITY_RESULT};
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceError;

const IACTIVITY_MANAGER: &str = "android.app.IActivityManager";
const PACKAGE: &str = "app.one";
const TARGET: &str = "app.one.Target";
const UID: i32 = 10_120;
const PID: i32 = 90;
const APP_THREAD: u64 = 0x500;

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

fn call_activity(
    service: &mut AtmsService,
    name: &str,
    args: &[Value],
) -> raydo_services::error::Result<CallResult> {
    let method = raydo_aidl::lookup_by_name(IACTIVITY_MANAGER, name)
        .unwrap_or_else(|| panic!("{IACTIVITY_MANAGER}::{name} in the AIDL table"))
        .clone();
    service.call(IACTIVITY_MANAGER, &method, args)
}

fn intent() -> IntentFacts {
    let mut facts = IntentFacts::explicit(PACKAGE, TARGET);
    facts.action = Some("pi.result".into());
    facts
        .extras
        .insert("key".into(), Extra::String("value".into()));
    facts
}

fn get_sender_args(token: u64, who: Option<&str>, request: i32, flags: i32) -> Vec<Value> {
    vec![
        Value::Int(TYPE_ACTIVITY_RESULT),
        Value::Str(Some(PACKAGE.into())),
        Value::Str(None),
        Value::Binder(Some(BinderId(token))),
        Value::Str(who.map(str::to_string)),
        Value::Int(request),
        Value::List(Some(vec![Value::Parcelable(intent().to_parcelable())])),
        Value::StringArray(None),
        Value::Int(flags),
        Value::Bundle(None),
        Value::Int(0),
    ]
}

fn get_sender(service: &mut AtmsService, args: &[Value]) -> Value {
    push_calling_identity(UID as u32, PID);
    let result = call_activity(service, "getIntentSenderWithFeature", args)
        .expect("getIntentSenderWithFeature");
    pop_calling_identity();
    assert_eq!(result.reply.len(), 1);
    result.reply[0].clone()
}

fn sender_binder(value: Value) -> u64 {
    match value {
        Value::Binder(Some(binder)) => binder.0,
        other => panic!("expected a sender binder, got {other:?}"),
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

fn send_result(
    service: &mut AtmsService,
    sender: u64,
    code: i32,
) -> raydo_services::error::Result<CallResult> {
    push_calling_identity(UID as u32, PID);
    let result = call_activity(service, "sendIntentSender", &send_args(sender, code));
    pop_calling_identity();
    result
}

fn ready_activity(state: &Arc<Mutex<AtmsState>>, token: u64) {
    let mut state = state.lock().expect("state");
    state.process_started(0, PACKAGE, UID, 7);
    state.attach_application_for(0, APP_THREAD, 7, PACKAGE);
    state.process_mut(0).expect("process").attached = true;
    state.ensure_activity(token, TARGET);
    state.activity_resumed(token, true).expect("resume");
    state.pending_lifecycle_calls.clear();
}

fn decode_transaction(delivery: &PendingDelivery) -> Parcelable {
    assert_eq!(delivery.interface, "android.app.IApplicationThread");
    assert_eq!(delivery.method, "scheduleTransaction");
    let mut parcel = delivery.data.clone();
    parcel.set_data_position(0);
    parcel
        .enforce_interface("android.app.IApplicationThread")
        .expect("scheduleTransaction interface token");
    assert_eq!(
        parcel.read_int32().expect("typed object presence"),
        1,
        "the ClientTransaction is a typed object"
    );
    let transaction = raydo_services::parcelable::read_payload(CLIENT_TRANSACTION, &mut parcel)
        .expect("ClientTransaction payload");
    assert_eq!(parcel.data_avail(), 0, "the payload consumes the request");
    transaction
}

fn result_info(
    transaction: &Parcelable,
    token: u64,
) -> (Option<String>, i32, i32, Option<IntentFacts>) {
    let values = transaction.fields().expect("ordered ClientTransaction");
    assert_eq!(
        values[0],
        Value::Cond {
            present: true,
            values: vec![Value::Binder(Some(BinderId(token)))],
        },
        "the transaction targets the activity token"
    );
    assert_eq!(
        values[1],
        Value::NamedParcelable(Parcelable::Null),
        "createPendingResult sends a callback item without a lifecycle request"
    );
    let Some(Value::Cond {
        present: true,
        values: callbacks,
    }) = values.get(2)
    else {
        panic!("no client callbacks in the transaction");
    };
    let Some(Value::List(Some(items))) = callbacks.first() else {
        panic!("callback list missing");
    };
    assert_eq!(items.len(), 1);
    let item = match &items[0] {
        Value::Parcelable(item) => item,
        other => panic!("callback is {other:?}"),
    };
    assert_eq!(item.class(), Some(ACTIVITY_RESULT_ITEM));
    let item_values = item.fields().expect("ordered ActivityResultItem");
    let Some(Value::List(Some(infos))) = item_values.first() else {
        panic!("result info list missing");
    };
    assert_eq!(infos.len(), 1);
    let info = match &infos[0] {
        Value::Parcelable(info) => info,
        other => panic!("result info is {other:?}"),
    };
    assert_eq!(info.class(), Some(RESULT_INFO));
    let fields = info.fields().expect("ordered ResultInfo");
    let who = fields[0].as_str().map(str::to_string);
    let request_code = fields[1].as_int().expect("requestCode");
    let result_code = fields[2].as_int().expect("resultCode");
    let data = match &fields[3] {
        Value::Cond {
            present: true,
            values,
        } => {
            let Some(Value::Parcelable(data)) = values.first() else {
                panic!("result data intent missing");
            };
            Some(IntentFacts::from_parcelable(data))
        }
        Value::Cond { present: false, .. } => None,
        other => panic!("result data field is {other:?}"),
    };
    (who, request_code, result_code, data)
}

#[test]
fn create_pending_result_refuses_missing_and_finished_tokens() {
    let (_host, state) = installed();
    let mut service = AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    let missing = get_sender(
        &mut service,
        &get_sender_args(0xDEAD, Some("who"), 5, FLAG_IMMUTABLE),
    );
    assert_eq!(missing, Value::Binder(None), "unknown activity token is null");
    assert!(state
        .lock()
        .expect("state")
        .ams
        .intent_senders
        .list()
        .is_empty());

    let finished = 0x1000_0001;
    {
        let mut guard = state.lock().expect("state");
        guard.ensure_activity(finished, TARGET);
        guard
            .activities
            .iter_mut()
            .find(|activity| activity.token == finished)
            .expect("activity")
            .finished = true;
    }
    let refused = get_sender(
        &mut service,
        &get_sender_args(finished, Some("who"), 5, FLAG_IMMUTABLE),
    );
    assert_eq!(
        refused,
        Value::Binder(None),
        "a finished activity token cannot create a result sender"
    );
    assert!(state
        .lock()
        .expect("state")
        .ams
        .intent_senders
        .list()
        .is_empty());

    let method = raydo_aidl::lookup_by_name(IACTIVITY_MANAGER, "getIntentSender")
        .expect("getIntentSender table row")
        .clone();
    let mut args = get_sender_args(0xDEAD, Some("who"), 5, FLAG_IMMUTABLE);
    args.remove(2);
    push_calling_identity(UID as u32, PID);
    let result = service
        .call(IACTIVITY_MANAGER, &method, &args)
        .expect("getIntentSender");
    pop_calling_identity();
    assert_eq!(
        result.reply,
        vec![Value::Binder(None)],
        "the non-feature form validates the token too"
    );
}

#[test]
fn create_pending_result_sender_delivers_the_result_to_the_resumed_activity() {
    let (mut host, state) = installed();
    let mut service = AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    let token = 0x1000_0002;
    ready_activity(&state, token);

    let binder = sender_binder(get_sender(
        &mut service,
        &get_sender_args(token, Some("who"), 42, FLAG_IMMUTABLE),
    ));
    let again = sender_binder(get_sender(
        &mut service,
        &get_sender_args(token, Some("who"), 42, FLAG_IMMUTABLE),
    ));
    assert_eq!(again, binder, "an equal key returns the same sender");
    let other_who = sender_binder(get_sender(
        &mut service,
        &get_sender_args(token, Some("other"), 42, FLAG_IMMUTABLE),
    ));
    assert_ne!(other_who, binder, "resultWho is part of the record key");
    {
        let guard = state.lock().expect("state");
        let record = guard
            .ams
            .intent_senders
            .record(binder)
            .expect("sender record");
        assert_eq!(record.kind, TYPE_ACTIVITY_RESULT);
        assert_eq!(record.activity, token);
        assert_eq!(record.who.as_deref(), Some("who"));
        assert_eq!(record.request_code, 42);
        assert_eq!(record.package, PACKAGE);
    }
    assert!(host.install_pending_nodes() >= 2);

    let delivery = send_result(&mut service, binder, 7).expect("sendIntentSender");
    assert_eq!(delivery.reply, vec![Value::Int(START_SUCCESS)]);
    assert_eq!(
        delivery.deliveries.len(),
        1,
        "the attached resumed activity receives the result"
    );
    assert_eq!(delivery.deliveries[0].target, BinderId(APP_THREAD));
    let transaction = decode_transaction(&delivery.deliveries[0]);
    let (who, request_code, result_code, data) = result_info(&transaction, token);
    assert_eq!(who.as_deref(), Some("who"));
    assert_eq!((request_code, result_code), (42, 7));
    let data = data.expect("result data intent");
    assert_eq!(data.action.as_deref(), Some("pi.result"));
    assert_eq!(
        data.extras.get("key"),
        Some(&Extra::String("value".into()))
    );
    assert!(state
        .lock()
        .expect("state")
        .ams
        .pending_activity_results
        .is_empty());
}

#[test]
fn create_pending_result_waits_for_the_activity_to_resume() {
    let (_host, state) = installed();
    let mut service = AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    let token = 0x1000_0010;
    {
        let mut guard = state.lock().expect("state");
        guard.process_started(0, PACKAGE, UID, 7);
        guard.attach_application_for(0, APP_THREAD, 9, PACKAGE);
        guard.process_mut(0).expect("process").attached = true;
        guard.ensure_activity(token, TARGET);
    }
    let binder = sender_binder(get_sender(
        &mut service,
        &get_sender_args(token, Some("pending"), 9, FLAG_IMMUTABLE),
    ));
    let result = send_result(&mut service, binder, 3).expect("sendIntentSender");
    assert_eq!(result.reply, vec![Value::Int(START_SUCCESS)]);
    assert!(
        result
            .deliveries
            .iter()
            .all(|delivery| delivery.method != "scheduleTransaction"),
        "a paused/unresumed activity receives nothing yet"
    );
    assert!(
        state
            .lock()
            .expect("state")
            .ams
            .pending_activity_results
            .is_empty(),
        "the ATMS took ownership of the queued result"
    );
    {
        let mut guard = state.lock().expect("state");
        guard.pending_lifecycle_calls.clear();
        guard
            .activity_resumed(token, true)
            .expect("resume the target activity");
    }
    let calls = std::mem::take(&mut state.lock().expect("state").pending_lifecycle_calls);
    assert_eq!(calls.len(), 1, "the stored result is delivered on resume");
    assert_eq!(calls[0].token, token);
    assert_eq!(calls[0].item, ClientTransactionItem::ActivityResult);
    let Value::TypedObject(transaction) = &calls[0].args[0] else {
        panic!("expected an encoded ClientTransaction argument");
    };
    let (who, request_code, result_code, data) = result_info(transaction, token);
    assert_eq!(who.as_deref(), Some("pending"));
    assert_eq!((request_code, result_code), (9, 3));
    assert_eq!(data.expect("result data").action.as_deref(), Some("pi.result"));
}

#[test]
fn a_cancelled_create_pending_result_sender_returns_canceled_and_delivers_nothing() {
    let (_host, state) = installed();
    let mut service = AtmsService::new(
        AtmsInterface::ActivityManager,
        Arc::clone(&state),
        Wiring::default(),
    );
    let token = 0x1000_0020;
    ready_activity(&state, token);
    let binder = sender_binder(get_sender(
        &mut service,
        &get_sender_args(token, Some("who"), 11, FLAG_IMMUTABLE),
    ));
    assert!(state
        .lock()
        .expect("state")
        .ams
        .intent_senders
        .cancel(binder));
    let result = send_result(&mut service, binder, 4).expect("sendIntentSender");
    assert_eq!(
        result.reply,
        vec![Value::Int(START_CANCELED)],
        "a cancelled sender answers START_CANCELED, never success"
    );
    assert!(result.deliveries.is_empty());
    assert!(state
        .lock()
        .expect("state")
        .ams
        .pending_activity_results
        .is_empty());

    let error = send_result(&mut service, 0x1234, 4)
        .expect_err("an unknown sender is refused by name");
    assert!(
        matches!(
            error,
            ServiceError::UnsupportedAndroidApi { ref method, .. }
                if method.contains("did not create")
        ),
        "{error:?}"
    );
}
