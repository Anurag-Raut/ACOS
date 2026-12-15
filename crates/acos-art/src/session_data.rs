use std::ffi::CString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

static SEQ: AtomicU64 = AtomicU64::new(0);

pub fn data_root() -> io::Result<PathBuf> {
    if let Some(raw) = std::env::var_os("ACOS_ART_DATA") {
        if !raw.is_empty() {
            return Ok(PathBuf::from(raw));
        }
    }
    crate::repo_root()
        .map(|root| root.join(".cache/art/data"))
        .map_err(|error| io::Error::other(error.to_string()))
}

pub fn sessions_root_at(data: &Path) -> PathBuf {
    data.join("session-data")
}

pub fn sessions_root() -> io::Result<PathBuf> {
    ensure_sessions_root_at(&data_root()?)
}

pub fn zygote_data_name(key_dir: &str, tag: u32) -> String {
    format!("zygote-{key_dir}-{tag}")
}

pub fn zygote_data_path(key_dir: &str, tag: u32) -> io::Result<PathBuf> {
    Ok(sessions_root()?.join(zygote_data_name(key_dir, tag)))
}

pub fn remove_session_path(path: &Path) -> io::Result<()> {
    remove_tree(path)?;
    remove_file_if_exists(&owner_path(path))
}

pub fn ensure_sessions_root_at(data: &Path) -> io::Result<PathBuf> {
    let root = sessions_root_at(data);
    match fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)
    {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    validate_owned_dir(&root)?;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    Ok(root)
}

pub fn validate_owned_dir(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a directory", path.display()),
        ));
    }
    let uid = unsafe { libc::geteuid() };
    if meta.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is owned by uid {}, expected {uid}",
                path.display(),
                meta.uid()
            ),
        ));
    }
    Ok(())
}

pub fn validate_owned_private_root(path: &Path) -> io::Result<()> {
    validate_owned_dir(path)?;
    let mode = fs::symlink_metadata(path)?.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} has group/other permissions {mode:o}", path.display()),
        ));
    }
    Ok(())
}

pub fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn remove_file_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn owner_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| format!("s{}", std::process::id()));
    path.with_file_name(format!("{name}.owner"))
}

fn process_start(pid: u32) -> Option<String> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let i = stat.rfind(')')?;
    stat[i + 2..]
        .split_whitespace()
        .nth(19)
        .map(str::to_string)
}

fn write_owner(path: &Path, tag: &str) -> io::Result<()> {
    let start = process_start(std::process::id()).unwrap_or_default();
    let owner = owner_path(path);
    let temp = owner.with_file_name(format!(
        ".{}.{}.tmp",
        owner
            .file_name()
            .map(|v| v.to_string_lossy().into_owned())
            .unwrap_or_default(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let text = format!(
        "pid={}\nstart={}\ntag={}\n",
        std::process::id(),
        start,
        tag
    );
    fs::write(&temp, text)?;
    if let Err(error) = fs::rename(&temp, &owner) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

pub fn dir_owner_is_live(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(owner_path(path)) else {
        return false;
    };
    let mut pid = 0u32;
    let mut start = String::new();
    for line in text.lines() {
        if let Some(value) = line.strip_prefix("pid=") {
            pid = value.trim().parse().unwrap_or(0);
        } else if let Some(value) = line.strip_prefix("start=") {
            start = value.trim().to_string();
        }
    }
    if pid == 0 || start.is_empty() {
        return false;
    }
    process_start(pid).is_some_and(|now_start| now_start == start)
}

pub struct SessionData {
    path: PathBuf,
    tag: String,
    armed: bool,
}

impl SessionData {
    pub fn create(tag: &str) -> io::Result<Self> {
        let root = sessions_root()?;
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = root.join(format!("{}-{seq}", std::process::id()));
        Self::create_at(path, tag, true)
    }

    pub fn create_at(path: PathBuf, tag: &str, clear_existing: bool) -> io::Result<Self> {
        let root = sessions_root()?;
        if path.parent() != Some(root.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is outside {}", path.display(), root.display()),
            ));
        }
        if clear_existing {
            remove_tree(&path)?;
            remove_file_if_exists(&owner_path(&path))?;
        }
        fs::DirBuilder::new().mode(0o700).create(&path)?;
        let mut data = SessionData {
            path,
            tag: tag.to_string(),
            armed: true,
        };
        if let Err(error) = write_owner(&data.path, &data.tag) {
            data.armed = false;
            let _ = remove_tree(&data.path);
            let _ = remove_file_if_exists(&owner_path(&data.path));
            return Err(error);
        }
        fs::set_permissions(&data.path, fs::Permissions::from_mode(0o700))?;
        validate_owned_private_root(&data.path)?;
        Ok(data)
    }

    pub fn attach(path: PathBuf, tag: &str) -> io::Result<Self> {
        validate_owned_private_root(&path)?;
        write_owner(&path, tag)?;
        Ok(SessionData {
            path,
            tag: tag.to_string(),
            armed: true,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn clear_contents(&self) -> io::Result<()> {
        remove_tree(&self.path)?;
        fs::DirBuilder::new().mode(0o700).create(&self.path)?;
        fs::set_permissions(&self.path, fs::Permissions::from_mode(0o700))?;
        validate_owned_private_root(&self.path)
    }

    pub fn remove(mut self) -> io::Result<()> {
        self.armed = false;
        remove_tree(&self.path)?;
        remove_file_if_exists(&owner_path(&self.path))
    }
}

impl Drop for SessionData {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_tree(&self.path);
            let _ = remove_file_if_exists(&owner_path(&self.path));
        }
    }
}

pub fn sweep_stale_sessions_at(data: &Path) -> io::Result<usize> {
    let root = sessions_root_at(data);
    let rd = match fs::read_dir(&root) {
        Ok(rd) => rd,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let mut removed = 0usize;
    let now = SystemTime::now();
    for entry in rd.flatten() {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|value| value == "owner")
        {
            continue;
        }
        if !entry
            .file_type()
            .map(|kind| kind.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let owner = owner_path(&path);
        let stale = if owner.is_file() {
            !dir_owner_is_live(&path)
        } else {
            fs::metadata(&path)
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= Duration::from_secs(60))
        };
        if stale {
            match remove_tree(&path) {
                Ok(()) => {
                    let _ = remove_file_if_exists(&owner);
                    removed += 1;
                }
                Err(error) => eprintln!(
                    "acos-art: janitor could not remove session data {}: {error}",
                    path.display()
                ),
            }
        }
    }
    Ok(removed)
}

fn c_name(name: &str) -> io::Result<CString> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid path component {name:?}"),
        ));
    }
    CString::new(name).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

pub fn open_dir_nofollow(path: &Path) -> io::Result<OwnedFd> {
    let raw = CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let fd = unsafe {
        libc::open(
            raw.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    validate_fd_dir_owned(owned.as_raw_fd())?;
    Ok(owned)
}

pub fn open_dir_at(parent: RawFd, name: &str) -> io::Result<OwnedFd> {
    let cname = c_name(name)?;
    let fd = unsafe {
        libc::openat(
            parent,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    validate_fd_dir_owned(owned.as_raw_fd())?;
    Ok(owned)
}

pub fn create_dir_nofollow(parent: &Path, name: &str) -> io::Result<PathBuf> {
    validate_owned_private_root(parent)?;
    let pfd = open_dir_nofollow(parent)?;
    let cname = c_name(name)?;
    let rc = unsafe { libc::mkdirat(pfd.as_raw_fd(), cname.as_ptr(), 0o700) };
    if rc != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    let child = open_dir_at(pfd.as_raw_fd(), name)?;
    let mode = fd_mode(child.as_raw_fd())?;
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} has group/other permissions {mode:o}",
                parent.join(name).display()
            ),
        ));
    }
    Ok(parent.join(name))
}

pub fn create_dir_nofollow_at(parent: RawFd, name: &str) -> io::Result<OwnedFd> {
    let cname = c_name(name)?;
    let rc = unsafe { libc::mkdirat(parent, cname.as_ptr(), 0o700) };
    if rc != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::AlreadyExists {
            return Err(error);
        }
    }
    open_dir_at(parent, name)
}

fn fd_mode(fd: RawFd) -> io::Result<u32> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(stat.st_mode & 0o777)
}

fn validate_fd_dir_owned(fd: RawFd) -> io::Result<()> {
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "not a directory",
        ));
    }
    let uid = unsafe { libc::geteuid() };
    if stat.st_uid != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("directory is owned by uid {}, expected {uid}", stat.st_uid),
        ));
    }
    Ok(())
}

pub fn read_file_at(dir: RawFd, name: &str) -> io::Result<Vec<u8>> {
    let cname = c_name(name)?;
    let fd = unsafe {
        libc::openat(
            dir,
            cname.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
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
    let mut file = File::from(owned);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn write_file_atomic_at(dir: RawFd, name: &str, bytes: &[u8]) -> io::Result<()> {
    let cname = c_name(name)?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_name = format!(".acos-tmp-{}-{seq}", std::process::id());
    let ctemp = c_name(&temp_name)?;
    let fd = unsafe {
        libc::openat(
            dir,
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
        drop(file);
        if unsafe { libc::renameat(dir, ctemp.as_ptr(), dir, cname.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = unsafe { libc::unlinkat(dir, ctemp.as_ptr(), 0) };
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn scratch(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/session-data-tests");
        let dir = root.join(format!(
            "{}-{}-{name}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        dir
    }

    #[test]
    fn sweeper_removes_dead_owner_and_keeps_live_owner() {
        let dir = scratch("sweep");
        let root = dir.join("session-data");
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let live = root.join("live");
        let dead = root.join("dead");
        fs::DirBuilder::new().mode(0o700).create(&live).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&dead).unwrap();
        let start = process_start(std::process::id()).unwrap();
        fs::write(
            owner_path(&live),
            format!("pid={}\nstart={start}\ntag=live\n", std::process::id()),
        )
        .unwrap();
        fs::write(
            owner_path(&dead),
            format!("pid={}\nstart=not-the-same\ntag=dead\n", std::process::id()),
        )
        .unwrap();
        assert_eq!(sweep_stale_sessions_at(&dir).unwrap(), 1);
        assert!(live.is_dir(), "live owner data must stay");
        assert!(!dead.exists(), "dead owner data must be swept");
        assert!(!owner_path(&dead).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_dir_nofollow_rejects_symlink_and_bad_permissions() {
        let dir = scratch("nofollow");
        let root = dir.join("root");
        let outside = dir.join("outside");
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
        symlink(&outside, root.join("pkg")).unwrap();
        assert!(create_dir_nofollow(&root, "pkg").is_err());
        fs::DirBuilder::new().mode(0o755).create(root.join("wide")).unwrap();
        assert!(create_dir_nofollow(&root, "wide").is_err());
        let ok = create_dir_nofollow(&root, "ok").unwrap();
        assert!(ok.is_dir());
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(validate_owned_private_root(&root).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_at_propagates_removal_errors() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("clear-fail");
        let previous = std::env::var_os("ACOS_ART_DATA");
        std::env::set_var("ACOS_ART_DATA", &dir);
        let root = sessions_root().unwrap();
        let path = root.join("clear-fail");
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        fs::write(path.join("state"), b"x").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o555)).unwrap();
        let error = SessionData::create_at(path.clone(), "t", true)
            .err()
            .expect("removal failure must propagate");
        assert!(
            error.kind() == io::ErrorKind::PermissionDenied
                || error.kind() == io::ErrorKind::Other
                || error.raw_os_error() == Some(libc::EACCES),
            "{error}"
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        match previous {
            Some(value) => std::env::set_var("ACOS_ART_DATA", value),
            None => std::env::remove_var("ACOS_ART_DATA"),
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
