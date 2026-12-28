//! `acos serve --adb`: a Session as an adb device (`docs/ADB.md`).
//!
//! The stock `adb` client talks to the Session Controller, not to the guest: there
//! is no adbd and no shell process in a Session. Every command is translated to
//! the same engine calls the agent verbs use, and a command without a
//! translation fails with its own text.
//!
//! A device is one emulator port pair, a package store and zero or one live
//! guest. The first device exists for the whole life of the daemon, so
//! `adb install` works before any app runs; a Session that an agent launches
//! takes that device over while it is unused, and gets a device of its own
//! otherwise.

mod am;
mod files;
mod forward;
mod jdwp;
mod logcat;
mod package;
mod reverse;
mod shell;
pub(crate) use shell::run_shell_command;
mod slots;
#[cfg(test)]
mod tests;
mod wire;

use std::collections::BTreeMap;
use std::io::{ErrorKind, Write as _};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use acos_protocol::ui::UiTree;
use acos_services::instrumentation::Report;
use acos_verify::BackendError;
use serde_json::{json, Value};

use crate::engine::serve::{GuestView, LogBatch, ServeEngine};
use package::Package;

/// What an adb device's commands ask of the session or the live test process.
pub(crate) trait AdbBackend: Send + Sync {
    fn guest_view(&self, id: &str) -> Option<GuestView>;
    fn app_pid(&self, id: &str, package: &str) -> Option<u32>;
    fn service_op(&self, id: &str, request: Value) -> Result<Value, String>;
    fn ctl(&self, id: &str, module: &str, op: &str, args: Value) -> Result<Value, String>;
    fn data_dir(&self, id: &str) -> Result<PathBuf, String>;
    fn has_data(&self, id: &str) -> bool;
    fn park_guest(&self, id: &str) -> Result<Option<(String, LogBatch)>, String>;
    fn failed_launch_log(&self, id: &str) -> Option<(String, LogBatch)>;
    fn parked_args(&self, id: &str) -> Value;
    #[allow(clippy::too_many_arguments)]
    fn adb_launch(
        &self,
        id: &str,
        apk: &Path,
        splits: &[PathBuf],
        others: &[PathBuf],
        other_splits: &BTreeMap<String, Vec<PathBuf>>,
        intent: &acos_protocol::LaunchIntent,
        options: Value,
    ) -> Result<(), String>;
    fn adb_logs(&self, id: &str, token: &str, since: u64) -> Option<(String, Result<LogBatch, String>)>;
    #[allow(clippy::too_many_arguments)]
    fn panel_touch(
        &self,
        id: &str,
        action: i32,
        down_time: i64,
        event_time: i64,
        pointers: &[(i32, f32, f32)],
        target: Option<(f32, f32)>,
        gesture: Option<&str>,
    ) -> Result<(), String>;
    #[allow(clippy::too_many_arguments)]
    fn panel_key(
        &self,
        id: &str,
        code: i32,
        event_type: &str,
        meta_state: i32,
        device_id: i32,
        event_time: Option<i64>,
    ) -> Result<(), String>;
    fn panel_text(&self, id: &str, text: &str) -> Result<(), String>;
    fn set_density(&self, id: &str, density_dpi: u32) -> Result<(), String>;
    fn screenshot_png(&self, id: &str) -> Result<Vec<u8>, String>;
    fn tree(&self, id: &str, settle: &str, pixels: bool) -> Result<(UiTree, u8, String), String>;
    fn instrument(
        &self,
        request: &crate::instrument::InstrumentationRequest,
    ) -> Result<Report, BackendError>;
}

enum BackendRef {
    Engine(Weak<ServeEngine>),
    Attached(Arc<dyn AdbBackend>),
}

/// The adb endpoints of one daemon.
pub(crate) struct AdbManager {
    engine: Weak<ServeEngine>,
    /// Holds one private directory per device.
    root: PathBuf,
    activity: Arc<Activity>,
    devices: Mutex<Vec<Arc<Device>>>,
}

/// When adb was last used, for the daemon's idle exit.
struct Activity {
    open_streams: AtomicUsize,
    last: Mutex<Instant>,
}

/// Marks one adb stream as open while it lives.
struct Busy(Arc<Activity>);

impl Drop for Busy {
    fn drop(&mut self) {
        *self.0.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        self.0.open_streams.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What a device remembers between commands.
#[derive(Default)]
struct DeviceState {
    session_id: String,
    /// In install order.
    packages: Vec<Package>,
    install_sessions: BTreeMap<u32, package::InstallSession>,
    next_install_session: u32,
    /// `adb reverse` ports, opened again on every launch.
    reverse: Vec<u16>,
    /// `settings put global animator_duration_scale` for the next launch.
    animations: Option<&'static str>,
    /// The density of the guest with this token before `wm density <n>`.
    density: Option<(String, u32)>,
    ignore_orientation_request: bool,
    night_mode: Option<&'static str>,
    /// Generation of the launch currently in flight in the background.
    pending_launch: Option<u64>,
    next_launch_generation: u64,
    /// The error of the last failed `am start`, shown to the next guest command.
    launch_error: Option<String>,
    log: logcat::History,
    /// Unknown shell command lines since the caller last drained them.
    unknown_shell_commands: Vec<String>,
}

impl DeviceState {
    fn density_before(&self, token: &str) -> Option<u32> {
        let (guest, density) = self.density.as_ref()?;
        (guest == token).then_some(*density)
    }
}

/// One adb device.
pub(crate) struct Device {
    backend: BackendRef,
    slot: slots::SlotInfo,
    dir: PathBuf,
    /// The device that outlives its sessions.
    permanent: bool,
    state: Mutex<DeviceState>,
    /// Serialises commands that install, start or stop an app. Never taken with
    /// `state` held, and never by the engine's own hooks.
    ops: Mutex<()>,
    activity: Arc<Activity>,
    connections: Mutex<Vec<(u64, TcpStream)>>,
    next_connection: AtomicU64,
    stop: OwnedFd,
    accept: Mutex<Option<std::thread::JoinHandle<()>>>,
    jdwp: Arc<jdwp::JdwpHub>,
}

impl AdbManager {
    /// Publish the permanent device. Its serial is in [`Self::permanent`].
    pub(crate) fn start(engine: &Arc<ServeEngine>, root: PathBuf) -> Result<Arc<Self>, String> {
        let manager = Arc::new(Self {
            engine: Arc::downgrade(engine),
            root,
            activity: Arc::new(Activity {
                open_streams: AtomicUsize::new(0),
                last: Mutex::new(Instant::now()),
            }),
            devices: Mutex::default(),
        });
        let device = manager.open_device(true)?;
        manager.devices().push(device);
        Ok(manager)
    }

    fn devices(&self) -> MutexGuard<'_, Vec<Arc<Device>>> {
        self.devices.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn open_device(&self, permanent: bool) -> Result<Arc<Device>, String> {
        let claim = slots::claim_slot(&slots::lock_dir_from_env())
            .map_err(|e| format!("adb slot locks: {e}"))?
            .ok_or("all 16 emulator port pairs (5554-5585) are in use")?;
        let dir = self
            .root
            .join(format!("adb-{}-{}", std::process::id(), claim.info.console_port));
        let _ = std::fs::remove_dir_all(&dir);
        for path in [&dir, &dir.join("packages"), &dir.join("sessions"), &dir.join("tmp")] {
            crate::serve::prepare_runtime_dir(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let stop = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if stop < 0 {
            return Err(format!("eventfd: {}", std::io::Error::last_os_error()));
        }
        let jdwp = jdwp::JdwpHub::new(&dir.join("j.sock"))
            .map_err(|e| format!("jdwp control socket: {e}"))?;
        let device = Arc::new(Device {
            backend: BackendRef::Engine(self.engine.clone()),
            dir,
            permanent,
            state: Mutex::new(DeviceState {
                session_id: format!("adb-{}", claim.info.console_port),
                ..DeviceState::default()
            }),
            ops: Mutex::new(()),
            activity: Arc::clone(&self.activity),
            connections: Mutex::default(),
            next_connection: AtomicU64::new(0),
            stop: unsafe { OwnedFd::from_raw_fd(stop) },
            accept: Mutex::new(None),
            slot: claim.info.clone(),
            jdwp,
        });
        let accepting = Arc::clone(&device);
        let handle = std::thread::Builder::new()
            .name("acos-adb".into())
            .spawn(move || accept_loop(&claim, &accepting))
            .map_err(|e| format!("adb accept thread: {e}"))?;
        *device.accept.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        notify_adb_server(device.slot.adb_port);
        Ok(device)
    }

    /// The permanent device, for the daemon's startup banner.
    pub(crate) fn permanent(&self) -> Value {
        self.devices().first().map_or(Value::Null, |device| device.info())
    }

    /// Give the launched session `id` a device, or find the one it has.
    pub(crate) fn attach(
        &self,
        id: &str,
        apk: &Path,
        splits: &[PathBuf],
        extra_apks: &[PathBuf],
    ) -> Value {
        let known = self.find(id);
        let device = match known {
            Some(device) => Ok(device),
            None => self.device_for(id),
        };
        match device {
            Ok(device) => {
                if let Err(error) = device.record_package_with_splits(apk, splits) {
                    eprintln!("acos serve: adb: {}: {error}", apk.display());
                }
                for extra in extra_apks {
                    if let Err(error) = device.record_package(extra) {
                        eprintln!("acos serve: adb: {}: {error}", extra.display());
                    }
                }
                device.info()
            }
            Err(reason) => json!({"exposed": false, "reason": reason}),
        }
    }

    fn device_for(&self, id: &str) -> Result<Arc<Device>, String> {
        if let Some(device) = self.devices().first() {
            if device.adopt(id) {
                return Ok(Arc::clone(device));
            }
        }
        let device = self.open_device(false)?;
        device.state().session_id = id.to_string();
        self.devices().push(Arc::clone(&device));
        Ok(device)
    }

    fn find(&self, id: &str) -> Option<Arc<Device>> {
        self.devices()
            .iter()
            .find(|device| device.state().session_id == id)
            .cloned()
    }

    /// The `adb` field of a session row.
    pub(crate) fn info(&self, id: &str) -> Value {
        self.find(id).map_or(Value::Null, |device| device.info())
    }

    /// Return the JDWP control socket path for session `id`, creating or
    /// adopting its device when needed. The bool is true when this call
    /// created or adopted the device, so a failed launch can release it.
    pub(crate) fn jdwp_control_for(&self, id: &str) -> Result<(PathBuf, bool), String> {
        if let Some(device) = self.find(id) {
            return Ok((device.jdwp.path().to_path_buf(), false));
        }
        let device = self.device_for(id)?;
        Ok((device.jdwp.path().to_path_buf(), true))
    }

    /// Release a device created or adopted by a launch that then failed.
    pub(crate) fn abort_prepared(&self, id: &str, fresh: bool) {
        if !fresh {
            return;
        }
        let Some(device) = self.find(id) else {
            return;
        };
        if device.permanent {
            device.blank();
        } else {
            self.devices().retain(|other| !Arc::ptr_eq(other, &device));
            device.close();
        }
    }

    /// Whether a debugger bridge is attached to the session's guest.
    pub(crate) fn jdwp_attached(&self, id: &str) -> bool {
        self.find(id).is_some_and(|device| device.jdwp.attached())
    }

    /// The session `id` is destroyed: blank the permanent device, or close an
    /// extra one.
    pub(crate) fn detach(&self, id: &str) {
        let Some(device) = self.find(id) else {
            return;
        };
        if device.permanent {
            device.blank();
            return;
        }
        self.devices().retain(|other| !Arc::ptr_eq(other, &device));
        device.close();
    }

    /// Close every device.
    pub(crate) fn shutdown(&self) {
        let devices = std::mem::take(&mut *self.devices());
        for device in devices {
            device.close();
        }
    }

    /// How long no adb stream was open.
    pub(crate) fn idle_for(&self) -> Duration {
        if self.activity.open_streams.load(Ordering::SeqCst) > 0 {
            return Duration::ZERO;
        }
        self.activity.last.lock().unwrap_or_else(|e| e.into_inner()).elapsed()
    }
}

impl Device {
    fn state(&self) -> MutexGuard<'_, DeviceState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Mark a new launch in flight and clear the previous launch error.
    pub(super) fn begin_launch(&self) -> Result<u64, String> {
        let mut state = self.state();
        if state.pending_launch.is_some() {
            return Err("a launch is already in progress for this session".to_string());
        }
        state.next_launch_generation = state.next_launch_generation.wrapping_add(1);
        let generation = state.next_launch_generation;
        state.pending_launch = Some(generation);
        state.launch_error = None;
        Ok(generation)
    }

    /// Record the end of a launch generation. A superseded generation is ignored.
    pub(super) fn finish_launch(&self, generation: u64, error: Option<String>) {
        let mut state = self.state();
        if state.pending_launch == Some(generation) {
            state.pending_launch = None;
            state.launch_error = error;
        }
    }

    pub(super) fn clear_launch_error(&self) {
        self.state().launch_error = None;
    }

    pub(super) fn launch_error(&self) -> Option<String> {
        self.state().launch_error.clone()
    }

    pub(crate) fn backend(&self) -> Result<Arc<dyn AdbBackend>, String> {
        match &self.backend {
            BackendRef::Engine(engine) => engine
                .upgrade()
                .map(|engine| engine as Arc<dyn AdbBackend>)
                .ok_or_else(|| "the ACOS session daemon is shutting down".to_string()),
            BackendRef::Attached(backend) => Ok(Arc::clone(backend)),
        }
    }

    /// A device bound to one live session, with no TCP listener or port slot.
    pub(crate) fn standalone(
        backend: Arc<dyn AdbBackend>,
        dir: PathBuf,
        session_id: String,
    ) -> Result<Arc<Self>, String> {
        let _ = std::fs::remove_dir_all(&dir);
        for path in [&dir, &dir.join("packages"), &dir.join("sessions"), &dir.join("tmp")] {
            crate::serve::prepare_runtime_dir(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let stop = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if stop < 0 {
            return Err(format!("eventfd: {}", std::io::Error::last_os_error()));
        }
        let jdwp = jdwp::JdwpHub::new(&dir.join("j.sock"))
            .map_err(|e| format!("jdwp control socket: {e}"))?;
        let state_session_id = session_id.clone();
        let device = Arc::new(Device {
            backend: BackendRef::Attached(backend.clone()),
            dir,
            permanent: false,
            state: Mutex::new(DeviceState {
                session_id,
                ..DeviceState::default()
            }),
            ops: Mutex::new(()),
            activity: Arc::new(Activity {
                open_streams: AtomicUsize::new(0),
                last: Mutex::new(Instant::now()),
            }),
            connections: Mutex::default(),
            next_connection: AtomicU64::new(0),
            stop: unsafe { OwnedFd::from_raw_fd(stop) },
            accept: Mutex::new(None),
            slot: slots::SlotInfo {
                console_port: 0,
                adb_port: 0,
                serial: format!("acos-test-{}", std::process::id()),
            },
            jdwp,
        });
        if let Some(guest) = backend.guest_view(&state_session_id) {
            if let Some((first, rest)) = guest.apks.split_first() {
                if let Err(error) = device.record_package_with_splits(first, &guest.splits) {
                    eprintln!("acos: test shell: {}: {error}", first.display());
                }
                for extra in rest {
                    if let Err(error) = device.record_package(extra) {
                        eprintln!("acos: test shell: {}: {error}", extra.display());
                    }
                }
            }
        }
        Ok(device)
    }

    fn session_id(&self) -> String {
        self.state().session_id.clone()
    }

    fn own_session_id(&self) -> String {
        format!("adb-{}", self.slot.console_port)
    }

    fn info(&self) -> Value {
        json!({
            "exposed": true,
            "serial": self.slot.serial,
            "adb_port": self.slot.adb_port,
            "session_id": self.session_id(),
        })
    }

    fn busy(&self) -> Busy {
        self.activity.open_streams.fetch_add(1, Ordering::SeqCst);
        Busy(Arc::clone(&self.activity))
    }

    /// Hand an unused permanent device to session `id`.
    fn adopt(&self, id: &str) -> bool {
        let Ok(backend) = self.backend() else {
            return false;
        };
        let mut state = self.state();
        let unused = state.session_id == self.own_session_id()
            && state.packages.is_empty()
            && !backend.has_data(&state.session_id);
        if unused {
            state.session_id = id.to_string();
        }
        unused
    }

    /// Forget every package, file and setting.
    fn blank(&self) {
        *self.state() = DeviceState {
            session_id: self.own_session_id(),
            ..DeviceState::default()
        };
        for name in ["packages", "sessions", "tmp"] {
            let dir = self.dir.join(name);
            let _ = std::fs::remove_dir_all(&dir);
            if let Err(error) = crate::serve::prepare_runtime_dir(&dir) {
                eprintln!("acos serve: adb: {}: {error}", dir.display());
            }
        }
    }

    /// Remember an unknown shell command line for the caller's evidence log.
    pub(crate) fn record_unknown_shell_command(&self, line: &str) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unknown_shell_commands
            .push(line.to_string());
    }

    /// Take the unknown shell command lines recorded since the last call.
    pub(crate) fn take_unknown_shell_commands(&self) -> Vec<String> {
        std::mem::take(
            &mut self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .unknown_shell_commands,
        )
    }

    pub(crate) fn close(&self) {
        self.jdwp.close();
        let one = 1u64.to_ne_bytes();
        unsafe { libc::write(self.stop.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        for (_, stream) in
            self.connections.lock().unwrap_or_else(|e| e.into_inner()).drain(..)
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
        let handle = self.accept.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Accept adb connections until the device closes. The claim, and with it the
/// port pair, is released when this returns.
fn accept_loop(claim: &slots::SlotClaim, device: &Arc<Device>) {
    let mut fds = [
        claim.listener.as_raw_fd(),
        claim.console_listener.as_raw_fd(),
        device.stop.as_raw_fd(),
    ]
    .map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 });
    loop {
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if fds[2].revents != 0 {
            return;
        }
        if let Some(stream) = accept_own(&claim.listener) {
            let id = device.next_connection.fetch_add(1, Ordering::Relaxed);
            let Ok(handle) = stream.try_clone() else {
                continue;
            };
            device
                .connections
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((id, handle));
            let device = Arc::clone(device);
            std::thread::spawn(move || {
                let _ = wire::serve(stream, &device);
                device
                    .connections
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|(other, _)| *other != id);
            });
        }
        if let Some(mut stream) = accept_own(&claim.console_listener) {
            let _ = stream.write_all(b"KO: an ACOS session has no emulator console\r\n");
        }
    }
}

/// The next waiting connection, if it comes from this user. Loopback ports are
/// open to every user of the Host and adb has no other check here.
fn accept_own(listener: &TcpListener) -> Option<TcpStream> {
    let (stream, peer) = listener.accept().ok()?;
    let own = peer_uid(peer, stream.local_addr().ok()?) == Some(unsafe { libc::getuid() });
    if !own {
        eprintln!("acos serve: adb: rejected a connection from another user");
        return None;
    }
    stream.set_nonblocking(false).ok()?;
    Some(stream)
}

/// The uid that owns the client end of a loopback connection, from
/// `/proc/net/tcp`.
fn peer_uid(peer: SocketAddr, local: SocketAddr) -> Option<u32> {
    let table = std::fs::read_to_string("/proc/net/tcp").ok()?;
    table.lines().skip(1).find_map(|line| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        let port = |column: &str| {
            u16::from_str_radix(column.rsplit_once(':')?.1, 16).ok()
        };
        let matches = port(columns.get(1)?)? == peer.port() && port(columns.get(2)?)? == local.port();
        matches.then(|| columns.get(7)?.parse().ok()).flatten()
    })
}

/// Tell a running adb server about a new device. A server that starts later finds
/// it by itself; none is ever started here.
fn notify_adb_server(adb_port: u16) {
    let port = std::env::var("ANDROID_ADB_SERVER_PORT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(5037);
    let timeout = Duration::from_millis(100);
    let server = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    if let Ok(mut stream) = TcpStream::connect_timeout(&server, timeout) {
        let request = format!("host:emulator:{adb_port}");
        let _ = stream.set_write_timeout(Some(timeout));
        let _ = write!(stream, "{:04x}{request}", request.len());
    }
}
