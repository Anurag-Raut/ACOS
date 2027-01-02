//! `IBinder.dump` (`DUMP_TRANSACTION`) carries a raw descriptor and a string
//! array with no interface token. `Binder.dumpService("power", ...)` requires
//! the power service to write a non-empty dump to the supplied descriptor.

use raydo_parcel::Parcel;
use raydo_services::exception::NO_EXCEPTION;
use raydo_services::ServiceHost;

const DUMP_TRANSACTION: u32 = 0x5F44_4D50;

#[test]
fn dump_transaction_writes_power_output_and_returns_no_exception() {
    use std::io::Read as _;
    use std::os::fd::AsFd as _;

    let mut host = ServiceHost::standard();
    let power = host
        .check_service("power")
        .expect("lookup works")
        .expect("power is registered");
    let (read_end, write_end) = rustix::pipe::pipe().expect("pipe");
    let mut data = Parcel::new();
    data.write_file_descriptor(write_end.as_fd())
        .expect("write fd");
    data.write_string16_array(None).expect("write args");
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(power, DUMP_TRANSACTION, &mut data, &mut reply, 0)
        .expect("dump succeeds");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("header"), NO_EXCEPTION);
    drop(data);
    drop(write_end);
    let mut output = String::new();
    let mut file = std::fs::File::from(read_end);
    file.read_to_string(&mut output).expect("read dump");
    assert!(
        output.contains("POWER MANAGER"),
        "the power service wrote its dump: {output:?}"
    );
}
