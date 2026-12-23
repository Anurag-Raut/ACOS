use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use acos_aidl::MethodInfo;
use acos_parcel::{BinderId, Parcel};
use serde_json::{json, Value as Json};

use crate::ams::{Extra, IntentFacts};
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, FireSender, PendingDelivery, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::parcelable::{
    parceled_list_of, INTENT_SENDER_CLASS, PENDING_HOST_UPDATE_CLASS, REMOTE_VIEWS_CLASS,
};
use crate::pms::PmsState;
use crate::value::{Bundle, Parcelable, Value as WireValue};

pub const MODULE_ID: &str = "system.widgets";
pub const SERVICE_NAME: &str = "appwidget";
pub const DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetService";
pub const HOST_DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetHost";
pub const FEATURE_APP_WIDGETS: &str = "android.software.app_widgets";
pub const LAUNCHER_PACKAGE: &str = crate::modules::launcher::LAUNCHER_PACKAGE;
pub const LAUNCHER_HOST_ACTIVITY: &str = "com.acos.launcher.WidgetHostActivity";
pub const LAUNCHER_HOST_ID: i32 = 0;

pub const ACTION_APPWIDGET_UPDATE: &str = "android.appwidget.action.APPWIDGET_UPDATE";
pub const ACTION_APPWIDGET_ENABLED: &str = "android.appwidget.action.APPWIDGET_ENABLED";
pub const ACTION_APPWIDGET_DISABLED: &str = "android.appwidget.action.APPWIDGET_DISABLED";
pub const ACTION_APPWIDGET_DELETED: &str = "android.appwidget.action.APPWIDGET_DELETED";
pub const ACTION_APPWIDGET_OPTIONS_CHANGED: &str =
    "android.appwidget.action.APPWIDGET_UPDATE_OPTIONS";

pub const EXTRA_APPWIDGET_ID: &str = "appWidgetId";
pub const EXTRA_APPWIDGET_IDS: &str = "appWidgetIds";
pub const EXTRA_APPWIDGET_OPTIONS: &str = "appWidgetOptions";

pub const OPTION_APPWIDGET_MIN_WIDTH: &str = "appWidgetMinWidth";
pub const OPTION_APPWIDGET_MIN_HEIGHT: &str = "appWidgetMinHeight";
pub const OPTION_APPWIDGET_MAX_WIDTH: &str = "appWidgetMaxWidth";
pub const OPTION_APPWIDGET_MAX_HEIGHT: &str = "appWidgetMaxHeight";
pub const OPTION_APPWIDGET_HOST_CATEGORY: &str = "appWidgetHostCategory";

const HOST_UPDATE_APPWIDGET: u32 = 1;
const HOST_PROVIDER_CHANGED: u32 = 2;
#[allow(dead_code)]
const HOST_PROVIDERS_CHANGED: u32 = 3;
const HOST_VIEW_DATA_CHANGED: u32 = 4;
const HOST_APPWIDGET_REMOVED: u32 = 5;

const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;

const SERVICES: &[ServiceProvide] = &[ServiceProvide {
    name: SERVICE_NAME,
    descriptor: DESCRIPTOR,
}];

const CONTROL_OPS: [ControlOp; 11] = [
    ControlOp {
        name: "state",
        args: "none — providers, widget records, listening hosts and lifecycle events",
    },
    ControlOp {
        name: "list",
        args: "none — alias of state",
    },
    ControlOp {
        name: "providers",
        args: "none — installed app widget providers from PackageManager",
    },
    ControlOp {
        name: "open",
        args: "none — start the guest launcher widget host activity if needed",
    },
    ControlOp {
        name: "add",
        args: "{provider, width?, height?} — allocate and bind a widget to a provider, start the launcher host, send onEnabled/onUpdate",
    },
    ControlOp {
        name: "resize",
        args: "{id, width, height} — update widget options and send APPWIDGET_UPDATE_OPTIONS",
    },
    ControlOp {
        name: "update",
        args: "{id?} — send APPWIDGET_UPDATE now for one widget or every bound widget",
    },
    ControlOp {
        name: "remove",
        args: "{id} — delete the widget, notify the host and send onDeleted/onDisabled",
    },
    ControlOp {
        name: "tap",
        args: "{id, viewId?, text?} — fire a RemoteViews click PendingIntent matching viewId or text",
    },
    ControlOp {
        name: "configure",
        args: "{id} — run the provider configure activity if declared",
    },
    ControlOp {
        name: "pin",
        args: "{provider} — requestPinAppWidget on the launcher host",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "home screen widgets: real IAppWidgetService records, package provider discovery, bind/unbind lifecycle broadcasts, RemoteViews and options, the guest launcher AppWidgetHost, tap PendingIntents and collections",
        services: SERVICES,
        replaces: &[SERVICE_NAME],
        process_initializers: &[],
        features: &[FEATURE_APP_WIDGETS],
        providers: &[],
        broadcasts: &[],
        windows: &[],
        system_apps: &[LAUNCHER_PACKAGE],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 2,
            startup_ms: 5,
        },
        attach: AttachMode::AtLaunch,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

#[must_use]
pub fn system_app_apk(module: &str, app: &str, config: &ModuleConfig) -> Option<PathBuf> {
    (module == MODULE_ID && app == LAUNCHER_PACKAGE)
        .then(|| crate::modules::launcher::launcher_apk(config))
}

#[derive(Debug, Clone)]
struct HostRecord {
    package: String,
    host_id: i32,
    callback: Option<BinderId>,
}

#[derive(Debug, Clone)]
struct WidgetRecord {
    id: i32,
    host_package: String,
    host_id: i32,
    provider_package: Option<String>,
    provider_component: Option<String>,
    provider_info: Option<Parcelable>,
    options: Bundle,
    views: Option<Parcelable>,
    hidden: bool,
}

#[derive(Debug, Clone)]
struct ProviderRef {
    package: String,
    component: String,
    category: i32,
    info: Parcelable,
}

impl ProviderRef {
    fn full_name(&self) -> String {
        format!("{}/{}", self.package, self.component)
    }

    fn to_json(&self) -> Json {
        let info = &self.info;
        json!({
            "package": self.package,
            "component": self.component,
            "name": self.full_name(),
            "category": self.category,
            "min_width": info_int(info, 1, 0),
            "min_height": info_int(info, 2, 0),
            "min_resize_width": info_int(info, 3, 0),
            "min_resize_height": info_int(info, 4, 0),
            "max_resize_width": info_int(info, 5, 0),
            "max_resize_height": info_int(info, 6, 0),
            "target_cell_width": info_int(info, 7, 0),
            "target_cell_height": info_int(info, 8, 0),
            "update_period_millis": info_int(info, 9, 0),
            "initial_layout": info_int(info, 10, 0),
            "resize_mode": info_int(info, 18, 0),
            "widget_category": info_int(info, 19, 0),
            "widget_features": info_int(info, 21, 0),
            "configure": info
                .field(12)
                .and_then(WireValue::as_parcelable)
                .and_then(component_from_parcelable)
                .map(|(pkg, class)| format!("{pkg}/{class}")),
        })
    }
}

#[derive(Debug, Default)]
struct WidgetState {
    next_id: i32,
    hosts: Vec<HostRecord>,
    widgets: BTreeMap<i32, WidgetRecord>,
    bind_permissions: BTreeMap<(String, i32), bool>,
    pending_broadcasts: Vec<IntentFacts>,
    pending_retained: Vec<BinderId>,
    pending_released: Vec<BinderId>,
    lifecycle: Vec<Json>,
    taps: Vec<Json>,
}

impl WidgetState {
    fn host(&self, package: &str, host_id: i32) -> Option<&HostRecord> {
        self.hosts
            .iter()
            .find(|host| host.package == package && host.host_id == host_id)
    }

    fn host_mut(&mut self, package: &str, host_id: i32) -> Option<&mut HostRecord> {
        self.hosts
            .iter_mut()
            .find(|host| host.package == package && host.host_id == host_id)
    }

    fn ensure_host(&mut self, package: &str, host_id: i32) -> &mut HostRecord {
        if self.host(package, host_id).is_none() {
            self.hosts.push(HostRecord {
                package: package.to_string(),
                host_id,
                callback: None,
            });
        }
        self.host_mut(package, host_id).expect("host inserted")
    }

    fn set_host_callback(
        &mut self,
        package: &str,
        host_id: i32,
        callback: BinderId,
    ) {
        let existing = self
            .host(package, host_id)
            .and_then(|host| host.callback);
        if existing == Some(callback) {
            return;
        }
        if let Some(old) = existing {
            self.pending_released.push(old);
        }
        let host = self.ensure_host(package, host_id);
        host.callback = Some(callback);
        self.pending_retained.push(callback);
    }

    fn release_host_callback(&mut self, package: &str, host_id: i32) -> bool {
        let Some(index) = self
            .hosts
            .iter()
            .position(|host| host.package == package && host.host_id == host_id)
        else {
            return false;
        };
        if let Some(callback) = self.hosts[index].callback.take() {
            self.pending_released.push(callback);
        }
        self.hosts.remove(index);
        true
    }

    fn callback_for(&self, widget: &WidgetRecord) -> Option<BinderId> {
        self.host(&widget.host_package, widget.host_id)
            .and_then(|host| host.callback)
    }

    fn allocate_for_host(&mut self, package: &str, host_id: i32) -> i32 {
        let mut id = self.next_id.max(1);
        while self.widgets.contains_key(&id) {
            id += 1;
        }
        self.next_id = id + 1;
        self.widgets.insert(
            id,
            WidgetRecord {
                id,
                host_package: package.to_string(),
                host_id,
                provider_package: None,
                provider_component: None,
                provider_info: None,
                options: Bundle::new(),
                views: None,
                hidden: false,
            },
        );
        id
    }

    fn widget_ids_for_host(&self, package: &str, host_id: i32) -> Vec<i32> {
        self.widgets
            .values()
            .filter(|widget| widget.host_package == package && widget.host_id == host_id)
            .map(|widget| widget.id)
            .collect()
    }

    fn widget_ids_for_provider(&self, package: &str, component: &str) -> Vec<i32> {
        self.widgets
            .values()
            .filter(|widget| {
                widget.provider_package.as_deref() == Some(package)
                    && widget.provider_component.as_deref() == Some(component)
            })
            .map(|widget| widget.id)
            .collect()
    }

    fn queue_provider_broadcast(
        &mut self,
        package: &str,
        component: &str,
        action: &str,
        ids: &[i32],
        widget_id: Option<i32>,
        options: Option<&Bundle>,
    ) {
        let mut intent = IntentFacts::default();
        intent.action = Some(action.to_string());
        intent.package = Some(package.to_string());
        intent.component = Some((package.to_string(), component.to_string()));
        match action {
            ACTION_APPWIDGET_UPDATE => {
                intent
                    .extras
                    .insert(EXTRA_APPWIDGET_IDS.to_string(), Extra::Ints(ids.to_vec()));
            }
            ACTION_APPWIDGET_DELETED => {
                if let Some(id) = widget_id {
                    intent
                        .extras
                        .insert(EXTRA_APPWIDGET_ID.to_string(), Extra::Int(id));
                }
            }
            ACTION_APPWIDGET_OPTIONS_CHANGED => {
                if let Some(id) = widget_id {
                    intent
                        .extras
                        .insert(EXTRA_APPWIDGET_ID.to_string(), Extra::Int(id));
                }
                if let Some(options) = options {
                    intent.extras.insert(
                        EXTRA_APPWIDGET_OPTIONS.to_string(),
                        Extra::Bundle(options.clone()),
                    );
                }
            }
            _ => {}
        }
        self.pending_broadcasts.push(intent);
        self.lifecycle.push(json!({
            "action": action,
            "provider": format!("{package}/{component}"),
            "ids": ids,
        }));
        if self.lifecycle.len() > 100 {
            self.lifecycle.remove(0);
        }
    }

    fn bind_to_provider(
        &mut self,
        id: i32,
        host_package: &str,
        provider: &ProviderRef,
        supplied: Option<&Bundle>,
        width: Option<i32>,
        height: Option<i32>,
    ) -> bool {
        let Some(widget) = self.widgets.get(&id) else {
            return false;
        };
        if widget.host_package != host_package || widget.provider_component.is_some() {
            return false;
        }
        let mut options = default_options(&provider.info, width, height);
        if let Some(supplied) = supplied {
            for (key, value) in &supplied.entries {
                options.put(key.clone(), value.clone());
            }
        }
        let package = provider.package.clone();
        let component = provider.component.clone();
        let info = provider.info.clone();
        if let Some(widget) = self.widgets.get_mut(&id) {
            widget.provider_package = Some(package.clone());
            widget.provider_component = Some(component.clone());
            widget.provider_info = Some(info);
            widget.options = options;
        }
        let ids_after = self.widget_ids_for_provider(&package, &component);
        if ids_after.len() == 1 {
            self.queue_provider_broadcast(
                &package,
                &component,
                ACTION_APPWIDGET_ENABLED,
                &[],
                None,
                None,
            );
        }
        self.queue_provider_broadcast(
            &package,
            &component,
            ACTION_APPWIDGET_UPDATE,
            &[id],
            Some(id),
            None,
        );
        true
    }

    fn remove_widget(&mut self, id: i32) -> Option<WidgetRecord> {
        let widget = self.widgets.remove(&id)?;
        if let (Some(package), Some(component)) = (
            widget.provider_package.as_ref(),
            widget.provider_component.as_ref(),
        ) {
            self.queue_provider_broadcast(
                package,
                component,
                ACTION_APPWIDGET_DELETED,
                &[id],
                Some(id),
                None,
            );
            let remaining = self.widget_ids_for_provider(package, component);
            if remaining.is_empty() {
                self.queue_provider_broadcast(
                    package,
                    component,
                    ACTION_APPWIDGET_DISABLED,
                    &[],
                    None,
                    None,
                );
            }
        }
        Some(widget)
    }

    fn widget_json(&self, widget: &WidgetRecord) -> Json {
        json!({
            "id": widget.id,
            "host_package": widget.host_package,
            "host_id": widget.host_id,
            "provider": match (&widget.provider_package, &widget.provider_component) {
                (Some(package), Some(component)) => Some(format!("{package}/{component}")),
                _ => None,
            },
            "bound": widget.provider_component.is_some(),
            "hidden": widget.hidden,
            "options": bundle_to_json(&widget.options),
            "views": views_summary(widget.views.as_ref()),
        })
    }

    fn to_json(&self, pms: &Option<Arc<Mutex<PmsState>>>) -> Json {
        let providers: Vec<Json> = installed_providers(pms, 0, 0, None)
            .iter()
            .map(ProviderRef::to_json)
            .collect();
        let widgets: Vec<Json> = self.widgets.values().map(|w| self.widget_json(w)).collect();
        let mut hosts: Vec<Json> = self
            .hosts
            .iter()
            .map(|host| {
                json!({
                    "package": host.package,
                    "host_id": host.host_id,
                    "listening": host.callback.is_some(),
                    "widget_ids": self.widget_ids_for_host(&host.package, host.host_id),
                })
            })
            .collect();
        hosts.sort_by(|a, b| a.to_string().cmp(&b.to_string()));
        json!({
            "providers": providers,
            "widgets": widgets,
            "hosts": hosts,
            "lifecycle": self.lifecycle,
            "taps": self.taps,
        })
    }
}

fn info_int(info: &Parcelable, index: usize, default: i32) -> i32 {
    info.field(index)
        .and_then(WireValue::as_int)
        .unwrap_or(default)
}

fn component_from_parcelable(parcelable: &Parcelable) -> Option<(String, String)> {
    if parcelable.class() != Some("android.content.ComponentName") {
        return None;
    }
    let fields = parcelable.fields()?;
    Some((
        fields.first()?.as_str()?.to_string(),
        fields.get(1)?.as_str()?.to_string(),
    ))
}

fn component_from_value(value: &WireValue) -> Option<(String, String)> {
    value
        .as_parcelable()
        .and_then(component_from_parcelable)
}

fn bundle_from_value(value: &WireValue) -> Option<Bundle> {
    match value {
        WireValue::Bundle(bundle) => Some(bundle.clone().unwrap_or_default()),
        WireValue::Skipped | WireValue::Unit => Some(Bundle::new()),
        WireValue::TypedObject(parcelable)
        | WireValue::Parcelable(parcelable)
        | WireValue::NamedParcelable(parcelable) => match parcelable {
            Parcelable::Null => Some(Bundle::new()),
            Parcelable::Ordered { class, values } if class == "android.os.Bundle" => {
                match values.first() {
                    Some(WireValue::Bundle(bundle)) => Some(bundle.clone().unwrap_or_default()),
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    }
}

fn default_options(info: &Parcelable, width: Option<i32>, height: Option<i32>) -> Bundle {
    let min_width = width.unwrap_or_else(|| info_int(info, 1, 0));
    let min_height = height.unwrap_or_else(|| info_int(info, 2, 0));
    let max_resize_width = info_int(info, 5, 0);
    let max_resize_height = info_int(info, 6, 0);
    let max_width = width.unwrap_or_else(|| {
        if max_resize_width > 0 {
            max_resize_width
        } else {
            min_width
        }
    });
    let max_height = height.unwrap_or_else(|| {
        if max_resize_height > 0 {
            max_resize_height
        } else {
            min_height
        }
    });
    let mut options = Bundle::new();
    options.put(OPTION_APPWIDGET_MIN_WIDTH, WireValue::Int(min_width));
    options.put(OPTION_APPWIDGET_MIN_HEIGHT, WireValue::Int(min_height));
    options.put(OPTION_APPWIDGET_MAX_WIDTH, WireValue::Int(max_width));
    options.put(OPTION_APPWIDGET_MAX_HEIGHT, WireValue::Int(max_height));
    options.put(OPTION_APPWIDGET_HOST_CATEGORY, WireValue::Int(1));
    options
}

fn wire_to_json(value: &WireValue) -> Json {
    match value {
        WireValue::Int(v) => json!(v),
        WireValue::Long(v) => json!(v),
        WireValue::Bool(v) => json!(v),
        WireValue::Str(Some(v)) | WireValue::Str8(Some(v)) => json!(v),
        WireValue::Str(None) | WireValue::Str8(None) => Json::Null,
        WireValue::Float(v) => json!(v),
        WireValue::Double(v) => json!(v),
        WireValue::Bundle(Some(bundle)) => bundle_to_json(bundle),
        other => json!(format!("{other:?}")),
    }
}

fn bundle_to_json(bundle: &Bundle) -> Json {
    let mut map = serde_json::Map::new();
    for (key, value) in &bundle.entries {
        map.insert(key.clone(), wire_to_json(value));
    }
    Json::Object(map)
}

fn installed_providers(
    pms: &Option<Arc<Mutex<PmsState>>>,
    category_filter: i32,
    profile_id: i32,
    package_filter: Option<&str>,
) -> Vec<ProviderRef> {
    if profile_id != 0 {
        return Vec::new();
    }
    let Some(pms) = pms else {
        return Vec::new();
    };
    let state = pms.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut out = Vec::new();
    for record in &state.packages {
        for provider in &record.widget_providers {
            if package_filter.is_some_and(|name| name != provider.package) {
                continue;
            }
            if category_filter != 0 && (category_filter & provider.category) == 0 {
                continue;
            }
            if !state.is_component_enabled(&provider.package, &provider.component) {
                continue;
            }
            out.push(ProviderRef {
                package: provider.package.clone(),
                component: provider.component.clone(),
                category: provider.category,
                info: provider.info.clone(),
            });
        }
    }
    out
}

fn find_provider_component(
    pms: &Option<Arc<Mutex<PmsState>>>,
    package: &str,
    component: &str,
) -> Option<ProviderRef> {
    installed_providers(pms, 0, 0, Some(package))
        .into_iter()
        .find(|provider| provider.package == package && provider.component == component)
}

fn provider_query_matches(provider: &ProviderRef, query: &str) -> bool {
    if query == provider.package || query == provider.component || query == provider.full_name() {
        return true;
    }
    if let Some((pkg, class)) = query.split_once('/') {
        if pkg != provider.package {
            return false;
        }
        if class == provider.component {
            return true;
        }
        let suffix = format!(".{class}");
        if !class.starts_with('.') && provider.component.ends_with(&suffix) {
            let prefix = &provider.component[..provider.component.len() - suffix.len()];
            if prefix == provider.package {
                return true;
            }
        }
        if class.starts_with('.') {
            let expanded = format!("{pkg}{class}");
            if expanded == provider.component {
                return true;
            }
        }
    }
    false
}

fn resolve_provider_query(
    pms: &Option<Arc<Mutex<PmsState>>>,
    query: &str,
) -> Result<ProviderRef> {
    let providers = installed_providers(pms, 0, 0, None);
    let matches: Vec<ProviderRef> = providers
        .into_iter()
        .filter(|provider| provider_query_matches(provider, query))
        .collect();
    match matches.len() {
        0 => Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!(
                "no installed app widget provider matches {query:?}; `providers` lists the installed providers"
            ),
        }),
        1 => Ok(matches.into_iter().next().expect("one match")),
        n => Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!(
                "{n} providers match {query:?}; name one as package/class"
            ),
        }),
    }
}

fn views_from_value(value: &WireValue) -> Result<Option<Parcelable>> {
    match value {
        WireValue::TypedObject(Parcelable::Null)
        | WireValue::Parcelable(Parcelable::Null)
        | WireValue::Skipped
        | WireValue::Unit => Ok(None),
        WireValue::TypedObject(parcelable) | WireValue::Parcelable(parcelable) => {
            if parcelable.class() == Some(REMOTE_VIEWS_CLASS) {
                Ok(Some(parcelable.clone()))
            } else {
                Err(ServiceError::BadRequest {
                    interface: DESCRIPTOR.into(),
                    method: "RemoteViews".into(),
                    detail: format!(
                        "expected android.widget.RemoteViews, got {:?}",
                        parcelable.class()
                    ),
                })
            }
        }
        other => Err(ServiceError::BadRequest {
            interface: DESCRIPTOR.into(),
            method: "RemoteViews".into(),
            detail: format!("expected a typed RemoteViews, got {other:?}"),
        }),
    }
}

fn host_delivery(
    callback: BinderId,
    code: u32,
    method: &str,
    write: impl FnOnce(&mut Parcel),
) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(HOST_DESCRIPTOR);
    write(&mut data);
    PendingDelivery {
        target: callback,
        interface: HOST_DESCRIPTOR.to_string(),
        code,
        method: method.to_string(),
        data,
    }
}

fn delivery_update_app_widget(
    callback: BinderId,
    id: i32,
    views: Option<&Parcelable>,
) -> PendingDelivery {
    host_delivery(callback, HOST_UPDATE_APPWIDGET, "updateAppWidget", |data| {
        let _ = data.write_int32(id);
        match views {
            Some(views) => {
                let _ = data.write_int32(1);
                let _ = crate::parcelable::write_payload(data, views);
            }
            None => {
                let _ = data.write_int32(0);
            }
        }
    })
}

fn delivery_provider_changed(
    callback: BinderId,
    id: i32,
    info: Option<&Parcelable>,
) -> PendingDelivery {
    host_delivery(callback, HOST_PROVIDER_CHANGED, "providerChanged", |data| {
        let _ = data.write_int32(id);
        match info {
            Some(info) => {
                let _ = data.write_int32(1);
                let _ = crate::parcelable::write_payload(data, info);
            }
            None => {
                let _ = data.write_int32(0);
            }
        }
    })
}

fn delivery_view_data_changed(callback: BinderId, id: i32, view_id: i32) -> PendingDelivery {
    host_delivery(callback, HOST_VIEW_DATA_CHANGED, "viewDataChanged", |data| {
        let _ = data.write_int32(id);
        let _ = data.write_int32(view_id);
    })
}

fn delivery_removed(callback: BinderId, id: i32) -> PendingDelivery {
    host_delivery(callback, HOST_APPWIDGET_REMOVED, "appWidgetRemoved", |data| {
        let _ = data.write_int32(id);
    })
}

fn pending_host_update_views(id: i32, views: &Parcelable) -> Parcelable {
    Parcelable::ordered(
        PENDING_HOST_UPDATE_CLASS,
        vec![
            WireValue::Int(id),
            WireValue::Int(0),
            WireValue::Parcelable(views.clone()),
        ],
    )
}

fn pending_host_update_provider_changed(id: i32, info: &Parcelable) -> Parcelable {
    Parcelable::ordered(
        PENDING_HOST_UPDATE_CLASS,
        vec![
            WireValue::Int(id),
            WireValue::Int(1),
            WireValue::Parcelable(info.clone()),
        ],
    )
}

fn provider_component_json(provider: &ProviderRef) -> Json {
    provider.to_json()
}

fn remote_views_fields(views: &Parcelable) -> Option<&[WireValue]> {
    if views.class() == Some(REMOTE_VIEWS_CLASS) {
        views.fields()
    } else {
        None
    }
}

fn action_fields(action: &WireValue) -> Option<&[WireValue]> {
    action.as_parcelable()?.fields()
}

fn char_sequence_text(value: &WireValue) -> Option<String> {
    match value {
        WireValue::Str(Some(text)) | WireValue::Str8(Some(text)) => Some(text.clone()),
        _ => None,
    }
}

fn collect_view_actions(
    views: &Parcelable,
    texts: &mut Vec<Json>,
    clicks: &mut Vec<Json>,
    collections: &mut Vec<Json>,
    depth: usize,
) {
    if depth > 8 {
        return;
    }
    let Some(fields) = remote_views_fields(views) else {
        return;
    };
    let Some(actions) = fields.get(6).and_then(|value| match value {
        WireValue::List(Some(actions)) => Some(actions.as_slice()),
        _ => None,
    }) else {
        return;
    };
    for action in actions {
        let Some(afields) = action_fields(action) else {
            continue;
        };
        let Some(tag) = afields.first().and_then(WireValue::as_int) else {
            continue;
        };
        match tag {
            1 | 29 => {
                let view_id = afields.get(1).and_then(WireValue::as_int);
                let binder = afields
                    .get(2)
                    .and_then(WireValue::as_parcelable)
                    .and_then(Parcelable::fields)
                    .and_then(|rfields| rfields.first())
                    .and_then(WireValue::as_binder);
                clicks.push(json!({
                    "view_id": view_id,
                    "pending_intent": binder.map(|binder| binder.0),
                    "clickable": binder.is_some(),
                    "tag": tag,
                }));
            }
            2 => {
                let view_id = afields.get(1).and_then(WireValue::as_int);
                let method = afields.get(2).and_then(WireValue::as_str);
                if method == Some("setText") {
                    let text = afields.get(4).and_then(char_sequence_text);
                    texts.push(json!({
                        "view_id": view_id,
                        "text": text,
                    }));
                }
            }
            4 => {
                if let Some(child) = afields.get(4).and_then(WireValue::as_parcelable) {
                    collect_view_actions(child, texts, clicks, collections, depth + 1);
                }
            }
            31 => {
                let view_id = afields.get(1).and_then(WireValue::as_int);
                let items = afields
                    .get(6)
                    .and_then(|value| match value {
                        WireValue::List(Some(items)) => Some(items.as_slice()),
                        _ => None,
                    })
                    .map_or(0, <[WireValue]>::len);
                collections.push(json!({
                    "view_id": view_id,
                    "child_count": items,
                }));
                if let Some(WireValue::List(Some(children))) = afields.get(6) {
                    for child in children {
                        if let Some(child) = child.as_parcelable() {
                            collect_view_actions(child, texts, clicks, collections, depth + 1);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn views_summary(views: Option<&Parcelable>) -> Json {
    let Some(views) = views else {
        return Json::Null;
    };
    let Some(fields) = remote_views_fields(views) else {
        return Json::Null;
    };
    let mut texts = Vec::new();
    let mut clicks = Vec::new();
    let mut collections = Vec::new();
    collect_view_actions(views, &mut texts, &mut clicks, &mut collections, 0);
    let action_count = fields
        .get(6)
        .and_then(|value| match value {
            WireValue::List(Some(actions)) => Some(actions.len()),
            _ => None,
        })
        .unwrap_or(0);
    json!({
        "layout_id": fields.get(3).and_then(WireValue::as_int),
        "view_id": fields.get(4).and_then(WireValue::as_int),
        "light_layout_id": fields.get(5).and_then(WireValue::as_int),
        "action_count": action_count,
        "texts": texts,
        "clicks": clicks,
        "collections": collections,
    })
}

#[allow(dead_code)]
fn remote_views_mut(views: &mut Parcelable) -> Option<&mut Vec<WireValue>> {
    match views {
        Parcelable::Ordered { class, values } if class == REMOTE_VIEWS_CLASS => Some(values),
        _ => None,
    }
}

#[allow(dead_code)]
fn remote_views_tree(views: &Parcelable, depth: usize) -> Json {
    if depth > 6 {
        return Json::Null;
    }
    let Some(fields) = remote_views_fields(views) else {
        return Json::Null;
    };
    let mut texts = Vec::new();
    let mut clicks = Vec::new();
    let mut collections = Vec::new();
    collect_view_actions(views, &mut texts, &mut clicks, &mut collections, depth);
    json!({
        "layout_id": fields.get(3).and_then(WireValue::as_int),
        "view_id": fields.get(4).and_then(WireValue::as_int),
        "texts": texts,
        "clicks": clicks,
        "collections": collections,
    })
}

struct WidgetService {
    state: Arc<Mutex<WidgetState>>,
    pms: Option<Arc<Mutex<PmsState>>>,
    fire: Option<FireSender>,
}

impl ServiceObject for WidgetService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        args: &[WireValue],
    ) -> Result<CallResult> {
        if interface != DESCRIPTOR {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let string = |index: usize| -> String {
            args.get(index)
                .and_then(WireValue::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let optional_string = |index: usize| -> Option<String> {
            args.get(index).and_then(WireValue::as_str).map(str::to_string)
        };
        let int =
            |index: usize| -> i32 { args.get(index).and_then(WireValue::as_int).unwrap_or(0) };
        let bool_arg =
            |index: usize| -> bool { args.get(index).and_then(WireValue::as_bool).unwrap_or(false) };
        let int_array = |index: usize| -> Option<Vec<i32>> {
            match args.get(index) {
                Some(WireValue::IntArray(Some(ids))) => Some(ids.clone()),
                _ => None,
            }
        };
        let mut deliveries: Vec<PendingDelivery> = Vec::new();
        let mut fire_sender: Option<BinderId> = None;
        let reply: Vec<WireValue> = match method.name.as_str() {
            "startListening" => {
                let callback = args.first().and_then(WireValue::as_binder).ok_or_else(|| {
                    ServiceError::BadRequest {
                        interface: DESCRIPTOR.into(),
                        method: method.name.clone(),
                        detail: "startListening needs an IAppWidgetHost binder".into(),
                    }
                })?;
                let package = string(1);
                let host_id = int(2);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.set_host_callback(&package, host_id, callback);
                let widgets: Vec<WidgetRecord> = state
                    .widgets
                    .values()
                    .filter(|widget| widget.host_package == package && widget.host_id == host_id)
                    .cloned()
                    .collect();
                drop(state);
                let mut updates = Vec::new();
                for widget in widgets {
                    if widget.provider_component.is_none() {
                        continue;
                    }
                    if let Some(info) = widget.provider_info.as_ref() {
                        updates.push(WireValue::Parcelable(pending_host_update_provider_changed(
                            widget.id, info,
                        )));
                    }
                    if let Some(views) = widget.views.as_ref() {
                        updates.push(WireValue::Parcelable(pending_host_update_views(
                            widget.id, views,
                        )));
                    }
                }
                vec![WireValue::TypedObject(parceled_list_of(updates))]
            }
            "stopListening" => {
                let package = string(0);
                let host_id = int(1);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.release_host_callback(&package, host_id);
                Vec::new()
            }
            "allocateAppWidgetId" => {
                let package = string(0);
                let host_id = int(1);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let id = if state.host(&package, host_id).is_some() {
                    state.allocate_for_host(&package, host_id)
                } else {
                    -1
                };
                vec![WireValue::Int(id)]
            }
            "deleteAppWidgetId" => {
                let package = string(0);
                let id = int(1);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let allowed = state
                    .widgets
                    .get(&id)
                    .is_some_and(|widget| widget.host_package == package);
                if allowed {
                    state.remove_widget(id);
                }
                Vec::new()
            }
            "deleteHost" => {
                let package = string(0);
                let host_id = int(1);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let ids = state.widget_ids_for_host(&package, host_id);
                for id in ids {
                    state.remove_widget(id);
                }
                state.release_host_callback(&package, host_id);
                Vec::new()
            }
            "deleteAllHosts" => {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let ids: Vec<i32> = state.widgets.keys().copied().collect();
                for id in ids {
                    state.remove_widget(id);
                }
                let callbacks: Vec<BinderId> = state
                    .hosts
                    .iter()
                    .filter_map(|host| host.callback)
                    .collect();
                state.hosts.clear();
                state.pending_released.extend(callbacks);
                Vec::new()
            }
            "getAppWidgetViews" => {
                let package = string(0);
                let id = int(1);
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let views = state.widgets.get(&id).and_then(|widget| {
                    let package_ok = widget.host_package == package
                        || widget.provider_package.as_deref() == Some(package.as_str())
                        || package.is_empty()
                        || package == "android";
                    package_ok.then(|| widget.views.clone()).flatten()
                });
                vec![WireValue::TypedObject(match views {
                    Some(views) => views,
                    None => Parcelable::Null,
                })]
            }
            "getAppWidgetIdsForHost" => {
                let package = string(0);
                let host_id = int(1);
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                vec![WireValue::IntArray(Some(
                    state.widget_ids_for_host(&package, host_id),
                ))]
            }
            "setAppWidgetHidden" => {
                let package = string(0);
                let id = int(1);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(widget) = state.widgets.get_mut(&id) {
                    if widget.host_package == package
                        || widget.provider_package.as_deref() == Some(package.as_str())
                    {
                        widget.hidden = true;
                    }
                }
                Vec::new()
            }
            "createAppWidgetConfigIntentSender" => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                });
            }
            "updateAppWidgetIds" | "partiallyUpdateAppWidgetIds" => {
                let package = string(0);
                let ids = int_array(1).unwrap_or_default();
                let views = match args.get(2) {
                    Some(value) => views_from_value(value)?,
                    None => None,
                };
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for id in ids {
                    let host_key = {
                        let Some(widget) = state.widgets.get_mut(&id) else {
                            continue;
                        };
                        if widget.provider_package.as_deref() != Some(package.as_str()) {
                            continue;
                        }
                        widget.views = views.clone();
                        (widget.host_package.clone(), widget.host_id)
                    };
                    if let Some(callback) = state
                        .host(&host_key.0, host_key.1)
                        .and_then(|host| host.callback)
                    {
                        deliveries.push(delivery_update_app_widget(callback, id, views.as_ref()));
                    }
                }
                Vec::new()
            }
            "updateAppWidgetOptions" => {
                let package = string(0);
                let id = int(1);
                let options = args
                    .get(2)
                    .and_then(bundle_from_value)
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: DESCRIPTOR.into(),
                        method: method.name.clone(),
                        detail: "updateAppWidgetOptions arg 2 is a Bundle".into(),
                    })?;
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let provider = state.widgets.get_mut(&id).and_then(|widget| {
                    let allowed = widget.host_package == package
                        || widget.provider_package.as_deref() == Some(package.as_str());
                    if !allowed {
                        return None;
                    }
                    for (key, value) in &options.entries {
                        widget.options.put(key.clone(), value.clone());
                    }
                    widget
                        .provider_package
                        .clone()
                        .zip(widget.provider_component.clone())
                        .map(|(pkg, class)| (pkg, class, widget.options.clone()))
                });
                if let Some((package, component, merged)) = provider {
                    state.queue_provider_broadcast(
                        &package,
                        &component,
                        ACTION_APPWIDGET_OPTIONS_CHANGED,
                        &[id],
                        Some(id),
                        Some(&merged),
                    );
                }
                Vec::new()
            }
            "getAppWidgetOptions" => {
                let package = string(0);
                let id = int(1);
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let options = state
                    .widgets
                    .get(&id)
                    .filter(|widget| {
                        widget.host_package == package
                            || widget.provider_package.as_deref() == Some(package.as_str())
                            || package.is_empty()
                            || package == "android"
                    })
                    .map(|widget| widget.options.clone())
                    .unwrap_or_default();
                vec![WireValue::TypedObject(options.parcelable())]
            }
            "updateAppWidgetProvider" => {
                let (package, component) = args
                    .first()
                    .and_then(component_from_value)
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: DESCRIPTOR.into(),
                        method: method.name.clone(),
                        detail: "updateAppWidgetProvider arg 0 is a ComponentName".into(),
                    })?;
                let views = match args.get(1) {
                    Some(value) => views_from_value(value)?,
                    None => None,
                };
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let ids = state.widget_ids_for_provider(&package, &component);
                for id in ids {
                    let host_key = if let Some(widget) = state.widgets.get_mut(&id) {
                        widget.views = views.clone();
                        (widget.host_package.clone(), widget.host_id)
                    } else {
                        continue;
                    };
                    if let Some(callback) = state
                        .host(&host_key.0, host_key.1)
                        .and_then(|host| host.callback)
                    {
                        deliveries.push(delivery_update_app_widget(callback, id, views.as_ref()));
                    }
                }
                Vec::new()
            }
            "updateAppWidgetProviderInfo" => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                });
            }
            "notifyAppWidgetViewDataChanged" => {
                let package = string(0);
                let ids = int_array(1).unwrap_or_default();
                let view_id = int(2);
                if ids.is_empty() {
                    Vec::new()
                } else {
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for id in ids {
                        let Some(widget) = state.widgets.get(&id) else {
                            continue;
                        };
                        if widget.provider_package.as_deref() != Some(package.as_str()) {
                            continue;
                        }
                        if let Some(callback) = state.callback_for(widget) {
                            deliveries.push(delivery_view_data_changed(callback, id, view_id));
                        }
                    }
                    Vec::new()
                }
            }
            "getInstalledProvidersForProfile" => {
                let category_filter = int(0);
                let profile_id = int(1);
                let package_filter = optional_string(2);
                if profile_id != 0 {
                    vec![WireValue::TypedObject(Parcelable::Null)]
                } else {
                    let providers = installed_providers(
                        &self.pms,
                        category_filter,
                        profile_id,
                        package_filter.as_deref(),
                    );
                    let items = providers
                        .into_iter()
                        .map(|provider| WireValue::Parcelable(provider.info))
                        .collect();
                    vec![WireValue::TypedObject(parceled_list_of(items))]
                }
            }
            "getAppWidgetInfo" => {
                let package = string(0);
                let id = int(1);
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let info = state
                    .widgets
                    .get(&id)
                    .filter(|widget| {
                        widget.host_package == package
                            || widget.provider_package.as_deref() == Some(package.as_str())
                            || package.is_empty()
                            || package == "android"
                    })
                    .and_then(|widget| widget.provider_info.clone());
                vec![WireValue::TypedObject(match info {
                    Some(info) => info,
                    None => Parcelable::Null,
                })]
            }
            "hasBindAppWidgetPermission" => {
                let package = string(0);
                let user_id = int(1);
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                vec![WireValue::Bool(
                    state
                        .bind_permissions
                        .get(&(package, user_id))
                        .copied()
                        .unwrap_or(false),
                )]
            }
            "setBindAppWidgetPermission" => {
                let package = string(0);
                let user_id = int(1);
                let permission = bool_arg(2);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state
                    .bind_permissions
                    .insert((package, user_id), permission);
                Vec::new()
            }
            "bindAppWidgetId" => {
                let package = string(0);
                let id = int(1);
                let provider_profile = int(2);
                let component = args.get(3).and_then(component_from_value);
                let supplied = args.get(4).and_then(bundle_from_value);
                let bound = if provider_profile != 0 {
                    false
                } else if let Some((provider_package, provider_component)) = component {
                    let provider = find_provider_component(
                        &self.pms,
                        &provider_package,
                        &provider_component,
                    );
                    match provider {
                        Some(provider) => {
                            let mut state = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            state.bind_to_provider(
                                id,
                                &package,
                                &provider,
                                supplied.as_ref(),
                                None,
                                None,
                            )
                        }
                        None => false,
                    }
                } else {
                    false
                };
                vec![WireValue::Bool(bound)]
            }
            "bindRemoteViewsService" => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                });
            }
            "notifyProviderInheritance" => Vec::new(),
            "getAppWidgetIds" => {
                let component = args.first().and_then(component_from_value);
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let ids = component
                    .map(|(package, class)| state.widget_ids_for_provider(&package, &class))
                    .unwrap_or_default();
                vec![WireValue::IntArray(Some(ids))]
            }
            "isBoundWidgetPackage" => {
                let package = string(0);
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let bound = state
                    .widgets
                    .values()
                    .any(|widget| widget.provider_package.as_deref() == Some(package.as_str()));
                vec![WireValue::Bool(bound)]
            }
            "requestPinAppWidget" => {
                let provider_component = args.get(1).and_then(component_from_value);
                let supplied = args.get(2).and_then(bundle_from_value);
                let callback_sender = args
                    .get(3)
                    .and_then(WireValue::as_parcelable)
                    .filter(|parcelable| parcelable.class() == Some(INTENT_SENDER_CLASS))
                    .and_then(Parcelable::fields)
                    .and_then(|fields| fields.first())
                    .and_then(WireValue::as_binder);
                let pinned = if let Some((package, component)) = provider_component {
                    let provider = find_provider_component(&self.pms, &package, &component);
                    match provider {
                        Some(provider) => {
                            let mut state = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let host = state
                                .hosts
                                .iter()
                                .find(|host| {
                                    host.callback.is_some()
                                        && (host.package == LAUNCHER_PACKAGE
                                            || host.host_id == LAUNCHER_HOST_ID)
                                })
                                .cloned();
                            if let Some(host) = host {
                                let id = state.allocate_for_host(&host.package, host.host_id);
                                let ok = state.bind_to_provider(
                                    id,
                                    &host.package,
                                    &provider,
                                    supplied.as_ref(),
                                    None,
                                    None,
                                );
                                if ok {
                                    if let Some(callback) = state
                                        .host(&host.package, host.host_id)
                                        .and_then(|host| host.callback)
                                    {
                                        deliveries.push(delivery_provider_changed(
                                            callback,
                                            id,
                                            Some(&provider.info),
                                        ));
                                        if let Some(widget) = state.widgets.get(&id) {
                                            deliveries.push(delivery_update_app_widget(
                                                callback,
                                                id,
                                                widget.views.as_ref(),
                                            ));
                                        }
                                    }
                                    if let Some(sender) = callback_sender {
                                        fire_sender = Some(sender);
                                    }
                                }
                                ok
                            } else {
                                false
                            }
                        }
                        None => false,
                    }
                } else {
                    false
                };
                vec![WireValue::Bool(pinned)]
            }
            "isRequestPinAppWidgetSupported" => {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let supported = state.hosts.iter().any(|host| host.callback.is_some());
                vec![WireValue::Bool(supported)]
            }
            "noteAppWidgetTapped" => {
                let package = string(0);
                let id = int(1);
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.taps.push(json!({
                    "kind": "noteAppWidgetTapped",
                    "package": package,
                    "id": id,
                }));
                Vec::new()
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                });
            }
        };
        if let (Some(sender), Some(fire)) = (fire_sender, self.fire.as_ref()) {
            let _ = fire(sender.0, 0, None);
        }
        Ok(CallResult { reply, deliveries })
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.pending_broadcasts)
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.pending_retained)
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.pending_released)
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut released: Vec<BinderId> = state
            .hosts
            .iter_mut()
            .filter_map(|host| host.callback.take())
            .collect();
        released.extend(std::mem::take(&mut state.pending_released));
        released
    }
}

fn check_control_args(op: &str, args: &Json, allowed: &[&str]) -> Result<()> {
    match args {
        Json::Null => Ok(()),
        Json::Object(map) => {
            for key in map.keys() {
                if !allowed.contains(&key.as_str()) {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "{op}: unknown argument {key:?}; accepted: {}",
                            allowed.join(", ")
                        ),
                    });
                }
            }
            Ok(())
        }
        other => Err(ServiceError::ModuleRejected {
            module: MODULE_ID,
            detail: format!("{op}: args must be a JSON object, got {other}"),
        }),
    }
}

fn arg_int(args: &Json, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(Json::as_i64)
        .and_then(|value| i32::try_from(value).ok())
}

fn require_arg_int(op: &str, args: &Json, key: &str) -> Result<i32> {
    arg_int(args, key).ok_or_else(|| ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: format!("{op} needs an integer `{key}`"),
    })
}

fn widget_views_for_tap(
    views: &Parcelable,
    view_id: Option<i32>,
    selector_text: Option<&str>,
) -> Result<BinderId> {
    let mut texts = Vec::new();
    let mut clicks = Vec::new();
    let mut collections = Vec::new();
    collect_view_actions(views, &mut texts, &mut clicks, &mut collections, 0);
    let click_binder = |value: &Json| -> Option<BinderId> {
        value
            .get("pending_intent")
            .and_then(Json::as_u64)
            .map(BinderId)
    };
    if let Some(view_id) = view_id {
        if let Some(click) = clicks
            .iter()
            .find(|click| click.get("view_id").and_then(Json::as_i64) == Some(i64::from(view_id)))
        {
            if let Some(binder) = click_binder(click) {
                return Ok(binder);
            }
        }
    }
    if let Some(text) = selector_text {
        let matching_ids: Vec<i32> = texts
            .iter()
            .filter(|text_entry| {
                text_entry
                    .get("text")
                    .and_then(Json::as_str)
                    .is_some_and(|value| value.contains(text))
            })
            .filter_map(|text_entry| {
                text_entry
                    .get("view_id")
                    .and_then(Json::as_i64)
                    .and_then(|id| i32::try_from(id).ok())
            })
            .collect();
        if let Some(click) = clicks.iter().find(|click| {
            click
                .get("view_id")
                .and_then(Json::as_i64)
                .is_some_and(|id| matching_ids.iter().any(|wanted| i64::from(*wanted) == id))
        }) {
            if let Some(binder) = click_binder(click) {
                return Ok(binder);
            }
        }
    }
    let with_intent: Vec<&Json> = clicks
        .iter()
        .filter(|click| click_binder(click).is_some())
        .collect();
    if view_id.is_none() && selector_text.is_none() && with_intent.len() == 1 {
        if let Some(binder) = click_binder(with_intent[0]) {
            return Ok(binder);
        }
    }
    Err(ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: format!(
            "no RemoteViews click PendingIntent matches viewId={view_id:?} text={selector_text:?}; actions={clicks:?} texts={texts:?}"
        ),
    })
}

#[allow(dead_code)]
fn strip_action_click(views: &mut Parcelable) {
    let Some(fields) = remote_views_mut(views) else {
        return;
    };
    if let Some(WireValue::List(Some(actions))) = fields.get_mut(6) {
        actions.retain(|action| {
            let Some(afields) = action.as_parcelable().and_then(Parcelable::fields) else {
                return true;
            };
            !matches!(afields.first().and_then(WireValue::as_int), Some(1 | 29))
        });
    }
}

pub struct WidgetsModule {
    profile: Profile,
    state: Option<Arc<Mutex<WidgetState>>>,
    pms: Option<Arc<Mutex<PmsState>>>,
    atms: Option<Arc<Mutex<crate::atms::AtmsState>>>,
    fire: Option<FireSender>,
    apk: Option<PathBuf>,
}

impl WidgetsModule {
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            state: None,
            pms: None,
            atms: None,
            fire: None,
            apk: None,
        }
    }

    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }

    fn flush_broadcasts(
        host: &mut ServiceHost,
        state: &Arc<Mutex<WidgetState>>,
    ) -> Result<usize> {
        let broadcasts = {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut state.pending_broadcasts)
        };
        let mut matched = 0usize;
        for intent in broadcasts {
            matched += host.broadcast_intent(&intent)? as usize;
        }
        Ok(matched)
    }

    fn open_host(&mut self, host: &mut ServiceHost) -> Result<Json> {
        let Some(atms) = host.atms() else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "no activity manager is published on this host, so the launcher widget host cannot be started".into(),
            });
        };
        let mut intent = IntentFacts::default();
        intent.component = Some((
            LAUNCHER_PACKAGE.to_string(),
            LAUNCHER_HOST_ACTIVITY.to_string(),
        ));
        intent.package = Some(LAUNCHER_PACKAGE.to_string());
        intent.flags = FLAG_ACTIVITY_NEW_TASK;
        let start_result = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ams
            .start_activity_from_host(&intent, FLAG_ACTIVITY_NEW_TASK, 0, -1)?;
        Ok(json!({
            "component": format!("{LAUNCHER_PACKAGE}/{LAUNCHER_HOST_ACTIVITY}"),
            "start_result": start_result,
        }))
    }
}

impl Default for WidgetsModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for WidgetsModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if !manifest_ref().supports(profile) {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("profile {profile} is not supported; use `real` or `off`"),
            });
        }
        if let Json::Object(map) = config.to_json() {
            for key in map.keys() {
                if key != "apk" {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "config key {key:?} is not implemented; accepted: apk"
                        ),
                    });
                }
            }
        }
        let state = Arc::new(Mutex::new(WidgetState::default()));
        let pms = host.pms_state();
        let atms = host.atms();
        let fire = host.pending_intent_fire();
        let service_state = Arc::clone(&state);
        let service_pms = pms.clone();
        let service_fire = fire.clone();
        host.register(SERVICE_NAME, DESCRIPTOR, move |_wiring| {
            Box::new(WidgetService {
                state: Arc::clone(&service_state),
                pms: service_pms.clone(),
                fire: service_fire.clone(),
            }) as Box<dyn ServiceObject>
        });
        self.state = Some(state);
        self.pms = pms;
        self.atms = atms;
        self.fire = fire;
        self.apk = Some(crate::modules::launcher::launcher_apk(config));
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        self.state = None;
        self.pms = None;
        self.atms = None;
        self.fire = None;
        self.apk = None;
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &Json) -> Result<Json> {
        let Some(state) = self.state.as_ref().map(Arc::clone) else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("module is off, so {op:?} was not applied"),
            });
        };
        match op {
            "state" | "list" => {
                check_control_args(op, args, &[])?;
                let state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Ok(state.to_json(&self.pms))
            }
            "providers" => {
                check_control_args(op, args, &[])?;
                let providers: Vec<Json> = installed_providers(&self.pms, 0, 0, None)
                    .iter()
                    .map(ProviderRef::to_json)
                    .collect();
                Ok(json!({ "providers": providers }))
            }
            "open" => {
                check_control_args(op, args, &[])?;
                self.open_host(host)
            }
            "add" => {
                check_control_args(op, args, &["provider", "width", "height"])?;
                let query = args
                    .get("provider")
                    .and_then(Json::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "add needs a non-empty string `provider` (package/class, package, or class)"
                            .into(),
                    })?;
                let width = match args.get("width") {
                    Some(_) => Some(require_arg_int(op, args, "width")?),
                    None => None,
                };
                let height = match args.get("height") {
                    Some(_) => Some(require_arg_int(op, args, "height")?),
                    None => None,
                };
                if width.is_some_and(|value| value <= 0)
                    || height.is_some_and(|value| value <= 0)
                {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "add: width and height must be positive integers".into(),
                    });
                }
                let provider = resolve_provider_query(&self.pms, query)?;
                let id = {
                    let mut state = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.ensure_host(LAUNCHER_PACKAGE, LAUNCHER_HOST_ID);
                    let id = state.allocate_for_host(LAUNCHER_PACKAGE, LAUNCHER_HOST_ID);
                    if !state.bind_to_provider(
                        id,
                        LAUNCHER_PACKAGE,
                        &provider,
                        None,
                        width,
                        height,
                    ) {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("add: widget {id} could not be bound to {}", provider.full_name()),
                        });
                    }
                    id
                };
                let broadcasts = Self::flush_broadcasts(host, &state)?;
                let host_start = if self.atms.is_some() {
                    match self.open_host(host) {
                        Ok(started) => started,
                        Err(error) => {
                            let widget_state = state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let widget = widget_state
                                .widgets
                                .get(&id)
                                .map(|w| widget_state.widget_json(w));
                            return Ok(json!({
                                "id": id,
                                "provider": provider_component_json(&provider),
                                "widget": widget,
                                "broadcasts": broadcasts,
                                "host_start": {"error": error.to_string()},
                            }));
                        }
                    }
                } else {
                    Json::Null
                };
                let widget_state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let widget = widget_state.widgets.get(&id).map(|w| widget_state.widget_json(w));
                Ok(json!({
                    "id": id,
                    "provider": provider_component_json(&provider),
                    "widget": widget,
                    "broadcasts": broadcasts,
                    "host_start": host_start,
                }))
            }
            "resize" => {
                check_control_args(op, args, &["id", "width", "height"])?;
                let id = require_arg_int(op, args, "id")?;
                let width = require_arg_int(op, args, "width")?;
                let height = require_arg_int(op, args, "height")?;
                if width <= 0 || height <= 0 {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "resize: width and height must be positive integers".into(),
                    });
                }
                let mut state_guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(widget) = state_guard.widgets.get_mut(&id) else {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("resize: no widget with id {id}"),
                    });
                };
                let provider = widget
                    .provider_package
                    .clone()
                    .zip(widget.provider_component.clone());
                widget.options.put(OPTION_APPWIDGET_MIN_WIDTH, WireValue::Int(width));
                widget.options.put(OPTION_APPWIDGET_MIN_HEIGHT, WireValue::Int(height));
                widget.options.put(OPTION_APPWIDGET_MAX_WIDTH, WireValue::Int(width));
                widget.options.put(OPTION_APPWIDGET_MAX_HEIGHT, WireValue::Int(height));
                let options = widget.options.clone();
                if let Some((package, component)) = provider {
                    state_guard.queue_provider_broadcast(
                        &package,
                        &component,
                        ACTION_APPWIDGET_OPTIONS_CHANGED,
                        &[id],
                        Some(id),
                        Some(&options),
                    );
                }
                drop(state_guard);
                let broadcasts = Self::flush_broadcasts(host, &state)?;
                Ok(json!({
                    "id": id,
                    "width": width,
                    "height": height,
                    "options": bundle_to_json(&options),
                    "broadcasts": broadcasts,
                }))
            }
            "update" => {
                check_control_args(op, args, &["id"])?;
                let requested = arg_int(args, "id");
                let mut state_guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut by_provider: BTreeMap<(String, String), Vec<i32>> = BTreeMap::new();
                if let Some(id) = requested {
                    let Some(widget) = state_guard.widgets.get(&id) else {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("update: no widget with id {id}"),
                        });
                    };
                    let Some(package) = widget.provider_package.clone() else {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("update: widget {id} is not bound to a provider"),
                        });
                    };
                    let Some(component) = widget.provider_component.clone() else {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("update: widget {id} is not bound to a provider"),
                        });
                    };
                    by_provider.insert((package, component), vec![id]);
                } else {
                    for widget in state_guard.widgets.values() {
                        if let (Some(package), Some(component)) = (
                            widget.provider_package.clone(),
                            widget.provider_component.clone(),
                        ) {
                            by_provider
                                .entry((package, component))
                                .or_default()
                                .push(widget.id);
                        }
                    }
                }
                if by_provider.is_empty() {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "update: no widget is bound to a provider".into(),
                    });
                }
                let mut sent = Vec::new();
                for ((package, component), ids) in &by_provider {
                    state_guard.queue_provider_broadcast(
                        package,
                        component,
                        ACTION_APPWIDGET_UPDATE,
                        ids,
                        None,
                        None,
                    );
                    sent.push(json!({
                        "provider": format!("{package}/{component}"),
                        "ids": ids,
                    }));
                }
                drop(state_guard);
                let broadcasts = Self::flush_broadcasts(host, &state)?;
                Ok(json!({
                    "updated": sent,
                    "broadcasts": broadcasts,
                }))
            }
            "remove" => {
                check_control_args(op, args, &["id"])?;
                let id = require_arg_int(op, args, "id")?;
                let (removed, delivery) = {
                    let mut state_guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let callback = state_guard
                        .widgets
                        .get(&id)
                        .and_then(|widget| state_guard.callback_for(widget));
                    let Some(widget) = state_guard.remove_widget(id) else {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("remove: no widget with id {id}"),
                        });
                    };
                    let delivery = callback.map(|callback| delivery_removed(callback, id));
                    let removed = state_guard.widget_json(&widget);
                    (removed, delivery)
                };
                if let Some(delivery) = delivery {
                    host.queue_delivery(delivery);
                }
                let broadcasts = Self::flush_broadcasts(host, &state)?;
                Ok(json!({
                    "removed": removed,
                    "broadcasts": broadcasts,
                }))
            }
            "tap" => {
                check_control_args(op, args, &["id", "viewId", "text"])?;
                let id = require_arg_int(op, args, "id")?;
                let view_id = arg_int(args, "viewId");
                let text = args.get("text").and_then(Json::as_str);
                let views = {
                    let state_guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(widget) = state_guard.widgets.get(&id) else {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("tap: no widget with id {id}"),
                        });
                    };
                    let Some(views) = widget.views.clone() else {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("tap: widget {id} has no RemoteViews yet"),
                        });
                    };
                    views
                };
                let sender = widget_views_for_tap(&views, view_id, text)?;
                let Some(fire) = self.fire.clone() else {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "no sender delivery is published on this host (no AMS)".into(),
                    });
                };
                let evidence = fire(sender.0, 0, None)?;
                let tapped = json!({
                    "widget_id": id,
                    "view_id": view_id,
                    "text": text,
                    "sender": sender.0,
                    "intent": {
                        "action": evidence.intent.action,
                        "data": evidence.intent.data,
                        "component": evidence.intent.component.as_ref()
                            .map(|(p, c)| format!("{p}/{c}")),
                    },
                    "result": match &evidence.outcome {
                        Ok(status) => json!({"start_result": status}),
                        Err(error) => json!({"error": error}),
                    },
                });
                state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .taps
                    .push(tapped.clone());
                Ok(json!({ "tapped": tapped }))
            }
            "configure" | "pin" => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("{op} is not implemented in this build step"),
            }),
            other => Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "unknown control op {other:?}; this module implements {}",
                    CONTROL_OPS
                        .iter()
                        .map(|op| op.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        if self.profile.is_attached() {
            if let Some(state) = &self.state {
                let state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                report.reason = Some(format!(
                    "real app widget records: {} provider(s), {} widget(s), {} host(s), {} lifecycle broadcast(s)",
                    installed_providers(&self.pms, 0, 0, None).len(),
                    state.widgets.len(),
                    state.hosts.len(),
                    state.lifecycle.len(),
                ));
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_is_valid_and_replaces_appwidget() {
        manifest_ref().validate().expect("valid manifest");
        assert_eq!(manifest_ref().replaces, &[SERVICE_NAME]);
        assert_eq!(manifest_ref().features, &[FEATURE_APP_WIDGETS]);
        assert_eq!(manifest_ref().system_apps, &[LAUNCHER_PACKAGE]);
        assert_eq!(manifest_ref().attach, AttachMode::AtLaunch);
    }

    #[test]
    fn provider_query_accepts_component_and_package_spellings() {
        let provider = ProviderRef {
            package: "com.example.widgets".into(),
            component: "com.example.widgets.WidgetReceiver".into(),
            category: 1,
            info: Parcelable::ordered(
                "android.appwidget.AppWidgetProviderInfo",
                vec![WireValue::Int(0); 24],
            ),
        };
        assert!(provider_query_matches(&provider, "com.example.widgets/WidgetReceiver"));
        assert!(provider_query_matches(&provider, "com.example.widgets/.WidgetReceiver"));
        assert!(provider_query_matches(&provider, "com.example.widgets.WidgetReceiver"));
        assert!(provider_query_matches(&provider, "com.example.widgets"));
        assert!(!provider_query_matches(&provider, "com.example.other"));
    }
}
