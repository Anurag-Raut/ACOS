//! # raydo-runtime
//!
//! Owns the pieces that must be wired together for the framework bytecode to
//! talk to the Rust service layer:
//!
//! * the [`Vm`] (real Android 14 core library + framework DEX),
//! * the in-process [`ServiceHost`] (mini PMS/ATMS/display/… state machines),
//! * the Binder transport ([`transport::ServiceTransport`]) installed into the
//!   VM's `BinderProxy.transactNative` seam.
//!
//! `raydo-vm` deliberately does not depend on `raydo-services`; this crate is the
//! one place that does, which keeps the VM crate free of service policy and the
//! services crate free of VM objects (see `research/service-layer/REPORT.md`
//! §3).
//!
//! ```
//! use raydo_runtime::Runtime;
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut rt = Runtime::standard()?;
//! // rt.vm_mut().add_dex(dex);
//! // let outcome = rt.run("Main", &[]);
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod ams_java;
pub mod apk_loader;
pub mod atms_boot;
pub mod bind_app;
pub mod boot;
pub mod boot_image_cache;
pub mod client_transaction;
pub mod clipboard_java;
pub mod display_java;
pub mod frame_handoff;
pub mod ime_java;
pub mod input_java;
pub mod lifecycle;
pub mod native_bridge;
pub mod parcel_java;
pub mod pms_java;
pub mod private_root;
pub mod rn_session;
pub mod session;
pub mod session_pool;
pub mod settings_java;
pub mod text_java;
pub mod transport;
pub mod user_java;
pub mod view_tree;
pub mod wms_java;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use raydo_parcel::registry::set_process_identity;
use raydo_parcel::BinderId;
use raydo_services::ServiceHost;
use raydo_vm::natives::binder::{clear_transport, install_transport};
use raydo_vm::{RunOutcome, Vm, VmError, VmOptions};

use crate::transport::ServiceTransport;

/// The uid/pid the framework sees for the app process.
pub const FIXTURE_UID: u32 = 10192;
/// Synthetic pid for the app process (Raydo is in-process).
pub const FIXTURE_PID: i32 = 1000;

pub use raydo_services::display::{display_override, set_display_override, DisplayOverride};
pub use raydo_wm::display::{InsetsMode, DEFAULT_INSETS_MODE};
pub use atms_boot::{AttachLog, AttachRecord};
pub use boot::{BootError, BootReport};
pub use lifecycle::{LifecycleError, LifecycleReport};
pub use rn_session::{RnSession, RnSessionError, RnSessionOptions};
pub use session::SessionError;
pub use text_java::{TextError, TextPath, TextReport};
pub use view_tree::{TreeError, ViewNode, ViewTree};

/// A booted Raydo runtime: VM + service host + Binder transport.
pub struct Runtime {
    vm: Vm,
    host: Rc<RefCell<ServiceHost>>,
    /// Attached JNI runtime for an opt-in native launch (ADR-0018 update,
    /// ADR-0022). `None` means no JNI host is installed and native library
    /// loads report `UNSUPPORTED_JAVA_API`.
    native: Option<native_bridge::NativeBridge>,
    /// Number of `INotificationManager` toast requests already emitted as
    /// structured `RaydoToast` events (see `emit_platform_events`).
    emitted_toasts: usize,
}

impl core::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Runtime")
            .field("host", &self.host.borrow())
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// Build a runtime with an **empty** service host (tests register their own
    /// services; `IServiceManager` is still answered by the host itself).
    pub fn new(options: VmOptions) -> Result<Self, VmError> {
        Self::with_host(options, ServiceHost::new())
    }

    /// Build a runtime with the standard Raydo service set installed.
    pub fn standard() -> Result<Self, VmError> {
        Self::with_host(VmOptions::default(), ServiceHost::standard())
    }

    /// Build a runtime with explicit VM options and a standard service set.
    pub fn standard_with(options: VmOptions) -> Result<Self, VmError> {
        Self::with_host(options, ServiceHost::standard())
    }

    /// Build a runtime around an explicit `host`.
    pub fn with_host(options: VmOptions, host: ServiceHost) -> Result<Self, VmError> {
        let vm = Vm::new(options)?;
        let host = Rc::new(RefCell::new(host));
        let context = host
            .borrow()
            .binder_for_descriptor("android.os.IServiceManager")
            .unwrap_or(BinderId(0));
        // The reported caller/process pid is the host pid, so the framework's
        // same-process short-circuits (`Binder.getCallingPid() == Process.myPid()`)
        // behave exactly as they do on device. `Process.myPid()` reads the
        // kernel pid through `Os.getpid`, so the two must agree.
        let pid = std::process::id() as i32;
        set_process_identity(FIXTURE_UID, pid);
        install_transport(Box::new(ServiceTransport::new(
            Rc::clone(&host),
            context,
            FIXTURE_UID,
            pid,
        )));
        // The AMS bridge answers `getContentProvider`/`IContentProvider` from
        // this same host, so the provider registry has one owner.
        crate::ams_java::install_host(Rc::clone(&host));
        // The real `InputEventReceiver` ack path (`nativeFinishInputEvent`)
        // forwards to the service input dispatcher.
        crate::input_java::install();
        Ok(Self {
            vm,
            host,
            native: None,
            emitted_toasts: 0,
        })
    }

    /// Enable APK native code for this runtime (opt-in `--native`).
    ///
    /// Extracts the APK's host-ABI `lib/<abi>/*.so` into the VFS lib directory
    /// and attaches the real JNI runtime, so `System.loadLibrary` and friends
    /// resolve the APK's libraries and `JNI_OnLoad` / `RegisterNatives` /
    /// `Java_*` lookups bind the DEX `native` methods.
    ///
    /// The JNI runtime requires an active process confinement (ADR-0022), so a
    /// process that is not confined fails closed at the first library load with
    /// `CONFINEMENT_UNAVAILABLE`; this method never enters a sandbox.
    pub fn enable_native(&mut self, apk_path: &Path) -> Result<(), SessionError> {
        let vfs_root = self.vm.vfs.root().to_path_buf();
        let Some(bridge) = native_bridge::NativeBridge::prepare(apk_path, &vfs_root)? else {
            return Ok(());
        };
        bridge.attach(&mut self.vm)?;
        self.native = Some(bridge);
        Ok(())
    }

    /// Register the APK's DEX `native` methods with the JNI dispatcher.
    ///
    /// Called for every launch, even when native execution is off: without an
    /// attached JNI host the dispatcher reports `UNSUPPORTED_JAVA_API` with a
    /// hint to re-run with `--native`, instead of the bare "not implemented"
    /// the unbound-native path would produce.
    pub fn register_app_natives(&mut self, apk_path: &Path) -> Result<(), SessionError> {
        for (class, name, sig) in native_bridge::NativeBridge::declarations(apk_path)? {
            self.vm
                .register_native(&class, &name, &sig, raydo_vm::natives::jni_glue::bridge());
        }
        Ok(())
    }

    /// The attached native bridge, if `enable_native` ran.
    #[must_use]
    pub fn native_bridge(&self) -> Option<&native_bridge::NativeBridge> {
        self.native.as_ref()
    }

    /// The shared service host.
    #[must_use]
    pub fn host(&self) -> Rc<RefCell<ServiceHost>> {
        Rc::clone(&self.host)
    }

    /// The VM.
    #[must_use]
    pub fn vm(&self) -> &Vm {
        &self.vm
    }

    /// The VM, mutably.
    pub fn vm_mut(&mut self) -> &mut Vm {
        &mut self.vm
    }

    /// Run `main` with `args`.
    pub fn run(&mut self, main: &str, args: &[String]) -> RunOutcome {
        self.vm.run(main, args)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        clear_transport();
    }
}
