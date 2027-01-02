//! Path operations on the shared volume: what the FUSE daemon answers on a device.
//!
//! Every function takes a path relative to the volume root and returns an
//! `errno`. The order of the checks is the order of the `*ForFuse` methods of
//! `MediaProvider.java`, because an app sees the difference between `ENOENT`,
//! `EACCES` and `EPERM`.

use std::collections::HashSet;
use std::os::fd::OwnedFd;
use std::path::PathBuf;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, ResolveFlags};
use rustix::io::Errno;

use super::index::{self, Row};
use super::{
    SharedStorage, StorageCaller, DEFAULT_DIRECTORIES, GUEST_ROOT, NOTIFY_DELETE, NOTIFY_INSERT,
    NOTIFY_UPDATE,
};

const EPERM: i32 = Errno::PERM.raw_os_error();
const ENOENT: i32 = Errno::NOENT.raw_os_error();
const EACCES: i32 = Errno::ACCESS.raw_os_error();
const EEXIST: i32 = Errno::EXIST.raw_os_error();
const EINVAL: i32 = Errno::INVAL.raw_os_error();
const EIO: i32 = Errno::IO.raw_os_error();
const EISDIR: i32 = Errno::ISDIR.raw_os_error();
const ENOTDIR: i32 = Errno::NOTDIR.raw_os_error();
const ENAMETOOLONG: i32 = Errno::NAMETOOLONG.raw_os_error();

/// `access(2)` mask bits.
const X_OK: i32 = 1;
const W_OK: i32 = 2;

/// An open file of the volume.
#[derive(Debug)]
pub struct OpenedFile {
    /// The descriptor to hand to the app.
    pub fd: OwnedFd,
}

/// The facts of `stat(2)` that shared storage reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathStat {
    /// Whether the path names a directory.
    pub is_dir: bool,
    /// Inode number.
    pub ino: u64,
    /// Permission bits.
    pub mode: u32,
    /// Size in bytes.
    pub size: i64,
    /// Allocated 512-byte blocks.
    pub blocks: i64,
    /// Access time, seconds and nanoseconds.
    pub atime: (i64, i64),
    /// Modification time.
    pub mtime: (i64, i64),
    /// Status change time.
    pub ctime: (i64, i64),
}

impl PathStat {
    pub(super) fn from_stat(stat: &rustix::fs::Stat) -> Self {
        Self {
            is_dir: FileType::from_raw_mode(stat.st_mode) == FileType::Directory,
            ino: stat.st_ino,
            mode: stat.st_mode & 0o777,
            size: stat.st_size,
            blocks: stat.st_blocks,
            atime: (stat.st_atime, stat.st_atime_nsec as i64),
            mtime: (stat.st_mtime, stat.st_mtime_nsec as i64),
            ctime: (stat.st_ctime, stat.st_ctime_nsec as i64),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DirAccess {
    Read,
    Write,
    Create,
    Delete,
}

/// Normalize a guest path to a path relative to the volume root. `None` when it
/// names something outside of the volume.
#[must_use]
pub fn relative(guest_path: &str) -> Option<String> {
    let rest = [GUEST_ROOT, "/sdcard", "/storage/self/primary", "/mnt/sdcard"]
        .iter()
        .find_map(|root| {
            let rest = guest_path.strip_prefix(root)?;
            (rest.is_empty() || rest.starts_with('/')).then_some(rest)
        })?;
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

pub(super) fn parts(rel: &str) -> Vec<&str> {
    rel.split('/').filter(|part| !part.is_empty()).collect()
}

fn is_default_directory(name: &str) -> bool {
    DEFAULT_DIRECTORIES
        .iter()
        .any(|default| default.eq_ignore_ascii_case(name))
}

/// `isDataOrObbPath` and everything below it.
pub(super) fn is_package_private(parts: &[&str]) -> bool {
    parts.len() >= 2
        && parts[0].eq_ignore_ascii_case("Android")
        && (parts[1].eq_ignore_ascii_case("data") || parts[1].eq_ignore_ascii_case("obb"))
}

/// `isPrivatePackagePathNotAccessibleByCaller`. The app's own `Android/data`
/// directory never arrives here: it is a mount of the app's sandbox.
fn is_foreign_private(parts: &[&str], caller: &StorageCaller) -> bool {
    is_package_private(parts)
        && parts.len() >= 3
        && !caller.external_data
        && !(parts[1].eq_ignore_ascii_case("obb") && parts[2] == caller.package)
}

/// Whether `isMimeTypeSupportedInPath` allows this MIME type below this top-level
/// directory. A file in the volume root is allowed for nobody without bypass.
fn mime_fits(rel: &str, mime: &str) -> bool {
    let parts = parts(rel);
    if parts.len() < 2 {
        return false;
    }
    let media_type = index::media_type_of(mime);
    match parts[0].to_ascii_lowercase().as_str() {
        "podcasts" | "ringtones" | "alarms" | "notifications" | "audiobooks" | "recordings" => {
            media_type == index::TYPE_AUDIO
        }
        "music" => matches!(
            media_type,
            index::TYPE_AUDIO | index::TYPE_PLAYLIST | index::TYPE_SUBTITLE
        ),
        "movies" => matches!(
            media_type,
            index::TYPE_VIDEO | index::TYPE_PLAYLIST | index::TYPE_SUBTITLE
        ),
        "dcim" | "pictures" => matches!(media_type, index::TYPE_IMAGE | index::TYPE_VIDEO),
        "download" | "documents" => true,
        _ => false,
    }
}

/// The app's own `Android/media/<package>` directory takes every file type.
fn is_own_media(rel: &str, caller: &StorageCaller) -> bool {
    let parts = parts(rel);
    parts.len() >= 4
        && parts[0].eq_ignore_ascii_case("Android")
        && parts[1].eq_ignore_ascii_case("media")
        && parts[2] == caller.package
}

/// `FileUtils.buildValidFatFilename` changes none of the names of the path.
fn is_sanitary(rel: &str) -> bool {
    parts(rel).iter().all(|name| {
        name.chars().all(is_fat_char)
    })
}

/// `FileUtils.isValidFatFilenameChar` for a character of one name of a path.
pub(super) fn is_fat_char(c: char) -> bool {
    c > '\u{1f}' && !matches!(c, '"' | '*' | ':' | '<' | '>' | '?' | '\\' | '|' | '\u{7f}')
}

/// `FileUtils.extractPathOwnerPackageName`: the package whose `Android/data`,
/// `Android/media` or `Android/obb` directory holds this path.
pub(super) fn owner_of_path(rel: &str) -> Option<&str> {
    match parts(rel).as_slice() {
        [android, kind, package, ..]
            if android.eq_ignore_ascii_case("Android")
                && ["data", "media", "obb"].iter().any(|name| name.eq_ignore_ascii_case(kind)) =>
        {
            Some(package)
        }
        _ => None,
    }
}

/// `isExternalMediaDirectory` for the directory of the caller.
pub(super) fn is_media_directory_of(directory: &str, package: &str) -> bool {
    parts(directory).get(1).is_some_and(|kind| kind.eq_ignore_ascii_case("media"))
        && owner_of_path(directory) == Some(package)
}

fn errno(error: Errno) -> i32 {
    error.raw_os_error()
}

impl SharedStorage {
    /// The volume directory, with the standard directories, made on the first use.
    pub fn volume(&mut self) -> Result<PathBuf, i32> {
        let dir = self.dir.clone().ok_or(EIO)?;
        let volume = dir.join("volume");
        if self.db.is_none() {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            if !volume.exists() {
                for name in DEFAULT_DIRECTORIES
                    .iter()
                    .copied()
                    .chain(["Android/data", "Android/media", "Android/obb"])
                {
                    builder.create(volume.join(name)).map_err(|_| EIO)?;
                }
            }
            self.open_index(&dir).map_err(|_| EIO)?;
        }
        Ok(volume)
    }

    /// The directory that holds `rel`. Each package keeps its own `Android/data`
    /// directory outside the volume, in the view that its process mounts.
    fn base(&mut self, rel: &str) -> Result<PathBuf, i32> {
        let volume = self.volume()?;
        let parts = parts(rel);
        if parts.len() < 3 || parts[0] != "Android" || parts[1] != "data" || parts[2] == ".." {
            return Ok(volume);
        }
        let view = self
            .dir
            .as_deref()
            .and_then(std::path::Path::parent)
            .map(|root| root.join(parts[2]));
        Ok(view
            .filter(|view| view.join("Android/data").join(parts[2]).is_dir())
            .unwrap_or(volume))
    }

    /// Open the parent directory of `rel` inside the volume. No component may be
    /// a symbolic link, so no path can leave the volume.
    fn parent_of(&mut self, rel: &str) -> Result<(OwnedFd, String), i32> {
        let base = self.base(rel)?;
        let root = rustix::fs::open(
            &base,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno)?;
        let (parent, name) = rel.rsplit_once('/').unwrap_or(("", rel));
        if name.is_empty() {
            return Ok((root, ".".into()));
        }
        if name.len() > 255 {
            return Err(ENAMETOOLONG);
        }
        if parent.is_empty() {
            return Ok((root, name.to_string()));
        }
        let fd = rustix::fs::openat2(
            &root,
            parent,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(errno)?;
        Ok((fd, name.to_string()))
    }

    fn lookup(&mut self, rel: &str) -> Result<rustix::fs::Stat, i32> {
        let (parent, name) = self.parent_of(rel)?;
        let stat = rustix::fs::statat(&parent, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)
            .map_err(errno)?;
        match FileType::from_raw_mode(stat.st_mode) {
            FileType::RegularFile | FileType::Directory => Ok(stat),
            _ => Err(ENOENT),
        }
    }

    /// Whether a file or a directory has this name.
    pub(super) fn exists(&mut self, rel: &str) -> Result<bool, i32> {
        match self.lookup(rel) {
            Ok(_) => Ok(true),
            Err(ENOENT) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn is_dir(&mut self, rel: &str) -> Result<bool, i32> {
        self.lookup(rel)
            .map(|stat| FileType::from_raw_mode(stat.st_mode) == FileType::Directory)
    }

    /// Shared storage compares names without case. Return the stored spelling of
    /// every component that exists.
    pub fn stored_name(&mut self, rel: &str) -> Result<String, i32> {
        let base = self.base(rel)?;
        let mut out = String::new();
        for part in parts(rel) {
            let here = base.join(&out);
            let stored = if here.join(part).symlink_metadata().is_ok() {
                None
            } else {
                std::fs::read_dir(&here).ok().and_then(|entries| {
                    entries
                        .flatten()
                        .filter_map(|entry| entry.file_name().into_string().ok())
                        .find(|name| name.eq_ignore_ascii_case(part))
                })
            };
            if !out.is_empty() {
                out.push('/');
            }
            out.push_str(stored.as_deref().unwrap_or(part));
        }
        Ok(out)
    }

    /// `isDirAccessAllowedForFuse`.
    fn check_dir(rel: &str, caller: &StorageCaller, access: DirAccess) -> Result<(), i32> {
        let parts = parts(rel);
        if is_foreign_private(&parts, caller) {
            return Err(ENOENT);
        }
        if caller.bypass(access != DirAccess::Read) || (is_package_private(&parts) && parts.len() >= 3)
        {
            return Ok(());
        }
        if is_package_private(&parts) || caller.legacy {
            return Err(EACCES);
        }
        if access != DirAccess::Read && parts.len() <= 1 {
            let default = parts.first().is_some_and(|name| is_default_directory(name));
            if access == DirAccess::Delete || !default {
                return Err(EACCES);
            }
        }
        Ok(())
    }

    /// `onFileOpenForFuse` for a file that exists.
    fn check_file(&mut self, rel: &str, caller: &StorageCaller, write: bool) -> Result<(), i32> {
        let parts = parts(rel);
        if is_foreign_private(&parts, caller) {
            return Err(ENOENT);
        }
        if caller.bypass(write) || is_package_private(&parts) {
            return Ok(());
        }
        if caller.legacy {
            return Err(EACCES);
        }
        let row = self.row_at(rel)?;
        let owner = row.as_ref().and_then(|row| row.owner.as_deref());
        let media_type = row.as_ref().map_or(0, |row| row.media_type);
        let allowed = if write {
            caller.can_write(owner)
        } else {
            caller.can_read(owner, media_type)
        };
        if allowed {
            Ok(())
        } else {
            Err(EACCES)
        }
    }

    /// `insertFileIfNecessaryForFuse`: may the caller create this file? Adds the
    /// row that makes the caller its owner.
    fn create_row(&mut self, rel: &str, caller: &StorageCaller) -> Result<bool, i32> {
        let parts = parts(rel);
        if is_foreign_private(&parts, caller) {
            return Err(ENOENT);
        }
        if !is_sanitary(rel) {
            return Err(EPERM);
        }
        if is_package_private(&parts) && parts.len() >= 3 {
            return Ok(false);
        }
        let mime = index::mime_of_name(rel).unwrap_or(index::MIME_UNKNOWN);
        let existing = self.row_at(rel)?;
        if caller.bypass(true) {
            if let Some(row) = existing {
                self.set_owner(row.id, &caller.package)?;
                return Ok(false);
            }
        } else {
            if caller.legacy {
                return Err(EPERM);
            }
            if existing.is_some() {
                return Err(EEXIST);
            }
            if !mime_fits(rel, mime) && !is_own_media(rel, caller) {
                return Err(EPERM);
            }
        }
        self.add_file_row(rel, mime, Some(&caller.package))
            .map(|_| true)
            .map_err(|_| EPERM)
    }

    /// `open(2)` with the access rules of the FUSE daemon.
    pub fn open(
        &mut self,
        caller: &StorageCaller,
        rel: &str,
        flags: i32,
    ) -> Result<OpenedFile, i32> {
        let rel = &self.stored_name(rel)?;
        let requested = OFlags::from_bits_retain(flags as u32);
        let access = requested & OFlags::ACCMODE;
        let write = access != OFlags::RDONLY || requested.contains(OFlags::TRUNC);
        if requested.intersects(OFlags::PATH) {
            return Err(EINVAL);
        }
        let kept = requested
            & (OFlags::ACCMODE
                | OFlags::CREATE
                | OFlags::EXCL
                | OFlags::TRUNC
                | OFlags::APPEND
                | OFlags::NONBLOCK
                | OFlags::SYNC
                | OFlags::DSYNC);
        let mut created = false;
        let mut added_row = false;
        match self.is_dir(rel) {
            Ok(true) => {
                Self::check_dir(rel, caller, DirAccess::Read)?;
                // A descriptor of a directory would show every name in it, also
                // the names that Android hides. `opendir` has its own operation.
                return Err(if write { EISDIR } else { EACCES });
            }
            Ok(false) => {
                if requested.contains(OFlags::DIRECTORY) {
                    return Err(ENOTDIR);
                }
                if requested.contains(OFlags::CREATE | OFlags::EXCL) {
                    return Err(EEXIST);
                }
                self.check_file(rel, caller, write)?;
            }
            Err(error) if error == ENOENT && requested.contains(OFlags::CREATE) => {
                self.parent_exists(rel)?;
                added_row = self.create_row(rel, caller)?;
                created = true;
            }
            Err(error) => return Err(error),
        }
        let (parent, name) = self.parent_of(rel)?;
        let opened = rustix::fs::openat(
            &parent,
            name.as_str(),
            kept | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        );
        let fd = match opened {
            Ok(fd) => fd,
            Err(error) => {
                if added_row {
                    let _ = self.drop_row_at(rel);
                }
                return Err(errno(error));
            }
        };
        if write {
            self.written.insert(rel.clone());
        }
        if created {
            self.refresh(rel);
            self.notify_row(
                rel,
                if added_row {
                    NOTIFY_INSERT
                } else {
                    NOTIFY_UPDATE
                },
            );
        }
        Ok(OpenedFile { fd })
    }

    fn parent_exists(&mut self, rel: &str) -> Result<(), i32> {
        let parent = rel.rsplit_once('/').map_or("", |(parent, _)| parent);
        if self.is_dir(parent)? {
            Ok(())
        } else {
            Err(ENOTDIR)
        }
    }

    /// `stat(2)`. As on a device, the facts of a file of another app are visible.
    pub fn stat(&mut self, caller: &StorageCaller, rel: &str) -> Result<PathStat, i32> {
        if is_foreign_private(&parts(rel), caller) {
            return Err(ENOENT);
        }
        let rel = &self.stored_name(rel)?;
        self.lookup(rel).map(|stat| PathStat::from_stat(&stat))
    }

    /// `access(2)`. Shared storage is mounted `noexec`.
    pub fn access(&mut self, caller: &StorageCaller, rel: &str, mask: i32) -> Result<(), i32> {
        let stat = self.stat(caller, rel)?;
        if mask == 0 {
            return Ok(());
        }
        let write = mask & W_OK != 0;
        if stat.is_dir {
            let access = if write { DirAccess::Write } else { DirAccess::Read };
            return Self::check_dir(rel, caller, access);
        }
        if mask & X_OK != 0 {
            return Err(EACCES);
        }
        let rel = &self.stored_name(rel)?;
        self.check_file(rel, caller, write)
    }

    /// `mkdir(2)`.
    pub fn mkdir(&mut self, caller: &StorageCaller, rel: &str) -> Result<(), i32> {
        let rel = &self.stored_name(rel)?;
        if self.lookup(rel).is_ok() && !is_foreign_private(&parts(rel), caller) {
            return Err(EEXIST);
        }
        Self::check_dir(rel, caller, DirAccess::Create)?;
        if !is_sanitary(rel) {
            return Err(EPERM);
        }
        let (parent, name) = self.parent_of(rel)?;
        rustix::fs::mkdirat(&parent, name.as_str(), Mode::RWXU).map_err(errno)
    }

    /// `rmdir(2)`. A directory with a hidden file of another app is not empty.
    pub fn rmdir(&mut self, caller: &StorageCaller, rel: &str) -> Result<(), i32> {
        let rel = &self.stored_name(rel)?;
        Self::check_dir(rel, caller, DirAccess::Delete)?;
        if rel.is_empty() {
            return Err(EACCES);
        }
        let (parent, name) = self.parent_of(rel)?;
        rustix::fs::unlinkat(&parent, name.as_str(), AtFlags::REMOVEDIR).map_err(errno)
    }

    /// `deleteFileForFuse`: `ENOENT` for a file that the caller may not delete.
    pub fn unlink(&mut self, caller: &StorageCaller, rel: &str) -> Result<(), i32> {
        let rel = &self.stored_name(rel)?;
        let path = parts(rel);
        if is_foreign_private(&path, caller) {
            return Err(ENOENT);
        }
        if self.is_dir(rel)? {
            return Err(EISDIR);
        }
        if !is_package_private(&path) && !caller.bypass(true) {
            if caller.legacy {
                return Err(EPERM);
            }
            let row = self.row_at(rel)?.ok_or(ENOENT)?;
            let owner = row.owner.as_deref();
            if !caller.can_write(owner) {
                return Err(ENOENT);
            }
        }
        self.remove_file(rel)
    }

    /// Delete a file and its row as one step, with the notification.
    pub(super) fn remove_file(&mut self, rel: &str) -> Result<(), i32> {
        let row = self.row_at(rel)?;
        self.transaction(|storage| {
            storage.drop_row_at(rel)?;
            let (parent, name) = match storage.parent_of(rel) {
                Err(ENOENT) => return Ok(()),
                other => other?,
            };
            match rustix::fs::unlinkat(&parent, name.as_str(), AtFlags::empty()) {
                Ok(()) | Err(Errno::NOENT) => Ok(()),
                Err(error) => Err(errno(error)),
            }
        })?;
        self.written.remove(rel);
        if let Some(row) = row {
            self.notify(&row, NOTIFY_DELETE);
        }
        Ok(())
    }

    /// Apply `rows` to the index and rename `from` to `to` as one step: an error
    /// leaves the rows and the file as they were. Without `replace` a used name is
    /// `EEXIST`. A missing `from` moves only the rows, as in `updateInternal`.
    pub(super) fn relocate(
        &mut self,
        from: &str,
        to: &str,
        replace: bool,
        rows: impl FnOnce(&mut Self) -> Result<(), i32>,
    ) -> Result<(), i32> {
        let rename = |storage: &mut Self, from: &str, to: &str, flags: RenameFlags| {
            let (from_parent, from_name) = storage.parent_of(from)?;
            let (to_parent, to_name) = storage.parent_of(to)?;
            rustix::fs::renameat_with(
                &from_parent,
                from_name.as_str(),
                &to_parent,
                to_name.as_str(),
                flags,
            )
            .map_err(errno)
        };
        let moves = from != to && self.exists(from)?;
        let mut moved = false;
        let result = self.transaction(|storage| {
            rows(storage)?;
            if moves {
                let flags = if replace { RenameFlags::empty() } else { RenameFlags::NOREPLACE };
                rename(storage, from, to, flags)?;
                moved = true;
            }
            Ok(())
        });
        if result.is_err() && moved {
            if let Err(code) = rename(self, to, from, RenameFlags::NOREPLACE) {
                eprintln!("raydo-services: cannot move {to} back to {from}: errno {code}");
            }
        }
        if result.is_ok() && self.written.remove(from) {
            self.written.insert(to.to_string());
        }
        result
    }

    /// `renameForFuse`. The rename may replace a file, but only one that the caller
    /// may write. A file without a row has no owner, so it needs the bypass.
    pub fn rename(&mut self, caller: &StorageCaller, from: &str, to: &str) -> Result<(), i32> {
        let from = &self.stored_name(from)?;
        let to = &match to.rsplit_once('/') {
            // Keep the new spelling of the last name: a rename can change its case.
            Some((parent, name)) => format!("{}/{name}", self.stored_name(parent)?),
            None => to.to_string(),
        };
        let stored = self.stored_name(to)?;
        let replaces = stored != *from && self.exists(&stored)?;
        let to = if replaces { &stored } else { to };
        let (from_parts, to_parts) = (parts(from), parts(to));
        if is_foreign_private(&from_parts, caller) || is_foreign_private(&to_parts, caller) {
            return Err(EACCES);
        }
        if !is_sanitary(to) || from_parts.is_empty() || to_parts.is_empty() {
            return Err(EPERM);
        }
        let is_dir = self.is_dir(from)?;
        let private = is_package_private(&from_parts) && is_package_private(&to_parts);
        let bypass = caller.bypass(true);
        if !private && !bypass {
            if caller.legacy {
                return Err(EACCES);
            }
            let default = from_parts.len() == 1 && is_default_directory(from_parts[0]);
            let below_android = to_parts[0].eq_ignore_ascii_case("Android")
                && !(to_parts.len() >= 4 && to_parts[1].eq_ignore_ascii_case("media"));
            let is_media_root = from.eq_ignore_ascii_case("Android/media");
            if default || to_parts.len() == 1 || below_android || is_media_root {
                return Err(EPERM);
            }
        }
        // `(row, new relative path)` of every file that moves.
        let mut moves: Vec<(Row, String)> = Vec::new();
        if is_dir {
            for row in self.rows_below(from)? {
                let tail = row.rel[from.len()..].to_string();
                moves.push((row, format!("{to}{tail}")));
            }
        } else if let Some(row) = self.row_at(from)? {
            moves.push((row, to.clone()));
        }
        let mut replaced: Vec<Row> = Vec::new();
        for (row, new) in &moves {
            replaced.extend(self.row_at(new)?.filter(|other| other.id != row.id));
        }
        if !is_dir && moves.is_empty() {
            replaced.extend(self.row_at(to)?);
        }
        if !private && !bypass {
            let all_allowed = moves.iter().all(|(row, new)| {
                let mime = index::mime_of_name(new).unwrap_or(index::MIME_UNKNOWN);
                caller.can_write(row.owner.as_deref())
                    && (mime_fits(new, mime) || is_own_media(new, caller))
            }) && replaced.iter().all(|row| caller.can_write(row.owner.as_deref()));
            let unknown = !is_dir && replaces && replaced.is_empty() && !self.is_dir(to)?;
            if !all_allowed || unknown || (!is_dir && moves.is_empty()) {
                return Err(EPERM);
            }
        }
        self.relocate(from, to, true, |storage| {
            for row in &replaced {
                storage.drop_row(row.id)?;
            }
            for (row, new) in &moves {
                storage.move_row(row.id, new, index::MIME_UNKNOWN)?;
            }
            Ok(())
        })?;
        for row in &replaced {
            self.notify(row, NOTIFY_DELETE);
        }
        for (row, new) in moves {
            if self.written.remove(&row.rel) {
                self.written.insert(new.clone());
            }
            self.notify_update(&row, &new);
        }
        Ok(())
    }

    /// `getFilesInDirectoryForFuse`: the names the caller may see, with whether
    /// each one is a directory. Directories are always visible.
    pub fn list(
        &mut self,
        caller: &StorageCaller,
        rel: &str,
    ) -> Result<Vec<(String, bool, u64)>, i32> {
        let rel = &self.stored_name(rel)?;
        Self::check_dir(rel, caller, DirAccess::Read)?;
        if !self.is_dir(rel)? {
            return Err(ENOTDIR);
        }
        let directory = self.base(rel)?.join(rel);
        let visible_all = caller.bypass(false) || is_package_private(&parts(rel));
        let visible: Option<HashSet<String>> = if visible_all {
            None
        } else {
            let mut names = HashSet::new();
            for (path, (owner, media_type, pending)) in self.visibility_rows(rel)? {
                if caller.can_read(owner.as_deref(), media_type)
                    && (!(pending || index::is_trashed(&path)) || caller.owns(owner.as_deref()))
                {
                    names.insert(path);
                }
            }
            Some(names)
        };
        let mut out = Vec::new();
        for entry in std::fs::read_dir(directory).map_err(|error| error.raw_os_error().unwrap_or(EIO))?
        {
            let entry = entry.map_err(|error| error.raw_os_error().unwrap_or(EIO))?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            if kind.is_file() && !visible_all {
                let is_visible = visible
                    .as_ref()
                    .is_some_and(|names| names.contains(&path));
                if !is_visible {
                    continue;
                }
            }
            if kind.is_file() || kind.is_dir() {
                use std::os::unix::fs::DirEntryExt;
                out.push((name, kind.is_dir(), entry.ino()));
            }
        }
        out.sort();
        Ok(out)
    }

    /// `truncate(2)`.
    pub fn truncate(&mut self, caller: &StorageCaller, rel: &str, size: i64) -> Result<(), i32> {
        let size = u64::try_from(size).map_err(|_| EINVAL)?;
        let opened = self.open(caller, rel, OFlags::WRONLY.bits() as i32)?;
        rustix::fs::ftruncate(&opened.fd, size).map_err(errno)
    }

    /// `utimensat(2)`. `None` keeps a time as it is.
    pub fn set_times(
        &mut self,
        caller: &StorageCaller,
        rel: &str,
        atime: Option<(i64, i64)>,
        mtime: Option<(i64, i64)>,
    ) -> Result<(), i32> {
        let rel = &self.stored_name(rel)?;
        if self.is_dir(rel)? {
            Self::check_dir(rel, caller, DirAccess::Write)?;
        } else {
            self.check_file(rel, caller, true)?;
        }
        let time = |time: Option<(i64, i64)>| match time {
            Some((tv_sec, nanos)) => rustix::fs::Timespec {
                tv_sec,
                tv_nsec: nanos as _,
            },
            None => rustix::fs::Timespec {
                tv_sec: 0,
                tv_nsec: rustix::fs::UTIME_OMIT as _,
            },
        };
        let (parent, name) = self.parent_of(rel)?;
        rustix::fs::utimensat(
            &parent,
            name.as_str(),
            &rustix::fs::Timestamps {
                last_access: time(atime),
                last_modification: time(mtime),
            },
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(errno)?;
        self.refresh(rel);
        self.notify_row(rel, NOTIFY_UPDATE);
        Ok(())
    }

    /// Open the file of a row for the provider, after its own checks. A file that
    /// does not exist yet is made only for a write.
    pub(crate) fn open_row(&mut self, rel: &str, flags: OFlags) -> Result<OwnedFd, i32> {
        if flags.contains(OFlags::CREATE) {
            if let Some((parent, _)) = rel.rsplit_once('/') {
                self.make_directories(parent)?;
            }
        }
        let (parent, name) = self.parent_of(rel)?;
        let fd = rustix::fs::openat(
            &parent,
            name.as_str(),
            flags | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(errno)?;
        if flags.intersects(OFlags::WRONLY | OFlags::RDWR) {
            self.written.insert(rel.to_string());
        }
        Ok(fd)
    }

    /// `File.mkdirs` for the provider itself.
    pub(crate) fn make_directories(&mut self, rel: &str) -> Result<(), i32> {
        let mut path = String::new();
        for part in parts(rel) {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(part);
            let (parent, name) = self.parent_of(&path)?;
            match rustix::fs::mkdirat(&parent, name.as_str(), Mode::RWXU) {
                Ok(()) | Err(Errno::EXIST) => {}
                Err(error) => return Err(errno(error)),
            }
        }
        Ok(())
    }

    /// Size and modification time in seconds of a file, when it exists.
    pub(crate) fn file_facts(&mut self, rel: &str) -> Option<(i64, i64)> {
        let stat = self.lookup(rel).ok()?;
        (FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
            .then_some((stat.st_size, stat.st_mtime))
    }
}
