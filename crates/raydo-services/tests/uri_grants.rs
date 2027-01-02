use raydo_parcel::{BinderId, Parcel};
use raydo_services::parcelable;
use raydo_services::{ServiceHost, Value};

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
    write_uri(&mut data, "content://com.raydo.picker/7/file.txt");
    data.write_int32(0x41);
    data.write_int32(0);
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_GRANT, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    write_uri(&mut data, "content://com.raydo.picker/7/file.txt");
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
        Some("content://com.raydo.picker/7/file.txt")
    );
    assert_eq!(permission.field(1).and_then(Value::as_int), Some(1));
    assert!(permission
        .field(2)
        .and_then(Value::as_long)
        .is_some_and(|time| time != i64::MIN));

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    write_uri(&mut data, "content://com.raydo.picker/7/file.txt");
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
    write_uri(&mut data, "content://com.raydo.picker/7/file.txt");
    data.write_int32(1);
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("target");
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = transact(&mut host, TX_TAKE, &mut data);
    assert_eq!(
        reply.read_int32().expect("exception"),
        raydo_services::exception::EX_SECURITY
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
    write_uri(&mut data, "content://com.raydo.picker/7/file.txt");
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

const ACTIVITY_MANAGER: &str = "android.app.IActivityManager";

fn activity_binder(host: &mut ServiceHost) -> BinderId {
    host.check_service("activity")
        .expect("check_service")
        .expect("activity service")
}

fn am_call(
    host: &mut ServiceHost,
    name: &str,
    args: &[Value],
) -> Result<Vec<Value>, raydo_services::ServiceError> {
    let method = raydo_aidl::lookup_by_name(ACTIVITY_MANAGER, name)
        .unwrap_or_else(|| panic!("{ACTIVITY_MANAGER}.{name} in table"))
        .clone();
    let mut data =
        raydo_services::codec::build_request(ACTIVITY_MANAGER, &method, args).expect("encode");
    data.set_data_position(0);
    let binder = activity_binder(host);
    let mut reply = Parcel::new();
    host.transact(binder, method.code, &mut data, &mut reply, 0)?;
    reply.set_data_position(0);
    raydo_services::codec::parse_reply(ACTIVITY_MANAGER, &method, &mut reply)
}

fn uri_value(uri: &str) -> Value {
    Value::Parcelable(raydo_services::Parcelable::ordered(
        "android.net.Uri",
        vec![Value::Int(1), Value::Str8(Some(uri.to_string()))],
    ))
}

fn standard_with_uid(uid: i32, package: &str) -> ServiceHost {
    let mut host = ServiceHost::standard();
    if let Some(pms) = host.pms_state() {
        pms.lock().unwrap().uid_packages.push((uid, package.to_string()));
    }
    host
}

#[test]
fn activity_manager_checks_grants_and_revoke_clears_them() {
    let mut host = standard_with_uid(10100, "dev.raydo.grantor");
    if let Some(pms) = host.pms_state() {
        pms.lock()
            .unwrap()
            .uid_packages
            .push((10192, "dev.acos.fixtures.helloviews".to_string()));
    }
    let uri = "content://com.raydo.picker/9/file.txt";
    let args = [
        Value::Binder(None),
        Value::Str(Some("dev.acos.fixtures.helloviews".to_string())),
        uri_value(uri),
        Value::Int(1),
        Value::Int(0),
    ];
    raydo_parcel::push_calling_identity(10100, 200);
    am_call(&mut host, "grantUriPermission", &args).expect("grantUriPermission");
    raydo_parcel::registry::pop_calling_identity();

    let check = |host: &mut ServiceHost, uid: i32, mode: i32, user: i32| -> i32 {
        let answer = am_call(
            host,
            "checkUriPermission",
            &[
                uri_value(uri),
                Value::Int(200),
                Value::Int(uid),
                Value::Int(mode),
                Value::Int(user),
                Value::Binder(None),
            ],
        )
        .expect("checkUriPermission");
        answer.first().and_then(Value::as_int).expect("int")
    };
    assert_eq!(check(&mut host, 10192, 1, 0), 0, "read grant");
    assert_eq!(check(&mut host, 10192, 2, 0), -1, "write not granted");
    assert_eq!(check(&mut host, 10192, 1, 1), -1, "wrong user");
    assert_eq!(check(&mut host, 0, 1, 0), 0, "root");
    assert_eq!(check(&mut host, 1000, 1, 0), 0, "system");
    assert_eq!(check(&mut host, 10999, 1, 0), -1, "unknown uid");

    let revoke = [
        Value::Binder(None),
        Value::Str(Some("dev.acos.fixtures.helloviews".to_string())),
        uri_value(uri),
        Value::Int(1),
        Value::Int(0),
    ];
    am_call(&mut host, "revokeUriPermission", &revoke).expect("revokeUriPermission");
    assert_eq!(check(&mut host, 10192, 1, 0), -1, "revoked");
}

#[test]
fn typed_uri_list_check_uses_the_codec_override() {
    let mut host = standard_with_uid(10100, "dev.raydo.grantor");
    if let Some(pms) = host.pms_state() {
        pms.lock()
            .unwrap()
            .uid_packages
            .push((10192, "dev.acos.fixtures.helloviews".to_string()));
    }
    let uri = "content://com.raydo.picker/11/file.txt";
    let grant = [
        Value::Binder(None),
        Value::Str(Some("dev.acos.fixtures.helloviews".to_string())),
        uri_value(uri),
        Value::Int(1),
        Value::Int(0),
    ];
    raydo_parcel::push_calling_identity(10100, 200);
    am_call(&mut host, "grantUriPermission", &grant).expect("grant");
    raydo_parcel::registry::pop_calling_identity();

    let mut data = Parcel::new();
    data.write_interface_token(ACTIVITY_MANAGER).expect("token");
    data.write_int32(2); // list count
    for uri in [uri, "content://com.raydo.picker/12/other.txt"] {
        data.write_int32(1);
        data.write_int32(1); // StringUri
        data.write_string8(uri).expect("uri");
    }
    data.write_int32(200); // pid
    data.write_int32(10192); // uid
    data.write_int32(1); // modeFlags READ
    data.write_int32(0); // userId
    data.write_strong_binder_opt(None);
    data.set_data_position(0);
    let binder = activity_binder(&mut host);
    let mut reply = Parcel::new();
    host.transact(binder, 54, &mut data, &mut reply, 0)
        .expect("checkUriPermissions");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(
        reply.read_int32_array().expect("int[]"),
        Some(vec![0, -1])
    );
}
