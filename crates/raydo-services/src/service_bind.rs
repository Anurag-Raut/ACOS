//! AOSP `ActiveServices` for a **guest-initiated, cross-process** `bindService`
//! (MPROC8).
//!
//! On a device `ActivityManagerService.bindService` resolves the intent to a
//! `ServiceRecord` (`ActiveServices.retrieveServiceLocked`), brings the target
//! package's process up (`bringUpServiceLocked` → `startProcessLocked`, lazily,
//! exactly like an activity launch), asks its `IApplicationThread` to create and
//! bind the service (`realStartServiceLocked`:
//! `scheduleCreateService` then `scheduleBindService`), and answers the caller's
//! `IServiceConnection` once the app reports the binder back through
//! `IActivityManager.publishService` (`publishServiceLocked` →
//! `ConnectionRecord.conn.connected(name, service, false)`). An `unbindService`
//! schedules `scheduleUnbindService`/`scheduleStopService`, and a dead process
//! reaches its clients as `connected(name, null, true)` — which
//! `LoadedApk.ServiceDispatcher` turns into `onServiceDisconnected`.
//!
//! Raydo's service layer plays system_server here and the app's real
//! `ActivityThread` does the rest, unchanged. Nothing is synthesised: the
//! `ServiceInfo`, `Intent` and `CompatibilityInfo` payloads are written by the
//! framework's own field order ([`crate::pms::ServiceInfo::to_parcelable`],
//! [`crate::client_transaction::intent`]), the service binder is the app's own
//! `Binder`, and every payload the host does not know is a structured error.
//!
//! ## `BIND_AUTO_CREATE`
//!
//! Only a connection bound with `Context.BIND_AUTO_CREATE` brings the service up
//! (`bindServiceLocked` reaches `bringUpServiceLocked` for it alone) and keeps it
//! up (`isServiceNeededLocked`). A plain connection is recorded and answered
//! when something else brings the service up; when the last auto-create
//! connection leaves, the service is brought down and the plain connections hear
//! `connected(name, null, true)` (`onServiceDisconnected`). `startService` is not
//! modelled in this table: a started service is not delivered to the guest.
//!
//! ## The service binder crosses processes
//!
//! The binder `Service.onBind` returns lives in B's process, so its
//! [`BinderId`] is a `JAVA_TAG` id carrying B's process tag. Delivering
//! `IServiceConnection.connected` to A's process goes through the peer's
//! `export_for_process`, which rewrites such an id into the synthetic foreign
//! node MPROC3 built: A gets a real `IBinder` whose transactions the peer
//! forwards to B and whose replies it relays back (and whose `linkToDeath` the
//! peer reports through `F_DEATH`). That is the same one routing path every
//! other cross-process binder uses.
//!
//! ## References
//!
//! The `IServiceConnection` A hands over is a binder the host stores for as long
//! as the binding lives, so it is a strong reference: the host keeps it in its
//! reference table ([`crate::host::ServiceHost::retain_binder`], the BINDERREF2
//! ledger), which is what keeps A's node rooted, and drops it on unbind
//! (`unbindService`, a dead client, or session teardown), which is what produces
//! the `F_REF` release.

use raydo_parcel::{BinderId, Parcel};

use crate::ams::{DeclaredComponent, IntentFacts};
use crate::error::{Result, ServiceError};
use crate::host::PendingDelivery;
use crate::pms::{AppInfo, ServiceInfo};
use crate::value::{Parcelable, Value};

/// The app-side process interface the bind is delivered to.
pub const APP_THREAD: &str = "android.app.IApplicationThread";
/// The caller-side interface the host answers with `connected`.
pub const SERVICE_CONNECTION: &str = "android.app.IServiceConnection";
/// `ActivityThread.PROCESS_STATE_TOP`: the state AMS reports for a bind it is
/// about to deliver.
pub(crate) const PROCESS_STATE_TOP: i32 = 2;

/// `Context.BIND_AUTO_CREATE` in the `bindService` flags.
pub const BIND_AUTO_CREATE: i64 = 0x0001;
/// `Context.BIND_INCLUDE_CAPABILITIES` in the `bindService` flags.
pub const BIND_INCLUDE_CAPABILITIES: i64 = 0x0000_1000;
/// `Context.BIND_WAIVE_PRIORITY` in the `bindService` flags: the binding does
/// not raise the service's process state or pass client capabilities.
pub const BIND_WAIVE_PRIORITY: i64 = 0x0020;

/// `IApplicationThread.scheduleCreateService(IBinder, ServiceInfo,
/// CompatibilityInfo, int)` (API 34 AIDL order, verified against the image).
pub const SCHEDULE_CREATE_SERVICE: u32 = 3;
/// `IApplicationThread.scheduleStopService(IBinder)`.
pub const SCHEDULE_STOP_SERVICE: u32 = 4;
/// `IApplicationThread.scheduleBindService(IBinder, Intent, boolean, int,
/// long)`.
pub const SCHEDULE_BIND_SERVICE: u32 = 11;
/// `IApplicationThread.scheduleUnbindService(IBinder, Intent)`.
pub const SCHEDULE_UNBIND_SERVICE: u32 = 12;
/// `IServiceConnection.connected(ComponentName, IBinder, boolean dead)`.
pub const CONNECTED: u32 = 1;

/// One `IServiceConnection` a client bound with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceConnection {
    /// The caller's `IServiceConnection` binder (an app binder, process-tagged).
    pub binder: u64,
    /// The caller bound with `Context.BIND_AUTO_CREATE`: only such a connection
    /// brings the service up and keeps it up
    /// (`ServiceRecord.hasAutoCreateConnections`).
    pub auto_create: bool,
    /// Index of its [`IntentBinding`] in [`BoundService::bindings`]. One
    /// `IServiceConnection` has one entry per binding it uses.
    pub binding: usize,
    /// The caller bound with `Context.BIND_INCLUDE_CAPABILITIES`: the service
    /// inherits the client's process capability.
    pub include_capabilities: bool,
    /// The caller bound with `Context.BIND_WAIVE_PRIORITY`: the binding does
    /// not change the service's process state or pass client capabilities.
    pub waive_priority: bool,
}

/// The binding of a service to one Intent (AOSP `IntentBindRecord`).
///
/// AOSP keys the records by `Intent.FilterComparison`: two binds with equal
/// action, data, type, identifier, package, component and categories share one
/// record, whatever their extras are. The service sees the Intent of the
/// **first** bind in `onBind`, `onRebind` and `onUnbind`, extras included.
#[derive(Debug, Clone, PartialEq)]
pub struct IntentBinding {
    /// The first bind's Intent, as the caller sent it.
    pub intent: IntentFacts,
    /// `onBind` was requested. It runs once; later binds get the same binder.
    pub requested: bool,
    /// The service has not been told to unbind since the last bind or rebind.
    pub has_bound: bool,
    /// The app published the result of `onBind`.
    pub received: bool,
    /// The binder `Service.onBind` returned (`0` until then, and for null).
    pub binder: u64,
    /// `onUnbind` returned true, so the next client is an `onRebind`.
    pub do_rebind: bool,
}

/// One bound service (AOSP `ServiceRecord`, reduced to what a session needs).
///
/// The record lives from the first `bindService` until the last connection
/// leaves **and** the service has been stopped in the app, or until the owning
/// process dies.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundService {
    /// Owning package.
    pub package: String,
    /// Service class (fully qualified).
    pub class: String,
    pub process_name: String,
    /// The host-minted service token (AOSP's `ServiceRecord.token`): the binder
    /// the app receives in `scheduleCreateService`/`scheduleBindService` and
    /// hands back in `publishService`.
    pub token: u64,
    /// Callers still bound.
    pub connections: Vec<ServiceConnection>,
    /// `scheduleCreateService` was delivered (the app has the service in
    /// `mServices`).
    pub created: bool,
    /// One record per distinct bind Intent. A record stays until the service
    /// goes, so indices are stable.
    pub bindings: Vec<IntentBinding>,
    /// The process tag that owns the service, once it attached.
    pub owner_tag: Option<u32>,
    /// The owner's `IApplicationThread` (the delivery target for
    /// `scheduleUnbindService`/`scheduleStopService`), once it attached.
    pub app_thread: u64,
    /// Host-owned record for a synthetic service whose binder is a host node.
    pub host_owned: bool,
}

impl BoundService {
    /// `package/class`, the key AOSP keeps the record under.
    #[must_use]
    pub fn key(&self) -> String {
        format!("{}/{}", self.package, self.class)
    }

    /// AOSP `retrieveAppBindingLocked` plus the new `ConnectionRecord`: record
    /// `connection` on the binding for `intent`, creating the binding for the
    /// first such Intent. Returns the binding and whether the connection is new
    /// to it.
    fn connect(
        &mut self,
        connection: u64,
        auto_create: bool,
        include_capabilities: bool,
        waive_priority: bool,
        intent: &IntentFacts,
    ) -> (usize, bool) {
        let binding = self.binding_of(intent).unwrap_or_else(|| {
            self.bindings.push(IntentBinding {
                intent: intent.clone(),
                requested: false,
                has_bound: false,
                received: false,
                binder: 0,
                do_rebind: false,
            });
            self.bindings.len() - 1
        });
        if let Some(existing) = self
            .connections
            .iter_mut()
            .find(|c| c.binder == connection && c.binding == binding)
        {
            existing.auto_create |= auto_create;
            existing.include_capabilities |= include_capabilities;
            existing.waive_priority |= waive_priority;
            return (binding, false);
        }
        self.connections.push(ServiceConnection {
            binder: connection,
            auto_create,
            binding,
            include_capabilities,
            waive_priority,
        });
        (binding, true)
    }

    fn binding_of(&self, intent: &IntentFacts) -> Option<usize> {
        self.bindings
            .iter()
            .position(|b| crate::ams::intent_filter_equals(&b.intent, intent))
    }

    /// The component the caller sees in `connected(ComponentName, …)`.
    #[must_use]
    pub fn component(&self) -> String {
        format!("{}/{}", self.package, self.class)
    }
}

/// The session's guest-initiated bind table (one per `AmsState`).
#[derive(Debug, Default, Clone)]
pub struct HostServices {
    /// Live/starting bound services.
    pub services: Vec<BoundService>,
    /// Next `bindSeq` (AOSP's monotonic bind sequence).
    pub(crate) next_bind_seq: i64,
    /// The session runs **real app processes**, so the host performs AOSP's
    /// `ActiveServices` work (create/bind/publish/unbind) instead of leaving the
    /// bind to the in-process runtime. Set by the ART launcher
    /// ([`crate::host::ServiceHost::set_host_side_services`]).
    pub enabled: bool,
    /// Binds refused because the accounting could not be kept (bounded, and
    /// never silently guessed).
    pub refused: u64,
    /// Connections whose service was brought down while they were still bound:
    /// they heard `connected(name, null, true)` and stay registered (AOSP keeps
    /// the `ConnectionRecord` in `mServiceConnections`) until the client calls
    /// `unbindService`, which is what drops the host's reference on them.
    pub(crate) dead_connections: Vec<u64>,
    stopping_tokens: Vec<(u64, Option<u32>)>,
    retired_tokens: Vec<u64>,
    pub starts: crate::service_start::StartTable,
}

impl HostServices {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The guest-bound record with this token.
    #[must_use]
    pub fn by_token(&self, token: u64) -> Option<&BoundService> {
        self.services
            .iter()
            .find(|s| !s.host_owned && s.token == token)
    }

    /// The guest-bound record with this token, mutably.
    pub fn by_token_mut(&mut self, token: u64) -> Option<&mut BoundService> {
        self.services
            .iter_mut()
            .find(|s| !s.host_owned && s.token == token)
    }

    /// The records whose owner process is `tag`.
    #[must_use]
    pub fn of_process(&self, tag: u32) -> Vec<&BoundService> {
        self.services
            .iter()
            .filter(|s| s.owner_tag == Some(tag))
            .collect()
    }

    #[must_use]
    pub fn holds_connection(&self, connection: u64) -> bool {
        self.dead_connections.contains(&connection)
            || self
                .services
                .iter()
                .any(|s| s.connections.iter().any(|c| c.binder == connection))
    }

    /// Register a caller's bind and return the deliveries that bring the
    /// service up.
    ///
    /// * `app_thread` is the target process's `IApplicationThread` when it is
    ///   already attached. `None` means the process must start first (the caller
    ///   recorded a spawn request); the deliveries are produced by
    ///   [`Self::flush_for_process`] once it attaches — this is the same lazy
    ///   spawn an activity launch uses.
    /// * `service_info`/`app_info` come from the package manager, so the payload
    ///   is the framework's own `ServiceInfo.writeToParcel` shape.
    /// * `auto_create` is `Context.BIND_AUTO_CREATE`: without it AOSP
    ///   (`bindServiceLocked`) only records the connection and answers `true`;
    ///   the service is not brought up for it, and the connection is answered
    ///   when something else brings the service up and `publishService` runs.
    #[allow(clippy::too_many_arguments)]
    pub fn bind(
        &mut self,
        resolved: &DeclaredComponent,
        token_binder: BinderId,
        connection: u64,
        intent: &IntentFacts,
        service_info: &ServiceInfo,
        app_info: &AppInfo,
        app_thread: Option<(u32, u64)>,
        auto_create: bool,
    ) -> Result<Vec<PendingDelivery>> {
        self.bind_with_flags(
            resolved,
            token_binder,
            connection,
            intent,
            service_info,
            app_info,
            app_thread,
            auto_create,
            false,
            false,
        )
    }

    /// [`Self::bind`] with the connection's capability and priority flags.
    #[allow(clippy::too_many_arguments)]
    pub fn bind_with_flags(
        &mut self,
        resolved: &DeclaredComponent,
        token_binder: BinderId,
        connection: u64,
        intent: &IntentFacts,
        service_info: &ServiceInfo,
        app_info: &AppInfo,
        app_thread: Option<(u32, u64)>,
        auto_create: bool,
        include_capabilities: bool,
        waive_priority: bool,
    ) -> Result<Vec<PendingDelivery>> {
        if !self.enabled {
            // The in-process runtime owns its binds (`AmsState::pending_binds`);
            // a second implementation here would double-deliver.
            return Ok(Vec::new());
        }
        if connection == 0 {
            return Err(ServiceError::BadRequest {
                interface: "android.app.IActivityManager".into(),
                method: "bindService".into(),
                detail: "a null IServiceConnection cannot be bound".into(),
            });
        }
        crate::parcelable::write_intent(&mut Parcel::new(), &intent.to_parcelable())?;
        self.dead_connections.retain(|c| *c != connection);
        self.starts.note_manifest_facts(
            &resolved.package,
            &resolved.class,
            service_info.foreground_service_type,
            app_info.target_sdk,
        );
        let key = format!("{}/{}", resolved.package, resolved.class);
        if let Some(record) = self.services.iter_mut().find(|s| s.key() == key) {
            let (binding, is_new) = record.connect(
                connection,
                auto_create,
                include_capabilities,
                waive_priority,
                intent,
            );
            let mut out = Vec::new();
            let existing_token = BinderId(record.token);
            if let Some((tag, thread)) = app_thread.filter(|_| auto_create || record.created) {
                out.extend(ensure_running(
                    record,
                    existing_token,
                    tag,
                    thread,
                    service_info,
                    app_info,
                    &mut self.next_bind_seq,
                )?);
            }
            if is_new && record.bindings[binding].received {
                out.push(connected_delivery_for(
                    record,
                    connection,
                    record.bindings[binding].binder,
                    false,
                )?);
                let first_client = record
                    .connections
                    .iter()
                    .filter(|c| c.binding == binding)
                    .map(|c| crate::atms::process_tag_of(c.binder))
                    .all(|tag| tag == crate::atms::process_tag_of(connection));
                if first_client && record.bindings[binding].do_rebind {
                    out.push(bind_delivery(record, binding, true, &mut self.next_bind_seq)?);
                }
            }
            return Ok(out);
        }
        let process_name = if service_info.flags & crate::pms::FLAG_ISOLATED_PROCESS != 0 {
            format!("{}:{}", service_info.process_name, resolved.class)
        } else if service_info.process_name.is_empty() {
            resolved.package.clone()
        } else {
            service_info.process_name.clone()
        };
        let mut record = BoundService {
            package: resolved.package.clone(),
            class: resolved.class.clone(),
            process_name,
            token: token_binder.0,
            connections: Vec::new(),
            created: false,
            bindings: Vec::new(),
            owner_tag: None,
            app_thread: 0,
            host_owned: false,
        };
        record.connect(
            connection,
            auto_create,
            include_capabilities,
            waive_priority,
            intent,
        );
        let mut out = Vec::new();
        if let Some((tag, thread)) = app_thread.filter(|_| auto_create) {
            out.extend(ensure_running(
                &mut record,
                token_binder,
                tag,
                thread,
                service_info,
                app_info,
                &mut self.next_bind_seq,
            )?);
        }
        self.services.push(record);
        Ok(out)
    }

    /// Record a synthetic host-owned bind whose live binder is already known.
    pub fn bind_host_owned(
        &mut self,
        resolved: &DeclaredComponent,
        connection: u64,
        intent: &IntentFacts,
        auto_create: bool,
        binder: u64,
    ) -> Result<Vec<PendingDelivery>> {
        if connection == 0 {
            return Err(ServiceError::BadRequest {
                interface: "android.app.IActivityManager".into(),
                method: "bindService".into(),
                detail: "a null IServiceConnection cannot be bound".into(),
            });
        }
        if binder == 0 {
            return Ok(Vec::new());
        }
        self.dead_connections.retain(|c| *c != connection);
        let key = format!("{}/{}", resolved.package, resolved.class);
        if let Some(record) = self
            .services
            .iter_mut()
            .find(|s| s.host_owned && s.key() == key)
        {
            let is_new = !record.connections.iter().any(|c| c.binder == connection);
            if is_new {
                record.connections.push(ServiceConnection {
                    binder: connection,
                    auto_create,
                    binding: 0,
                    include_capabilities: false,
                    waive_priority: false,
                });
            } else if let Some(existing) = record
                .connections
                .iter_mut()
                .find(|c| c.binder == connection)
            {
                existing.auto_create |= auto_create;
            }
            record.bindings[0].binder = binder;
            let mut out = Vec::new();
            if is_new {
                out.push(connected_delivery_for(record, connection, binder, false)?);
            }
            return Ok(out);
        }
        let record = BoundService {
            package: resolved.package.clone(),
            class: resolved.class.clone(),
            process_name: resolved.package.clone(),
            token: 0,
            connections: vec![ServiceConnection {
                binder: connection,
                auto_create,
                binding: 0,
                include_capabilities: false,
                waive_priority: false,
            }],
            created: true,
            bindings: vec![IntentBinding {
                intent: intent.clone(),
                requested: true,
                has_bound: true,
                received: true,
                binder,
                do_rebind: false,
            }],
            owner_tag: None,
            app_thread: 0,
            host_owned: true,
        };
        let out = vec![connected_delivery_for(&record, connection, binder, false)?];
        self.services.push(record);
        Ok(out)
    }

    /// Release one connection from the host-owned records; true when any record changed.
    pub fn release_host_owned(&mut self, connection: u64) -> bool {
        let mut released = false;
        let mut index = 0;
        while index < self.services.len() {
            if !self.services[index].host_owned {
                index += 1;
                continue;
            }
            let before = self.services[index].connections.len();
            self.services[index]
                .connections
                .retain(|c| c.binder != connection);
            if self.services[index].connections.len() != before {
                released = true;
            }
            if self.services[index].connections.is_empty() {
                self.services.remove(index);
            } else {
                index += 1;
            }
        }
        released
    }

    /// Remove every service record of `package` and return their connection binders.
    pub fn force_stop_package(&mut self, package: &str) -> Vec<u64> {
        let mut removed = Vec::new();
        self.services.retain(|service| {
            if service.package != package {
                return true;
            }
            if service.host_owned {
                removed.extend(service.connections.iter().map(|c| c.binder));
            } else {
                removed.extend(service.connections.iter().map(|c| c.binder));
                self.retired_tokens.push(service.token);
                for connection in &service.connections {
                    if !self.dead_connections.contains(&connection.binder) {
                        self.dead_connections.push(connection.binder);
                    }
                }
            }
            false
        });
        self.starts.forget_package(package);
        removed.sort_unstable();
        removed.dedup();
        removed
    }

    /// Remove the host-owned records of `package` and return their connection binders.
    pub fn clear_host_owned(&mut self, package: &str) -> Vec<u64> {
        let mut removed = Vec::new();
        self.services.retain(|s| {
            if s.host_owned && s.package == package {
                removed.extend(s.connections.iter().map(|c| c.binder));
                false
            } else {
                true
            }
        });
        removed.sort_unstable();
        removed.dedup();
        removed
    }

    /// Remove host-owned connections owned by dead process `tag`.
    pub fn release_host_owned_client_died(&mut self, tag: u32) -> Vec<u64> {
        let mut removed = Vec::new();
        let mut index = 0;
        while index < self.services.len() {
            if !self.services[index].host_owned {
                index += 1;
                continue;
            }
            self.services[index].connections.retain(|c| {
                if crate::atms::process_tag_of(c.binder) == tag {
                    removed.push(c.binder);
                    false
                } else {
                    true
                }
            });
            if self.services[index].connections.is_empty() {
                self.services.remove(index);
            } else {
                index += 1;
            }
        }
        removed.sort_unstable();
        removed.dedup();
        removed
    }

    /// The `(package, class)` records of `package` that still wait for their
    /// process (`owner_tag` unset).
    ///
    /// Called when a process attaches: the host resolves each record's
    /// `ServiceInfo` (it owns the package manager) and then calls
    /// [`Self::assign_process`], so no lock is held across two hosts' state.
    #[must_use]
    pub fn waiting_for_process(&self, package: &str, process_name: &str) -> Vec<(String, String)> {
        self.services
            .iter()
            .filter(|s| {
                !s.host_owned
                    && s.package == package
                    && s.process_name == process_name
                    && s.owner_tag.is_none()
                    && s.connections.iter().any(|c| c.auto_create)
            })
            .map(|s| (s.package.clone(), s.class.clone()))
            .collect()
    }

    /// AOSP `realStartServiceLocked` for a record whose process just attached:
    /// deliver `scheduleCreateService` then `scheduleBindService`.
    ///
    /// This is what `ActivityManagerService.attachApplicationLocked` does for
    /// `mServices` before the app's `bindApplication` returns.
    pub fn assign_process(
        &mut self,
        tag: u32,
        app_thread: u64,
        package: &str,
        class: &str,
        service_info: &ServiceInfo,
        app_info: &AppInfo,
    ) -> Result<Vec<PendingDelivery>> {
        let Some(record) = self.services.iter_mut().find(|s| {
            !s.host_owned
                && s.package == package
                && s.class == class
                && s.owner_tag.is_none()
                && s.connections.iter().any(|c| c.auto_create)
        }) else {
            return Ok(Vec::new());
        };
        let token = BinderId(record.token);
        ensure_running(
            record,
            token,
            tag,
            app_thread,
            service_info,
            app_info,
            &mut self.next_bind_seq,
        )
    }

    /// `IActivityManager.publishService(token, intent, binder)`: the app reports
    /// the binder `Service.onBind` returned.
    ///
    /// `intent` names the binding, as `publishServiceLocked` looks it up. A
    /// binding that already has its result keeps it. A null `binder` is
    /// `connected(name, null, false)`, i.e. `onNullBinding`.
    ///
    /// Returns the `connected` deliveries for every caller of that binding. `None`
    /// when this token is not a guest-initiated bind (another subsystem owns it).
    pub fn publish_service(
        &mut self,
        token: u64,
        intent: &IntentFacts,
        binder: u64,
    ) -> Result<Option<Vec<PendingDelivery>>> {
        let Some(record) = self.by_token_mut(token) else {
            return Ok(None);
        };
        let Some(binding) = record
            .binding_of(intent)
            .filter(|index| !record.bindings[*index].received)
        else {
            return Ok(Some(Vec::new()));
        };
        record.bindings[binding].binder = binder;
        record.bindings[binding].requested = true;
        record.bindings[binding].received = true;
        record
            .connections
            .iter()
            .filter(|c| c.binding == binding)
            .map(|c| connected_delivery_for(record, c.binder, binder, false))
            .collect::<Result<Vec<_>>>()
            .map(Some)
    }

    /// `IActivityManager.unbindFinished(token, intent, doRebind)`: the app calls
    /// it only when `onUnbind` returned true. A client that bound meanwhile gets
    /// its `onRebind` now, otherwise the next client does
    /// (`unbindFinishedLocked`).
    pub fn unbind_finished(
        &mut self,
        token: u64,
        intent: &IntentFacts,
    ) -> Result<Vec<PendingDelivery>> {
        let Some(record) = self
            .services
            .iter_mut()
            .find(|s| !s.host_owned && s.token == token)
        else {
            return Ok(Vec::new());
        };
        let Some(binding) = record.binding_of(intent) else {
            return Ok(Vec::new());
        };
        if record.connections.iter().any(|c| c.binding == binding) {
            return Ok(vec![bind_delivery(
                record,
                binding,
                true,
                &mut self.next_bind_seq,
            )?]);
        }
        record.bindings[binding].do_rebind = true;
        Ok(Vec::new())
    }

    /// `unbindService(connection)`: drop one caller.
    ///
    /// The service is brought down (`bringDownServiceLocked`) when the last
    /// connection left, or when the leaving connection was a `BIND_AUTO_CREATE`
    /// one and no other `BIND_AUTO_CREATE` connection remains
    /// (`isServiceNeededLocked`). Connections still bound then hear
    /// `connected(name, null, true)` and stay registered as dead until their own
    /// `unbindService`; the app is told to unbind and stop the service.
    ///
    /// Returns the deliveries for that and the records that are gone.
    ///
    /// One `IServiceConnection` can be bound to several services (and may still
    /// be registered as dead for a service that was brought down): AOSP's
    /// `unbindServiceLocked` drops every `ConnectionRecord` of it, so all of them
    /// are released here.
    pub fn unbind(&mut self, connection: u64) -> (Vec<PendingDelivery>, Vec<BoundService>) {
        self.release_connection(connection, None)
    }

    /// `removeConnectionLocked` for every record of `connection`. `dead_client` is
    /// the process tag of a client that died: its other connections get no
    /// notices and are not kept as dead.
    fn release_connection(
        &mut self,
        connection: u64,
        dead_client: Option<u32>,
    ) -> (Vec<PendingDelivery>, Vec<BoundService>) {
        self.dead_connections.retain(|c| *c != connection);
        let mut out = Vec::new();
        let mut gone_all = Vec::new();
        while let Some(index) = self.services.iter().position(|s| {
            !s.host_owned && s.connections.iter().any(|c| c.binder == connection)
        }) {
            let (deliveries, gone) = self.release_connection_of(index, connection, dead_client);
            out.extend(deliveries);
            gone_all.extend(gone);
        }
        (out, gone_all)
    }

    fn release_connection_of(
        &mut self,
        index: usize,
        connection: u64,
        dead_client: Option<u32>,
    ) -> (Vec<PendingDelivery>, Option<BoundService>) {
        let alive = |binder: u64| dead_client != Some(crate::atms::process_tag_of(binder));
        let record = &mut self.services[index];
        let was_auto_create = record
            .connections
            .iter()
            .any(|c| c.binder == connection && c.auto_create);
        record.connections.retain(|c| c.binder != connection);
        let needed = record.connections.iter().any(|c| c.auto_create);
        let mut out = Vec::new();
        for binding in 0..record.bindings.len() {
            if !record.connections.iter().any(|c| c.binding == binding) {
                out.extend(unbind_delivery(record, binding));
            }
        }
        if !record.connections.is_empty() && !(was_auto_create && !needed) {
            return (out, None);
        }
        if self.starts.is_started(&record.package, &record.class) {
            return (out, None);
        }
        let (down, gone) = self.bring_down(index, &alive);
        out.extend(down);
        (out, Some(gone))
    }

    pub(crate) fn bring_down(
        &mut self,
        index: usize,
        alive: &dyn Fn(u64) -> bool,
    ) -> (Vec<PendingDelivery>, BoundService) {
        let record = &mut self.services[index];
        let mut out = Vec::new();
        for remaining in record.connections.iter().filter(|c| alive(c.binder)) {
            if let Ok(delivery) = connected_delivery_for(record, remaining.binder, 0, true) {
                out.push(delivery);
            }
        }
        let thread = record.app_thread;
        let mut stop_queued = false;
        if thread != 0 && record.created {
            for binding in 0..record.bindings.len() {
                out.extend(unbind_delivery(record, binding));
            }
            if let Ok(data) = request(
                SCHEDULE_STOP_SERVICE,
                vec![Value::Binder(Some(BinderId(record.token)))],
            ) {
                out.push(PendingDelivery {
                    target: BinderId(thread),
                    interface: APP_THREAD.to_string(),
                    code: SCHEDULE_STOP_SERVICE,
                    method: "scheduleStopService".into(),
                    data,
                });
                stop_queued = true;
            }
        }
        let gone = self.services.remove(index);
        self.starts.forget(&gone.package, &gone.class);
        if stop_queued {
            self.stopping_tokens.push((gone.token, gone.owner_tag));
        } else {
            self.retired_tokens.push(gone.token);
        }
        for remaining in gone.connections.iter().filter(|c| alive(c.binder)) {
            if !self.dead_connections.contains(&remaining.binder) {
                self.dead_connections.push(remaining.binder);
            }
        }
        (out, gone)
    }

    pub(crate) fn retire_stopped_token(&mut self, token: u64) {
        if let Some(index) = self.stopping_tokens.iter().position(|(t, _)| *t == token) {
            self.stopping_tokens.remove(index);
            self.retired_tokens.push(token);
        }
    }

    pub(crate) fn retire_tokens_of_process(&mut self, tag: u32) {
        let mut index = 0;
        while index < self.stopping_tokens.len() {
            if self.stopping_tokens[index].1 == Some(tag) {
                let (token, _) = self.stopping_tokens.remove(index);
                self.retired_tokens.push(token);
            } else {
                index += 1;
            }
        }
    }

    pub fn take_retired_tokens(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.retired_tokens)
    }

    /// A process died.
    ///
    /// * Every caller of a service it hosted hears `connected(name, null, true)`
    ///   (which `LoadedApk` maps to `onServiceDisconnected`), the record goes, and
    ///   the callers stay registered as dead until their own `unbindService`.
    /// * Every connection it held as a client is removed like
    ///   `ActiveServices.removeConnectionLocked` does when a client dies
    ///   (`cleanUpApplicationRecordLocked`): a service nobody needs any more is
    ///   brought down, and connections kept as dead for it are forgotten.
    ///
    /// Returns the deliveries and the connection binders the table no longer
    /// holds, whose host reference the caller must release.
    pub fn process_died(&mut self, tag: u32) -> Result<(Vec<PendingDelivery>, Vec<u64>)> {
        let held_by_client = |services: &Self| -> Vec<u64> {
            let mut out: Vec<u64> = services
                .connection_binders()
                .into_iter()
                .filter(|b| crate::atms::process_tag_of(*b) == tag)
                .collect();
            out.sort_unstable();
            out.dedup();
            out
        };
        let candidates = held_by_client(self);
        let mut out = Vec::new();
        let mut index = 0;
        while index < self.services.len() {
            if self.services[index].host_owned || self.services[index].owner_tag != Some(tag) {
                index += 1;
                continue;
            }
            let mut record = self.services.remove(index);
            record
                .connections
                .retain(|c| crate::atms::process_tag_of(c.binder) != tag);
            out.extend(connected_deliveries(&record, 0, true)?);
            self.retired_tokens.push(record.token);
            for remaining in &record.connections {
                if !self.dead_connections.contains(&remaining.binder) {
                    self.dead_connections.push(remaining.binder);
                }
            }
        }
        for connection in &candidates {
            out.extend(self.release_connection(*connection, Some(tag)).0);
        }
        self.dead_connections
            .retain(|c| crate::atms::process_tag_of(*c) != tag);
        self.retire_tokens_of_process(tag);
        let released = candidates
            .into_iter()
            .filter(|c| !self.holds_connection(*c))
            .collect();
        Ok((out, released))
    }

    /// Every connection binder the table still holds (the host's reference
    /// ledger releases them on session teardown).
    #[must_use]
    pub fn connection_binders(&self) -> Vec<u64> {
        let mut out: Vec<u64> = self
            .services
            .iter()
            .flat_map(|s| s.connections.iter().map(|c| c.binder))
            .chain(self.dead_connections.iter().copied())
            .collect();
        out.sort_unstable();
        out.dedup();
        out
    }
}

/// AOSP `realStartServiceLocked`: create the service (once), then bind it.
pub(crate) fn ensure_running(
    record: &mut BoundService,
    token_binder: BinderId,
    tag: u32,
    thread: u64,
    service_info: &ServiceInfo,
    app_info: &AppInfo,
    next_bind_seq: &mut i64,
) -> Result<Vec<PendingDelivery>> {
    let mut out = Vec::new();
    record.owner_tag = Some(tag);
    record.app_thread = thread;
    if thread == 0 {
        return Ok(out);
    }
    if !record.created {
        let data = request(
            SCHEDULE_CREATE_SERVICE,
            vec![
                Value::Binder(Some(token_binder)),
                Value::Parcelable(service_info.to_parcelable(app_info)),
                Value::Parcelable(default_compat_info()),
                Value::Int(PROCESS_STATE_TOP),
            ],
        )?;
        out.push(PendingDelivery {
            target: BinderId(thread),
            interface: APP_THREAD.to_string(),
            code: SCHEDULE_CREATE_SERVICE,
            method: "scheduleCreateService".into(),
            data,
        });
        record.created = true;
    }
    for binding in 0..record.bindings.len() {
        if !record.bindings[binding].requested
            && record.connections.iter().any(|c| c.binding == binding)
        {
            out.push(bind_delivery(record, binding, false, next_bind_seq)?);
        }
    }
    Ok(out)
}

/// AOSP `requestServiceBindingLocked`: `scheduleBindService` for one binding,
/// which runs `onBind`, or `onRebind` when `rebind` is set.
fn bind_delivery(
    record: &mut BoundService,
    binding: usize,
    rebind: bool,
    next_bind_seq: &mut i64,
) -> Result<PendingDelivery> {
    let seq = *next_bind_seq;
    let data = request(
        SCHEDULE_BIND_SERVICE,
        vec![
            Value::Binder(Some(BinderId(record.token))),
            Value::Parcelable(record.bindings[binding].intent.to_parcelable()),
            Value::Bool(rebind),
            Value::Int(PROCESS_STATE_TOP),
            Value::Long(seq),
        ],
    )?;
    *next_bind_seq += 1;
    let bound = &mut record.bindings[binding];
    bound.requested = true;
    bound.has_bound = true;
    bound.do_rebind = false;
    Ok(PendingDelivery {
        target: BinderId(record.app_thread),
        interface: APP_THREAD.to_string(),
        code: SCHEDULE_BIND_SERVICE,
        method: "scheduleBindService".into(),
        data,
    })
}

/// `scheduleUnbindService` for one binding, or `None` when the app has nothing
/// to unbind. The binder stays published: `onBind` does not run again for the
/// same Intent while the service lives.
fn unbind_delivery(record: &mut BoundService, binding: usize) -> Option<PendingDelivery> {
    if record.app_thread == 0 || !record.bindings[binding].has_bound {
        return None;
    }
    record.bindings[binding].has_bound = false;
    record.bindings[binding].do_rebind = false;
    let data = request(
        SCHEDULE_UNBIND_SERVICE,
        vec![
            Value::Binder(Some(BinderId(record.token))),
            Value::Parcelable(record.bindings[binding].intent.to_parcelable()),
        ],
    )
    .ok()?;
    Some(PendingDelivery {
        target: BinderId(record.app_thread),
        interface: APP_THREAD.to_string(),
        code: SCHEDULE_UNBIND_SERVICE,
        method: "scheduleUnbindService".into(),
        data,
    })
}

fn connected_delivery_for(
    record: &BoundService,
    connection_binder: u64,
    binder: u64,
    dead: bool,
) -> Result<PendingDelivery> {
    let mut data = Parcel::new();
    data.write_interface_token(SERVICE_CONNECTION)
        .map_err(|e| ServiceError::Internal(format!("connected: token: {e}")))?;
    data.write_int32(1);
    crate::parcelable::write_payload(&mut data, &component_name(
        &record.package,
        crate::ams::declared_service_class(&record.class),
    ))
        .map_err(|e| ServiceError::Internal(format!("connected: component: {e}")))?;
    data.write_strong_binder(BinderId(binder));
    data.write_int32(i32::from(dead));
    Ok(PendingDelivery {
        target: BinderId(connection_binder),
        interface: SERVICE_CONNECTION.to_string(),
        code: CONNECTED,
        method: "connected".into(),
        data,
    })
}

fn connected_deliveries(
    record: &BoundService,
    binder: u64,
    dead: bool,
) -> Result<Vec<PendingDelivery>> {
    let mut out = Vec::with_capacity(record.connections.len());
    for connection in &record.connections {
        out.push(connected_delivery_for(
            record,
            connection.binder,
            binder,
            dead,
        )?);
    }
    Ok(out)
}

/// `android.content.ComponentName` in `writeToParcel` order.
fn component_name(package: &str, class: &str) -> Parcelable {
    Parcelable::ordered(
        "android.content.ComponentName",
        vec![
            Value::Str8(Some(package.to_string())),
            Value::Str8(Some(class.to_string())),
        ],
    )
}

/// `CompatibilityInfo`'s default instance (four scalars, both scales 1.0).
pub(crate) fn default_compat_info() -> Parcelable {
    Parcelable::ordered(
        "android.content.res.CompatibilityInfo",
        vec![
            Value::Int(0),     // compatibilityFlags (DEFAULT)
            Value::Int(160),   // applicationDensity (DENSITY_DEFAULT)
            Value::Float(1.0), // applicationScale
            Value::Float(1.0), // applicationInvertedScale
        ],
    )
}

/// A `PendingDelivery` payload for an `IApplicationThread` call.
pub(crate) fn request(code: u32, args: Vec<Value>) -> Result<Parcel> {
    let method =
        raydo_aidl::lookup(APP_THREAD, code).ok_or_else(|| ServiceError::UnsupportedAndroidApi {
            interface: APP_THREAD.to_string(),
            code,
            method: format!("code {code}"),
        })?;
    crate::codec::build_request(APP_THREAD, method, &args)
}

/// The opaque `ServiceRecord.token` (AOSP's system_server-side `Binder`).
///
/// A service token is a *handle*, not an interface: the framework passes it back
/// in `publishService`/`serviceDoneExecuting` and never transacts on it. It is
/// still a real host node, so a transaction addressed to it fails with a
/// structured `UNSUPPORTED_ANDROID_API` naming the method instead of reaching
/// whatever object reused the id.
pub struct ServiceToken;

impl crate::host::ServiceObject for ServiceToken {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[crate::value::Value],
    ) -> Result<crate::host::CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service_info() -> (ServiceInfo, AppInfo) {
        (
            ServiceInfo {
                name: "dev.acos.fixtures.procb.EchoService".into(),
                package_name: "dev.acos.fixtures.procb".into(),
                process_name: "dev.acos.fixtures.procb".into(),
                permission: String::new(),
                exported: true,
                enabled: true,
                flags: 0,
                foreground_service_type: 0,
                meta_data: Vec::new(),
                attribution_tags: None,
            },
            AppInfo::hello_views_fallback(std::path::Path::new("/data/app/proc-b.apk")),
        )
    }

    fn facts() -> IntentFacts {
        let mut facts = IntentFacts::default();
        facts.component = Some((
            "dev.acos.fixtures.procb".into(),
            "dev.acos.fixtures.procb.EchoService".into(),
        ));
        facts
    }

    #[test]
    fn a_cross_process_bind_schedules_create_then_bind_and_answers_connected() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        // B is already attached as process 1.
        let out = services
            .bind(
                &resolved,
                BinderId(0x0000_0200_0000_0001),
                /* connection */ 0x0000_0001_0000_0007,
                &facts(),
                &info,
                &app,
                Some((1, 0x0000_0001_0000_0002)),
                true,
            )
            .expect("bind");
        assert_eq!(out.len(), 2, "scheduleCreateService + scheduleBindService");
        assert_eq!(out[0].code, SCHEDULE_CREATE_SERVICE);
        assert_eq!(out[1].code, SCHEDULE_BIND_SERVICE);
        assert_eq!(out[0].target.0, 0x0000_0001_0000_0002);

        // The app publishes the binder it made in its own process.
        let service_binder = 0x0000_0001_0000_0009;
        let connected = services
            .publish_service(0x0000_0200_0000_0001, &facts(), service_binder)
            .expect("publish")
            .expect("a guest bind owns this token");
        assert_eq!(connected.len(), 1);
        assert_eq!(connected[0].target.0, 0x0000_0001_0000_0007);
        assert_eq!(connected[0].interface, SERVICE_CONNECTION);
        let bytes = connected[0].data.marshall();
        // The component name is a `String16` (UTF-16LE), so search the encoded
        // form: the payload really carries this package/class pair.
        let mut utf16 = Vec::new();
        for unit in "dev.acos.fixtures.procb".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(
            bytes.windows(utf16.len()).any(|w| w == utf16),
            "the connected parcel names the service's package"
        );
    }

    #[test]
    fn a_bind_to_an_unattached_package_waits_for_its_attach() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        let out = services
            .bind(
                &resolved,
                BinderId(0x0000_0200_0000_0002),
                0x0000_0001_0000_0008,
                &facts(),
                &info,
                &app,
                None,
                true,
            )
            .expect("bind");
        assert!(
            out.is_empty(),
            "nothing to deliver before the process exists"
        );
        assert_eq!(
            services.waiting_for_process("dev.acos.fixtures.procb", "dev.acos.fixtures.procb"),
            vec![(
                "dev.acos.fixtures.procb".to_string(),
                "dev.acos.fixtures.procb.EchoService".to_string()
            )]
        );
        let (info, app) = service_info();
        let flushed = services
            .assign_process(
                1,
                0x0000_0001_0000_0002,
                "dev.acos.fixtures.procb",
                "dev.acos.fixtures.procb.EchoService",
                &info,
                &app,
            )
            .expect("flush");
        assert_eq!(flushed.len(), 2);
    }

    #[test]
    fn isolated_service_bind_waits_only_for_its_own_process_name() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (mut info, app) = service_info();
        info.name = "dev.acos.fixtures.procb.IsolatedService".into();
        info.flags = crate::pms::FLAG_ISOLATED_PROCESS;
        let mut resolved = resolved();
        resolved.class = "dev.acos.fixtures.procb.IsolatedService".into();
        let mut isolated_facts = IntentFacts::default();
        isolated_facts.component = Some((
            "dev.acos.fixtures.procb".into(),
            "dev.acos.fixtures.procb.IsolatedService".into(),
        ));
        let out = services
            .bind(
                &resolved,
                BinderId(0x0000_0200_0000_0003),
                0x0000_0001_0000_0009,
                &isolated_facts,
                &info,
                &app,
                None,
                true,
            )
            .expect("bind");
        assert!(out.is_empty());
        let isolated_name =
            "dev.acos.fixtures.procb:dev.acos.fixtures.procb.IsolatedService";
        assert!(services
            .waiting_for_process("dev.acos.fixtures.procb", "dev.acos.fixtures.procb")
            .is_empty());
        assert_eq!(
            services.waiting_for_process("dev.acos.fixtures.procb", isolated_name),
            vec![(
                "dev.acos.fixtures.procb".to_string(),
                "dev.acos.fixtures.procb.IsolatedService".to_string()
            )]
        );
        let flushed = services
            .assign_process(
                2,
                0x0000_0002_0000_0002,
                "dev.acos.fixtures.procb",
                "dev.acos.fixtures.procb.IsolatedService",
                &info,
                &app,
            )
            .expect("assign");
        assert_eq!(
            flushed
                .iter()
                .map(|delivery| delivery.code)
                .collect::<Vec<_>>(),
            vec![SCHEDULE_CREATE_SERVICE, SCHEDULE_BIND_SERVICE]
        );
        assert!(flushed
            .iter()
            .all(|delivery| delivery.target.0 == 0x0000_0002_0000_0002));
    }

    #[test]
    fn a_dead_process_disconnects_its_callers() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        services
            .bind(
                &resolved,
                BinderId(0x0000_0200_0000_0003),
                0x0000_0001_0000_0007,
                &facts(),
                &info,
                &app,
                Some((1, 0x0000_0001_0000_0002)),
                true,
            )
            .expect("bind");
        let (out, _) = services.process_died(1).expect("death");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].target.0, 0x0000_0001_0000_0007);
        // dead = true is the last int of the `connected` parcel.
        let bytes = out[0].data.marshall();
        assert_eq!(bytes[bytes.len() - 4..], [1, 0, 0, 0]);
        assert!(services.services.is_empty());
    }

    #[test]
    fn unbind_schedules_unbind_and_stop_for_the_last_connection() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        services
            .bind(
                &resolved,
                BinderId(0x0000_0200_0000_0004),
                0x0000_0001_0000_0007,
                &facts(),
                &info,
                &app,
                Some((1, 0x0000_0001_0000_0002)),
                true,
            )
            .expect("bind");
        let (deliveries, gone) = services.unbind(0x0000_0001_0000_0007);
        assert_eq!(
            deliveries.len(),
            2,
            "scheduleUnbindService + scheduleStopService for the last connection"
        );
        assert_eq!(deliveries[0].code, SCHEDULE_UNBIND_SERVICE);
        assert_eq!(deliveries[1].code, SCHEDULE_STOP_SERVICE);
        assert_eq!(gone.len(), 1);
        assert!(services.services.is_empty());
    }

    #[test]
    fn the_table_is_disabled_for_the_in_process_runtime() {
        let mut services = HostServices::new();
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        let out = services
            .bind(
                &resolved,
                BinderId(0x0000_0200_0000_0005),
                0x0000_0001_0000_0007,
                &facts(),
                &info,
                &app,
                Some((1, 0x0000_0001_0000_0002)),
                true,
            )
            .expect("bind");
        assert!(out.is_empty(), "the VM runtime owns its own binds");
        assert!(services.services.is_empty());
    }

    #[test]
    fn same_process_implicit_bind_preserves_action_and_delivers_connected_and_unbind() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        let mut implicit = IntentFacts::default();
        implicit.action = Some("dev.acos.fixtures.procb.ECHO".into());
        implicit.package = Some("dev.acos.fixtures.procb".into());
        let app_thread = 0x0000_0001_0000_0002;
        let connection = 0x0000_0001_0000_0007;
        let token = BinderId(0x0000_0200_0000_0010);
        let out = services
            .bind(
                &resolved,
                token,
                connection,
                &implicit,
                &info,
                &app,
                Some((0, app_thread)),
                true,
            )
            .expect("bind");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].code, SCHEDULE_CREATE_SERVICE);
        assert_eq!(out[1].code, SCHEDULE_BIND_SERVICE);
        assert_eq!(out[0].target.0, app_thread);
        assert_eq!(out[1].target.0, app_thread);
        let action_bytes = "dev.acos.fixtures.procb.ECHO".as_bytes();
        assert!(out[1]
            .data
            .marshall()
            .windows(action_bytes.len())
            .any(|w| w == action_bytes));
        let service_binder = 0x0000_0001_0000_0009;
        let connected = services
            .publish_service(token.0, &implicit, service_binder)
            .expect("publish")
            .expect("owned");
        assert_eq!(connected.len(), 1);
        assert_eq!(connected[0].target.0, connection);
        let (unbind_deliveries, gone) = services.unbind(connection);
        assert_eq!(unbind_deliveries.len(), 2);
        assert_eq!(unbind_deliveries[0].code, SCHEDULE_UNBIND_SERVICE);
        assert_eq!(unbind_deliveries[1].code, SCHEDULE_STOP_SERVICE);
        assert_eq!(gone.len(), 1);
        assert!(services.services.is_empty());
    }

    #[test]
    fn second_caller_on_published_service_gets_connected_immediately() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        let app_thread = 0x0000_0001_0000_0002;
        let conn1 = 0x0000_0001_0000_0007;
        let conn2 = 0x0000_0001_0000_0008;
        let token1 = BinderId(0x0000_0200_0000_0011);
        let token2 = BinderId(0x0000_0200_0000_0012);
        let first = services
            .bind(
                &resolved,
                token1,
                conn1,
                &facts(),
                &info,
                &app,
                Some((0, app_thread)),
                true,
            )
            .expect("bind 1");
        assert_eq!(first.len(), 2);
        let service_binder = 0x0000_0001_0000_0009;
        let _ = services
            .publish_service(token1.0, &facts(), service_binder)
            .expect("publish")
            .expect("owned");
        let second = services
            .bind(
                &resolved,
                token2,
                conn2,
                &facts(),
                &info,
                &app,
                Some((0, app_thread)),
                true,
            )
            .expect("bind 2");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].method, "connected");
        assert_eq!(second[0].target.0, conn2);
        assert!(services.holds_connection(conn1));
        assert!(services.holds_connection(conn2));
        let (d1, g1) = services.unbind(conn1);
        assert!(d1.is_empty());
        assert!(g1.is_empty());
        assert!(!services.holds_connection(conn1));
        assert!(services.holds_connection(conn2));
        let (d2, g2) = services.unbind(conn2);
        assert_eq!(d2.len(), 2);
        assert_eq!(g2.len(), 1);
        assert!(!services.holds_connection(conn2));
    }

    #[test]
    fn second_bind_when_attaching_reuses_original_service_token() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let resolved = DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        let token1 = BinderId(0x0000_0200_0000_0021);
        let token2 = BinderId(0x0000_0200_0000_0022);
        let conn1 = 0x0000_0001_0000_0007;
        let conn2 = 0x0000_0001_0000_0008;
        assert!(services
            .bind(&resolved, token1, conn1, &facts(), &info, &app, None, true)
            .expect("bind 1")
            .is_empty());
        let app_thread = 0x0000_0002_0000_0002;
        let out = services
            .bind(
                &resolved,
                token2,
                conn2,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                true,
            )
            .expect("bind 2");
        assert_eq!(out.len(), 2);
        let mut parcel = out[0].data.clone();
        parcel.set_data_position(0);
        parcel.enforce_interface(APP_THREAD).expect("interface");
        assert_eq!(parcel.read_strong_binder().expect("token"), Some(token1));
        let connected = services
            .publish_service(token1.0, &facts(), 0x0000_0002_0000_0009)
            .expect("publish")
            .expect("owned");
        assert_eq!(connected.len(), 2);
    }

    fn resolved() -> DeclaredComponent {
        DeclaredComponent {
            package: "dev.acos.fixtures.procb".into(),
            class: "dev.acos.fixtures.procb.EchoService".into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        }
    }

    #[test]
    fn a_bind_without_auto_create_creates_nothing_and_waits_for_no_process() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let token = BinderId(0x0000_0200_0000_0030);
        let out = services
            .bind(
                &resolved(),
                token,
                0x0000_0001_0000_0007,
                &facts(),
                &info,
                &app,
                Some((1, 0x0000_0001_0000_0002)),
                false,
            )
            .expect("bind");
        assert!(
            out.is_empty(),
            "no create, no bind without BIND_AUTO_CREATE"
        );
        assert!(services.holds_connection(0x0000_0001_0000_0007));
        assert!(!services.services[0].created);
        assert!(services
            .waiting_for_process("dev.acos.fixtures.procb", "dev.acos.fixtures.procb")
            .is_empty());
        let flushed = services
            .assign_process(
                1,
                0x0000_0001_0000_0002,
                "dev.acos.fixtures.procb",
                "dev.acos.fixtures.procb.EchoService",
                &info,
                &app,
            )
            .expect("assign");
        assert!(
            flushed.is_empty(),
            "a process attach does not create it either"
        );
    }

    #[test]
    fn an_auto_create_bind_brings_up_a_service_a_plain_bind_was_waiting_on() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let app_thread = 0x0000_0001_0000_0002;
        let plain = 0x0000_0001_0000_0007;
        let auto = 0x0000_0001_0000_0008;
        let token = BinderId(0x0000_0200_0000_0031);
        services
            .bind(
                &resolved(),
                token,
                plain,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                false,
            )
            .expect("plain bind");
        let out = services
            .bind(
                &resolved(),
                BinderId(0x0000_0200_0000_0032),
                auto,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                true,
            )
            .expect("auto bind");
        assert_eq!(out.len(), 2, "scheduleCreateService + scheduleBindService");
        assert_eq!(out[0].code, SCHEDULE_CREATE_SERVICE);
        assert_eq!(out[1].code, SCHEDULE_BIND_SERVICE);
        let connected = services
            .publish_service(token.0, &facts(), 0x0000_0001_0000_0009)
            .expect("publish")
            .expect("owned");
        let mut targets: Vec<u64> = connected.iter().map(|d| d.target.0).collect();
        targets.sort_unstable();
        assert_eq!(
            targets,
            vec![plain, auto],
            "both connections hear connected"
        );
    }

    #[test]
    fn the_last_auto_create_unbind_brings_the_service_down_and_disconnects_the_plain_bind() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let app_thread = 0x0000_0001_0000_0002;
        let plain = 0x0000_0001_0000_0007;
        let auto = 0x0000_0001_0000_0008;
        let token = BinderId(0x0000_0200_0000_0033);
        services
            .bind(
                &resolved(),
                token,
                plain,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                false,
            )
            .expect("plain bind");
        services
            .bind(
                &resolved(),
                token,
                auto,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                true,
            )
            .expect("auto bind");
        services
            .publish_service(token.0, &facts(), 0x0000_0001_0000_0009)
            .expect("publish");

        let (deliveries, gone) = services.unbind(plain);
        assert!(
            deliveries.is_empty(),
            "a plain connection never keeps or stops it"
        );
        assert!(gone.is_empty());

        services
            .bind(
                &resolved(),
                token,
                plain,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                false,
            )
            .expect("plain bind again");
        let (deliveries, gone) = services.unbind(auto);
        assert_eq!(
            deliveries.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![CONNECTED, SCHEDULE_UNBIND_SERVICE, SCHEDULE_STOP_SERVICE]
        );
        assert_eq!(deliveries[0].target.0, plain);
        let bytes = deliveries[0].data.marshall();
        assert_eq!(bytes[bytes.len() - 4..], [1, 0, 0, 0], "dead = true");
        assert_eq!(gone.len(), 1);
        assert!(services.services.is_empty());
        assert!(
            services.holds_connection(plain),
            "the dead connection stays registered until its own unbindService"
        );
        let (later, none) = services.unbind(plain);
        assert!(later.is_empty() && none.is_empty());
        assert!(!services.holds_connection(plain));
    }

    fn resolved_class(class: &str) -> DeclaredComponent {
        DeclaredComponent {
            class: class.into(),
            ..resolved()
        }
    }

    /// A guest binder of client process `tag`: bit 32 marks a guest binder, bits
    /// 34..40 the process (the peer's `PROC_SHIFT`).
    fn client_binder(tag: u64, n: u64) -> u64 {
        (1 << 32) | (tag << 34) | n
    }

    fn is_dead_notice(d: &PendingDelivery) -> bool {
        let bytes = d.data.marshall();
        d.method == "connected" && bytes[bytes.len() - 4..] == [1, 0, 0, 0]
    }

    #[test]
    fn rebinding_a_connection_with_auto_create_brings_the_service_up() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let app_thread = 0x0000_0001_0000_0002;
        let connection = client_binder(0, 7);
        let token = BinderId(0x0000_0200_0000_0040);
        let first = services
            .bind(
                &resolved(),
                token,
                connection,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                false,
            )
            .expect("plain bind");
        assert!(first.is_empty());
        let rebound = services
            .bind(
                &resolved(),
                token,
                connection,
                &facts(),
                &info,
                &app,
                Some((1, app_thread)),
                true,
            )
            .expect("auto bind of the same connection");
        assert_eq!(
            rebound.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![SCHEDULE_CREATE_SERVICE, SCHEDULE_BIND_SERVICE],
            "the same connection now keeps the service up"
        );
        assert!(services.services[0].connections[0].auto_create);
        assert_eq!(services.services[0].connections.len(), 1);
        let (down, gone) = services.unbind(connection);
        assert_eq!(
            down.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![SCHEDULE_UNBIND_SERVICE, SCHEDULE_STOP_SERVICE]
        );
        assert_eq!(gone.len(), 1);
    }

    #[test]
    fn rebinding_with_auto_create_before_the_process_exists_waits_for_its_attach() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let connection = client_binder(0, 7);
        let token = BinderId(0x0000_0200_0000_0041);
        services
            .bind(
                &resolved(),
                token,
                connection,
                &facts(),
                &info,
                &app,
                None,
                false,
            )
            .expect("plain bind");
        assert!(services
            .waiting_for_process("dev.acos.fixtures.procb", "dev.acos.fixtures.procb")
            .is_empty());
        services
            .bind(
                &resolved(),
                token,
                connection,
                &facts(),
                &info,
                &app,
                None,
                true,
            )
            .expect("auto bind of the same connection");
        assert_eq!(
            services
                .waiting_for_process("dev.acos.fixtures.procb", "dev.acos.fixtures.procb")
                .len(),
            1
        );
        let flushed = services
            .assign_process(
                1,
                0x0000_0001_0000_0002,
                "dev.acos.fixtures.procb",
                "dev.acos.fixtures.procb.EchoService",
                &info,
                &app,
            )
            .expect("assign");
        assert_eq!(flushed.len(), 2);
    }

    #[test]
    fn unbind_reaches_a_live_service_even_when_the_connection_is_dead_for_another() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let thread = Some((1, 0x0000_0001_0000_0002));
        let (s1, s2) = (
            resolved_class("dev.acos.fixtures.procb.S1"),
            resolved_class("dev.acos.fixtures.procb.S2"),
        );
        let shared = client_binder(0, 7);
        let keeper = client_binder(0, 8);
        services
            .bind(
                &s1,
                BinderId(0x0000_0200_0000_0050),
                keeper,
                &facts(),
                &info,
                &app,
                thread,
                true,
            )
            .expect("s1 auto");
        services
            .bind(
                &s1,
                BinderId(0x0000_0200_0000_0050),
                shared,
                &facts(),
                &info,
                &app,
                thread,
                false,
            )
            .expect("s1 plain");
        services
            .bind(
                &s2,
                BinderId(0x0000_0200_0000_0051),
                shared,
                &facts(),
                &info,
                &app,
                thread,
                true,
            )
            .expect("s2 auto");
        let (down, gone) = services.unbind(keeper);
        assert!(down.iter().any(is_dead_notice), "shared hears s1 died");
        assert_eq!(gone.len(), 1);
        assert!(services.holds_connection(shared));

        let (down, gone) = services.unbind(shared);
        assert_eq!(
            down.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![SCHEDULE_UNBIND_SERVICE, SCHEDULE_STOP_SERVICE],
            "the live service s2 is unbound and stopped"
        );
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].class, "dev.acos.fixtures.procb.S2");
        assert!(services.services.is_empty());
        assert!(!services.holds_connection(shared));
    }

    #[test]
    fn unbind_releases_every_service_a_connection_is_bound_to() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let thread = Some((1, 0x0000_0001_0000_0002));
        let shared = client_binder(0, 7);
        for (n, class) in ["dev.acos.fixtures.procb.S1", "dev.acos.fixtures.procb.S2"]
            .into_iter()
            .enumerate()
        {
            services
                .bind(
                    &resolved_class(class),
                    BinderId(0x0000_0200_0000_0060 + n as u64),
                    shared,
                    &facts(),
                    &info,
                    &app,
                    thread,
                    true,
                )
                .expect("bind");
        }
        let (down, gone) = services.unbind(shared);
        assert_eq!(down.len(), 4, "unbind + stop for each of the two services");
        assert_eq!(gone.len(), 2);
        assert!(services.services.is_empty());
    }

    #[test]
    fn a_dead_client_drops_its_connection_and_brings_an_unneeded_service_down() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let thread = Some((1, 0x0000_0001_0000_0002));
        let dying_auto = client_binder(2, 7);
        let survivor_plain = client_binder(3, 8);
        let token = BinderId(0x0000_0200_0000_0070);
        services
            .bind(
                &resolved(),
                token,
                dying_auto,
                &facts(),
                &info,
                &app,
                thread,
                true,
            )
            .expect("auto");
        services
            .bind(
                &resolved(),
                token,
                survivor_plain,
                &facts(),
                &info,
                &app,
                thread,
                false,
            )
            .expect("plain");
        services
            .publish_service(token.0, &facts(), 0x0000_0001_0000_0009)
            .expect("publish");

        let (out, released) = services.process_died(2).expect("client death");
        assert_eq!(
            out.iter().map(|d| d.code).collect::<Vec<_>>(),
            vec![CONNECTED, SCHEDULE_UNBIND_SERVICE, SCHEDULE_STOP_SERVICE]
        );
        assert_eq!(out[0].target.0, survivor_plain);
        assert!(is_dead_notice(&out[0]));
        assert_eq!(released, vec![dying_auto]);
        assert!(services.services.is_empty());
        assert!(
            services.holds_connection(survivor_plain),
            "dead until its own unbind"
        );
        assert!(!services.holds_connection(dying_auto));
    }

    #[test]
    fn a_dead_client_leaves_a_service_another_client_still_keeps_up() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let thread = Some((1, 0x0000_0001_0000_0002));
        let dying = client_binder(2, 7);
        let staying = client_binder(3, 8);
        let token = BinderId(0x0000_0200_0000_0071);
        services
            .bind(
                &resolved(),
                token,
                dying,
                &facts(),
                &info,
                &app,
                thread,
                true,
            )
            .expect("dying");
        services
            .bind(
                &resolved(),
                token,
                staying,
                &facts(),
                &info,
                &app,
                thread,
                true,
            )
            .expect("staying");
        let (out, released) = services.process_died(2).expect("client death");
        assert!(out.is_empty(), "the service is still needed: {out:?}");
        assert_eq!(released, vec![dying]);
        assert_eq!(services.services.len(), 1);
        assert!(services.holds_connection(staying));
    }

    #[test]
    fn a_dead_client_forgets_connections_kept_dead_for_it() {
        let mut services = HostServices::new();
        services.enabled = true;
        let (info, app) = service_info();
        let thread = Some((1, 0x0000_0001_0000_0002));
        let auto = client_binder(3, 8);
        let plain_of_dying = client_binder(2, 7);
        let token = BinderId(0x0000_0200_0000_0072);
        services
            .bind(
                &resolved(),
                token,
                auto,
                &facts(),
                &info,
                &app,
                thread,
                true,
            )
            .expect("auto");
        services
            .bind(
                &resolved(),
                token,
                plain_of_dying,
                &facts(),
                &info,
                &app,
                thread,
                false,
            )
            .expect("plain");
        let _ = services.unbind(auto);
        assert!(
            services.holds_connection(plain_of_dying),
            "dead, not yet unbound"
        );
        let (out, released) = services.process_died(2).expect("client death");
        assert!(out.is_empty());
        assert_eq!(released, vec![plain_of_dying]);
        assert!(!services.holds_connection(plain_of_dying));
        assert!(services.connection_binders().is_empty());
    }
}
