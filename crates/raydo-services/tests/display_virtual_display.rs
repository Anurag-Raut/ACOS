use raydo_parcel::{BinderId, Parcel};
use raydo_services::display::DisplayInfo;
use raydo_services::ServiceHost;

const IDISPLAY_MANAGER: &str = "android.hardware.display.IDisplayManager";
const CREATE_VIRTUAL_DISPLAY: u32 = 21;
const GET_DISPLAY_INFO: u32 = 1;
const GET_DISPLAY_IDS: u32 = 2;
const RELEASE_VIRTUAL_DISPLAY: u32 = 24;

fn display_binder(host: &mut ServiceHost) -> BinderId {
    host.check_service("display")
        .expect("check_service")
        .expect("display service")
}

fn transact(host: &mut ServiceHost, code: u32, data: &mut Parcel) -> Parcel {
    let binder = display_binder(host);
    let mut reply = Parcel::new();
    host.transact(binder, code, data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    reply
}

fn write_config(
    p: &mut Parcel,
    name: &str,
    width: i32,
    height: i32,
    density: i32,
    flags: i32,
    surface: bool,
) {
    p.write_int32(1);
    p.write_string8(name).expect("name");
    p.write_int32(width);
    p.write_int32(height);
    p.write_int32(density);
    p.write_int32(flags);
    if surface {
        p.write_int32(1);
        p.write_string16_opt(Some("Surface")).expect("surface name");
        p.write_int32(0);
        p.write_int32(0x6271_7565u32 as i32);
        p.write_strong_binder_opt(Some(BinderId(11)));
        p.write_strong_binder_opt(Some(BinderId(12)));
    } else {
        p.write_int32(0);
    }
    p.write_string8("unique").expect("uniqueId");
    p.write_int32(-1);
    p.write_bool(false);
    p.write_int32(0);
    p.write_float(0.0);
}

fn create_display(host: &mut ServiceHost, surface: bool) -> i32 {
    let mut data = Parcel::new();
    data.write_interface_token(IDISPLAY_MANAGER).expect("token");
    write_config(&mut data, "StubDisplay", 1, 1, 420, 8, surface);
    let callback = BinderId(42);
    data.write_strong_binder_opt(Some(callback));
    data.write_strong_binder_opt(None);
    data.write_string16_opt(Some("dev.raydo.fixture"))
        .expect("package");
    data.set_data_position(0);
    let mut reply = transact(host, CREATE_VIRTUAL_DISPLAY, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    reply.read_int32().expect("display id")
}

fn get_display_info(host: &mut ServiceHost, id: i32) -> Option<DisplayInfo> {
    let mut data = Parcel::new();
    data.write_interface_token(IDISPLAY_MANAGER).expect("token");
    data.write_int32(id);
    data.set_data_position(0);
    let mut reply = transact(host, GET_DISPLAY_INFO, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    let present = reply.read_int32().expect("present");
    if present == 0 {
        return None;
    }
    let payload =
        raydo_services::parcelable::read_payload("android.view.DisplayInfo", &mut reply)
            .expect("DisplayInfo payload");
    DisplayInfo::from_parcelable(&payload)
}

#[test]
fn virtual_display_config_codec_creates_a_logical_display() {
    let mut host = ServiceHost::standard();
    let id = create_display(&mut host, false);
    assert_eq!(id, 2);
    let info = get_display_info(&mut host, id).expect("virtual display info");
    assert_eq!(info.name, "StubDisplay");
    assert_eq!(info.logical_width, 1);
    assert_eq!(info.logical_height, 1);
    assert_eq!(info.density_dpi, 420);
    assert_eq!(info.flags, 8);
    assert_eq!(info.display_type, 5);

    let mut data = Parcel::new();
    data.write_interface_token(IDISPLAY_MANAGER).expect("token");
    data.write_bool(true);
    data.set_data_position(0);
    let mut reply = transact(&mut host, GET_DISPLAY_IDS, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("length"), 2);
    assert_eq!(reply.read_int32().expect("id0"), 0);
    assert_eq!(reply.read_int32().expect("id1"), 2);

    let mut data = Parcel::new();
    data.write_interface_token(IDISPLAY_MANAGER).expect("token");
    data.write_strong_binder_opt(Some(BinderId(42)));
    data.set_data_position(0);
    let mut reply = transact(&mut host, RELEASE_VIRTUAL_DISPLAY, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert!(get_display_info(&mut host, id).is_none());
}

#[test]
fn virtual_display_with_surface_returns_failure() {
    let mut host = ServiceHost::standard();
    assert_eq!(create_display(&mut host, true), -1);
    assert!(get_display_info(&mut host, 2).is_none());
}
