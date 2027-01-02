use raydo_parcel::Parcel;
use raydo_services::module::{ModuleRegistry, Profile};
use raydo_services::parcelable;
use raydo_services::{ServiceHost, Value};

const DESCRIPTOR: &str = "android.content.pm.ILauncherApps";

fn transact(host: &mut ServiceHost, code: u32, data: &mut Parcel) -> Parcel {
    data.set_data_position(0);
    let binder = host
        .check_service("launcherapps")
        .expect("lookup")
        .expect("launcherapps binder");
    let mut reply = Parcel::new();
    host.transact(binder, code, data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    reply
}

fn host_with_modules() -> (ServiceHost, ModuleRegistry) {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(
            &mut host,
            "core",
            Profile::Real,
            &raydo_services::module::ModuleConfig::default(),
        )
        .expect("core attaches");
    registry.install_tombstones(&mut host);
    (host, registry)
}

#[test]
fn launcherapps_attaches_on_first_lookup_and_lists_launcher_activities() {
    let (mut host, registry) = host_with_modules();
    assert_eq!(registry.profile("system.launcherapps"), Some(Profile::Off));

    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("calling");
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("package");
    data.write_int32(1);
    data.write_int32(0);
    let mut reply = transact(&mut host, 3, &mut data);
    assert_eq!(registry.profile("system.launcherapps"), Some(Profile::Real));
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("typed slice"), 1);
    let payload = parcelable::read_payload(parcelable::PARCELED_LIST_SLICE, &mut reply)
        .expect("ParceledListSlice");
    let items = parcelable::parceled_list_items(&payload).expect("items");
    assert!(!items.is_empty());
    let first = items[0]
        .as_parcelable()
        .expect("LauncherActivityInfoInternal");
    let activity = first
        .field(0)
        .and_then(Value::as_parcelable)
        .expect("ActivityInfo");
    assert_eq!(
        activity.field(1).and_then(Value::as_str),
        Some("dev.acos.fixtures.helloviews")
    );
}

#[test]
fn launcherapps_listener_registration_is_accepted() {
    let (mut host, _registry) = host_with_modules();
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    data.write_string16_opt(Some("dev.acos.fixtures.helloviews"))
        .expect("calling");
    data.write_strong_binder_opt(None);
    let mut reply = transact(&mut host, 1, &mut data);
    assert_eq!(reply.read_int32().expect("exception"), 0);
}
