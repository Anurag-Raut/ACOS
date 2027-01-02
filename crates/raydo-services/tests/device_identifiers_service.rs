use raydo_parcel::Parcel;
use raydo_services::ServiceHost;

const DESCRIPTOR: &str = "android.os.IDeviceIdentifiersPolicyService";

fn transact(host: &mut ServiceHost, code: u32, data: &mut Parcel) -> Parcel {
    data.set_data_position(0);
    let id = host
        .check_service("device_identifiers")
        .expect("check_service")
        .expect("device_identifiers service");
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
fn serial_answers_unknown_without_privileged_permission() {
    let mut host = ServiceHost::standard();

    let mut data = token();
    let mut reply = transact(&mut host, 1, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(
        reply.read_string16().expect("serial"),
        Some("unknown".to_string())
    );

    let mut data = token();
    data.write_string16_opt(Some("dev.acos.fixtures.deviceidprobe"))
        .expect("package");
    data.write_string16_opt(None).expect("feature");
    let mut reply = transact(&mut host, 2, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(
        reply.read_string16().expect("serial"),
        Some("unknown".to_string())
    );
}
