use raydo_parcel::Parcel;
use raydo_services::ServiceHost;

const DESCRIPTOR: &str = "android.os.IDeviceIdleController";

fn transact(host: &mut ServiceHost, code: u32, data: &mut Parcel) -> Parcel {
    data.set_data_position(0);
    let id = host
        .check_service("deviceidle")
        .expect("check_service")
        .expect("deviceidle service");
    let mut reply = Parcel::new();
    host.transact(id, code, data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    reply
}

fn token() -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data
}

#[test]
fn deviceidle_reports_empty_whitelists() {
    let mut host = ServiceHost::standard();
    let mut data = token();
    let mut reply = transact(&mut host, 8, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(
        reply.read_string16_array().expect("strings"),
        Some(Vec::new())
    );

    let mut data = token();
    let mut reply = transact(&mut host, 15, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32_array().expect("ints"), Some(Vec::new()));

    let mut data = token();
    data.write_string16_opt(Some("com.example.app"))
        .expect("package");
    let mut reply = transact(&mut host, 17, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("bool"), 0);
}

#[test]
fn deviceidle_rejects_whitelist_mutation() {
    let mut host = ServiceHost::standard();
    let mut data = token();
    data.write_string16_opt(Some("com.example.app"))
        .expect("package");
    let mut reply = transact(&mut host, 1, &mut data);
    assert_ne!(reply.read_int32().expect("exception"), 0);
}
