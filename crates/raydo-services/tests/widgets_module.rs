use std::path::Path;

use raydo_parcel::{BinderId, Parcel};
use raydo_services::ams::{
    BroadcastSender, Extra, IntentFacts, START_CANCELED, START_SUCCESS,
};
use raydo_services::exception::EX_ILLEGAL_ARGUMENT;
use raydo_services::host::CallResult;
use raydo_services::module::{ModuleConfig, ModuleRegistry, Profile};
use raydo_services::parcelable::{
    parceled_list_items, read_payload, write_payload, PENDING_HOST_UPDATE_CLASS,
    REMOTE_VIEWS_CLASS,
};
use raydo_services::pending_intent::{
    FLAG_IMMUTABLE, FLAG_MUTABLE, TYPE_BROADCAST,
};
use raydo_services::pms::{AppInfo, ServiceInfo, WidgetProvider};
use raydo_services::service_bind::BIND_AUTO_CREATE;
use raydo_services::value::{Bundle, Parcelable, Value};
use raydo_services::{ServiceError, ServiceHost};
use serde_json::json;

const DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetService";
const HOST_DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetHost";
const HOST_PACKAGE: &str = "com.raydo.launcher";
const PROVIDER_PACKAGE: &str = "dev.acos.fixtures.widgets";
const PROVIDER_CLASS: &str = "dev.acos.fixtures.widgets.WidgetProvider";
const PROVIDER_NAME: &str = "dev.acos.fixtures.widgets.WidgetProvider";

fn session() -> (ServiceHost, ModuleRegistry) {
    let mut host = ServiceHost::standard();
    let mut registry = ModuleRegistry::standard();
    registry
        .attach(
            &mut host,
            "system.widgets",
            Profile::Real,
            &ModuleConfig::default(),
        )
        .expect("system.widgets attaches");
    (host, registry)
}

fn component_parcelable(package: &str, class: &str) -> Parcelable {
    Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some(package.to_string())),
            Value::Str(Some(class.to_string())),
        ],
    )
}

fn provider_info(package: &str, receiver: &str, category: i32) -> Parcelable {
    provider_info_with(
        package,
        receiver,
        category,
        None,
        1800000,
    )
}

fn provider_info_with(
    package: &str,
    receiver: &str,
    category: i32,
    configure: Option<&str>,
    update_period_ms: i32,
) -> Parcelable {
    let component = |class: &str| Value::TypedObject(component_parcelable(package, class));
    Parcelable::ordered(
        "android.appwidget.AppWidgetProviderInfo",
        vec![
            component(receiver),
            Value::Int(240),
            Value::Int(120),
            Value::Int(240),
            Value::Int(120),
            Value::Int(480),
            Value::Int(240),
            Value::Int(4),
            Value::Int(2),
            Value::Int(update_period_ms),
            Value::Int(0x7f0b0001),
            Value::Int(0),
            match configure {
                Some(class) => Value::TypedObject(component_parcelable(package, class)),
                None => Value::TypedObject(Parcelable::Null),
            },
            Value::Str(Some("Fixture Widget".to_string())),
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

fn install_provider(host: &mut ServiceHost, package: &str, receiver: &str, category: i32) {
    install_provider_info(
        host,
        package,
        receiver,
        category,
        provider_info(package, receiver, category),
    );
}

fn install_provider_info(
    host: &mut ServiceHost,
    package: &str,
    receiver: &str,
    category: i32,
    info: Parcelable,
) {
    let pms = host.pms_state().expect("pms state");
    pms.lock().unwrap().packages[0]
        .widget_providers
        .push(WidgetProvider {
            package: package.to_string(),
            component: receiver.to_string(),
            category,
            info,
        });
}

fn install_service(host: &mut ServiceHost, package: &str, class: &str, permission: &str) {
    let pms = host.pms_state().expect("pms state");
    pms.lock().unwrap().packages[0].services.push(ServiceInfo {
        attribution_tags: Default::default(),
        name: class.to_string(),
        package_name: package.to_string(),
        process_name: package.to_string(),
        permission: permission.to_string(),
        exported: true,
        enabled: true,
        flags: 0,
        foreground_service_type: 0,
        meta_data: Vec::new(),
    });
}

fn intent_sender_value(binder: BinderId) -> Value {
    Value::TypedObject(Parcelable::ordered(
        "android.content.IntentSender",
        vec![Value::Binder(Some(binder))],
    ))
}

fn activity_binder(host: &mut ServiceHost) -> BinderId {
    host.check_service("activity_task")
        .expect("lookup")
        .expect("activity task binder")
}

fn invoke_ams(
    host: &mut ServiceHost,
    name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = activity_binder(host);
    host.invoke(binder, "android.app.IActivityTaskManager", name, args)
}

fn bind_remote_views_args(
    calling_package: &str,
    widget_id: i32,
    provider_package: Option<&str>,
    service_class: &str,
    connection: Option<BinderId>,
) -> Vec<Value> {
    let intent = match provider_package {
        Some(package) => Value::TypedObject(
            IntentFacts::explicit(package, service_class).to_parcelable(),
        ),
        None => Value::TypedObject(Parcelable::Null),
    };
    vec![
        Value::Str(Some(calling_package.to_string())),
        Value::Int(widget_id),
        intent,
        Value::Binder(None),
        Value::Binder(None),
        match connection {
            Some(connection) => Value::Binder(Some(connection)),
            None => Value::Binder(None),
        },
        Value::Long(BIND_AUTO_CREATE),
    ]
}

fn ensure_launcher_host(host: &mut ServiceHost) {
    let callback = BinderId((1u64 << 32) | 200);
    let _ = invoke(
        host,
        "startListening",
        &[
            Value::Binder(Some(callback)),
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(0),
            Value::IntArray(Some(Vec::new())),
        ],
    )
    .expect("startListening launcher host");
}

fn bind_widget(host: &mut ServiceHost, package: &str, receiver: &str) -> i32 {
    let mut id = invoke(
        host,
        "allocateAppWidgetId",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("allocate")[0]
        .as_int()
        .expect("id");
    if id < 0 {
        ensure_launcher_host(host);
        id = invoke(
            host,
            "allocateAppWidgetId",
            &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
        )
        .expect("allocate after startListening")[0]
            .as_int()
            .expect("id");
    }
    assert!(id > 0, "allocated widget id {id}");
    let bound = invoke(
        host,
        "bindAppWidgetId",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(id),
            Value::Int(0),
            component_value(package, receiver),
            bundle_value(&Bundle::new()),
        ],
    )
    .expect("bind")[0]
        .as_bool()
        .expect("bool");
    assert!(bound, "widget {id} binds");
    id
}

fn app_info() -> Parcelable {
    AppInfo::hello_views_fallback(Path::new("hello-views.apk")).to_parcelable()
}

fn text_action(view_id: i32, text: &str) -> Parcelable {
    Parcelable::ordered(
        "android.widget.RemoteViews$Action",
        vec![
            Value::Int(2),
            Value::Int(view_id),
            Value::Str8(Some("setText".to_string())),
            Value::Int(10),
            Value::Str(Some(text.to_string())),
        ],
    )
}

fn click_action(view_id: i32, sender: BinderId) -> Parcelable {
    let response = Parcelable::ordered(
        "android.widget.RemoteViews$RemoteResponse",
        vec![
            Value::Binder(Some(sender)),
            Value::Parcelable(Parcelable::Null),
            Value::Int(0),
            Value::IntArray(Some(Vec::new())),
            Value::StringList(None),
        ],
    );
    Parcelable::ordered(
        "android.widget.RemoteViews$Action",
        vec![
            Value::Int(1),
            Value::Int(view_id),
            Value::Parcelable(response),
        ],
    )
}

fn remote_views(layout_id: i32, actions: Vec<Parcelable>) -> Parcelable {
    Parcelable::ordered(
        REMOTE_VIEWS_CLASS,
        vec![
            Value::List(Some(Vec::new())),
            Value::Parcelable(app_info()),
            Value::Cond {
                present: false,
                values: Vec::new(),
            },
            Value::Int(layout_id),
            Value::Int(0),
            Value::Int(0),
            Value::List(Some(actions.into_iter().map(Value::Parcelable).collect())),
            Value::Int(0),
            Value::Long(0),
        ],
    )
}

fn direct_call(
    host: &mut ServiceHost,
    name: &str,
    args: &[Value],
) -> Result<CallResult, ServiceError> {
    let method = raydo_aidl::lookup_by_name(DESCRIPTOR, name).expect("method table entry");
    let object = host.ensure(DESCRIPTOR).expect("appwidget service registered");
    object.call(DESCRIPTOR, method, args)
}

fn invoke(
    host: &mut ServiceHost,
    name: &str,
    args: &[Value],
) -> Result<Vec<Value>, ServiceError> {
    let binder = host
        .check_service("appwidget")
        .expect("lookup")
        .expect("appwidget binder");
    host.invoke(binder, DESCRIPTOR, name, args)
}

fn component_value(package: &str, class: &str) -> Value {
    Value::TypedObject(Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str(Some(package.to_string())),
            Value::Str(Some(class.to_string())),
        ],
    ))
}

fn bundle_value(bundle: &Bundle) -> Value {
    Value::TypedObject(bundle.parcelable())
}

fn decode_update_delivery(delivery: &raydo_services::host::PendingDelivery) -> (i32, i32) {
    assert_eq!(delivery.interface, HOST_DESCRIPTOR);
    assert_eq!(delivery.code, 1);
    let mut data = delivery.data.clone();
    data.set_data_position(0);
    data.enforce_interface(HOST_DESCRIPTOR).expect("host token");
    let id = data.read_int32().expect("appWidgetId");
    assert_eq!(data.read_int32().expect("views presence"), 1);
    let views = read_payload(REMOTE_VIEWS_CLASS, &mut data).expect("RemoteViews payload");
    assert_eq!(data.data_avail(), 0);
    let layout_id = views
        .field(3)
        .and_then(Value::as_int)
        .expect("layout id");
    (id, layout_id)
}

fn assert_binder_unsupported(result: Result<CallResult, ServiceError>, method: &str) {
    match result {
        Err(ServiceError::UnsupportedAndroidApi {
            method: got, ..
        }) => assert_eq!(got, method),
        Err(other) => panic!("expected UnsupportedAndroidApi({method}), got {other:?}"),
        Ok(_) => panic!("{method} must not succeed"),
    }
}

#[test]
fn provider_discovery_filters_by_category_package_profile_and_enabled() {
    let (mut host, mut registry) = session();
    install_provider(&mut host, PROVIDER_PACKAGE, PROVIDER_CLASS, 1);
    install_provider(&mut host, "com.example.second", "com.example.second.Widget", 2);

    let home = invoke(
        &mut host,
        "getInstalledProvidersForProfile",
        &[
            Value::Int(1),
            Value::Int(0),
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
        ],
    )
    .expect("providers query");
    let Value::TypedObject(slice) = &home[0] else {
        panic!("expected ParceledListSlice, got {:?}", home[0]);
    };
    let items = raydo_services::parcelable::parceled_list_items(slice).expect("slice items");
    assert_eq!(items.len(), 1);
    let info = items[0].as_parcelable().expect("provider info");
    assert_eq!(info.field(19).and_then(Value::as_int), Some(1));

    let all = invoke(
        &mut host,
        "getInstalledProvidersForProfile",
        &[
            Value::Int(0),
            Value::Int(0),
            Value::Str(None),
        ],
    )
    .expect("all providers");
    let Value::TypedObject(slice) = &all[0] else {
        panic!("expected slice");
    };
    assert_eq!(
        raydo_services::parcelable::parceled_list_items(slice)
            .expect("items")
            .len(),
        2
    );

    let wrong_profile = invoke(
        &mut host,
        "getInstalledProvidersForProfile",
        &[
            Value::Int(1),
            Value::Int(10),
            Value::Str(None),
        ],
    )
    .expect("wrong profile query");
    assert!(matches!(
        &wrong_profile[0],
        Value::TypedObject(Parcelable::Null)
    ));

    host.pms_state()
        .expect("pms")
        .lock()
        .unwrap()
        .set_component_setting(PROVIDER_PACKAGE, PROVIDER_CLASS, 2);
    let disabled = invoke(
        &mut host,
        "getInstalledProvidersForProfile",
        &[
            Value::Int(1),
            Value::Int(0),
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
        ],
    )
    .expect("disabled provider query");
    let Value::TypedObject(slice) = &disabled[0] else {
        panic!("expected slice");
    };
    assert!(
        raydo_services::parcelable::parceled_list_items(slice)
            .expect("items")
            .is_empty()
    );

    let providers = registry
        .control(&mut host, "system.widgets", "providers", &json!({}))
        .expect("providers control");
    assert_eq!(providers["providers"].as_array().expect("array").len(), 1);
}

#[test]
fn bind_update_options_and_remove_emit_provider_lifecycle_and_host_deliveries() {
    let (mut host, _registry) = session();
    install_provider(&mut host, PROVIDER_PACKAGE, PROVIDER_CLASS, 1);
    let callback = BinderId((1u64 << 32) | 7);

    let started = direct_call(
        &mut host,
        "startListening",
        &[
            Value::Binder(Some(callback)),
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(0),
            Value::IntArray(Some(Vec::new())),
        ],
    )
    .expect("startListening");
    assert_eq!(started.reply.len(), 1);
    let service = host.ensure(DESCRIPTOR).expect("service");
    assert_eq!(service.drain_retained(), vec![callback]);
    assert!(service.drain_released().is_empty());

    let id = direct_call(
        &mut host,
        "allocateAppWidgetId",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("allocate")
    .reply[0]
        .as_int()
        .expect("id");
    assert_eq!(id, 1);

    let options = Bundle::new();
    let bound = direct_call(
        &mut host,
        "bindAppWidgetId",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(id),
            Value::Int(0),
            component_value(PROVIDER_PACKAGE, PROVIDER_CLASS),
            bundle_value(&options),
        ],
    )
    .expect("bind");
    assert_eq!(bound.reply[0].as_bool(), Some(true));

    let service = host.ensure(DESCRIPTOR).expect("service");
    let broadcasts = service.drain_broadcasts();
    assert_eq!(broadcasts.len(), 2);
    assert_eq!(
        broadcasts[0].action.as_deref(),
        Some("android.appwidget.action.APPWIDGET_ENABLED")
    );
    assert_eq!(
        broadcasts[1].action.as_deref(),
        Some("android.appwidget.action.APPWIDGET_UPDATE")
    );
    assert_eq!(
        broadcasts[1].component,
        Some((PROVIDER_PACKAGE.to_string(), PROVIDER_CLASS.to_string()))
    );
    assert_eq!(
        broadcasts[1].extras.get("appWidgetIds"),
        Some(&Extra::Ints(vec![id]))
    );

    let second = direct_call(
        &mut host,
        "allocateAppWidgetId",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("allocate second")
    .reply[0]
        .as_int()
        .expect("second id");
    assert_eq!(second, 2);
    let bound_second = direct_call(
        &mut host,
        "bindAppWidgetId",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(second),
            Value::Int(0),
            component_value(PROVIDER_PACKAGE, PROVIDER_CLASS),
            bundle_value(&Bundle::new()),
        ],
    )
    .expect("bind second");
    assert_eq!(bound_second.reply[0].as_bool(), Some(true));
    let service = host.ensure(DESCRIPTOR).expect("service");
    let second_broadcasts = service.drain_broadcasts();
    assert_eq!(second_broadcasts.len(), 1);
    assert_eq!(
        second_broadcasts[0].action.as_deref(),
        Some("android.appwidget.action.APPWIDGET_UPDATE")
    );
    assert_eq!(
        second_broadcasts[0].extras.get("appWidgetIds"),
        Some(&Extra::Ints(vec![second]))
    );

    let sender = BinderId((1u64 << 32) | 9);
    let views = remote_views(0x7f0a0001, vec![text_action(0x7f0b0010, "42")]);
    let update = direct_call(
        &mut host,
        "updateAppWidgetIds",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            Value::IntArray(Some(vec![id])),
            Value::TypedObject(views.clone()),
        ],
    )
    .expect("update views");
    assert_eq!(update.deliveries.len(), 1);
    let (delivered_id, layout_id) = decode_update_delivery(&update.deliveries[0]);
    assert_eq!(delivered_id, id);
    assert_eq!(layout_id, 0x7f0a0001);
    assert_eq!(update.deliveries[0].target, callback);
    assert!(host.ensure(DESCRIPTOR).unwrap().drain_broadcasts().is_empty());

    let stored = direct_call(
        &mut host,
        "getAppWidgetViews",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(id)],
    )
    .expect("get views");
    let Some(Parcelable::Ordered { class, .. }) = stored.reply[0].as_parcelable() else {
        panic!("expected RemoteViews");
    };
    assert_eq!(class, REMOTE_VIEWS_CLASS);

    let mut option_bundle = Bundle::new();
    option_bundle.put("appWidgetMinWidth", Value::Int(320));
    option_bundle.put("appWidgetMinHeight", Value::Int(140));
    let options_update = direct_call(
        &mut host,
        "updateAppWidgetOptions",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            Value::Int(id),
            bundle_value(&option_bundle),
        ],
    )
    .expect("update options");
    assert!(options_update.reply.is_empty());
    let option_broadcasts = host.ensure(DESCRIPTOR).unwrap().drain_broadcasts();
    assert_eq!(option_broadcasts.len(), 1);
    assert_eq!(
        option_broadcasts[0].action.as_deref(),
        Some("android.appwidget.action.APPWIDGET_UPDATE_OPTIONS")
    );
    assert_eq!(
        option_broadcasts[0].extras.get("appWidgetId"),
        Some(&Extra::Int(id))
    );
    assert!(matches!(
        option_broadcasts[0].extras.get("appWidgetOptions"),
        Some(Extra::Bundle(bundle)) if bundle.get("appWidgetMinWidth") == Some(&Value::Int(320))
    ));

    let got_options = direct_call(
        &mut host,
        "getAppWidgetOptions",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(id)],
    )
    .expect("get options");
    let Some(Parcelable::Ordered { class, values }) = got_options.reply[0].as_parcelable() else {
        panic!("expected Bundle");
    };
    assert_eq!(class, "android.os.Bundle");
    let Some(Value::Bundle(Some(bundle))) = values.first() else {
        panic!("expected bundle body");
    };
    assert_eq!(bundle.get("appWidgetMinWidth"), Some(&Value::Int(320)));

    let deleted = direct_call(
        &mut host,
        "deleteAppWidgetId",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(id)],
    )
    .expect("delete first");
    assert!(deleted.reply.is_empty());
    let deleted_broadcasts = host.ensure(DESCRIPTOR).unwrap().drain_broadcasts();
    assert_eq!(deleted_broadcasts.len(), 1);
    assert_eq!(
        deleted_broadcasts[0].action.as_deref(),
        Some("android.appwidget.action.APPWIDGET_DELETED")
    );
    assert_eq!(
        deleted_broadcasts[0].extras.get("appWidgetId"),
        Some(&Extra::Int(id))
    );

    let deleted_second = direct_call(
        &mut host,
        "deleteAppWidgetId",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(second),
        ],
    )
    .expect("delete second");
    assert!(deleted_second.reply.is_empty());
    let final_broadcasts = host.ensure(DESCRIPTOR).unwrap().drain_broadcasts();
    assert_eq!(final_broadcasts.len(), 2);
    assert_eq!(
        final_broadcasts[1].action.as_deref(),
        Some("android.appwidget.action.APPWIDGET_DISABLED")
    );

    let stopped = direct_call(
        &mut host,
        "stopListening",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("stopListening");
    assert!(stopped.reply.is_empty());
    let service = host.ensure(DESCRIPTOR).expect("service");
    assert_eq!(service.drain_released(), vec![callback]);

    let _ = sender;
}

#[test]
fn host_binder_round_trip_and_negative_twins() {
    let (mut host, mut registry) = session();
    install_provider(&mut host, PROVIDER_PACKAGE, PROVIDER_CLASS, 1);
    let callback = BinderId((1u64 << 32) | 11);

    let started = invoke(
        &mut host,
        "startListening",
        &[
            Value::Binder(Some(callback)),
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(0),
            Value::IntArray(Some(Vec::new())),
        ],
    )
    .expect("startListening via binder");
    let Value::TypedObject(slice) = &started[0] else {
        panic!("expected ParceledListSlice reply");
    };
    assert!(raydo_services::parcelable::parceled_list_items(slice)
        .expect("items")
        .is_empty());
    assert_eq!(host.held_refs(callback), 1);

    let id = invoke(
        &mut host,
        "allocateAppWidgetId",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("allocate")[0]
        .as_int()
        .expect("id");
    assert_eq!(id, 1);

    let bound = invoke(
        &mut host,
        "bindAppWidgetId",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(id),
            Value::Int(0),
            component_value(PROVIDER_PACKAGE, PROVIDER_CLASS),
            bundle_value(&Bundle::new()),
        ],
    )
    .expect("bind")[0]
        .as_bool()
        .expect("bool");
    assert!(bound);

    let info = invoke(
        &mut host,
        "getAppWidgetInfo",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(id)],
    )
    .expect("info");
    let Some(Parcelable::Ordered { class, .. }) = info[0].as_parcelable() else {
        panic!("expected AppWidgetProviderInfo");
    };
    assert_eq!(class, "android.appwidget.AppWidgetProviderInfo");

    let sender = BinderId((1u64 << 32) | 13);
    let views = remote_views(
        0x7f0a0002,
        vec![
            text_action(0x7f0b0010, "Hello"),
            click_action(0x7f0b0010, sender),
        ],
    );
    let update = invoke(
        &mut host,
        "updateAppWidgetIds",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            Value::IntArray(Some(vec![id])),
            Value::TypedObject(views),
        ],
    )
    .expect("update views via binder");
    assert!(update.is_empty());

    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].target, callback);
    let (delivered_id, layout_id) = decode_update_delivery(&deliveries[0]);
    assert_eq!(delivered_id, id);
    assert_eq!(layout_id, 0x7f0a0002);

    let stored = invoke(
        &mut host,
        "getAppWidgetViews",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(id)],
    )
    .expect("get views");
    let Some(Parcelable::Ordered { class, values }) = stored[0].as_parcelable() else {
        panic!("expected RemoteViews");
    };
    assert_eq!(class, REMOTE_VIEWS_CLASS);
    assert_eq!(values[3].as_int(), Some(0x7f0a0002));

    let wrong_package_views = invoke(
        &mut host,
        "getAppWidgetViews",
        &[Value::Str(Some("com.example.other".to_string())), Value::Int(id)],
    )
    .expect("wrong package views");
    assert!(matches!(
        &wrong_package_views[0],
        Value::TypedObject(Parcelable::Null)
    ));

    let ignored_update = invoke(
        &mut host,
        "updateAppWidgetIds",
        &[
            Value::Str(Some("com.example.other".to_string())),
            Value::IntArray(Some(vec![id])),
            Value::TypedObject(remote_views(0x7f0a00ff, Vec::new())),
        ],
    )
    .expect("wrong package update");
    assert!(ignored_update.is_empty());
    assert!(host.take_deliveries().is_empty());

    let unknown_provider = invoke(
        &mut host,
        "bindAppWidgetId",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(99),
            Value::Int(0),
            component_value(PROVIDER_PACKAGE, "dev.acos.fixtures.widgets.Missing"),
            bundle_value(&Bundle::new()),
        ],
    )
    .expect("unknown provider bind")[0]
        .as_bool()
        .expect("bool");
    assert!(!unknown_provider);

    let no_host_allocate = invoke(
        &mut host,
        "allocateAppWidgetId",
        &[Value::Str(Some("com.example.host".to_string())), Value::Int(7)],
    )
    .expect("allocate without host")[0]
        .as_int()
        .expect("id");
    assert_eq!(no_host_allocate, -1);

    let pin_supported = invoke(&mut host, "isRequestPinAppWidgetSupported", &[])
        .expect("pin supported")[0]
        .as_bool()
        .expect("bool");
    assert!(pin_supported);

    let ids = invoke(
        &mut host,
        "getAppWidgetIdsForHost",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("host ids");
    assert_eq!(ids[0], Value::IntArray(Some(vec![id])));

    let provider_ids = invoke(
        &mut host,
        "getAppWidgetIds",
        &[component_value(PROVIDER_PACKAGE, PROVIDER_CLASS)],
    )
    .expect("provider ids");
    assert_eq!(provider_ids[0], Value::IntArray(Some(vec![id])));

    let pending = invoke(
        &mut host,
        "startListening",
        &[
            Value::Binder(Some(callback)),
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(0),
            Value::IntArray(Some(Vec::new())),
        ],
    )
    .expect("startListening with existing widget");
    let Value::TypedObject(slice) = &pending[0] else {
        panic!("expected ParceledListSlice reply");
    };
    let items = parceled_list_items(slice).expect("pending updates");
    assert_eq!(items.len(), 2);
    let info_update = items[0].as_parcelable().expect("provider changed update");
    assert_eq!(info_update.class(), Some(PENDING_HOST_UPDATE_CLASS));
    assert_eq!(info_update.field(0).and_then(Value::as_int), Some(id));
    assert_eq!(info_update.field(1).and_then(Value::as_int), Some(1));
    let info = info_update.field(2).and_then(Value::as_parcelable).expect("provider info");
    assert_eq!(info.class(), Some("android.appwidget.AppWidgetProviderInfo"));
    let views_update = items[1].as_parcelable().expect("views update");
    assert_eq!(views_update.class(), Some(PENDING_HOST_UPDATE_CLASS));
    assert_eq!(views_update.field(0).and_then(Value::as_int), Some(id));
    assert_eq!(views_update.field(1).and_then(Value::as_int), Some(0));
    let views = views_update.field(2).and_then(Value::as_parcelable).expect("RemoteViews");
    assert_eq!(views.class(), Some(REMOTE_VIEWS_CLASS));
    assert_eq!(views.field(3).and_then(Value::as_int), Some(0x7f0a0002));

    let stopped = invoke(
        &mut host,
        "stopListening",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("stopListening");
    assert!(stopped.is_empty());
    assert_eq!(host.held_refs(callback), 0);
    assert!(host.take_released_binders().contains(&callback));

    let _ = sender;
    let invalid_remote_bind = direct_call(
        &mut host,
        "bindRemoteViewsService",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            Value::Int(id),
            Value::TypedObject(Parcelable::Null),
            Value::Binder(None),
            Value::Binder(None),
            Value::Binder(None),
            Value::Long(0),
        ],
    )
    .expect("invalid bindRemoteViewsService");
    assert_eq!(invalid_remote_bind.reply, vec![Value::Bool(false)]);
    assert_binder_unsupported(
        direct_call(
            &mut host,
            "updateAppWidgetProviderInfo",
            &[
                component_value(PROVIDER_PACKAGE, PROVIDER_CLASS),
                Value::Str(Some("res/xml/widget.xml".to_string())),
            ],
        ),
        "updateAppWidgetProviderInfo",
    );

    let feature_before = invoke_pms(&mut host, "android.software.app_widgets");
    assert!(feature_before);
    registry
        .detach(&mut host, "system.widgets")
        .expect("detach widgets");
    let feature_after = invoke_pms(&mut host, "android.software.app_widgets");
    assert!(!feature_after);
    let info_after = invoke(
        &mut host,
        "getAppWidgetInfo",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(id)],
    )
    .expect("core get info");
    assert!(matches!(&info_after[0], Value::TypedObject(Parcelable::Null)));
    let ids_after = invoke(
        &mut host,
        "getAppWidgetIds",
        &[component_value(PROVIDER_PACKAGE, PROVIDER_CLASS)],
    )
    .expect("core ids");
    assert_eq!(ids_after[0], Value::IntArray(Some(Vec::new())));
    let pin_after = invoke(&mut host, "isRequestPinAppWidgetSupported", &[])
        .expect("core pin")[0]
        .as_bool()
        .expect("bool");
    assert!(!pin_after);
    assert_binder_unsupported(
        direct_call(
            &mut host,
            "bindRemoteViewsService",
            &bind_remote_views_args(
                HOST_PACKAGE,
                id,
                Some(PROVIDER_PACKAGE),
                "dev.acos.fixtures.widgets.FixtureCollectionService",
                Some(BinderId((1u64 << 32) | 51)),
            ),
        ),
        "bindRemoteViewsService",
    );
}

fn invoke_pms(host: &mut ServiceHost, feature: &str) -> bool {
    let binder = host
        .check_service("package")
        .expect("lookup")
        .expect("package binder");
    host.invoke(
        binder,
        "android.content.pm.IPackageManager",
        "hasSystemFeature",
        &[Value::Str(Some(feature.to_string())), Value::Int(0)],
    )
    .expect("hasSystemFeature")[0]
        .as_bool()
        .expect("bool")
}

#[test]
fn control_add_resize_update_remove_and_reject_bad_args() {
    let (mut host, mut registry) = session();
    install_provider(&mut host, PROVIDER_PACKAGE, PROVIDER_CLASS, 1);

    let providers = registry
        .control(&mut host, "system.widgets", "providers", &json!({}))
        .expect("providers");
    assert_eq!(
        providers["providers"][0]["component"].as_str(),
        Some(PROVIDER_CLASS)
    );

    let added = registry
        .control(
            &mut host,
            "system.widgets",
            "add",
            &json!({"provider": PROVIDER_NAME, "width": 320, "height": 160}),
        )
        .expect("add");
    let id = added["id"].as_i64().expect("id") as i32;
    assert_eq!(id, 1);
    assert_eq!(added["widget"]["bound"].as_bool(), Some(true));
    assert_eq!(
        added["widget"]["options"]["appWidgetMinWidth"].as_i64(),
        Some(320)
    );
    assert_eq!(added["widget"]["options"]["appWidgetMinHeight"].as_i64(), Some(160));

    let state = registry
        .control(&mut host, "system.widgets", "list", &json!({}))
        .expect("list");
    let actions: Vec<&str> = state["lifecycle"]
        .as_array()
        .expect("lifecycle")
        .iter()
        .filter_map(|entry| entry["action"].as_str())
        .collect();
    assert!(actions.contains(&"android.appwidget.action.APPWIDGET_ENABLED"));
    assert!(actions.contains(&"android.appwidget.action.APPWIDGET_UPDATE"));

    let resized = registry
        .control(
            &mut host,
            "system.widgets",
            "resize",
            &json!({"id": id, "width": 480, "height": 240}),
        )
        .expect("resize");
    assert_eq!(resized["width"].as_i64(), Some(480));
    assert_eq!(
        resized["options"]["appWidgetMaxWidth"].as_i64(),
        Some(480)
    );

    let state = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state");
    let actions: Vec<&str> = state["lifecycle"]
        .as_array()
        .expect("lifecycle")
        .iter()
        .filter_map(|entry| entry["action"].as_str())
        .collect();
    assert!(actions.contains(&"android.appwidget.action.APPWIDGET_UPDATE_OPTIONS"));

    let updated = registry
        .control(
            &mut host,
            "system.widgets",
            "update",
            &json!({"id": id}),
        )
        .expect("update");
    assert_eq!(updated["updated"].as_array().expect("updated").len(), 1);

    let removed = registry
        .control(
            &mut host,
            "system.widgets",
            "remove",
            &json!({"id": id}),
        )
        .expect("remove");
    assert_eq!(removed["removed"]["id"].as_i64(), Some(i64::from(id)));
    assert!(removed["broadcasts"].is_u64());
    let state = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state after remove");
    assert!(state["widgets"].as_array().expect("widgets").is_empty());
    let actions: Vec<&str> = state["lifecycle"]
        .as_array()
        .expect("lifecycle")
        .iter()
        .filter_map(|entry| entry["action"].as_str())
        .collect();
    assert!(actions.contains(&"android.appwidget.action.APPWIDGET_DELETED"));
    assert!(actions.contains(&"android.appwidget.action.APPWIDGET_DISABLED"));

    let unknown_key = registry
        .control(
            &mut host,
            "system.widgets",
            "add",
            &json!({"provider": PROVIDER_NAME, "bogus": true}),
        )
        .expect_err("unknown key rejected");
    assert!(matches!(unknown_key, ServiceError::ModuleRejected { .. }));
    let unknown_provider = registry
        .control(
            &mut host,
            "system.widgets",
            "add",
            &json!({"provider": "com.example.none"}),
        )
        .expect_err("unknown provider rejected");
    assert!(matches!(unknown_provider, ServiceError::ModuleRejected { .. }));
    let unknown_op = registry
        .control(&mut host, "system.widgets", "no-such-op", &json!({}))
        .expect_err("unknown op rejected");
    assert!(matches!(unknown_op, ServiceError::ModuleRejected { .. }));
}

#[test]
fn create_app_widget_config_intent_sender_and_start_sender_flow() {
    let (mut host, _registry) = session();
    let apk = Path::new("../../fixtures/build/apps/widget-probe.apk");
    assert!(
        apk.exists(),
        "the widget-probe fixture is built: {}",
        apk.display()
    );
    let config_receiver = "dev.acos.fixtures.widgets.FixtureConfigWidgetProvider";
    install_provider_info(
        &mut host,
        PROVIDER_PACKAGE,
        config_receiver,
        1,
        provider_info_with(
            PROVIDER_PACKAGE,
            config_receiver,
            1,
            Some(".FixtureConfigActivity"),
            0,
        ),
    );
    install_provider(&mut host, PROVIDER_PACKAGE, PROVIDER_CLASS, 1);
    host.atms()
        .expect("ams state")
        .lock()
        .unwrap()
        .ams
        .manifests
        .add_apk(apk, raydo_services::pms::FIXTURE_UID)
        .expect("widget-probe manifest installs");
    let id = bind_widget(&mut host, PROVIDER_PACKAGE, config_receiver);

    let unknown = invoke(
        &mut host,
        "createAppWidgetConfigIntentSender",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(999),
            Value::Int(0),
        ],
    )
    .expect_err("unknown widget rejected");
    assert_eq!(unknown.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert!(unknown.to_string().contains("Bad widget id 999"));

    let unbound = invoke(
        &mut host,
        "allocateAppWidgetId",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("allocate unbound")[0]
        .as_int()
        .expect("id");
    let unbound_error = invoke(
        &mut host,
        "createAppWidgetConfigIntentSender",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(unbound),
            Value::Int(0),
        ],
    )
    .expect_err("unbound widget rejected");
    assert_eq!(unbound_error.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert!(unbound_error.to_string().contains("Widget not bound"));

    let wrong_package = invoke(
        &mut host,
        "createAppWidgetConfigIntentSender",
        &[
            Value::Str(Some("com.example.other".to_string())),
            Value::Int(id),
            Value::Int(0),
        ],
    )
    .expect_err("wrong caller package rejected");
    assert_eq!(wrong_package.exception_code(), EX_ILLEGAL_ARGUMENT);

    let plain_id = bind_widget(&mut host, PROVIDER_PACKAGE, PROVIDER_CLASS);
    let missing_configure = invoke(
        &mut host,
        "createAppWidgetConfigIntentSender",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(plain_id),
            Value::Int(FLAG_MUTABLE),
        ],
    )
    .expect_err("provider without configure rejected");
    assert_eq!(missing_configure.exception_code(), EX_ILLEGAL_ARGUMENT);
    assert!(missing_configure.to_string().contains("no configure activity"));

    let reply = invoke(
        &mut host,
        "createAppWidgetConfigIntentSender",
        &[
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(id),
            Value::Int(0x0000_0001),
        ],
    )
    .expect("config sender");
    let Some(Parcelable::Ordered { class, values }) = reply[0].as_parcelable() else {
        panic!("expected IntentSender, got {:?}", reply[0]);
    };
    assert_eq!(class, "android.content.IntentSender");
    let binder = values[0]
        .as_binder()
        .expect("sender binder")
        .0;

    let mut fill_in = IntentFacts::default();
    fill_in
        .extras
        .insert("fillInIgnored".to_string(), Extra::Int(7));
    let sender_args = vec![
        Value::Binder(None),
        Value::Binder(Some(BinderId(binder))),
        Value::Binder(None),
        Value::TypedObject(fill_in.to_parcelable()),
        Value::Str(None),
        Value::Binder(None),
        Value::Str(None),
        Value::Int(0),
        Value::Int(0),
        Value::Int(0),
        bundle_value(&Bundle::new()),
    ];
    let started = invoke_ams(&mut host, "startActivityIntentSender", &sender_args)
        .expect("startActivityIntentSender");
    assert_eq!(started[0].as_int(), Some(START_SUCCESS));
    let record = {
        let atms = host.atms().expect("ams state");
        let state = atms.lock().unwrap();
        assert_eq!(
            state.ams.pending_launches.len(),
            1,
            "the sender starts the configure activity"
        );
        state
            .ams
            .intent_senders
            .record(binder)
            .expect("sender record")
            .clone()
    };
    assert_eq!(record.sends.len(), 1);
    let evidence = &record.sends[0];
    assert!(evidence.fill_in_ignored);
    assert_eq!(
        evidence.intent.action.as_deref(),
        Some("android.appwidget.action.APPWIDGET_CONFIGURE")
    );
    assert_eq!(
        evidence.intent.component,
        Some((
            PROVIDER_PACKAGE.to_string(),
            "dev.acos.fixtures.widgets.FixtureConfigActivity".to_string()
        ))
    );
    assert_eq!(
        evidence.intent.extras.get("appWidgetId"),
        Some(&Extra::Int(id))
    );
    assert!(!evidence.intent.extras.contains_key("fillInIgnored"));

    let second = invoke_ams(&mut host, "startActivityIntentSender", &sender_args)
        .expect("second one-shot send");
    assert_eq!(second[0].as_int(), Some(START_CANCELED));

    let unknown_sender = invoke_ams(
        &mut host,
        "startActivityIntentSender",
        &[
            Value::Binder(None),
            Value::Binder(Some(BinderId(0xdead_beef))),
            Value::Binder(None),
            Value::TypedObject(Parcelable::Null),
            Value::Str(None),
            Value::Binder(None),
            Value::Str(None),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
            bundle_value(&Bundle::new()),
        ],
    )
    .expect("unknown sender");
    assert_eq!(unknown_sender[0].as_int(), Some(START_CANCELED));
}

#[test]
fn a_configure_activity_answers_only_for_the_widget_it_was_opened_for() {
    let (mut host, mut registry) = session();
    let apk = Path::new("../../fixtures/build/apps/widget-probe.apk");
    assert!(
        apk.exists(),
        "the widget-probe fixture is built: {}",
        apk.display()
    );
    let config_receiver = "dev.acos.fixtures.widgets.FixtureConfigWidgetProvider";
    install_provider_info(
        &mut host,
        PROVIDER_PACKAGE,
        config_receiver,
        1,
        provider_info_with(
            PROVIDER_PACKAGE,
            config_receiver,
            1,
            Some(".FixtureConfigActivity"),
            0,
        ),
    );
    let launcher = Path::new("../../fixtures/build/apps/launcher.apk");
    assert!(
        launcher.exists(),
        "the launcher fixture is built: {}",
        launcher.display()
    );
    {
        let atms = host.atms().expect("ams state");
        let mut atms = atms.lock().unwrap();
        atms.ams
            .manifests
            .add_apk(apk, raydo_services::pms::FIXTURE_UID)
            .expect("widget-probe manifest installs");
        atms.ams
            .manifests
            .add_apk(launcher, raydo_services::pms::FIXTURE_UID)
            .expect("launcher manifest installs");
    }

    let class = "dev.acos.fixtures.widgets.FixtureConfigActivity";
    let mut open = Vec::new();
    for _ in 0..2 {
        let added = registry
            .control(&mut host, "system.widgets", "add", &json!({"provider": config_receiver}))
            .expect("add config widget");
        let atms = host.atms().expect("ams state");
        let state = atms.lock().unwrap();
        let token = state
            .ams
            .pending_launches
            .iter()
            .rev()
            .find(|launch| launch.class == class)
            .map(|launch| launch.token)
            .expect("configure activity launch");
        open.push((added["id"].as_i64().expect("id"), token));
    }
    let token = open[0].1;
    assert_eq!(token, open[1].1, "the second start brings the open activity to the front");
    let widgets = |host: &mut ServiceHost, registry: &mut ModuleRegistry| -> Vec<(i64, bool)> {
        let _ = host.take_timed_deliveries();
        let state = registry
            .control(host, "system.widgets", "state", &json!({}))
            .expect("state");
        state["widgets"]
            .as_array()
            .expect("widgets")
            .iter()
            .map(|widget| {
                (widget["id"].as_i64().expect("id"), widget["configured"].as_bool() == Some(true))
            })
            .collect()
    };
    let atms = host.atms().expect("ams state");
    {
        let mut state = atms.lock().unwrap();
        state.ensure_activity(token, class);
        state.finish_activity(token, -1, None).expect("RESULT_OK");
    }
    assert_eq!(widgets(&mut host, &mut registry), [(open[0].0, true), (open[1].0, false)]);

    registry
        .control(&mut host, "system.widgets", "configure", &json!({"id": open[1].0}))
        .expect("open the configure activity of the second widget");
    let token = atms
        .lock()
        .unwrap()
        .ams
        .pending_launches
        .iter()
        .rev()
        .find(|launch| launch.class == class)
        .map(|launch| launch.token)
        .expect("configure activity launch");
    assert_ne!(token, open[0].1);
    atms.lock().unwrap().ensure_activity(token, class);
    assert_eq!(widgets(&mut host, &mut registry), [(open[0].0, true), (open[1].0, false)]);
    atms.lock().unwrap().activities.retain(|activity| activity.token != token);
    assert_eq!(
        widgets(&mut host, &mut registry),
        [(open[0].0, true)],
        "a dead configure activity is a cancel"
    );
}

#[test]
fn configure_result_sets_configured_and_cancel_deletes_widget() {
    let (mut host, mut registry) = session();
    let apk = Path::new("../../fixtures/build/apps/widget-probe.apk");
    assert!(
        apk.exists(),
        "the widget-probe fixture is built: {}",
        apk.display()
    );
    let config_receiver = "dev.acos.fixtures.widgets.FixtureConfigWidgetProvider";
    install_provider_info(
        &mut host,
        PROVIDER_PACKAGE,
        config_receiver,
        1,
        provider_info_with(
            PROVIDER_PACKAGE,
            config_receiver,
            1,
            Some(".FixtureConfigActivity"),
            0,
        ),
    );
    let launcher = Path::new("../../fixtures/build/apps/launcher.apk");
    assert!(
        launcher.exists(),
        "the launcher fixture is built: {}",
        launcher.display()
    );
    {
        let atms = host.atms().expect("ams state");
        let mut atms = atms.lock().unwrap();
        atms.ams
            .manifests
            .add_apk(apk, raydo_services::pms::FIXTURE_UID)
            .expect("widget-probe manifest installs");
        atms.ams
            .manifests
            .add_apk(launcher, raydo_services::pms::FIXTURE_UID)
            .expect("launcher manifest installs");
    }

    let added = registry
        .control(
            &mut host,
            "system.widgets",
            "add",
            &json!({"provider": config_receiver, "update_period_ms": 1000}),
        )
        .expect("add config widget");
    let id = added["id"].as_i64().expect("id") as i32;
    assert_eq!(
        added["widget"]["configured"].as_bool(),
        Some(false),
        "configured stays false until the configure activity returns RESULT_OK"
    );
    let launch_token = {
        let atms = host.atms().expect("ams state");
        let state = atms.lock().unwrap();
        state
            .ams
            .pending_launches
            .iter()
            .rev()
            .find(|launch| launch.class == "dev.acos.fixtures.widgets.FixtureConfigActivity")
            .map(|launch| launch.token)
            .expect("configure activity launch")
    };
    {
        let atms = host.atms().expect("ams state");
        let mut state = atms.lock().unwrap();
        state.ensure_activity(launch_token, "dev.acos.fixtures.widgets.FixtureConfigActivity");
        state
            .finish_activity(launch_token, 0, None)
            .expect("cancel configure activity");
    }
    let _ = host.take_timed_deliveries();
    let state = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state after cancel");
    assert!(
        state["widgets"]
            .as_array()
            .expect("widgets")
            .iter()
            .all(|widget| widget["id"].as_i64() != Some(i64::from(id))),
        "a cancelled configure deletes the widget id: {state:?}"
    );
    // The widget broadcasts wait for the provider process with their own deadline.
    host.atms().expect("ams state").lock().unwrap().ams.ordered_broadcasts.clear();
    assert!(
        host.next_timed_deadline().is_none(),
        "a cancelled configure leaves no periodic update timer"
    );

    let added = registry
        .control(
            &mut host,
            "system.widgets",
            "add",
            &json!({"provider": config_receiver, "update_period_ms": 1000}),
        )
        .expect("add config widget again");
    let id = added["id"].as_i64().expect("id") as i32;
    assert_eq!(added["widget"]["configured"].as_bool(), Some(false));
    let launch_token = {
        let atms = host.atms().expect("ams state");
        let state = atms.lock().unwrap();
        state
            .ams
            .pending_launches
            .iter()
            .rev()
            .find(|launch| launch.class == "dev.acos.fixtures.widgets.FixtureConfigActivity")
            .map(|launch| launch.token)
            .expect("second configure activity launch")
    };
    {
        let atms = host.atms().expect("ams state");
        let mut state = atms.lock().unwrap();
        state.ensure_activity(launch_token, "dev.acos.fixtures.widgets.FixtureConfigActivity");
        state
            .finish_activity(launch_token, -1, None)
            .expect("configure activity returns RESULT_OK");
    }
    let _ = host.take_timed_deliveries();
    let state = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state after RESULT_OK");
    let widget = state["widgets"]
        .as_array()
        .expect("widgets")
        .iter()
        .find(|widget| widget["id"].as_i64() == Some(i64::from(id)))
        .expect("widget remains after RESULT_OK");
    assert_eq!(widget["configured"].as_bool(), Some(true));
    assert!(
        host.next_timed_deadline().is_some(),
        "RESULT_OK resumes the periodic update timer"
    );
}

#[test]
fn configure_and_period_controls_handle_timers_and_reject_bad_states() {
    let (mut host, mut registry) = session();
    install_provider_info(
        &mut host,
        PROVIDER_PACKAGE,
        "dev.acos.fixtures.widgets.TimedWidget",
        1,
        provider_info_with(
            PROVIDER_PACKAGE,
            "dev.acos.fixtures.widgets.TimedWidget",
            1,
            None,
            0,
        ),
    );
    let added = registry
        .control(
            &mut host,
            "system.widgets",
            "add",
            &json!({
                "provider": "dev.acos.fixtures.widgets.TimedWidget",
                "update_period_ms": 0
            }),
        )
        .expect("add with zero period");
    let id = added["id"].as_i64().expect("id") as i32;
    assert_eq!(added["widget"]["update_period_ms"].as_i64(), Some(0));
    assert_eq!(added["widget"]["configured"].as_bool(), Some(true));
    assert!(
        host.next_timed_deadline().is_none(),
        "a zero period schedules no timer"
    );

    let configure_missing = registry
        .control(
            &mut host,
            "system.widgets",
            "configure",
            &json!({"id": id}),
        )
        .expect_err("provider without configure activity");
    assert!(
        matches!(configure_missing, ServiceError::ModuleRejected { .. }),
        "{configure_missing:?}"
    );
    let configure_unknown = registry
        .control(
            &mut host,
            "system.widgets",
            "configure",
            &json!({"id": 999}),
        )
        .expect_err("unknown configure id");
    assert!(matches!(configure_unknown, ServiceError::ModuleRejected { .. }));
    let configure_extra = registry
        .control(
            &mut host,
            "system.widgets",
            "configure",
            &json!({"id": id, "bogus": 1}),
        )
        .expect_err("unknown configure key");
    assert!(matches!(configure_extra, ServiceError::ModuleRejected { .. }));

    let initial_updates = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state")
        ["lifecycle"]
        .as_array()
        .expect("lifecycle")
        .iter()
        .filter(|entry| entry["action"].as_str() == Some("android.appwidget.action.APPWIDGET_UPDATE"))
        .count();
    let timed = registry
        .control(
            &mut host,
            "system.widgets",
            "period",
            &json!({"id": id, "update_period_ms": 20}),
        )
        .expect("period");
    assert_eq!(timed["update_period_ms"].as_i64(), Some(20));
    assert_eq!(timed["scheduled"].as_u64(), Some(1));
    assert!(host.next_timed_deadline().is_some());
    std::thread::sleep(std::time::Duration::from_millis(40));
    let _ = host.take_timed_deliveries();
    let state = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state after timer");
    let periodic_updates = state["lifecycle"]
        .as_array()
        .expect("lifecycle")
        .iter()
        .filter(|entry| entry["action"].as_str() == Some("android.appwidget.action.APPWIDGET_UPDATE"))
        .count();
    assert!(
        periodic_updates > initial_updates,
        "periodic update broadcasts must fire: {state:?}"
    );
    assert!(
        host.next_timed_deadline().is_some(),
        "the timer reschedules after firing"
    );

    let disabled = registry
        .control(
            &mut host,
            "system.widgets",
            "period",
            &json!({"id": id, "update_period_ms": 0}),
        )
        .expect("period zero");
    assert_eq!(disabled["scheduled"].as_u64(), Some(0));
    assert!(
        host.next_timed_deadline().is_none(),
        "period zero removes the timer"
    );

    for (args, label) in [
        (json!({"id": id, "update_period_ms": -1}), "negative period"),
        (json!({"id": 999, "update_period_ms": 5}), "unknown period id"),
        (json!({"id": id}), "missing period"),
        (json!({"id": id, "update_period_ms": 5, "extra": 1}), "extra period key"),
        (json!({"id": id, "update_period_ms": "5"}), "string period"),
    ] {
        let error = registry
            .control(&mut host, "system.widgets", "period", &args)
            .expect_err(label);
        assert!(
            matches!(error, ServiceError::ModuleRejected { .. }),
            "{label}: {error:?}"
        );
    }
    ensure_launcher_host(&mut host);
    let unbound = invoke(
        &mut host,
        "allocateAppWidgetId",
        &[Value::Str(Some(HOST_PACKAGE.to_string())), Value::Int(0)],
    )
    .expect("allocate unbound")[0]
        .as_int()
        .expect("id");
    let unbound_period = registry
        .control(
            &mut host,
            "system.widgets",
            "period",
            &json!({"id": unbound, "update_period_ms": 5}),
        )
        .expect_err("unbound widget period rejected");
    assert!(matches!(unbound_period, ServiceError::ModuleRejected { .. }));

    let negative_add = registry
        .control(
            &mut host,
            "system.widgets",
            "add",
            &json!({"provider": "dev.acos.fixtures.widgets.TimedWidget", "update_period_ms": -1}),
        )
        .expect_err("negative add period rejected");
    assert!(matches!(negative_add, ServiceError::ModuleRejected { .. }));
}

#[test]
fn request_pin_validates_host_and_fires_callback_fill_in() {
    let (mut host, mut registry) = session();
    let receiver = "dev.acos.fixtures.widgets.PinWidget";
    install_provider_info(
        &mut host,
        PROVIDER_PACKAGE,
        receiver,
        1,
        provider_info_with(PROVIDER_PACKAGE, receiver, 1, None, 0),
    );
    install_provider(&mut host, "com.example.keyguard", "com.example.keyguard.KeyguardWidget", 2);
    install_service(
        &mut host,
        PROVIDER_PACKAGE,
        "dev.acos.fixtures.widgets.PinResultReceiver",
        "",
    );

    let no_host = invoke(
        &mut host,
        "requestPinAppWidget",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            component_value(PROVIDER_PACKAGE, receiver),
            bundle_value(&Bundle::new()),
            Value::TypedObject(Parcelable::Null),
        ],
    )
    .expect("pin without host");
    assert_eq!(no_host[0], Value::Bool(false));

    let callback = BinderId((1u64 << 32) | 61);
    let started = invoke(
        &mut host,
        "startListening",
        &[
            Value::Binder(Some(callback)),
            Value::Str(Some(HOST_PACKAGE.to_string())),
            Value::Int(0),
            Value::IntArray(Some(Vec::new())),
        ],
    )
    .expect("startListening");
    assert!(parceled_list_items(
        callback_slice(&started).expect("slice")
    )
    .expect("items")
    .is_empty());

    let non_home = invoke(
        &mut host,
        "requestPinAppWidget",
        &[
            Value::Str(Some("com.example.keyguard".to_string())),
            component_value("com.example.keyguard", "com.example.keyguard.KeyguardWidget"),
            bundle_value(&Bundle::new()),
            Value::TypedObject(Parcelable::Null),
        ],
    )
    .expect("pin non-home");
    assert_eq!(non_home[0], Value::Bool(false));

    let unknown = invoke(
        &mut host,
        "requestPinAppWidget",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            component_value(PROVIDER_PACKAGE, "dev.acos.fixtures.widgets.Missing"),
            bundle_value(&Bundle::new()),
            Value::TypedObject(Parcelable::Null),
        ],
    )
    .expect("pin unknown");
    assert_eq!(unknown[0], Value::Bool(false));

    let sender_binder = {
        let atms = host.atms().expect("ams state");
        let mut state = atms.lock().unwrap();
        state
            .ams
            .intent_senders
            .get_intent_sender(
                TYPE_BROADCAST,
                PROVIDER_PACKAGE,
                0,
                FLAG_MUTABLE,
                vec![IntentFacts::explicit(
                    PROVIDER_PACKAGE,
                    "dev.acos.fixtures.widgets.PinResultReceiver",
                )],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("get sender")
            .expect("sender binder")
    };
    let pinned = invoke(
        &mut host,
        "requestPinAppWidget",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            component_value(PROVIDER_PACKAGE, receiver),
            bundle_value(&Bundle::new()),
            intent_sender_value(BinderId(sender_binder)),
        ],
    )
    .expect("requestPinAppWidget");
    assert_eq!(pinned[0], Value::Bool(true));

    let deliveries = host.take_deliveries();
    assert_eq!(deliveries.len(), 2, "provider changed and update views");
    assert!(deliveries.iter().all(|delivery| delivery.target == callback));
    assert_eq!(deliveries[0].interface, HOST_DESCRIPTOR);
    assert_eq!(deliveries[0].code, 2);
    assert_eq!(deliveries[1].code, 1);
    let host_deliveries = host.take_deliveries();
    assert!(host_deliveries.is_empty());

    let state = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state");
    let widgets = state["widgets"].as_array().expect("widgets");
    assert_eq!(widgets.len(), 1);
    let widget_id = widgets[0]["id"].as_i64().expect("id") as i32;
    assert_eq!(widgets[0]["configured"].as_bool(), Some(true));
    assert_eq!(widgets[0]["host_package"].as_str(), Some(HOST_PACKAGE));

    let evidence = {
        let atms = host.atms().expect("ams state");
        let state = atms.lock().unwrap();
        state
            .ams
            .intent_senders
            .record(sender_binder)
            .expect("sender record")
            .sends[0]
            .clone()
    };
    assert!(!evidence.fill_in_ignored);
    assert_eq!(
        evidence.intent.extras.get("appWidgetId"),
        Some(&Extra::Int(widget_id))
    );

    let immutable_binder = {
        let atms = host.atms().expect("ams state");
        let mut state = atms.lock().unwrap();
        state
            .ams
            .intent_senders
            .get_intent_sender(
                TYPE_BROADCAST,
                PROVIDER_PACKAGE,
                1,
                FLAG_IMMUTABLE,
                vec![IntentFacts::explicit(
                    PROVIDER_PACKAGE,
                    "dev.acos.fixtures.widgets.PinResultReceiver",
                )],
                vec![None],
                None,
                BroadcastSender::system(),
            )
            .expect("get immutable sender")
            .expect("sender binder")
    };
    let pinned_immutable = invoke(
        &mut host,
        "requestPinAppWidget",
        &[
            Value::Str(Some(PROVIDER_PACKAGE.to_string())),
            component_value(PROVIDER_PACKAGE, receiver),
            bundle_value(&Bundle::new()),
            intent_sender_value(BinderId(immutable_binder)),
        ],
    )
    .expect("requestPinAppWidget immutable");
    assert_eq!(pinned_immutable[0], Value::Bool(true));
    let evidence = {
        let atms = host.atms().expect("ams state");
        let state = atms.lock().unwrap();
        state
            .ams
            .intent_senders
            .record(immutable_binder)
            .expect("immutable sender record")
            .sends[0]
            .clone()
    };
    assert!(evidence.fill_in_ignored);
    assert!(!evidence.intent.extras.contains_key("appWidgetId"));
}

fn callback_slice(values: &[Value]) -> Option<&Parcelable> {
    values.first().and_then(Value::as_parcelable)
}

#[test]
fn bind_remote_views_service_binds_host_side_and_rejects_invalid_twins() {
    let (mut host, mut registry) = session();
    let apk = Path::new("../../fixtures/build/apps/widget-probe.apk");
    assert!(
        apk.exists(),
        "the widget-probe fixture is built: {}",
        apk.display()
    );
    let collection_receiver = "dev.acos.fixtures.widgets.FixtureCollectionWidgetProvider";
    install_provider_info(
        &mut host,
        PROVIDER_PACKAGE,
        collection_receiver,
        1,
        provider_info_with(PROVIDER_PACKAGE, collection_receiver, 1, None, 0),
    );
    install_service(
        &mut host,
        PROVIDER_PACKAGE,
        "dev.acos.fixtures.widgets.FixtureCollectionService",
        "android.permission.BIND_REMOTEVIEWS",
    );
    install_service(
        &mut host,
        PROVIDER_PACKAGE,
        "dev.acos.fixtures.widgets.UnprotectedService",
        "",
    );
    host.atms()
        .expect("ams state")
        .lock()
        .unwrap()
        .ams
        .manifests
        .add_apk(apk, raydo_services::pms::FIXTURE_UID)
        .expect("widget-probe manifest installs");
    let id = bind_widget(&mut host, PROVIDER_PACKAGE, collection_receiver);
    host.set_host_side_services(true);

    let connection = BinderId((1u64 << 32) | 71);
    let service_class = "dev.acos.fixtures.widgets.FixtureCollectionService";

    let wrong_caller = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            "com.example.other",
            id,
            Some(PROVIDER_PACKAGE),
            service_class,
            Some(connection),
        ),
    )
    .expect("wrong caller");
    assert_eq!(wrong_caller[0], Value::Bool(false));
    assert_eq!(host.held_refs(connection), 0);

    let wrong_widget = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            999,
            Some(PROVIDER_PACKAGE),
            service_class,
            Some(connection),
        ),
    )
    .expect("wrong widget");
    assert_eq!(wrong_widget[0], Value::Bool(false));

    let missing_component = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            id,
            None,
            service_class,
            Some(connection),
        ),
    )
    .expect("missing component");
    assert_eq!(missing_component[0], Value::Bool(false));

    let wrong_package = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            id,
            Some("com.example.other"),
            service_class,
            Some(connection),
        ),
    )
    .expect("wrong service package");
    assert_eq!(wrong_package[0], Value::Bool(false));

    let undeclared = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            id,
            Some(PROVIDER_PACKAGE),
            "dev.acos.fixtures.widgets.MissingService",
            Some(connection),
        ),
    )
    .expect("undeclared service");
    assert_eq!(undeclared[0], Value::Bool(false));

    let unprotected = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            id,
            Some(PROVIDER_PACKAGE),
            "dev.acos.fixtures.widgets.UnprotectedService",
            Some(connection),
        ),
    )
    .expect("service without BIND_REMOTEVIEWS");
    assert_eq!(unprotected[0], Value::Bool(false));

    let no_connection = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            id,
            Some(PROVIDER_PACKAGE),
            service_class,
            None,
        ),
    )
    .expect("null connection");
    assert_eq!(no_connection[0], Value::Bool(false));
    assert_eq!(host.held_refs(connection), 0);

    let bound = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            id,
            Some(PROVIDER_PACKAGE),
            service_class,
            Some(connection),
        ),
    )
    .expect("bind remote views service");
    assert_eq!(bound[0], Value::Bool(true));
    assert_eq!(host.held_refs(connection), 1);
    let (held, bound_child) = {
        let atms = host.atms().expect("ams state");
        let state = atms.lock().unwrap();
        (
            state.ams.host_services.holds_connection(connection.0),
            state
                .ams
                .host_services
                .services
                .iter()
                .any(|service| {
                    service.package == PROVIDER_PACKAGE
                        && service.class == service_class
                        && service
                            .connections
                            .iter()
                            .any(|entry| entry.binder == connection.0)
                }),
        )
    };
    assert!(held, "host services must hold the connection");
    assert!(bound_child, "the service record must exist");

    let state = registry
        .control(&mut host, "system.widgets", "state", &json!({}))
        .expect("state");
    assert_eq!(
        state["widgets"][0]["provider"].as_str(),
        Some("dev.acos.fixtures.widgets/dev.acos.fixtures.widgets.FixtureCollectionWidgetProvider")
    );
}

#[test]
fn bind_remote_views_service_without_host_side_services_is_refused() {
    let (mut host, _registry) = session();
    let collection_receiver = "dev.acos.fixtures.widgets.FixtureCollectionWidgetProvider";
    install_provider_info(
        &mut host,
        PROVIDER_PACKAGE,
        collection_receiver,
        1,
        provider_info_with(PROVIDER_PACKAGE, collection_receiver, 1, None, 0),
    );
    install_service(
        &mut host,
        PROVIDER_PACKAGE,
        "dev.acos.fixtures.widgets.FixtureCollectionService",
        "android.permission.BIND_REMOTEVIEWS",
    );
    let id = bind_widget(&mut host, PROVIDER_PACKAGE, collection_receiver);
    let connection = BinderId((1u64 << 32) | 81);
    let reply = invoke(
        &mut host,
        "bindRemoteViewsService",
        &bind_remote_views_args(
            HOST_PACKAGE,
            id,
            Some(PROVIDER_PACKAGE),
            "dev.acos.fixtures.widgets.FixtureCollectionService",
            Some(connection),
        ),
    )
    .expect("bind without host-side services");
    assert_eq!(reply[0], Value::Bool(false));
    assert_eq!(host.held_refs(connection), 0);
}

#[test]
fn core_appwidget_bind_remote_views_service_stays_unsupported() {
    let mut host = ServiceHost::standard();
    assert_binder_unsupported(
        direct_call(
            &mut host,
            "bindRemoteViewsService",
            &bind_remote_views_args(
                HOST_PACKAGE,
                1,
                Some(PROVIDER_PACKAGE),
                "dev.acos.fixtures.widgets.FixtureCollectionService",
                Some(BinderId((1u64 << 32) | 91)),
            ),
        ),
        "bindRemoteViewsService",
    );
}

fn write_squashed_collection_views(marker_override: Option<i32>) -> Parcel {
    let mut parcel = Parcel::new();
    parcel.write_int32(0);
    parcel.write_int32(0);
    let app_start = parcel.data_position();
    write_payload(&mut parcel, &app_info()).expect("application info");
    parcel.write_int32(0);
    parcel.write_int32(0x7f020002);
    parcel.write_int32(-1);
    parcel.write_int32(0);
    parcel.write_int32(1);
    parcel.write_int32(31);
    parcel.write_int32(123);
    parcel.write_bool(true);
    parcel.write_int32(1);
    parcel.write_int32(1);
    parcel.write_int32(1);
    parcel.write_int64(7);
    parcel.write_bool(true);
    parcel.write_int32(0);
    let marker = marker_override
        .unwrap_or_else(|| i32::try_from(parcel.data_position() - app_start).expect("marker"));
    parcel.write_int32(marker);
    parcel.write_int32(0);
    parcel.write_int32(0x7f020001);
    parcel.write_int32(-1);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.write_int32(0);
    parcel.write_int64(-1);
    parcel.write_int32(0);
    parcel.write_int64(-1);
    parcel
}

#[test]
fn remote_views_collection_decodes_squashed_application_info_and_rejects_bad_offset() {
    let mut parcel = write_squashed_collection_views(None);
    parcel.set_data_position(0);
    let views = read_payload(REMOTE_VIEWS_CLASS, &mut parcel).expect("squashed collection views");
    let actions = views.field(6).expect("actions");
    let Value::List(Some(actions)) = actions else {
        panic!("expected action list");
    };
    let Some(Parcelable::Ordered { values, .. }) = actions[0].as_parcelable() else {
        panic!("expected collection action");
    };
    assert_eq!(values[0].as_int(), Some(31));
    let Value::List(Some(children)) = &values[6] else {
        panic!("expected collection children");
    };
    assert_eq!(children.len(), 1);
    let Some(Parcelable::Ordered { values: child, .. }) = children[0].as_parcelable() else {
        panic!("expected child RemoteViews");
    };
    assert_eq!(child[1].as_parcelable(), Some(&app_info()));
    assert_eq!(child[3].as_int(), Some(0x7f020001));

    let mut broken = write_squashed_collection_views(Some(100));
    broken.set_data_position(0);
    let error = read_payload(REMOTE_VIEWS_CLASS, &mut broken).expect_err("bad squash offset");
    assert!(
        error.to_string().contains("squashed ApplicationInfo has no first record"),
        "{error}"
    );
}

#[test]
fn notify_provider_inheritance_marks_owned_provider_and_rejects_foreign_caller() {
    use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
    use raydo_services::exception::EX_SECURITY;

    let (mut host, _registry) = session();
    install_provider(&mut host, PROVIDER_PACKAGE, PROVIDER_CLASS, 1);
    let uid = {
        let pms = host.pms_state().expect("pms state");
        let mut state = pms.lock().unwrap();
        let uid = state.packages[0].app.uid;
        state.uid_packages.push((uid, PROVIDER_PACKAGE.to_string()));
        uid as u32
    };
    let args = vec![Value::List(Some(vec![Value::TypedObject(
        component_parcelable(PROVIDER_PACKAGE, PROVIDER_CLASS),
    )]))];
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
    let error = invoke(&mut host, "notifyProviderInheritance", &args)
        .expect_err("foreign caller must be refused");
    pop_calling_identity();
    match error {
        ServiceError::Android { code, message } => {
            assert_eq!(code, EX_SECURITY);
            assert_eq!(
                message,
                format!("Package {PROVIDER_PACKAGE} does not belong to {}", uid + 1)
            );
        }
        other => panic!("expected SecurityException, got {other:?}"),
    }
    assert_eq!(inherited(&mut host), Some(false));

    push_calling_identity(uid, 2000);
    let reply = invoke(&mut host, "notifyProviderInheritance", &args)
        .expect("owned package may notify inheritance");
    pop_calling_identity();
    assert!(reply.is_empty());
    assert_eq!(inherited(&mut host), Some(true));
}
