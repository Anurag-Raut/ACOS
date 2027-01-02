//! The FUSE server of `/storage/emulated/0`: the Raydo counterpart of
//! `FuseDaemon.cpp`.
//!
//! Each Guest App Process has its own FUSE mount, so the mount names the caller
//! and every path operation of that process, from Java, libc or a raw syscall,
//! passes the scoped storage rules of [`super::paths`].
//!
//! ```text
//! storage-exec helper        Session Controller
//! open + mount /dev/fuse
//! serve_setup: INIT and the three directories above the package's own directory
//! bind Android/data/<pkg>
//! send the descriptor  --->  SharedMounts (epoll in the peer loop, no thread)
//! exec bwrap                 first request: serve() on its own thread
//! ```
//!
//! The kernel keeps the three setup directories forever, so a process that uses
//! only its own `Android/data/<pkg>` directory never sends a request.

use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{FileType, OFlags};
use rustix::io::Errno;

use super::paths::PathStat;
use super::{SharedStorage, StorageCaller};

const LOOKUP: u32 = 1;
const FORGET: u32 = 2;
const GETATTR: u32 = 3;
const SETATTR: u32 = 4;
const MKNOD: u32 = 8;
const MKDIR: u32 = 9;
const UNLINK: u32 = 10;
const RMDIR: u32 = 11;
const RENAME: u32 = 12;
const OPEN: u32 = 14;
const READ: u32 = 15;
const WRITE: u32 = 16;
const STATFS: u32 = 17;
const RELEASE: u32 = 18;
const FSYNC: u32 = 20;
const FLUSH: u32 = 25;
const INIT: u32 = 26;
const OPENDIR: u32 = 27;
const READDIR: u32 = 28;
const RELEASEDIR: u32 = 29;
const FSYNCDIR: u32 = 30;
const ACCESS: u32 = 34;
const CREATE: u32 = 35;
const DESTROY: u32 = 38;
const BATCH_FORGET: u32 = 42;
const FALLOCATE: u32 = 43;
const RENAME2: u32 = 45;

const HEADER: usize = 40;
const MAX_WRITE: u32 = 128 * 1024;
/// `FUSE_ASYNC_READ | FUSE_ATOMIC_O_TRUNC | FUSE_BIG_WRITES |
/// FUSE_AUTO_INVAL_DATA | FUSE_PARALLEL_DIROPS`. No writeback cache: another
/// process sees a write at once.
const INIT_FLAGS: u32 = 1 | 1 << 3 | 1 << 5 | 1 << 12 | 1 << 18;
const ROOT: u64 = 1;
/// `FOPEN_NOFLUSH`: a close sends no `FLUSH`, which has nothing to do here.
///
/// The Session Controller serves the mount and can hold files of it, because an
/// app sends descriptors in binder calls. When it ends, the kernel closes each
/// file and only then releases `/dev/fuse`. A close that waits for an answer of
/// the process that ends would wait forever, also after `SIGKILL`.
const OPEN_FLAGS: u32 = 1 << 5;
/// How long the kernel keeps the setup directories.
const FOREVER: u64 = 1 << 40;

const FATTR_SIZE: u32 = 1 << 3;
const FATTR_ATIME: u32 = 1 << 4;
const FATTR_MTIME: u32 = 1 << 5;
const FATTR_FH: u32 = 1 << 6;
const FATTR_ATIME_NOW: u32 = 1 << 7;
const FATTR_MTIME_NOW: u32 = 1 << 8;

/// The ids of the mount owner. The kernel maps them to the uid of the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MountIds {
    /// Owner uid in the user namespace of the mount.
    pub uid: u32,
    /// Owner gid in the user namespace of the mount.
    pub gid: u32,
}

/// Little cursor over the body of one request.
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], i32> {
        if self.0.len() < count {
            return Err(code(Errno::INVAL));
        }
        let (head, tail) = self.0.split_at(count);
        self.0 = tail;
        Ok(head)
    }

    fn u32(&mut self) -> Result<u32, i32> {
        Ok(u32::from_ne_bytes(self.take(4)?.try_into().unwrap_or_default()))
    }

    fn u64(&mut self) -> Result<u64, i32> {
        Ok(u64::from_ne_bytes(self.take(8)?.try_into().unwrap_or_default()))
    }

    /// One NUL-terminated name. Shared storage has only UTF-8 names. The kernel
    /// never sends a name that walks, so such a name does not come from it.
    fn name(&mut self) -> Result<&'a str, i32> {
        let end = self
            .0
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(code(Errno::INVAL))?;
        let name = std::str::from_utf8(&self.0[..end]).map_err(|_| code(Errno::PERM))?;
        if matches!(name, "" | "." | "..") || name.contains('/') {
            return Err(code(Errno::INVAL));
        }
        self.0 = &self.0[end + 1..];
        Ok(name)
    }
}

const fn code(error: Errno) -> i32 {
    error.raw_os_error()
}

struct Out(Vec<u8>);

impl Out {
    fn u16(&mut self, value: u16) -> &mut Self {
        self.0.extend_from_slice(&value.to_ne_bytes());
        self
    }

    fn u32(&mut self, value: u32) -> &mut Self {
        self.0.extend_from_slice(&value.to_ne_bytes());
        self
    }

    fn u64(&mut self, value: u64) -> &mut Self {
        self.0.extend_from_slice(&value.to_ne_bytes());
        self
    }

    /// `struct fuse_attr`. FuseDaemon shows `rw-rw----` files and `rwxrws---`
    /// directories, whatever mode the app asked for.
    fn attr(&mut self, stat: &PathStat, ids: MountIds) -> &mut Self {
        let mode = if stat.is_dir { 0o042_770 } else { 0o100_660 };
        self.u64(stat.ino)
            .u64(stat.size.max(0) as u64)
            .u64(stat.blocks.max(0) as u64)
            .u64(stat.atime.0 as u64)
            .u64(stat.mtime.0 as u64)
            .u64(stat.ctime.0 as u64)
            .u32(stat.atime.1 as u32)
            .u32(stat.mtime.1 as u32)
            .u32(stat.ctime.1 as u32)
            .u32(mode)
            .u32(if stat.is_dir { 2 } else { 1 })
            .u32(ids.uid)
            .u32(ids.gid)
            .u32(0)
            .u32(4096)
            .u32(0)
    }

    /// `struct fuse_entry_out`.
    fn entry(&mut self, node: u64, valid: u64, stat: &PathStat, ids: MountIds) -> &mut Self {
        self.u64(node).u64(0).u64(valid).u64(valid).u32(0).u32(0).attr(stat, ids)
    }

    /// `struct fuse_attr_out`.
    fn attr_out(&mut self, valid: u64, stat: &PathStat, ids: MountIds) -> &mut Self {
        self.u64(valid).u32(0).u32(0).attr(stat, ids)
    }

    /// `struct fuse_open_out`.
    fn opened(&mut self, handle: u64) -> &mut Self {
        self.u64(handle).u32(OPEN_FLAGS).u32(0)
    }

    /// `struct fuse_init_out`.
    fn init(&mut self) -> &mut Self {
        self.u32(7).u32(31).u32(MAX_WRITE).u32(INIT_FLAGS).u16(16).u16(12).u32(MAX_WRITE);
        self.u32(1).u16(0).u16(0);
        self.0.resize(self.0.len() + 32, 0);
        self
    }
}

/// The directories that exist without a volume: node 1 is the root, the others
/// are the parents of the package's own directory, which is a bind mount.
fn setup_paths(package: &str) -> [String; 4] {
    [
        String::new(),
        "Android".into(),
        "Android/data".into(),
        format!("Android/data/{package}"),
    ]
}

fn setup_stat(node: u64) -> PathStat {
    let now = now();
    PathStat {
        is_dir: true,
        ino: node,
        mode: 0o770,
        size: 4096,
        blocks: 8,
        atime: now,
        mtime: now,
        ctime: now,
    }
}

fn now() -> (i64, i64) {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or((0, 0), |time| (time.as_secs() as i64, i64::from(time.subsec_nanos())))
}

fn child(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

struct Request<'a> {
    opcode: u32,
    unique: u64,
    node: u64,
    body: Body<'a>,
}

fn parse(buffer: &[u8]) -> Option<Request<'_>> {
    let mut header = Body(buffer);
    let _len = header.u32().ok()?;
    let opcode = header.u32().ok()?;
    let unique = header.u64().ok()?;
    let node = header.u64().ok()?;
    Some(Request {
        opcode,
        unique,
        node,
        body: Body(buffer.get(HEADER..)?),
    })
}

/// Write one reply. `false` when the kernel dropped the request.
fn reply(fd: &OwnedFd, unique: u64, result: Result<&[u8], i32>) -> bool {
    let (error, data) = match result {
        Ok(data) => (0, data),
        Err(error) => (-error, &[][..]),
    };
    let mut head = [0u8; 16];
    head[..4].copy_from_slice(&((16 + data.len()) as u32).to_ne_bytes());
    head[4..8].copy_from_slice(&error.to_ne_bytes());
    head[8..].copy_from_slice(&unique.to_ne_bytes());
    let parts = [std::io::IoSlice::new(&head), std::io::IoSlice::new(data)];
    rustix::io::writev(fd, &parts).is_ok()
}

/// Read the next request. `None` when the mount is gone.
fn next<'a>(fd: &OwnedFd, buffer: &'a mut [u8]) -> Option<&'a [u8]> {
    loop {
        match rustix::io::read(fd, &mut *buffer) {
            Ok(count) => return Some(&buffer[..count]),
            Err(Errno::INTR | Errno::AGAIN | Errno::NOENT) => {}
            Err(_) => return None,
        }
    }
}

/// Answer the requests of the mount setup, in the `storage-exec` helper: the
/// protocol start and the way to the package's own directory. Never returns
/// while the mount lives; the end of the helper's child process ends it.
pub fn serve_setup(fd: &OwnedFd, package: &str, ids: MountIds) {
    let paths = setup_paths(package);
    let mut buffer = vec![0u8; MAX_WRITE as usize + 4096];
    while let Some(request) = next(fd, &mut buffer) {
        let Some(mut request) = parse(request) else {
            continue;
        };
        let mut out = Out(Vec::with_capacity(128));
        let result = match request.opcode {
            INIT => {
                out.init();
                Ok(())
            }
            GETATTR if request.node <= 4 => {
                out.attr_out(FOREVER, &setup_stat(request.node), ids);
                Ok(())
            }
            LOOKUP if request.node < 4 => request.body.name().and_then(|name| {
                let path = child(&paths[request.node as usize - 1], name);
                let node = request.node + 1;
                if paths[node as usize - 1] != path {
                    return Err(code(Errno::NOENT));
                }
                out.entry(node, FOREVER, &setup_stat(node), ids);
                Ok(())
            }),
            FORGET | BATCH_FORGET => continue,
            _ => Err(code(Errno::NOSYS)),
        };
        reply(fd, request.unique, result.map(|()| &out.0[..]));
    }
}

struct Node {
    /// The path, or `None` after the file was deleted.
    path: Option<String>,
    lookups: u64,
}

enum Handle {
    File { node: u64, fd: OwnedFd },
    Dir { entries: Vec<(String, bool, u64)> },
}

struct Server<'a> {
    shared: Arc<Mutex<SharedStorage>>,
    caller: &'a dyn Fn() -> StorageCaller,
    ids: MountIds,
    nodes: HashMap<u64, Node>,
    by_path: HashMap<String, u64>,
    next_node: u64,
    handles: HashMap<u64, Handle>,
    next_handle: u64,
}

/// Serve one mount until its process is gone.
///
/// `caller` answers with the grants of this moment, so a grant or a revoke holds
/// from the next path operation. An open descriptor keeps its access, as on a
/// device. `wake` runs after an operation that queued observer notifications.
pub fn serve(
    fd: &OwnedFd,
    shared: Arc<Mutex<SharedStorage>>,
    package: &str,
    ids: MountIds,
    caller: &dyn Fn() -> StorageCaller,
    wake: &dyn Fn(),
) {
    let mut server = Server {
        shared,
        caller,
        ids,
        nodes: HashMap::new(),
        by_path: HashMap::new(),
        next_node: 5,
        handles: HashMap::new(),
        next_handle: 1,
    };
    for (index, path) in setup_paths(package).into_iter().enumerate() {
        let node = index as u64 + 1;
        server.by_path.insert(path.clone(), node);
        server.nodes.insert(
            node,
            Node {
                path: Some(path),
                lookups: u64::MAX,
            },
        );
    }
    let mut buffer = vec![0u8; MAX_WRITE as usize + 4096];
    let mut out = Out(Vec::new());
    while let Some(request) = next(fd, &mut buffer) {
        let Some(request) = parse(request) else {
            continue;
        };
        let (opcode, unique) = (request.opcode, request.unique);
        out.0.clear();
        let before = server.next_handle;
        let result = server.answer(request, &mut out);
        if matches!(opcode, FORGET | BATCH_FORGET) {
            continue;
        }
        let delivered = reply(fd, unique, result.map(|()| &out.0[..]));
        if !delivered && server.next_handle != before {
            // The caller was killed: the kernel never releases this handle.
            server.handles.remove(&before);
        }
        if server.storage().has_changes() {
            wake();
        }
    }
}

impl Server<'_> {
    fn storage(&self) -> MutexGuard<'_, SharedStorage> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn path(&self, node: u64) -> Result<String, i32> {
        self.nodes
            .get(&node)
            .and_then(|node| node.path.clone())
            .ok_or(code(Errno::NOENT))
    }

    /// The node of a path, with one more kernel reference.
    fn node_of(&mut self, path: &str) -> u64 {
        if let Some(id) = self.by_path.get(path) {
            if let Some(node) = self.nodes.get_mut(id) {
                node.lookups = node.lookups.saturating_add(1);
                return *id;
            }
        }
        let id = self.next_node;
        self.next_node += 1;
        self.by_path.insert(path.to_string(), id);
        self.nodes.insert(
            id,
            Node {
                path: Some(path.to_string()),
                lookups: 1,
            },
        );
        id
    }

    fn forget(&mut self, id: u64, count: u64) {
        let Some(node) = self.nodes.get_mut(&id) else {
            return;
        };
        if node.lookups == u64::MAX {
            return;
        }
        node.lookups = node.lookups.saturating_sub(count);
        if node.lookups == 0 {
            if let Some(path) = self.nodes.remove(&id).and_then(|node| node.path) {
                self.by_path.remove(&path);
            }
        }
    }

    fn deleted(&mut self, path: &str) {
        if let Some(id) = self.by_path.remove(path) {
            if let Some(node) = self.nodes.get_mut(&id) {
                node.path = None;
            }
        }
    }

    fn renamed(&mut self, from: &str, to: &str) {
        self.deleted(to);
        let below = format!("{from}/");
        let moved: Vec<(String, u64)> = self
            .by_path
            .iter()
            .filter(|(path, _)| *path == from || path.starts_with(&below))
            .map(|(path, id)| (path.clone(), *id))
            .collect();
        for (path, id) in moved {
            let new = format!("{to}{}", &path[from.len()..]);
            self.by_path.remove(&path);
            if let Some(node) = self.nodes.get_mut(&id) {
                node.path = Some(new.clone());
            }
            self.by_path.insert(new, id);
        }
    }

    fn add_handle(&mut self, handle: Handle) -> u64 {
        let id = self.next_handle;
        self.next_handle += 1;
        self.handles.insert(id, handle);
        id
    }

    fn file(&self, handle: u64) -> Result<&OwnedFd, i32> {
        match self.handles.get(&handle) {
            Some(Handle::File { fd, .. }) => Ok(fd),
            _ => Err(code(Errno::BADF)),
        }
    }

    /// Answer a lookup of `path`: its node and facts.
    fn entry(&mut self, caller: &StorageCaller, path: &str, out: &mut Out) -> Result<(), i32> {
        if let Some(id) = self.by_path.get(path).filter(|id| **id <= 4) {
            out.entry(*id, FOREVER, &setup_stat(*id), self.ids);
            return Ok(());
        }
        // Names compare without case. One file has one node, so the kernel has
        // one page cache for `a.txt` and `A.TXT`.
        let (stat, stored) = {
            let mut storage = self.storage();
            (storage.stat(caller, path)?, storage.stored_name(path)?)
        };
        let node = self.node_of(&stored);
        out.entry(node, 0, &stat, self.ids);
        Ok(())
    }

    fn attributes(&self, node: u64, handle: Option<u64>) -> Result<PathStat, i32> {
        if node <= 4 {
            return Ok(setup_stat(node));
        }
        // A deleted file that is still open has no path.
        let open = match handle {
            Some(handle) => self.file(handle).ok(),
            None => self.handles.values().find_map(|handle| match handle {
                Handle::File { node: owner, fd } if *owner == node => Some(fd),
                _ => None,
            }),
        };
        match (self.path(node), open) {
            (Ok(path), _) => self.storage().stat(&(self.caller)(), &path),
            (Err(_), Some(fd)) => rustix::fs::fstat(fd)
                .map(|stat| PathStat::from_stat(&stat))
                .map_err(code),
            (Err(error), None) => Err(error),
        }
    }

    /// Answer one request, in the order of the checks of `FuseDaemon.cpp`.
    fn answer(&mut self, request: Request<'_>, out: &mut Out) -> Result<(), i32> {
        let Request {
            opcode,
            node,
            mut body,
            ..
        } = request;
        match opcode {
            INIT => {
                out.init();
            }
            FORGET => {
                let count = body.u64()?;
                self.forget(node, count);
            }
            BATCH_FORGET => {
                let count = body.u32()?;
                body.u32()?;
                for _ in 0..count {
                    let (id, lookups) = (body.u64()?, body.u64()?);
                    self.forget(id, lookups);
                }
            }
            LOOKUP => {
                let path = child(&self.path(node)?, body.name()?);
                self.entry(&(self.caller)(), &path, out)?;
            }
            GETATTR => {
                let flags = body.u32()?;
                body.u32()?;
                let handle = body.u64()?;
                let stat = self.attributes(node, (flags & 1 != 0).then_some(handle))?;
                out.attr_out(if node <= 4 { FOREVER } else { 0 }, &stat, self.ids);
            }
            SETATTR => self.set_attributes(node, &mut body, out)?,
            MKNOD => {
                let mode = body.u32()?;
                body.take(12)?;
                if FileType::from_raw_mode(mode) != FileType::RegularFile {
                    return Err(code(Errno::PERM));
                }
                let path = child(&self.path(node)?, body.name()?);
                let caller = (self.caller)();
                let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL;
                self.storage().open(&caller, &path, flags.bits() as i32)?;
                self.entry(&caller, &path, out)?;
            }
            MKDIR => {
                body.u64()?;
                let path = child(&self.path(node)?, body.name()?);
                let caller = (self.caller)();
                self.storage().mkdir(&caller, &path)?;
                self.entry(&caller, &path, out)?;
            }
            UNLINK | RMDIR => {
                let path = child(&self.path(node)?, body.name()?);
                let caller = (self.caller)();
                let stored = {
                    let mut storage = self.storage();
                    let stored = storage.stored_name(&path)?;
                    if opcode == UNLINK {
                        storage.unlink(&caller, &path)?;
                    } else {
                        storage.rmdir(&caller, &path)?;
                    }
                    stored
                };
                self.deleted(&stored);
            }
            RENAME | RENAME2 => {
                let new_parent = body.u64()?;
                if opcode == RENAME2 && body.u64()? as u32 != 0 {
                    return Err(code(Errno::INVAL));
                }
                let from = child(&self.path(node)?, body.name()?);
                let to = child(&self.path(new_parent)?, body.name()?);
                if from == to {
                    return Ok(());
                }
                if from.eq_ignore_ascii_case("Android") {
                    return Err(code(Errno::ACCESS));
                }
                let caller = (self.caller)();
                let (from, to) = {
                    let mut storage = self.storage();
                    let from = storage.stored_name(&from)?;
                    storage.rename(&caller, &from, &to)?;
                    (from, storage.stored_name(&to)?)
                };
                self.renamed(&from, &to);
            }
            OPEN => {
                let flags = body.u32()?;
                let path = self.path(node)?;
                let fd = self.storage().open(&(self.caller)(), &path, flags as i32)?.fd;
                let handle = self.add_handle(Handle::File { node, fd });
                out.opened(handle);
            }
            CREATE => {
                let flags = body.u32()? | OFlags::CREATE.bits();
                body.take(12)?;
                let path = child(&self.path(node)?, body.name()?);
                let caller = (self.caller)();
                let fd = self.storage().open(&caller, &path, flags as i32)?.fd;
                self.entry(&caller, &path, out)?;
                let node = u64::from_ne_bytes(out.0[..8].try_into().unwrap_or_default());
                let handle = self.add_handle(Handle::File { node, fd });
                out.opened(handle);
            }
            READ => {
                let (handle, offset, size) = (body.u64()?, body.u64()?, body.u32()?);
                let size = size.min(MAX_WRITE) as usize;
                out.0.resize(size, 0);
                let mut read = 0;
                while read < size {
                    let at = offset + read as u64;
                    match rustix::io::pread(self.file(handle)?, &mut out.0[read..], at) {
                        Ok(0) => break,
                        Ok(count) => read += count,
                        Err(Errno::INTR) => {}
                        Err(error) => return Err(code(error)),
                    }
                }
                out.0.truncate(read);
            }
            WRITE => {
                let (handle, offset, size) = (body.u64()?, body.u64()?, body.u32()?);
                body.take(20)?;
                let data = body.take(size as usize)?;
                let mut written = 0;
                while written < data.len() {
                    let at = offset + written as u64;
                    match rustix::io::pwrite(self.file(handle)?, &data[written..], at) {
                        Ok(count) => written += count,
                        Err(Errno::INTR) => {}
                        Err(_) if written > 0 => break,
                        Err(error) => return Err(code(error)),
                    }
                }
                out.u32(written as u32).u32(0);
            }
            RELEASE | RELEASEDIR => {
                let handle = body.u64()?;
                self.handles.remove(&handle);
            }
            FLUSH | FSYNCDIR | DESTROY => {}
            FSYNC => {
                let handle = body.u64()?;
                rustix::fs::fsync(self.file(handle)?).map_err(code)?;
            }
            FALLOCATE => {
                let (handle, offset, length) = (body.u64()?, body.u64()?, body.u64()?);
                let mode = rustix::fs::FallocateFlags::from_bits_retain(body.u32()?);
                rustix::fs::fallocate(self.file(handle)?, mode, offset, length)
                    .map_err(code)?;
            }
            ACCESS => {
                let mask = body.u32()? as i32;
                let path = self.path(node)?;
                self.storage().access(&(self.caller)(), &path, mask)?;
            }
            OPENDIR => {
                let entries = self.directory(node)?;
                let handle = self.add_handle(Handle::Dir { entries });
                out.opened(handle);
            }
            READDIR => {
                let (handle, offset, size) = (body.u64()?, body.u64()?, body.u32()? as usize);
                let Some(Handle::Dir { entries }) = self.handles.get(&handle) else {
                    return Err(code(Errno::BADF));
                };
                for (index, (name, is_dir, ino)) in
                    entries.iter().enumerate().skip(offset as usize)
                {
                    let padded = (name.len() + 7) & !7;
                    if out.0.len() + 24 + padded > size {
                        break;
                    }
                    out.u64(*ino)
                        .u64(index as u64 + 1)
                        .u32(name.len() as u32)
                        .u32(if *is_dir { 4 } else { 8 });
                    out.0.extend_from_slice(name.as_bytes());
                    out.0.resize(out.0.len() + padded - name.len(), 0);
                }
            }
            STATFS => {
                let volume = self.storage().volume()?;
                let stat = rustix::fs::statvfs(&volume).map_err(code)?;
                out.u64(stat.f_blocks)
                    .u64(stat.f_bfree)
                    .u64(stat.f_bavail)
                    .u64(stat.f_files)
                    .u64(stat.f_ffree)
                    .u32(stat.f_bsize as u32)
                    .u32(255)
                    .u32(stat.f_frsize as u32);
                out.0.resize(80, 0);
            }
            // Symbolic and hard links, extended attributes, `ioctl` and `copy`
            // have no operation in `FuseDaemon.cpp`.
            _ => return Err(code(Errno::NOSYS)),
        }
        Ok(())
    }

    /// The names of a directory that the caller may see. A name in `Android/data`
    /// or `Android/obb` that a lookup refuses is left out, as `readdirplus` does.
    fn directory(&self, node: u64) -> Result<Vec<(String, bool, u64)>, i32> {
        let path = self.path(node)?;
        let caller = (self.caller)();
        let mut storage = self.storage();
        let mut entries = vec![(".".to_string(), true, node), ("..".to_string(), true, ROOT)];
        for entry in storage.list(&caller, &path)? {
            let private = path.eq_ignore_ascii_case("Android/data")
                || path.eq_ignore_ascii_case("Android/obb");
            if !private || storage.stat(&caller, &child(&path, &entry.0)).is_ok() {
                entries.push(entry);
            }
        }
        Ok(entries)
    }

    /// `pf_setattr`: size and times. `chmod` and `chown` report success and
    /// change nothing.
    fn set_attributes(&mut self, node: u64, body: &mut Body<'_>, out: &mut Out) -> Result<(), i32> {
        let valid = body.u32()?;
        body.u32()?;
        let (handle, size, _owner) = (body.u64()?, body.u64()?, body.u64()?);
        let (atime, mtime, _ctime) = (body.u64()?, body.u64()?, body.u64()?);
        let (atime_ns, mtime_ns) = (body.u32()?, body.u32()?);
        let handle = (valid & FATTR_FH != 0).then_some(handle);
        let caller = (self.caller)();
        if valid & FATTR_SIZE != 0 {
            match handle.and_then(|handle| self.file(handle).ok()) {
                Some(fd) => rustix::fs::ftruncate(fd, size).map_err(code)?,
                None => {
                    let path = self.path(node)?;
                    self.storage().truncate(&caller, &path, size as i64)?;
                }
            }
        }
        if valid & (FATTR_ATIME | FATTR_MTIME) != 0 {
            let time = |set: u32, to_now: u32, seconds: u64, nanos: u32| {
                (valid & set != 0).then(|| {
                    if valid & to_now != 0 {
                        now()
                    } else {
                        (seconds as i64, i64::from(nanos))
                    }
                })
            };
            let atime = time(FATTR_ATIME, FATTR_ATIME_NOW, atime, atime_ns);
            let mtime = time(FATTR_MTIME, FATTR_MTIME_NOW, mtime, mtime_ns);
            let path = self.path(node)?;
            self.storage().set_times(&caller, &path, atime, mtime)?;
        }
        let stat = self.attributes(node, handle)?;
        out.attr_out(0, &stat, self.ids);
        Ok(())
    }
}

/// Send the descriptor of a mount to the Session Controller.
pub fn send_mount(socket: &std::path::Path, fd: &OwnedFd, ids: MountIds) -> std::io::Result<()> {
    use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    let mut data = [0u8; 8];
    data[..4].copy_from_slice(&ids.uid.to_ne_bytes());
    data[4..].copy_from_slice(&ids.gid.to_ne_bytes());
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fds = [fd.as_fd()];
    control.push(SendAncillaryMessage::ScmRights(&fds));
    rustix::net::sendmsg(
        &stream,
        &[std::io::IoSlice::new(&data)],
        &mut control,
        SendFlags::empty(),
    )?;
    Ok(())
}

/// Receive the descriptor that [`send_mount`] sent. Only a `/dev/fuse`
/// descriptor is taken.
pub fn receive_mount(stream: &std::os::unix::net::UnixStream) -> std::io::Result<(OwnedFd, MountIds)> {
    use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags};
    let mut data = [0u8; 8];
    let mut space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = rustix::net::recvmsg(
        stream,
        &mut [std::io::IoSliceMut::new(&mut data)],
        &mut control,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let fd = control
        .drain()
        .find_map(|message| match message {
            RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
            _ => None,
        })
        .filter(|_| received.bytes == data.len())
        .filter(|fd: &OwnedFd| {
            let device = rustix::fs::stat("/dev/fuse").map(|stat| stat.st_rdev);
            rustix::fs::fstat(fd).map(|stat| stat.st_rdev) == device
        })
        .ok_or_else(|| std::io::Error::other("no mount descriptor arrived"))?;
    let word = |at: usize| u32::from_ne_bytes(data[at..at + 4].try_into().unwrap_or_default());
    Ok((
        fd,
        MountIds {
            uid: word(0),
            gid: word(4),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_walks_is_refused() {
        assert_eq!(Body(b"a.txt\0rest").name(), Ok("a.txt"));
        for name in [&b"\0"[..], b".\0", b"..\0", b"../index.db\0", b"a/b\0", b"open"] {
            assert_eq!(Body(name).name(), Err(code(Errno::INVAL)));
        }
    }

    #[test]
    fn a_descriptor_that_is_not_fuse_is_refused() {
        let (guest, host) = std::os::unix::net::UnixStream::pair().unwrap();
        let root = raydo_test_support::short_scratch_root("RAYDO_TEST_SCRATCH", &[], "raydo-fuse");
        std::fs::create_dir_all(&root).unwrap();
        let socket = root.join(format!("{}.sock", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let ids = MountIds { uid: 0, gid: 0 };
        send_mount(&socket, &OwnedFd::from(guest), ids).unwrap();
        let (stream, _) = listener.accept().unwrap();
        std::fs::remove_file(&socket).unwrap();
        assert!(receive_mount(&stream).is_err());
        drop(host);
    }
}
