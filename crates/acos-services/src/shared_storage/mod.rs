//! The Session's shared storage volume (`/storage/emulated/0`) and its index.
//!
//! On a device the FUSE daemon of the MediaProvider module answers every path
//! operation on shared storage, and `MediaProvider` keeps one row per file. In
//! ACOS the FUSE server ([`fuse`]), the MediaStore provider and the agent
//! shared-file operations reach this one state in the Session Controller, so a
//! file and its row cannot disagree and one place applies the scoped storage
//! rules of API 34.
//!
//! The volume is a private directory of the Session
//! (`<app data>.storage/@shared`), never a Host folder of the user. Nothing here
//! runs, opens a file or takes memory until the first access.
//!
//! The rules follow `MediaProvider.java` and `AccessChecker.java` of
//! `android-14.0.0_r75`. The function comments name the AOSP method.

pub mod fuse;
mod index;
mod mounts;
mod paths;
#[cfg(test)]
mod tests;

pub use index::{
    media_type_of, mime_of_name, Collection, MatchTrashed, QueryOptions, Row, StorageError, StorageResult,
    Values, COLUMNS, MIME_UNKNOWN, TYPE_AUDIO, TYPE_IMAGE, TYPE_PLAYLIST, TYPE_VIDEO,
};
pub(crate) use index::{split_file_name, CONSTRAINT};
pub use mounts::SharedMounts;
pub use paths::{relative, OpenedFile, PathStat};

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use acos_parcel::BinderId;
use acos_sqlite::Database;

use crate::permissions::{PermissionStore, PERMISSION_GRANTED};

/// The guest path of the volume root.
pub const GUEST_ROOT: &str = "/storage/emulated/0";
/// The directory name beside the package views in the Session's storage root.
/// `@` is not legal in a package name, so it cannot collide with a package.
pub const SHARED_DIR: &str = "@shared";
/// The owner recorded for a file that `acos files` put there, as `adb push` does.
pub const SHELL_PACKAGE: &str = "com.android.shell";

/// `Environment.STANDARD_DIRECTORIES` plus `DIRECTORY_RECORDINGS`.
pub const DEFAULT_DIRECTORIES: [&str; 12] = [
    "Alarms",
    "Audiobooks",
    "DCIM",
    "Documents",
    "Download",
    "Movies",
    "Music",
    "Notifications",
    "Pictures",
    "Podcasts",
    "Recordings",
    "Ringtones",
];

/// Who asks, with the storage grants that hold at this moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageCaller {
    /// The calling package.
    pub package: String,
    /// `targetSdkVersion` of the calling package.
    pub target_sdk: i32,
    /// `isCallingPackageRequestingLegacy`: scoped storage is off for this app.
    pub legacy: bool,
    /// `READ_EXTERNAL_STORAGE` is granted.
    pub read_external: bool,
    /// `WRITE_EXTERNAL_STORAGE` is granted.
    pub write_external: bool,
    /// `READ_MEDIA_IMAGES` is granted.
    pub images: bool,
    /// `READ_MEDIA_VIDEO` is granted.
    pub video: bool,
    /// `READ_MEDIA_AUDIO` is granted.
    pub audio: bool,
    /// All-files access (`MANAGE_EXTERNAL_STORAGE`), or the shell.
    pub all_files: bool,
}

impl StorageCaller {
    /// The storage grants that the packages of `uid` hold now.
    #[must_use]
    pub fn for_uid(store: &PermissionStore, uid: u32) -> Self {
        let app_id = uid % 100_000;
        if matches!(app_id, 0 | 1000 | 2000) {
            return Self::shell();
        }
        let package = store.package_for_uid(uid).unwrap_or_default();
        let granted = |permission: &str| {
            store.check_uid_permission(uid, permission) == PERMISSION_GRANTED
        };
        let (target_sdk, requested_legacy) = store.storage_target(&package);
        // `PermissionManagerService` grants READ with WRITE: they share a group
        // and the platform declares the split permission.
        let write_external = granted("android.permission.WRITE_EXTERNAL_STORAGE");
        Self {
            all_files: store.all_files_access(&package),
            target_sdk,
            legacy: Self::is_legacy(target_sdk, requested_legacy),
            read_external: write_external || granted("android.permission.READ_EXTERNAL_STORAGE"),
            write_external,
            images: granted("android.permission.READ_MEDIA_IMAGES"),
            video: granted("android.permission.READ_MEDIA_VIDEO"),
            audio: granted("android.permission.READ_MEDIA_AUDIO"),
            package,
        }
    }

    /// The agent on the Host, with the rights of `adb shell`.
    #[must_use]
    pub fn shell() -> Self {
        Self {
            package: SHELL_PACKAGE.into(),
            target_sdk: 34,
            all_files: true,
            ..Self::default()
        }
    }

    /// `isCallingPackageRequestingLegacy`: a package that targets API 28 or
    /// lower, or API 29 with `requestLegacyExternalStorage`. API 34 ignores the
    /// manifest flag for a package that targets API 30 or higher.
    #[must_use]
    pub fn is_legacy(target_sdk: i32, requested_legacy: bool) -> bool {
        target_sdk <= 28 || (target_sdk == 29 && requested_legacy)
    }

    /// `shouldBypassFuseRestrictions`.
    pub(crate) fn bypass(&self, write: bool) -> bool {
        self.all_files
            || (self.legacy && (self.write_external || (!write && self.read_external)))
    }

    /// `checkCallingPermissionImages/Video/Audio`: API 33 split the read
    /// permission by media type.
    fn reads_type(&self, media_type: i64) -> bool {
        if self.target_sdk < 33 {
            return self.read_external && (1..=5).contains(&media_type);
        }
        match media_type {
            index::TYPE_IMAGE => self.images,
            index::TYPE_AUDIO => self.audio,
            index::TYPE_VIDEO => self.video,
            index::TYPE_PLAYLIST => self.audio,
            index::TYPE_SUBTITLE => self.audio || self.video,
            _ => false,
        }
    }

    /// Whether this caller may read a file with this owner and media type.
    pub(crate) fn can_read(&self, owner: Option<&str>, media_type: i64) -> bool {
        self.bypass(false) || self.owns(owner) || self.reads_type(media_type)
    }

    /// Whether this caller may change a file with this owner.
    pub(crate) fn can_write(&self, owner: Option<&str>) -> bool {
        self.bypass(true) || self.owns(owner)
    }

    fn owns(&self, owner: Option<&str>) -> bool {
        !self.package.is_empty() && owner == Some(self.package.as_str())
    }
}

/// One `ContentObserver` on a `content://media` URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaObserver {
    /// The observed URI, without a trailing slash.
    pub uri: String,
    /// `notifyForDescendants`.
    pub descendants: bool,
    /// The guest's `IContentObserver`.
    pub binder: BinderId,
}

/// One change of a row, for the observers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaChange {
    /// The URIs that name the row, per `acceptWithExpansion`.
    pub uris: Vec<String>,
    /// `ContentResolver.NOTIFY_INSERT/UPDATE/DELETE`.
    pub flags: i32,
}

/// `ContentResolver.NOTIFY_SYNC_TO_NETWORK`, which `DatabaseHelper.notifyChange`
/// adds to every notification.
const NOTIFY_SYNC_TO_NETWORK: i32 = 1;
/// `ContentResolver.NOTIFY_INSERT`.
pub const NOTIFY_INSERT: i32 = 1 << 2;
/// `ContentResolver.NOTIFY_UPDATE`.
pub const NOTIFY_UPDATE: i32 = 1 << 3;
/// `ContentResolver.NOTIFY_DELETE`.
pub const NOTIFY_DELETE: i32 = 1 << 4;

const MAX_OBSERVERS: usize = 1024;
const MAX_PENDING_CHANGES: usize = 1024;

/// Shared storage of one Session.
#[derive(Default)]
pub struct SharedStorage {
    dir: Option<PathBuf>,
    db: Option<Database>,
    /// Paths that were opened for writing. Their size and time can change
    /// without a call to this state, so a query looks at the file first.
    written: HashSet<String>,
    observers: Vec<MediaObserver>,
    changes: Vec<MediaChange>,
}

impl std::fmt::Debug for SharedStorage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedStorage")
            .field("open", &self.db.is_some())
            .field("observers", &self.observers.len())
            .finish()
    }
}

type Volumes = Mutex<HashMap<PathBuf, Weak<Mutex<SharedStorage>>>>;

fn volumes() -> &'static Volumes {
    static VOLUMES: OnceLock<Volumes> = OnceLock::new();
    VOLUMES.get_or_init(Default::default)
}

impl SharedStorage {
    /// Bind the volume to the Session's storage root (`<app data>.storage`).
    /// Creates nothing.
    pub fn bind(this: &Arc<Mutex<Self>>, storage_root: &Path) {
        let dir = storage_root.join(SHARED_DIR);
        this.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dir = Some(dir.clone());
        let mut volumes = volumes()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        volumes.retain(|_, volume| volume.strong_count() > 0);
        volumes.insert(dir, Arc::downgrade(this));
    }

    /// The state of the Session that owns `storage_root`. A live Session returns
    /// its own state, so its observers see a change. Otherwise the volume on disk.
    #[must_use]
    pub fn for_session(storage_root: &Path) -> Arc<Mutex<Self>> {
        let live = volumes()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&storage_root.join(SHARED_DIR))
            .and_then(Weak::upgrade);
        live.unwrap_or_else(|| {
            let state = Arc::new(Mutex::new(Self::default()));
            Self::bind(&state, storage_root);
            state
        })
    }

    /// Whether something used the volume already.
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.db.is_some()
    }

    #[must_use]
    pub fn root_dir(&self) -> Option<PathBuf> {
        self.dir.clone()
    }

    #[must_use]
    pub fn storage_root(&self) -> Option<PathBuf> {
        self.dir
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    }

    /// Register one observer. A second registration of the same binder replaces
    /// the first one, as `ContentService` does per observer binder and URI.
    pub fn observe(&mut self, uri: &str, descendants: bool, binder: BinderId) -> bool {
        let uri = uri.trim_end_matches('/').to_string();
        if self.observers.len() >= MAX_OBSERVERS {
            return false;
        }
        self.observers.push(MediaObserver {
            uri,
            descendants,
            binder,
        });
        true
    }

    /// Remove every registration of `binder`. Returns how many there were.
    pub fn unobserve(&mut self, binder: BinderId) -> usize {
        let before = self.observers.len();
        self.observers.retain(|observer| observer.binder != binder);
        before - self.observers.len()
    }

    /// Every observer binder that is registered now.
    #[must_use]
    pub fn observer_binders(&self) -> Vec<BinderId> {
        self.observers.iter().map(|observer| observer.binder).collect()
    }

    /// Queue a change. Without an observer nothing is kept.
    pub fn queue_change(&mut self, mut change: MediaChange) {
        change.flags |= NOTIFY_SYNC_TO_NETWORK;
        if !self.observers.is_empty() && self.changes.len() < MAX_PENDING_CHANGES {
            self.changes.push(change);
        }
    }

    /// Whether [`Self::take_notifications`] has work.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    /// The queued notifications: `(observer, uris, flags)`.
    pub fn take_notifications(&mut self) -> Vec<(BinderId, Vec<String>, i32)> {
        let changes = std::mem::take(&mut self.changes);
        let mut out = Vec::new();
        for change in changes {
            for observer in &self.observers {
                let uris: Vec<String> = change
                    .uris
                    .iter()
                    .filter(|uri| observes(observer, uri))
                    .cloned()
                    .collect();
                if !uris.is_empty() {
                    out.push((observer.binder, uris, change.flags));
                }
            }
        }
        out
    }
}

/// `ContentService.ObserverNode.collectObserversLocked`: an observer sees its own
/// URI, a change of a parent URI, and a child URI when it asked for descendants.
fn observes(observer: &MediaObserver, uri: &str) -> bool {
    let below = |parent: &str, child: &str| {
        child
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    observer.uri == uri
        || below(uri, &observer.uri)
        || (observer.descendants && below(&observer.uri, uri))
}
