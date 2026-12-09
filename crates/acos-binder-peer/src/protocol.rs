//! The driver <-> peer frame transport.
//!
//! This is E3G's wire contract, unchanged: one `SOCK_SEQPACKET` message per
//! frame, a 48-byte header, then the parcel data and the `flat_binder_object`
//! offset table, with file descriptors in an `SCM_RIGHTS` control message.
//!
//! ```text
//! u32 type   F_REQ | F_RSP | F_TXN | F_REP
//! u32 seq    correlates a response with its request / reverse reply
//! u32 code   transaction code
//! u32 flags  binder transaction flags (bit 0 = TF_ONE_WAY)
//! u64 target REQ: peer node id (0 = servicemanager); TXN: driver wire handle
//! u64 data_size
//! u64 offsets_size
//! u32 sender_pid   (was `reserved` in v3; see [`PROTOCOL_VERSION`])
//! u32 sender_euid
//! ```
//!
//! # Fragments
//!
//! A frame whose data plus offsets exceed [`MAX_SINGLE`] is sent as fragments,
//! because one `SOCK_SEQPACKET` message cannot exceed the socket send buffer
//! (`net.core.wmem_max`, 208 KiB on a stock host). The first message keeps the
//! real header (with the **total** `data_size` and `offsets_size`) and its type
//! ORed with [`F_FRAG`]; its body is the first chunk of `data ++ offsets`, and
//! the descriptors ride on it. Every further message is an [`F_FRAG_NEXT`] whose
//! `data_size` is the chunk length. The sender holds one lock for the whole
//! sequence, so fragments of two frames never interleave, and the receiver
//! reassembles before it hands the frame on. A frame that fits in one message
//! is sent exactly as before. The largest transaction is [`MAX_TXN`], Android's
//! binder buffer (`1 MiB - 2 pages`) less this transport's own bookkeeping; a
//! one-way transaction may use half of it, as the kernel driver allows.
use std::io;
use std::mem;
use std::os::fd::RawFd;

/// Driver -> peer: a `BC_TRANSACTION`/`BC_TRANSACTION_SG` request.
pub const F_REQ: u32 = 1;
/// Peer -> driver: the reply to the request with the same `seq` (status in
/// `code`: 0 = ok).
pub const F_RSP: u32 = 2;
/// Peer -> driver: a peer-initiated transaction (`BR_TRANSACTION`), delivered to
/// the node named by `target`.
pub const F_TXN: u32 = 3;
/// Driver -> peer: the reply to the peer-initiated transaction with that `seq`.
pub const F_REP: u32 = 4;
/// Driver -> peer: the connection handshake, sent once right after `connect`.
///
/// The frame carries three things at once, none of which may be inferred:
///
/// * `seq` — the wire protocol version the driver speaks ([`PROTOCOL_VERSION`]).
///   A peer must not use a frame the driver did not advertise (the `F_REF`
///   reference model) and a driver must not assume the peer knows one either.
/// * `code` — this connection's app **process tag** (MPROC2 step 3a). Each app
///   process has its own driver connection and every binder handle on that
///   connection is private to it, so the peer puts the tag into every Java
///   binder id it imports from this connection and routes deliveries back to the
///   right one.
/// * `data` — the process name (evidence/diagnostics only).
///
/// A peer that never sees a hello treats the connection as the primary process
/// (tag 0), which is exactly the one-guest fast path that existed before.
pub const F_HELLO: u32 = 5;
/// Peer -> driver: one reference-count operation on a node the guest exported
/// (the `F_REL`/refcount message the design called for). `target` is the driver
/// wire handle, `code` is [`REF_ACQUIRE`] or [`REF_RELEASE`]. The frame goes to
/// the connection that owns the handle.
pub const F_REF: u32 = 6;
/// Peer -> driver: a synthetic node handed to this process died.
///
/// MPROC3 step 3c: a binder that lives in *another* app process reaches this
/// process as a synthetic node (see [`crate::peer::FOREIGN_FLAG`]). When the
/// owning process's connection closes, the peer sends one `F_DEATH` per node
/// that process owns and this connection holds, with `target` = the node id.
/// The driver turns it into the `BR_DEAD_BINDER` a local `linkToDeath`
/// registered for, so `IBinder.DeathRecipient.binderDied` runs — the same
/// event a real kernel driver produces when a remote process dies.
pub const F_DEATH: u32 = 7;

/// The wire protocol this build speaks. Bump it for every change to the frame
/// meanings (v2: `F_HELLO` + `F_REF`; v3: the hello also names the process tag,
/// `F_DEATH` exists; v4: the header's last 8 bytes carry the sender's pid and
/// euid instead of being reserved).
///
/// v4 is the BINDERPID change. The 8 bytes were `reserved` (zero) through v3,
/// so the frame is the same size and an older peer/driver still round-trips:
/// what it reads back is a sender of `(0, 0)`, which is exactly the "unknown
/// caller" a v3 build reported. The peer therefore **serves** a v3 driver (its
/// per-process identity comes from `SO_PEERCRED` + the activity manager, never
/// from the frame) and records that the host -> guest direction cannot name a
/// sender; a v4 driver refuses nothing, because a frame with a zero sender is
/// what an unknown sender always looked like. Peers newer than this build are
/// recorded as unsupported (see `Peer::handle_tagged`'s `F_HELLO` arm) and are
/// never assumed to know a frame this build does not.
pub const PROTOCOL_VERSION: u32 = 4;
/// The host took one more strong reference on the node.
pub const REF_ACQUIRE: u32 = 1;
/// The host dropped one strong reference; at zero the node is released and the
/// guest gets `BR_RELEASE` + `BR_DECREFS` (the kernel's last-release path).
pub const REF_RELEASE: u32 = 2;

/// `F_RSP` flag: the refusal means "the target process is dead".
///
/// The driver turns a status reply into `BR_FAILED_REPLY`; a dead target must
/// instead reach the caller as `BR_DEAD_REPLY`, which libbinder maps to
/// `DeadObjectException` (`IPCThreadState::executeCommand`). MPROC5b: a
/// transaction forwarded to a process that has died (or one already waiting on
/// it) is exactly that case, so the peer marks the reply with this bit and
/// carries no payload.
pub const RSP_DEAD: u32 = 0x8000_0000;

/// Size of the fixed frame header (`struct fhdr`).
pub const HEADER_SIZE: usize = 48;
/// Largest parcel data/offset block accepted in one message.
pub const MAX_FRAME: usize = 256 * 1024;
/// Largest data + offsets sent as one message; anything bigger is fragmented.
pub const MAX_SINGLE: usize = 128 * 1024;
/// The size of each fragment's body.
pub const FRAG_CHUNK: usize = 128 * 1024;
/// Type bit on the first message of a fragmented frame.
pub const F_FRAG: u32 = 0x100;
/// A continuation message of a fragmented frame.
pub const F_FRAG_NEXT: u32 = 0x200;
/// Largest data + offsets of one transaction: the binder buffer Android gives a
/// process (`BINDER_VM_SIZE`, 1 MiB less two pages) less the page this
/// transport keeps back and its alignment slack. A larger one is
/// `TransactionTooLargeException` on the sender.
pub const MAX_TXN: usize = 1024 * 1024 - 3 * 4096 - 64;
/// Largest one-way transaction: half the binder buffer, as in the kernel.
pub const MAX_TXN_ONEWAY: usize = (MAX_TXN / 2) & !7;
/// Largest number of file descriptors carried by one frame.
pub const MAX_FDS: usize = 16;

/// `IBinder::PING_TRANSACTION` (`B_PACK_CHARS('_','P','N','G')` on the wire).
pub const PING_TRANSACTION: u32 = 0x5F50_4E47;
/// `IBinder::INTERFACE_TRANSACTION` (`B_PACK_CHARS('_','N','T','F')`). The reply
/// is a single `String16`: the node's AIDL descriptor. `libbinder`'s generated
/// `asInterface` for the native AIDL backends (`android.gui.*`, which have no
/// `acos-aidl` table) asks for it before dispatching any interface call.
pub const INTERFACE_TRANSACTION: u32 = 0x5F4E_5446;
/// The tag of the primary (launched) app process. Every session has it; a
/// second process gets 1..=[`MAX_PROCESS_TAG`].
pub const TAG_PRIMARY: u32 = 0;
/// Highest process tag a connection may claim (`PROC_MASK` is 6 bits).
pub const MAX_PROCESS_TAG: u32 = 63;
/// One connection per app process (tag 0 plus 63 secondary ones).
pub const MAX_PROCESSES: usize = MAX_PROCESS_TAG as usize + 1;
/// Longest process name a hello may carry; a longer one is truncated (the name
/// is evidence, not addressing).
pub const MAX_PROCESS_NAME: usize = 64;

/// `TF_ONE_WAY` in `binder_transaction_data.flags`.
pub const TF_ONE_WAY: u32 = 0x01;

/// Frame-only flag on an `F_TXN` the **host** originates (a `system -> app`
/// delivery: broadcast, `NetworkCallback`, window event). The driver delivers
/// such frames one at a time in the order they were sent (it keeps the incoming
/// queue until the previous handler is back in `read`) and clears the bit before
/// libbinder sees `tr.flags`. See `binder_driver.c` `g_owner_held`.
pub const TF_ACOS_ORDERED: u32 = 0x4000_0000;
/// `TF_STATUS_CODE` in `binder_transaction_data.flags`: the reply carries a
/// status word instead of a parcel body. libbinder sets it when the transaction
/// could not be dispatched at all (e.g. `UNKNOWN_TRANSACTION` from
/// `attemptIncStrong`) -- i.e. `onTransact` never ran. A reverse delivery that
/// "produced a reply" with this flag is a failure, not a success.
pub const TF_STATUS_CODE: u32 = 0x08;

/// One frame, owned.
#[derive(Debug, Default, Clone)]
pub struct Frame {
    /// F_REQ / F_RSP / F_TXN / F_REP.
    pub ty: u32,
    /// Correlation id (a response carries the request's seq).
    pub seq: u32,
    /// Transaction code.
    pub code: u32,
    /// Binder transaction flags.
    pub flags: u32,
    /// Peer node id (REQ) or driver wire handle (TXN).
    pub target: u64,
    /// Parcel data bytes.
    pub data: Vec<u8>,
    /// `flat_binder_object` offsets (little-endian `u64` each).
    pub offs: Vec<u8>,
    /// File descriptors carried by this frame.
    pub fds: Vec<RawFd>,
    /// Sender pid (v4). On `F_TXN`/`F_RSP` the driver reports it as
    /// `binder_transaction_data.sender_pid`, which is what
    /// `Binder.getCallingPid()` answers inside the guest's `onTransact`. `0`
    /// means "unknown sender" (a v3 peer, or a frame no identity applies to).
    pub sender_pid: u32,
    /// Sender uid (v4), `Binder.getCallingUid()`'s source. `0` = unknown.
    pub sender_euid: u32,
}

impl Frame {
    /// A frame with no objects/fds.
    pub fn plain(ty: u32, seq: u32, code: u32, flags: u32, target: u64, data: Vec<u8>) -> Self {
        Self {
            ty,
            seq,
            code,
            flags,
            target,
            data,
            offs: Vec::new(),
            fds: Vec::new(),
            sender_pid: 0,
            sender_euid: 0,
        }
    }

    /// A frame that names its sender (v4): the host stamps a `system -> app`
    /// delivery with `system_server`'s pid/uid, the peer stamps a relayed
    /// transaction with the sending app process's.
    #[must_use]
    pub fn sent_by(mut self, pid: u32, euid: u32) -> Self {
        self.sender_pid = pid;
        self.sender_euid = euid;
        self
    }

    /// A connection handshake naming `tag` (see [`F_HELLO`]).
    ///
    /// `seq` carries the wire protocol version this build speaks, `code` the
    /// process tag, `data` the process name (the three facts [`F_HELLO`]
    /// documents).
    #[must_use]
    pub fn hello(tag: u32, name: &str) -> Self {
        let mut bytes = name.as_bytes().to_vec();
        bytes.truncate(MAX_PROCESS_NAME);
        Self {
            ty: F_HELLO,
            seq: PROTOCOL_VERSION,
            code: tag,
            flags: 0,
            target: 0,
            data: bytes,
            offs: Vec::new(),
            fds: Vec::new(),
            sender_pid: 0,
            sender_euid: 0,
        }
    }

    /// `(tag, name)` when this frame is a handshake.
    #[must_use]
    pub fn hello_of(&self) -> Option<(u32, String)> {
        if self.ty != F_HELLO {
            return None;
        }
        let name = String::from_utf8_lossy(&self.data).to_string();
        Some((self.code, name))
    }

    /// The wire protocol version a handshake announced (`None` for a frame
    /// that is not a handshake).
    #[must_use]
    pub fn hello_version(&self) -> Option<u32> {
        (self.ty == F_HELLO).then_some(self.seq)
    }

    /// The object offsets decoded from the little-endian table.
    #[must_use]
    pub fn object_offsets(&self) -> Vec<usize> {
        self.offs
            .chunks_exact(8)
            .map(|b| u64::from_le_bytes(b.try_into().expect("8 bytes")) as usize)
            .collect()
    }
}

/// Build the 48-byte header for `f`.
#[must_use]
pub fn encode_header(f: &Frame) -> [u8; HEADER_SIZE] {
    let mut h = [0u8; HEADER_SIZE];
    h[0..4].copy_from_slice(&f.ty.to_le_bytes());
    h[4..8].copy_from_slice(&f.seq.to_le_bytes());
    h[8..12].copy_from_slice(&f.code.to_le_bytes());
    h[12..16].copy_from_slice(&f.flags.to_le_bytes());
    h[16..24].copy_from_slice(&f.target.to_le_bytes());
    h[24..32].copy_from_slice(&(f.data.len() as u64).to_le_bytes());
    h[32..40].copy_from_slice(&(f.offs.len() as u64).to_le_bytes());
    // v4: the 8 bytes that were `reserved` (and are still zero for a v3 peer).
    h[40..44].copy_from_slice(&f.sender_pid.to_le_bytes());
    h[44..48].copy_from_slice(&f.sender_euid.to_le_bytes());
    h
}

/// Decode a header. Returns `(frame_without_payload, data_size, offsets_size)`.
fn decode_header(h: &[u8; HEADER_SIZE]) -> (Frame, usize, usize) {
    let u32at = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().expect("4 bytes"));
    let u64at = |o: usize| u64::from_le_bytes(h[o..o + 8].try_into().expect("8 bytes"));
    (
        Frame {
            ty: u32at(0),
            seq: u32at(4),
            code: u32at(8),
            flags: u32at(12),
            target: u64at(16),
            data: Vec::new(),
            offs: Vec::new(),
            fds: Vec::new(),
            sender_pid: u32at(40),
            sender_euid: u32at(44),
        },
        u64at(24) as usize,
        u64at(32) as usize,
    )
}

/// Serialises every send, so the fragments of one frame stay together.
static SEND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

thread_local! {
    /// One receive buffer per reading thread, allocated once: a read must not
    /// zero a quarter of a megabyte per frame.
    static RECV_BUF: std::cell::RefCell<Vec<u8>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn header_of(
    ty: u32,
    f: &Frame,
    data_size: usize,
    offsets_size: usize,
) -> [u8; HEADER_SIZE] {
    let mut h = encode_header(f);
    h[0..4].copy_from_slice(&ty.to_le_bytes());
    h[24..32].copy_from_slice(&(data_size as u64).to_le_bytes());
    h[32..40].copy_from_slice(&(offsets_size as u64).to_le_bytes());
    h
}

fn send_message(fd: RawFd, iov: &mut [libc::iovec], fds: &[RawFd]) -> io::Result<()> {
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = iov.as_mut_ptr();
    msg.msg_iovlen = iov.len() as _;
    let mut cbuf = [0u8; 256];
    if !fds.is_empty() {
        if fds.len() > MAX_FDS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "too many fds in one frame",
            ));
        }
        msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
        msg.msg_controllen = unsafe {
            libc::CMSG_SPACE((fds.len() * mem::size_of::<RawFd>()) as libc::c_uint) as usize
        };
        unsafe {
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len =
                libc::CMSG_LEN((fds.len() * mem::size_of::<RawFd>()) as libc::c_uint) as usize;
            std::ptr::copy_nonoverlapping(
                fds.as_ptr() as *const u8,
                libc::CMSG_DATA(c),
                fds.len() * mem::size_of::<RawFd>(),
            );
        }
    }
    loop {
        let n = unsafe { libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL) };
        if n >= 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

/// Send one frame on `fd`, fragmented when it does not fit one message (see the
/// module docs). A frame above [`MAX_TXN`] is refused, never truncated.
pub fn write_frame(fd: RawFd, f: &Frame) -> io::Result<()> {
    let total = f.data.len() + f.offs.len();
    if total > MAX_TXN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("transaction too large ({total} bytes, limit {MAX_TXN})"),
        ));
    }
    let _guard = SEND_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if total <= MAX_SINGLE {
        let h = encode_header(f);
        let mut iov = [
            libc::iovec {
                iov_base: h.as_ptr() as *mut libc::c_void,
                iov_len: h.len(),
            },
            libc::iovec {
                iov_base: f.data.as_ptr() as *mut libc::c_void,
                iov_len: f.data.len(),
            },
            libc::iovec {
                iov_base: f.offs.as_ptr() as *mut libc::c_void,
                iov_len: f.offs.len(),
            },
        ];
        return send_message(fd, &mut iov, &f.fds);
    }
    let mut payload = Vec::with_capacity(total);
    payload.extend_from_slice(&f.data);
    payload.extend_from_slice(&f.offs);
    let mut sent = 0;
    while sent < total {
        let end = (sent + FRAG_CHUNK).min(total);
        let chunk = &payload[sent..end];
        let (h, fds): ([u8; HEADER_SIZE], &[RawFd]) = if sent == 0 {
            (header_of(f.ty | F_FRAG, f, f.data.len(), f.offs.len()), &f.fds)
        } else {
            (header_of(F_FRAG_NEXT, f, chunk.len(), 0), &[])
        };
        let mut iov = [
            libc::iovec {
                iov_base: h.as_ptr() as *mut libc::c_void,
                iov_len: h.len(),
            },
            libc::iovec {
                iov_base: chunk.as_ptr() as *mut libc::c_void,
                iov_len: chunk.len(),
            },
        ];
        send_message(fd, &mut iov, fds)?;
        sent = end;
    }
    Ok(())
}

struct Received {
    n: usize,
    fds: Vec<RawFd>,
}

fn recv_message(fd: RawFd, buf: &mut [u8]) -> io::Result<Received> {
    let mut cbuf = [0u8; 256];
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = cbuf.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = cbuf.len();
    let n = loop {
        let n = unsafe { libc::recvmsg(fd, &mut msg, 0) };
        if n >= 0 {
            break n as usize;
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    };
    let mut fds = Vec::new();
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                let payload = (*c).cmsg_len - libc::CMSG_LEN(0) as usize;
                let count = payload / mem::size_of::<RawFd>();
                let mut raw = vec![0i32; count];
                std::ptr::copy_nonoverlapping(
                    libc::CMSG_DATA(c) as *const i32,
                    raw.as_mut_ptr(),
                    count,
                );
                fds.extend(raw);
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    Ok(Received { n, fds })
}

/// Receive one frame from `fd`, reassembling fragments (see the module docs).
///
/// On `SOCK_SEQPACKET` one `recvmsg` returns one whole message (and the
/// `SCM_RIGHTS` descriptors). On a stream socket the remainder is read with
/// `read_exact`; the transport script uses seqpacket, tests may use a stream.
pub fn read_frame(fd: RawFd) -> io::Result<Frame> {
    RECV_BUF.with(|cell| {
        let mut buf = cell.borrow_mut();
        if buf.len() < HEADER_SIZE + MAX_FRAME {
            buf.resize(HEADER_SIZE + MAX_FRAME, 0);
        }
        read_frame_in(fd, &mut buf)
    })
}

fn read_frame_in(fd: RawFd, buf: &mut [u8]) -> io::Result<Frame> {
    let first = recv_message(fd, buf)?;
    let n = first.n;
    if n < HEADER_SIZE {
        close_fds(&first.fds);
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("short frame ({n} bytes)"),
        ));
    }
    let (mut f, dsize, osize) = decode_header(buf[..HEADER_SIZE].try_into().expect("header"));
    let fragmented = f.ty & F_FRAG != 0;
    if fragmented {
        f.ty &= !F_FRAG;
        let total = dsize.saturating_add(osize);
        if total > MAX_TXN || total <= MAX_SINGLE || n - HEADER_SIZE > total {
            close_fds(&first.fds);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("bad fragmented frame ({total} bytes, first chunk {})", n - HEADER_SIZE),
            ));
        }
        let mut acc = Vec::with_capacity(total);
        acc.extend_from_slice(&buf[HEADER_SIZE..n]);
        while acc.len() < total {
            let next = recv_message(fd, buf)?;
            close_fds(&next.fds);
            if next.n < HEADER_SIZE {
                close_fds(&first.fds);
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "short fragment",
                ));
            }
            let (cont, csize, _) = decode_header(buf[..HEADER_SIZE].try_into().expect("header"));
            if cont.ty != F_FRAG_NEXT
                || next.n - HEADER_SIZE != csize
                || acc.len() + csize > total
            {
                close_fds(&first.fds);
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "fragment out of sequence",
                ));
            }
            acc.extend_from_slice(&buf[HEADER_SIZE..next.n]);
        }
        f.offs = acc.split_off(dsize);
        f.data = acc;
        f.fds = first.fds;
        return Ok(f);
    }
    let total = HEADER_SIZE + dsize + osize;
    if total > buf.len() {
        close_fds(&first.fds);
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("oversized frame ({total} bytes)"),
        ));
    }
    if total > n {
        // Stream fallback: finish the frame with plain reads.
        use std::io::Read;
        let mut rest = vec![0u8; total - n];
        let mut stream = unsafe {
            <std::os::unix::net::UnixStream as std::os::fd::FromRawFd>::from_raw_fd(libc::dup(fd))
        };
        stream.read_exact(&mut rest)?;
        buf[n..total].copy_from_slice(&rest);
    }
    f.data = buf[HEADER_SIZE..HEADER_SIZE + dsize].to_vec();
    f.offs = buf[HEADER_SIZE + dsize..total].to_vec();
    f.fds = first.fds;
    Ok(f)
}

fn close_fds(fds: &[RawFd]) {
    for &fd in fds {
        if fd >= 0 {
            unsafe { libc::close(fd) };
        }
    }
}

/// Close the descriptors a frame carries.
///
/// Frames own their descriptors: [`read_frame`] receives a copy through
/// `SCM_RIGHTS`, and [`crate::peer::frame_from_parcel`] duplicates the ones a
/// reply `Parcel` owns (the parcel is dropped long before `write_frame` runs).
/// Call this once the frame has been handled/written, or the peer leaks one fd
/// per fd-carrying transaction.
pub fn close_frame_fds(f: &Frame) {
    for &fd in &f.fds {
        if fd >= 0 {
            unsafe { libc::close(fd) };
        }
    }
}

/// Create a listening `SOCK_SEQPACKET` unix socket at `path`.
pub fn listen(path: &str) -> io::Result<RawFd> {
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut sa: libc::sockaddr_un = mem::zeroed();
        sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
        let bytes = path.as_bytes();
        if bytes.len() >= sa.sun_path.len() {
            libc::close(fd);
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "socket path too long",
            ));
        }
        for (i, b) in bytes.iter().enumerate() {
            sa.sun_path[i] = *b as libc::c_char;
        }
        let len = (mem::size_of::<libc::sa_family_t>() + bytes.len() + 1) as libc::socklen_t;
        if libc::bind(fd, &sa as *const _ as *const libc::sockaddr, len) != 0 {
            let e = io::Error::last_os_error();
            libc::close(fd);
            return Err(e);
        }
        if libc::listen(fd, 4) != 0 {
            let e = io::Error::last_os_error();
            libc::close(fd);
            return Err(e);
        }
        Ok(fd)
    }
}

/// Who the kernel says is on the other end of an accepted socket.
///
/// `pid` is the peer process's pid **in this process's pid namespace**, which
/// is what `ps`, `SO_PEERCRED` and a `ProcessRecord.pid` all report on the
/// host — the guest's own `getpid()` is a namespace-local number because the
/// sandbox unshares the pid namespace (`acos-art`'s bwrap set). `uid` is the
/// *host* uid, which a `--unshare-user` sandbox maps the app's uid onto
/// (1000 = `SYSTEM_UID`), so it is never the app's uid; the app's uid comes
/// from the activity manager's `ProcessRecord` (see `Peer::caller_identity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PeerCred {
    /// Peer pid in the host's pid namespace.
    pub pid: i32,
    /// Peer uid as the kernel sees it (the sandbox's mapped uid).
    pub uid: u32,
    /// Peer gid as the kernel sees it.
    pub gid: u32,
}

/// `getsockopt(SOL_SOCKET, SO_PEERCRED)` on `fd`.
pub fn peer_cred(fd: RawFd) -> io::Result<PeerCred> {
    // SAFETY: `ucred` is the kernel's own struct for this option and the
    // length is passed in and checked on return; `fd` is a live socket (the
    // caller accepted it).
    let mut cred: libc::ucred = unsafe { mem::zeroed() };
    let mut len = mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast::<libc::c_void>(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PeerCred {
        pid: cred.pid,
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// Accept one connection.
pub fn accept(fd: RawFd) -> io::Result<RawFd> {
    loop {
        let c = unsafe { libc::accept(fd, std::ptr::null_mut(), std::ptr::null_mut()) };
        if c >= 0 {
            return Ok(c);
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack_chars(c: [u8; 4]) -> u32 {
        u32::from_be_bytes(c)
    }

    #[test]
    fn special_transaction_codes_match_ibinder_b_pack_chars() {
        assert_eq!(PING_TRANSACTION, pack_chars(*b"_PNG"));
        assert_eq!(INTERFACE_TRANSACTION, pack_chars(*b"_NTF"));
    }

    #[test]
    fn header_is_48_bytes_and_round_trips() {
        let f = Frame {
            ty: F_REQ,
            seq: 7,
            code: 73,
            flags: 0,
            target: 0x2_0000_0001,
            data: vec![1, 2, 3, 4],
            offs: vec![0, 0, 0, 0, 0, 0, 0, 0],
            fds: vec![],
            sender_pid: 0,
            sender_euid: 0,
        };
        let h = encode_header(&f);
        assert_eq!(h.len(), 48);
        let (g, d, o) = decode_header(&h);
        assert_eq!(
            (g.ty, g.seq, g.code, g.target),
            (F_REQ, 7, 73, 0x2_0000_0001)
        );
        assert_eq!((d, o), (4, 8));
    }

    /// BINDERPID: the sender identity lives in the header's last 8 bytes, in
    /// exactly the place the v3 header called `reserved`. The byte offsets are
    /// asserted literally, because the C driver reads the same struct field by
    /// field and a reordering would be invisible to a round-trip test that
    /// encoded and decoded with the same code.
    #[test]
    fn the_sender_identity_is_the_headers_last_eight_bytes() {
        let f = Frame::plain(F_TXN, 1, 2, 0, 3, Vec::new()).sent_by(4242, 10192);
        let h = encode_header(&f);
        assert_eq!(&h[40..44], &4242u32.to_le_bytes());
        assert_eq!(&h[44..48], &10192u32.to_le_bytes());
        // The bytes before them are untouched: data/offsets sizes are zero here.
        assert_eq!(&h[24..40], &[0u8; 16]);
        let (g, _, _) = decode_header(&h);
        assert_eq!((g.sender_pid, g.sender_euid), (4242, 10192));
    }

    /// A v3 header's last 8 bytes were `reserved` = zero, so it decodes as an
    /// unknown sender rather than a fabricated identity.
    #[test]
    fn a_v3_header_decodes_as_an_unknown_sender() {
        let mut h = encode_header(&Frame::plain(F_TXN, 1, 2, 0, 3, Vec::new()));
        h[40..48].fill(0);
        let (g, _, _) = decode_header(&h);
        assert_eq!((g.sender_pid, g.sender_euid), (0, 0));
    }

    #[test]
    fn the_sender_survives_the_socket() {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        let (a, b) = UnixStream::pair().unwrap();
        let f = Frame::plain(F_TXN, 9, 4, 0, 0x7, vec![1, 2]).sent_by(31337, 1000);
        write_frame(a.as_raw_fd(), &f).unwrap();
        let g = read_frame(b.as_raw_fd()).unwrap();
        assert_eq!((g.sender_pid, g.sender_euid), (31337, 1000));
        assert_eq!(g.data, vec![1, 2]);
    }

    #[test]
    fn object_offsets_decode() {
        let f = Frame {
            offs: 16u64
                .to_le_bytes()
                .into_iter()
                .chain(40u64.to_le_bytes())
                .collect(),
            ..Default::default()
        };
        assert_eq!(f.object_offsets(), vec![16, 40]);
    }

    #[test]
    fn frames_round_trip_over_a_unix_socket() {
        use std::os::unix::net::UnixStream;
        let (a, b) = UnixStream::pair().unwrap();
        use std::os::fd::AsRawFd;
        let f = Frame::plain(F_REQ, 1, 5, 0, 0x2_0000_0002, vec![9, 8, 7, 6]);
        write_frame(a.as_raw_fd(), &f).unwrap();
        let g = read_frame(b.as_raw_fd()).unwrap();
        assert_eq!(
            (g.ty, g.seq, g.code, g.target, g.data),
            (F_REQ, 1, 5, 0x2_0000_0002, vec![9, 8, 7, 6])
        );
    }

    #[test]
    fn hello_names_the_process_and_round_trips_over_a_socket() {
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        let (a, b) = UnixStream::pair().unwrap();
        let f = Frame::hello(3, "dev.acos.fixtures.counter");
        write_frame(a.as_raw_fd(), &f).unwrap();
        let g = read_frame(b.as_raw_fd()).unwrap();
        assert_eq!(g.ty, F_HELLO);
        assert_eq!(
            g.hello_of(),
            Some((3, "dev.acos.fixtures.counter".to_string()))
        );
        // A normal transaction is never mistaken for a handshake.
        let req = Frame::plain(F_REQ, 1, 5, 0, 0, vec![1]);
        assert_eq!(req.hello_of(), None);
    }

    #[test]
    fn a_hello_name_is_bounded() {
        let f = Frame::hello(1, &"n".repeat(MAX_PROCESS_NAME * 4));
        assert_eq!(f.data.len(), MAX_PROCESS_NAME);
    }
}

#[cfg(test)]
mod fragment_tests {
    use super::*;

    fn pair() -> (RawFd, RawFd) {
        let mut fds = [0 as RawFd; 2];
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        assert_eq!(rc, 0);
        (fds[0], fds[1])
    }

    fn frame(data: usize, offs: usize) -> Frame {
        let mut f = Frame::plain(
            F_TXN,
            7,
            9,
            0,
            0x1234,
            (0..data).map(|i| (i % 251) as u8).collect(),
        );
        f.offs = (0..offs).map(|i| (i % 13) as u8).collect();
        f.sender_pid = 11;
        f.sender_euid = 12;
        f
    }

    fn roundtrip(data: usize, offs: usize) -> Frame {
        let (a, b) = pair();
        let sent = frame(data, offs);
        let writer = std::thread::spawn(move || {
            write_frame(a, &sent).expect("write");
            a
        });
        let got = read_frame(b).expect("read");
        let a = writer.join().expect("writer");
        unsafe {
            libc::close(a);
            libc::close(b);
        }
        got
    }

    #[test]
    fn frames_of_every_size_up_to_the_limit_round_trip() {
        for (data, offs) in [
            (0, 0),
            (1000, 16),
            (MAX_SINGLE, 0),
            (MAX_SINGLE + 1, 0),
            (FRAG_CHUNK * 2, 24),
            (315 * 1024, 8),
            (MAX_TXN - 64, 64),
        ] {
            let got = roundtrip(data, offs);
            let want = frame(data, offs);
            assert_eq!(
                (got.ty, got.seq, got.code, got.target),
                (F_TXN, 7, 9, 0x1234)
            );
            assert_eq!((got.sender_pid, got.sender_euid), (11, 12));
            assert_eq!(got.data, want.data, "data {data}+{offs}");
            assert_eq!(got.offs, want.offs, "offsets {data}+{offs}");
        }
    }

    #[test]
    fn a_frame_above_the_binder_buffer_is_refused_not_truncated() {
        let (a, b) = pair();
        let err = write_frame(a, &frame(MAX_TXN, 8)).expect_err("too large");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        unsafe {
            libc::close(a);
            libc::close(b);
        }
    }

    #[test]
    fn descriptors_ride_on_the_first_fragment() {
        let (a, b) = pair();
        let mut sent = frame(400 * 1024, 8);
        let mut pipe = [0 as RawFd; 2];
        assert_eq!(unsafe { libc::pipe(pipe.as_mut_ptr()) }, 0);
        sent.fds = vec![pipe[0]];
        let writer = std::thread::spawn(move || {
            write_frame(a, &sent).expect("write");
            a
        });
        let got = read_frame(b).expect("read");
        let a = writer.join().expect("writer");
        assert_eq!(got.fds.len(), 1);
        close_frame_fds(&got);
        unsafe {
            libc::close(pipe[0]);
            libc::close(pipe[1]);
            libc::close(a);
            libc::close(b);
        }
    }
}
