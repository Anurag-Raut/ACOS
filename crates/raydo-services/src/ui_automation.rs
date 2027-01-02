//! `android.app.IUiAutomationConnection`: the system-side connection of the
//! instrumented test process's `UiAutomation`.
//!
//! One node exists per instrumentation run. `connect` registers the automation's
//! `IAccessibilityServiceClient` with the session's accessibility state and
//! calls its `init(connection, connectionId, windowToken)`. `disconnect` and
//! `shutdown` clear that registration. The remaining transactions of the
//! interface drive input injection, screenshots, permissions, rotation and shell
//! commands.

use std::sync::{Arc, Mutex};

use raydo_parcel::{BinderId, Parcel};

use crate::error::{Result, ServiceError};
use crate::exception::{
    write_exception, write_no_exception, EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE,
    EX_SECURITY, EX_UNSUPPORTED_OPERATION,
};
use crate::host::{CallResult, PendingDelivery, ServiceObject, UnsupportedNote};
use crate::misc::{A11yAutomation, A11yState};
use crate::shell::{PfdShellIo, ShellRunnerHandle};
use crate::value::{Parcelable, Value};

/// `android.app.IUiAutomationConnection`.
pub const UI_AUTOMATION_DESCRIPTOR: &str = "android.app.IUiAutomationConnection";

/// `UiAutomation.FLAG_DONT_USE_ACCESSIBILITY`.
const FLAG_DONT_USE_ACCESSIBILITY: i32 = 2;

/// `UiAutomation.ROTATION_UNFREEZE`.
const UI_AUTOMATION_ROTATION_UNFREEZE: i32 = -2;

/// Connection id the automation receives in `IAccessibilityServiceClient.init`.
pub const UI_AUTOMATION_CONNECTION_ID: i32 = 0x7A11_0001;

const CONNECT: u32 = 1;
const DISCONNECT: u32 = 2;
const INJECT_INPUT_EVENT: u32 = 3;
const INJECT_INPUT_EVENT_TO_INPUT_FILTER: u32 = 4;
const SYNC_INPUT_TRANSACTIONS: u32 = 5;
const SET_ROTATION: u32 = 6;
const TAKE_SCREENSHOT: u32 = 7;
const TAKE_SURFACE_CONTROL_SCREENSHOT: u32 = 8;
const CLEAR_WINDOW_CONTENT_FRAME_STATS: u32 = 9;
const GET_WINDOW_CONTENT_FRAME_STATS: u32 = 10;
const CLEAR_WINDOW_ANIMATION_FRAME_STATS: u32 = 11;
const GET_WINDOW_ANIMATION_FRAME_STATS: u32 = 12;
const EXECUTE_SHELL_COMMAND: u32 = 13;
const GRANT_RUNTIME_PERMISSION: u32 = 14;
const REVOKE_RUNTIME_PERMISSION: u32 = 15;
const ADOPT_SHELL_PERMISSION_IDENTITY: u32 = 16;
const DROP_SHELL_PERMISSION_IDENTITY: u32 = 17;
const SHUTDOWN: u32 = 18;
const EXECUTE_SHELL_COMMAND_WITH_STDERR: u32 = 19;
const GET_ADOPTED_SHELL_PERMISSIONS: u32 = 20;

/// The transaction method name for each code of the API 34 interface.
const METHOD_NAMES: [(u32, &str); 20] = [
    (CONNECT, "connect"),
    (DISCONNECT, "disconnect"),
    (INJECT_INPUT_EVENT, "injectInputEvent"),
    (INJECT_INPUT_EVENT_TO_INPUT_FILTER, "injectInputEventToInputFilter"),
    (SYNC_INPUT_TRANSACTIONS, "syncInputTransactions"),
    (SET_ROTATION, "setRotation"),
    (TAKE_SCREENSHOT, "takeScreenshot"),
    (TAKE_SURFACE_CONTROL_SCREENSHOT, "takeSurfaceControlScreenshot"),
    (CLEAR_WINDOW_CONTENT_FRAME_STATS, "clearWindowContentFrameStats"),
    (GET_WINDOW_CONTENT_FRAME_STATS, "getWindowContentFrameStats"),
    (CLEAR_WINDOW_ANIMATION_FRAME_STATS, "clearWindowAnimationFrameStats"),
    (GET_WINDOW_ANIMATION_FRAME_STATS, "getWindowAnimationFrameStats"),
    (EXECUTE_SHELL_COMMAND, "executeShellCommand"),
    (GRANT_RUNTIME_PERMISSION, "grantRuntimePermission"),
    (REVOKE_RUNTIME_PERMISSION, "revokeRuntimePermission"),
    (ADOPT_SHELL_PERMISSION_IDENTITY, "adoptShellPermissionIdentity"),
    (DROP_SHELL_PERMISSION_IDENTITY, "dropShellPermissionIdentity"),
    (SHUTDOWN, "shutdown"),
    (EXECUTE_SHELL_COMMAND_WITH_STDERR, "executeShellCommandWithStderr"),
    (GET_ADOPTED_SHELL_PERMISSIONS, "getAdoptedShellPermissions"),
];

/// The connection state of one `UiAutomation` run.
///
/// The node updates it on `connect`/`disconnect`/`shutdown`; the peer's input
/// path reads it before it publishes an event the test process injected.
#[derive(Debug, Clone, Copy)]
pub struct ConnectionState {
    connected: bool,
    shutdown: bool,
    /// `mOwningUid`: the UID that called `connect`; `-1` after `disconnect`.
    owning_uid: i32,
}

impl Default for ConnectionState {
    fn default() -> Self {
        Self {
            connected: false,
            shutdown: false,
            owning_uid: 0,
        }
    }
}

impl ConnectionState {
    /// AOSP `throwIfCalledByNotTrustedUidLocked`, `throwIfShutdownLocked` and
    /// `throwIfNotConnectedLocked`, in that order.
    pub fn check_callable(&self, caller_uid: i32) -> std::result::Result<(), (i32, &'static str)> {
        if caller_uid != self.owning_uid && self.owning_uid != 1000 && caller_uid != 0 {
            return Err((EX_SECURITY, "Calling from not trusted UID!"));
        }
        if self.shutdown {
            return Err((EX_ILLEGAL_STATE, "Connection shutdown!"));
        }
        if !self.connected {
            return Err((EX_ILLEGAL_STATE, "Not connected!"));
        }
        Ok(())
    }
}

/// The `IUiAutomationConnection` node of one instrumentation run.
pub struct UiAutomationConnection {
    a11y: Arc<Mutex<A11yState>>,
    connection: BinderId,
    window_token: BinderId,
    pending: Vec<PendingDelivery>,
    status: Arc<Mutex<ConnectionState>>,
    runner: Option<ShellRunnerHandle>,
    unsupported_notes: Vec<UnsupportedNote>,
    animation_stats_noted: bool,
}

impl UiAutomationConnection {
    /// Create the node with the automation's `IAccessibilityServiceConnection`
    /// binder and overlay window token.
    #[must_use]
    pub fn new(
        a11y: Arc<Mutex<A11yState>>,
        connection: BinderId,
        window_token: BinderId,
    ) -> Self {
        Self::with_status(
            a11y,
            connection,
            window_token,
            Arc::new(Mutex::new(ConnectionState::default())),
        )
    }

    /// Create the node with a connection state the caller also holds.
    #[must_use]
    pub fn with_status(
        a11y: Arc<Mutex<A11yState>>,
        connection: BinderId,
        window_token: BinderId,
        status: Arc<Mutex<ConnectionState>>,
    ) -> Self {
        Self {
            a11y,
            connection,
            window_token,
            pending: Vec::new(),
            status,
            runner: None,
            unsupported_notes: Vec::new(),
            animation_stats_noted: false,
        }
    }

    /// Attach the runner that serves `executeShellCommand`.
    #[must_use]
    pub fn with_runner(mut self, runner: Option<ShellRunnerHandle>) -> Self {
        self.runner = runner;
        self
    }

    fn status(&self) -> std::sync::MutexGuard<'_, ConnectionState> {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn trusted_caller(&self) -> bool {
        let caller = raydo_parcel::calling_uid() as i32;
        let status = self.status();
        caller == status.owning_uid || status.owning_uid == 1000 || caller == 0
    }

    fn write_exception(reply: &mut Parcel, code: i32, message: &str) -> Result<bool> {
        write_exception(reply, code, message)?;
        Ok(true)
    }

    fn connect(&mut self, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        let client = data.read_strong_binder()?;
        let flags = data.read_int32()?;
        let Some(client) = client else {
            return Self::write_exception(
                reply,
                EX_ILLEGAL_ARGUMENT,
                "Client cannot be null!",
            );
        };
        {
            let mut status = self.status();
            if status.shutdown {
                return Self::write_exception(reply, EX_ILLEGAL_STATE, "Connection shutdown!");
            }
            if status.connected {
                return Self::write_exception(reply, EX_ILLEGAL_STATE, "Already connected.");
            }
            status.owning_uid = raydo_parcel::calling_uid() as i32;
            status.connected = true;
        }
        let use_accessibility = flags & FLAG_DONT_USE_ACCESSIBILITY == 0;
        let service_info = crate::misc::automation_service_info(flags);
        let state_deliveries = {
            let mut state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let initial_frozen_rotation = state.windows.as_ref().and_then(|windows| {
                let windows = windows
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                windows
                    .is_rotation_frozen()
                    .then(|| windows.default_display_rotation())
            });
            if let Some(permissions) = state.permissions.as_ref() {
                permissions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .drop_shell_identity();
            }
            state.automation = Some(A11yAutomation {
                client: client.0,
                connection: self.connection.0,
                connection_id: UI_AUTOMATION_CONNECTION_ID,
                window_token: self.window_token.0,
                flags,
                service_info,
                use_accessibility,
                adopted_permissions: Vec::new(),
                permission_identity: false,
                adopted_all_permissions: false,
                initial_frozen_rotation,
            });
            if use_accessibility {
                state.refs.hold(client);
                state.register_overlay_token(self.window_token.0);
            }
            crate::a11y_bind::notify_state_change(&mut state)
        };
        self.pending.extend(state_deliveries);
        if use_accessibility {
            self.pending.push(crate::a11y_bind::init_delivery(
                client.0,
                self.connection,
                UI_AUTOMATION_CONNECTION_ID,
                self.window_token,
            ));
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn disconnect_locked(&mut self) {
        {
            let mut status = self.status();
            status.owning_uid = -1;
            status.connected = false;
        }
        let (automation, permissions, windows, atms, state_deliveries) = {
            let mut state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let automation = state.automation.take();
            if let Some(automation) = &automation {
                if automation.use_accessibility {
                    state.release_overlay_token(automation.window_token);
                    state.refs.release(BinderId(automation.client));
                }
            }
            let state_deliveries = crate::a11y_bind::notify_state_change(&mut state);
            (
                automation,
                state.permissions.clone(),
                state.windows.clone(),
                state.atms.clone(),
                state_deliveries,
            )
        };
        self.pending.extend(state_deliveries);
        if let Some(permissions) = permissions {
            permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drop_shell_identity();
        }
        let Some(automation) = automation else {
            return;
        };
        match automation.initial_frozen_rotation {
            Some(rotation) => {
                let restored = match windows {
                    Some(windows) => windows
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .freeze_rotation(rotation)
                        .ok(),
                    None => u8::try_from(rotation).ok(),
                };
                if let (Some(rotation), Some(atms)) = (restored, atms) {
                    atms.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .apply_automation_rotation(Some(rotation));
                }
            }
            None => {
                if let Some(windows) = windows {
                    windows
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .thaw_rotation();
                }
                if let Some(atms) = atms {
                    atms.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .apply_automation_rotation(None);
                }
            }
        }
    }

    fn disconnect(&mut self, reply: &mut Parcel) -> Result<bool> {
        if !self.trusted_caller() {
            return Self::write_exception(reply, EX_SECURITY, "Calling from not trusted UID!");
        }
        {
            let status = self.status();
            if status.shutdown {
                return Self::write_exception(reply, EX_ILLEGAL_STATE, "Connection shutdown!");
            }
            if !status.connected {
                return Self::write_exception(
                    reply,
                    EX_ILLEGAL_STATE,
                    "Already disconnected.",
                );
            }
        }
        self.disconnect_locked();
        write_no_exception(reply);
        Ok(true)
    }

    fn shutdown(&mut self, reply: &mut Parcel) -> Result<bool> {
        let connected = self.status().connected;
        if connected && !self.trusted_caller() {
            return Self::write_exception(reply, EX_SECURITY, "Calling from not trusted UID!");
        }
        {
            let mut status = self.status();
            if status.shutdown {
                return Self::write_exception(reply, EX_ILLEGAL_STATE, "Connection shutdown!");
            }
            status.shutdown = true;
        }
        if connected {
            self.disconnect_locked();
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn check_callable(&self, reply: &mut Parcel) -> Result<bool> {
        let caller = raydo_parcel::calling_uid() as i32;
        match self.status().check_callable(caller) {
            Ok(()) => Ok(true),
            Err((code, message)) => {
                write_exception(reply, code, message)?;
                Ok(false)
            }
        }
    }

    fn take_screenshot(&mut self, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let crop = read_typed_rect(data)?;
        let captured = {
            let state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let secure = crate::a11y_native::secure_window_visible(&state);
            crate::a11y_native::capture_frame(&state)
                .ok()
                .map(|frame| if secure { blank_frame(frame) } else { frame })
        };
        let frame = captured.and_then(|frame| crop_frame(frame, crop));
        write_no_exception(reply);
        match frame {
            Some(frame) => write_screenshot_bitmap(reply, &frame)?,
            None => reply.write_int32(0),
        }
        Ok(true)
    }

    fn take_surface_control_screenshot(
        &mut self,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let handle = read_typed_surface_control_handle(data)?;
        let frame = match handle {
            None => None,
            Some(handle) => {
                let state = self
                    .a11y
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.compositor.as_ref().and_then(|compositor| {
                    let compositor = compositor
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if compositor.layer_is_secure(handle) {
                        return None;
                    }
                    compositor.capture_window_layer(handle).ok().map(|capture| {
                        crate::a11y_native::ScreenshotFrame {
                            width: capture.width,
                            height: capture.height,
                            stride: capture.stride,
                            rgba: capture.rgba,
                        }
                    })
                })
            }
        };
        write_no_exception(reply);
        match frame {
            Some(frame) => write_screenshot_bitmap(reply, &frame)?,
            None => reply.write_int32(0),
        }
        Ok(true)
    }

    fn execute_shell_command(
        &mut self,
        data: &mut Parcel,
        reply: &mut Parcel,
        include_stderr: bool,
    ) -> Result<bool> {
        let command = data.read_string16()?.unwrap_or_default();
        let sink = read_optional_pfd(data)?;
        let source = read_optional_pfd(data)?;
        let stderr_sink = if include_stderr {
            read_optional_pfd(data)?
        } else {
            None
        };
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let Some(runner) = self.runner.clone() else {
            let method = if include_stderr {
                "executeShellCommandWithStderr"
            } else {
                "executeShellCommand"
            };
            let message = format!(
                "UNSUPPORTED_ANDROID_API: UiAutomation.{method} is not available in this \
                 Session"
            );
            self.note_unsupported(
                if include_stderr {
                    EXECUTE_SHELL_COMMAND_WITH_STDERR
                } else {
                    EXECUTE_SHELL_COMMAND
                },
                method,
                &message,
            );
            return Self::write_exception(reply, EX_UNSUPPORTED_OPERATION, &message);
        };
        let io = PfdShellIo::new(sink, source, stderr_sink);
        let spawned = std::thread::Builder::new()
            .name("raydo-shell-command".into())
            .spawn(move || {
                let mut io = io;
                if let Err(error) = runner.run_shell(&command, &mut io) {
                    eprintln!("raydo-services: UiAutomation shell command failed: {error}");
                }
            });
        if let Err(error) = spawned {
            let method = if include_stderr {
                "executeShellCommandWithStderr"
            } else {
                "executeShellCommand"
            };
            let message = format!("UNSUPPORTED_ANDROID_API: cannot start shell command: {error}");
            self.note_unsupported(
                if include_stderr {
                    EXECUTE_SHELL_COMMAND_WITH_STDERR
                } else {
                    EXECUTE_SHELL_COMMAND
                },
                method,
                &message,
            );
            return Self::write_exception(reply, EX_UNSUPPORTED_OPERATION, &message);
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn sync_input_transactions(&mut self, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        let _wait_for_animations = data.read_bool()?;
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn set_rotation(&mut self, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        let rotation = data.read_int32()?;
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let (windows, atms) = {
            let state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.windows.clone(), state.atms.clone())
        };
        let Some(windows) = windows else {
            return self.unsupported(reply, SET_ROTATION, "setRotation");
        };
        if rotation == UI_AUTOMATION_ROTATION_UNFREEZE {
            windows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .thaw_rotation();
            if let Some(atms) = atms {
                atms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .apply_automation_rotation(None);
            }
        } else {
            let target = match windows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .freeze_rotation(rotation)
            {
                Ok(target) => target,
                Err(message) => {
                    return Self::write_exception(reply, EX_ILLEGAL_ARGUMENT, &message);
                }
            };
            if let Some(atms) = atms {
                atms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .apply_automation_rotation(Some(target));
            }
        }
        write_no_exception(reply);
        reply.write_int32(1);
        Ok(true)
    }

    fn window_content_frame_stats_unsupported(
        &mut self,
        data: &mut Parcel,
        reply: &mut Parcel,
        method: &str,
    ) -> Result<bool> {
        let _window_id = data.read_int32()?;
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let code = if method == "clearWindowContentFrameStats" {
            CLEAR_WINDOW_CONTENT_FRAME_STATS
        } else {
            GET_WINDOW_CONTENT_FRAME_STATS
        };
        self.unsupported(reply, code, method)
    }

    fn clear_window_animation_frame_stats(&mut self, reply: &mut Parcel) -> Result<bool> {
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn get_window_animation_frame_stats(&mut self, reply: &mut Parcel) -> Result<bool> {
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        if !self.animation_stats_noted {
            self.animation_stats_noted = true;
            self.note_unsupported(
                GET_WINDOW_ANIMATION_FRAME_STATS,
                "getWindowAnimationFrameStats",
                "UNSUPPORTED_ANDROID_API: UiAutomation.getWindowAnimationFrameStats returns \
                 empty statistics after an animation in this Session",
            );
        }
        write_no_exception(reply);
        reply.write_int32(1);
        reply.write_int64(0);
        reply.write_int64_array(None)?;
        Ok(true)
    }

    fn change_runtime_permission(
        &mut self,
        data: &mut Parcel,
        reply: &mut Parcel,
        grant: bool,
    ) -> Result<bool> {
        let package = data.read_string16()?.unwrap_or_default();
        let permission = data.read_string16()?.unwrap_or_default();
        let user_id = data.read_int32()?;
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let method = if grant {
            "grantRuntimePermission"
        } else {
            "revokeRuntimePermission"
        };
        let (pms, permissions) = {
            let state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.pms.clone(), state.permissions.clone())
        };
        let (Some(pms), Some(permissions)) = (pms, permissions) else {
            return self.unsupported(
                reply,
                if grant {
                    GRANT_RUNTIME_PERMISSION
                } else {
                    REVOKE_RUNTIME_PERMISSION
                },
                method,
            );
        };
        if user_id != 0 || package.is_empty() {
            write_no_exception(reply);
            return Ok(true);
        }
        let (primary_package, requested_in_manifest, target_sdk) = {
            let pms = pms
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(primary) = pms.lookup(None) else {
                write_no_exception(reply);
                return Ok(true);
            };
            let primary_package = primary.package.package_name.clone();
            let record = if package == primary_package {
                Some(primary)
            } else {
                pms.lookup(Some(&package))
            };
            let Some(record) = record else {
                write_no_exception(reply);
                return Ok(true);
            };
            let requested = record
                .package
                .requested_permissions
                .iter()
                .any(|name| name == &permission);
            (primary_package, requested, record.app.target_sdk)
        };
        let mut store = permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if store.package.is_empty() {
            store.set_install_time(&primary_package, &[]);
        }
        let Some(protection_level) = store.permission_protection_level(&permission) else {
            return Self::write_exception(
                reply,
                EX_ILLEGAL_ARGUMENT,
                &format!("Unknown permission: {permission}"),
            );
        };
        let is_runtime = protection_level & 0x0f == 1;
        let is_development = protection_level & 0x20 != 0;
        if !is_runtime && !is_development {
            return Self::write_exception(
                reply,
                EX_SECURITY,
                &format!(
                    "Permission {permission} requested by {package} is not a changeable \
                     permission type"
                ),
            );
        }
        let is_primary = package == primary_package || package == store.package;
        let requested = requested_in_manifest
            || (is_primary
                && (store.is_declared(&permission) || store.entry(&permission).is_some()));
        if !requested {
            return Self::write_exception(
                reply,
                EX_SECURITY,
                &format!(
                    "Package {package} has not requested permission {permission}"
                ),
            );
        }
        if target_sdk < 23 && is_runtime {
            write_no_exception(reply);
            return Ok(true);
        }
        if grant {
            store.grant_runtime(&package, &permission);
        } else {
            store.revoke_runtime(&package, &permission, None);
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn adopt_shell_permission_identity(
        &mut self,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        let uid = data.read_int32()?;
        let requested = data.read_string16_array()?;
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let owning_uid = self.status().owning_uid;
        if uid != owning_uid {
            return Self::write_exception(
                reply,
                EX_SECURITY,
                "Shell can delegate permissions only to one instrumentation at a time",
            );
        }
        let (permissions, pms) = {
            let state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (state.permissions.clone(), state.pms.clone())
        };
        let Some(permissions) = permissions else {
            return self.unsupported(reply, ADOPT_SHELL_PERMISSION_IDENTITY, "adoptShellPermissionIdentity");
        };
        let package = pms
            .as_ref()
            .map(|pms| {
                pms.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .primary()
                    .package
                    .package_name
                    .clone()
            })
            .unwrap_or_default();
        let all = requested.is_none();
        let adopted = requested.map(|items| {
            items
                .into_iter()
                .map(|item| item.unwrap_or_default())
                .collect::<Vec<_>>()
        });
        permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .adopt_shell_identity(uid, package, adopted.clone());
        {
            let mut state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(automation) = state.automation.as_mut() {
                automation.permission_identity = true;
                automation.adopted_all_permissions = all;
                automation.adopted_permissions = adopted.unwrap_or_default();
            }
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn drop_shell_permission_identity(&mut self, reply: &mut Parcel) -> Result<bool> {
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let permissions = {
            let state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.permissions.clone()
        };
        let Some(permissions) = permissions else {
            return self.unsupported(reply, DROP_SHELL_PERMISSION_IDENTITY, "dropShellPermissionIdentity");
        };
        permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drop_shell_identity();
        {
            let mut state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(automation) = state.automation.as_mut() {
                automation.permission_identity = false;
                automation.adopted_all_permissions = false;
                automation.adopted_permissions.clear();
            }
        }
        write_no_exception(reply);
        Ok(true)
    }

    fn get_adopted_shell_permissions(&mut self, reply: &mut Parcel) -> Result<bool> {
        if !self.check_callable(reply)? {
            return Ok(true);
        }
        let permissions = {
            let state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.permissions.clone()
        };
        let Some(permissions) = permissions else {
            return self.unsupported(reply, GET_ADOPTED_SHELL_PERMISSIONS, "getAdoptedShellPermissions");
        };
        let adopted = permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .adopted_shell_permissions();
        write_no_exception(reply);
        match adopted {
            Some(list) => {
                let names: Vec<&str> = list.iter().map(String::as_str).collect();
                reply.write_string16_array(Some(&names))?;
            }
            None => reply.write_string16_array(None)?,
        }
        Ok(true)
    }

    fn note_unsupported(&mut self, code: u32, method: &str, message: &str) {
        self.unsupported_notes.push(UnsupportedNote {
            interface: UI_AUTOMATION_DESCRIPTOR.to_string(),
            code,
            method: method.to_string(),
            message: message.to_string(),
        });
    }

    fn unsupported(&mut self, reply: &mut Parcel, code: u32, method: &str) -> Result<bool> {
        let message = format!(
            "UNSUPPORTED_ANDROID_API: UiAutomation.{method} is not implemented \
             in this Session"
        );
        self.note_unsupported(code, method, &message);
        write_exception(reply, EX_UNSUPPORTED_OPERATION, &message)?;
        Ok(true)
    }
}

fn read_optional_pfd(data: &mut Parcel) -> Result<Option<std::fs::File>> {
    if data.read_int32()? == 0 {
        return Ok(None);
    }
    let has_comm_channel = data.read_int32()?;
    let raw = data.read_file_descriptor()?;
    let file = match raw {
        Some(raw) => {
            let borrowed = data.borrowed_file_descriptor(raw).ok_or_else(|| {
                ServiceError::Internal("UiAutomation: descriptor is not owned by the parcel".into())
            })?;
            let dup = raydo_parcel::ParcelFd::dup(borrowed)
                .map_err(|error| ServiceError::Internal(format!("UiAutomation fd: {error}")))?;
            Some(std::fs::File::from(dup.into_owned()))
        }
        None => None,
    };
    if has_comm_channel != 0 {
        let _ = data.read_file_descriptor()?;
    }
    Ok(file)
}

fn read_typed_rect(data: &mut Parcel) -> Result<Option<(i32, i32, i32, i32)>> {
    if data.read_int32()? == 0 {
        return Ok(None);
    }
    Ok(Some((
        data.read_int32()?,
        data.read_int32()?,
        data.read_int32()?,
        data.read_int32()?,
    )))
}

fn blank_frame(
    mut frame: crate::a11y_native::ScreenshotFrame,
) -> crate::a11y_native::ScreenshotFrame {
    for pixel in frame.rgba.chunks_exact_mut(4) {
        pixel[0] = 0;
        pixel[1] = 0;
        pixel[2] = 0;
        pixel[3] = 255;
    }
    frame
}

fn crop_frame(
    frame: crate::a11y_native::ScreenshotFrame,
    crop: Option<(i32, i32, i32, i32)>,
) -> Option<crate::a11y_native::ScreenshotFrame> {
    let Some((left, top, right, bottom)) = crop else {
        return Some(frame);
    };
    let left = left.max(0).min(i32::try_from(frame.width).ok()?);
    let top = top.max(0).min(i32::try_from(frame.height).ok()?);
    let right = right.max(left).min(i32::try_from(frame.width).ok()?);
    let bottom = bottom.max(top).min(i32::try_from(frame.height).ok()?);
    if right <= left || bottom <= top {
        return None;
    }
    let width = (right - left) as u32;
    let height = (bottom - top) as u32;
    if left == 0 && top == 0 && width == frame.width && height == frame.height {
        return Some(frame);
    }
    let mut rgba = Vec::with_capacity(width as usize * 4 * height as usize);
    for y in top as u32..bottom as u32 {
        let start = (y as usize * frame.stride as usize + left as usize) * 4;
        let end = start + width as usize * 4;
        rgba.extend_from_slice(frame.rgba.get(start..end)?);
    }
    Some(crate::a11y_native::ScreenshotFrame {
        width,
        height,
        stride: width,
        rgba,
    })
}

fn write_screenshot_bitmap(reply: &mut Parcel, frame: &crate::a11y_native::ScreenshotFrame) -> Result<()> {
    let width = i32::try_from(frame.width).map_err(|_| ServiceError::Internal("bitmap width".into()))?;
    let height = i32::try_from(frame.height).map_err(|_| ServiceError::Internal("bitmap height".into()))?;
    let row_bytes = i32::try_from(frame.stride)
        .ok()
        .and_then(|stride| stride.checked_mul(4))
        .ok_or_else(|| ServiceError::Internal("bitmap row bytes".into()))?;
    let expected = frame.stride as usize * 4 * frame.height as usize;
    if frame.rgba.len() != expected {
        return Err(ServiceError::Internal(format!(
            "bitmap frame is {} bytes, {}x{} needs {expected}",
            frame.rgba.len(),
            frame.width,
            frame.height
        )));
    }
    reply.write_int32(1);
    let bitmap = Parcelable::ordered(
        crate::parcelable::BITMAP_CLASS,
        vec![
            Value::Int(1),
            Value::Int(4),
            Value::Int(2),
            Value::ByteArray(Some(vec![0, 0, 0, 0])),
            Value::Int(width),
            Value::Int(height),
            Value::Int(row_bytes),
            Value::Int(0),
            Value::Int(1),
            Value::ByteArray(Some(frame.rgba.clone())),
            Value::Int(0),
        ],
    );
    crate::parcelable::write_payload(reply, &bitmap)
}

fn read_typed_surface_control_handle(data: &mut Parcel) -> Result<Option<BinderId>> {
    if data.read_int32()? == 0 {
        return Ok(None);
    }
    let _name = data.read_string8()?;
    let _width = data.read_int32()?;
    let _height = data.read_int32()?;
    if data.read_int32()? == 0 {
        return Ok(None);
    }
    let _client = data.read_strong_binder()?;
    let handle = data.read_strong_binder()?;
    let _layer_id = data.read_int32()?;
    let _layer_name = data.read_string16()?;
    let _transform_hint = data.read_uint32()?;
    let _width = data.read_uint32()?;
    let _height = data.read_uint32()?;
    let _format = data.read_uint32()?;
    Ok(handle)
}

impl ServiceObject for UiAutomationConnection {
    fn call(
        &mut self,
        interface: &str,
        method: &raydo_aidl::MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn raw_transact(
        &mut self,
        _interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        reply.reset();
        match code {
            CONNECT => self.connect(data, reply),
            DISCONNECT => self.disconnect(reply),
            TAKE_SCREENSHOT => self.take_screenshot(data, reply),
            TAKE_SURFACE_CONTROL_SCREENSHOT => {
                self.take_surface_control_screenshot(data, reply)
            }
            SYNC_INPUT_TRANSACTIONS => self.sync_input_transactions(data, reply),
            SET_ROTATION => self.set_rotation(data, reply),
            CLEAR_WINDOW_CONTENT_FRAME_STATS => self.window_content_frame_stats_unsupported(
                data,
                reply,
                "clearWindowContentFrameStats",
            ),
            GET_WINDOW_CONTENT_FRAME_STATS => self.window_content_frame_stats_unsupported(
                data,
                reply,
                "getWindowContentFrameStats",
            ),
            CLEAR_WINDOW_ANIMATION_FRAME_STATS => {
                self.clear_window_animation_frame_stats(reply)
            }
            GET_WINDOW_ANIMATION_FRAME_STATS => self.get_window_animation_frame_stats(reply),
            GRANT_RUNTIME_PERMISSION => self.change_runtime_permission(data, reply, true),
            REVOKE_RUNTIME_PERMISSION => self.change_runtime_permission(data, reply, false),
            ADOPT_SHELL_PERMISSION_IDENTITY => {
                self.adopt_shell_permission_identity(data, reply)
            }
            DROP_SHELL_PERMISSION_IDENTITY => self.drop_shell_permission_identity(reply),
            GET_ADOPTED_SHELL_PERMISSIONS => self.get_adopted_shell_permissions(reply),
            SHUTDOWN => self.shutdown(reply),
            EXECUTE_SHELL_COMMAND => self.execute_shell_command(data, reply, false),
            EXECUTE_SHELL_COMMAND_WITH_STDERR => self.execute_shell_command(data, reply, true),
            _ => {
                let Some((_, name)) = METHOD_NAMES.iter().find(|(c, _)| *c == code) else {
                    return Ok(false);
                };
                self.unsupported(reply, code, name)
            }
        }
    }

    fn drain_unsupported(&mut self) -> Vec<UnsupportedNote> {
        std::mem::take(&mut self.unsupported_notes)
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.pending)
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refs
            .drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refs
            .drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .refs
            .release_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exception::EX_ILLEGAL_STATE;
    use crate::host::ServiceHost;

    fn node() -> (ServiceHost, BinderId, Arc<Mutex<A11yState>>, BinderId, BinderId) {
        node_with_runner(None)
    }

    fn node_with_runner(
        runner: Option<crate::shell::ShellRunnerHandle>,
    ) -> (ServiceHost, BinderId, Arc<Mutex<A11yState>>, BinderId, BinderId) {
        let mut host = ServiceHost::standard();
        let a11y = host.accessibility_state().expect("accessibility state");
        let connection = host.register_dynamic(
            crate::a11y_bind::SERVICE_CONNECTION,
            Box::new(crate::a11y_bind::A11yConnectionNode::new_automation(
                Arc::clone(&a11y),
            )),
        );
        let window_token = BinderId(0x1a11_0000_0000_0002);
        let node = host.register_dynamic(
            UI_AUTOMATION_DESCRIPTOR,
            Box::new(
                UiAutomationConnection::new(Arc::clone(&a11y), connection, window_token)
                    .with_runner(runner),
            ),
        );
        (host, node, a11y, connection, window_token)
    }

    fn transact(
        host: &mut ServiceHost,
        node: BinderId,
        code: u32,
        fill: impl FnOnce(&mut Parcel),
    ) -> Parcel {
        let mut data = Parcel::new();
        data.write_interface_token(UI_AUTOMATION_DESCRIPTOR).unwrap();
        fill(&mut data);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(node, code, &mut data, &mut reply, 0)
            .expect("transaction");
        reply.set_data_position(0);
        reply
    }

    const CLIENT: u64 = 0x1234_0000_0099;

    #[test]
    fn connect_registers_the_automation_and_delivers_init_after_the_reply() {
        let (mut host, node, a11y, connection, window_token) = node();
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let automation = a11y.lock().unwrap().automation.clone().expect("connected");
        assert_eq!(automation.client, CLIENT);
        assert_eq!(automation.connection, connection.0);
        assert_eq!(automation.connection_id, UI_AUTOMATION_CONNECTION_ID);
        assert_eq!(automation.window_token, window_token.0);
        assert!(automation.use_accessibility);
        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 1);
        let delivery = &deliveries[0];
        assert_eq!(delivery.target, BinderId(CLIENT));
        assert_eq!(delivery.interface, crate::a11y_bind::SERVICE_CLIENT);
        assert_eq!(delivery.code, 1);
        let mut data = delivery.data.clone();
        data.set_data_position(0);
        assert_eq!(data.enforce_interface(crate::a11y_bind::SERVICE_CLIENT), Ok(()));
        assert_eq!(data.read_strong_binder().unwrap(), Some(connection));
        assert_eq!(data.read_int32().unwrap(), UI_AUTOMATION_CONNECTION_ID);
        assert_eq!(data.read_strong_binder().unwrap(), Some(window_token));
        assert!(a11y.lock().unwrap().refs.holds(BinderId(CLIENT)));
    }

    #[test]
    fn connect_and_disconnect_notify_connected_manager_clients() {
        const MANAGER_CLIENT_ID: u64 = 0x1234_0000_0077;
        const MANAGER_CLIENT: &str =
            "android.view.accessibility.IAccessibilityManagerClient";
        let (mut host, node, a11y, _, _) = node();
        {
            let mut state = a11y.lock().unwrap();
            state.clients.push(MANAGER_CLIENT_ID);
            state.notified_flags = state.flags();
        }
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let deliveries = host.take_deliveries();
        let delivery = deliveries
            .iter()
            .find(|delivery| delivery.target == BinderId(MANAGER_CLIENT_ID))
            .expect("setState on connect");
        assert_eq!(delivery.interface, MANAGER_CLIENT);
        assert_eq!(delivery.code, 1);
        let mut data = delivery.data.clone();
        data.set_data_position(0);
        assert_eq!(data.enforce_interface(MANAGER_CLIENT), Ok(()));
        assert_eq!(data.read_int32().unwrap(), 1);

        let mut reply = transact(&mut host, node, DISCONNECT, |_| {});
        assert_eq!(reply.read_int32().unwrap(), 0);
        let deliveries = host.take_deliveries();
        let delivery = deliveries
            .iter()
            .find(|delivery| delivery.target == BinderId(MANAGER_CLIENT_ID))
            .expect("setState on disconnect");
        assert_eq!(delivery.interface, MANAGER_CLIENT);
        assert_eq!(delivery.code, 1);
        let mut data = delivery.data.clone();
        data.set_data_position(0);
        assert_eq!(data.enforce_interface(MANAGER_CLIENT), Ok(()));
        assert_eq!(data.read_int32().unwrap(), 0);
    }

    #[test]
    fn a_null_or_second_client_is_refused_with_aosp_exceptions() {
        let (mut host, node, a11y, _, _) = node();
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder_opt(None);
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_ARGUMENT);
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("Client cannot be null!")
        );
        assert!(a11y.lock().unwrap().automation.is_none());

        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let _ = host.take_deliveries();
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT + 1));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_STATE);
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("Already connected.")
        );
    }

    #[test]
    fn disconnect_clears_the_automation_and_a_second_disconnect_is_refused() {
        let (mut host, node, a11y, _, _) = node();
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let _ = host.take_deliveries();
        let mut reply = transact(&mut host, node, DISCONNECT, |_| {});
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert!(a11y.lock().unwrap().automation.is_none());
        assert!(!a11y.lock().unwrap().refs.holds(BinderId(CLIENT)));
        let mut reply = transact(&mut host, node, DISCONNECT, |_| {});
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_STATE);
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("Already disconnected.")
        );
    }

    #[test]
    fn dont_use_accessibility_connects_without_an_init_callback() {
        let (mut host, node, a11y, _, _) = node();
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(FLAG_DONT_USE_ACCESSIBILITY);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let automation = a11y.lock().unwrap().automation.clone().expect("connected");
        assert!(!automation.use_accessibility);
        assert!(host.take_deliveries().is_empty());
        assert!(!a11y.lock().unwrap().refs.holds(BinderId(CLIENT)));
    }

    #[test]
    fn shutdown_disconnects_and_later_calls_see_the_shutdown_state() {
        let (mut host, node, a11y, _, _) = node();
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let _ = host.take_deliveries();
        let mut reply = transact(&mut host, node, SHUTDOWN, |_| {});
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert!(a11y.lock().unwrap().automation.is_none());
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_STATE);
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("Connection shutdown!")
        );
    }

    #[test]
    fn an_unimplemented_injection_answers_a_structured_refusal() {
        let (mut host, node, _, _, _) = node();
        let mut reply = transact(&mut host, node, INJECT_INPUT_EVENT, |_| {});
        assert_eq!(reply.read_int32().unwrap(), EX_UNSUPPORTED_OPERATION);
    }

    #[test]
    fn screenshots_answer_null_when_nothing_can_be_captured() {
        let (mut host, node, _, _, _) = node();
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let _ = host.take_deliveries();

        let mut reply = transact(&mut host, node, TAKE_SCREENSHOT, |data| {
            data.write_int32(1);
            for value in [0, 0, 100, 100] {
                data.write_int32(value);
            }
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 0);

        let mut reply = transact(&mut host, node, TAKE_SURFACE_CONTROL_SCREENSHOT, |data| {
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 0);
    }

    #[derive(Debug)]
    struct EchoRunner;

    impl crate::shell::ShellRunner for EchoRunner {
        fn attach(&self, _session: Arc<dyn crate::shell::ShellSession>) {}

        fn run_shell(
            &self,
            command: &str,
            io: &mut dyn crate::shell::ShellIo,
        ) -> std::io::Result<u8> {
            io.stdout(format!("ran {command}\n").as_bytes())?;
            let mut input = Vec::new();
            while let Some(chunk) = io.read_stdin()? {
                input.extend_from_slice(&chunk);
            }
            io.stderr(&input)?;
            Ok(7)
        }
    }

    fn write_pfd_arg(data: &mut Parcel, fd: Option<std::os::fd::BorrowedFd<'_>>) {
        match fd {
            Some(fd) => {
                data.write_int32(1);
                data.write_int32(0);
                data.write_file_descriptor(fd).unwrap();
            }
            None => data.write_int32(0),
        }
    }

    fn read_pipe(fd: std::os::fd::OwnedFd) -> Vec<u8> {
        use std::io::Read as _;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut file = std::fs::File::from(fd);
            let mut bytes = Vec::new();
            let _ = file.read_to_end(&mut bytes);
            let _ = tx.send(bytes);
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("pipe closed")
    }

    #[test]
    fn shell_commands_bridge_stdout_stdin_stderr_and_eof() {
        use std::io::Write as _;
        use std::os::fd::AsFd as _;

        let (out_r, out_w) = rustix::pipe::pipe().unwrap();
        let (in_r, in_w) = rustix::pipe::pipe().unwrap();
        let (err_r, err_w) = rustix::pipe::pipe().unwrap();
        let runner: crate::shell::ShellRunnerHandle = Arc::new(EchoRunner);
        let (mut host, node, _, _, _) = node_with_runner(Some(runner));
        let mut reply = transact(&mut host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let _ = host.take_deliveries();

        let mut reply = transact(&mut host, node, EXECUTE_SHELL_COMMAND_WITH_STDERR, |data| {
            data.write_string16("echo hi").unwrap();
            write_pfd_arg(data, Some(out_w.as_fd()));
            write_pfd_arg(data, Some(in_r.as_fd()));
            write_pfd_arg(data, Some(err_w.as_fd()));
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        drop(reply);
        drop(out_w);
        drop(in_r);
        drop(err_w);
        {
            let mut stdin = std::fs::File::from(in_w);
            stdin.write_all(b"input").unwrap();
        }
        assert_eq!(read_pipe(out_r), b"ran echo hi\n");
        assert_eq!(read_pipe(err_r), b"input");
    }

    #[test]
    fn shell_commands_need_a_runner_and_a_connected_automation() {
        use std::os::fd::AsFd as _;

        let (out_r, out_w) = rustix::pipe::pipe().unwrap();
        // A node with no runner: the connected call is refused, not faked.
        let (mut host2, node, _, _, _) = node_with_runner(None);
        let mut reply = transact(&mut host2, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let _ = host2.take_deliveries();
        let mut reply = transact(&mut host2, node, EXECUTE_SHELL_COMMAND, |data| {
            data.write_string16("true").unwrap();
            write_pfd_arg(data, Some(out_w.as_fd()));
            write_pfd_arg(data, None);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_UNSUPPORTED_OPERATION);
        let message = reply.read_string16().unwrap().unwrap_or_default();
        assert!(message.starts_with("UNSUPPORTED_ANDROID_API"), "{message}");
        drop(out_w);

        // A disconnected automation is rejected before the runner is used.
        let runner: crate::shell::ShellRunnerHandle = Arc::new(EchoRunner);
        let (mut host2, node, _, _, _) = node_with_runner(Some(runner));
        let mut reply = transact(&mut host2, node, EXECUTE_SHELL_COMMAND, |data| {
            data.write_string16("true").unwrap();
            data.write_int32(0);
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_STATE);
        assert_eq!(read_pipe(out_r), b"");
    }

    fn as_uid<T>(uid: u32, f: impl FnOnce() -> T) -> T {
        raydo_parcel::push_calling_identity(uid, 1000);
        struct Pop;
        impl Drop for Pop {
            fn drop(&mut self) {
                raydo_parcel::registry::pop_calling_identity();
            }
        }
        let _pop = Pop;
        f()
    }

    fn prime_permissions(
        host: &mut ServiceHost,
        requested: &[&str],
        target_sdk: i32,
    ) -> (
        Arc<Mutex<crate::pms::PmsState>>,
        Arc<Mutex<crate::permissions::PermissionStore>>,
    ) {
        let pms = host.pms_state().expect("pms");
        let store = host.permission_store().expect("store");
        let requested: Vec<String> = requested.iter().map(|name| (*name).to_string()).collect();
        let package_name = {
            let mut pms = pms.lock().unwrap();
            let record = pms.primary_mut();
            let package_name = record.package.package_name.clone();
            record.package.requested_permissions = requested.clone();
            record.granted_permissions.clear();
            record.app.target_sdk = target_sdk;
            package_name
        };
        {
            let mut store = store.lock().unwrap();
            store.set_install_time(&package_name, &requested);
            store.set_declared_permissions(&package_name, &[]);
        }
        (pms, store)
    }

    fn connect(host: &mut ServiceHost, node: BinderId) {
        let mut reply = transact(host, node, CONNECT, |data| {
            data.write_strong_binder(BinderId(CLIENT));
            data.write_int32(0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let _ = host.take_deliveries();
    }

    fn transact_connection(
        host: &mut ServiceHost,
        node: BinderId,
        code: u32,
        fill: impl FnOnce(&mut Parcel),
    ) -> Parcel {
        let mut data = Parcel::new();
        data.write_interface_token(crate::a11y_bind::SERVICE_CONNECTION)
            .unwrap();
        fill(&mut data);
        data.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(node, code, &mut data, &mut reply, 0)
            .expect("transaction");
        reply.set_data_position(0);
        reply
    }

    #[test]
    fn sync_input_transactions_and_rotation_follow_the_connection_state() {
        let (mut host, node, a11y, _, _) = node();
        let windows = a11y.lock().unwrap().windows.clone().unwrap();
        let atms = a11y.lock().unwrap().atms.clone().unwrap();
        {
            let mut wms = windows.lock().unwrap();
            wms.rotate(2);
            assert!(wms.freeze_rotation(2).is_ok());
        }
        let mut reply = transact(&mut host, node, SYNC_INPUT_TRANSACTIONS, |data| {
            data.write_bool(true);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_STATE);
        assert_eq!(
            reply.read_string16().unwrap().as_deref(),
            Some("Not connected!")
        );
        connect(&mut host, node);
        assert_eq!(
            a11y.lock()
                .unwrap()
                .automation
                .as_ref()
                .unwrap()
                .initial_frozen_rotation,
            Some(2)
        );
        let mut reply = transact(&mut host, node, SYNC_INPUT_TRANSACTIONS, |data| {
            data.write_bool(true);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        let mut reply = transact(&mut host, node, SET_ROTATION, |data| {
            data.write_int32(1);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert!(windows.lock().unwrap().is_rotation_frozen());
        assert_eq!(atms.lock().unwrap().user_rotation, 1);
        assert!(!atms.lock().unwrap().accelerometer_rotation);
        let mut reply = transact(&mut host, node, SET_ROTATION, |data| {
            data.write_int32(UI_AUTOMATION_ROTATION_UNFREEZE);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert!(!windows.lock().unwrap().is_rotation_frozen());
        assert!(atms.lock().unwrap().accelerometer_rotation);
        let mut reply = transact(&mut host, node, SET_ROTATION, |data| {
            data.write_int32(4);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_ARGUMENT);
        let message = reply.read_string16().unwrap().unwrap_or_default();
        assert!(message.contains("Rotation argument"), "{message}");
        let mut reply = transact(&mut host, node, SET_ROTATION, |data| {
            data.write_int32(3);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(atms.lock().unwrap().user_rotation, 3);
        let mut reply = transact(&mut host, node, DISCONNECT, |_| {});
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert!(windows.lock().unwrap().is_rotation_frozen());
        assert_eq!(atms.lock().unwrap().user_rotation, 2);
        assert!(!atms.lock().unwrap().accelerometer_rotation);
    }

    #[test]
    fn frame_stats_answers_match_what_the_session_can_prove() {
        let (mut host, node, _, _, _) = node();
        let mut reply = transact(&mut host, node, CLEAR_WINDOW_ANIMATION_FRAME_STATS, |_| {});
        assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_STATE);
        connect(&mut host, node);
        let mut reply = transact(&mut host, node, CLEAR_WINDOW_CONTENT_FRAME_STATS, |data| {
            data.write_int32(7);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_UNSUPPORTED_OPERATION);
        let message = reply.read_string16().unwrap().unwrap_or_default();
        assert!(message.starts_with("UNSUPPORTED_ANDROID_API"), "{message}");
        let mut reply = transact(&mut host, node, GET_WINDOW_CONTENT_FRAME_STATS, |data| {
            data.write_int32(7);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_UNSUPPORTED_OPERATION);
        let message = reply.read_string16().unwrap().unwrap_or_default();
        assert!(message.starts_with("UNSUPPORTED_ANDROID_API"), "{message}");
        let mut reply = transact(&mut host, node, CLEAR_WINDOW_ANIMATION_FRAME_STATS, |_| {});
        assert_eq!(reply.read_int32().unwrap(), 0);
        let mut reply = transact(&mut host, node, GET_WINDOW_ANIMATION_FRAME_STATS, |_| {});
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(reply.read_int32().unwrap(), 1);
        assert_eq!(reply.read_int64().unwrap(), 0);
        assert_eq!(reply.read_int64_array().unwrap(), None);
        let _ = transact(&mut host, node, GET_WINDOW_ANIMATION_FRAME_STATS, |_| {});
        let notes = host.take_unsupported_notes();
        let animation: Vec<_> = notes
            .iter()
            .filter(|note| note.method == "getWindowAnimationFrameStats")
            .collect();
        assert_eq!(animation.len(), 1);
        assert_eq!(animation[0].code, GET_WINDOW_ANIMATION_FRAME_STATS);
    }

    #[test]
    fn grant_and_revoke_runtime_permission_update_the_table() {
        use crate::permissions::{PERMISSION_DENIED, PERMISSION_GRANTED};
        as_uid(10192, || {
            let (mut host, node, _, _, _) = node();
            let (_, store) = prime_permissions(
                &mut host,
                &[
                    "android.permission.INTERNET",
                    "android.permission.CAMERA",
                    "android.permission.WRITE_SECURE_SETTINGS",
                ],
                34,
            );
            connect(&mut host, node);
            assert_eq!(
                store.lock().unwrap().check("android.permission.CAMERA"),
                PERMISSION_DENIED
            );
            for permission in [
                "android.permission.CAMERA",
                "android.permission.WRITE_SECURE_SETTINGS",
            ] {
                let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                    data.write_string16("dev.acos.fixtures.helloviews").unwrap();
                    data.write_string16(permission).unwrap();
                    data.write_int32(0);
                });
                assert_eq!(reply.read_int32().unwrap(), 0);
                {
                    let store = store.lock().unwrap();
                    assert!(store.entry(permission).unwrap().user_set);
                    assert!(store
                        .mutations
                        .iter()
                        .any(|mutation| mutation == &format!("grant:{permission}")));
                }
                let mut reply = transact(&mut host, node, REVOKE_RUNTIME_PERMISSION, |data| {
                    data.write_string16("dev.acos.fixtures.helloviews").unwrap();
                    data.write_string16(permission).unwrap();
                    data.write_int32(0);
                });
                assert_eq!(reply.read_int32().unwrap(), 0);
                let store = store.lock().unwrap();
                assert!(store.entry(permission).is_none());
                assert!(store
                    .mutations
                    .iter()
                    .any(|mutation| mutation == &format!("revoke:{permission}")));
                if permission == "android.permission.CAMERA" {
                    assert_eq!(store.check(permission), PERMISSION_DENIED);
                    assert_eq!(store.pending_kills().len(), 1);
                }
            }
        });
    }

    #[test]
    fn permission_changes_report_aosp_errors_and_ignore_unknown_users_and_packages() {
        use crate::permissions::PERMISSION_DENIED;
        as_uid(10192, || {
            let (mut host, node, _, _, _) = node();
            let (pms, store) = prime_permissions(
                &mut host,
                &["android.permission.INTERNET", "android.permission.CAMERA"],
                34,
            );
            {
                let mut pms = pms.lock().unwrap();
                let mut extra = pms.primary().clone();
                extra.package.package_name = "com.example.other".into();
                extra.app.package_name = "com.example.other".into();
                pms.packages.push(extra);
            }
            connect(&mut host, node);
            let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                data.write_string16("com.example.missing").unwrap();
                data.write_string16("android.permission.CAMERA").unwrap();
                data.write_int32(0);
            });
            assert_eq!(reply.read_int32().unwrap(), 0);
            let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                data.write_string16("dev.acos.fixtures.helloviews").unwrap();
                data.write_string16("android.permission.DOES_NOT_EXIST").unwrap();
                data.write_int32(0);
            });
            assert_eq!(reply.read_int32().unwrap(), EX_ILLEGAL_ARGUMENT);
            let message = reply.read_string16().unwrap().unwrap_or_default();
            assert_eq!(
                message,
                "Unknown permission: android.permission.DOES_NOT_EXIST"
            );
            let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                data.write_string16("dev.acos.fixtures.helloviews").unwrap();
                data.write_string16("android.permission.INTERNET").unwrap();
                data.write_int32(0);
            });
            assert_eq!(reply.read_int32().unwrap(), EX_SECURITY);
            let message = reply.read_string16().unwrap().unwrap_or_default();
            assert!(
                message.contains("is not a changeable permission type"),
                "{message}"
            );
            let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                data.write_string16("dev.acos.fixtures.helloviews").unwrap();
                data.write_string16("android.permission.READ_CONTACTS").unwrap();
                data.write_int32(0);
            });
            assert_eq!(reply.read_int32().unwrap(), EX_SECURITY);
            let message = reply.read_string16().unwrap().unwrap_or_default();
            assert!(
                message.contains("has not requested permission"),
                "{message}"
            );
            let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                data.write_string16("dev.acos.fixtures.helloviews").unwrap();
                data.write_string16("android.permission.CAMERA").unwrap();
                data.write_int32(7);
            });
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(
                store.lock().unwrap().check("android.permission.CAMERA"),
                PERMISSION_DENIED
            );
            {
                store.lock().unwrap().set_uid_grants(vec![
                    (
                        10_192,
                        "dev.acos.fixtures.helloviews".to_string(),
                        vec!["android.permission.INTERNET".to_string()],
                    ),
                    (
                        10_193,
                        "com.example.other".to_string(),
                        vec!["android.permission.INTERNET".to_string()],
                    ),
                ]);
            }
            let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                data.write_string16("com.example.other").unwrap();
                data.write_string16("android.permission.CAMERA").unwrap();
                data.write_int32(0);
            });
            assert_eq!(reply.read_int32().unwrap(), 0);
            {
                let store = store.lock().unwrap();
                assert!(store
                    .mutations
                    .iter()
                    .any(|mutation| mutation == "grant:com.example.other:android.permission.CAMERA"));
                assert_eq!(
                    store.check_uid_permission(10_193, "android.permission.CAMERA"),
                    crate::permissions::PERMISSION_GRANTED
                );
                assert_eq!(
                    store.check_uid_permission(10_192, "android.permission.CAMERA"),
                    PERMISSION_DENIED
                );
            }
            let mut reply = transact(&mut host, node, REVOKE_RUNTIME_PERMISSION, |data| {
                data.write_string16("com.example.other").unwrap();
                data.write_string16("android.permission.CAMERA").unwrap();
                data.write_int32(0);
            });
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .check_uid_permission(10_193, "android.permission.CAMERA"),
                PERMISSION_DENIED
            );
        });
    }

    #[test]
    fn legacy_apps_do_not_receive_runtime_grants_through_uiautomation() {
        use crate::permissions::PERMISSION_DENIED;
        as_uid(10192, || {
            let (mut host, node, _, _, _) = node();
            let (_, store) = prime_permissions(&mut host, &["android.permission.CAMERA"], 22);
            connect(&mut host, node);
            let mut reply = transact(&mut host, node, GRANT_RUNTIME_PERMISSION, |data| {
                data.write_string16("dev.acos.fixtures.helloviews").unwrap();
                data.write_string16("android.permission.CAMERA").unwrap();
                data.write_int32(0);
            });
            assert_eq!(reply.read_int32().unwrap(), 0);
            let store = store.lock().unwrap();
            assert!(store.entry("android.permission.CAMERA").is_none());
            assert_eq!(
                store.check("android.permission.CAMERA"),
                PERMISSION_DENIED
            );
        });
    }

    #[test]
    fn shell_permission_identity_can_be_adopted_replaced_dropped_and_reported() {
        use crate::permissions::{PERMISSION_DENIED, PERMISSION_GRANTED};
        as_uid(10192, || {
            let (mut host, node, a11y, _, _) = node();
            let (pms, store) =
                prime_permissions(&mut host, &["android.permission.INTERNET"], 34);
            connect(&mut host, node);
            assert_eq!(
                store.lock().unwrap().check_uid_permission(
                    10192,
                    "android.permission.WRITE_SECURE_SETTINGS"
                ),
                PERMISSION_DENIED
            );
            let mut reply = transact(&mut host, node, GET_ADOPTED_SHELL_PERMISSIONS, |_| {});
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(reply.read_string16_array().unwrap(), Some(vec![]));
            let mut reply = transact(
                &mut host,
                node,
                ADOPT_SHELL_PERMISSION_IDENTITY,
                |data| {
                    data.write_int32(10192);
                    data.write_string16_array(Some(&[
                        "android.permission.WRITE_SECURE_SETTINGS",
                    ]))
                    .unwrap();
                },
            );
            assert_eq!(reply.read_int32().unwrap(), 0);
            {
                let store = store.lock().unwrap();
                assert_eq!(
                    store.check_uid_permission(10192, "android.permission.WRITE_SECURE_SETTINGS"),
                    PERMISSION_GRANTED
                );
                assert_eq!(
                    store.check_uid_permission(10192, "android.permission.READ_CONTACTS"),
                    PERMISSION_DENIED
                );
            }
            {
                let pms = pms.lock().unwrap();
                assert_eq!(
                    pms.check_permission_for(
                        Some("dev.acos.fixtures.helloviews"),
                        "android.permission.WRITE_SECURE_SETTINGS"
                    ),
                    PERMISSION_GRANTED
                );
                assert_eq!(
                    pms.check_permission_for(
                        Some("dev.acos.fixtures.helloviews"),
                        "android.permission.READ_CONTACTS"
                    ),
                    PERMISSION_DENIED
                );
            }
            {
                let automation = a11y.lock().unwrap().automation.clone().unwrap();
                assert!(automation.permission_identity);
                assert!(!automation.adopted_all_permissions);
                assert_eq!(
                    automation.adopted_permissions,
                    vec!["android.permission.WRITE_SECURE_SETTINGS".to_string()]
                );
            }
            let mut reply = transact(&mut host, node, GET_ADOPTED_SHELL_PERMISSIONS, |_| {});
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(
                reply.read_string16_array().unwrap(),
                Some(vec![Some(
                    "android.permission.WRITE_SECURE_SETTINGS".to_string()
                )])
            );
            let mut reply = transact(
                &mut host,
                node,
                ADOPT_SHELL_PERMISSION_IDENTITY,
                |data| {
                    data.write_int32(10193);
                    data.write_string16_array(None).unwrap();
                },
            );
            assert_eq!(reply.read_int32().unwrap(), EX_SECURITY);
            let mut reply = transact(
                &mut host,
                node,
                ADOPT_SHELL_PERMISSION_IDENTITY,
                |data| {
                    data.write_int32(10192);
                    data.write_string16_array(Some(&["com.example.NOT_SHELL"]))
                        .unwrap();
                },
            );
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .check_uid_permission(10192, "com.example.NOT_SHELL"),
                PERMISSION_DENIED
            );
            let mut reply = transact(
                &mut host,
                node,
                ADOPT_SHELL_PERMISSION_IDENTITY,
                |data| {
                    data.write_int32(10192);
                    data.write_string16_array(None).unwrap();
                },
            );
            assert_eq!(reply.read_int32().unwrap(), 0);
            {
                let automation = a11y.lock().unwrap().automation.clone().unwrap();
                assert!(automation.permission_identity);
                assert!(automation.adopted_all_permissions);
                assert!(automation.adopted_permissions.is_empty());
            }
            {
                let store = store.lock().unwrap();
                assert_eq!(
                    store.check_uid_permission(10192, "android.permission.WRITE_SECURE_SETTINGS"),
                    PERMISSION_GRANTED
                );
                assert_eq!(
                    store.check_uid_permission(10192, "android.permission.READ_CONTACTS"),
                    PERMISSION_GRANTED
                );
            }
            let mut reply = transact(&mut host, node, GET_ADOPTED_SHELL_PERMISSIONS, |_| {});
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(reply.read_string16_array().unwrap(), None);
            let mut reply = transact(&mut host, node, DROP_SHELL_PERMISSION_IDENTITY, |_| {});
            assert_eq!(reply.read_int32().unwrap(), 0);
            {
                let automation = a11y.lock().unwrap().automation.clone().unwrap();
                assert!(!automation.permission_identity);
                assert!(!automation.adopted_all_permissions);
                assert!(automation.adopted_permissions.is_empty());
            }
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .check_uid_permission(10192, "android.permission.WRITE_SECURE_SETTINGS"),
                PERMISSION_DENIED
            );
            let mut reply = transact(&mut host, node, GET_ADOPTED_SHELL_PERMISSIONS, |_| {});
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(reply.read_string16_array().unwrap(), Some(vec![]));
            let mut reply = transact(
                &mut host,
                node,
                ADOPT_SHELL_PERMISSION_IDENTITY,
                |data| {
                    data.write_int32(10192);
                    data.write_string16_array(None).unwrap();
                },
            );
            assert_eq!(reply.read_int32().unwrap(), 0);
            let mut reply = transact(&mut host, node, DISCONNECT, |_| {});
            assert_eq!(reply.read_int32().unwrap(), 0);
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .check_uid_permission(10192, "android.permission.WRITE_SECURE_SETTINGS"),
                PERMISSION_DENIED
            );
        });
    }

    #[test]
    fn set_animation_scale_writes_three_global_settings_and_updates_the_scale() {
        let (mut host, _, _, connection, _) = node();
        let settings = host.settings().expect("settings");
        let mut reply = transact_connection(&mut host, connection, 50, |data| {
            data.write_float(0.5);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        {
            let settings = settings.lock().unwrap();
            for key in [
                "window_animation_scale",
                "transition_animation_scale",
                "animator_duration_scale",
            ] {
                assert_eq!(
                    settings
                        .get(crate::provider::Namespace::Global, key)
                        .as_deref(),
                    Some("0.5")
                );
            }
        }
        assert_eq!(crate::animation::scale(), 0.5);
        let mut reply = transact_connection(&mut host, connection, 50, |data| {
            data.write_float(0.0);
        });
        assert_eq!(reply.read_int32().unwrap(), 0);
        assert_eq!(
            settings
                .lock()
                .unwrap()
                .get(crate::provider::Namespace::Global, "window_animation_scale")
                .as_deref(),
            Some("0.0")
        );
        crate::animation::set_scale(1.0);
    }

    #[test]
    fn set_animation_scale_without_settings_is_a_structured_refusal() {
        let mut host = ServiceHost::new();
        let a11y = Arc::new(Mutex::new(A11yState::new()));
        let connection = host.register_dynamic(
            crate::a11y_bind::SERVICE_CONNECTION,
            Box::new(crate::a11y_bind::A11yConnectionNode::new_automation(
                a11y,
            )),
        );
        let mut reply = transact_connection(&mut host, connection, 50, |data| {
            data.write_float(0.5);
        });
        assert_eq!(reply.read_int32().unwrap(), EX_UNSUPPORTED_OPERATION);
        let message = reply.read_string16().unwrap().unwrap_or_default();
        assert!(message.starts_with("UNSUPPORTED_ANDROID_API"), "{message}");
    }
}
