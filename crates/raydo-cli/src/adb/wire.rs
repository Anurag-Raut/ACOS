//! The adb transport: packets, streams and `shell_v2` framing.
//!
//! One adb server connection carries many streams. The connection's thread only
//! routes packets; each stream runs on its own thread and is acknowledged when it
//! consumes a packet, so a slow stream holds back its own sender and nothing else.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::Device;

const A_CNXN: u32 = 0x4e58_4e43;
const A_OPEN: u32 = 0x4e45_504f;
const A_OKAY: u32 = 0x5941_4b4f;
const A_CLSE: u32 = 0x4553_4c43;
const A_WRTE: u32 = 0x4554_5257;

const A_VERSION: u32 = 0x0100_0000;
const MAX_PAYLOAD: usize = 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

const ID_STDIN: u8 = 0;
const ID_STDOUT: u8 = 1;
const ID_STDERR: u8 = 2;
const ID_EXIT: u8 = 3;
const ID_CLOSE_STDIN: u8 = 3;

/// The features this endpoint serves. The client falls back to the protocol 1
/// forms of file sync for every feature that is not named.
const BANNER: &str = "device::ro.product.name=raydo_art;ro.product.model=Raydo ART;\
                      ro.product.device=raydo;features=shell_v2,cmd,track_app";

struct Packet {
    command: u32,
    arg0: u32,
    arg1: u32,
    payload: Vec<u8>,
}

fn read_packet(stream: &mut TcpStream) -> io::Result<Packet> {
    let mut header = [0u8; 24];
    stream.read_exact(&mut header)?;
    let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().expect("4 bytes"));
    let (command, length) = (word(0), word(12) as usize);
    if word(20) != !command || length > MAX_PAYLOAD {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad adb packet"));
    }
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload)?;
    Ok(Packet { command, arg0: word(4), arg1: word(8), payload })
}

/// Write one packet. A failed or partial write leaves the shared connection in
/// the middle of a frame, so it is shut down.
fn write_packet(
    writer: &Mutex<TcpStream>,
    command: u32,
    arg0: u32,
    arg1: u32,
    payload: &[u8],
) -> io::Result<()> {
    let sum = payload.iter().fold(0u32, |sum, b| sum.wrapping_add(u32::from(*b)));
    let mut frame = Vec::with_capacity(24 + payload.len());
    for word in [command, arg0, arg1, payload.len() as u32, sum, !command] {
        frame.extend_from_slice(&word.to_le_bytes());
    }
    frame.extend_from_slice(payload);
    let mut stream = writer.lock().unwrap_or_else(|e| e.into_inner());
    let written = stream.write_all(&frame);
    if written.is_err() {
        let _ = stream.shutdown(Shutdown::Both);
    }
    written
}

/// The connection's side of one open stream. Dropping it closes the stream: its
/// thread sees the end of input and every later write fails.
struct Route {
    remote: u32,
    okay: Sender<()>,
    input: Sender<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Framing {
    Raw,
    ShellV2,
}

/// One open adb stream, owned by the thread that serves it.
pub(crate) struct Stream {
    local: u32,
    remote: u32,
    writer: Arc<Mutex<TcpStream>>,
    okay: Receiver<()>,
    input: Receiver<Vec<u8>>,
    pending: Vec<u8>,
    max_write: usize,
    framing: Framing,
    stdin_open: bool,
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "the adb stream is closed")
}

impl Stream {
    /// Append the peer's next packet to `pending` and acknowledge it.
    fn fill(&mut self) -> io::Result<()> {
        let chunk = self.input.recv().map_err(|_| closed())?;
        self.pending.extend_from_slice(&chunk);
        write_packet(&self.writer, A_OKAY, self.local, self.remote, &[])
    }

    /// Exactly `len` raw stream bytes.
    pub(crate) fn read_exact(&mut self, len: usize) -> io::Result<Vec<u8>> {
        while self.pending.len() < len {
            self.fill()?;
        }
        let rest = self.pending.split_off(len);
        Ok(std::mem::replace(&mut self.pending, rest))
    }

    /// The next piece of the command's standard input; `None` at its end.
    pub(crate) fn read_stdin(&mut self) -> io::Result<Option<Vec<u8>>> {
        if self.framing == Framing::Raw {
            if self.pending.is_empty() && self.fill().is_err() {
                return Ok(None);
            }
            return Ok(Some(std::mem::take(&mut self.pending)));
        }
        while self.stdin_open {
            let header = self.read_exact(5)?;
            let len = u32::from_le_bytes(header[1..5].try_into().expect("4 bytes")) as usize;
            if len > MAX_PAYLOAD {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bad shell packet"));
            }
            let data = self.read_exact(len)?;
            match header[0] {
                ID_STDIN if !data.is_empty() => return Ok(Some(data)),
                ID_CLOSE_STDIN => self.stdin_open = false,
                _ => {}
            }
        }
        Ok(None)
    }

    /// Write raw stream bytes, one acknowledged packet at a time.
    pub(crate) fn write_raw(&mut self, data: &[u8]) -> io::Result<()> {
        for chunk in data.chunks(self.max_write) {
            write_packet(&self.writer, A_WRTE, self.local, self.remote, chunk)?;
            self.okay.recv().map_err(|_| closed())?;
        }
        Ok(())
    }

    fn write_shell(&mut self, id: u8, data: &[u8]) -> io::Result<()> {
        if self.framing == Framing::Raw {
            return if id == ID_EXIT { Ok(()) } else { self.write_raw(data) };
        }
        for chunk in data.chunks(self.max_write - 5) {
            let mut frame = Vec::with_capacity(5 + chunk.len());
            frame.push(id);
            frame.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            frame.extend_from_slice(chunk);
            self.write_raw(&frame)?;
        }
        Ok(())
    }

    pub(crate) fn stdout(&mut self, data: &[u8]) -> io::Result<()> {
        self.write_shell(ID_STDOUT, data)
    }

    /// Standard error. Without `shell_v2` adbd merges it into standard output.
    pub(crate) fn stderr(&mut self, data: &[u8]) -> io::Result<()> {
        self.write_shell(ID_STDERR, data)
    }

    /// Whether the client closed the stream (Ctrl-C on `adb logcat`).
    pub(crate) fn is_closed(&mut self) -> bool {
        loop {
            match self.input.try_recv() {
                Ok(chunk) => {
                    self.pending.extend_from_slice(&chunk);
                    if write_packet(&self.writer, A_OKAY, self.local, self.remote, &[]).is_err() {
                        return true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => return true,
            }
        }
    }

    fn stdin_ready(&mut self) -> bool {
        loop {
            match self.input.try_recv() {
                Ok(chunk) => {
                    self.pending.extend_from_slice(&chunk);
                    if write_packet(&self.writer, A_OKAY, self.local, self.remote, &[]).is_err() {
                        return true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return true,
            }
        }
        if self.framing == Framing::Raw {
            return !self.pending.is_empty();
        }
        if self.pending.len() < 5 {
            return false;
        }
        let len = u32::from_le_bytes(self.pending[1..5].try_into().expect("4 bytes")) as usize;
        len <= MAX_PAYLOAD && self.pending.len() >= 5 + len
    }
}

/// What an `OPEN` asks for.
pub(super) enum Service {
    Shell { command: String, framing: Framing },
    Sync,
    Reverse(String),
    /// `jdwp`: the PID list of debuggable guest processes.
    JdwpList,
    /// `jdwp:<pid>`: attach a debugger stream to that guest process.
    Jdwp(u32),
    /// `tcp:<port>`: a connection to the guest's `127.0.0.1:<port>`.
    Tcp(u16),
    /// `track-jdwp`: length-prefixed PID list updates.
    TrackJdwp,
    /// `track-app`: length-prefixed `AppProcesses` protobuf updates.
    TrackApp,
    /// A service whose whole answer is this text.
    Text(&'static str),
}

/// The adb services of a session device. This is the one place to add another
/// one (`jdwp:<pid>`, `track-jdwp`); `shell` commands are added in
/// [`super::shell::COMMANDS`]. A service without an arm is refused with `CLSE`,
/// which the client reports as `error: closed`.
pub(super) fn parse_service(name: &str) -> Option<Service> {
    let (head, rest) = match name.split_once(':') {
        Some((head, rest)) => (head, Some(rest)),
        None => (name, None),
    };
    let mut options = head.split(',');
    match options.next()? {
        "shell" => Some(Service::Shell {
            command: rest?.to_string(),
            framing: if options.any(|option| option == "v2") {
                Framing::ShellV2
            } else {
                Framing::Raw
            },
        }),
        "exec" => Some(Service::Shell { command: rest?.to_string(), framing: Framing::Raw }),
        "sync" if rest.is_some_and(str::is_empty) => Some(Service::Sync),
        "reverse" => Some(Service::Reverse(rest?.to_string())),
        "root" => rest.map(|_| Service::Text("adbd cannot run as root in an Raydo session\n")),
        "remount" => {
            rest.map(|_| Service::Text("remount failed: Raydo system files are read-only\n"))
        }
        "jdwp" => match rest {
            None => Some(Service::JdwpList),
            Some(pid) => pid.parse::<u32>().ok().map(Service::Jdwp),
        },
        "tcp" => rest
            .and_then(|port| port.parse::<u16>().ok())
            .filter(|port| *port > 0)
            .map(Service::Tcp),
        "track-jdwp" if rest.is_none() => Some(Service::TrackJdwp),
        "track-app" if rest.is_none() => Some(Service::TrackApp),
        _ => None,
    }
}

/// Serve one adb server connection until it closes.
pub(super) fn serve(mut stream: TcpStream, device: &Arc<Device>) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let writer = stream.try_clone()?;
    writer.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let writer = Arc::new(Mutex::new(writer));
    let routes: Arc<Mutex<HashMap<u32, Route>>> = Arc::default();
    let mut max_write = 4096;
    let mut next_local = 1u32;
    while let Ok(packet) = read_packet(&mut stream) {
        match packet.command {
            A_CNXN => {
                max_write = (packet.arg1 as usize).clamp(4096, MAX_PAYLOAD);
                write_packet(&writer, A_CNXN, A_VERSION, MAX_PAYLOAD as u32, BANNER.as_bytes())?;
            }
            A_OPEN => {
                let name = String::from_utf8_lossy(&packet.payload);
                let Some(service) = parse_service(name.trim_end_matches('\0')) else {
                    write_packet(&writer, A_CLSE, 0, packet.arg0, &[])?;
                    continue;
                };
                let local = next_local;
                next_local = next_local.wrapping_add(1).max(1);
                let (okay_tx, okay) = mpsc::channel();
                let (input_tx, input) = mpsc::channel();
                routes.lock().unwrap_or_else(|e| e.into_inner()).insert(
                    local,
                    Route { remote: packet.arg0, okay: okay_tx, input: input_tx },
                );
                write_packet(&writer, A_OKAY, local, packet.arg0, &[])?;
                let mut served = Stream {
                    local,
                    remote: packet.arg0,
                    writer: Arc::clone(&writer),
                    okay,
                    input,
                    pending: Vec::new(),
                    max_write,
                    framing: Framing::Raw,
                    stdin_open: true,
                };
                let device = Arc::clone(device);
                let routes = Arc::clone(&routes);
                std::thread::spawn(move || {
                    let _busy = device.busy();
                    let _ = run_service(service, &mut served, &device);
                    let open = routes.lock().unwrap_or_else(|e| e.into_inner()).remove(&local);
                    if open.is_some() {
                        let _ =
                            write_packet(&served.writer, A_CLSE, local, served.remote, &[]);
                    }
                });
            }
            A_OKAY => {
                if let Some(route) =
                    routes.lock().unwrap_or_else(|e| e.into_inner()).get(&packet.arg1)
                {
                    let _ = route.okay.send(());
                }
            }
            A_WRTE => {
                if let Some(route) =
                    routes.lock().unwrap_or_else(|e| e.into_inner()).get(&packet.arg1)
                {
                    let _ = route.input.send(packet.payload);
                }
            }
            A_CLSE => {
                let route =
                    routes.lock().unwrap_or_else(|e| e.into_inner()).remove(&packet.arg1);
                if let Some(route) = route {
                    write_packet(&writer, A_CLSE, packet.arg1, route.remote, &[])?;
                }
            }
            _ => {}
        }
    }
    routes.lock().unwrap_or_else(|e| e.into_inner()).clear();
    Ok(())
}

fn run_service(service: Service, stream: &mut Stream, device: &Arc<Device>) -> io::Result<()> {
    match service {
        Service::Shell { command, framing } => {
            stream.framing = framing;
            let code = super::shell::run(&command, device, stream)?;
            stream.write_shell(ID_EXIT, &[code])
        }
        Service::Sync => super::files::sync(device, stream),
        Service::Reverse(request) => super::reverse::handle(&request, device, stream),
        Service::JdwpList => {
            let list = super::jdwp::jdwp_pid_list(&device.jdwp.list());
            stream.write_raw(&list)
        }
        Service::Jdwp(pid) => {
            let Some((fd, guard)) = device.jdwp.connect(pid) else {
                return Ok(());
            };
            let _attached = guard;
            bridge_fd(stream, fd)
        }
        Service::Tcp(port) => super::forward::tcp(port, device, stream),
        Service::TrackJdwp => track_processes(device, stream, false),
        Service::TrackApp => track_processes(device, stream, true),
        Service::Text(text) => stream.write_raw(text.as_bytes()),
    }
}

/// Serve `track-jdwp` / `track-app`: a length-prefixed message on connect and
/// on every process-list change, while the client keeps the stream open.
fn track_processes(device: &Arc<Device>, stream: &mut Stream, app: bool) -> io::Result<()> {
    let mut last = Vec::new();
    loop {
        let processes = device.jdwp.list();
        let payload = if app {
            super::jdwp::app_processes_proto(&processes)
        } else {
            super::jdwp::jdwp_pid_list(&processes)
        };
        let mut message = format!("{:04x}", payload.len()).into_bytes();
        message.extend_from_slice(&payload);
        if message != last {
            stream.write_raw(&message)?;
            last = message;
        }
        match stream.input.try_recv() {
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) | Ok(_) => return Ok(()),
        }
        device.jdwp.wait_change(Duration::from_millis(100));
    }
}

/// Bridge a guest fd (a JDWP socketpair or a forwarded guest port) to one adb
/// stream in both directions.
pub(super) fn bridge_fd(stream: &mut Stream, guest: std::os::fd::OwnedFd) -> io::Result<()> {
    let fd = guest.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags >= 0 {
        unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
    }
    let mut to_guest: Vec<u8> = Vec::new();
    let mut guest_open = true;
    loop {
        let mut client_closed = false;
        loop {
            match stream.input.try_recv() {
                Ok(chunk) => {
                    write_packet(&stream.writer, A_OKAY, stream.local, stream.remote, &[])?;
                    to_guest.extend_from_slice(&chunk);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    client_closed = true;
                    break;
                }
            }
        }
        while !to_guest.is_empty() {
            let n = unsafe { libc::write(fd, to_guest.as_ptr().cast(), to_guest.len()) };
            if n > 0 {
                to_guest.drain(..n as usize);
            } else if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::WouldBlock {
                    break;
                }
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                guest_open = false;
                break;
            } else {
                break;
            }
        }
        if client_closed || !guest_open {
            return Ok(());
        }
        let mut events = libc::POLLIN as i16;
        if !to_guest.is_empty() {
            events |= libc::POLLOUT as i16;
        }
        let mut pfd = libc::pollfd { fd, events, revents: 0 };
        let ready = unsafe { libc::poll(&mut pfd, 1, 20) };
        if ready > 0 {
            if pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                let mut buf = [0u8; 16384];
                loop {
                    let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                    if n > 0 {
                        stream.write_raw(&buf[..n as usize])?;
                    } else if n == 0 {
                        guest_open = false;
                        break;
                    } else {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        if err.kind() == io::ErrorKind::WouldBlock {
                            break;
                        }
                        guest_open = false;
                        break;
                    }
                }
            }
        }
    }
}

impl raydo_services::shell::ShellIo for Stream {
    fn stdout(&mut self, bytes: &[u8]) -> io::Result<()> {
        Stream::stdout(self, bytes)
    }

    fn stderr(&mut self, bytes: &[u8]) -> io::Result<()> {
        Stream::stderr(self, bytes)
    }

    fn read_stdin(&mut self) -> io::Result<Option<Vec<u8>>> {
        Stream::read_stdin(self)
    }

    fn is_closed(&mut self) -> bool {
        Stream::is_closed(self)
    }

    fn stdin_ready(&mut self) -> bool {
        Stream::stdin_ready(self)
    }
}
