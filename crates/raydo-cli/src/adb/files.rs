//! `adb shell` file commands, shell access to the session's private volumes,
//! and the adb sync (`push`/`pull`) v1 service.

use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::shell::{Output, Shell};
use super::wire::Stream;
use super::{AdbBackend, Device};
use crate::engine::serve::NO_APP;

const MAX_CAT_BYTES: u64 = 64 * 1024 * 1024;
const SYNC_DATA_MAX: usize = 64 * 1024;
const SYNC_PATH_MAX: usize = 1024;

const ID_LSTAT_V1: u32 = u32::from_le_bytes(*b"STAT");
const ID_LSTAT_V2: u32 = u32::from_le_bytes(*b"LST2");
const ID_STAT_V2: u32 = u32::from_le_bytes(*b"STA2");
const ID_LIST_V1: u32 = u32::from_le_bytes(*b"LIST");
const ID_DENT_V1: u32 = u32::from_le_bytes(*b"DENT");
const ID_SEND_V1: u32 = u32::from_le_bytes(*b"SEND");
const ID_RECV_V1: u32 = u32::from_le_bytes(*b"RECV");
const ID_DONE: u32 = u32::from_le_bytes(*b"DONE");
const ID_DATA: u32 = u32::from_le_bytes(*b"DATA");
const ID_OKAY: u32 = u32::from_le_bytes(*b"OKAY");
const ID_FAIL: u32 = u32::from_le_bytes(*b"FAIL");
const ID_QUIT: u32 = u32::from_le_bytes(*b"QUIT");

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// A filesystem entry as adb reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stat {
    pub(super) mode: u32,
    pub(super) size: u64,
    pub(super) mtime: i64,
    pub(super) nlink: u64,
}

impl Stat {
    pub(super) fn is_dir(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFDIR
    }

    pub(super) fn is_file(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFREG
    }
}

/// One listed directory entry.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub(super) name: String,
    pub(super) stat: Stat,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Tmp,
    /// The own `Android/data` directory of the live package.
    Storage { package: String },
    /// The shared storage volume, below this storage root.
    Shared { root: PathBuf },
    Private { package: String },
}

/// A validated path inside one of the session's exposed volumes.
#[derive(Clone, Debug)]
pub(super) struct Location {
    pub(super) base: PathBuf,
    pub(super) rel: Vec<String>,
    pub(super) scope: Scope,
    pub(super) shown: String,
}

impl Location {
    pub(super) fn new(base: PathBuf, rel: Vec<String>, scope: Scope, shown: String) -> Self {
        Self { base, rel, scope, shown }
    }

    pub(super) fn writable(&self) -> bool {
        match &self.scope {
            Scope::Tmp | Scope::Private { .. } => true,
            Scope::Shared { .. } => !(self.rel.len() > 1
                && self.rel[0].eq_ignore_ascii_case("Android")
                && self.rel[1].eq_ignore_ascii_case("data")),
            Scope::Storage { package } => {
                self.rel.len() > 4
                    && self.rel[0] == "Android"
                    && self.rel[1] == "data"
                    && self.rel[2] == *package
                    && matches!(self.rel[3].as_str(), "files" | "cache")
            }
        }
    }

    pub(super) fn child(&self, name: &str) -> Self {
        let mut rel = self.rel.clone();
        rel.push(name.to_string());
        let shown = join_guest(&self.shown, std::slice::from_ref(&name.to_string()));
        Self {
            base: self.base.clone(),
            rel,
            scope: self.scope.clone(),
            shown,
        }
    }

    /// Keep MediaStore in step after a change of the shared volume.
    fn note_change(&self) -> Result<(), String> {
        let Scope::Shared { root } = &self.scope else {
            return Ok(());
        };
        raydo_services::shared_storage::SharedStorage::for_session(root)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .note_change(&self.rel.join("/"))
            .map_err(|error| error.message)
    }

    fn open_base(&self, create: bool) -> io::Result<OwnedFd> {
        match raydo_art::session_data::open_dir_nofollow(&self.base) {
            Ok(fd) => Ok(fd),
            Err(error)
                if create
                    && error.kind() == io::ErrorKind::NotFound
                    && matches!(self.scope, Scope::Private { .. }) =>
            {
                let parent = self.base.parent().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "app data directory is missing")
                })?;
                let name = self.base.file_name().and_then(|name| name.to_str()).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid app data path")
                })?;
                raydo_art::session_data::create_dir_nofollow(parent, name)?;
                raydo_art::session_data::open_dir_nofollow(&self.base)
            }
            Err(error) => Err(error),
        }
    }

    fn open_chain(&self, components: &[String], create: bool) -> io::Result<OwnedFd> {
        let mut current = self.open_base(create)?;
        for component in components {
            let next = match raydo_art::session_data::open_dir_at(current.as_raw_fd(), component) {
                Ok(fd) => fd,
                Err(error)
                    if create && error.kind() == io::ErrorKind::NotFound =>
                {
                    raydo_art::session_data::create_dir_nofollow_at(
                        current.as_raw_fd(),
                        component,
                    )?
                }
                Err(error) => return Err(error),
            };
            current = next;
        }
        Ok(current)
    }

    fn open_dir_io(&self, create: bool) -> io::Result<OwnedFd> {
        self.open_chain(&self.rel, create)
    }

    fn open_parent_io(&self, create: bool) -> io::Result<(OwnedFd, String)> {
        let (name, dirs) = self
            .rel
            .split_last()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EISDIR))?;
        let parent = self.open_chain(dirs, create)?;
        Ok((parent, name.clone()))
    }

    pub(super) fn lstat(&self) -> Result<Option<Stat>, String> {
        let raw = match self.rel.split_last() {
            None => match self.open_base(false) {
                Ok(fd) => Some(fstat_fd(fd.as_raw_fd()).map_err(|error| io_text(&error))?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(io_text(&error)),
            },
            Some((name, dirs)) => match self.open_chain(dirs, false) {
                Ok(parent) => stat_at_opt(parent.as_raw_fd(), name)
                    .map_err(|error| io_text(&error))?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(io_text(&error)),
            },
        };
        Ok(raw.map(|stat| stat_info(&stat)))
    }

    pub(super) fn open_read(&self) -> Result<File, String> {
        if self.rel.is_empty() {
            return Err("Is a directory".into());
        }
        let (parent, name) = self.open_parent_io(false).map_err(|error| io_text(&error))?;
        open_regular_read(parent.as_raw_fd(), &name).map_err(|error| io_text(&error))
    }

    pub(super) fn read_bytes(&self, cap: u64) -> Result<Vec<u8>, String> {
        let mut file = self.open_read()?;
        let meta = file.metadata().map_err(|error| io_text(&error))?;
        if meta.len() > cap {
            return Err(format!("file is {} bytes; the limit is {cap}", meta.len()));
        }
        let mut bytes = Vec::with_capacity(meta.len() as usize);
        Read::by_ref(&mut file)
            .take(cap + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| io_text(&error))?;
        if bytes.len() as u64 > cap {
            return Err(format!("file is larger than the {cap} byte limit"));
        }
        Ok(bytes)
    }

    pub(super) fn list_entries(&self) -> Result<Vec<Entry>, String> {
        let dir = self.open_dir_io(false).map_err(|error| io_text(&error))?;
        let path = format!("/proc/self/fd/{}", dir.as_raw_fd());
        let entries = fs::read_dir(&path).map_err(|error| io_text(&error))?;
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.is_empty() || name == "." || name == ".." {
                continue;
            }
            let Ok(Some(stat)) = stat_at_opt(dir.as_raw_fd(), &name) else {
                continue;
            };
            out.push(Entry { name, stat: stat_info(&stat) });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    fn prepare_write_parent(&self, create_parents: bool) -> Result<(OwnedFd, String), String> {
        if self.rel.is_empty() {
            return Err("Is a directory".into());
        }
        if !self.writable() {
            return Err("Read-only file system".into());
        }
        let (name, dirs) = self.rel.split_last().expect("a non-empty path has a file name");
        let parent = self.open_chain(dirs, create_parents).map_err(|error| io_text(&error))?;
        Ok((parent, name.clone()))
    }

    pub(super) fn write_bytes(
        &self,
        bytes: &[u8],
        mode: u32,
        mtime: Option<u32>,
        create_parents: bool,
    ) -> Result<(), String> {
        let (parent, name) = self.prepare_write_parent(create_parents)?;
        let mut pending = PendingWrite::create(parent, &name).map_err(|error| io_text(&error))?;
        pending.write_all(bytes).map_err(|error| io_text(&error))?;
        pending.commit(&name, mode, mtime).map_err(|error| io_text(&error))?;
        self.note_change()
    }

    pub(super) fn copy_to(&self, destination: &Location) -> Result<(), String> {
        let stat = self.lstat()?.ok_or_else(|| "No such file or directory".to_string())?;
        if !stat.is_file() {
            return Err("not a regular file".into());
        }
        let mut source = self.open_read()?;
        let (parent, name) = destination.prepare_write_parent(false)?;
        let mut pending = PendingWrite::create(parent, &name).map_err(|error| io_text(&error))?;
        io::copy(&mut source, pending.file_mut()).map_err(|error| io_text(&error))?;
        pending
            .commit(&name, stat.mode & 0o777, None)
            .map_err(|error| io_text(&error))?;
        destination.note_change()
    }

    pub(super) fn create_dir(&self, parents: bool) -> Result<(), String> {
        if let Some(stat) = self.lstat()? {
            if parents && stat.is_dir() {
                return Ok(());
            }
            return Err("File exists".into());
        }
        if !self.writable() {
            return Err("Read-only file system".into());
        }
        if self.rel.is_empty() {
            self.open_base(true).map_err(|error| io_text(&error))?;
            return Ok(());
        }
        if parents {
            self.open_dir_io(true).map_err(|error| io_text(&error))?;
            return Ok(());
        }
        let (parent, name) = self.open_parent_io(false).map_err(|error| io_text(&error))?;
        let cname = c_name(&name).map_err(|error| io_text(&error))?;
        if unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o755) } != 0 {
            return Err(io_text(&io::Error::last_os_error()));
        }
        Ok(())
    }

    pub(super) fn remove(&self, recursive: bool, force: bool) -> Result<(), String> {
        let Some(stat) = self.lstat()? else {
            return if force { Ok(()) } else { Err("No such file or directory".into()) };
        };
        if !self.writable() {
            return Err("Read-only file system".into());
        }
        if self.rel.is_empty() {
            return Err("Device or resource busy".into());
        }
        if stat.is_dir() {
            if !recursive {
                return Err("Is a directory".into());
            }
            self.remove_tree()?;
            return self.note_change();
        }
        let (parent, name) = self.open_parent_io(false).map_err(|error| io_text(&error))?;
        let cname = c_name(&name).map_err(|error| io_text(&error))?;
        if unsafe { libc::unlinkat(parent.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
            return Err(io_text(&io::Error::last_os_error()));
        }
        self.note_change()
    }

    fn remove_tree(&self) -> Result<(), String> {
        let entries = self.list_entries()?;
        let dir = self.open_dir_io(false).map_err(|error| io_text(&error))?;
        for entry in entries {
            let child = self.child(&entry.name);
            if entry.stat.is_dir() {
                child.remove_tree()?;
            } else {
                let cname = c_name(&entry.name).map_err(|error| io_text(&error))?;
                if unsafe { libc::unlinkat(dir.as_raw_fd(), cname.as_ptr(), 0) } != 0 {
                    return Err(io_text(&io::Error::last_os_error()));
                }
            }
        }
        let (parent, name) = self.open_parent_io(false).map_err(|error| io_text(&error))?;
        let cname = c_name(&name).map_err(|error| io_text(&error))?;
        if unsafe { libc::unlinkat(parent.as_raw_fd(), cname.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
            return Err(io_text(&io::Error::last_os_error()));
        }
        Ok(())
    }
}

/// One path split into validated components.
pub(super) fn components(raw: &str) -> Result<Vec<String>, String> {
    if raw.is_empty() {
        return Err("empty path".into());
    }
    if raw.contains('\0') {
        return Err("path contains NUL".into());
    }
    let mut parts = Vec::new();
    for part in raw.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err("path contains `..`, which Raydo does not serve".into());
        }
        parts.push(part.to_string());
    }
    Ok(parts)
}

fn resolve(
    device: &Arc<Device>,
    engine: &Arc<dyn AdbBackend>,
    id: &str,
    raw: &str,
    private: Option<&str>,
) -> Result<Location, String> {
    let absolute = raw.starts_with('/');
    let parts = components(raw)?;
    if let Some(package) = private {
        if !absolute {
            let [base, _] = device.data_dirs(package)?;
            let shown = join_guest(&format!("/data/app-data/{package}"), &parts);
            return Ok(Location::new(
                base,
                parts,
                Scope::Private { package: package.to_string() },
                shown,
            ));
        }
    }
    if parts.is_empty() {
        return Err("Raydo sessions do not expose the root file system".into());
    }
    if parts.len() >= 3 && parts[0] == "data" && parts[1] == "local" && parts[2] == "tmp" {
        let rel = parts[3..].to_vec();
        let shown = join_guest("/data/local/tmp", &rel);
        return Ok(Location::new(device.dir.join("tmp"), rel, Scope::Tmp, shown));
    }
    let storage_rest = if parts[0] == "sdcard" {
        Some(&parts[1..])
    } else if parts.len() >= 3 && parts[0] == "storage" && parts[1] == "emulated" && parts[2] == "0"
    {
        Some(&parts[3..])
    } else if parts[0] == "storage" {
        return Err("Raydo sessions expose only /storage/emulated/0".into());
    } else {
        None
    };
    if let Some(rest) = storage_rest {
        let package = engine
            .guest_view(id)
            .map(|guest| guest.package)
            .ok_or_else(|| NO_APP.to_string())?;
        let [_, base] = device.data_dirs(&package)?;
        let rel = rest.to_vec();
        let shown = join_guest("/storage/emulated/0", &rel);
        if rel.len() >= 3 && rel[..2] == ["Android", "data"] && rel[2] == package {
            return Ok(Location::new(base, rel, Scope::Storage { package }, shown));
        }
        let root = base.parent().ok_or("invalid storage path")?.to_path_buf();
        let state = raydo_services::shared_storage::SharedStorage::for_session(&root);
        let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let os_error = |code| io_text(&io::Error::from_raw_os_error(code));
        let volume = state.volume().map_err(os_error)?;
        let stored = state.stored_name(&rel.join("/")).map_err(os_error)?;
        let rel = stored.split('/').filter(|part| !part.is_empty()).map(Into::into).collect();
        return Ok(Location::new(volume, rel, Scope::Shared { root }, shown));
    }
    let private_parts = if parts.len() >= 3 && parts[0] == "data" && parts[1] == "app-data" {
        Some((&parts[2], &parts[3..]))
    } else if parts.len() >= 3 && parts[0] == "data" && parts[1] == "data" {
        Some((&parts[2], &parts[3..]))
    } else if parts.len() >= 4
        && parts[0] == "data"
        && parts[1] == "user"
        && parts[2] == "0"
    {
        Some((&parts[3], &parts[4..]))
    } else {
        None
    };
    if let Some((package, rest)) = private_parts {
        if private != Some(package.as_str()) {
            return Err("Permission denied".into());
        }
        raydo_art::session_data::validate_package_name(package)
            .map_err(|_| "invalid package name".to_string())?;
        let [base, _] = device.data_dirs(package)?;
        let rel = rest.to_vec();
        let shown = join_guest(&format!("/data/app-data/{package}"), &rel);
        return Ok(Location::new(
            base,
            rel,
            Scope::Private { package: package.clone() },
            shown,
        ));
    }
    Err("Raydo session file paths are limited to /data/local/tmp, /sdcard and app data \
         through `run-as`"
        .into())
}

fn join_guest(base: &str, components: &[String]) -> String {
    if components.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{}", components.join("/"))
    }
}

fn c_name(name: &str) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid path component {name:?}"),
        ));
    }
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))
}

fn io_text(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(libc::ENOENT) => "No such file or directory".into(),
        Some(libc::EISDIR) => "Is a directory".into(),
        Some(libc::ENOTDIR) => "Not a directory".into(),
        Some(libc::EEXIST) => "File exists".into(),
        Some(libc::EACCES) => "Permission denied".into(),
        Some(libc::EROFS) => "Read-only file system".into(),
        Some(libc::ENOTEMPTY) => "Directory not empty".into(),
        Some(libc::ELOOP) => "Too many levels of symbolic links".into(),
        Some(libc::ENAMETOOLONG) => "File name too long".into(),
        Some(libc::EBUSY) => "Device or resource busy".into(),
        Some(libc::EXDEV) => "Invalid cross-device link".into(),
        Some(libc::ENOSPC) => "No space left on device".into(),
        Some(libc::EPERM) => "Operation not permitted".into(),
        Some(libc::EINVAL) => "Invalid argument".into(),
        Some(libc::EIO) => "Input/output error".into(),
        _ => error.to_string(),
    }
}

fn fstat_fd(fd: RawFd) -> io::Result<libc::stat> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

fn stat_at_opt(dir: RawFd, name: &str) -> io::Result<Option<libc::stat>> {
    let cname = c_name(name)?;
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, cname.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(None);
        }
        return Err(error);
    }
    Ok(Some(stat))
}

fn stat_info(stat: &libc::stat) -> Stat {
    Stat {
        mode: stat.st_mode as u32,
        size: stat.st_size.max(0) as u64,
        mtime: stat.st_mtime as i64,
        nlink: stat.st_nlink as u64,
    }
}

fn clear_nonblock(fd: RawFd) -> io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if flags & libc::O_NONBLOCK != 0
        && unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_regular_read(parent: RawFd, name: &str) -> io::Result<File> {
    let cname = c_name(name)?;
    let fd = unsafe {
        libc::openat(
            parent,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let stat = fstat_fd(owned.as_raw_fd())?;
    let kind = stat.st_mode & libc::S_IFMT;
    if kind == libc::S_IFDIR {
        return Err(io::Error::from_raw_os_error(libc::EISDIR));
    }
    if kind != libc::S_IFREG {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{name} is not a regular file"),
        ));
    }
    clear_nonblock(owned.as_raw_fd())?;
    Ok(File::from(owned))
}

fn set_fd_meta(fd: RawFd, mode: u32, mtime: Option<u32>) -> io::Result<()> {
    let mode = mode & 0o777;
    if unsafe { libc::fchmod(fd, mode as libc::mode_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if let Some(seconds) = mtime {
        let times = [
            libc::timespec { tv_sec: seconds as libc::time_t, tv_nsec: 0 },
            libc::timespec { tv_sec: seconds as libc::time_t, tv_nsec: 0 },
        ];
        if unsafe { libc::futimens(fd, times.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// A file written beside its target and renamed into place once complete.
struct PendingWrite {
    parent: OwnedFd,
    temp: CString,
    file: Option<File>,
    committed: bool,
}

impl PendingWrite {
    fn create(parent: OwnedFd, name: &str) -> io::Result<Self> {
        c_name(name)?;
        for _ in 0..8 {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let temp_name = format!(".raydo-adb-{}-{seq}", std::process::id());
            let temp = c_name(&temp_name)?;
            let fd = unsafe {
                libc::openat(
                    parent.as_raw_fd(),
                    temp.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600,
                )
            };
            if fd >= 0 {
                let file = unsafe { File::from_raw_fd(fd) };
                return Ok(Self { parent, temp, file: Some(file), committed: false });
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not create a temporary file"))
    }

    fn file_mut(&mut self) -> &mut File {
        self.file.as_mut().expect("the temporary file is open")
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.file_mut().write_all(bytes)
    }

    fn commit(mut self, name: &str, mode: u32, mtime: Option<u32>) -> io::Result<()> {
        let cname = c_name(name)?;
        {
            let file = self.file.as_ref().expect("the temporary file is open");
            set_fd_meta(file.as_raw_fd(), mode, mtime)?;
        }
        self.file.take();
        if unsafe {
            libc::renameat(
                self.parent.as_raw_fd(),
                self.temp.as_ptr(),
                self.parent.as_raw_fd(),
                cname.as_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        self.committed = true;
        Ok(())
    }
}

impl Drop for PendingWrite {
    fn drop(&mut self) {
        if !self.committed {
            let _ = unsafe { libc::unlinkat(self.parent.as_raw_fd(), self.temp.as_ptr(), 0) };
        }
    }
}


pub(super) fn cat(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    cat_run(shell, args, None)
}

pub(super) fn ls(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    ls_run(shell, args, None)
}

pub(super) fn cp(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    cp_run(shell, args, None)
}

pub(super) fn mkdir(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    mkdir_run(shell, args, None)
}

pub(super) fn rm(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    rm_run(shell, args, None)
}

pub(super) fn file(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let operands: Vec<&str> = args
        .iter()
        .copied()
        .filter(|arg| !arg.starts_with('-'))
        .collect();
    if operands.is_empty() {
        return Output::fail("file: missing operand");
    }
    let id = shell.session_id();
    let mut out = Output::default();
    for raw in operands {
        match resolve(shell.device, &shell.engine, &id, raw, None)
            .and_then(|location| location.lstat())
        {
            Ok(Some(stat)) => {
                let desc = if stat.is_dir() {
                    "directory"
                } else if stat.is_file() {
                    "regular file"
                } else {
                    "data"
                };
                out.stdout
                    .extend_from_slice(format!("{raw}: {desc}\n").as_bytes());
            }
            Ok(None) | Err(_) => {
                out.stdout.extend_from_slice(
                    format!("{raw}: cannot open ({raw}): No such file or directory\n").as_bytes(),
                );
            }
        }
    }
    out
}

pub(super) fn run_as(shell: &mut Shell<'_>, args: &[&str]) -> Output {
    let mut rest = args;
    if rest.first() == Some(&"--user") {
        let Some(user) = rest.get(1).copied() else {
            return Output::fail("run-as: --user needs a user");
        };
        if !matches!(user, "0" | "current" | "cur" | "all") {
            return Output::fail(format!("run-as: user {user} does not exist"));
        }
        rest = &rest[2..];
    }
    let Some((package, command)) = rest.split_first() else {
        return Output::fail("run-as: package name required");
    };
    let (installed, debuggable) = {
        let state = shell.device.state();
        match state.packages.iter().find(|candidate| candidate.name == *package) {
            Some(known) => (true, known.debuggable()),
            None => (false, false),
        }
    };
    if !installed {
        return Output::fail(format!("run-as: unknown package: {package}"));
    }
    if !debuggable {
        return Output::fail(format!("run-as: package '{package}' is not debuggable"));
    }
    let Some((name, args)) = command.split_first() else {
        return Output::fail(
            "raydo: run-as needs a command; use `run-as <package> cat <path>` or `ls`",
        );
    };
    let private = Some(*package);
    match *name {
        "cat" => cat_run(shell, args, private),
        "ls" => ls_run(shell, args, private),
        "cp" => cp_run(shell, args, private),
        "mkdir" => mkdir_run(shell, args, private),
        "rm" => rm_run(shell, args, private),
        "pwd" if args.is_empty() => Output::ok(format!("/data/app-data/{package}\n")),
        _ => Output::fail(format!(
            "run-as: unsupported command `{name}`; Raydo run-as supports cat, ls, cp, mkdir and rm"
        )),
    }
}

fn command_error(out: &mut Output, command: &str, raw: &str, reason: impl std::fmt::Display) {
    out.code = 1;
    out.stderr
        .extend_from_slice(format!("{command}: {raw}: {reason}\n").as_bytes());
}

fn cat_run(shell: &mut Shell<'_>, args: &[&str], private: Option<&str>) -> Output {
    let mut files = Vec::new();
    let mut options = true;
    for &arg in args {
        if options && arg == "--" {
            options = false;
            continue;
        }
        if options && arg == "-u" {
            continue;
        }
        if options && arg.starts_with('-') && arg != "-" {
            return Output::fail(format!("cat: unrecognized option '{arg}'"));
        }
        options = false;
        files.push(arg);
    }
    if files.is_empty() {
        let mut bytes = Vec::new();
        loop {
            match shell.io.read_stdin() {
                Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
                Ok(None) => break,
                Err(error) => return Output::fail(format!("cat: {}", io_text(&error))),
            }
        }
        return Output::ok(bytes);
    }
    let id = shell.session_id();
    let mut out = Output::default();
    for raw in files {
        if raw == "-" {
            loop {
                match shell.io.read_stdin() {
                    Ok(Some(chunk)) => out.stdout.extend_from_slice(&chunk),
                    Ok(None) => break,
                    Err(error) => {
                        command_error(&mut out, "cat", raw, io_text(&error));
                        break;
                    }
                }
            }
            continue;
        }
        let bytes = resolve(shell.device, &shell.engine, &id, raw, private)
            .and_then(|location| location.read_bytes(MAX_CAT_BYTES));
        match bytes {
            Ok(bytes) => out.stdout.extend_from_slice(&bytes),
            Err(reason) => command_error(&mut out, "cat", raw, reason),
        }
    }
    out
}

fn ls_run(shell: &mut Shell<'_>, args: &[&str], private: Option<&str>) -> Output {
    let (long, all, mut operands) = match ls_options(args) {
        Ok(parsed) => parsed,
        Err(error) => return Output::fail(error),
    };
    if operands.is_empty() {
        operands.push(if private.is_some() { "." } else { "/" });
    }
    let multiple = operands.len() > 1;
    let id = shell.session_id();
    let mut out = Output::default();
    let mut first = true;
    for raw in operands {
        let location = match resolve(shell.device, &shell.engine, &id, raw, private) {
            Ok(location) => location,
            Err(reason) => {
                command_error(&mut out, "ls", raw, reason);
                continue;
            }
        };
        let stat = match location.lstat() {
            Ok(Some(stat)) => stat,
            Ok(None) => {
                command_error(&mut out, "ls", raw, "No such file or directory");
                continue;
            }
            Err(reason) => {
                command_error(&mut out, "ls", raw, reason);
                continue;
            }
        };
        let entries = if stat.is_dir() {
            match location.list_entries() {
                Ok(entries) => Some(entries),
                Err(reason) => {
                    command_error(&mut out, "ls", raw, reason);
                    continue;
                }
            }
        } else {
            None
        };
        if multiple {
            if !first {
                out.stdout.push(b'\n');
            }
            out.stdout.extend_from_slice(format!("{raw}:\n").as_bytes());
        }
        first = false;
        let mut text = String::new();
        if let Some(entries) = entries {
            for entry in entries {
                if !all && entry.name.starts_with('.') {
                    continue;
                }
                if long {
                    text.push_str(&format_long(&entry.name, &entry.stat));
                } else {
                    text.push_str(&entry.name);
                }
                text.push('\n');
            }
        } else if long {
            text.push_str(&format_long(raw, &stat));
        } else {
            text.push_str(raw);
            text.push('\n');
        }
        out.stdout.extend_from_slice(text.as_bytes());
    }
    out
}

fn ls_options<'a>(args: &'a [&'a str]) -> Result<(bool, bool, Vec<&'a str>), String> {
    let mut long = false;
    let mut all = false;
    let mut operands = Vec::new();
    let mut parse_options = true;
    for &arg in args {
        if parse_options && arg == "--" {
            parse_options = false;
            continue;
        }
        if parse_options && arg.starts_with('-') && arg.len() > 1 {
            for c in arg.chars().skip(1) {
                match c {
                    'l' => long = true,
                    'a' => all = true,
                    '1' => {}
                    _ => return Err(format!("ls: unrecognized option '-{c}'")),
                }
            }
        } else {
            parse_options = false;
            operands.push(arg);
        }
    }
    Ok((long, all, operands))
}

fn format_long(name: &str, stat: &Stat) -> String {
    format!(
        "{} {:>2} shell shell {:>8} {} {}",
        mode_string(stat.mode),
        stat.nlink,
        stat.size,
        super::logcat::local_minute(stat.mtime.max(0) as u64),
        name
    )
}

fn mode_string(mode: u32) -> String {
    let kind = if mode & libc::S_IFMT == libc::S_IFDIR {
        'd'
    } else if mode & libc::S_IFMT == libc::S_IFLNK {
        'l'
    } else if mode & libc::S_IFMT == libc::S_IFREG {
        '-'
    } else {
        '?'
    };
    let mut out = String::with_capacity(10);
    out.push(kind);
    for (bit, letter) in [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ] {
        out.push(if mode & bit != 0 { letter } else { '-' });
    }
    out
}

fn mkdir_run(shell: &mut Shell<'_>, args: &[&str], private: Option<&str>) -> Output {
    let mut parents = false;
    let mut operands = Vec::new();
    let mut parse_options = true;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        i += 1;
        if parse_options && arg == "--" {
            parse_options = false;
            continue;
        }
        if parse_options && arg == "-m" {
            if i < args.len() {
                i += 1;
                continue;
            }
            return Output::fail("mkdir: option '-m' requires an argument");
        }
        if parse_options && arg.starts_with("-m") && arg.len() > 2 {
            continue;
        }
        if parse_options && arg.starts_with('-') && arg.len() > 1 {
            for c in arg.chars().skip(1) {
                match c {
                    'p' => parents = true,
                    _ => return Output::fail(format!("mkdir: unrecognized option '-{c}'")),
                }
            }
        } else {
            operands.push(arg);
        }
    }
    if operands.is_empty() {
        return Output::fail("mkdir: missing operand");
    }
    let id = shell.session_id();
    let mut out = Output::default();
    for raw in operands {
        let result = resolve(shell.device, &shell.engine, &id, raw, private)
            .and_then(|location| location.create_dir(parents));
        if let Err(reason) = result {
            command_error(&mut out, "mkdir", raw, reason);
        }
    }
    out
}

fn rm_run(shell: &mut Shell<'_>, args: &[&str], private: Option<&str>) -> Output {
    let mut recursive = false;
    let mut force = false;
    let mut operands = Vec::new();
    let mut parse_options = true;
    for &arg in args {
        if parse_options && arg == "--" {
            parse_options = false;
            continue;
        }
        if parse_options && arg.starts_with('-') && arg.len() > 1 {
            for c in arg.chars().skip(1) {
                match c {
                    'r' | 'R' => recursive = true,
                    'f' => force = true,
                    _ => return Output::fail(format!("rm: unrecognized option '-{c}'")),
                }
            }
        } else {
            parse_options = false;
            operands.push(arg);
        }
    }
    if operands.is_empty() {
        return if force { Output::default() } else { Output::fail("rm: missing operand") };
    }
    let id = shell.session_id();
    let mut out = Output::default();
    for raw in operands {
        let result = resolve(shell.device, &shell.engine, &id, raw, private)
            .and_then(|location| location.remove(recursive, force));
        if let Err(reason) = result {
            command_error(&mut out, "rm", raw, reason);
        }
    }
    out
}

fn cp_run(shell: &mut Shell<'_>, args: &[&str], private: Option<&str>) -> Output {
    let (recursive, operands) = match cp_options(args) {
        Ok(parsed) => parsed,
        Err(error) => return Output::fail(error),
    };
    let Some((&destination_raw, sources)) = operands.split_last() else {
        return Output::fail("cp: missing destination file operand");
    };
    if sources.is_empty() {
        return Output::fail("cp: missing destination file operand");
    }
    let id = shell.session_id();
    let destination = match resolve(shell.device, &shell.engine, &id, destination_raw, private) {
        Ok(location) => location,
        Err(reason) => return Output::fail(format!("cp: {destination_raw}: {reason}")),
    };
    let destination_is_dir = match destination.lstat() {
        Ok(Some(stat)) => stat.is_dir(),
        Ok(None) => false,
        Err(reason) => return Output::fail(format!("cp: {destination_raw}: {reason}")),
    };
    if sources.len() > 1 && !destination_is_dir {
        return Output::fail(format!("cp: target '{destination_raw}' is not a directory"));
    }
    let mut out = Output::default();
    for &source_raw in sources {
        let target = if destination_is_dir {
            destination.child(basename(source_raw))
        } else {
            destination.clone()
        };
        let result = resolve(shell.device, &shell.engine, &id, source_raw, private)
            .and_then(|source| copy_tree(&source, &target, recursive));
        if let Err(reason) = result {
            command_error(&mut out, "cp", source_raw, reason);
        }
    }
    out
}

fn cp_options<'a>(args: &'a [&'a str]) -> Result<(bool, Vec<&'a str>), String> {
    let mut recursive = false;
    let mut operands = Vec::new();
    let mut parse_options = true;
    for &arg in args {
        if parse_options && arg == "--" {
            parse_options = false;
            continue;
        }
        if parse_options && arg.starts_with('-') && arg.len() > 1 {
            for c in arg.chars().skip(1) {
                match c {
                    'r' | 'R' | 'a' => recursive = true,
                    _ => return Err(format!("cp: unrecognized option '-{c}'")),
                }
            }
        } else {
            parse_options = false;
            operands.push(arg);
        }
    }
    Ok((recursive, operands))
}

fn basename(raw: &str) -> &str {
    let name = raw.trim_end_matches('/').rsplit('/').next().unwrap_or(raw);
    if name.is_empty() || name == "." {
        "root"
    } else {
        name
    }
}

fn copy_tree(source: &Location, destination: &Location, recursive: bool) -> Result<(), String> {
    let stat = source.lstat()?.ok_or_else(|| "No such file or directory".to_string())?;
    if stat.is_dir() {
        if !recursive {
            return Err("omitting directory".into());
        }
        if let Some(existing) = destination.lstat()? {
            if !existing.is_dir() {
                return Err(format!("cannot overwrite non-directory '{}'", destination.shown));
            }
        } else {
            destination
                .create_dir(true)
                .map_err(|reason| format!("{}: {reason}", destination.shown))?;
        }
        for entry in source.list_entries()? {
            let child_source = source.child(&entry.name);
            let child_destination = destination.child(&entry.name);
            copy_tree(&child_source, &child_destination, true)?;
        }
        Ok(())
    } else if stat.is_file() {
        source.copy_to(destination).map_err(|reason| format!("{}: {reason}", destination.shown))
    } else {
        Err("unsupported file type".into())
    }
}

pub(super) fn write(shell: &Shell<'_>, path: &str, bytes: &[u8]) -> Result<(), String> {
    let location = resolve(shell.device, &shell.engine, &shell.session_id(), path, None)
        .map_err(|reason| format!("{path}: {reason}"))?;
    location
        .write_bytes(bytes, 0o644, None, false)
        .map_err(|reason| format!("{path}: {reason}"))
}

pub(super) fn copy_out(shell: &mut Shell<'_>, path: &str, destination: &Path) -> Result<(), String> {
    let location = resolve(shell.device, &shell.engine, &shell.session_id(), path, None)
        .map_err(|reason| format!("{path}: {reason}"))?;
    let mut source = location.open_read().map_err(|reason| format!("{path}: {reason}"))?;
    let mut file = File::create(destination)
        .map_err(|error| format!("{}: {}", destination.display(), io_text(&error)))?;
    io::copy(&mut source, &mut file).map_err(|error| format!("{path}: {}", io_text(&error)))?;
    file.flush().map_err(|error| format!("{}: {}", destination.display(), io_text(&error)))?;
    Ok(())
}


fn sync_fail(stream: &mut Stream, message: &str) -> io::Result<()> {
    let mut frame = Vec::with_capacity(8 + message.len());
    frame.extend_from_slice(&ID_FAIL.to_le_bytes());
    frame.extend_from_slice(&(message.len() as u32).to_le_bytes());
    frame.extend_from_slice(message.as_bytes());
    stream.write_raw(&frame)
}

fn sync_okay(stream: &mut Stream) -> io::Result<()> {
    let mut frame = [0u8; 8];
    frame[..4].copy_from_slice(&ID_OKAY.to_le_bytes());
    stream.write_raw(&frame)
}

/// The sync v1 service: `STAT`, `LIST`, `SEND`, `RECV` and `QUIT`.
pub(super) fn sync(device: &Arc<Device>, stream: &mut Stream) -> io::Result<()> {
    let engine = match device.backend() {
        Ok(engine) => engine,
        Err(error) => {
            let _ = sync_fail(stream, &error);
            return Ok(());
        }
    };
    let id = device.session_id();
    loop {
        let header = match stream.read_exact(8) {
            Ok(header) => header,
            Err(_) => return Ok(()),
        };
        let command = u32::from_le_bytes(header[..4].try_into().expect("4 bytes"));
        let length = u32::from_le_bytes(header[4..].try_into().expect("4 bytes")) as usize;
        if length > SYNC_PATH_MAX {
            let _ = sync_fail(stream, "path too long");
            return Ok(());
        }
        let path = match stream.read_exact(length) {
            Ok(path) => path,
            Err(_) => return Ok(()),
        };
        if command == ID_QUIT {
            return Ok(());
        }
        let Ok(path) = String::from_utf8(path) else {
            let _ = sync_fail(stream, "path is not valid UTF-8");
            return Ok(());
        };
        match command {
            ID_LSTAT_V1 => sync_lstat(stream, device, &engine, &id, &path)?,
            ID_LIST_V1 => {
                if !sync_list(stream, device, &engine, &id, &path)? {
                    return Ok(());
                }
            }
            ID_SEND_V1 => sync_send(stream, device, &engine, &id, &path)?,
            ID_RECV_V1 => {
                if !sync_recv(stream, device, &engine, &id, &path)? {
                    return Ok(());
                }
            }
            ID_LSTAT_V2 | ID_STAT_V2 => {
                let _ = sync_fail(stream, "stat_v2 is not supported by Raydo sessions");
                return Ok(());
            }
            _ => {
                let _ = sync_fail(stream, &format!("unknown sync command 0x{command:08x}"));
                return Ok(());
            }
        }
    }
}

fn sync_lstat(
    stream: &mut Stream,
    device: &Arc<Device>,
    engine: &Arc<dyn AdbBackend>,
    id: &str,
    path: &str,
) -> io::Result<()> {
    let stat = resolve(device, engine, id, path, None).ok().and_then(|location| {
        location.lstat().ok().flatten()
    });
    let (mode, size, mtime) = match stat {
        Some(stat) => (stat.mode, stat.size as u32, stat.mtime as u32),
        None => (0, 0, 0),
    };
    let mut reply = [0u8; 16];
    reply[..4].copy_from_slice(&ID_LSTAT_V1.to_le_bytes());
    reply[4..8].copy_from_slice(&mode.to_le_bytes());
    reply[8..12].copy_from_slice(&size.to_le_bytes());
    reply[12..].copy_from_slice(&mtime.to_le_bytes());
    stream.write_raw(&reply)
}

fn sync_list(
    stream: &mut Stream,
    device: &Arc<Device>,
    engine: &Arc<dyn AdbBackend>,
    id: &str,
    path: &str,
) -> io::Result<bool> {
    let entries = match resolve(device, engine, id, path, None)
        .and_then(|location| location.list_entries())
    {
        Ok(entries) => entries,
        Err(reason) => {
            sync_fail(stream, &format!("{path}: {reason}"))?;
            return Ok(false);
        }
    };
    for entry in entries {
        let name = entry.name.as_bytes();
        let mut frame = Vec::with_capacity(20 + name.len());
        frame.extend_from_slice(&ID_DENT_V1.to_le_bytes());
        frame.extend_from_slice(&entry.stat.mode.to_le_bytes());
        frame.extend_from_slice(&(entry.stat.size as u32).to_le_bytes());
        frame.extend_from_slice(&(entry.stat.mtime as u32).to_le_bytes());
        frame.extend_from_slice(&(name.len() as u32).to_le_bytes());
        frame.extend_from_slice(name);
        stream.write_raw(&frame)?;
    }
    let mut done = [0u8; 20];
    done[..4].copy_from_slice(&ID_DONE.to_le_bytes());
    stream.write_raw(&done)?;
    Ok(true)
}

/// Parse the `SEND` v1 `<path>,<mode>` payload; the mode uses C base-0 numbers.
pub(super) fn sync_send_spec(spec: &str) -> Option<(&str, u32)> {
    let (path, mode) = spec.rsplit_once(',')?;
    let mode = if let Some(hex) = mode.strip_prefix("0x").or_else(|| mode.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()?
    } else if mode.len() > 1 && mode.starts_with('0') {
        u32::from_str_radix(&mode[1..], 8).ok()?
    } else {
        mode.parse::<u32>().ok()?
    };
    Some((path, mode))
}

fn sync_send(
    stream: &mut Stream,
    device: &Arc<Device>,
    engine: &Arc<dyn AdbBackend>,
    id: &str,
    spec: &str,
) -> io::Result<()> {
    let Some((path, mode)) = sync_send_spec(spec) else {
        let message = if spec.contains(',') { "bad mode" } else { "missing , in ID_SEND_V1" };
        sync_fail(stream, message)?;
        return Ok(());
    };
    let mut pending: Option<(PendingWrite, String, Location)> = None;
    let mut failure: Option<String> = None;
    match resolve(device, engine, id, path, None) {
        Err(reason) => failure = Some(format!("{path}: {reason}")),
        Ok(location) => match location.prepare_write_parent(true) {
            Err(reason) => failure = Some(format!("{path}: {reason}")),
            Ok((parent, name)) => match PendingWrite::create(parent, &name) {
                Ok(write) => pending = Some((write, name, location)),
                Err(error) => failure = Some(format!("{path}: {}", io_text(&error))),
            },
        },
    }
    let mtime = loop {
        let header = stream.read_exact(8)?;
        let command = u32::from_le_bytes(header[..4].try_into().expect("4 bytes"));
        let value = u32::from_le_bytes(header[4..].try_into().expect("4 bytes"));
        if command == ID_DATA {
            let size = value as usize;
            if size > SYNC_DATA_MAX {
                let _ = sync_fail(stream, "oversize data message");
                return Ok(());
            }
            let data = stream.read_exact(size)?;
            if failure.is_none() {
                let result = match pending.as_mut() {
                    Some((write, ..)) => write.write_all(&data).map_err(|error| io_text(&error)),
                    None => Ok(()),
                };
                if let Err(error) = result {
                    failure = Some(error);
                    pending = None;
                }
            }
        } else if command == ID_DONE {
            break value;
        } else {
            let _ = sync_fail(stream, "invalid data message");
            return Ok(());
        }
    };
    if let Some(message) = failure {
        let _ = sync_fail(stream, &message);
        return Ok(());
    }
    let Some((write, name, location)) = pending else {
        let _ = sync_fail(stream, "couldn't create file");
        return Ok(());
    };
    if let Err(error) = write.commit(&name, mode, (mtime != 0).then_some(mtime)) {
        let _ = sync_fail(stream, &io_text(&error));
        return Ok(());
    }
    if let Err(message) = location.note_change() {
        let _ = sync_fail(stream, &message);
        return Ok(());
    }
    sync_okay(stream)
}

fn sync_recv(
    stream: &mut Stream,
    device: &Arc<Device>,
    engine: &Arc<dyn AdbBackend>,
    id: &str,
    path: &str,
) -> io::Result<bool> {
    let file = resolve(device, engine, id, path, None).and_then(|location| location.open_read());
    let mut file = match file {
        Ok(file) => file,
        Err(reason) => {
            sync_fail(stream, &format!("{path}: {reason}"))?;
            return Ok(false);
        }
    };
    let mut buffer = [0u8; SYNC_DATA_MAX];
    loop {
        let read = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                let _ = sync_fail(stream, &format!("{path}: {}", io_text(&error)));
                return Ok(false);
            }
        };
        let mut frame = Vec::with_capacity(8 + read);
        frame.extend_from_slice(&ID_DATA.to_le_bytes());
        frame.extend_from_slice(&(read as u32).to_le_bytes());
        frame.extend_from_slice(&buffer[..read]);
        stream.write_raw(&frame)?;
    }
    let mut done = [0u8; 8];
    done[..4].copy_from_slice(&ID_DONE.to_le_bytes());
    stream.write_raw(&done)?;
    Ok(true)
}
