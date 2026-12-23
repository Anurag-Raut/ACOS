use std::path::Path;

use acos_parcel::BinderId;
use acos_services::ams::Extra;
use acos_services::host::CallResult;
use acos_services::module::{ModuleConfig, ModuleRegistry, Profile};
use acos_services::parcelable::{
    parceled_list_items, read_payload, PENDING_HOST_UPDATE_CLASS, REMOTE_VIEWS_CLASS,
};
use acos_services::pms::{AppInfo, WidgetProvider};
use acos_services::value::{Bundle, Parcelable, Value};
use acos_services::{ServiceError, ServiceHost};
use serde_json::json;

const DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetService";
const HOST_DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetHost";
const HOST_PACKAGE: &str = "com.acos.launcher";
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
            Value::Int(240),
            Value::Int(120),
            Value::Int(240),
            Value::Int(120),
            Value::Int(480),
            Value::Int(240),
            Value::Int(4),
            Value::Int(2),
            Value::Int(1800000),
            Value::Int(0x7f0b0001),
            Value::Int(0),
            Value::TypedObject(Parcelable::Null),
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
    let pms = host.pms_state().expect("pms state");
    pms.lock().unwrap().packages[0]
        .widget_providers
        .push(WidgetProvider {
            package: package.to_string(),
            component: receiver.to_string(),
            category,
            info: provider_info(package, receiver, category),
        });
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
    let method = acos_aidl::lookup_by_name(DESCRIPTOR, name).expect("method table entry");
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

fn decode_update_delivery(delivery: &acos_services::host::PendingDelivery) -> (i32, i32) {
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
    let items = acos_services::parcelable::parceled_list_items(slice).expect("slice items");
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
        acos_services::parcelable::parceled_list_items(slice)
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
        acos_services::parcelable::parceled_list_items(slice)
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
    assert!(acos_services::parcelable::parceled_list_items(slice)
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
    assert_binder_unsupported(
        direct_call(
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
        ),
        "bindRemoteViewsService",
    );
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
