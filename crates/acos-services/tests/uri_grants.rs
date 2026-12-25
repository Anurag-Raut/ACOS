use acos_parcel::{BinderId, Parcel};
use acos_services::parcelable;
use acos_services::{ServiceHost, Value};

const DESCRIPTOR: &str = "android.app.IUriGrantsManager";
const TX_TAKE: u32 = 1;
const TX_RELEASE: u32 = 2;
const TX_GRANT: u32 = 3;
const TX_GET_GRANTED: u32 = 4;
const TX_GET_URI_PERMISSIONS: u32 = 6;

fn binder(host: &mut ServiceHost) -> BinderId {
    host.check_service("uri_grants")
        .expect("check_service")
        .expect("uri_grants service")
}

fn transact(host: &mut ServiceHost, code: u32, data: &mut Parcel) -> Parcel {
    let id = binder(host);
    let mut reply = Parcel::new();
    host.transact(id, code, data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    reply
}

fn write_uri(p: &mut Parcel, uri: &str) {
    p.write_int32(1);
    p.write_int32(1);
    p.write_string8(uri).expect("uri");
}

#[test]
fn persisted_uri_permissions_start_empty() {
    let mut host = ServiceHost::standard();
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_string16_opt(Some("de.kromke.andreas.musictagger"))
        .expect("package");
    data.write_int32(1);
    data.write_int32(1);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_GET_URI_PERMISSIONS, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("typed object"), 1);
    let payload = parcelable::read_payload(parcelable::PARCELED_LIST_SLICE, &mut reply)
        .expect("ParceledListSlice");
    assert!(parcelable::parceled_list_items(&payload)
        .expect("items")
        .is_empty());
}

#[test]
fn owner_grant_can_be_taken_and_released() {
    let mut host = ServiceHost::standard();
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_strong_binder_opt(Some(BinderId(9)));
    data.write_int32(10192);
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("target");
    write_uri(&mut data, "content://com.acos.picker/7/file.txt");
    data.write_int32(0x41);
    data.write_int32(0);
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_GRANT, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    write_uri(&mut data, "content://com.acos.picker/7/file.txt");
    data.write_int32(1);
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("target");
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_TAKE, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("package");
    data.write_int32(1);
    data.write_int32(1);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_GET_URI_PERMISSIONS, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("typed object"), 1);
    let payload = parcelable::read_payload(parcelable::PARCELED_LIST_SLICE, &mut reply)
        .expect("ParceledListSlice");
    let items = parcelable::parceled_list_items(&payload).expect("items");
    assert_eq!(items.len(), 1);
    let permission = items[0].as_parcelable().expect("UriPermission");
    assert_eq!(
        permission
            .field(0)
            .and_then(Value::as_parcelable)
            .and_then(|uri| uri.field(1))
            .and_then(Value::as_str),
        Some("content://com.acos.picker/7/file.txt")
    );
    assert_eq!(permission.field(1).and_then(Value::as_int), Some(1));
    assert!(permission
        .field(2)
        .and_then(Value::as_long)
        .is_some_and(|time| time != i64::MIN));

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    write_uri(&mut data, "content://com.acos.picker/7/file.txt");
    data.write_int32(1);
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("target");
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_RELEASE, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("package");
    data.write_int32(1);
    data.write_int32(1);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_GET_URI_PERMISSIONS, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("typed object"), 1);
    let payload = parcelable::read_payload(parcelable::PARCELED_LIST_SLICE, &mut reply)
        .expect("ParceledListSlice");
    assert!(parcelable::parceled_list_items(&payload)
        .expect("items")
        .is_empty());
}

#[test]
fn taking_without_a_grant_throws_security_exception() {
    let mut host = ServiceHost::standard();
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    write_uri(&mut data, "content://com.acos.picker/7/file.txt");
    data.write_int32(1);
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("target");
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_TAKE, &mut data);
    assert_eq!(
        reply.read_int32().expect("exception"),
        acos_services::exception::EX_SECURITY
    );
}

#[test]
fn granted_permissions_query_returns_entries() {
    let mut host = ServiceHost::standard();
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_strong_binder_opt(Some(BinderId(9)));
    data.write_int32(10192);
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("target");
    write_uri(&mut data, "content://com.acos.picker/7/file.txt");
    data.write_int32(1);
    data.write_int32(0);
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_GRANT, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("package");
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_GET_GRANTED, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("typed object"), 1);
    let payload = parcelable::read_payload(parcelable::PARCELED_LIST_SLICE, &mut reply)
        .expect("ParceledListSlice");
    let items = parcelable::parceled_list_items(&payload).expect("items");
    assert_eq!(items.len(), 1);
    let granted = items[0].as_parcelable().expect("GrantedUriPermission");
    assert_eq!(
        granted.field(1).and_then(Value::as_str),
        Some("dev.acos.fixtures.helloviews")
    );
}
