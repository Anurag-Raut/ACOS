use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use raydo_aidl::MethodInfo;
use raydo_parcel::{BinderId, Parcel};
use serde_json::{json, Value as Json};

use crate::ams::{BroadcastSender, Extra, IntentFacts};
use crate::atms::AtmsState;
use crate::error::{Result, ServiceError};
use crate::host::{CallResult, FireSender, PendingDelivery, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::parcelable::{
    parceled_list_of, INTENT_SENDER_CLASS, PENDING_HOST_UPDATE_CLASS, REMOTE_VIEWS_CLASS,
};
use crate::pending_intent::{
    FLAG_CANCEL_CURRENT, FLAG_IMMUTABLE, FLAG_ONE_SHOT, TYPE_ACTIVITY,
};
use crate::pms::PmsState;
use crate::value::{Bundle, Parcelable, Value as WireValue};

pub const MODULE_ID: &str = "system.widgets";
pub const SERVICE_NAME: &str = "appwidget";
pub const DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetService";
pub const HOST_DESCRIPTOR: &str = "com.android.internal.appwidget.IAppWidgetHost";
pub const FEATURE_APP_WIDGETS: &str = "android.software.app_widgets";
pub const LAUNCHER_PACKAGE: &str = crate::modules::launcher::LAUNCHER_PACKAGE;
pub const LAUNCHER_HOST_ACTIVITY: &str = "com.raydo.launcher.WidgetHostActivity";
pub const LAUNCHER_HOST_ID: i32 = 0;

pub const ACTION_APPWIDGET_UPDATE: &str = "android.appwidget.action.APPWIDGET_UPDATE";
pub const ACTION_APPWIDGET_ENABLED: &str = "android.appwidget.action.APPWIDGET_ENABLED";
pub const ACTION_APPWIDGET_DISABLED: &str = "android.appwidget.action.APPWIDGET_DISABLED";
pub const ACTION_APPWIDGET_DELETED: &str = "android.appwidget.action.APPWIDGET_DELETED";
pub const ACTION_APPWIDGET_OPTIONS_CHANGED: &str =
    "android.appwidget.action.APPWIDGET_UPDATE_OPTIONS";
pub const ACTION_APPWIDGET_CONFIGURE: &str = "android.appwidget.action.APPWIDGET_CONFIGURE";
pub const PERMISSION_BIND_REMOTEVIEWS: &str = "android.permission.BIND_REMOTEVIEWS";
const TIMER_DESCRIPTOR: &str = "raydo.widgets.timer";
const INTENT_IMMUTABLE_FLAGS: i32 = 0x0000_00c3;
const ACTIVITY_RESULT_OK: i32 = -1;
const CONFIGURE_POLL_INTERVAL: Duration = Duration::from_millis(50);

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

const CONTROL_OPS: [ControlOp; 12] = [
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
        args: "{provider, width?, height?, update_period_ms?} — allocate and bind a widget, start the launcher host and configure activity, send onEnabled/onUpdate",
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
        args: "{provider, width?, height?, update_period_ms?} — pin a widget on a listening launcher host, bind it to the provider and deliver its update",
    },
    ControlOp {
        name: "period",
        args: "{id, update_period_ms} — set the agent-controlled updatePeriodMillis for one widget",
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
struct PendingConfigure {
    token: u64,
    package: String,
    class: String,
    baseline: Vec<u64>,
    adopted: bool,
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
    configured: bool,
    update_period_ms: i64,
}

#[derive(Debug, Clone)]
pub(crate) struct RemoteBindRequest {
    pub(crate) intent: IntentFacts,
    pub(crate) connection: u64,
    pub(crate) flags: i64,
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
    pending_remote_binds: Vec<RemoteBindRequest>,
    pending_configure: BTreeMap<i32, PendingConfigure>,
    configure_poll_at: Option<Instant>,
    pending_host_deliveries: Vec<PendingDelivery>,
    next_periodic: BTreeMap<(String, String), Instant>,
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
                configured: true,
                update_period_ms: 0,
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

    fn queue_bind_broadcasts(&mut self, id: i32, package: &str, component: &str) {
        let ids_after = self.widget_ids_for_provider(package, component);
        if ids_after.len() == 1 {
            self.queue_provider_broadcast(
                package,
                component,
                ACTION_APPWIDGET_ENABLED,
                &[],
                None,
                None,
            );
        }
        self.queue_provider_broadcast(
            package,
            component,
            ACTION_APPWIDGET_UPDATE,
            &[id],
            Some(id),
            None,
        );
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
        let configured = configure_component(&info).is_none();
        let update_period_ms = i64::from(info_int(&info, 9, 0));
        if let Some(widget) = self.widgets.get_mut(&id) {
            widget.provider_package = Some(package.clone());
            widget.provider_component = Some(component.clone());
            widget.provider_info = Some(info);
            widget.options = options;
            widget.configured = configured;
            widget.update_period_ms = update_period_ms;
        }
        self.queue_bind_broadcasts(id, &package, &component);
        self.reschedule_periodic(Instant::now());
        true
    }

    fn complete_configure(&mut self, id: i32) -> Option<(String, String)> {
        self.pending_configure.remove(&id);
        let widget = self.widgets.get_mut(&id)?;
        let package = widget.provider_package.clone()?;
        let component = widget.provider_component.clone()?;
        widget.configured = true;
        self.reschedule_periodic(Instant::now());
        Some((package, component))
    }

    fn set_update_period(&mut self, id: i32, update_period_ms: i64) -> bool {
        let Some(widget) = self.widgets.get_mut(&id) else {
            return false;
        };
        if widget.provider_component.is_none() {
            return false;
        }
        widget.update_period_ms = update_period_ms;
        self.reschedule_periodic(Instant::now());
        true
    }

    fn reschedule_periodic(&mut self, now: Instant) {
        let mut next = BTreeMap::new();
        for widget in self.widgets.values() {
            if !widget.configured || widget.update_period_ms <= 0 {
                continue;
            }
            let (Some(package), Some(component)) = (
                widget.provider_package.as_ref(),
                widget.provider_component.as_ref(),
            ) else {
                continue;
            };
            let deadline =
                now + Duration::from_millis(u64::try_from(widget.update_period_ms).unwrap_or(0));
            next.entry((package.clone(), component.clone()))
                .and_modify(|existing: &mut Instant| {
                    if deadline < *existing {
                        *existing = deadline;
                    }
                })
                .or_insert(deadline);
        }
        self.next_periodic = next;
    }

    fn advance_periodic(&mut self, now: Instant) {
        let due: Vec<(String, String)> = self
            .next_periodic
            .iter()
            .filter(|(_, deadline)| **deadline <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for (package, component) in due {
            let mut ids = Vec::new();
            let mut min_period = i64::MAX;
            for widget in self.widgets.values() {
                if widget.configured
                    && widget.update_period_ms > 0
                    && widget.provider_package.as_deref() == Some(package.as_str())
                    && widget.provider_component.as_deref() == Some(component.as_str())
                {
                    ids.push(widget.id);
                    min_period = min_period.min(widget.update_period_ms);
                }
            }
            if ids.is_empty() || min_period <= 0 || min_period == i64::MAX {
                self.next_periodic.remove(&(package, component));
                continue;
            }
            self.queue_provider_broadcast(
                &package,
                &component,
                ACTION_APPWIDGET_UPDATE,
                &ids,
                None,
                None,
            );
            let deadline =
                now + Duration::from_millis(u64::try_from(min_period).unwrap_or(1));
            self.next_periodic
                .insert((package, component), deadline);
        }
    }

    fn remove_widget(&mut self, id: i32) -> Option<WidgetRecord> {
        self.pending_configure.remove(&id);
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
        self.reschedule_periodic(Instant::now());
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
            "configured": widget.configured,
            "update_period_ms": widget.update_period_ms,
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

fn full_component(class: &str, package: &str) -> String {
    if class.starts_with('.') {
        format!("{package}{class}")
    } else {
        class.to_string()
    }
}

fn configure_component(info: &Parcelable) -> Option<(String, String)> {
    let (package, class) = component_from_value(info.field(12)?)?;
    if package.is_empty() || class.is_empty() {
        return None;
    }
    let class = full_component(&class, &package);
    Some((package, class))
}

fn service_declared(pms: &Option<Arc<Mutex<PmsState>>>, package: &str, class: &str) -> bool {
    let Some(pms) = pms else {
        return false;
    };
    let state = pms
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !state.is_component_enabled(package, class) {
        return false;
    }
    state.packages.iter().any(|record| {
        record.services.iter().any(|service| {
            service.package_name == package
                && service.name == class
                && service.enabled
                && service.permission == PERMISSION_BIND_REMOTEVIEWS
        })
    })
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
            10 => {
                let view_id = afields.get(1).and_then(WireValue::as_int);
                let adapter = afields
                    .get(2)
                    .and_then(WireValue::as_parcelable)
                    .map(IntentFacts::from_parcelable);
                collections.push(json!({
                    "kind": "adapter_intent",
                    "view_id": view_id,
                    "intent_action": adapter.as_ref().and_then(|intent| intent.action.clone()),
                    "intent_component": adapter
                        .as_ref()
                        .and_then(|intent| intent.component.as_ref())
                        .map(|(package, class)| format!("{package}/{class}")),
                }));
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
                    "kind": "collection_items",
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

/// Read the result of each open configure activity: `RESULT_OK` configures its
/// widget, and a cancel or the death of the activity's process deletes it.
fn reconcile_pending_configure(
    state: &Arc<Mutex<WidgetState>>,
    atms: &Option<Arc<Mutex<AtmsState>>>,
) {
    let pending: Vec<(i32, PendingConfigure)> = {
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .pending_configure
            .iter()
            .map(|(id, pending)| (*id, pending.clone()))
            .collect()
    };
    if pending.is_empty() {
        return;
    }
    let Some(atms) = atms else {
        return;
    };
    let mut held: std::collections::BTreeSet<u64> =
        pending.iter().map(|(_, pending)| pending.token).collect();
    let observations: Vec<(i32, u64, bool, Option<bool>)> = {
        let atms = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pending
            .into_iter()
            .map(|(id, pending)| {
                let known = pending.adopted
                    || atms.activities.iter().any(|a| a.token == pending.token)
                    || atms.ams.activities.iter().any(|a| a.token == pending.token);
                let token = if known {
                    pending.token
                } else {
                    atms.ams
                        .activities
                        .iter()
                        .find(|a| {
                            a.package == pending.package
                                && a.class == pending.class
                                && !pending.baseline.contains(&a.token)
                                && !held.contains(&a.token)
                        })
                        .map(|a| a.token)
                        .unwrap_or(pending.token)
                };
                held.insert(token);
                let result = match atms.activities.iter().find(|a| a.token == token) {
                    Some(activity) => activity
                        .finished
                        .then_some(activity.result_code == ACTIVITY_RESULT_OK),
                    None => pending.adopted.then_some(false),
                };
                let adopted = atms.activities.iter().any(|a| a.token == token);
                (id, token, adopted, result)
            })
            .collect()
    };
    let mut state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for (id, token, adopted, result) in observations {
        if let Some(pending) = state.pending_configure.get_mut(&id) {
            pending.token = token;
            pending.adopted |= adopted;
        }
        let Some(ok) = result else {
            continue;
        };
        if !state.pending_configure.contains_key(&id) {
            continue;
        }
        state.pending_configure.remove(&id);
        for other in state.pending_configure.values_mut() {
            other.baseline.push(token);
        }
        if ok {
            state.complete_configure(id);
        } else {
            let callback = state
                .widgets
                .get(&id)
                .and_then(|widget| state.callback_for(widget));
            if state.remove_widget(id).is_some() {
                if let Some(callback) = callback {
                    state.pending_host_deliveries.push(delivery_removed(callback, id));
                }
            }
        }
    }
}

struct WidgetTimerNode {
    state: Arc<Mutex<WidgetState>>,
    atms: Option<Arc<Mutex<AtmsState>>>,
}

impl ServiceObject for WidgetTimerNode {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[WireValue],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn next_delivery_deadline(&self) -> Option<Instant> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let periodic = state.next_periodic.values().min().copied();
        let configure = if state.pending_configure.is_empty() {
            None
        } else {
            state.configure_poll_at
        };
        match (periodic, configure) {
            (Some(periodic), Some(configure)) => Some(periodic.min(configure)),
            (periodic, configure) => periodic.or(configure),
        }
    }

    fn advance_timed(&mut self, now: Instant) {
        reconcile_pending_configure(&self.state, &self.atms);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.configure_poll_at = (!state.pending_configure.is_empty())
            .then_some(now + CONFIGURE_POLL_INTERVAL);
        state.advance_periodic(now);
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.pending_host_deliveries)
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.pending_broadcasts)
    }
}

pub(crate) struct WidgetService {
    state: Arc<Mutex<WidgetState>>,
    pms: Option<Arc<Mutex<PmsState>>>,
    atms: Option<Arc<Mutex<AtmsState>>>,
    fire: Option<FireSender>,
}

impl WidgetService {
    pub(crate) fn take_remote_bind_requests(&mut self) -> Vec<RemoteBindRequest> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut state.pending_remote_binds)
    }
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
        let mut fire_sender: Option<(BinderId, Option<IntentFacts>)> = None;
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
                let package = string(0);
                let id = int(1);
                let intent_flags = int(2);
                let configure = {
                    let state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(widget) = state.widgets.get(&id) else {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Bad widget id {id}"),
                        ));
                    };
                    if widget.host_package != package
                        && widget.provider_package.as_deref() != Some(package.as_str())
                    {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Bad widget id {id}"),
                        ));
                    }
                    let Some(info) = widget.provider_info.as_ref() else {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Widget not bound {id}"),
                        ));
                    };
                    let Some(configure) = configure_component(info) else {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Widget {id} has no configure activity"),
                        ));
                    };
                    configure
                };
                let Some(atms) = self.atms.clone() else {
                    return Err(ServiceError::UnsupportedAndroidApi {
                        interface: interface.to_string(),
                        code: method.code,
                        method: method.name.clone(),
                    });
                };
                let mut intent = IntentFacts::default();
                intent.action = Some(ACTION_APPWIDGET_CONFIGURE.to_string());
                intent.component = Some(configure);
                intent.flags = intent_flags & !INTENT_IMMUTABLE_FLAGS;
                intent
                    .extras
                    .insert(EXTRA_APPWIDGET_ID.to_string(), Extra::Int(id));
                let binder = {
                    let mut state = atms
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state.ams.intent_senders.get_intent_sender(
                        TYPE_ACTIVITY,
                        "android",
                        0,
                        FLAG_ONE_SHOT | FLAG_IMMUTABLE | FLAG_CANCEL_CURRENT,
                        vec![intent],
                        vec![None],
                        None,
                        BroadcastSender::system(),
                    )?
                };
                let sender = match binder {
                    Some(binder) => Parcelable::ordered(
                        INTENT_SENDER_CLASS,
                        vec![WireValue::Binder(Some(BinderId(binder)))],
                    ),
                    None => Parcelable::Null,
                };
                vec![WireValue::TypedObject(sender)]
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
                let calling_package = string(0);
                let widget_id = int(1);
                let intent = args
                    .get(2)
                    .and_then(WireValue::as_parcelable)
                    .map(IntentFacts::from_parcelable);
                let connection = args
                    .get(5)
                    .and_then(WireValue::as_binder)
                    .map(|binder| binder.0)
                    .unwrap_or(0);
                let flags = args.get(6).and_then(WireValue::as_long).unwrap_or(0);
                let valid = connection != 0
                    && intent.as_ref().and_then(|intent| intent.component.as_ref()).is_some_and(
                        |(package, class)| {
                            let state = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            state.widgets.get(&widget_id).is_some_and(|widget| {
                                let owner_ok = widget.host_package == calling_package
                                    || widget.provider_package.as_deref()
                                        == Some(calling_package.as_str());
                                let provider_ok =
                                    widget.provider_package.as_deref() == Some(package.as_str());
                                owner_ok
                                    && provider_ok
                                    && service_declared(&self.pms, package, class)
                            })
                        },
                    );
                if valid {
                    if let (Some(intent), Some(connection)) = (intent, Some(connection)) {
                        self.state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .pending_remote_binds
                            .push(RemoteBindRequest {
                                intent,
                                connection,
                                flags,
                            });
                    }
                }
                vec![WireValue::Bool(valid)]
            }
            "notifyProviderInheritance" => {
                crate::extras::notify_provider_inheritance(self.pms.as_ref(), args)?;
                Vec::new()
            }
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
                    match find_provider_component(&self.pms, &package, &component) {
                        Some(provider) if provider.category & 1 != 0 => {
                            let mut state = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            let host = state
                                .hosts
                                .iter()
                                .find(|host| host.callback.is_some())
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
                                    state.complete_configure(id);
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
                                        let mut fill_in = IntentFacts::default();
                                        fill_in.extras.insert(
                                            EXTRA_APPWIDGET_ID.to_string(),
                                            Extra::Int(id),
                                        );
                                        fire_sender = Some((sender, Some(fill_in)));
                                    }
                                }
                                ok
                            } else {
                                false
                            }
                        }
                        _ => false,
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
        if let (Some((sender, fill_in)), Some(fire)) = (fire_sender, self.fire.as_ref()) {
            let _ = fire(sender.0, 0, fill_in);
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

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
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
    atms: Option<Arc<Mutex<AtmsState>>>,
    fire: Option<FireSender>,
    apk: Option<PathBuf>,
    timer: Option<BinderId>,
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
            timer: None,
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

    fn launch_configure(
        &self,
        state: &Arc<Mutex<WidgetState>>,
        id: i32,
    ) -> Result<Json> {
        let configure = {
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(widget) = state.widgets.get(&id) else {
                return Err(ServiceError::ModuleRejected {
                    module: MODULE_ID,
                    detail: format!("configure: no widget with id {id}"),
                });
            };
            let Some(info) = widget.provider_info.as_ref() else {
                return Err(ServiceError::ModuleRejected {
                    module: MODULE_ID,
                    detail: format!("configure: widget {id} is not bound to a provider"),
                });
            };
            configure_component(info).ok_or_else(|| ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("configure: widget {id} provider declares no configure activity"),
            })?
        };
        let Some(atms) = self.atms.clone() else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "no activity manager is published on this host".into(),
            });
        };
        let mut intent = IntentFacts::default();
        intent.action = Some(ACTION_APPWIDGET_CONFIGURE.to_string());
        intent.component = Some(configure.clone());
        intent.flags = FLAG_ACTIVITY_NEW_TASK;
        intent
            .extras
            .insert(EXTRA_APPWIDGET_ID.to_string(), Extra::Int(id));
        let (start_result, token, baseline) = {
            let mut atms = atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let baseline: Vec<u64> = atms.ams.activities.iter().map(|a| a.token).collect();
            let start_result =
                atms.ams
                    .start_activity_from_host(&intent, FLAG_ACTIVITY_NEW_TASK, 0, -1)?;
            let token = atms
                .ams
                .pending_launches
                .iter()
                .rev()
                .find(|launch| {
                    launch.package == configure.0
                        && launch.class == configure.1
                        && !baseline.contains(&launch.token)
                })
                .map(|launch| launch.token)
                .or_else(|| {
                    atms.ams
                        .activities
                        .iter()
                        .rev()
                        .find(|activity| {
                            activity.package == configure.0
                                && activity.class == configure.1
                                && !activity.finished
                        })
                        .map(|activity| activity.token)
                });
            (start_result, token, baseline)
        };
        if let Some(token) = token {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let open_for_another_widget = state
                .pending_configure
                .iter()
                .any(|(other, pending)| *other != id && pending.token == token);
            if !open_for_another_widget {
                state.pending_configure.insert(
                    id,
                    PendingConfigure {
                        token,
                        package: configure.0.clone(),
                        class: configure.1.clone(),
                        baseline,
                        adopted: false,
                    },
                );
                state.configure_poll_at = Some(Instant::now() + CONFIGURE_POLL_INTERVAL);
            }
        }
        Ok(json!({
            "id": id,
            "component": format!("{}/{}", configure.0, configure.1),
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
        let service_atms = atms.clone();
        let service_fire = fire.clone();
        host.register(SERVICE_NAME, DESCRIPTOR, move |_wiring| {
            Box::new(WidgetService {
                state: Arc::clone(&service_state),
                pms: service_pms.clone(),
                atms: service_atms.clone(),
                fire: service_fire.clone(),
            }) as Box<dyn ServiceObject>
        });
        let timer_state = Arc::clone(&state);
        let timer_atms = atms.clone();
        let timer = host.register_dynamic(
            TIMER_DESCRIPTOR,
            Box::new(WidgetTimerNode {
                state: timer_state,
                atms: timer_atms,
            }),
        );
        self.state = Some(state);
        self.pms = pms;
        self.atms = atms;
        self.fire = fire;
        self.apk = Some(crate::modules::launcher::launcher_apk(config));
        self.timer = Some(timer);
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, host: &mut ServiceHost) -> Result<()> {
        if let Some(timer) = self.timer.take() {
            host.drop_dynamic_node(timer);
        }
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
                check_control_args(
                    op,
                    args,
                    &["provider", "width", "height", "update_period_ms"],
                )?;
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
                let update_period_ms = match args.get("update_period_ms") {
                    Some(_) => Some(require_arg_int(op, args, "update_period_ms")?),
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
                if update_period_ms.is_some_and(|value| value < 0) {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "add: update_period_ms must not be negative".into(),
                    });
                }
                let provider = resolve_provider_query(&self.pms, query)?;
                let (id, needs_configure) = {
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
                    if let Some(period) = update_period_ms {
                        state.set_update_period(id, i64::from(period));
                    }
                    let needs_configure = state
                        .widgets
                        .get(&id)
                        .is_some_and(|widget| !widget.configured);
                    (id, needs_configure)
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
                let configure = if needs_configure {
                    match self.launch_configure(&state, id) {
                        Ok(started) => started,
                        Err(error) => json!({"error": error.to_string()}),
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
                    "configure": configure,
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
            "configure" => {
                check_control_args(op, args, &["id"])?;
                let id = require_arg_int(op, args, "id")?;
                let started = self.launch_configure(&state, id)?;
                let broadcasts = Self::flush_broadcasts(host, &state)?;
                let widget_state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let widget = widget_state.widgets.get(&id).map(|w| widget_state.widget_json(w));
                Ok(json!({
                    "configure": started,
                    "widget": widget,
                    "broadcasts": broadcasts,
                }))
            }
            "pin" => {
                check_control_args(
                    op,
                    args,
                    &["provider", "width", "height", "update_period_ms"],
                )?;
                let query = args
                    .get("provider")
                    .and_then(Json::as_str)
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "pin needs a non-empty string `provider`".into(),
                    })?;
                let width = match args.get("width") {
                    Some(_) => Some(require_arg_int(op, args, "width")?),
                    None => None,
                };
                let height = match args.get("height") {
                    Some(_) => Some(require_arg_int(op, args, "height")?),
                    None => None,
                };
                let update_period_ms = match args.get("update_period_ms") {
                    Some(_) => Some(require_arg_int(op, args, "update_period_ms")?),
                    None => None,
                };
                if width.is_some_and(|value| value <= 0)
                    || height.is_some_and(|value| value <= 0)
                {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "pin: width and height must be positive integers".into(),
                    });
                }
                if update_period_ms.is_some_and(|value| value < 0) {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "pin: update_period_ms must not be negative".into(),
                    });
                }
                let provider = resolve_provider_query(&self.pms, query)?;
                if provider.category & 1 == 0 {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "pin: provider {} is not a home screen widget",
                            provider.full_name()
                        ),
                    });
                }
                let (id, host_record, delivery_list) = {
                    let mut state_guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let Some(host_record) = state_guard
                        .hosts
                        .iter()
                        .find(|host| host.callback.is_some())
                        .cloned()
                    else {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: "pin: no listening launcher widget host is attached".into(),
                        });
                    };
                    let id = state_guard.allocate_for_host(&host_record.package, host_record.host_id);
                    if !state_guard.bind_to_provider(
                        id,
                        &host_record.package,
                        &provider,
                        None,
                        width,
                        height,
                    ) {
                        return Err(ServiceError::ModuleRejected {
                            module: MODULE_ID,
                            detail: format!("pin: widget {id} could not be bound"),
                        });
                    }
                    state_guard.complete_configure(id);
                    if let Some(period) = update_period_ms {
                        state_guard.set_update_period(id, i64::from(period));
                    }
                    let callback = state_guard
                        .host(&host_record.package, host_record.host_id)
                        .and_then(|host| host.callback);
                    let mut deliveries = Vec::new();
                    if let Some(callback) = callback {
                        deliveries.push(delivery_provider_changed(
                            callback,
                            id,
                            Some(&provider.info),
                        ));
                        if let Some(widget) = state_guard.widgets.get(&id) {
                            deliveries.push(delivery_update_app_widget(
                                callback,
                                id,
                                widget.views.as_ref(),
                            ));
                        }
                    }
                    (id, host_record, deliveries)
                };
                for delivery in delivery_list {
                    host.queue_delivery(delivery);
                }
                let broadcasts = Self::flush_broadcasts(host, &state)?;
                let widget_state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let widget = widget_state.widgets.get(&id).map(|w| widget_state.widget_json(w));
                Ok(json!({
                    "id": id,
                    "provider": provider_component_json(&provider),
                    "host": {
                        "package": host_record.package,
                        "host_id": host_record.host_id,
                    },
                    "widget": widget,
                    "broadcasts": broadcasts,
                }))
            }
            "period" => {
                check_control_args(op, args, &["id", "update_period_ms"])?;
                let id = require_arg_int(op, args, "id")?;
                let update_period_ms = require_arg_int(op, args, "update_period_ms")?;
                if update_period_ms < 0 {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "period: update_period_ms must not be negative".into(),
                    });
                }
                let mut state_guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !state_guard.widgets.contains_key(&id) {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("period: no widget with id {id}"),
                    });
                }
                if !state_guard.set_update_period(id, i64::from(update_period_ms)) {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!("period: widget {id} is not bound to a provider"),
                    });
                }
                let widget = state_guard
                    .widgets
                    .get(&id)
                    .map(|widget| state_guard.widget_json(widget));
                Ok(json!({
                    "id": id,
                    "update_period_ms": update_period_ms,
                    "widget": widget,
                    "scheduled": state_guard.next_periodic.len(),
                }))
            }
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
