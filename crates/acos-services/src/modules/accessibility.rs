//! `accessibility` — the real `AccessibilityManagerService` state (ADR-0029).
//!
//! This module owns the `accessibility` `ServiceManager` name. Attaching it
//! with `real` is the programmatic equivalent of switching an accessibility
//! service on in Settings:
//!
//! ```text
//! services: [{id: "accessibility", profile: "real",
//!             config: {enable: ["com.refapp/.RefAppAccessibilityService"]}}]
//! ```
//!
//! It writes exactly the two secure settings a phone records —
//! `Settings.Secure.ACCESSIBILITY_ENABLED` and
//! `ENABLED_ACCESSIBILITY_SERVICES` (colon-separated, as
//! `AccessibilityManagerService.setAccessibilityEnabled` writes them) — into the
//! session's settings provider, and it answers the `IAccessibilityManager`
//! transactions an app's real `AccessibilityManager` makes:
//!
//! | transaction | answer |
//! |---|---|
//! | `addClient` | a client id plus the oneway `setState(int)` the app needs to make `isEnabled()` true |
//! | `getInstalledAccessibilityServiceList` | the configured services as `AccessibilityServiceInfo` (the install happens after module attach) |
//! | `getEnabledAccessibilityServiceList` | the same list when the module is enabled, empty otherwise |
//! | `sendAccessibilityEvent` | the event is recorded (type, time, delivered or the reason it was not) and relayed to the bound service (`a11y_event`) |
//! | `addAccessibilityInteractionConnection` | recorded (window, connection, package) |
//! | `removeAccessibilityInteractionConnection` | removes the record |
//! | `interrupt` | recorded |
//!
//! # What a bound service gets
//!
//! The enable set (`Settings.Secure`) drives a real system-initiated bind
//! (`a11y_bind`): `scheduleCreateService` + `scheduleBindService`, the app's
//! `publishService`, then `IAccessibilityServiceClient.init(connection,
//! connectionId, windowToken)`, so `onServiceConnected` runs in the app. The
//! service may live in **any installed package**: when its package has no
//! process the bind starts one (a service process, no activity) and the create +
//! bind follow at attach, as `ActivityManagerService` does.
//!
//! * **Windows and nodes.** `getWindows`, `getRootInActiveWindow`, the node
//!   queries and `performAccessibilityAction` are relayed to the window's own
//!   `IAccessibilityInteractionConnection`, in this process or another one, gated
//!   by the capabilities the service's `<accessibility-service>` block declares.
//! * **Events.** The events the apps send are filtered on the host with AOSP's
//!   rules (event types, package names, importance, data sensitivity, the cache
//!   exception) and delivered with the service's connection id; the
//!   notifications module builds `TYPE_NOTIFICATION_STATE_CHANGED`. `list_events`
//!   and `status` say what was delivered and why anything was not.
//! * **Overlays.** The service owns the `TYPE_ACCESSIBILITY_OVERLAY` window token
//!   (`init`'s third argument); WMS refuses that window type on any other token.
//! * **Screenshots and gestures.** `takeScreenshot` (composited frame, 333 ms
//!   interval, `FLAG_SECURE` refusal) and paced `dispatchGesture`.
//!
//! # Honest limits
//!
//! * One service is bound per session (the first enabled one); every further
//!   enabled service is listed in `status.not_bound`.
//! * `performGlobalAction` is served for BACK (a real key on the focused window);
//!   HOME, RECENTS and NOTIFICATIONS are refused with the system app they need.
//!   The `global_action` control op never performs anything: it refuses with the
//!   reason.
//! * `notificationTimeout` coalescing is not modelled: events are delivered at
//!   once. An app event that carries binder objects (a `Notification` posted by an
//!   app, not by the notifications module) is counted `unsupported_payload`.
//! * A binder transaction is at most Android's buffer (about 1 MiB, half for a
//!   one-way one): bigger frames cross the socket as fragments, and a transaction
//!   over the limit fails with `TransactionTooLargeException` on the sender, as on
//!   a device. A service reading a screen whose node list is bigger than that
//!   still times out (the target's callback is one-way).
//! * `isAccessibilityTool` is not parsed from the service's meta-data, so an event
//!   marked data sensitive is never delivered (`dropped_by: data_sensitive`); AOSP
//!   delivers it to accessibility tools (`AbstractAccessibilityServiceConnection
//!   .wantsEventLocked`).
//! * When the process of the bound service dies the service is unbound, its
//!   windows, connections and references are dropped and `status.service_bound`
//!   turns false; it is bound again only when the enable set changes.
//! * `enable` is a settings write, as `adb shell settings put` would be, not the
//!   Settings consent screen.
//! * The UI tree and `assert_windows` describe the foreground process; windows a
//!   service process owns are read from `status.windows` (`process`, `flags`,
//!   `touchable`, `focusable`).

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::error::{Result, ServiceError};
use crate::host::{ServiceHost, ServiceObject};
use crate::misc::{A11yService, A11yState};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};

/// Module id.
pub const MODULE_ID: &str = "accessibility";

const CONTROL_OPS: [ControlOp; 5] = [
    ControlOp {
        name: "enable",
        args: "{\"services\": [\"pkg/.Class\"]} — the Settings UI's switch: writes Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES/ACCESSIBILITY_ENABLED and lets the system's settings observer bind the service (AccessibilityManagerService.setEnabledServices -> bindServices)",
    },
    ControlOp {
        name: "disable",
        args: "none — the Settings UI switched off: clears the enable set, so the bound service is unbound (onUnbind/onDestroy)",
    },
    ControlOp {
        name: "list_events",
        args: "{\"limit\": N, \"type\": T, \"dropped_by\": \"reason\"} — the recent a11y events the apps sent (newest last, default 50), each with `delivered` and, when the bound service did not get it, `dropped_by` (not_bound, event_types, package_names, not_important, data_sensitive, unsupported_payload, malformed); `type` filters to one event type and adds `for_type` {seen, any_delivered, dropped_by}; `dropped_by` keeps only the events dropped for that reason",
    },
    ControlOp {
        name: "global_action",
        args: "{\"action\": \"BACK\"|\"HOME\"|\"RECENTS\"|\"NOTIFICATIONS\"} — always refuses with the reason and performs nothing; a bound service's own performGlobalAction(BACK) is the one that presses Back",
    },
    ControlOp {
        name: "status",
        args: "none — the module's full honest state: enabled and bound services, not_bound (single-service limit), windows (process, flags, touchable, focusable), delivered and dropped event counters, screenshots, gestures, unsupported",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "0.1.0",
        summary: "AccessibilityManagerService: enable services via secure settings, bind one service (any installed package), relay app events and window/node reads, overlay token, screenshots and gestures",
        services: &[ServiceProvide {
            name: "accessibility",
            descriptor: "android.view.accessibility.IAccessibilityManager",
        }],
        // `core` publishes the `accessibility` node and this module fills it
        // (`core_module::FILLED_BY_MODULE`), so the name is not replaced.
        replaces: &[],
        features: &[],
        process_initializers: &[],
        providers: &[],
        broadcasts: &[],
        windows: &["TYPE_ACCESSIBILITY_OVERLAY"],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Real],
        budget: Budget {
            ram_mib: 2,
            startup_ms: 10,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

/// The module.
pub struct AccessibilityModule {
    profile: Profile,
    state: Option<Arc<Mutex<A11yState>>>,
}

impl AccessibilityModule {
    /// A detached module.
    #[must_use]
    pub fn new() -> Self {
        Self {
            profile: Profile::Off,
            state: None,
        }
    }

    /// The manifest.
    #[must_use]
    pub fn manifest_ref() -> &'static ModuleManifest {
        manifest_ref()
    }
}

impl Default for AccessibilityModule {
    fn default() -> Self {
        Self::new()
    }
}

impl Module for AccessibilityModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if profile != Profile::Real {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!(
                    "the accessibility module has only the `real` profile (asked for {profile})"
                ),
            });
        }
        let services = config.string_array("enable");
        // The service object is constructed by `core`'s install (shared state).
        // Attaching the module only configures it; no second registration is
        // made, so `detach` cannot remove a service the session booted with.
        // In a session, `core` installs the shared service (it also owns the
        // settings provider the module writes). The conformance kit builds a
        // host with only the module, so attach registers the service itself;
        // the registry's attach scope rolls it back on detach.
        let object = match host.ensure("android.view.accessibility.IAccessibilityManager") {
            Ok(object) => object,
            Err(ServiceError::UnsupportedAndroidApi { .. }) => {
                let state = Arc::new(Mutex::new(A11yState::new()));
                host.register(
                    "accessibility",
                    "android.view.accessibility.IAccessibilityManager",
                    move |_wiring| {
                        Box::new(A11yService::new(Arc::clone(&state))) as Box<dyn ServiceObject>
                    },
                );
                host.ensure("android.view.accessibility.IAccessibilityManager")?
            }
            Err(other) => return Err(other),
        };
        let state = object
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<A11yService>())
            .map(|service| service.state())
            .ok_or_else(|| ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: "host has no A11yService implementation; core did not install one".into(),
            })?;
        {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.enable_services(&services)?;
            if let Some(touch) = config.get("touch_exploration").and_then(Value::as_bool) {
                if let Some(settings) = &state.settings {
                    settings
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .secure
                        .insert(
                            "touch_exploration_enabled".into(),
                            if touch { "1" } else { "0" }.into(),
                        );
                }
            }
        }
        self.state = Some(state);
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        if let Some(state) = &self.state {
            state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .disable();
        }
        self.state = None;
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, _host: &mut ServiceHost, op: &str, args: &Value) -> Result<Value> {
        let Some(state) = &self.state else {
            return Err(ServiceError::ModuleRejected {
                module: MODULE_ID,
                detail: format!("control {op:?} needs an attached module"),
            });
        };
        match op {
            // The Settings UI's switch, in the two directions. Both write the
            // secure settings exactly as `AccessibilityManagerService
            // .setAccessibilityEnabled` does; the bind/unbind itself follows
            // from that write (`a11y_bind::sync_enabled_services`), so this op
            // cannot put the module in a state the settings table does not
            // describe.
            "enable" => {
                let services: Vec<String> = args
                    .get("services")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|value| value.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if services.is_empty() {
                    return Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "enable needs {services: [\"pkg/.Class\"]}: an empty list is the \
                                 disable op"
                            .into(),
                    });
                }
                state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .enable_services(&services)?;
                Ok(json!({"enabled_services": services}))
            }
            "disable" => {
                state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .enable_services(&[])?;
                Ok(json!({"enabled_services": []}))
            }
            "status" => Ok(state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .to_json()),
            "list_events" => {
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(50)
                    .min(256) as usize;
                let wanted_type = args.get("type").and_then(Value::as_i64);
                let wanted_reason = args.get("dropped_by").and_then(Value::as_str);
                let state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let shown: Vec<&crate::misc::A11yEvent> = state
                    .events
                    .iter()
                    .filter(|event| wanted_type.map_or(true, |t| i64::from(event.event_type) == t))
                    .filter(|event| wanted_reason.map_or(true, |r| event.dropped_by == Some(r)))
                    .collect();
                let start = shown.len().saturating_sub(limit);
                let mut reply = json!({
                    "count": state.events.len(),
                    "events": shown[start..].iter().map(|event| json!({
                        "type": event.event_type,
                        "time": event.event_time,
                        "delivered": event.delivered,
                        "dropped_by": event.dropped_by,
                    })).collect::<Vec<_>>(),
                });
                if let Some(wanted) = wanted_type {
                    let mut reasons: Vec<&str> =
                        shown.iter().filter_map(|event| event.dropped_by).collect();
                    reasons.sort_unstable();
                    reasons.dedup();
                    reply["for_type"] = json!({
                        "type": wanted,
                        "seen": !shown.is_empty(),
                        "any_delivered": shown.iter().any(|event| event.delivered),
                        "dropped_by": reasons,
                    });
                }
                Ok(reply)
            }
            "global_action" => {
                let action = args
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_uppercase();
                match action.as_str() {
                    "BACK" => Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "BACK is the session's own `back` step; the accessibility module has no input handle, so this op does not claim to have performed it".into(),
                    }),
                    "HOME" | "RECENTS" => Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "{action} needs a launcher/recents system app, which this session does not have; unsupported (not a silent no-op)"
                        ),
                    }),
                    "NOTIFICATIONS" => Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: "the notifications module owns the shade; attach it and open the shade through it"
                            .into(),
                    }),
                    other => Err(ServiceError::ModuleRejected {
                        module: MODULE_ID,
                        detail: format!(
                            "unknown global action {other:?}; expected BACK, HOME, RECENTS or NOTIFICATIONS"
                        ),
                    }),
                }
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
        if let Some(state) = &self.state {
            let state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut details = state.to_json();
            if let Some(object) = details.as_object_mut() {
                object.insert(
                    "binding".into(),
                    Value::String(if state.bound_service.is_some() {
                        "bound: the app published its IAccessibilityServiceClient and the system delivered init(IAccessibilityServiceConnection, connectionId, windowToken), so onServiceConnected ran"
                            .into()
                    } else if state.pending_bind.is_some() {
                        "bind in flight: scheduleCreateService + scheduleBindService were delivered; waiting for IActivityManager.publishService"
                            .into()
                    } else if !state.enabled {
                        "accessibility is off, so no service is bound".into()
                    } else if let Some(component) = &state.awaiting_process {
                        format!("{component}'s process was requested and has not attached yet; the create + bind follow at attach")
                    } else {
                        "no bind yet: it starts when the app's AccessibilityManager calls addClient and attachApplication named its IApplicationThread"
                            .into()
                    }),
                );
            }
            report.details = Some(details);
            if self.profile.is_attached() {
                report.reason = Some(
                    "real: settings, client state, service lists, system-initiated bind of one service (starting its process when needed), window and node reads, app and notification events, overlay token, paced gestures and screenshots; extra enabled services are reported not_bound"
                        .into(),
                );
            }
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::ServiceHost;
    use crate::host::ServiceObject;
    use crate::module::{ModuleRegistry, ModuleSpec};
    use crate::provider::SettingsState;

    fn host_with_a11y() -> ServiceHost {
        ServiceHost::new()
    }

    fn a11y_state(host: &mut ServiceHost) -> Arc<Mutex<A11yState>> {
        host.ensure("android.view.accessibility.IAccessibilityManager")
            .expect("service")
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<A11yService>())
            .expect("A11yService")
            .state()
    }

    #[test]
    fn attaching_writes_the_two_secure_settings() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach_session(
                &mut host,
                &[ModuleSpec::parse(
                    "accessibility:real,{\"enable\":[\"com.refapp/.RefAppAccessibilityService\"]}",
                )
                .expect("spec")],
            )
            .expect("attach");
        let state = registry
            .reports()
            .into_iter()
            .find(|r| r.id == MODULE_ID)
            .expect("report");
        let details = state.details.expect("details");
        assert_eq!(details["enabled"], true);
        assert_eq!(
            details["enabled_services"][0],
            "com.refapp/.RefAppAccessibilityService"
        );
        // The provider table is the same one `Settings.Secure` reads.
        let settings = a11y_state(&mut host)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .settings
            .clone()
            .expect("settings handle");
        let settings = settings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            settings.secure.get("enabled_accessibility_services"),
            Some(&"com.refapp/.RefAppAccessibilityService".to_string())
        );
        assert_eq!(
            settings.secure.get("accessibility_enabled"),
            Some(&"1".to_string())
        );
    }

    #[test]
    fn detach_clears_the_settings_and_the_state() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach_session(
                &mut host,
                &[ModuleSpec::parse(
                    "accessibility:real,{\"enable\":[\"com.refapp/.RefAppAccessibilityService\"]}",
                )
                .expect("spec")],
            )
            .expect("attach");
        registry.detach(&mut host, MODULE_ID).expect("detach");
        let report = registry
            .reports()
            .into_iter()
            .find(|r| r.id == MODULE_ID)
            .expect("report");
        assert!(!report.attached);
        assert!(report.reason.as_deref().is_some_and(|r| r.contains("off")));
    }

    #[test]
    fn a_bare_package_is_refused() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        let err = registry
            .attach_session(
                &mut host,
                &[
                    ModuleSpec::parse("accessibility:real,{\"enable\":[\"com.refapp\"]}")
                        .expect("spec"),
                ],
            )
            .expect_err("must refuse");
        assert!(format!("{err}").contains("package/.Class"));
    }

    #[test]
    fn an_empty_enable_attaches_with_accessibility_off() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach_session(
                &mut host,
                &[ModuleSpec::parse("accessibility:real").expect("spec")],
            )
            .expect("attach");
        let report = registry
            .reports()
            .into_iter()
            .find(|r| r.id == MODULE_ID)
            .expect("report");
        let details = report.details.expect("details");
        assert_eq!(details["enabled"], false);
        assert_eq!(details["service_bound"], false);
    }

    #[test]
    fn the_list_transactions_are_answered_not_unsupported() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        registry.attach_session(&mut host, &[]).expect("core");
        let state = a11y_state(&mut host);
        {
            let mut state = state.lock().unwrap();
            state
                .enable_services(&["com.refapp/.RefAppAccessibilityService".into()])
                .unwrap();
            // The installed list is the package manager's answer (MODA11Y2),
            // so the test installs the component in the in-process PMS.
            let pms = state.pms.clone().expect("package manager wired");
            let mut pms = pms.lock().unwrap();
            let primary = pms.primary_mut();
            primary.app.package_name = "com.refapp".into();
            primary.package.package_name = "com.refapp".into();
            primary.services.push(crate::pms::ServiceInfo {
                name: "com.refapp.RefAppAccessibilityService".into(),
                package_name: "com.refapp".into(),
                process_name: "com.refapp".into(),
                permission: "android.permission.BIND_ACCESSIBILITY_SERVICE".into(),
                exported: true,
                enabled: true,
                flags: 0,
                foreground_service_type: 0,
                meta_data: Vec::new(),
            });
        }
        let method = acos_aidl::lookup("android.view.accessibility.IAccessibilityManager", 5)
            .expect("table row");
        let mut service = A11yService::new(state);
        let reply = service
            .call(
                "android.view.accessibility.IAccessibilityManager",
                method,
                &[crate::value::Value::Int(0)],
            )
            .expect("must be answered");
        match &reply.reply[0] {
            crate::value::Value::List(Some(items)) => assert_eq!(items.len(), 1),
            other => panic!("expected one service info, got {other:?}"),
        }
    }

    #[test]
    fn installed_list_is_returned_even_before_any_service_is_enabled() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach_session(
                &mut host,
                &[ModuleSpec::parse("accessibility:real").expect("spec")],
            )
            .expect("attach");
        let state = a11y_state(&mut host);
        {
            let state = state.lock().unwrap();
            let pms = state.pms.clone().expect("package manager wired");
            let mut pms = pms.lock().unwrap();
            let primary = pms.primary_mut();
            primary.app.package_name = "com.refapp".into();
            primary.package.package_name = "com.refapp".into();
            primary.services.push(crate::pms::ServiceInfo {
                name: "com.refapp.app.RefAppAccessibilityService".into(),
                package_name: "com.refapp".into(),
                process_name: "com.refapp".into(),
                permission: "android.permission.BIND_ACCESSIBILITY_SERVICE".into(),
                exported: true,
                enabled: true,
                flags: 0,
                foreground_service_type: 0,
                meta_data: Vec::new(),
            });
        }
        let installed_method =
            acos_aidl::lookup("android.view.accessibility.IAccessibilityManager", 5)
                .expect("installed row");
        let enabled_method =
            acos_aidl::lookup("android.view.accessibility.IAccessibilityManager", 6)
                .expect("enabled row");
        let mut service = A11yService::new(Arc::clone(&state));
        let installed_reply = service
            .call(
                "android.view.accessibility.IAccessibilityManager",
                installed_method,
                &[crate::value::Value::Int(0)],
            )
            .expect("getInstalledAccessibilityServiceList");
        match &installed_reply.reply[0] {
            crate::value::Value::List(Some(items)) => assert_eq!(items.len(), 1),
            other => panic!("expected one installed service, got {other:?}"),
        }
        let enabled_reply = service
            .call(
                "android.view.accessibility.IAccessibilityManager",
                enabled_method,
                &[crate::value::Value::Int(-1), crate::value::Value::Int(0)],
            )
            .expect("getEnabledAccessibilityServiceList");
        match &enabled_reply.reply[0] {
            crate::value::Value::List(Some(items)) => assert!(items.is_empty()),
            other => panic!("expected zero enabled services before toggle, got {other:?}"),
        }
        // Enable using full class spelling (`pkg/pkg.Class`); enabled list must still match.
        state
            .lock()
            .unwrap()
            .enable_services(&["com.refapp/com.refapp.app.RefAppAccessibilityService".into()])
            .unwrap();
        let enabled_reply_after = service
            .call(
                "android.view.accessibility.IAccessibilityManager",
                enabled_method,
                &[crate::value::Value::Int(-1), crate::value::Value::Int(0)],
            )
            .expect("getEnabledAccessibilityServiceList after enable");
        match &enabled_reply_after.reply[0] {
            crate::value::Value::List(Some(items)) => assert_eq!(items.len(), 1),
            other => panic!("expected one enabled service after toggle, got {other:?}"),
        }
    }

    #[test]
    fn an_event_reaches_the_record_through_the_transaction_path() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach_session(
                &mut host,
                &[ModuleSpec::parse(
                    "accessibility:real,{\"enable\":[\"com.refapp/.RefAppAccessibilityService\"]}",
                )
                .expect("spec")],
            )
            .expect("attach");
        let binder = host
            .check_service("accessibility")
            .unwrap()
            .expect("binder");
        let mut data = acos_parcel::Parcel::new();
        data.write_interface_token("android.view.accessibility.IAccessibilityManager")
            .unwrap();
        data.write_int32(1); // writeTypedObject presence marker
        data.write_int32(1); // isSealed
        data.write_int32(1); // TYPE_VIEW_CLICKED
        data.write_int32(0); // userId
        data.set_data_position(0);
        let mut reply = acos_parcel::Parcel::new();
        host.transact(binder, 2, &mut data, &mut reply, 1)
            .expect("oneway accepted");
        let report = registry
            .reports()
            .into_iter()
            .find(|r| r.id == MODULE_ID)
            .expect("report");
        let details = report.details.expect("details");
        assert_eq!(details["event_count"], 1);
        assert_eq!(details["event_types"][0]["type"], 1);
    }

    #[test]
    fn adding_a_client_returns_the_state_in_the_high_word() {
        let mut host = host_with_a11y();
        let mut registry = ModuleRegistry::standard();
        registry
            .attach_session(
                &mut host,
                &[ModuleSpec::parse(
                    "accessibility:real,{\"enable\":[\"com.refapp/.RefAppAccessibilityService\"]}",
                )
                .expect("spec")],
            )
            .expect("attach");
        let state = a11y_state(&mut host);
        let mut service = A11yService::new(state);
        let method = acos_aidl::lookup("android.view.accessibility.IAccessibilityManager", 3)
            .expect("table row");
        let reply = service
            .call(
                "android.view.accessibility.IAccessibilityManager",
                method,
                &[
                    crate::value::Value::Binder(Some(acos_parcel::BinderId(0x1234))),
                    crate::value::Value::Int(0),
                ],
            )
            .expect("addClient");
        let crate::value::Value::Long(packed) = reply.reply[0] else {
            panic!("expected a long");
        };
        assert_eq!(packed >> 32, 1, "state flags are the high word");
    }

    #[test]
    fn settings_default_is_off() {
        let state = SettingsState::new();
        assert_eq!(
            state.secure.get("accessibility_enabled"),
            Some(&"0".to_string())
        );
    }
}
