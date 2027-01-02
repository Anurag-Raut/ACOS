use raydo_parcel::{BinderId, Parcel};
use raydo_services::exception::NO_EXCEPTION;
use raydo_services::pms::WidgetProvider;
use raydo_services::value::{Parcelable, Value};
use raydo_services::{ServiceError, ServiceHost};

const APPWIDGET: &str = "com.android.internal.appwidget.IAppWidgetService";
const PACKAGE: &str = "dev.acos.fixtures.helloviews";
const RECEIVER: &str = "dev.acos.fixtures.helloviews.WidgetReceiver";

fn appwidget_binder(host: &mut ServiceHost) -> BinderId {
    host.binder_for_descriptor(APPWIDGET)
        .expect("IAppWidgetService node")
}

fn transact(
    host: &mut ServiceHost,
    code: u32,
    data: &mut Parcel,
) -> std::result::Result<Parcel, ServiceError> {
    let binder = appwidget_binder(host);
    let mut reply = Parcel::new();
    host.transact(binder, code, data, &mut reply, 0)?;
    reply.set_data_position(0);
    Ok(reply)
}

fn providers_request(category: i32, profile: i32, package: Option<&str>) -> Parcel {
    let mut data = Parcel::new();
    data.write_interface_token(APPWIDGET).expect("token");
    data.write_int32(category);
    data.write_int32(profile);
    data.write_string16_opt(package).expect("package");
    data.set_data_position(0);
    data
}

fn provider_info(package: &str, receiver: &str, category: i32) -> Parcelable {
    let component = |class: &str| {
        Value::TypedObject(Parcelable::ordered(
            "android.content.ComponentName",
            vec![
                Value::Str(Some(package.to_string())),
                Value::Str(Some(class.to_string())),
            ],
        ))
    };
    Parcelable::ordered(
        "android.appwidget.AppWidgetProviderInfo",
        vec![
            component(receiver),
            Value::Int((300 << 8) | 1),
            Value::Int((120 << 8) | 1),
            Value::Int((300 << 8) | 1),
            Value::Int((120 << 8) | 1),
            Value::Int(0),
            Value::Int(0),
            Value::Int(4),
            Value::Int(2),
            Value::Int(1800000),
            Value::Int(0x7f0b0001),
            Value::Int(0),
            Value::TypedObject(Parcelable::Null),
            Value::Str(Some("Hello Widget".to_string())),
            Value::Int(0),
            Value::Int(0x7f0b0002),
            Value::Int(0x7f0b0003),
            Value::Int(-1),
            Value::Int(2),
            Value::Int(category),
            Value::TypedObject(Parcelable::Null),
            Value::Int(1),
            Value::Int(0x7f0c0001),
            Value::Bool(false),
        ],
    )
}

fn assert_no_exception(reply: &mut Parcel) {
    assert_eq!(reply.read_int32().expect("exception header"), NO_EXCEPTION);
}

fn read_providers(mut reply: Parcel) -> Vec<Parcelable> {
    assert_no_exception(&mut reply);
    assert_eq!(reply.read_int32().expect("typed presence"), 1);
    let slice = raydo_services::parcelable::read_payload(
        "android.content.pm.ParceledListSlice",
        &mut reply,
    )
    .expect("ParceledListSlice payload");
    assert_eq!(reply.data_avail(), 0);
    raydo_services::parcelable::parceled_list_items(&slice)
        .expect("slice items")
        .iter()
        .map(|item| item.as_parcelable().expect("provider parcelable").clone())
        .collect()
}

#[test]
fn installed_provider_answers_from_installed_packages_and_honors_filters() {
    let mut host = ServiceHost::standard();
    host.pms_state()
        .expect("pms state")
        .lock()
        .unwrap()
        .packages[0]
        .widget_providers
        .push(WidgetProvider {
            package: PACKAGE.to_string(),
            component: RECEIVER.to_string(),
            category: 1,
            info: provider_info(PACKAGE, RECEIVER, 1),
        });

    let mut data = providers_request(1, 0, None);
    let reply = transact(&mut host, 18, &mut data).expect("getInstalledProvidersForProfile");
    let items = read_providers(reply);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].class(), Some("android.appwidget.AppWidgetProviderInfo"));
    let component = items[0]
        .field(0)
        .and_then(Value::as_parcelable)
        .expect("provider ComponentName");
    assert_eq!(component.field(0).and_then(Value::as_str), Some(PACKAGE));
    assert_eq!(component.field(1).and_then(Value::as_str), Some(RECEIVER));
    assert_eq!(items[0].field(13).and_then(Value::as_str), Some("Hello Widget"));
    assert_eq!(items[0].field(19).and_then(Value::as_int), Some(1));

    let mut wrong_category = providers_request(2, 0, None);
    let empty = read_providers(
        transact(&mut host, 18, &mut wrong_category).expect("wrong category filter"),
    );
    assert!(empty.is_empty());

    let mut wrong_package = providers_request(1, 0, Some("com.example.other"));
    let empty = read_providers(
        transact(&mut host, 18, &mut wrong_package).expect("wrong package filter"),
    );
    assert!(empty.is_empty());

    let mut wrong_profile = providers_request(1, 10, None);
    let mut reply = transact(&mut host, 18, &mut wrong_profile).expect("wrong profile");
    assert_no_exception(&mut reply);
    assert_eq!(reply.read_int32().expect("null typed presence"), 0);
    assert_eq!(reply.data_avail(), 0);

    host.pms_state()
        .expect("pms state")
        .lock()
        .unwrap()
        .set_component_setting(PACKAGE, RECEIVER, 2);
    let mut disabled = providers_request(1, 0, None);
    let empty =
        read_providers(transact(&mut host, 18, &mut disabled).expect("disabled provider"));
    assert!(empty.is_empty());
}

#[test]
fn notify_provider_inheritance_checks_package_ownership_and_marks_provider() {
    use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
    use raydo_services::exception::EX_SECURITY;

    let mut host = ServiceHost::standard();
    let uid = {
        let pms = host.pms_state().expect("pms state");
        let mut state = pms.lock().unwrap();
        assert_eq!(state.packages[0].app.package_name, PACKAGE);
        let uid = state.packages[0].app.uid as u32;
        state.packages[0].widget_providers.push(WidgetProvider {
            package: PACKAGE.to_string(),
            component: RECEIVER.to_string(),
            category: 1,
            info: provider_info(PACKAGE, RECEIVER, 1),
        });
        uid
    };
    let binder = appwidget_binder(&mut host);
    let component = Value::Parcelable(Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some(PACKAGE.to_string())),
            Value::Str(Some(RECEIVER.to_string())),
        ],
    ));
    let owned = vec![Value::List(Some(vec![component.clone()]))];
    fn inherited(host: &mut ServiceHost) -> Option<bool> {
        host.pms_state()
            .expect("pms state")
            .lock()
            .unwrap()
            .packages[0]
            .widget_providers[0]
            .info
            .field(23)
            .and_then(Value::as_bool)
    }

    push_calling_identity(uid + 1, 2000);
    let error = host
        .invoke(binder, APPWIDGET, "notifyProviderInheritance", &owned)
        .expect_err("foreign caller must be refused");
    pop_calling_identity();
    match error {
        ServiceError::Android { code, message } => {
            assert_eq!(code, EX_SECURITY);
            assert_eq!(message, format!("Package {PACKAGE} does not belong to {}", uid + 1));
        }
        other => panic!("expected SecurityException, got {other:?}"),
    }
    assert_eq!(inherited(&mut host), Some(false));

    push_calling_identity(uid + 1, 2000);
    let null_element = vec![Value::List(Some(vec![Value::Parcelable(Parcelable::Null)]))];
    let reply = host
        .invoke(binder, APPWIDGET, "notifyProviderInheritance", &null_element)
        .expect("null component returns early");
    let null_array = vec![Value::List(None)];
    let reply2 = host
        .invoke(binder, APPWIDGET, "notifyProviderInheritance", &null_array)
        .expect("null array returns early");
    pop_calling_identity();
    assert!(reply.is_empty());
    assert!(reply2.is_empty());
    assert_eq!(inherited(&mut host), Some(false));

    push_calling_identity(uid, 2000);
    let reply = host
        .invoke(binder, APPWIDGET, "notifyProviderInheritance", &owned)
        .expect("owned package may notify inheritance");
    pop_calling_identity();
    assert!(reply.is_empty());
    assert_eq!(inherited(&mut host), Some(true));

    let mut data = providers_request(1, 0, None);
    let reply = transact(&mut host, 18, &mut data).expect("providers query");
    let items = read_providers(reply);
    assert_eq!(items[0].field(23).and_then(Value::as_bool), Some(true));
}
