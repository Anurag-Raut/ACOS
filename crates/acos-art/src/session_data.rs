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

/// Host-side root of a Session's private emulated volume.
///
/// It is a sibling of the Session's `/data/app-data` root so mounting the
/// package-scoped view never exposes the package tree (or a sibling package)
/// through `/storage/emulated/0`.
pub fn storage_root_for(app_data: &Path) -> PathBuf {
    let name = app_data
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    app_data.with_file_name(format!("{name}.storage"))
}

/// Host-side private software-keystore vault for a Session's app-data root.
///
/// The vault is a sibling of `app_data`, never a child: the guest sandbox binds
/// `app_data` at `/data/app-data`, so this directory is outside every guest
/// mount, Landlock rule and run-directory crash retention. It is created lazily
/// with mode `0700` by the `security.keystore` owner service and contains only
/// `0600` files.
pub fn keystore_vault_root_for(app_data: &Path) -> PathBuf {
    let name = app_data
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    app_data.with_file_name(format!("{name}.keystore-vault"))
}

pub fn validate_package_name(package: &str) -> io::Result<()> {
    if package.is_empty()
        || package.len() > 255
        || package.starts_with('.')
        || package == "."
        || package == ".."
        || !package
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid package name {package:?}"),
        ));
    }
    Ok(())
}

pub fn remove_session_path(path: &Path) -> io::Result<()> {
    let path_result = remove_tree(path);
    let storage_result = remove_tree(&storage_root_for(path));
    let vault_result = remove_tree(&keystore_vault_root_for(path));
    let owner_result = remove_file_if_exists(&owner_path(path));
    path_result?;
    storage_result?;
    vault_result?;
    owner_result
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
    storage: PathBuf,
    armed: bool,
}

/// A package-scoped private emulated storage tree provisioned under the
/// Session's storage root. Newly created directories are removed on drop unless
/// [`PackageStorage::commit`] is called, so a failed launcher build leaves no
/// partial view behind.
#[derive(Debug)]
pub struct PackageStorage {
    pub view_root: PathBuf,
    pub files: PathBuf,
    pub cache: PathBuf,
    created: Vec<PathBuf>,
    committed: bool,
}

impl PackageStorage {
    pub fn commit(mut self) -> Self {
        self.committed = true;
        self
    }
}

impl Drop for PackageStorage {
    fn drop(&mut self) {
        if !self.committed {
            rollback_created_dirs(&self.created);
        }
    }
}

fn rollback_created_dirs(created: &[PathBuf]) {
    for path in created.iter().rev() {
        let _ = fs::remove_dir(path);
    }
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
        validate_owned_private_root(&root)?;
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid session path {}", path.display()),
                )
            })?
            .to_string();
        let storage = storage_root_for(&path);
        if clear_existing {
            remove_tree(&path)?;
            remove_file_if_exists(&owner_path(&path))?;
            remove_tree(&storage)?;
            remove_tree(&keystore_vault_root_for(&path))?;
        }
        let path = create_new_private_child(&root, &name)?;
        if let Err(error) = write_owner(&path, tag) {
            let _ = remove_tree(&path);
            let _ = remove_file_if_exists(&owner_path(&path));
            return Err(error);
        }
        let storage_name = storage
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid storage path {}", storage.display()),
                )
            })?
            .to_string();
        let mut created = Vec::new();
        let storage = match ensure_private_child(&root, &storage_name, true, &mut created) {
            Ok(storage) => storage,
            Err(error) => {
                let _ = remove_tree(&path);
                let _ = remove_file_if_exists(&owner_path(&path));
                rollback_created_dirs(&created);
                return Err(error);
            }
        };
        let data = SessionData {
            path,
            storage,
            armed: true,
        };
        fs::set_permissions(&data.path, fs::Permissions::from_mode(0o700))?;
        validate_owned_private_root(&data.path)?;
        Ok(data)
    }

    pub fn migrate_to(old: &Path, new: PathBuf, tag: &str) -> io::Result<Self> {
        validate_owned_private_root(old)?;
        let old_storage = storage_root_for(old);
        let new_storage = storage_root_for(&new);
        let old_vault = keystore_vault_root_for(old);
        let new_vault = keystore_vault_root_for(&new);
        remove_tree(&new)?;
        remove_tree(&new_storage)?;
        remove_tree(&new_vault)?;
        fs::rename(old, &new)?;
        if old_storage.exists() {
            fs::rename(&old_storage, &new_storage)?;
        }
        if old_vault.exists() {
            fs::rename(&old_vault, &new_vault)?;
        }
        let _ = remove_file_if_exists(&owner_path(old));
        let _ = remove_file_if_exists(&owner_path(&new));
        Self::attach(new, tag)
    }

    pub fn attach(path: PathBuf, tag: &str) -> io::Result<Self> {
        validate_owned_private_root(&path)?;
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no parent directory", path.display()),
            )
        })?;
        let storage = storage_root_for(&path);
        let storage_name = storage
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid storage path {}", storage.display()),
                )
            })?
            .to_string();
        let mut created = Vec::new();
        let storage = ensure_private_child(parent, &storage_name, false, &mut created)?;
        if let Err(error) = write_owner(&path, tag) {
            rollback_created_dirs(&created);
            return Err(error);
        }
        Ok(SessionData {
            path,
            storage,
            armed: true,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn storage_path(&self) -> &Path {
        &self.storage
    }

    pub fn clear_contents(&self) -> io::Result<()> {
        remove_tree(&self.path)?;
        remove_tree(&self.storage)?;
        remove_tree(&keystore_vault_root_for(&self.path))?;
        let parent = self.path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} has no parent directory", self.path.display()),
            )
        })?;
        let name = self
            .path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid session path {}", self.path.display()),
                )
            })?;
        let storage_name = self
            .storage
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid storage path {}", self.storage.display()),
                )
            })?;
        create_new_private_child(parent, name)?;
        let mut created = Vec::new();
        if let Err(error) = ensure_private_child(parent, storage_name, true, &mut created) {
            let _ = remove_tree(&self.path);
            rollback_created_dirs(&created);
            return Err(error);
        }
        fs::set_permissions(&self.path, fs::Permissions::from_mode(0o700))?;
        validate_owned_private_root(&self.path)
    }

    pub fn remove(mut self) -> io::Result<()> {
        self.armed = false;
        let path_result = remove_tree(&self.path);
        let storage_result = remove_tree(&self.storage);
        let vault_result = remove_tree(&keystore_vault_root_for(&self.path));
        let owner_result = remove_file_if_exists(&owner_path(&self.path));
        path_result?;
        storage_result?;
        vault_result?;
        owner_result
    }
}

impl Drop for SessionData {
    fn drop(&mut self) {
        if self.armed {
            let _ = remove_tree(&self.path);
            let _ = remove_tree(&self.storage);
            let _ = remove_tree(&keystore_vault_root_for(&self.path));
            let _ = remove_file_if_exists(&owner_path(&self.path));
        }
    }
}

/// Provision the package-scoped view under the Session's private emulated
/// volume:
///
/// ```text
/// <app_data>.storage/<package>/Android/data/<package>/{files,cache}
/// ```
///
/// Only that package view is mounted into the guest, so a sibling package is
/// unreachable even read-only. Every component is created/opened without
/// following symlinks and must be a 0700 directory owned by this user.
pub fn provision_package_storage(app_data: &Path, package: &str) -> io::Result<PackageStorage> {
    validate_package_name(package)?;
    validate_owned_private_root(app_data)?;
    let parent = app_data.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no parent directory", app_data.display()),
        )
    })?;
    let storage = storage_root_for(app_data);
    let storage_name = storage
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid storage path {}", storage.display()),
            )
        })?
        .to_string();
    let mut created = Vec::new();
    let result = (|| -> io::Result<PackageStorage> {
        let storage_root = ensure_private_child(parent, &storage_name, false, &mut created)?;
        let package_root = ensure_private_child(&storage_root, package, true, &mut created)?;
        let android = ensure_private_child(&package_root, "Android", true, &mut created)?;
        let data = ensure_private_child(&android, "data", true, &mut created)?;
        let app = ensure_private_child(&data, package, true, &mut created)?;
        let files = ensure_private_child(&app, "files", true, &mut created)?;
        let cache = ensure_private_child(&app, "cache", true, &mut created)?;
        Ok(PackageStorage {
            view_root: package_root,
            files,
            cache,
            created: Vec::new(),
            committed: false,
        })
    })();
    match result {
        Ok(mut storage) => {
            storage.created = created;
            Ok(storage)
        }
        Err(error) => {
            rollback_created_dirs(&created);
            Err(error)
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
        let file_name = entry.file_name().to_string_lossy().into_owned();
        let is_vault = file_name.ends_with(".keystore-vault");
        if let Some(base_name) = file_name
            .strip_suffix(".storage")
            .or_else(|| file_name.strip_suffix(".keystore-vault"))
        {
            let base = root.join(base_name);
            if base.exists() {
                // The normal base-directory branch owns this Session's
                // cleanup and removes its storage and owner together.
                continue;
            }
            // Interrupted cleanup can leave only `.storage`/`.keystore-vault`
            // and `.owner`. A live owner still protects them; a dead owner is
            // stale immediately. Without an owner file, require the age gate.
            let owner = owner_path(&base);
            let stale = if owner.is_file() {
                !dir_owner_is_live(&base)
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
                        // Keep a dead owner marker until every orphan sibling
                        // (storage and vault) for this Session is gone, so the
                        // second sibling sees the same dead-owner decision.
                        if !storage_root_for(&base).exists()
                            && !keystore_vault_root_for(&base).exists()
                        {
                            let _ = remove_file_if_exists(&owner);
                        }
                        removed += 1;
                    }
                    Err(error) => {
                        if is_vault {
                            eprintln!(
                                "acos-art: janitor could not remove a stale session vault: {error}"
                            );
                        } else {
                            eprintln!(
                                "acos-art: janitor could not remove session storage {}: {error}",
                                path.display()
                            );
                        }
                    }
                }
            }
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
            let storage = storage_root_for(&path);
            let vault = keystore_vault_root_for(&path);
            match remove_tree(&path) {
                Ok(()) => {
                    if let Err(error) = remove_tree(&storage) {
                        eprintln!(
                            "acos-art: janitor could not remove session storage {}: {error}",
                            storage.display()
                        );
                    }
                    if let Err(error) = remove_tree(&vault) {
                        eprintln!(
                            "acos-art: janitor could not remove a stale session vault: {error}"
                        );
                    }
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

fn validate_private_child_mode(path: &Path, fd: RawFd) -> io::Result<()> {
    let mode = fd_mode(fd)?;
    if mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} has group/other permissions {mode:o}", path.display()),
        ));
    }
    Ok(())
}

/// Create or open one owned private child directory without following
/// symlinks. Newly created paths are pushed to `created` for rollback.
fn ensure_private_child(
    parent: &Path,
    name: &str,
    parent_must_be_private: bool,
    created: &mut Vec<PathBuf>,
) -> io::Result<PathBuf> {
    if parent_must_be_private {
        validate_owned_private_root(parent)?;
    } else {
        validate_owned_dir(parent)?;
    }
    let pfd = open_dir_nofollow(parent)?;
    let cname = c_name(name)?;
    let path = parent.join(name);
    let child = match open_dir_at(pfd.as_raw_fd(), name) {
        Ok(fd) => fd,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let rc = unsafe { libc::mkdirat(pfd.as_raw_fd(), cname.as_ptr(), 0o700) };
            if rc != 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
            } else {
                created.push(path.clone());
            }
            open_dir_at(pfd.as_raw_fd(), name)?
        }
        Err(error) => return Err(error),
    };
    validate_private_child_mode(&path, child.as_raw_fd())?;
    Ok(path)
}

/// Create a brand-new private child directory under a private parent without
/// following symlinks; an existing entry is an error.
fn create_new_private_child(parent: &Path, name: &str) -> io::Result<PathBuf> {
    validate_owned_private_root(parent)?;
    let pfd = open_dir_nofollow(parent)?;
    let cname = c_name(name)?;
    let path = parent.join(name);
    let rc = unsafe { libc::mkdirat(pfd.as_raw_fd(), cname.as_ptr(), 0o700) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let child = open_dir_at(pfd.as_raw_fd(), name)?;
    validate_private_child_mode(&path, child.as_raw_fd())?;
    Ok(path)
}

pub fn create_dir_nofollow(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let mut created = Vec::new();
    ensure_private_child(parent, name, true, &mut created)
}

/// Create the separate device-protected data directory for `package`.
pub fn create_device_protected_dir(app_data: &Path, package: &str) -> io::Result<PathBuf> {
    let root = create_dir_nofollow(app_data, ".device-protected")?;
    create_dir_nofollow(&root, package)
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
        let live_storage = storage_root_for(&live);
        let dead_storage = storage_root_for(&dead);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&live_storage)
            .unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dead_storage)
            .unwrap();
        fs::write(live_storage.join("keep"), b"x").unwrap();
        fs::write(dead_storage.join("gone"), b"x").unwrap();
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
        // Orphan storage sibling, old enough to be swept, and a fresh one.
        let old_orphan = root.join("orphan-old.storage");
        let new_orphan = root.join("orphan-new.storage");
        for orphan in [&old_orphan, &new_orphan] {
            fs::DirBuilder::new().mode(0o700).create(orphan).unwrap();
        }
        let old = SystemTime::now()
            .checked_sub(Duration::from_secs(300))
            .unwrap();
        fs::File::open(&old_orphan)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(sweep_stale_sessions_at(&dir).unwrap(), 2);
        assert!(live.is_dir(), "live owner data must stay");
        assert!(live_storage.is_dir(), "live session storage must stay");
        assert!(live_storage.join("keep").is_file());
        assert!(!dead.exists(), "dead owner data must be swept");
        assert!(!dead_storage.exists(), "dead owner storage must be swept");
        assert!(!owner_path(&dead).exists());
        assert!(!old_orphan.exists(), "old orphan storage must be swept");
        assert!(new_orphan.is_dir(), "fresh orphan storage must stay");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sweeper_removes_orphan_storage_with_dead_owner_and_keeps_live_owner() {
        let dir = scratch("sweep-orphan-owner");
        let root = dir.join("session-data");
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let dead_base = root.join("dead-orphan");
        let live_base = root.join("live-orphan");
        let dead_storage = storage_root_for(&dead_base);
        let dead_vault = keystore_vault_root_for(&dead_base);
        let live_storage = storage_root_for(&live_base);
        let live_vault = keystore_vault_root_for(&live_base);
        for path in [&dead_storage, &dead_vault, &live_storage, &live_vault] {
            fs::DirBuilder::new().mode(0o700).create(path).unwrap();
            fs::write(path.join("record"), b"x").unwrap();
        }
        let start = process_start(std::process::id()).unwrap();
        fs::write(
            owner_path(&dead_base),
            format!(
                "pid={}\nstart=not-the-same\ntag=dead-orphan\n",
                std::process::id()
            ),
        )
        .unwrap();
        fs::write(
            owner_path(&live_base),
            format!(
                "pid={}\nstart={start}\ntag=live-orphan\n",
                std::process::id()
            ),
        )
        .unwrap();
        // No base directory exists for either Session: an interrupted cleanup
        // removed app-data before removing `.owner` and storage.
        assert!(!dead_base.exists());
        assert!(!live_base.exists());
        assert_eq!(sweep_stale_sessions_at(&dir).unwrap(), 2);
        assert!(
            !dead_storage.exists() && !dead_vault.exists(),
            "dead-owner orphan storage and vault must be swept"
        );
        assert!(
            !owner_path(&dead_base).exists(),
            "dead-owner orphan marker must be swept with its storage"
        );
        assert!(
            live_storage.is_dir() && live_vault.is_dir(),
            "live-owner orphan storage and vault must stay"
        );
        assert!(
            owner_path(&live_base).is_file(),
            "live-owner orphan marker must stay"
        );
        assert!(!dead_base.exists() && !live_base.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    fn plant_keystore_vault(session_path: &Path) -> PathBuf {
        let vault = keystore_vault_root_for(session_path);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&vault)
            .unwrap();
        let record = vault.join("0000000000000001.key");
        fs::write(&record, b"vault-record").unwrap();
        fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(vault
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".keystore-vault"));
        vault
    }

    #[test]
    fn sweeper_removes_dead_and_orphan_keystore_vaults() {
        let dir = scratch("sweep-vault");
        let root = dir.join("session-data");
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let live = root.join("live");
        let dead = root.join("dead");
        fs::DirBuilder::new().mode(0o700).create(&live).unwrap();
        fs::DirBuilder::new().mode(0o700).create(&dead).unwrap();
        let live_vault = keystore_vault_root_for(&live);
        let dead_vault = keystore_vault_root_for(&dead);
        for vault in [&live_vault, &dead_vault] {
            fs::DirBuilder::new().mode(0o700).create(vault).unwrap();
            fs::write(vault.join("record.key"), b"x").unwrap();
        }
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
        let old_orphan = root.join("orphan-old.keystore-vault");
        let new_orphan = root.join("orphan-new.keystore-vault");
        for orphan in [&old_orphan, &new_orphan] {
            fs::DirBuilder::new().mode(0o700).create(orphan).unwrap();
            fs::write(orphan.join("record.key"), b"x").unwrap();
        }
        let old = SystemTime::now()
            .checked_sub(Duration::from_secs(300))
            .unwrap();
        fs::File::open(&old_orphan)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(sweep_stale_sessions_at(&dir).unwrap(), 2);
        assert!(live.is_dir(), "live session data must stay");
        assert!(
            live_vault.is_dir() && live_vault.join("record.key").is_file(),
            "live session vault must stay"
        );
        assert!(!dead.exists(), "dead owner data must be swept");
        assert!(!dead_vault.exists(), "dead owner vault must be swept");
        assert!(!old_orphan.exists(), "old orphan vault must be swept");
        assert!(new_orphan.is_dir(), "fresh orphan vault must stay");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keystore_vault_is_removed_by_app_reset_remove_and_drop() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("vault-lifecycle");
        let previous = std::env::var_os("ACOS_ART_DATA");
        std::env::set_var("ACOS_ART_DATA", &dir);
        let root = sessions_root().unwrap();

        let a = SessionData::create_at(root.join("session-a"), "a", true).unwrap();
        let a_vault = plant_keystore_vault(a.path());
        assert_eq!(a_vault, keystore_vault_root_for(a.path()));
        assert_eq!(a_vault.parent(), a.path().parent());
        assert!(!a_vault.starts_with(a.path()));
        a.clear_contents().unwrap();
        assert!(a.path().is_dir() && a.storage_path().is_dir());
        assert!(
            !a_vault.exists(),
            "app/data reset (`clear_contents`) must clear the keystore vault"
        );
        let a_vault = plant_keystore_vault(a.path());
        let a_path = a.path().to_path_buf();
        a.remove().unwrap();
        assert!(!a_path.exists());
        assert!(!a_vault.exists(), "session remove must clear the keystore vault");

        let b = SessionData::create_at(root.join("session-b"), "b", true).unwrap();
        let b_vault = plant_keystore_vault(b.path());
        let b_path = b.path().to_path_buf();
        drop(b);
        assert!(!b_path.exists());
        assert!(!b_vault.exists(), "dropping SessionData must clear the keystore vault");

        // A fresh create with clear_existing=false preserves an existing vault
        // sibling; create_at(..., true) clears it before recreating the Session.
        let c_path = root.join("session-c");
        let c_vault = plant_keystore_vault(&c_path);
        let c = SessionData::create_at(c_path.clone(), "c", false).unwrap();
        assert!(
            c_vault.is_dir() && c_vault.join("0000000000000001.key").is_file(),
            "non-clearing create must preserve the vault"
        );
        let attached = SessionData::attach(c_path.clone(), "c2").unwrap();
        assert!(
            c_vault.is_dir(),
            "attaching to an existing Session must preserve the vault"
        );
        drop(attached);
        drop(c);
        assert!(!c_vault.exists(), "dropping the Session clears the vault");

        let d_path = root.join("session-d");
        let d_vault = plant_keystore_vault(&d_path);
        let d = SessionData::create_at(d_path.clone(), "d", true).unwrap();
        assert!(
            !d_vault.exists(),
            "create_at(clear_existing=true) must clear a stale vault"
        );
        drop(d);

        match previous {
            Some(value) => std::env::set_var("ACOS_ART_DATA", value),
            None => std::env::remove_var("ACOS_ART_DATA"),
        }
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

    #[test]
    fn package_storage_is_nofollow_scoped_and_rolls_back_uncommitted() {
        let dir = scratch("package-storage");
        let parent = dir.join("data");
        fs::DirBuilder::new().mode(0o700).create(&parent).unwrap();
        let app_data = parent.join("app-data");
        fs::DirBuilder::new().mode(0o700).create(&app_data).unwrap();
        let outside = dir.join("outside");
        fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();

        let uncommitted = provision_package_storage(&app_data, "com.example.a").unwrap();
        let storage_root = storage_root_for(&app_data);
        assert!(uncommitted.view_root.is_dir());
        assert!(uncommitted.files.is_dir());
        assert!(uncommitted.cache.is_dir());
        let mode = fs::metadata(&uncommitted.files).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        drop(uncommitted);
        assert!(
            !storage_root.exists(),
            "uncommitted provisioning must roll back created dirs"
        );

        let committed = provision_package_storage(&app_data, "com.example.a")
            .unwrap()
            .commit();
        assert!(committed.view_root.is_dir());
        assert_eq!(
            committed.view_root,
            storage_root.join("com.example.a")
        );
        drop(committed);
        assert!(
            storage_root.join("com.example.a").is_dir(),
            "committed provisioning must remain"
        );

        for bad in ["", ".", "..", "a/b", "has space", "bad\\slash", "bad:colon"] {
            assert!(
                provision_package_storage(&app_data, bad).is_err(),
                "bad package {bad:?} must be refused"
            );
        }
        // A symlink planted where the package view belongs must fail without
        // touching its target, and must not leave a partial package tree.
        symlink(&outside, storage_root.join("com.link")).unwrap();
        assert!(provision_package_storage(&app_data, "com.link").is_err());
        assert!(!outside.join("Android").exists());
        // A symlink deeper in the chain fails and rolls back earlier dirs.
        let deep_root = storage_root.join("com.deep");
        fs::DirBuilder::new().mode(0o700).create(&deep_root).unwrap();
        symlink(&outside, deep_root.join("Android")).unwrap();
        assert!(provision_package_storage(&app_data, "com.deep").is_err());
        assert!(!outside.join("data").exists());
        assert!(
            !deep_root.join("data").exists(),
            "partial tree after a failed chain must roll back"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_data_creates_distinct_roots_attaches_storage_and_resets_cleanly() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("session-storage");
        let previous = std::env::var_os("ACOS_ART_DATA");
        std::env::set_var("ACOS_ART_DATA", &dir);
        let root = sessions_root().unwrap();
        let a = SessionData::create_at(root.join("session-a"), "a", true).unwrap();
        let b = SessionData::create_at(root.join("session-b"), "b", true).unwrap();
        assert_ne!(a.path(), b.path());
        assert_ne!(a.storage_path(), b.storage_path());
        assert_eq!(a.storage_path(), storage_root_for(a.path()));
        assert!(a.storage_path().is_dir());
        assert!(b.storage_path().is_dir());
        fs::write(a.path().join("app-file"), b"a").unwrap();
        fs::write(b.path().join("app-file"), b"b").unwrap();
        fs::write(a.storage_path().join("media"), b"a").unwrap();
        fs::write(b.storage_path().join("media"), b"b").unwrap();

        a.clear_contents().unwrap();
        assert!(a.path().is_dir());
        assert!(a.storage_path().is_dir());
        assert!(!a.path().join("app-file").exists());
        assert!(!a.storage_path().join("media").exists());
        assert_eq!(fs::read(b.path().join("app-file")).unwrap(), b"b");
        assert_eq!(fs::read(b.storage_path().join("media")).unwrap(), b"b");

        let b_path = b.path().to_path_buf();
        let b_storage = b.storage_path().to_path_buf();
        b.remove().unwrap();
        assert!(!b_path.exists());
        assert!(!b_storage.exists());
        assert!(!owner_path(&b_path).exists());

        let a_path = a.path().to_path_buf();
        let a_storage = a.storage_path().to_path_buf();
        drop(a);
        assert!(!a_path.exists());
        assert!(!a_storage.exists());

        let c_path = create_new_private_child(&root, "session-c").unwrap();
        let attached = SessionData::attach(c_path.clone(), "c").unwrap();
        assert_eq!(attached.storage_path(), storage_root_for(&c_path));
        assert!(attached.storage_path().is_dir());
        drop(attached);
        assert!(!c_path.exists());
        assert!(!storage_root_for(&c_path).exists());

        match previous {
            Some(value) => std::env::set_var("ACOS_ART_DATA", value),
            None => std::env::remove_var("ACOS_ART_DATA"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_at_refuses_symlinked_storage_sibling_without_following() {
        let _env = crate::ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = scratch("session-storage-link");
        let previous = std::env::var_os("ACOS_ART_DATA");
        std::env::set_var("ACOS_ART_DATA", &dir);
        let root = sessions_root().unwrap();
        let path = root.join("linked");
        let outside = dir.join("outside");
        fs::DirBuilder::new().mode(0o700).create(&outside).unwrap();
        symlink(&outside, storage_root_for(&path)).unwrap();
        let error = SessionData::create_at(path.clone(), "t", false)
            .err()
            .expect("symlinked storage sibling must be refused");
        assert!(
            error.kind() == io::ErrorKind::PermissionDenied
                || error.raw_os_error() == Some(libc::ELOOP)
                || error.raw_os_error() == Some(libc::ENOTDIR),
            "{error}"
        );
        assert!(!path.exists(), "failed creation must not leave the session root");
        assert!(!owner_path(&path).exists());
        assert!(outside.is_dir());
        match previous {
            Some(value) => std::env::set_var("ACOS_ART_DATA", value),
            None => std::env::remove_var("ACOS_ART_DATA"),
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
