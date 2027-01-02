//! The `raydo-runtime` Binder transport: real framework `transact` ->
//! in-process [`ServiceHost`] dispatch, and the reverse `Binder.execTransact`
//! delivery.
//!
//! `android.os.BinderProxy.transactNative` calls
//! [`ServiceTransport::transact`] with the request `Parcel` bytes. This module
//! owns:
//!
//! * the `ServiceHost` (shared with the [`crate::Runtime`] so tests and the
//!   scenario runner can inspect/register services),
//! * the Java `IBinder` <-> `BinderId` mapping (a local `Binder` keeps its
//!   `mObject` id; a service id materialises as a real `android.os.BinderProxy`),
//! * the per-call caller identity pushed for `Binder.getCallingUid/Pid`,
//! * conversion of the host's [`PendingDelivery`]s into the
//!   [`BinderDelivery`]s the VM runs back through `Binder.execTransact`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use raydo_parcel::binder::BinderId;
use raydo_parcel::registry::{pop_calling_identity, push_calling_identity};
use raydo_parcel::Parcel;
use raydo_services::ServiceHost;
use raydo_vm::heap::{Handle, NULL};
use raydo_vm::javabridge::JavaValue;
use raydo_vm::natives::binder::{BinderDelivery, BinderTransport};
use raydo_vm::Vm;

/// The Raydo Binder transport, backed by an in-process [`ServiceHost`].
pub struct ServiceTransport {
    host: Rc<RefCell<ServiceHost>>,
    /// The `IServiceManager` binder (`BinderInternal.getContextObject`).
    context: BinderId,
    /// Identity reported to `Binder.getCallingUid/Pid` inside a handler.
    uid: u32,
    pid: i32,
    /// App-side Java `Binder` handles, keyed by their `mObject` id.
    ///
    /// Interior mutability keeps `BinderTransport` `&self`-based, which is what
    /// lets a nested binder transaction (a provider calling
    /// `notifyChange`, for example) re-enter the transport.
    locals: RefCell<HashMap<u64, Handle>>,
    /// Materialised `BinderProxy` objects, so identity round-trips.
    proxies: RefCell<HashMap<u64, Handle>>,
}

impl core::fmt::Debug for ServiceTransport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ServiceTransport")
            .field("context", &self.context)
            .field("uid", &self.uid)
            .field("pid", &self.pid)
            .field("locals", &self.locals.borrow().len())
            .field("proxies", &self.proxies.borrow().len())
            .finish()
    }
}

/// Maximum entries in the identity caches below. They exist so binder identity
/// round-trips; on overflow one entry is evicted, and `binder_object` then
/// re-materialises a `BinderProxy` for the id (transactions still route by id),
/// so a long-lived session cannot grow them without bound (W94-A #10).
const MAX_BINDER_IDENTITIES: usize = 8192;

/// BINDERREF4: is the binder rooting trace on? (`RAYDO_BINDER_TRACE=1`)
///
/// The guest-side rooting of a Java `Binder` is the Raydo counterpart of
/// libbinder's `JavaBBinder` global reference, and it used to be invisible: the
/// only record that a callback's Java object had been rooted was internal VM
/// state. With the flag set, every export and every new `native_roots` entry is
/// written to the VM log sink (tag `raydo-binder`), so `raydo logs` shows the
/// exact point a callback object became a GC root — the line an agent needs to
/// tell "the object was never rooted on this path" from "the object was
/// collected anyway".
fn binder_trace() -> bool {
    // Read every time (an export is rare): the flag must be switchable inside a
    // test, and it is read by the same process that writes the line.
    std::env::var_os("RAYDO_BINDER_TRACE").is_some()
}

/// Write the export line into the VM log sink (tag `raydo-binder`).
///
/// Separate from the env check so a test can assert the sink record without a
/// live VM: `binder_id_of` calls this for every Java `Binder` it maps.
pub fn trace_export(id: u64, handle: Handle) {
    raydo_vm::natives::os_log::push_record(3, "raydo-binder", &binder_export_line(id, handle), 0);
}

/// The log line for one `BinderTransport::binder_id_of` export.
///
/// `id` is the wire identity the parcel carries, `handle` the Java `Binder`
/// object that is now a bridge root. Kept as a pure function so the format is
/// testable without a live VM.
#[must_use]
pub fn binder_export_line(id: u64, handle: Handle) -> String {
    format!("export bind id={id} handle={handle} rooted=strong")
}

/// Insert into `map`, evicting one arbitrary entry first when it is at `cap`.
fn insert_bounded(map: &mut HashMap<u64, u32>, id: u64, handle: u32, cap: usize) {
    if map.len() >= cap && !map.contains_key(&id) {
        if let Some(victim) = map.keys().next().copied() {
            map.remove(&victim);
        }
    }
    map.insert(id, handle);
}

impl ServiceTransport {
    /// Build a transport around `host`; `context` is the `IServiceManager`
    /// binder id (`0` disables `getContextObject`).
    #[must_use]
    pub fn new(host: Rc<RefCell<ServiceHost>>, context: BinderId, uid: u32, pid: i32) -> Self {
        Self {
            host,
            context,
            uid,
            pid,
            locals: RefCell::new(HashMap::new()),
            proxies: RefCell::new(HashMap::new()),
        }
    }
}

impl BinderTransport for ServiceTransport {
    fn new_local_binder(&self, _vm: &mut Vm) -> u64 {
        // Bind it into the same registry the service binders use, so local and
        // service ids can never collide.
        self.host
            .borrow()
            .binder_registry()
            .register_local("android.os.Binder")
            .0
    }

    fn context_object(&self, _vm: &mut Vm) -> u64 {
        self.context.0
    }

    fn binder_id_of(&self, vm: &mut Vm, obj: Handle) -> Option<BinderId> {
        if obj == NULL {
            return None;
        }
        // A `BinderProxy` carries its handle in `mNativeData`.
        if let Ok(JavaValue::Long(v)) = vm.get_field(obj, "mNativeData") {
            return Some(BinderId(v as u64));
        }
        // A local `Binder` carries its `BBinder` id in `mObject`.
        if let Ok(JavaValue::Long(v)) = vm.get_field(obj, "mObject") {
            let id = BinderId(v as u64);
            insert_bounded(
                &mut self.locals.borrow_mut(),
                id.0,
                obj,
                MAX_BINDER_IDENTITIES,
            );
            vm.root_handle(obj);
            if binder_trace() {
                trace_export(id.0, obj);
            }
            // Keep a re-entrancy-safe mirror for reply parcelables read while
            // this transport is already borrowed (e.g. a published provider
            // holder's binder).
            raydo_vm::natives::binder::register_local_object(id.0, obj);
            return Some(id);
        }
        None
    }

    fn binder_object(&self, vm: &mut Vm, id: BinderId) -> Option<Handle> {
        if id.is_null() {
            return None;
        }
        if let Some(&h) = self.locals.borrow().get(&id.0) {
            return Some(h);
        }
        if let Some(&h) = self.proxies.borrow().get(&id.0) {
            return Some(h);
        }
        // A service binder becomes a real `android.os.BinderProxy` whose
        // `mNativeData` is the id, exactly like a proxy read from a real
        // binder driver. `updateTextServicesLocale` etc. then behave normally.
        let proxy = vm
            .new_instance_ctor(
                "android.os.BinderProxy",
                "(J)V",
                &[JavaValue::Long(id.0 as i64)],
            )
            .ok()?;
        insert_bounded(
            &mut self.proxies.borrow_mut(),
            id.0,
            proxy,
            MAX_BINDER_IDENTITIES,
        );
        Some(proxy)
    }

    fn transact(
        &self,
        vm: &mut Vm,
        binder: BinderId,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
        flags: u32,
    ) -> Result<Vec<BinderDelivery>, String> {
        // The framework asks `Binder.getCallingUid/Pid` from inside `onTransact`;
        // report the app as the caller for the duration of the dispatch.
        push_calling_identity(self.uid, self.pid);
        // The interface token is needed after the handler runs, to choose the
        // reply encoder; grab it before the dispatcher consumes it.
        let descriptor = data.peek_interface_token().ok().flatten();

        // WMS (T-29) is routed here: it owns the `raydo-wm` policy state and the
        // DEX-derived parcelable codecs, which the generic `Value` codec cannot
        // express (`MergedConfiguration` has three inline `Configuration`s).
        let (result, deliveries): (Result<(), String>, Vec<BinderDelivery>) =
            if crate::wms_java::owns(descriptor.as_deref()) {
                let result = crate::wms_java::transact(binder, code, data, reply, flags);
                // T-37: the outgoing `IWindow` callbacks queued by this
                // transaction are the system -> app oneway deliveries.
                let deliveries = if result.is_ok() {
                    crate::wms_java::take_deliveries().unwrap_or_default()
                } else {
                    Vec::new()
                };
                (result, deliveries)
            } else if crate::ime_java::owns(descriptor.as_deref())
                && code_owns_method(descriptor.as_deref(), code, crate::ime_java::owns_method)
            {
                // `startInputOrWindowGainedFocus` returns a real
                // `InputBindResult` (T-38 follow-up): the request carries a real
                // `EditorInfo` and the reply is a framework parcelable the
                // generic codec cannot express.
                let result =
                    crate::ime_java::transact(vm, binder, code, data, reply, flags).map(|_| ());
                (result, Vec::new())
            } else if crate::clipboard_java::owns(descriptor.as_deref())
                && code_owns_method(
                    descriptor.as_deref(),
                    code,
                    crate::clipboard_java::owns_method,
                )
            {
                // `setPrimaryClip`/`getPrimaryClip`/`getPrimaryClipDescription`
                // carry/return a real `ClipData`; `setPrimaryClip` also emits
                // the `IOnPrimaryClipChangedListener` oneway deliveries.
                match crate::clipboard_java::transact(vm, binder, code, data, reply, flags) {
                    Ok(d) => (Ok(()), d),
                    Err(e) => (Err(e), Vec::new()),
                }
            } else if crate::user_java::owns(descriptor.as_deref())
                && code_owns_method(descriptor.as_deref(), code, crate::user_java::owns_method)
            {
                // `getUserInfo`/`getUsers`/... return a real `UserInfo`.
                let result =
                    crate::user_java::transact(vm, binder, code, data, reply, flags).map(|_| ());
                (result, Vec::new())
            } else if descriptor.as_deref() == Some("android.content.IContentProvider")
                && self.locals.borrow().contains_key(&binder.0)
            {
                // An app-published provider binder. The app's own
                // `ContentProvider.Transport` is a local Java `Binder`; running
                // its real `execTransact` means the framework's own
                // `ContentProviderNative.onTransact` parses the request and
                // marshals the reply (including `Cursor` ->
                // `BulkCursorDescriptor`). No CRUD payload is hand-written.
                let target = *self.locals.borrow().get(&binder.0).expect("checked above");
                let request = data.clone();
                match raydo_vm::natives::binder::dispatch_local_binder(
                    vm, target, code, request, flags,
                ) {
                    Ok(handler_reply) => {
                        *reply = handler_reply;
                        (Ok(()), Vec::new())
                    }
                    Err(e) => (
                        Err(format!("IContentProvider local dispatch: {e}")),
                        Vec::new(),
                    ),
                }
            } else if crate::ams_java::owns(descriptor.as_deref())
                && code_owns_method(descriptor.as_deref(), code, crate::ams_java::owns_method)
            {
                // W52-A: the AMS methods that carry a real `Intent` (and the
                // replies that are real `ComponentName`/`ContentProviderHolder`)
                // are marshalled here; the state machine is `raydo-services::ams`.
                match crate::ams_java::transact(vm, binder, code, data, reply, flags) {
                    Ok(_) => {
                        let deliveries = crate::ams_java::take_deliveries(vm).unwrap_or_default();
                        (Ok(()), deliveries)
                    }
                    Err(e) => (Err(e), Vec::new()),
                }
            } else {
                let mut host = self.host.borrow_mut();
                let result = host
                    .transact(binder, code, data, reply, flags)
                    .map_err(|e| e.to_string());
                let pending = host.take_deliveries();
                let deliveries = pending
                    .into_iter()
                    .map(|d| BinderDelivery {
                        target: d.target.0,
                        code: d.code,
                        flags: 0,
                        data: d.data,
                    })
                    .collect();
                (result, deliveries)
            };
        pop_calling_identity();

        // PMS replies are real framework Java objects: the framework marshals
        // its own `ApplicationInfo`/`PackageInfo`/`ActivityInfo` through the
        // Java bridge, overriding the generic prefix codec.
        if result.is_ok() && flags & 1 == 0 {
            if let Some(descriptor) = descriptor.as_deref() {
                if descriptor == "android.content.IContentProvider"
                    && !self.locals.borrow().contains_key(&binder.0)
                {
                    // The framework instantiates the generation `MemoryIntArray`
                    // through its static `CREATOR`; make sure `<clinit>` ran.
                    // App providers do not return that reply.
                    crate::settings_java::prepare_settings_reply(vm)
                        .map_err(|e| format!("settings_java: {e}"))?;
                }
                if descriptor == "android.content.pm.IPackageManager" {
                    if let Some(method) = raydo_aidl::lookup(descriptor, code) {
                        if crate::pms_java::owns_method(&method.name) {
                            crate::pms_java::rewrite_reply(vm, &method.name, reply)
                                .map_err(|e| format!("pms_java: {e}"))?;
                        }
                    }
                }
                // `IDisplayManager` replies are real framework parcelables too
                // (`DisplayInfo.writeToParcel` is 49 fields long); the Java
                // object marshals its own bytes so `DisplayInfo.CREATOR` reads
                // exactly what was written.
                if descriptor == "android.hardware.display.IDisplayManager" {
                    if let Some(method) = raydo_aidl::lookup(descriptor, code) {
                        if crate::display_java::owns_method(&method.name) {
                            crate::display_java::rewrite_reply(vm, &method.name, reply)
                                .map_err(|e| format!("display_java: {e}"))?;
                        }
                    }
                }
            }
            // WV2: `RAYDO_PARCEL_DUMP` records the reply bytes as the guest
            // reads them — after every materialiser has had its turn. This is
            // the byte stream a framework-side desync is a fact about; the
            // Rust-codec view (`raydo-services`) is dumped separately by the
            // service that wrote it.
            if raydo_services::parcel_dump::enabled() {
                if let Some(descriptor) = descriptor.as_deref().filter(|d| {
                    *d == "android.content.pm.IPackageManager"
                        || *d == "android.webkit.IWebViewUpdateService"
                }) {
                    let method = raydo_aidl::lookup(descriptor, code)
                        .map(|m| m.name.clone())
                        .unwrap_or_else(|| format!("code{code}"));
                    raydo_services::parcel_dump::dump(
                        &format!("reply.{descriptor}.{method}"),
                        reply,
                    );
                }
            }
        }

        result.map(|()| deliveries)
    }

    fn descriptor(&self, id: BinderId) -> Option<String> {
        if let Some(d) = self.host.borrow().descriptor_of(id) {
            return Some(d.to_string());
        }
        if self.locals.borrow().contains_key(&id.0) {
            return Some("android.os.Binder".to_string());
        }
        None
    }

    fn is_alive(&self, id: BinderId) -> bool {
        id == self.context
            || self.locals.borrow().contains_key(&id.0)
            || self.host.borrow().descriptor_of(id).is_some()
    }

    fn link_to_death(&self, _id: BinderId, _recipient: Handle) -> bool {
        true
    }

    fn unlink_to_death(&self, _id: BinderId, _recipient: Handle) -> bool {
        true
    }

    fn seed_binder(&self, id: u64, handle: Handle, proxy: bool) {
        if proxy {
            insert_bounded(
                &mut self.proxies.borrow_mut(),
                id,
                handle,
                MAX_BINDER_IDENTITIES,
            );
        } else {
            insert_bounded(
                &mut self.locals.borrow_mut(),
                id,
                handle,
                MAX_BINDER_IDENTITIES,
            );
        }
    }
}

/// True when the decoded method for `(descriptor, code)` is owned by the
/// marshaller `owns_method` predicate.
fn code_owns_method(descriptor: Option<&str>, code: u32, owns_method: fn(&str) -> bool) -> bool {
    descriptor
        .and_then(|d| raydo_aidl::lookup(d, code))
        .is_some_and(|m| owns_method(&m.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_trace_names_the_rooted_object() {
        // BINDERREF4: the line an agent reads back with `raydo logs` must carry
        // both identities: the wire id the parcel carries and the Java handle
        // that is now a GC root (`libbinder`'s JavaBBinder global reference).
        assert_eq!(
            binder_export_line(0x1_0000_0009, 4242),
            "export bind id=4294967305 handle=4242 rooted=strong"
        );
    }

    /// BINDERREF4: the export trace must land in the stream `raydo logs` reads,
    /// not just in a formatted string: an agent diagnosing a collected callback
    /// object looks the line up by tag and wire id.
    #[test]
    fn the_export_trace_reaches_the_vm_log_sink() {
        struct EnvGuard;
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                std::env::remove_var("RAYDO_BINDER_TRACE");
            }
        }
        let _guard = EnvGuard;
        std::env::set_var("RAYDO_BINDER_TRACE", "1");
        let before = raydo_vm::natives::os_log::records().len();
        trace_export(0xB1D4_0001, 5150);
        let records = raydo_vm::natives::os_log::records();
        let line = super::binder_export_line(0xB1D4_0001, 5150);
        assert!(
            records[before..]
                .iter()
                .any(|r| r.tag == "raydo-binder" && r.msg == line),
            "the export line must be in the VM log sink: {line}"
        );
    }

    #[test]
    fn binder_identity_caches_are_bounded() {
        let mut map = HashMap::new();
        let n = MAX_BINDER_IDENTITIES as u64 + 500;
        for id in 0..n {
            insert_bounded(&mut map, id, id as u32, MAX_BINDER_IDENTITIES);
        }
        assert!(
            map.len() <= MAX_BINDER_IDENTITIES,
            "cache grew to {} (cap {})",
            map.len(),
            MAX_BINDER_IDENTITIES
        );
        // The most recent insert is always retained.
        assert_eq!(map.get(&(n - 1)), Some(&((n - 1) as u32)));
    }
}
