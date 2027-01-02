//! The Session Controller's adbd side of ART's JDWP control channel.
//!
//! Stock `libadbconnection.so` connects to `@jdwp-control` and sends one
//! 32-byte `ProcessInfo`. `raydo-art` redirects that connect to the filesystem
//! socket this hub listens on, so the hub keeps the per-device process list and
//! hands a debugger socketpair fd to `jdwp:<pid>`.

use std::ffi::CString;
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// One connected JDWP-capable guest process.
#[derive(Clone, Debug)]
pub(crate) struct ProcessInfo {
    /// PID in the Host pid namespace (`SO_PEERCRED`), the same number
    /// `adb shell pidof` returns and `jdwp:<pid>` accepts.
    pub(crate) host_pid: u32,
    pub(crate) debuggable: bool,
    pub(crate) profileable: bool,
    pub(crate) arch: String,
}

struct Process {
    info: ProcessInfo,
    conn: Arc<OwnedFd>,
}

struct HubState {
    processes: Mutex<Vec<Arc<Process>>>,
    changed: Condvar,
    attached: AtomicUsize,
}

pub(crate) struct JdwpHub {
    path: PathBuf,
    listener: OwnedFd,
    stop: OwnedFd,
    state: Arc<HubState>,
    closed: AtomicBool,
    accept: Mutex<Option<JoinHandle<()>>>,
}

impl JdwpHub {
    pub(crate) fn new(path: &Path) -> io::Result<Arc<Self>> {
        let _ = std::fs::remove_file(path);
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "jdwp socket path has NUL"))?;
        if path.as_os_str().as_bytes().len() >= 108 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "jdwp control socket path is too long",
            ));
        }
        let fd = unsafe {
            libc::socket(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let listener = unsafe { OwnedFd::from_raw_fd(fd) };
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = c_path.as_bytes_with_nul();
        for (slot, byte) in addr.sun_path.iter_mut().zip(bytes.iter()) {
            *slot = *byte as libc::c_char;
        }
        let addr_len = (2 + bytes.len()) as libc::socklen_t;
        if unsafe {
            libc::bind(
                listener.as_raw_fd(),
                (&addr as *const libc::sockaddr_un).cast(),
                addr_len,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::listen(listener.as_raw_fd(), 8) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let stop_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if stop_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let stop = unsafe { OwnedFd::from_raw_fd(stop_fd) };
        let hub = Arc::new(Self {
            path: path.to_path_buf(),
            listener,
            stop,
            state: Arc::new(HubState {
                processes: Mutex::new(Vec::new()),
                changed: Condvar::new(),
                attached: AtomicUsize::new(0),
            }),
            closed: AtomicBool::new(false),
            accept: Mutex::new(None),
        });
        let accepting = Arc::clone(&hub);
        let handle = std::thread::Builder::new()
            .name("raydo-jdwp".into())
            .spawn(move || accept_loop(&accepting))
            .map_err(|e| io::Error::other(format!("jdwp accept thread: {e}")))?;
        *hub.accept.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        Ok(hub)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn list(&self) -> Vec<ProcessInfo> {
        let mut list: Vec<ProcessInfo> = self
            .state
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|process| process.info.clone())
            .collect();
        list.sort_by_key(|info| info.host_pid);
        list
    }

    /// Whether a debugger bridge is currently attached to a guest process.
    pub(crate) fn attached(&self) -> bool {
        self.state.attached.load(Ordering::SeqCst) > 0
    }

    /// Wait until the process list changes or `timeout` elapses.
    pub(crate) fn wait_change(&self, timeout: Duration) {
        let guard = self
            .state
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _ = self
            .state
            .changed
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
    }

    /// Send a socketpair fd to the debuggable process `host_pid`. The returned
    /// guard decrements the attached count when the bridge ends.
    pub(crate) fn connect(&self, host_pid: u32) -> Option<(OwnedFd, Attached)> {
        let process = self
            .state
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|process| process.info.host_pid == host_pid && process.info.debuggable)
            .cloned()?;
        let mut fds = [0i32; 2];
        if unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        } != 0
        {
            return None;
        }
        let debugger = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let guest = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        if send_fd(process.conn.as_raw_fd(), guest.as_raw_fd()).is_err() {
            return None;
        }
        self.state.attached.fetch_add(1, Ordering::SeqCst);
        Some((
            debugger,
            Attached { state: Arc::clone(&self.state) },
        ))
    }

    pub(crate) fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let one = 1u64.to_ne_bytes();
        unsafe { libc::write(self.stop.as_raw_fd(), one.as_ptr().cast(), one.len()) };
        let handle = self.accept.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for JdwpHub {
    fn drop(&mut self) {
        self.close();
    }
}

pub(crate) struct Attached {
    state: Arc<HubState>,
}

impl Drop for Attached {
    fn drop(&mut self) {
        self.state.attached.fetch_sub(1, Ordering::SeqCst);
    }
}

fn accept_loop(hub: &Arc<JdwpHub>) {
    let mut fds = [
        libc::pollfd { fd: hub.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: hub.stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
    ];
    loop {
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if ready < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        if fds[1].revents != 0 {
            return;
        }
        if fds[0].revents & libc::POLLIN == 0 {
            continue;
        }
        let conn = unsafe {
            libc::accept4(
                hub.listener.as_raw_fd(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                libc::SOCK_CLOEXEC,
            )
        };
        if conn < 0 {
            continue;
        }
        let conn = unsafe { OwnedFd::from_raw_fd(conn) };
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut cred_len = size_of::<libc::ucred>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                conn.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut cred_len,
            )
        };
        if rc != 0 || cred.pid <= 0 {
            continue;
        }
        let host_pid = cred.pid as u32;
        let state = Arc::clone(&hub.state);
        std::thread::spawn(move || serve_control(state, conn, host_pid));
    }
}

/// Read one ProcessInfo message from a new control connection, publish the
/// process, then hold the connection until the guest closes it.
fn serve_control(state: Arc<HubState>, conn: OwnedFd, host_pid: u32) {
    let fd = conn.as_raw_fd();
    let mut buf = [0u8; 64];
    let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
    if n < 32 {
        return;
    }
    let guest_pid = u64::from_ne_bytes(buf[0..8].try_into().expect("8 bytes"));
    let debuggable = buf[8] != 0;
    let profileable = buf[9] != 0;
    let arch_len = i32::from_ne_bytes(buf[12..16].try_into().expect("4 bytes")).clamp(0, 16) as usize;
    let arch = String::from_utf8_lossy(&buf[16..16 + arch_len]).to_string();
    if !debuggable && !profileable {
        return;
    }
    let _ = guest_pid;
    let conn = Arc::new(conn);
    let process = Arc::new(Process {
        info: ProcessInfo { host_pid, debuggable, profileable, arch },
        conn: Arc::clone(&conn),
    });
    state
        .processes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Arc::clone(&process));
    state.changed.notify_all();
    let mut byte = [0u8; 1];
    loop {
        let n = unsafe { libc::recv(fd, byte.as_mut_ptr().cast(), 1, 0) };
        if n <= 0 {
            break;
        }
    }
    state
        .processes
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|other| !Arc::ptr_eq(other, &process));
    state.changed.notify_all();
}

#[repr(align(8))]
struct Control([u8; 64]);

fn send_fd(socket: RawFd, fd: RawFd) -> io::Result<()> {
    let mut byte = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&mut byte as *mut u8).cast(),
        iov_len: 1,
    };
    let mut control = Control([0u8; 64]);
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.0.as_mut_ptr().cast();
    msg.msg_controllen = unsafe { libc::CMSG_SPACE(size_of::<i32>() as u32) } as _;
    let hdr = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    if hdr.is_null() {
        return Err(io::Error::other("sendmsg control header missing"));
    }
    unsafe {
        (*hdr).cmsg_level = libc::SOL_SOCKET;
        (*hdr).cmsg_type = libc::SCM_RIGHTS;
        (*hdr).cmsg_len = libc::CMSG_LEN(size_of::<i32>() as u32) as _;
        std::ptr::copy_nonoverlapping(
            &fd as *const i32 as *const u8,
            libc::CMSG_DATA(hdr),
            size_of::<i32>(),
        );
    }
    let n = unsafe { libc::sendmsg(socket, &msg, libc::MSG_NOSIGNAL) };
    if n == 1 {
        Ok(())
    } else if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Err(io::Error::other("short sendmsg on jdwp control socket"))
    }
}

/// `jdwp` service payload: one PID per line for every debuggable process.
pub(crate) fn jdwp_pid_list(processes: &[ProcessInfo]) -> Vec<u8> {
    let mut out = Vec::new();
    for process in processes {
        if process.debuggable {
            out.extend_from_slice(format!("{}\n", process.host_pid).as_bytes());
        }
    }
    out
}

/// `track-app` protobuf payload (`adb.proto.AppProcesses`), encoded by hand.
pub(crate) fn app_processes_proto(processes: &[ProcessInfo]) -> Vec<u8> {
    let mut out = Vec::new();
    for process in processes {
        if !process.debuggable && !process.profileable {
            continue;
        }
        let mut entry = Vec::new();
        pb_varint(&mut entry, 1, process.host_pid as u64);
        if process.debuggable {
            pb_varint(&mut entry, 2, 1);
        }
        if process.profileable {
            pb_varint(&mut entry, 3, 1);
        }
        if !process.arch.is_empty() {
            pb_bytes(&mut entry, 4, process.arch.as_bytes());
        }
        pb_bytes(&mut out, 1, &entry);
    }
    out
}

fn pb_varint(out: &mut Vec<u8>, field: u32, mut value: u64) {
    out.push(((field << 3) | 0) as u8);
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn pb_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    out.push(((field << 3) | 2) as u8);
    let mut len = bytes.len() as u64;
    loop {
        let mut byte = (len & 0x7f) as u8;
        len >>= 7;
        if len != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if len == 0 {
            break;
        }
    }
    out.extend_from_slice(bytes);
}
