use raydo_parcel::{BinderId, Parcel};
use raydo_services::atms::AtmsService;
use raydo_services::host::ServiceHost;
use raydo_services::value::{Parcelable, Value};
use raydo_services::ServiceError;

const ACTIVITY_MANAGER: &str = "android.app.IActivityManager";
const SERVICE: &str = "activity";

fn decoded(
    host: &mut ServiceHost,
    code: u32,
    args: Vec<Value>,
) -> std::result::Result<Parcel, ServiceError> {
    let method = raydo_aidl::lookup(ACTIVITY_MANAGER, code).expect("table row");
    let mut data = raydo_services::codec::build_request(ACTIVITY_MANAGER, method, &args).expect("request");
    let binder = host
        .check_service(SERVICE)
        .expect("lookup")
        .expect("binder");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    Ok(reply)
}

fn summaries(host: &mut ServiceHost) -> std::collections::BTreeMap<(u32, i32), Option<Vec<u8>>> {
    let state = host
        .ensure(ACTIVITY_MANAGER)
        .expect("AtmsService")
        .as_any_mut()
        .and_then(|any| any.downcast_mut::<AtmsService>())
        .expect("AtmsService")
        .shared_state();
    let summaries = state.lock().unwrap().ams.process_state_summaries.clone();
    summaries
}

#[test]
fn finish_receiver_is_accepted_and_process_state_summary_is_stored() {
    let mut host = ServiceHost::standard();
    let reply = decoded(
        &mut host,
        24,
        vec![
            Value::Binder(Some(BinderId(0x77))),
            Value::Int(0),
            Value::Str(None),
            Value::TypedObject(Parcelable::Null),
            Value::Bool(false),
            Value::Int(0),
        ],
    )
    .expect("finishReceiver");
    assert_eq!(reply.data_size(), 4, "oneway reply is the exception header only");

    let payload = vec![7u8; 128];
    let reply = decoded(&mut host, 224, vec![Value::ByteArray(Some(payload.clone()))])
        .expect("setProcessStateSummary");
    assert_eq!(reply.data_size(), 4, "void reply is the exception header only");
    let key = (raydo_parcel::calling_uid(), raydo_parcel::calling_pid());
    assert_eq!(summaries(&mut host).get(&key), Some(&Some(payload)));
}

#[test]
fn process_state_summary_over_128_bytes_is_refused_and_null_clears() {
    let mut host = ServiceHost::standard();
    let key = (raydo_parcel::calling_uid(), raydo_parcel::calling_pid());
    let payload = vec![1u8; 128];
    decoded(&mut host, 224, vec![Value::ByteArray(Some(payload.clone()))]).expect("stores 128");

    let error = decoded(&mut host, 224, vec![Value::ByteArray(Some(vec![2u8; 129]))])
        .expect_err("129 bytes is refused");
    assert!(
        matches!(
            error,
            ServiceError::Android { code: -3, ref message } if message == "Data size is too large"
        ),
        "{error:?}"
    );
    assert_eq!(summaries(&mut host).get(&key), Some(&Some(payload)));

    decoded(&mut host, 224, vec![Value::ByteArray(None)]).expect("null summary");
    assert_eq!(summaries(&mut host).get(&key), Some(&None));
}
