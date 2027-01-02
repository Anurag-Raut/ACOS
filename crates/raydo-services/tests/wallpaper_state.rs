use raydo_parcel::Parcel;
use raydo_services::exception::{EX_ILLEGAL_ARGUMENT, NO_EXCEPTION};
use raydo_services::module::{ModuleConfig, ModuleRegistry, Profile};
use raydo_services::parcelable;
use raydo_services::pms::ServiceInfo;
use raydo_services::Parcelable as ServiceParcelable;
use raydo_services::ServiceHost;

const DESCRIPTOR: &str = "android.app.IWallpaperManager";

fn transact_raw(
    host: &mut ServiceHost,
    code: u32,
    args: impl FnOnce(&mut Parcel),
) -> Parcel {
    let binder = host
        .check_service("wallpaper")
        .expect("lookup")
        .expect("wallpaper binder");
    let mut data = Parcel::new();
    data.write_interface_token(DESCRIPTOR).expect("token");
    args(&mut data);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(binder, code, &mut data, &mut reply, 0)
        .expect("transact");
    reply.set_data_position(0);
    reply
}

fn write_component(data: &mut Parcel, package: &str, class: &str) {
    data.write_int32(1);
    data.write_string16(package).expect("package");
    data.write_string16(class).expect("class");
}

fn setup() -> (ServiceHost, String, String) {
    let mut host = ServiceHost::new();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
        .expect("core attaches");
    let pms = host.pms_state().expect("pms state");
    let (package, process) = {
        let state = pms.lock().expect("pms");
        (
            state.primary().package.package_name.clone(),
            state.primary().app.process_name.clone(),
        )
    };
    let class = format!("{package}.LiveWallpaper");
    {
        let mut state = pms.lock().expect("pms");
        state.primary_mut().services.push(ServiceInfo {
            attribution_tags: Default::default(),
            name: class.clone(),
            package_name: package.clone(),
            process_name: process,
            permission: String::new(),
            exported: true,
            enabled: true,
            flags: 0,
            foreground_service_type: 0,
            meta_data: Vec::new(),
        });
    }
    registry
        .attach(
            &mut host,
            "system.wallpaper",
            Profile::Real,
            &ModuleConfig::default(),
        )
        .expect("wallpaper attaches");
    (host, package, class)
}

fn wallpaper_info(reply: &mut Parcel) -> Option<ServiceParcelable> {
    assert_eq!(reply.read_int32().expect("exception"), NO_EXCEPTION);
    let marker = reply.read_int32().expect("marker");
    if marker == 0 {
        return None;
    }
    Some(
        parcelable::read_payload("android.app.WallpaperInfo", reply)
            .expect("WallpaperInfo payload"),
    )
}

#[test]
fn set_wallpaper_component_is_stored_and_get_wallpaper_info_reports_it() {
    let (mut host, package, class) = setup();
    let mut reply = transact_raw(&mut host, 2, |data| {
        write_component(data, &package, &class);
        data.write_string16(&package).expect("calling package");
        data.write_int32(1);
        data.write_int32(0);
    });
    assert_eq!(reply.read_int32().expect("exception"), NO_EXCEPTION);
    assert_eq!(reply.data_avail(), 0);

    let mut reply = transact_raw(&mut host, 8, |data| {
        data.write_int32(1);
        data.write_int32(0);
    });
    let info = wallpaper_info(&mut reply).expect("WallpaperInfo");
    assert_eq!(info.class(), Some("android.app.WallpaperInfo"));
    let fields = info.fields().expect("fields");
    assert_eq!(fields.len(), 12);
    let resolve_info = fields[11].as_parcelable().expect("ResolveInfo");
    assert_eq!(resolve_info.class(), Some("android.content.pm.ResolveInfo"));
    let component = resolve_info
        .field(0)
        .and_then(|field| match field {
            raydo_services::value::Value::Cond { present: true, values } => values.first(),
            _ => None,
        })
        .and_then(|field| match field {
            raydo_services::value::Value::Parcelable(component) => Some(component),
            _ => None,
        })
        .expect("ResolveInfo component");
    assert_eq!(component.class(), Some("android.content.pm.ServiceInfo"));
    let service_fields = component.fields().expect("ServiceInfo fields");
    assert_eq!(service_fields[0].as_str(), Some(class.as_str()));
    assert_eq!(service_fields[1].as_str(), Some(package.as_str()));
    assert_eq!(reply.data_avail(), 0);

    let mut reply = transact_raw(&mut host, 8, |data| {
        data.write_int32(2);
        data.write_int32(0);
    });
    assert!(wallpaper_info(&mut reply).is_none());

    let mut reply = transact_raw(&mut host, 7, |data| {
        data.write_int32(0);
    });
    assert!(wallpaper_info(&mut reply).is_some());
}

#[test]
fn set_wallpaper_component_rejects_an_unknown_service_and_keeps_null_info() {
    let (mut host, _package, _class) = setup();
    let mut reply = transact_raw(&mut host, 2, |data| {
        write_component(data, "com.example.missing", "com.example.missing.Wallpaper");
        data.write_string16("com.example.missing").expect("calling package");
        data.write_int32(1);
        data.write_int32(0);
    });
    assert_eq!(
        reply.read_int32().expect("exception"),
        EX_ILLEGAL_ARGUMENT
    );
    let message = reply.read_string16().expect("message").unwrap_or_default();
    assert!(message.contains("Unable to find service"), "{message}");

    let mut reply = transact_raw(&mut host, 8, |data| {
        data.write_int32(1);
        data.write_int32(0);
    });
    assert!(wallpaper_info(&mut reply).is_none());
}

#[test]
fn set_wallpaper_component_without_flags_is_still_supported_for_system() {
    let (mut host, package, class) = setup();
    let mut reply = transact_raw(&mut host, 3, |data| {
        write_component(data, &package, &class);
    });
    assert_eq!(reply.read_int32().expect("exception"), NO_EXCEPTION);
    assert_eq!(reply.data_avail(), 0);

    let mut reply = transact_raw(&mut host, 8, |data| {
        data.write_int32(1);
        data.write_int32(0);
    });
    let info = wallpaper_info(&mut reply).expect("WallpaperInfo");
    assert_eq!(info.class(), Some("android.app.WallpaperInfo"));
}
