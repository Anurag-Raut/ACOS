//! `IServiceManager` semantics and the ACOS owner map.
//!
//! Android's `ServiceManager` is the chokepoint for every other interface:
//! `checkService(name)` returns the binder or `null`. ACOS answers from this
//! table, **lazily** constructing the service object on first request. Names
//! the framework asks for at launch are listed in
//! `research/ambient-state/services_requested.tsv`; unknown names return `None`
//! so the framework takes its real "service is missing" path.
//!
//! Interfaces owned by another ACOS component (currently `acos-wm`) are listed
//! in [`NOT_OWNED`] so the dispatcher returns a structured
//! `UNSUPPORTED_ANDROID_API` naming the owner instead of a default success.

use crate::host::ServiceHost;

/// Descriptors implemented by another component.
pub const NOT_OWNED: &[(&str, &str)] = &[
    ("android.view.IWindowManager", "acos-wm"),
    // `android.view.IWindowSession` is served by `crate::window_session` over
    // the same `WmsState` (W1): the `ServiceHost` registers it as a dynamic
    // node so the binder `IWindowManager.openSession` returns is routable.
    ("android.view.IWindow", "acos-wm"),
    ("android.view.IWindowSessionCallback", "acos-wm"),
    // IME app-side objects: these are *delivered* to the app by the VM, they
    // are not services (`IInputMethodManager`/`IInputMethodSession`/`IImeTracker`
    // are served by `acos-services::ime`).
    (
        "com.android.internal.inputmethod.IRemoteInputConnection",
        "acos-vm (delivery)",
    ),
    (
        "com.android.internal.inputmethod.IInputMethodClient",
        "acos-vm (delivery)",
    ),
];

/// The owning component for a descriptor, when it is not `acos-services`.
#[must_use]
pub fn owner_of(descriptor: &str) -> Option<&'static str> {
    NOT_OWNED
        .iter()
        .find(|(d, _)| *d == descriptor)
        .map(|(_, o)| *o)
}

/// `ServiceManager` name -> AIDL descriptor for the ACOS-owned set.
pub const NAMES: &[(&str, &str)] = &[
    ("activity", "android.app.IActivityManager"),
    // `window` is answered by `crates/acos-services/src/wms.rs` + the
    // `acos-runtime` wire codecs (T-29).
    ("window", "android.view.IWindowManager"),
    ("activity_task", "android.app.IActivityTaskManager"),
    ("package", "android.content.pm.IPackageManager"),
    ("display", "android.hardware.display.IDisplayManager"),
    (
        "accessibility",
        "android.view.accessibility.IAccessibilityManager",
    ),
    ("autofill", "android.view.autofill.IAutoFillManager"),
    (
        "textservices",
        "com.android.internal.textservice.ITextServicesManager",
    ),
    ("audio", "android.media.IAudioService"),
    ("media_router", "android.media.IMediaRouterService"),
    ("graphicsstats", "android.view.IGraphicsStats"),
    ("network_management", "android.os.INetworkManagementService"),
    ("game", "android.app.IGameManagerService"),
    (
        "virtualdevice",
        "android.companion.virtual.IVirtualDeviceManager",
    ),
    (
        "content_capture",
        "android.view.contentcapture.IContentCaptureManager",
    ),
    (
        "voiceinteraction",
        "com.android.internal.app.IVoiceInteractionManagerService",
    ),
    ("content", "android.content.IContentService"),
    // Test seam: the Settings provider has no `ServiceManager` name on a real
    // device (it is reached through `IActivityManager.getContentProvider`), but
    // exposing it here lets the T-27 Java test drive the real hand-written
    // `ContentProviderProxy` directly without reimplementing the provider
    // acquisition path (which is T-23/T-24 work).
    ("settings", "android.content.IContentProvider"),
    ("input", "android.hardware.input.IInputManager"),
    (
        "input_method",
        "com.android.internal.view.IInputMethodManager",
    ),
    (
        "ime_session",
        "com.android.internal.inputmethod.IInputMethodSession",
    ),
    (
        "ime_tracker",
        "com.android.internal.inputmethod.IImeTracker",
    ),
    ("clipboard", "android.content.IClipboard"),
    ("user", "android.os.IUserManager"),
    // W157-A: React Native's real `AndroidInfoModule` reads the real
    // `UiModeManager`; the framework asks `ServiceManager` for `uimode`.
    ("uimode", "android.app.IUiModeManager"),
    ("notification", "android.app.INotificationManager"),
    (
        "statusbar",
        "com.android.internal.statusbar.IStatusBarService",
    ),
    ("permission", "android.permission.IPermissionManager"),
    ("appops", "com.android.internal.app.IAppOpsService"),
    ("connectivity", "android.net.IConnectivityManager"),
    ("androidfuture", "com.android.internal.infra.IAndroidFuture"),
    // W-R T2: the compositor's client surface. `ComposerServiceAIDL` looks the
    // compositor up as `getService("SurfaceFlinger")`, so the name must resolve
    // to the `android.gui.ISurfaceComposer` node `compositor_client` installs.
    ("SurfaceFlinger", "android.gui.ISurfaceComposer"),
    // W26: the framework's `SystemSensorManager` (React Native debug builds
    // reach it in the dev-support shake detector) asks for `sensorservice`
    // during `nativeCreate`. Answering null makes libbinder's
    // `ServiceManagerShim::getService` retry `checkService` for 5000 ms per
    // lookup (`.cache/aosp/native/libs/binder/IServiceManager.cpp:309`), which
    // spent ~11.9 s of the launcher's 12 s resume budget (W25 §blocker 2). The
    // minimal stock-shaped server lives in `misc::SensorServer`.
    ("sensorservice", "android.gui.SensorServer"),
    // K2/R1: services a real Android device always publishes. `getSystemService`
    // returns a manager object for every one of these, so answering null is an
    // NPE in app code (the K1 corpus hit JobScheduler, ShortcutManager, storage,
    // PowerManager and AccountManager this way). The handlers live in
    // `crate::extras`; they answer the device's real offline state.
    ("mount", "android.os.storage.IStorageManager"),
    ("shortcut", "android.content.pm.IShortcutService"),
    ("jobscheduler", "android.app.job.IJobScheduler"),
    ("power", "android.os.IPowerManager"),
    ("account", "android.accounts.IAccountManager"),
    ("thermalservice", "android.os.IThermalService"),
    ("alarm", "android.app.IAlarmManager"),
    // `TrafficStats.init` asks for this binder on every process start; it only
    // has to resolve, not answer a network query (there is no network).
    ("netstats", "android.net.INetworkStatsService"),
    // K5: services a real device always publishes and that framework
    // constructors resolve without a null check. `Geocoder.isPresent()` asks
    // `location` (a null binder is an NPE in `Objects.requireNonNull`), and
    // `new KeyguardManager(context)` resolves `trust` with
    // `ServiceManager.getServiceOrThrow` (a missing service makes
    // `Context.getSystemService(KeyguardManager.class)` return null, which app
    // code dereferences). Both handlers are in `crate::extras`; they answer a
    // device with no geocoder and no credential/keyguard.
    ("location", "android.location.ILocationManager"),
    ("trust", "android.app.trust.ITrustManager"),
    // `RestrictionsManager` is also always resolvable; `com.tailscale.ipn`
    // dereferences it in `Application.onCreate` (an unmanaged device answers an
    // empty restrictions Bundle).
    ("restrictions", "android.content.IRestrictionsManager"),
    ("locale", "android.app.ILocaleManager"),
    // CW-3: a stock device always publishes `appwidget`; without it
    // `AppWidgetManager.getInstance()` is null and app code dereferences it.
    (
        "appwidget",
        "com.android.internal.appwidget.IAppWidgetService",
    ),
    ("deviceidle", "android.os.IDeviceIdleController"),
    (
        "device_identifiers",
        "android.os.IDeviceIdentifiersPolicyService",
    ),
    (
        "time_detector",
        "android.app.timedetector.ITimeDetectorService",
    ),
];

/// Names in [`NAMES`] that are backed by an **aux** binder rather than a service
/// object.
///
/// `netstats` is registered because `TrafficStats.init` asks for the binder on
/// every process start; it has to *resolve*, it is never transacted on. The
/// binder is created with [`ServiceHost::register_aux`], which deliberately has
/// no `ServiceManager` name, so `checkService("netstats")` answers `null`
/// (exactly as it did before the module framework) and the `core` module does
/// not claim the name in its manifest.
pub const AUX_BACKED_NAMES: &[&str] = &["netstats"];

/// Descriptor for a `ServiceManager` name.
#[must_use]
pub fn descriptor_for(name: &str) -> Option<&'static str> {
    NAMES.iter().find(|(n, _)| *n == name).map(|(_, d)| *d)
}

/// `ServiceManager` name for a descriptor.
#[must_use]
pub fn name_for(descriptor: &str) -> Option<&'static str> {
    NAMES
        .iter()
        .find(|(_, d)| *d == descriptor)
        .map(|(n, _)| *n)
}

/// Live host-side handles for one interactive session.
///
/// The standard install owns the window session's input producer and the
/// compositor-client state privately. W10's live session needs both: it
/// injects real taps through the same `InputHost` the window session uses, and
/// it captures screenshots from C1's stored buffer. Returning clones keeps the
/// install path unchanged for every other caller.
#[derive(Clone, Debug)]
pub struct LiveHandles {
    /// The one authoritative `InputChannel` producer (I2).
    pub input: crate::window_session::input_dispatch::InputHost,
    /// The compositor-client (C1) state that keeps the newest buffer.
    pub compositor: std::sync::Arc<std::sync::Mutex<crate::surface_client::SurfaceState>>,
    /// ROT3: the live `IWindowManager` state (`WmsState`). A display rotation
    /// is a WMS operation, so the interactive session drives the same state the
    /// `IWindowSession` relayout replies are computed from.
    pub wms: std::sync::Arc<std::sync::Mutex<crate::wms::WmsState>>,
    /// MPROC1: the intent capture target (the broker's own state). The session
    /// control op reads and scripts it; the activity manager writes to it when
    /// an implicit intent has no installed target.
    pub intents: std::sync::Arc<std::sync::Mutex<crate::intents::IntentState>>,
    /// MPROC5: the foreground process tag ATMS publishes when the top-of-task
    /// moves. The launcher serves the top process's probe sample (tree, and the
    /// frame evidence a screenshot reply names) from it.
    pub top_process: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// MPROC5c: the activity manager's state. The launcher's idle kill reads the
    /// process table from it (a process with no started activity and no
    /// started/bound service is a candidate) and the peer removes the record
    /// when the process dies.
    pub atms: std::sync::Arc<std::sync::Mutex<crate::atms::AtmsState>>,
    /// v0.6.1: on-demand capability prompts recorded for both humans (`acos view`)
    /// and agents (MCP / CLI) when an app hits an unattached module or captured intent.
    pub prompts:
        std::sync::Arc<std::sync::Mutex<crate::capability_prompts::CapabilityPromptState>>,
    /// Host-backed File & Photo Picker registry (`content://com.acos.picker/...`).
    pub picker: std::sync::Arc<std::sync::Mutex<crate::picker_provider::PickerRegistry>>,
    pub shared: std::sync::Arc<std::sync::Mutex<crate::shared_storage::SharedStorage>>,
    pub uimode: std::sync::Arc<std::sync::Mutex<crate::declared::UiModeState>>,
    /// Session URI permission grant table (`IUriGrantsManager`).
    pub uri_grants: std::sync::Arc<std::sync::Mutex<crate::uri_grants::UriGrantStore>>,
    /// Per-app locale choices and override configs (`ILocaleManager`).
    pub locale: std::sync::Arc<std::sync::Mutex<crate::extras::LocaleState>>,
    /// Shared settings state (`content://settings`).
    pub settings: std::sync::Arc<std::sync::Mutex<crate::provider::SettingsState>>,
    /// Session account state (`IAccountManager`).
    pub account: std::sync::Arc<std::sync::Mutex<crate::account::AccountState>>,
}

/// Install the standard ACOS service set on `host`.
pub fn install(host: &mut ServiceHost) {
    // The VM transport keeps the declared null IME (REL3I): only the ART entry
    // point below attaches the `IInputMethodSession` binder and the WMS state.
    let _ = install_with_handles_and_insets(host, None);
}

/// Install the standard ACOS service set and return the handles a live session
/// drives (`InputHost`, C1 state).
pub fn install_with_handles(host: &mut ServiceHost) -> LiveHandles {
    let handles = install_with_handles_and_insets(host, None);
    // REL3I: the ART transport is the one that runs ACOS's in-process IME as a
    // bound IME. Hand it the `IInputMethodSession` binder every
    // `startInputOrWindowGainedFocus` answers with (which is what makes the
    // framework keep an `InputChannel` and offer it keys) and the WMS state an
    // IME show/hide flips the app's IME insets on. The VM transport
    // (`install`/`install_standard`) keeps the declared null IME.
    if let Some(session) = host.aux("com.android.internal.inputmethod.IInputMethodSession") {
        let ime = crate::ime::shared();
        let mut ime = ime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ime.attach_session(session);
        ime.attach_wms(std::sync::Arc::clone(&handles.wms));
        // REL3I2: every `InputBindResult` channel needs its **own** token
        // binder (`InputChannel::openInputChannelPair` makes a fresh `BBinder`
        // per pair). Minting it from the session's registry keeps the handle
        // real (allocated, releasable) and unique, which is what makes the
        // framework replace `mCurChannel` on the next `startInput` instead of
        // keeping the stale one.
        ime.attach_binder_registry(host.binder_registry_arc());
    }
    handles
}

/// W7b: [`install_with_handles`] with an explicit app-window inset model.
pub fn install_with_handles_and_insets(
    host: &mut ServiceHost,
    insets: Option<crate::wms::InsetsMode>,
) -> LiveHandles {
    use crate::host::ServiceObject;
    use std::sync::{Arc, Mutex};

    // The dispatcher answers `IServiceManager` itself; give it a binder so the
    // native layer can address it like any other service.
    host.register_aux("android.os.IServiceManager");

    // Auxiliary binders returned by other services.
    let controller = host.register_aux("android.app.IActivityClientController");
    let provider = host.register_aux("android.content.IContentProvider");

    // WMS state machine (T-29); the runtime transport owns the wire codecs.
    let wms_install = crate::wms::install_with_insets(host, insets);
    let wms_state = Arc::clone(&wms_install.state);

    // W-R T2: the frame clock. `android.gui.ISurfaceComposer` is served under
    // the `ServiceManager` name `SurfaceFlinger` (that is how
    // `ComposerServiceAIDL::getComposerService()` finds it), and it hands out
    // `android.gui.IDisplayEventConnection` nodes from a small pre-allocated
    // pool — `Choreographer`'s `DisplayEventReceiver` steals the `BitTube` from
    // one of them. See `results/art-runtime/V1.md`.
    //
    // It also installs the compositor-**client** node (C1) and returns its
    // shared state; the session installs it first so `relayout` can bind the
    // window's `SurfaceControl` to a real layer (W5).
    let (_frame_clock, compositor) = crate::compositor_client::install_full_with_wms(
        host,
        crate::compositor_client::DisplayDescriptor::reference(),
        Some(Arc::clone(&wms_state)),
    );

    // W1/MPROC5c: the `IWindowSession` node is created **per openSession call**
    // (stock `WindowManagerService.openSession` → `new Session(this, callback)`),
    // so every app process has its own session id and its own node; a caller
    // that addresses another process's window arrives on the wrong node and is
    // refused. `IWindowId` is an aux binder so `getWindowId` returns a routable
    // handle instead of a fabricated id.
    //
    // The accessibility state is created before the sessions so each one can be
    // given the window-stack sink: a bound service must learn about a window
    // added after its first `getWindows()` (AOSP
    // `AccessibilityWindowManager` -> `TYPE_WINDOWS_CHANGED`).
    let settings = Arc::new(Mutex::new(crate::provider::SettingsState::new()));
    host.set_settings(&settings);
    let initial_font_scale = settings
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(crate::provider::Namespace::System, "font_scale")
        .and_then(|value| value.parse::<f32>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(1.0);
    wms_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .set_font_scale(initial_font_scale);
    let a11y = Arc::new(Mutex::new(crate::misc::A11yState::with_settings(
        Arc::clone(&settings),
    )));
    let window_id = host.register_aux("android.view.IWindowId");
    let session_state = Arc::clone(&wms_state);
    // WVTAP: the input host owns the **one** input routing rule, so it needs the
    // layer stack: a touch goes to the window under the point
    // (`InputDispatcher::findTouchedWindowAt`), a key to the focused window.
    // Passing the stack is what stops each caller from choosing a target by
    // registration order or focus.
    let input_host = crate::window_session::input_dispatch::InputHost::from_env()
        .with_window_stack(Arc::clone(&wms_state));
    // MODA11Y4: `performGlobalAction(GLOBAL_ACTION_BACK)` goes through the same
    // InputChannel as a scenario `back`, so keep a handle before the session
    // service takes the original.
    let a11y_input = input_host.clone();
    // MPROC1: the intent capture target. One state per session, shared by the
    // activity manager (which captures an unresolvable share/pick/view) and
    // the broker service (which the session control op reads and scripts).
    let intents = Arc::new(Mutex::new(crate::intents::IntentState::new()));
    // MPROC5: the **foreground process tag**. ATMS publishes it whenever the
    // top-of-task moves; the launcher reads it so the tree/screenshot it serves
    // come from the process whose window is actually on top, not from whichever
    // guest printed the last probe sample.
    let top_process = Arc::new(std::sync::atomic::AtomicU32::new(0));
    // The per-call session factory: `openSession` asks it for a new session and
    // gets that session's own host node (registered through the host's
    // `NodeRegistrar`, which installs it before the reply reaches the guest).
    let sessions = crate::window_session::SessionFactory::new(
        Arc::clone(&session_state),
        window_id,
        host.node_registrar(),
    )
    .with_compositor(Arc::clone(&compositor))
    // I2: the one authoritative InputChannel producer. It publishes real
    // FOCUS/TOUCH_MODE messages on `addToDisplayAsUser` and, when
    // `ACOS_INPUT_TAP`/`ACOS_INPUT_KEY` is set, injects after the first
    // relayout and logs the FINISHED/TIMELINE replies.
    .with_input(input_host.clone())
    // MODA11Y6: the bound service hears about the stack the way AOSP's
    // accessibility window manager reports it, so its own `getWindows()` sees a
    // window added after its first query.
    .with_window_changes(crate::registry::a11y_window_changes(Arc::clone(&a11y)));
    *wms_install
        .sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sessions);
    // A session death destroys its windows' layers; give the state the
    // compositor registry it needs for that (W42).
    {
        let mut wms = wms_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        wms.set_compositor(Arc::clone(&compositor));
        wms.attach_live_input(Arc::clone(input_host.state()));
    }

    // Shared state. The PMS parses the APK lazily inside its factory so
    // installing the host touches no package data.
    // MODNOTIF2: one runtime-permission table for the whole session. The ATMS
    // and the PMS both read it (so the two `checkPermission` paths cannot
    // disagree), and it is published on the host so the `permissions` module
    // writes to the same table instead of a second one.
    let permissions = Arc::new(Mutex::new(crate::permissions::PermissionStore::new()));
    let locale = Arc::new(Mutex::new(crate::extras::LocaleState::new()));
    let uimode = Arc::new(Mutex::new(crate::declared::UiModeState::new()));
    let uri_grants = Arc::new(Mutex::new(crate::uri_grants::UriGrantStore::new()));
    let mut atms_state = crate::atms::AtmsState::new();
    atms_state.uimode = Some(Arc::clone(&uimode));
    atms_state.wms = Some(Arc::clone(&wms_state));
    atms_state.runtime_permissions = Some(Arc::clone(&permissions));
    atms_state.uri_grants = Some(Arc::clone(&uri_grants));
    atms_state.ams.runtime_permissions = Some(Arc::clone(&permissions));
    // MPROC5: ATMS publishes the foreground process tag here (`top_process`).
    atms_state.top_process = Some(Arc::clone(&top_process));
    // MPROC1: the activity manager captures an unresolvable share/pick/view into
    // the same state the broker service (and the session control op) reads.
    atms_state.ams.intents = Some(Arc::clone(&intents));
    // v0.6.1: on-demand capability prompts shared across AMS, ServiceHost,
    // and the live launcher / view feed.
    let prompts = Arc::new(Mutex::new(
        crate::capability_prompts::CapabilityPromptState::new(),
    ));
    atms_state.ams.prompts = Some(Arc::clone(&prompts));
    // Tier 1 Slice B: host-backed File & Photo Picker (`content://com.acos.picker/...`).
    // Zero guest processes and zero allocations until a file is actually picked.
    let picker = Arc::new(Mutex::new(crate::picker_provider::PickerRegistry::new()));
    let shared = Arc::new(Mutex::new(crate::shared_storage::SharedStorage::default()));
    let pms_shared = Arc::new(Mutex::new(crate::pms::PmsState::hello_views()));
    let atms = Arc::new(Mutex::new(atms_state));
    if let Some(sessions) = wms_install
        .sessions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
    {
        sessions.set_atms(Arc::clone(&atms));
    }
    // The handles a live session drives: the same input producer the window
    // sessions use, the compositor state, the window state, the intent capture
    // target, the foreground process tag and the activity manager's state.
    let live = LiveHandles {
        input: input_host.clone(),
        compositor: Arc::clone(&compositor),
        wms: Arc::clone(&wms_state),
        intents: Arc::clone(&intents),
        top_process: Arc::clone(&top_process),
        atms: Arc::clone(&atms),
        prompts: Arc::clone(&prompts),
        picker: Arc::clone(&picker),
        shared: Arc::clone(&shared),
        uimode: Arc::clone(&uimode),
        uri_grants: Arc::clone(&uri_grants),
        locale: Arc::clone(&locale),
        settings: Arc::clone(&settings),
        account: Arc::new(Mutex::new(crate::account::AccountState::new(
            Arc::clone(&pms_shared),
            host.node_registrar(),
        ))),
    };
    host.set_capability_prompts(Arc::clone(&prompts));
    host.set_picker_registry(Arc::clone(&picker));
    host.set_shared_storage(Arc::clone(&shared));
    // MODNOTIF4: sender nodes are created on demand by `getIntentSender`.
    atms.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ams
        .intent_senders
        .configure(host.node_registrar(), Arc::downgrade(&atms));
    // A `notifications` `tap` must really fire the sender, and the delivery is
    // the AMS's (`send_pending_intent`), so the registry publishes it here.
    let fire_atms = Arc::clone(&atms);
    host.set_pending_intent_fire(Arc::new(
        move |binder: u64, code: i32, fill_in: Option<crate::ams::IntentFacts>| {
            let mut state = fire_atms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let evidence = state.ams.send_pending_intent_with_fill_in(
                binder,
                code,
                fill_in.as_ref().map_or(
                    crate::pending_intent::FillIn::None,
                    crate::pending_intent::FillIn::Intent,
                ),
            );
            state.ams.notify_cancelled_intent_senders();
            state.enqueue_pending_resumes();
            state.flush_pending_activity_results();
            evidence
        },
    ));
    host.set_permission_store(Arc::clone(&permissions));
    // SYSUI2: the activity manager, so a module that owns a system app can start
    // that app's activity and read the result it answered (the same state the
    // peer thread serves).
    host.set_atms(Arc::clone(&atms));
    // MULTIWIN3 (ADR-0029, 2026-11-18 amendment): publish the live WMS state so
    // windowing modules mutate the same state that relayout replies read.
    host.set_wms(Arc::clone(&wms_state));
    let display =
        Arc::new(Mutex::new(crate::display::DisplayState::new(
            crate::display::DisplayInfo::hello_views_with(insets.unwrap_or_else(|| {
                crate::wms::InsetsMode::from_env(crate::wms::DEFAULT_INSETS_MODE)
            })),
        )));
    // MODA11Y2: the accessibility module reads the **installed** service list
    // from the package manager (lazily, after the APK is installed) instead of
    // trusting the launch config, and the dispatcher needs the state for the
    // system -> app bind (`attachApplication` / `publishService`).
    atms.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ams
        .pms = Some(Arc::clone(&pms_shared));
    // S3: the package manager counts its Google Play services probes in the
    // session's capability-prompt state (`gms_probed`).
    let appops = Arc::new(Mutex::new(crate::declared::AppOpsState::new()));
    host.set_appops_state(Arc::clone(&appops));
    atms.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ams
        .appops = Some(Arc::clone(&appops));
    {
        let mut pms_guard = pms_shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        pms_guard.prompts = Some(Arc::clone(&prompts));
        pms_guard.runtime_permissions = Some(Arc::clone(&permissions));
        pms_guard.appops = Some(Arc::clone(&appops));
    }
    let projection = crate::projection::ProjectionState::new(
        Arc::clone(&pms_shared),
        Arc::clone(&atms),
        Arc::clone(&compositor),
        host.node_registrar(),
    );
    host.set_projection_state(Arc::clone(&projection));
    let package_installer_state = Arc::new(Mutex::new(
        crate::package_installer::PackageInstallerState::new(
            Arc::clone(&pms_shared),
            Some(Arc::clone(&atms)),
            Some(Arc::clone(&appops)),
            Some(Arc::clone(&permissions)),
            host.node_registrar(),
            host.pending_intent_fire(),
        ),
    ));
    host.set_package_installer_state(Arc::clone(&package_installer_state));
    let package_installer = host.register_dynamic(
        crate::pms::PACKAGE_INSTALLER_DESCRIPTOR,
        Box::new(crate::package_installer::PackageInstallerService::with_state(
            Arc::clone(&package_installer_state),
        )),
    );
    let account_state = Arc::clone(&live.account);
    host.set_account_state(Arc::clone(&account_state));
    {
        let mut a11y_state = a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        a11y_state.pms = Some(Arc::clone(&pms_shared));
        // MODA11Y3: `getWindows`/`getWindow` answer from the LAYER1 window
        // stack, which is also what composition, the UI tree and input read.
        a11y_state.windows = Some(Arc::clone(&wms_state));
        // MODA11Y4: the same input channels the session's Back uses.
        a11y_state.input = Some(a11y_input);
        // UiAutomation `performGlobalAction(HOME)` launches through the
        // session's activity-task state.
        a11y_state.atms = Some(Arc::clone(&atms));
        // UiAutomation permission operations write the session's permission
        // table and read the shell permission identity from it.
        a11y_state.permissions = Some(Arc::clone(&permissions));
        // MODA11YNATIVE: `takeScreenshot` captures the composited frame and
        // answers the `FLAG_SECURE` question from the same C1 state the
        // session's captures read.
        a11y_state.compositor = Some(Arc::clone(&compositor));
    }
    host.set_accessibility_state(Arc::clone(&a11y));
    let input = Arc::new(Mutex::new(crate::misc::InputState::new()));
    let textservices = Arc::new(Mutex::new(crate::misc::TextServicesState::new()));
    let autofill = Arc::new(Mutex::new(crate::misc::AutofillState::new()));
    let audio = Arc::new(Mutex::new(crate::misc::AudioState::new()));
    host.set_audio_state(Arc::clone(&audio));
    let gfx = Arc::new(Mutex::new(crate::misc::GraphicsStatsState::new()));
    let net = Arc::new(Mutex::new(crate::misc::NetState::new()));
    let game = Arc::new(Mutex::new(crate::misc::GameState::new()));
    let virtualdevice = Arc::new(Mutex::new(crate::misc::VirtualDeviceState::new()));
    let contentcapture = Arc::new(Mutex::new(crate::misc::ContentCaptureState::new()));
    let voice = Arc::new(Mutex::new(crate::misc::VoiceState::new()));
    let future = Arc::new(Mutex::new(crate::misc::FutureState::new()));
    let ime = crate::ime::shared();
    let clipboard = crate::clipboard::shared();
    let permission = Arc::new(Mutex::new(crate::declared::PermissionState::new()));
    let users = Arc::new(Mutex::new(crate::declared::UserState::new()));
    let notification = Arc::new(Mutex::new(
        crate::declared::notification_state_with_toast_dependencies(
            Arc::clone(&permissions),
            Arc::clone(&atms),
            Arc::clone(&a11y),
            Arc::clone(&pms_shared),
        ),
    ));
    let statusbar = Arc::new(Mutex::new(crate::declared::StatusBarState::new()));
    let connectivity = Arc::new(Mutex::new(crate::connectivity::ConnectivityState::new()));
    host.set_connectivity_state(Some(Arc::clone(&connectivity)));
    let shortcuts = Arc::new(Mutex::new(crate::extras::ShortcutState::new()));
    let jobs = Arc::new(Mutex::new(crate::job_scheduler::JobState::new()));
    let power = Arc::new(Mutex::new(crate::extras::PowerState::new()));
    host.set_power_state(Some(Arc::clone(&power)));
    let thermal = Arc::new(Mutex::new(crate::extras::ThermalState::new()));
    host.set_thermal_state(Some(Arc::clone(&thermal)));
    let time_detector = Arc::new(Mutex::new(crate::time_detector::TimeDetectorState::new()));
    host.set_time_detector_state(Some(Arc::clone(&time_detector)));
    let alarm = Arc::new(Mutex::new(crate::alarm_manager::AlarmState::new()));
    let notification_for_atms = Arc::clone(&notification);
    {
        let mut guard = atms
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.ams.alarm = Some(Arc::clone(&alarm));
        guard.ams.jobs = Some(Arc::clone(&jobs));
        guard.ams.notification = Some(notification_for_atms);
        guard.ams.shortcuts = Some(Arc::clone(&shortcuts));
    }
    host.set_alarm_state(Arc::clone(&alarm));
    host.set_job_state(Arc::clone(&jobs));

    // ATMS shares one state across the three interfaces.
    let atms_am = Arc::clone(&atms);
    let atms_at = Arc::clone(&atms);

    host.register("activity", "android.app.IActivityManager", move |w| {
        Box::new(crate::atms::AtmsService::new(
            crate::atms::AtmsInterface::ActivityManager,
            Arc::clone(&atms_am),
            w,
        )) as Box<dyn ServiceObject>
    });
    host.register(
        "activity_task",
        "android.app.IActivityTaskManager",
        move |w| {
            Box::new(crate::atms::AtmsService::new(
                crate::atms::AtmsInterface::ActivityTaskManager,
                Arc::clone(&atms_at),
                w,
            )) as Box<dyn ServiceObject>
        },
    );
    // MPROC1: the capture target itself. It has no process and no app-facing
    // AIDL surface; it is a session service so the control op and
    // `ServiceManager` can name it.
    let intents_service = Arc::clone(&intents);
    host.register("package", "android.content.pm.IPackageManager", {
        // One PMS state for the session (MODA11Y2 reads the installed service
        // list from it), wired to the one runtime-permission table (MODNOTIF2).
        let pms_state = Arc::clone(&pms_shared);
        let pms_permissions = Arc::clone(&permissions);
        move |mut w| {
            w.package_installer = package_installer;
            {
                let mut state = pms_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.runtime_permissions.is_none() {
                    state.runtime_permissions = Some(Arc::clone(&pms_permissions));
                }
                // The manifest's grants are the install-time half of the table, so
                // the `permissions` module can tell a declared permission from an
                // undeclared one.
                let mut store = pms_permissions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if store.package.is_empty() {
                    let declared = if state.primary().package.requested_permissions.is_empty() {
                        state.primary().granted_permissions.clone()
                    } else {
                        state.primary().package.requested_permissions.clone()
                    };
                    store.set_install_time(
                        &state.primary().package.package_name.clone(),
                        &declared,
                    );
                }
                // SYSUI3B: the same moment publishes the package's own
                // `<permission>` declarations, so `getPermissionInfo` for a
                // custom permission and this table's package identity agree.
                store.set_declared_permissions(
                    &state.primary().package.package_name.clone(),
                    &state.primary().declared_permissions.clone(),
                );
                store.set_uid_grants(state.uid_grants());
                store.set_storage_targets(state.storage_targets());
            }
            let pms = Arc::clone(&pms_state);
            Box::new(crate::pms::PmsService::new(pms, w)) as Box<dyn ServiceObject>
        }
    });
    host.register(
        crate::intents::SERVICE_NAME,
        crate::intents::DESCRIPTOR,
        move |_w| {
            Box::new(crate::intents::IntentBrokerService::new(Arc::clone(
                &intents_service,
            ))) as Box<dyn ServiceObject>
        },
    );
    // ADR-0031: the `webviewupdate` peer is wall 3 of
    // `WebViewFactory.getProvider()` — `getUpdateService()` ->
    // `ServiceManager.getService("webviewupdate")` -> a null service NPEs inside
    // `waitForAndGetProvider()` and surfaces as
    // `MissingWebViewPackageException`. It answers from the **same** package
    // state `PackageManager` serves (`pms_shared`, the one the accessibility
    // module and the runtime-permission table are wired to), so the provider
    // record cannot drift from the package's own record; with no provider
    // package installed it answers "no provider" (null record, non-OK status),
    // never a fake success. It is published here, after the single PMS
    // registration above and never as a second `package` factory: a second
    // factory would replace MODNOTIF2's one-store PMS with a table-less one.
    host.register_dynamic_named(
        "webviewupdate",
        crate::webview::DESCRIPTOR,
        Box::new(crate::webview::WebViewUpdateService::new(Arc::clone(
            &pms_shared,
        ))),
    );
    let display_projection = Arc::clone(&projection);
    let permissions_for_display = Arc::clone(&permissions);
    host.register(
        "display",
        "android.hardware.display.IDisplayManager",
        move |_w| {
            Box::new(
                crate::display::DisplayService::new_with_projection(
                    Arc::clone(&display),
                    Arc::clone(&display_projection),
                )
                .with_permissions(Arc::clone(&permissions_for_display)),
            ) as Box<dyn ServiceObject>
        },
    );
    host.register(
        "accessibility",
        "android.view.accessibility.IAccessibilityManager",
        move |_w| {
            Box::new(crate::misc::A11yService::new(Arc::clone(&a11y))) as Box<dyn ServiceObject>
        },
    );
    host.register(
        "autofill",
        "android.view.autofill.IAutoFillManager",
        move |_w| {
            Box::new(crate::misc::AutofillService::new(Arc::clone(&autofill)))
                as Box<dyn ServiceObject>
        },
    );
    host.register(
        "textservices",
        "com.android.internal.textservice.ITextServicesManager",
        move |_w| {
            Box::new(crate::misc::TextServicesService::new(Arc::clone(
                &textservices,
            ))) as Box<dyn ServiceObject>
        },
    );
    host.register("media_router", "android.media.IMediaRouterService", {
        let packages = Arc::clone(&pms_shared);
        let router_audio = Arc::clone(&audio);
        move |_w| {
            Box::new(crate::misc::MediaRouterService::new(
                Arc::clone(&packages),
                Arc::clone(&router_audio),
            )) as Box<dyn ServiceObject>
        }
    });
    host.register("audio", "android.media.IAudioService", {
        let audio_permissions = Arc::clone(&permissions);
        move |_w| {
            Box::new(crate::misc::AudioService::with_permissions(
                Arc::clone(&audio),
                Some(Arc::clone(&audio_permissions)),
            )) as Box<dyn ServiceObject>
        }
    });
    host.register("graphicsstats", "android.view.IGraphicsStats", move |_w| {
        Box::new(crate::misc::GraphicsStatsService::new(Arc::clone(&gfx))) as Box<dyn ServiceObject>
    });
    host.register(
        "network_management",
        "android.os.INetworkManagementService",
        move |_w| {
            Box::new(crate::misc::NetService::new(Arc::clone(&net))) as Box<dyn ServiceObject>
        },
    );
    host.register("game", "android.app.IGameManagerService", move |_w| {
        Box::new(crate::misc::GameService::new(Arc::clone(&game))) as Box<dyn ServiceObject>
    });
    host.register(
        "virtualdevice",
        "android.companion.virtual.IVirtualDeviceManager",
        move |_w| {
            Box::new(crate::misc::VirtualDeviceService::new(Arc::clone(
                &virtualdevice,
            ))) as Box<dyn ServiceObject>
        },
    );
    host.register(
        "content_capture",
        "android.view.contentcapture.IContentCaptureManager",
        move |_w| {
            Box::new(crate::misc::ContentCaptureService::new(Arc::clone(
                &contentcapture,
            ))) as Box<dyn ServiceObject>
        },
    );
    host.register(
        "voiceinteraction",
        "com.android.internal.app.IVoiceInteractionManagerService",
        move |_w| {
            Box::new(crate::misc::VoiceService::new(Arc::clone(&voice))) as Box<dyn ServiceObject>
        },
    );
    let future_service = Arc::clone(&future);
    host.register(
        "androidfuture",
        "com.android.internal.infra.IAndroidFuture",
        move |_w| {
            Box::new(crate::misc::FutureService::new(Arc::clone(&future_service)))
                as Box<dyn ServiceObject>
        },
    );
    // W26: the sensor server (see the `NAMES` entry above for why it exists).
    // It is a raw node (`android.gui.*` has no decoded table) published under
    // the `ServiceManager` name the framework asks for, so `checkService`
    // answers on the first try and `SensorManager` never enters its retry loop.
    //
    // MODSENS: the node is `core`'s, with **no feed** — the stock answer of a
    // device without sensors (empty list). The `sensors` module installs a feed
    // into this same node while attached, so a hot attach does not invalidate a
    // binder the app already holds (an app keeps the `ISensorServer` proxy for
    // its whole life). `core`'s manifest therefore does not claim the name; see
    // `core_module::FILLED_BY_MODULE`.
    let sensors = Arc::new(Mutex::new(crate::sensors::SensorHub::default()));
    crate::sensors::install(host, Arc::clone(&sensors));
    // K5: the two raw nodes above. Neither interface has a decoded
    // `acos-aidl` table (their own `raw_transact` answers the exact wire
    // shape), so they are dynamic nodes registered under their real
    // `ServiceManager` names — `checkService` answers on the first try.
    //
    // MODLOC3: `location` is `core`'s node as well
    // (`core_module::FILLED_BY_MODULE`). What is published here is the
    // disabled-device answer; the `location` module fills the same object while
    // it is attached, so a guest's cached `ILocationManager` proxy survives a
    // hot attach and a detach only empties the node again.
    crate::modules::location::install(host);
    host.register_dynamic_named(
        "trust",
        crate::extras::TRUST_DESCRIPTOR,
        Box::new(crate::extras::TrustService::new()),
    );
    host.register_dynamic_named(
        "restrictions",
        crate::extras::RESTRICTIONS_DESCRIPTOR,
        Box::new(crate::extras::RestrictionsService::new()),
    );
    host.register_dynamic_named(
        "locale",
        crate::extras::LOCALE_DESCRIPTOR,
        Box::new(crate::extras::LocaleService::with_deps(
            Arc::clone(&locale),
            Arc::clone(&pms_shared),
            Arc::clone(&permissions),
            Arc::clone(&wms_state),
        )),
    );
    host.register_dynamic_named(
        "deviceidle",
        crate::extras::DEVICEIDLE_DESCRIPTOR,
        Box::new(crate::extras::DeviceIdleService::new()),
    );
    host.register_dynamic_named(
        "device_identifiers",
        crate::extras::DEVICE_IDENTIFIERS_DESCRIPTOR,
        Box::new(crate::extras::DeviceIdentifiersService::new()),
    );
    host.register_dynamic_named(
        crate::time_detector::SERVICE_NAME,
        crate::time_detector::DESCRIPTOR,
        Box::new(crate::time_detector::TimeDetectorService::new(
            time_detector,
        )),
    );
    host.register_dynamic_named(
        "uri_grants",
        crate::uri_grants::DESCRIPTOR,
        Box::new(crate::uri_grants::UriGrantsService::with_store(
            Arc::clone(&pms_shared),
            Arc::clone(&uri_grants),
        )),
    );
    let contentservice = Arc::clone(&settings);
    let content_shared = Arc::clone(&shared);
    let content_pms = Arc::clone(&pms_shared);
    let content_permissions = Arc::clone(&permissions);
    let sync_state = crate::provider::SyncState::new(
        Arc::clone(&pms_shared),
        Arc::clone(&atms),
        Arc::clone(&account_state),
        host.node_registrar(),
    );
    host.set_sync_state(Arc::clone(&sync_state));
    let content_sync = Arc::clone(&sync_state);
    host.register("content", "android.content.IContentService", move |_w| {
        Box::new(
            crate::provider::ContentServiceService::new(Arc::clone(&contentservice))
                .with_shared_storage(Arc::clone(&content_shared))
                .with_pms(Arc::clone(&content_pms))
                .with_permissions(Arc::clone(&content_permissions))
                .with_sync(Arc::clone(&content_sync)),
        ) as Box<dyn ServiceObject>
    });
    let input_dispatch = Arc::clone(input_host.state());
    let input_permissions = Arc::clone(&permissions);
    host.register("input", "android.hardware.input.IInputManager", move |_w| {
        Box::new(
            crate::misc::InputService::new(Arc::clone(&input))
                .with_permissions(Some(Arc::clone(&input_permissions)))
                .with_input(Arc::clone(&input_dispatch)),
        ) as Box<dyn ServiceObject>
    });

    // T-38: the in-process IME. `IInputMethodSession`/`IImeTracker` are
    // auxiliary binders a real IME would hold; registering them keeps the
    // decoded transactions routable instead of silently missing. REL3I: the
    // ART entry point (`install_with_handles`) attaches the session binder and
    // the WMS state afterwards, which is what selects the bound IME mode.
    host.register_aux("com.android.internal.inputmethod.IInputMethodSession");
    host.register_aux("com.android.internal.inputmethod.IImeTracker");
    // W13: the focus path's `startInputOrWindowGainedFocus` carries a real
    // `EditorInfo` and returns a real `InputBindResult`, neither of which the
    // generic `Value` codec can express. Register the manager as a dynamic
    // node so `ServiceHost` routes it to `raw_transact`; every other method
    // delegates to `ImeService`'s generic layout (see `ime_wire.rs`).
    let ime_manager = Arc::clone(&ime);
    host.register_dynamic_named(
        "input_method",
        "com.android.internal.view.IInputMethodManager",
        Box::new(crate::ime_wire::ImeWireService::new(ime_manager)),
    );
    let ime_session = Arc::clone(&ime);
    host.register(
        "ime_session",
        "com.android.internal.inputmethod.IInputMethodSession",
        move |_w| {
            Box::new(crate::ime::ImeSessionService::new(Arc::clone(&ime_session)))
                as Box<dyn ServiceObject>
        },
    );
    let ime_tracker = Arc::clone(&ime);
    host.register(
        "ime_tracker",
        "com.android.internal.inputmethod.IImeTracker",
        move |_w| {
            Box::new(crate::ime::ImeTrackerService::new(Arc::clone(&ime_tracker)))
                as Box<dyn ServiceObject>
        },
    );

    // T-39: clipboard + the declared service set. Read access needs the
    // permission table, the focused uid and the default IME; auto-clear reads
    // the clipboard DeviceConfig namespace from the settings state.
    let clipboard_permissions = Arc::clone(&permissions);
    let clipboard_atms = Arc::clone(&atms);
    let clipboard_settings = Arc::clone(&settings);
    host.register("clipboard", "android.content.IClipboard", move |_w| {
        Box::new(
            crate::clipboard::ClipboardService::new(Arc::clone(&clipboard))
                .with_permissions(Arc::clone(&clipboard_permissions))
                .with_atms(Arc::clone(&clipboard_atms))
                .with_settings(Arc::clone(&clipboard_settings)),
        ) as Box<dyn ServiceObject>
    });
    host.register(
        "appops",
        "com.android.internal.app.IAppOpsService",
        {
            // AppOps checks answer from the session's one live permission table,
            // not the legacy empty manifest list.
            let core_store = Arc::clone(&permissions);
            move |_w| {
                Box::new(crate::declared::AppOpsService::with_store(
                    Arc::clone(&appops),
                    Arc::clone(&core_store),
                )) as Box<dyn ServiceObject>
            }
        },
    );
    host.register(
        "permission",
        "android.permission.IPermissionManager",
        {
            // BINDERPID: core's `IPermissionManager` answers
            // `checkUidPermission` (the `Context.checkCallingPermission` path)
            // from the session's one permission table, so it cannot disagree with
            // the `system.permissions` module that takes the name over.
            let core_store = Arc::clone(&permissions);
            move |_w| {
                Box::new(crate::declared::PermissionService::with_store(
                    Arc::clone(&permission),
                    Arc::clone(&core_store),
                )) as Box<dyn ServiceObject>
            }
        },
    );
    host.register("user", "android.os.IUserManager", move |_w| {
        Box::new(crate::declared::UserService::new(Arc::clone(&users))) as Box<dyn ServiceObject>
    });
    let uimode_wms = Arc::clone(&wms_state);
    host.register("uimode", "android.app.IUiModeManager", move |_w| {
        Box::new(
            crate::declared::UiModeService::new(Arc::clone(&uimode))
                .with_wms(Arc::clone(&uimode_wms)),
        ) as Box<dyn ServiceObject>
    });
    // The runtime plays the system-UI role for toasts, so it needs the state.
    host.set_notification_state(Arc::clone(&notification));
    host.set_statusbar_state(Arc::clone(&statusbar));
    host.register(
        "notification",
        "android.app.INotificationManager",
        move |_w| {
            Box::new(crate::declared::NotificationService::new(Arc::clone(
                &notification,
            ))) as Box<dyn ServiceObject>
        },
    );
    host.register(
        "statusbar",
        "com.android.internal.statusbar.IStatusBarService",
        move |_w| {
            Box::new(crate::declared::StatusBarService::new(Arc::clone(
                &statusbar,
            ))) as Box<dyn ServiceObject>
        },
    );
    host.register(
        "connectivity",
        "android.net.IConnectivityManager",
        move |_w| {
            Box::new(crate::connectivity::ConnectivityService::new(Arc::clone(
                &connectivity,
            ))) as Box<dyn ServiceObject>
        },
    );
    let mount_pms = Arc::clone(&pms_shared);
    host.register("mount", "android.os.storage.IStorageManager", move |_w| {
        Box::new(crate::extras::StorageService::with_pms(Arc::clone(
            &mount_pms,
        ))) as Box<dyn ServiceObject>
    });
    let shortcut_pms = Arc::clone(&pms_shared);
    host.register(
        "shortcut",
        "android.content.pm.IShortcutService",
        move |_w| {
            Box::new(crate::extras::ShortcutService::with_pms(
                Arc::clone(&shortcuts),
                Arc::clone(&shortcut_pms),
            )) as Box<dyn ServiceObject>
        },
    );
    let jobs_pms = Arc::clone(&pms_shared);
    host.register("jobscheduler", "android.app.job.IJobScheduler", move |_w| {
        Box::new(crate::job_scheduler::JobSchedulerService::with_pms(
            Arc::clone(&jobs),
            Arc::clone(&jobs_pms),
        )) as Box<dyn ServiceObject>
    });
    let power_permissions = Arc::clone(&permissions);
    let power_settings = Arc::clone(&settings);
    host.register("power", "android.os.IPowerManager", move |_w| {
        Box::new(crate::extras::PowerService::with_dependencies(
            Arc::clone(&power),
            Arc::clone(&power_permissions),
            Arc::clone(&power_settings),
        )) as Box<dyn ServiceObject>
    });
    let account_service = Arc::clone(&account_state);
    host.register("account", "android.accounts.IAccountManager", move |_w| {
        Box::new(crate::account::AccountService::new(Arc::clone(
            &account_service,
        ))) as Box<dyn ServiceObject>
    });
    let thermal_state = Arc::clone(&thermal);
    host.register("thermalservice", "android.os.IThermalService", move |_w| {
        Box::new(crate::extras::ThermalService::with_state(Arc::clone(
            &thermal_state,
        ))) as Box<dyn ServiceObject>
    });
    let widget_pms = Arc::clone(&pms_shared);
    host.register(
        "appwidget",
        "com.android.internal.appwidget.IAppWidgetService",
        move |_w| {
            Box::new(crate::extras::AppWidgetService::with_pms(Arc::clone(
                &widget_pms,
            ))) as Box<dyn ServiceObject>
        },
    );
    let alarm_pms = Arc::clone(&pms_shared);
    host.register("alarm", "android.app.IAlarmManager", move |w| {
        Box::new(
            crate::alarm_manager::AlarmService::with_pms_and_nodes(
                Arc::clone(&alarm),
                Arc::clone(&alarm_pms),
                w.nodes,
            )
            .with_time_control(w.guest_commands, w.guest_clock_offset_ms),
        ) as Box<dyn ServiceObject>
    });
    // TrafficStats only needs the binder to resolve; a real network manager is
    // out of scope on a device with no network.
    host.register_aux("android.net.INetworkStatsService");
    host.alias_service_name("permissionmgr", "android.permission.IPermissionManager");

    // IActivityClientController and IContentProvider are addressed through the
    // aux binders but still need dispatch objects.
    let atms_acc2 = Arc::clone(&atms);
    host.register(
        "activity_client_controller",
        "android.app.IActivityClientController",
        move |w| {
            Box::new(crate::atms::AtmsService::new(
                crate::atms::AtmsInterface::ClientController,
                Arc::clone(&atms_acc2),
                w,
            )) as Box<dyn ServiceObject>
        },
    );
    // Register the content-provider binder so `getContentProvider` can return a
    // handle the dispatcher routes. Record the binder for the runtime AMS
    // bridge, which materialises the `ContentProviderHolder` reply.
    let settings_provider = Arc::clone(&settings);
    let settings_atms = Arc::clone(&atms);
    let settings_binder =
        host.register("settings", "android.content.IContentProvider", move |_w| {
            Box::new(
                crate::provider::ProviderService::new(Arc::clone(&settings_provider))
                    .with_atms(Arc::clone(&settings_atms)),
            ) as Box<dyn ServiceObject>
        });
    crate::provider::set_settings_provider_binder(settings_binder.0);
    // The `ContentProviderConnection` token a `getContentProvider` holder
    // carries; the framework writes it back to `removeContentProvider` /
    // `refContentProvider`, never transacts on it.
    let connection = host.register_dynamic(
        "com.android.server.am.ContentProviderConnection",
        Box::new(crate::provider::ProviderConnectionService),
    );
    // Register the host-backed File & Photo Picker provider (`com.acos.picker`)
    // as a dynamic `IContentProvider` node so `ContentResolver` calls against
    // `content://com.acos.picker/<id>/<name>` resolve via `getContentProvider`
    // without spawning any guest process.
    let picker_binder = host.register_dynamic(
        crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR,
        Box::new(crate::picker_provider::PickerProviderService::new(
            Arc::clone(&picker),
        )),
    );
    let picker_connection = host.register_dynamic(
        "com.android.server.am.ContentProviderConnection",
        Box::new(crate::provider::ProviderConnectionService),
    );
    let media_binder = host.register_dynamic(
        crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR,
        Box::new(crate::media_provider::MediaProviderService::new(
            Arc::clone(&shared),
            Arc::clone(&permissions),
        )),
    );
    let media_connection = host.register_dynamic(
        "com.android.server.am.ContentProviderConnection",
        Box::new(crate::provider::ProviderConnectionService),
    );
    let external_storage_binder = host.register_dynamic(
        crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR,
        Box::new(crate::external_storage::ExternalStorageProviderService::new(
            Arc::clone(&shared),
            Arc::clone(&picker),
        )),
    );
    let external_storage_connection = host.register_dynamic(
        "com.android.server.am.ContentProviderConnection",
        Box::new(crate::provider::ProviderConnectionService),
    );
    let downloads_state = Arc::new(Mutex::new(crate::download_provider::DownloadState::default()));
    host.set_downloads(Arc::clone(&downloads_state));
    let downloads_binder = host.register_dynamic(
        crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR,
        Box::new(crate::download_provider::DownloadProviderService::new(
            Arc::clone(&downloads_state),
            Arc::clone(&shared),
            Arc::clone(&permissions),
        )),
    );
    let downloads_connection = host.register_dynamic(
        "com.android.server.am.ContentProviderConnection",
        Box::new(crate::provider::ProviderConnectionService),
    );
    // Serve `settings` and `com.acos.picker` from the provider registry:
    // `IActivityManager.getContentProvider` answers with these binders.
    if let Ok(mut state) = atms.lock() {
        state
            .provider_registry
            .register(crate::provider::ProviderEntry {
                authority: "settings".into(),
                package: "com.android.providers.settings".into(),
                class: "SettingsProvider".into(),
                process_name: "android.process.settings".into(),
                read_permission: "android.permission.READ_SETTINGS".into(),
                write_permission: "android.permission.WRITE_SETTINGS".into(),
                exported: false,
                grant_uri_permissions: false,
                init_order: 0,
                binder: settings_binder.0,
                connection: connection.0,
                // The provider is served in-process, but the holder still
                // carries a real connection token so the framework's own
                // reference counting and release path are exercised.
                no_release_needed: false,
            });
        state
            .provider_registry
            .register(crate::provider::ProviderEntry {
                authority: crate::picker_provider::PICKER_AUTHORITY.into(),
                package: crate::picker_provider::PICKER_PACKAGE.into(),
                class: crate::picker_provider::PICKER_CLASS.into(),
                process_name: crate::picker_provider::PICKER_PROCESS.into(),
                read_permission: String::new(),
                write_permission: String::new(),
                exported: true,
                grant_uri_permissions: true,
                init_order: 0,
                binder: picker_binder.0,
                connection: picker_connection.0,
                no_release_needed: false,
            });
        state
            .provider_registry
            .register(crate::provider::ProviderEntry {
                authority: crate::media_provider::MEDIA_AUTHORITY.into(),
                package: crate::media_provider::MEDIA_PACKAGE.into(),
                class: crate::media_provider::MEDIA_CLASS.into(),
                process_name: crate::media_provider::MEDIA_PROCESS.into(),
                read_permission: String::new(),
                write_permission: String::new(),
                exported: true,
                grant_uri_permissions: true,
                init_order: 0,
                binder: media_binder.0,
                connection: media_connection.0,
                no_release_needed: false,
            });
        state
            .provider_registry
            .register(crate::provider::ProviderEntry {
                authority: crate::picker_provider::EXTERNAL_STORAGE_AUTHORITY.into(),
                package: crate::external_storage::EXTERNAL_STORAGE_PACKAGE.into(),
                class: crate::external_storage::EXTERNAL_STORAGE_CLASS.into(),
                process_name: crate::external_storage::EXTERNAL_STORAGE_PROCESS.into(),
                read_permission: String::new(),
                write_permission: String::new(),
                exported: true,
                grant_uri_permissions: true,
                init_order: 0,
                binder: external_storage_binder.0,
                connection: external_storage_connection.0,
                no_release_needed: false,
            });
        state
            .provider_registry
            .register(crate::provider::ProviderEntry {
                authority: crate::download_provider::DOWNLOAD_AUTHORITY.into(),
                package: crate::download_provider::DOWNLOAD_PACKAGE.into(),
                class: crate::download_provider::DOWNLOAD_CLASS.into(),
                process_name: crate::download_provider::DOWNLOAD_PROCESS.into(),
                read_permission: String::new(),
                write_permission: String::new(),
                exported: true,
                grant_uri_permissions: true,
                init_order: 0,
                binder: downloads_binder.0,
                connection: downloads_connection.0,
                no_release_needed: false,
            });
    }
    // Point the aux binder at the registered controller entry.
    let _ = (controller, provider);
    live
}

/// Attach the aux binders to the host's registered entries.
///
/// `register_aux` creates a binder before the corresponding service entry is
/// registered; this reconciles the two so `getActivityClientController()` and
/// `getContentProvider()` return a binder the dispatcher can route.
pub fn reconcile_aux(host: &mut ServiceHost) {
    // Kept for callers that register aux binders explicitly; the standard
    // install order already produces a consistent table.
    let _ = host.aux("android.app.IActivityClientController");
}

#[cfg(test)]
mod t21_tests {
    use super::*;
    use crate::host::ServiceHost;

    #[test]
    fn names_map_to_descriptors_and_unknowns_are_none() {
        assert_eq!(
            descriptor_for("package"),
            Some("android.content.pm.IPackageManager")
        );
        assert_eq!(
            descriptor_for("activity"),
            Some("android.app.IActivityManager")
        );
        assert_eq!(name_for("android.app.IActivityManager"), Some("activity"));
        assert_eq!(descriptor_for("definitely.not.a.service"), None);
        assert_eq!(name_for("android.os.IBinder"), None);
    }

    #[test]
    fn check_service_returns_a_binder_for_a_known_name_and_none_otherwise() {
        let mut host = ServiceHost::standard();
        let package = host
            .check_service("package")
            .expect("lookup is infallible")
            .expect("package is registered");
        assert_eq!(
            host.descriptor_of(package),
            Some("android.content.pm.IPackageManager")
        );
        assert!(host.check_service("not.here").unwrap().is_none());
        assert!(host.service_names().contains(&"package"));
    }

    #[test]
    fn add_service_through_the_host_is_not_reachable_from_an_app() {
        // `IServiceManager.addService` is system-only; the host answers a
        // structured unsupported error rather than a silent success.
        let mut host = ServiceHost::standard();
        let sm = host
            .binder_for_descriptor("android.os.IServiceManager")
            .expect("service manager binder");
        let method = host
            .method("android.os.IServiceManager", "addService")
            .expect("addService table entry")
            .clone();
        let mut data = crate::codec::build_request(
            "android.os.IServiceManager",
            &method,
            &[
                crate::value::Value::Str(Some("test.svc".into())),
                crate::value::Value::Binder(None),
                crate::value::Value::Bool(false),
                crate::value::Value::Int(0),
            ],
        )
        .expect("build request");
        data.set_data_position(0);
        let mut reply = acos_parcel::Parcel::new();
        let err = host
            .transact(sm, method.code, &mut data, &mut reply, 0)
            .expect_err("addService must fail");
        assert!(matches!(
            err,
            crate::error::ServiceError::UnsupportedAndroidApi { .. }
        ));
    }
}

/// The window-stack sink the session calls after a window is added or removed:
/// it queues one `TYPE_WINDOWS_CHANGED` per change and returns the
/// `IAccessibilityServiceClient.onAccessibilityEvent` deliveries the bound
/// service owes (AOSP `AccessibilityWindowManager` /
/// `notifyAccessibilityEvent`, which delivers a cache-critical event even when
/// the service did not subscribe to it).
///
/// The window session calls this with its own state lock released, so the two
/// states are never held in both orders.
#[must_use]
pub fn a11y_window_changes(
    a11y: std::sync::Arc<std::sync::Mutex<crate::misc::A11yState>>,
) -> crate::window_session::WindowStackSink {
    std::sync::Arc::new(move |change: crate::window_session::WindowStackChange| {
        let changes = match change {
            crate::window_session::WindowStackChange::Added(window) => {
                (window, crate::a11y_bind::WINDOWS_CHANGE_ADDED)
            }
            crate::window_session::WindowStackChange::Removed(window) => {
                (window, crate::a11y_bind::WINDOWS_CHANGE_REMOVED)
            }
        };
        let mut state = a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.record_window_change(changes.0, changes.1);
        crate::a11y_bind::windows_changed_deliveries(&mut state)
    })
}
