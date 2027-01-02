use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use raydo_art::session_data;
use raydo_protocol::app_files::{AppDataPath, AppFile};
use raydo_protocol::provenance::sha256_bytes;

static SEQ: AtomicU64 = AtomicU64::new(0);

pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const READ_INLINE_CAP: usize = 16 * 1024;

pub fn resolve_spec(
    path: &str,
    host_path: &str,
    allowed_roots: &[PathBuf],
) -> Result<AppFile, String> {
    let parsed = AppDataPath::parse(path)?;
    let canonical = raydo_mcp::safety::validate_path(host_path, allowed_roots)
        .map_err(|reason| format!("host_path `{host_path}`: {reason}"))?;
    if !canonical.is_file() {
        return Err(format!("host_path `{host_path}` is not a file"));
    }
    Ok(AppFile {
        path: parsed.as_str().to_string(),
        host_path: canonical.display().to_string(),
    })
}

#[derive(Debug, Clone)]
pub struct PushFacts {
    pub bytes: u64,
    pub sha256: String,
    pub mode: u32,
    pub overwritten: bool,
}

#[derive(Debug, Clone)]
pub struct PullFacts {
    pub bytes: u64,
    pub sha256: String,
    pub host_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct ReadFacts {
    pub bytes: u64,
    pub sha256: String,
    pub mode: u32,
    pub content: Option<String>,
    pub content_omitted: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub struct LsEntry {
    pub name: String,
    pub kind: &'static str,
    pub bytes: u64,
    pub mode: u32,
}

#[derive(Debug, Clone)]
pub struct RemoveFacts {
    pub kind: &'static str,
    pub bytes: u64,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn c_name(name: &str) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(invalid(format!("invalid path component {name:?}")));
    }
    CString::new(name).map_err(|error| invalid(error.to_string()))
}

fn package_dir(app_data: &Path, package: &str) -> io::Result<OwnedFd> {
    let root = session_data::open_dir_nofollow(app_data)?;
    session_data::open_dir_at(root.as_raw_fd(), package)
}

fn stat_at(dir: RawFd, name: &str) -> io::Result<libc::stat> {
    let cname = c_name(name)?;
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, cname.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat)
}

fn open_dir_or_create(parent: RawFd, name: &str, create: bool) -> io::Result<OwnedFd> {
    match session_data::open_dir_at(parent, name) {
        Ok(fd) => Ok(fd),
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            session_data::create_dir_nofollow_at(parent, name)
        }
        Err(error) => Err(error),
    }
}

fn open_dir_chain(package: &OwnedFd, components: &[&str], create: bool) -> io::Result<OwnedFd> {
    let mut current: Option<OwnedFd> = None;
    for component in components {
        let parent = current
            .as_ref()
            .map_or_else(|| package.as_raw_fd(), AsRawFd::as_raw_fd);
        current = Some(open_dir_or_create(parent, component, create)?);
    }
    current.ok_or_else(|| invalid("path must name a directory"))
}

fn open_parent(
    package: &OwnedFd,
    components: &[&str],
    create: bool,
) -> io::Result<(OwnedFd, String)> {
    let (name, dirs) = components
        .split_last()
        .ok_or_else(|| invalid("path must name a file"))?;
    let parent = open_dir_chain(package, dirs, create)?;
    Ok((parent, (*name).to_string()))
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

fn read_host(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid(format!("{} is not a regular file", path.display())));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "{} is {} bytes; the limit is {MAX_FILE_BYTES}",
            path.display(),
            meta.len()
        )));
    }
    clear_nonblock(file.as_raw_fd())?;
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "{} grew past the {MAX_FILE_BYTES} byte limit while it was read",
            path.display()
        )));
    }
    Ok(bytes)
}

fn write_host(path: &Path, bytes: &[u8], overwrite: bool) -> io::Result<()> {
    if !overwrite {
        match fs::symlink_metadata(path) {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already exists; pass overwrite:true", path.display()),
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".raydo-files-{}-{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        if overwrite {
            fs::rename(&temp, path)
        } else {
            fs::hard_link(&temp, path)?;
            fs::remove_file(&temp)
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn write_guest(
    parent: &OwnedFd,
    name: &str,
    bytes: &[u8],
    overwrite: bool,
) -> io::Result<u32> {
    let cname = c_name(name)?;
    if let Ok(stat) = stat_at(parent.as_raw_fd(), name) {
        let kind = stat.st_mode & libc::S_IFMT;
        if kind == libc::S_IFLNK {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{name} is a symlink; symlinks are never followed or replaced"),
            ));
        }
        if kind != libc::S_IFREG {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{name} is not a regular file"),
            ));
        }
        if !overwrite {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{name} already exists; pass overwrite:true"),
            ));
        }
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(".raydo-tmp-{}-{seq}", std::process::id());
    let ctemp = c_name(&temp_name)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            ctemp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut file = File::from(owned);
    let result = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.flush()?;
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            return Err(io::Error::last_os_error());
        }
        drop(file);
        if overwrite {
            if unsafe {
                libc::renameat(
                    parent.as_raw_fd(),
                    ctemp.as_ptr(),
                    parent.as_raw_fd(),
                    cname.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
        } else {
            let linked =
                unsafe { libc::linkat(parent.as_raw_fd(), ctemp.as_ptr(), parent.as_raw_fd(), cname.as_ptr(), 0) };
            let link_error = if linked != 0 {
                Some(io::Error::last_os_error())
            } else {
                None
            };
            let _ = unsafe { libc::unlinkat(parent.as_raw_fd(), ctemp.as_ptr(), 0) };
            if let Some(error) = link_error {
                return Err(error);
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = unsafe { libc::unlinkat(parent.as_raw_fd(), ctemp.as_ptr(), 0) };
    }
    result?;
    fd_mode(parent.as_raw_fd(), &cname)
}

fn fd_mode(dir: RawFd, name: &CString) -> io::Result<u32> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat.st_mode & 0o777)
}

/// Copy one host file into the app's private data directory.
pub fn push(
    app_data: &Path,
    package: &str,
    path: &AppDataPath,
    host_path: &Path,
    overwrite: bool,
) -> io::Result<PushFacts> {
    let bytes = read_host(host_path)?;
    let package = package_dir(app_data, package)?;
    let components = path.components();
    let (parent, name) = open_parent(&package, &components, true)?;
    let existed = stat_at(parent.as_raw_fd(), &name).is_ok();
    let mode = write_guest(&parent, &name, &bytes, overwrite)?;
    Ok(PushFacts {
        bytes: bytes.len() as u64,
        sha256: sha256_bytes(&bytes),
        mode,
        overwritten: existed && overwrite,
    })
}

/// Copy one file out of the app's private data directory to a host path.
pub fn pull(
    app_data: &Path,
    package: &str,
    path: &AppDataPath,
    host_path: &Path,
    overwrite: bool,
) -> io::Result<PullFacts> {
    let facts = read_guest(app_data, package, path)?;
    let bytes = facts.1;
    write_host(host_path, &bytes, overwrite)?;
    Ok(PullFacts {
        bytes: bytes.len() as u64,
        sha256: sha256_bytes(&bytes),
        host_path: host_path.to_path_buf(),
    })
}

fn read_guest(
    app_data: &Path,
    package: &str,
    path: &AppDataPath,
) -> io::Result<(u32, Vec<u8>)> {
    let package = package_dir(app_data, package)?;
    let components = path.components();
    let (parent, name) = open_parent(&package, &components, false)?;
    let cname = c_name(&name)?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(owned.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{name} is not a regular file"),
        ));
    }
    if stat.st_nlink > 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{name} has multiple hard links; hard links are refused"),
        ));
    }
    clear_nonblock(owned.as_raw_fd())?;
    if stat.st_size.max(0) as u64 > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "{name} is {} bytes; the limit is {MAX_FILE_BYTES}",
            stat.st_size
        )));
    }
    let mode = stat.st_mode & 0o777;
    let mut bytes = Vec::with_capacity(stat.st_size.max(0) as usize);
    File::from(owned)
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "{name} grew past the {MAX_FILE_BYTES} byte limit while it was read"
        )));
    }
    Ok((mode, bytes))
}

/// Read one file from the app's private data directory.
pub fn read(app_data: &Path, package: &str, path: &AppDataPath) -> io::Result<ReadFacts> {
    let (mode, bytes) = read_guest(app_data, package, path)?;
    Ok(read_facts(mode, bytes))
}

fn read_facts(mode: u32, bytes: Vec<u8>) -> ReadFacts {
    let (content, content_omitted) = if bytes.len() <= READ_INLINE_CAP {
        match String::from_utf8(bytes.clone()) {
            Ok(text) => (Some(text), None),
            Err(_) => (None, Some("not_utf8")),
        }
    } else {
        (None, Some("too_large"))
    };
    ReadFacts {
        bytes: bytes.len() as u64,
        sha256: sha256_bytes(&bytes),
        mode,
        content,
        content_omitted,
    }
}

/// List one directory inside the app's private data directory.
pub fn list(app_data: &Path, package: &str, path: &AppDataPath) -> io::Result<Vec<LsEntry>> {
    let package = package_dir(app_data, package)?;
    let components = path.components();
    let dir = open_dir_chain(&package, &components, false)?;
    let dir_path = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let mut entries = Vec::new();
    for entry in fs::read_dir(&dir_path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(stat) = stat_at(dir.as_raw_fd(), &name) else {
            continue;
        };
        let kind = match stat.st_mode & libc::S_IFMT {
            libc::S_IFREG => "file",
            libc::S_IFDIR => "dir",
            libc::S_IFLNK => "symlink",
            _ => "other",
        };
        let bytes = if kind == "file" {
            stat.st_size.max(0) as u64
        } else {
            0
        };
        entries.push(LsEntry {
            name,
            kind,
            bytes,
            mode: stat.st_mode & 0o777,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(entries)
}

/// Remove one file or empty directory inside the app's private data directory.
pub fn remove(app_data: &Path, package: &str, path: &AppDataPath) -> io::Result<RemoveFacts> {
    let package = package_dir(app_data, package)?;
    let components = path.components();
    let (parent, name) = open_parent(&package, &components, false)?;
    let stat = stat_at(parent.as_raw_fd(), &name)?;
    let kind = match stat.st_mode & libc::S_IFMT {
        libc::S_IFREG => "file",
        libc::S_IFDIR => "dir",
        libc::S_IFLNK => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{name} is a symlink; refusing to remove it"),
            ))
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{name} is not a file or directory"),
            ))
        }
    };
    let cname = c_name(&name)?;
    let flags = if kind == "dir" {
        libc::AT_REMOVEDIR
    } else {
        0
    };
    if unsafe { libc::unlinkat(parent.as_raw_fd(), cname.as_ptr(), flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(RemoveFacts {
        kind,
        bytes: stat.st_size.max(0) as u64,
    })
}

fn shared_volume(app_data: &Path) -> std::sync::Arc<std::sync::Mutex<raydo_services::shared_storage::SharedStorage>> {
    let root = raydo_art::session_data::storage_root_for(app_data);
    raydo_services::shared_storage::SharedStorage::for_session(&root)
}

fn ensure_shared_directories(
    storage: &mut raydo_services::shared_storage::SharedStorage,
    rel: &str,
) -> io::Result<()> {
    let caller = raydo_services::shared_storage::StorageCaller::shell();
    let Some((parent, _)) = rel.rsplit_once('/') else {
        return Ok(());
    };
    let mut prefix = String::new();
    for part in parent.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(part);
        match storage.mkdir(&caller, &prefix) {
            Ok(()) => {}
            Err(code) if code == libc::EEXIST => {
                if !storage.stat(&caller, &prefix).map(|stat| stat.is_dir).unwrap_or(false) {
                    return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
                }
            }
            Err(code) => return Err(io::Error::from_raw_os_error(code)),
        }
    }
    Ok(())
}

/// Copy one host file into the Session's shared storage volume.
pub fn shared_put(
    app_data: &Path,
    path: &str,
    host_path: &Path,
    overwrite: bool,
) -> io::Result<PushFacts> {
    let bytes = read_host(host_path)?;
    let volume = shared_volume(app_data);
    let caller = raydo_services::shared_storage::StorageCaller::shell();
    let existed = {
        let mut storage = volume.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_shared_directories(&mut storage, path)?;
        storage.stat(&caller, path).is_ok()
    };
    let flags = if overwrite {
        libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC
    } else {
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL
    };
    let opened = volume
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .open(&caller, path, flags)
        .map_err(io::Error::from_raw_os_error)?;
    let mut file = File::from(opened.fd);
    file.write_all(&bytes)?;
    file.flush()?;
    let mode = file.metadata()?.mode() & 0o777;
    drop(file);
    volume
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .refresh_row(path);
    Ok(PushFacts {
        bytes: bytes.len() as u64,
        sha256: sha256_bytes(&bytes),
        mode,
        overwritten: existed && overwrite,
    })
}

/// List one directory of the Session's shared storage volume.
pub fn shared_list(app_data: &Path, path: &str) -> io::Result<Vec<LsEntry>> {
    let volume = shared_volume(app_data);
    let caller = raydo_services::shared_storage::StorageCaller::shell();
    let mut storage = volume.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let listed = storage
        .list(&caller, path)
        .map_err(io::Error::from_raw_os_error)?;
    let mut entries = Vec::with_capacity(listed.len());
    for (name, is_dir, _) in listed {
        let rel = if path.is_empty() {
            name.clone()
        } else {
            format!("{path}/{name}")
        };
        let Ok(stat) = storage.stat(&caller, &rel) else {
            continue;
        };
        entries.push(LsEntry {
            name,
            kind: if is_dir { "dir" } else { "file" },
            bytes: if is_dir { 0 } else { stat.size.max(0) as u64 },
            mode: stat.mode,
        });
    }
    Ok(entries)
}

/// Read one file from the Session's shared storage volume.
pub fn shared_read(app_data: &Path, path: &str) -> io::Result<ReadFacts> {
    let volume = shared_volume(app_data);
    let caller = raydo_services::shared_storage::StorageCaller::shell();
    let opened = volume
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .open(&caller, path, libc::O_RDONLY)
        .map_err(io::Error::from_raw_os_error)?;
    let file = File::from(opened.fd);
    let meta = file.metadata()?;
    let mode = meta.mode() & 0o777;
    if meta.len() > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "{path} is {} bytes; the limit is {MAX_FILE_BYTES}",
            meta.len()
        )));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(invalid(format!(
            "{path} grew past the {MAX_FILE_BYTES} byte limit while it was read"
        )));
    }
    Ok(read_facts(mode, bytes))
}

/// Remove one file or empty directory from the Session's shared storage volume.
pub fn shared_remove(app_data: &Path, path: &str) -> io::Result<RemoveFacts> {
    let volume = shared_volume(app_data);
    let caller = raydo_services::shared_storage::StorageCaller::shell();
    let mut storage = volume.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let stat = storage
        .stat(&caller, path)
        .map_err(io::Error::from_raw_os_error)?;
    if stat.is_dir {
        storage
            .rmdir(&caller, path)
            .map_err(io::Error::from_raw_os_error)?;
        Ok(RemoveFacts {
            kind: "dir",
            bytes: 0,
        })
    } else {
        storage
            .unlink(&caller, path)
            .map_err(io::Error::from_raw_os_error)?;
        Ok(RemoveFacts {
            kind: "file",
            bytes: stat.size.max(0) as u64,
        })
    }
}

/// Seed host files before a guest starts, in order.
pub fn seed(
    app_data: &Path,
    package: &str,
    files: &[AppFile],
) -> io::Result<Vec<PushFacts>> {
    let mut out = Vec::with_capacity(files.len());
    for file in files {
        let path = AppDataPath::parse(&file.path)
            .map_err(|reason| invalid(format!("app_files path `{}`: {reason}", file.path)))?;
        out.push(push(
            app_data,
            package,
            &path,
            Path::new(&file.host_path),
            true,
        )?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[derive(Clone, Copy)]
    enum Op {
        Push,
        Pull,
        Ls,
        Rm,
        Read,
    }

    const ALL_OPS: [Op; 5] = [Op::Push, Op::Pull, Op::Ls, Op::Rm, Op::Read];

    fn call_op(op: Op, dir: &Path, raw_path: &str) -> Result<(), String> {
        let path = AppDataPath::parse(raw_path)?;
        let data = dir.join("data");
        let source = dir.join("source.txt");
        let destination = dir.join("pulled.txt");
        let result = match op {
            Op::Push => push(&data, "pkg", &path, &source, true).map(|_| ()),
            Op::Pull => pull(&data, "pkg", &path, &destination, true).map(|_| ()),
            Op::Ls => list(&data, "pkg", &path).map(|_| ()),
            Op::Rm => remove(&data, "pkg", &path).map(|_| ()),
            Op::Read => read(&data, "pkg", &path).map(|_| ()),
        };
        result.map_err(|error| error.to_string())
    }

    fn mkfifo(path: &Path) {
        let raw = CString::new(path.to_str().expect("utf8 path")).unwrap();
        assert_eq!(unsafe { libc::mkfifo(raw.as_ptr(), 0o600) }, 0);
    }

    fn scratch(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/app-files-tests");
        let dir = root.join(format!(
            "{}-{}-{name}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("data/pkg/files")).unwrap();
        fs::create_dir_all(dir.join("data/pkg/shared_prefs")).unwrap();
        fs::create_dir_all(dir.join("outside")).unwrap();
        fs::set_permissions(&dir.join("data"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&dir.join("data/pkg"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&dir.join("data/pkg/files"), fs::Permissions::from_mode(0o700))
            .unwrap();
        fs::set_permissions(
            &dir.join("data/pkg/shared_prefs"),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        dir
    }

    #[test]
    fn push_pull_round_trip_matches_sha256_and_modes() {
        let dir = scratch("roundtrip");
        let source = dir.join("source.txt");
        fs::write(&source, b"seed me").unwrap();
        let data = dir.join("data");
        let path = AppDataPath::parse("files/nested/seed.txt").unwrap();
        let pushed = push(&data, "pkg", &path, &source, false).unwrap();
        assert_eq!(pushed.bytes, 7);
        assert_eq!(pushed.mode, 0o600);
        assert_eq!(pushed.sha256, sha256_bytes(b"seed me"));
        assert!(data.join("pkg/files/nested/seed.txt").is_file());

        let pulled_path = dir.join("pulled.txt");
        let pulled = pull(&data, "pkg", &path, &pulled_path, false).unwrap();
        assert_eq!(pulled.sha256, pushed.sha256);
        assert_eq!(fs::read(&pulled_path).unwrap(), b"seed me");

        let read = read(&data, "pkg", &path).unwrap();
        assert_eq!(read.content.as_deref(), Some("seed me"));
        assert_eq!(read.sha256, pushed.sha256);

        let entries = list(&data, "pkg", &AppDataPath::parse("files/nested").unwrap()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "seed.txt");
        assert_eq!(entries[0].kind, "file");
        assert_eq!(entries[0].mode, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn overwrite_is_explicit_and_symlinks_are_never_followed() {
        let dir = scratch("overwrite");
        let data = dir.join("data");
        let source = dir.join("source.txt");
        fs::write(&source, b"one").unwrap();
        let path = AppDataPath::parse("shared_prefs/app.xml").unwrap();
        push(&data, "pkg", &path, &source, false).unwrap();
        assert!(push(&data, "pkg", &path, &source, false).is_err());
        fs::write(&source, b"two").unwrap();
        let overwritten = push(&data, "pkg", &path, &source, true).unwrap();
        assert!(overwritten.overwritten);
        assert_eq!(fs::read(data.join("pkg/shared_prefs/app.xml")).unwrap(), b"two");

        let victim = dir.join("outside/victim.xml");
        fs::write(&victim, b"untouched").unwrap();
        fs::remove_file(data.join("pkg/shared_prefs/app.xml")).unwrap();
        symlink(&victim, data.join("pkg/shared_prefs/app.xml")).unwrap();
        assert!(push(&data, "pkg", &path, &source, true).is_err());
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");

        fs::remove_file(data.join("pkg/shared_prefs/app.xml")).unwrap();
        symlink(&dir.join("outside"), data.join("pkg/shared_prefs/link")).unwrap();
        let nested = AppDataPath::parse("shared_prefs/link/app.xml").unwrap();
        assert!(push(&data, "pkg", &nested, &source, true).is_err());
        assert!(!dir.join("outside/app.xml").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rm_removes_files_and_only_empty_directories() {
        let dir = scratch("rm");
        let data = dir.join("data");
        let source = dir.join("source.txt");
        fs::write(&source, b"x").unwrap();
        let path = AppDataPath::parse("files/gone.txt").unwrap();
        push(&data, "pkg", &path, &source, false).unwrap();
        assert_eq!(remove(&data, "pkg", &path).unwrap().kind, "file");
        assert!(!data.join("pkg/files/gone.txt").exists());

        let nested = AppDataPath::parse("files/nested/a.txt").unwrap();
        push(&data, "pkg", &nested, &source, false).unwrap();
        assert!(remove(&data, "pkg", &AppDataPath::parse("files/nested").unwrap()).is_err());
        remove(&data, "pkg", &nested).unwrap();
        assert_eq!(
            remove(&data, "pkg", &AppDataPath::parse("files/nested").unwrap())
                .unwrap()
                .kind,
            "dir"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_op_rejects_traversal_absolute_and_outside_allowlist_paths() {
        let dir = scratch("bad-paths");
        fs::write(dir.join("source.txt"), b"x").unwrap();
        for op in ALL_OPS {
            for bad in [
                "../outside/x",
                "files/../x",
                "/files/x",
                "/etc/passwd",
                "other/x",
                "filesx/x",
                "files//x",
                "files/x/",
            ] {
                assert!(
                    call_op(op, &dir, bad).is_err(),
                    "op {op_index} accepted path {bad}",
                    op_index = op as usize
                );
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_op_rejects_a_leaf_symlink() {
        let dir = scratch("leaf-symlink");
        let data = dir.join("data");
        fs::write(dir.join("source.txt"), b"source").unwrap();
        let victim = dir.join("outside/victim.txt");
        fs::write(&victim, b"untouched").unwrap();
        symlink(&victim, data.join("pkg/files/leaf")).unwrap();
        for op in ALL_OPS {
            assert!(
                call_op(op, &dir, "files/leaf").is_err(),
                "op {} followed a leaf symlink",
                op as usize
            );
        }
        assert_eq!(fs::read(&victim).unwrap(), b"untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_op_rejects_an_intermediate_dir_symlink() {
        let dir = scratch("dir-symlink");
        let data = dir.join("data");
        fs::write(dir.join("source.txt"), b"source").unwrap();
        fs::create_dir_all(dir.join("outside/dir")).unwrap();
        fs::write(dir.join("outside/dir/x.txt"), b"untouched").unwrap();
        symlink(dir.join("outside/dir"), data.join("pkg/files/link")).unwrap();
        for op in ALL_OPS {
            assert!(
                call_op(op, &dir, "files/link/x.txt").is_err(),
                "op {} followed an intermediate symlink",
                op as usize
            );
        }
        assert_eq!(fs::read(dir.join("outside/dir/x.txt")).unwrap(), b"untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_op_rejects_a_package_dir_symlink() {
        let dir = scratch("pkg-symlink");
        let data = dir.join("data");
        fs::write(dir.join("source.txt"), b"source").unwrap();
        fs::create_dir_all(dir.join("outside/pkg/files")).unwrap();
        fs::write(dir.join("outside/pkg/files/x.txt"), b"untouched").unwrap();
        fs::remove_dir_all(data.join("pkg")).unwrap();
        symlink(dir.join("outside/pkg"), data.join("pkg")).unwrap();
        for op in ALL_OPS {
            assert!(
                call_op(op, &dir, "files/x.txt").is_err(),
                "op {} followed the package dir symlink",
                op as usize
            );
        }
        assert_eq!(fs::read(dir.join("outside/pkg/files/x.txt")).unwrap(), b"untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_op_rejects_a_fifo_and_push_rejects_a_host_fifo() {
        let dir = scratch("fifo");
        let data = dir.join("data");
        fs::write(dir.join("source.txt"), b"source").unwrap();
        mkfifo(&data.join("pkg/files/pipe"));
        for op in ALL_OPS {
            assert!(
                call_op(op, &dir, "files/pipe").is_err(),
                "op {} did not reject a FIFO",
                op as usize
            );
        }
        let host_fifo = dir.join("outside/host-pipe");
        mkfifo(&host_fifo);
        let path = AppDataPath::parse("files/from-host").unwrap();
        assert!(push(&data, "pkg", &path, &host_fifo, true).is_err());
        assert!(!data.join("pkg/files/from-host").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_and_pull_reject_hard_links() {
        let dir = scratch("hardlink");
        let data = dir.join("data");
        let source = dir.join("source.txt");
        fs::write(&source, b"shared").unwrap();
        let path = AppDataPath::parse("files/base.txt").unwrap();
        push(&data, "pkg", &path, &source, false).unwrap();
        fs::hard_link(
            data.join("pkg/files/base.txt"),
            data.join("pkg/files/alias.txt"),
        )
        .unwrap();
        let alias = AppDataPath::parse("files/alias.txt").unwrap();
        assert!(read(&data, "pkg", &alias).is_err());
        assert!(pull(&data, "pkg", &alias, &dir.join("pulled.txt"), true).is_err());
        assert!(read(&data, "pkg", &path).is_err());
        assert!(!dir.join("pulled.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pull_without_overwrite_does_not_clobber_an_existing_host_file() {
        let dir = scratch("pull-host-clobber");
        let data = dir.join("data");
        let source = dir.join("source.txt");
        fs::write(&source, b"new").unwrap();
        let path = AppDataPath::parse("files/x.txt").unwrap();
        push(&data, "pkg", &path, &source, false).unwrap();
        let destination = dir.join("existing.txt");
        fs::write(&destination, b"keep").unwrap();
        assert!(pull(&data, "pkg", &path, &destination, false).is_err());
        assert_eq!(fs::read(&destination).unwrap(), b"keep");
        pull(&data, "pkg", &path, &destination, true).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seed_refuses_an_outside_root_before_writing() {
        let dir = scratch("seed");
        let data = dir.join("data");
        let source = dir.join("source.txt");
        fs::write(&source, b"x").unwrap();
        let files = vec![AppFile {
            path: "other/x".to_string(),
            host_path: source.display().to_string(),
        }];
        assert!(seed(&data, "pkg", &files).is_err());
        assert!(!dir.join("other").exists());
        let host_outside = dir.join("outside/seed.xml");
        fs::write(&host_outside, b"x").unwrap();
        let allowed = vec![data.clone()];
        assert!(resolve_spec("shared_prefs/seed.xml", &host_outside.display().to_string(), &allowed).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
