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

use acos_parcel::{BinderId, Parcel};

use crate::error::{Result, ServiceError};
use crate::exception::{
    write_exception, write_no_exception, EX_ILLEGAL_ARGUMENT, EX_ILLEGAL_STATE,
    EX_SECURITY, EX_UNSUPPORTED_OPERATION,
};
use crate::host::{CallResult, PendingDelivery, ServiceObject};
use crate::misc::{A11yAutomation, A11yState};
use crate::value::Value;

/// `android.app.IUiAutomationConnection`.
pub const UI_AUTOMATION_DESCRIPTOR: &str = "android.app.IUiAutomationConnection";

/// `UiAutomation.FLAG_DONT_USE_ACCESSIBILITY`.
const FLAG_DONT_USE_ACCESSIBILITY: i32 = 2;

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
        }
    }

    fn status(&self) -> std::sync::MutexGuard<'_, ConnectionState> {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn trusted_caller(&self) -> bool {
        let caller = acos_parcel::calling_uid() as i32;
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
            status.owning_uid = acos_parcel::calling_uid() as i32;
            status.connected = true;
        }
        let use_accessibility = flags & FLAG_DONT_USE_ACCESSIBILITY == 0;
        let service_info = crate::misc::automation_service_info(flags);
        {
            let mut state = self
                .a11y
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
                initial_frozen_rotation: None,
            });
            if use_accessibility {
                state.refs.hold(client);
                state.register_overlay_token(self.window_token.0);
            }
        }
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
        let mut state = self
            .a11y
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(automation) = state.automation.take() {
            if automation.use_accessibility {
                state.release_overlay_token(automation.window_token);
                state.refs.release(BinderId(automation.client));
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

    fn unsupported(reply: &mut Parcel, method: &str) -> Result<bool> {
        write_exception(
            reply,
            EX_UNSUPPORTED_OPERATION,
            &format!(
                "UNSUPPORTED_ANDROID_API: UiAutomation.{method} is not implemented \
                 in this Session"
            ),
        )?;
        Ok(true)
    }
}

impl ServiceObject for UiAutomationConnection {
    fn call(
        &mut self,
        interface: &str,
        method: &acos_aidl::MethodInfo,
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
            SHUTDOWN => self.shutdown(reply),
            _ => {
                let Some((_, name)) = METHOD_NAMES.iter().find(|(c, _)| *c == code) else {
                    return Ok(false);
                };
                Self::unsupported(reply, name)
            }
        }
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
            Box::new(UiAutomationConnection::new(
                Arc::clone(&a11y),
                connection,
                window_token,
            )),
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
}
