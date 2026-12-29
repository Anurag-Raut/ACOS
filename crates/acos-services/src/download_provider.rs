use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, TcpListener, TcpStream};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use acos_aidl::MethodInfo;
use acos_parcel::{Parcel, ParcelFd};
use acos_sqlite::{Database, SqlValue};
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

use crate::ams::{Extra, IntentFacts};
use crate::cursor::{uri_string, CursorResult, Field, QueryRequest};
use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, DeliveryWake, ServiceObject};
use crate::parcelable;
use crate::permissions::{PermissionStore, PERMISSION_GRANTED};
use crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR;
use crate::shared_storage::{
    self as shared_storage, Collection, Row, SharedStorage, StorageCaller, Values, DEFAULT_DIRECTORIES,
    GUEST_ROOT,
};
use crate::value::{Bundle, DynamicValue, Value};

pub const DOWNLOAD_AUTHORITY: &str = "downloads";
pub const DOWNLOAD_PACKAGE: &str = "com.android.providers.downloads";
pub const DOWNLOAD_CLASS: &str = "com.android.providers.downloads.DownloadProvider";
pub const DOWNLOAD_PROCESS: &str = "com.android.providers.downloads";

const ACTION_DOWNLOAD_COMPLETE: &str = "android.intent.action.DOWNLOAD_COMPLETE";
const EXTRA_DOWNLOAD_ID: &str = "extra_download_id";
const CALL_MEDIASTORE_DOWNLOADS_DELETED: &str = "mediastore_downloads_deleted";
const CALL_CREATE_EXTERNAL_PUBLIC_DIR: &str = "create_external_public_dir";
const CALL_REVOKE_MEDIASTORE_URI_PERMS: &str = "revoke_mediastore_uri_perms";
const PERMISSION_INTERNET: &str = "android.permission.INTERNET";
const PERMISSION_WRITE_MEDIA_STORAGE: &str = "android.permission.WRITE_MEDIA_STORAGE";
const PERMISSION_ACCESS_ALL_DOWNLOADS: &str = "android.permission.ACCESS_ALL_DOWNLOADS";

const DESTINATION_EXTERNAL: i64 = 0;
const DESTINATION_CACHE_PARTITION: i64 = 1;
const DESTINATION_CACHE_PARTITION_PURGEABLE: i64 = 2;
const DESTINATION_CACHE_PARTITION_NOROAMING: i64 = 3;
const DESTINATION_FILE_URI: i64 = 4;
const DESTINATION_NON_DOWNLOADMANAGER_DOWNLOAD: i64 = 6;

const STATUS_PENDING: i64 = 190;
const STATUS_RUNNING: i64 = 192;
const STATUS_WAITING_FOR_NETWORK: i64 = 195;
const STATUS_SUCCESS: i64 = 200;
const STATUS_FILE_ERROR: i64 = 492;
const STATUS_UNHANDLED_HTTP_CODE: i64 = 494;
const STATUS_HTTP_DATA_ERROR: i64 = 495;
const STATUS_TOO_MANY_REDIRECTS: i64 = 497;

const MEDIA_NOT_SCANNED: i64 = 0;
const MEDIA_SCANNED: i64 = 1;
const MEDIA_NOT_SCANNABLE: i64 = 2;

const DB_EX_FILE_NOT_FOUND: i32 = 1;
const ASSET_UNKNOWN_LENGTH: i64 = -1;
const MAX_REDIRECTS: usize = 5;
const MAX_DOWNLOAD_WORKERS: usize = 4;
const MAX_DOWNLOAD_BYTES: &str = "2147483648";
const MAX_CONNECT_HEADER_BYTES: usize = 8192;
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const DOWNLOADS_DIR: &str = "@downloads";
const STAGING_DIR_REL: &str = "@downloads/staging";
const CACHE_GUEST_PREFIX: &str = "/data/user/0/com.android.providers.downloads/cache/";

const R_OK: i32 = 4;
const W_OK: i32 = 2;
const ENOENT: i32 = Errno::NOENT.raw_os_error();
const EACCES: i32 = Errno::ACCESS.raw_os_error();
const EPERM: i32 = Errno::PERM.raw_os_error();
const EEXIST: i32 = Errno::EXIST.raw_os_error();

mod tx {
    pub const GET_TYPE: u32 = 2;
    pub const INSERT: u32 = 3;
    pub const DELETE: u32 = 4;
    pub const UPDATE: u32 = 10;
    pub const OPEN_FILE: u32 = 14;
    pub const OPEN_ASSET_FILE: u32 = 15;
    pub const CALL: u32 = 21;
    pub const OPEN_TYPED_ASSET_FILE: u32 = 23;
    pub const CANONICALIZE: u32 = 25;
    pub const UNCANONICALIZE: u32 = 26;
}

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS downloads (\
    _id INTEGER PRIMARY KEY AUTOINCREMENT, \
    uri TEXT, \
    entity TEXT, \
    no_integrity INTEGER DEFAULT 0, \
    hint TEXT, \
    _data TEXT, \
    mimetype TEXT, \
    destination INTEGER DEFAULT 2, \
    visibility INTEGER DEFAULT 0, \
    control INTEGER DEFAULT 0, \
    status INTEGER DEFAULT 190, \
    numfailed INTEGER DEFAULT 0, \
    lastmod INTEGER DEFAULT 0, \
    notificationpackage TEXT, \
    notificationclass TEXT, \
    notificationextras TEXT, \
    cookiedata TEXT, \
    useragent TEXT, \
    referer TEXT, \
    total_bytes INTEGER DEFAULT -1, \
    current_bytes INTEGER DEFAULT 0, \
    uid INTEGER DEFAULT 0, \
    title TEXT, \
    description TEXT, \
    is_public_api INTEGER DEFAULT 1, \
    allowed_network_types INTEGER DEFAULT -1, \
    allow_roaming INTEGER DEFAULT 1, \
    allow_metered INTEGER DEFAULT 1, \
    is_visible_in_downloads_ui INTEGER DEFAULT 1, \
    deleted INTEGER DEFAULT 0, \
    mediaprovider_uri TEXT, \
    scanned INTEGER DEFAULT 0, \
    errorMsg TEXT, \
    allow_write INTEGER DEFAULT 0, \
    flags INTEGER DEFAULT 0)";

const DEFAULT_COLUMNS: [&str; 16] = [
    "_id",
    "local_filename",
    "mediaprovider_uri",
    "destination",
    "title",
    "description",
    "uri",
    "status",
    "hint",
    "media_type",
    "total_size",
    "last_modified_timestamp",
    "bytes_so_far",
    "allow_write",
    "local_uri",
    "reason",
];

#[derive(Default)]
struct QueueInner {
    jobs: VecDeque<DownloadJob>,
    closed: bool,
    workers: usize,
    handles: Vec<JoinHandle<()>>,
}

#[derive(Default)]
struct DownloadQueue {
    inner: Mutex<QueueInner>,
    ready: Condvar,
}

#[derive(Default)]
pub struct DownloadState {
    db: Option<Database>,
    egress_socket: Option<PathBuf>,
    cancels: HashMap<i64, Arc<AtomicBool>>,
    pending_broadcasts: Vec<IntentFacts>,
    delivery_wake: Option<Arc<DeliveryWake>>,
    shutdown: bool,
    queue: Arc<DownloadQueue>,
}

impl std::fmt::Debug for DownloadState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadState")
            .field("open", &self.db.is_some())
            .field("active_downloads", &self.cancels.len())
            .field("pending_broadcasts", &self.pending_broadcasts.len())
            .finish()
    }
}

impl DownloadState {
    pub fn set_delivery_wake(&mut self, wake: Option<Arc<DeliveryWake>>) {
        self.delivery_wake = wake;
    }

    fn ensure_db(&mut self, storage_root: &Path) -> Result<&Database> {
        if self.db.is_none() {
            use std::os::unix::fs::DirBuilderExt;
            let dir = storage_root.join(DOWNLOADS_DIR);
            let _ = fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir);
            if let Ok(fd) = rustix::fs::open(
                &dir,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) {
                let _ = rustix::fs::fchmod(&fd, Mode::RWXU);
            }
            let path = dir.join("downloads.db");
            let path_str = path.to_str().ok_or_else(|| ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "downloads".into(),
                detail: "non-UTF-8 downloads db path".into(),
            })?;
            let db = Database::open(path_str, false, true).map_err(|e| ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "downloads".into(),
                detail: e.message,
            })?;
            let _ = db.query_all("PRAGMA busy_timeout = 2000", &[], None);
            let _ = db.query_all("PRAGMA synchronous = OFF", &[], None);
            db.execute(SCHEMA, &[], false)
                .map_err(|e| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "downloads".into(),
                    detail: e.message,
                })?;
            self.db = Some(db);
        }
        Ok(self.db.as_ref().expect("initialized"))
    }

    fn notify_complete(&mut self, id: i64, package: &str) {
        if package.is_empty() {
            return;
        }
        let mut intent = IntentFacts::action(ACTION_DOWNLOAD_COMPLETE);
        intent.package = Some(package.to_string());
        intent
            .extras
            .insert(EXTRA_DOWNLOAD_ID.to_string(), Extra::Long(id));
        self.pending_broadcasts.push(intent);
        if let Some(wake) = &self.delivery_wake {
            wake.wake();
        }
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        std::mem::take(&mut self.pending_broadcasts)
    }

    fn shutdown(&mut self) {
        self.shutdown = true;
        for flag in self.cancels.values() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    fn resolve_egress_socket(&mut self) -> std::result::Result<PathBuf, String> {
        if let Some(path) = self.egress_socket.as_ref() {
            if path.exists() {
                return Ok(path.clone());
            }
        }
        let egress = crate::network::session_egress()
            .ok_or_else(|| "session has no network egress configured".to_string())?;
        let socket_path = request_session_proxy(&egress.netd_socket, &egress.relay_session)?;
        self.egress_socket = Some(socket_path.clone());
        Ok(socket_path)
    }
}

pub struct DownloadProviderService {
    state: Arc<Mutex<DownloadState>>,
    shared: Arc<Mutex<SharedStorage>>,
    permissions: Arc<Mutex<PermissionStore>>,
    owned: bool,
    shell: bool,
}

impl DownloadProviderService {
    #[must_use]
    pub fn new(
        state: Arc<Mutex<DownloadState>>,
        shared: Arc<Mutex<SharedStorage>>,
        permissions: Arc<Mutex<PermissionStore>>,
    ) -> Self {
        Self {
            state,
            shared,
            permissions,
            owned: true,
            shell: false,
        }
    }

    fn borrowed(
        state: Arc<Mutex<DownloadState>>,
        shared: Arc<Mutex<SharedStorage>>,
        permissions: Arc<Mutex<PermissionStore>>,
    ) -> Self {
        Self {
            state,
            shared,
            permissions,
            owned: false,
            shell: true,
        }
    }

    fn storage_root(&self) -> Result<PathBuf> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .storage_root()
            .ok_or_else(|| {
                ServiceError::android(
                    crate::exception::EX_ILLEGAL_STATE,
                    "downloads storage root is not bound",
                )
            })
    }

    fn storage_caller(&self, uid: u32) -> StorageCaller {
        let store = self
            .permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        StorageCaller::for_uid(&store, uid)
    }

    pub fn shell_query(
        state: &Arc<Mutex<DownloadState>>,
        shared: &Arc<Mutex<SharedStorage>>,
        permissions: &Arc<Mutex<PermissionStore>>,
        uri: &str,
        projection: Option<&[String]>,
        selection: Option<&str>,
    ) -> Result<CursorResult> {
        let mut svc = Self::borrowed(
            Arc::clone(state),
            Arc::clone(shared),
            Arc::clone(permissions),
        );
        let bundle = selection.map(|sel| {
            let mut b = Bundle::new();
            b.put(
                "android:query-arg-sql-selection",
                Value::Str(Some(sel.to_string())),
            );
            b
        });
        svc.query(uri, projection, bundle.as_ref())
    }

    pub fn shell_update(
        state: &Arc<Mutex<DownloadState>>,
        shared: &Arc<Mutex<SharedStorage>>,
        permissions: &Arc<Mutex<PermissionStore>>,
        uri: &str,
        values: &Values,
        selection: Option<&str>,
    ) -> Result<usize> {
        let mut svc = Self::borrowed(
            Arc::clone(state),
            Arc::clone(shared),
            Arc::clone(permissions),
        );
        let bundle = selection.map(|sel| {
            let mut b = Bundle::new();
            b.put(
                "android:query-arg-sql-selection",
                Value::Str(Some(sel.to_string())),
            );
            b
        });
        svc.update(uri, values, bundle.as_ref())
    }

    fn caller_identity(&self) -> (u32, String, bool) {
        if self.shell {
            return (2000, "com.android.shell".to_string(), true);
        }
        let uid = acos_parcel::calling_uid();
        let app_id = uid % 100_000;
        let privileged = matches!(app_id, 0 | 1000 | 2000);
        let store = self
            .permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let package = if privileged {
            store
                .package_for_uid(uid)
                .unwrap_or_else(|| "com.android.shell".to_string())
        } else {
            store.package_for_uid(uid).unwrap_or_default()
        };
        let has_all = privileged
            || store.check_uid_permission(uid, PERMISSION_ACCESS_ALL_DOWNLOADS)
                == PERMISSION_GRANTED;
        (uid, package, has_all)
    }

    fn enforce_permission(&self, permission: &str) -> Result<()> {
        if self.shell {
            return Ok(());
        }
        let uid = acos_parcel::calling_uid();
        let app_id = uid % 100_000;
        if matches!(app_id, 0 | 1000 | 2000) {
            return Ok(());
        }
        let granted = self
            .permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .check_uid_permission(uid, permission)
            == PERMISSION_GRANTED;
        if !granted {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Permission Denial: requires {permission}"),
            ));
        }
        Ok(())
    }

    fn query(
        &mut self,
        uri: &str,
        projection: Option<&[String]>,
        query_args: Option<&Bundle>,
    ) -> Result<CursorResult> {
        let root = self.storage_root()?;
        let parsed = parse_download_uri(uri)?;
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let columns = select_projection(projection)?;
        let select_exprs: Vec<String> = columns
            .iter()
            .map(|c| format!("{} AS \"{}\"", column_sql_expr(c), c))
            .collect();

        let (selection, selection_args, sort) = parse_query_args(query_args);
        let parsed = if parsed.all_downloads && !has_all {
            let Some(id) = parsed.id else {
                return Err(ServiceError::android(
                    crate::exception::EX_SECURITY,
                    "Permission Denial: ACCESS_ALL_DOWNLOADS required",
                ));
            };
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(&root)?;
            let res = db
                .query_all(
                    "SELECT uid FROM downloads WHERE _id = ?1",
                    &[SqlValue::Integer(id)],
                    Some(1),
                )
                .map_err(|e| {
                    ServiceError::android(crate::exception::EX_ILLEGAL_ARGUMENT, e.message)
                })?;
            let owned = res
                .rows
                .first()
                .is_some_and(|row| sql_int(row.first()) == i64::from(uid));
            if !owned {
                return Err(ServiceError::android(
                    crate::exception::EX_SECURITY,
                    "Permission Denial: ACCESS_ALL_DOWNLOADS required",
                ));
            }
            ParsedDownloadUri {
                id: Some(id),
                all_downloads: false,
            }
        } else {
            parsed
        };
        let (where_sql, binds) =
            build_where_clause(&parsed, uid, has_all, selection.as_deref(), &selection_args)?;
        let sort_sql = match sort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(sort) => Some(parse_sort(sort)?),
            None => None,
        };
        let mut sql = format!("SELECT {} FROM downloads", select_exprs.join(", "));
        sql.push_str(&where_sql);
        if let Some(order) = sort_sql {
            sql.push_str(" ORDER BY ");
            sql.push_str(&order);
        }

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let db = state.ensure_db(&root)?;
        let res = db.query_all(&sql, &binds, None).map_err(|e| {
            ServiceError::android(crate::exception::EX_ILLEGAL_ARGUMENT, e.message)
        })?;

        let mut rows = Vec::with_capacity(res.rows.len());
        for raw in res.rows {
            let mut cells = Vec::with_capacity(columns.len());
            for (idx, col) in columns.iter().enumerate() {
                let val = raw.get(idx).unwrap_or(&SqlValue::Null);
                cells.push(sql_to_field(val, col));
            }
            rows.push(cells);
        }
        Ok(CursorResult::new(columns, rows))
    }

    fn insert(&mut self, uri: &str, values: &Values) -> Result<String> {
        let parsed = parse_download_uri(uri)?;
        if parsed.id.is_some() || parsed.all_downloads {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("Unknown/Invalid URI {uri}"),
            ));
        }
        let root = self.storage_root()?;
        let (uid, caller_pkg, _has_all) = self.caller_identity();
        let destination = values
            .get("destination")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(DESTINATION_CACHE_PARTITION_PURGEABLE);

        let uri_str = values.get("uri").cloned().unwrap_or_default();
        let notification_package = caller_pkg.clone();
        let title = values.get("title").cloned().unwrap_or_default();
        let description = values.get("description").cloned().unwrap_or_default();
        let mimetype = values.get("mimetype").cloned().unwrap_or_default();
        let visibility = values
            .get("visibility")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let allowed_network_types = values
            .get("allowed_network_types")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(-1);
        let allow_roaming = parse_int_bool(values.get("allow_roaming"), 1);
        let allow_metered = parse_int_bool(values.get("allow_metered"), 1);
        let allow_write = parse_int_bool(values.get("allow_write"), 0);
        let flags = values
            .get("flags")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        let now_ms = now_millis();

        let mut request_headers: Vec<(String, String)> = Vec::new();
        for (k, v) in values {
            if k.starts_with("http_header_") {
                if let Some((name, val)) = v.split_once(':') {
                    let name = name.trim();
                    let val = val.trim();
                    if !valid_header_name(name) || !valid_header_value(val) {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Invalid request header: {name}"),
                        ));
                    }
                    if name.eq_ignore_ascii_case("proxy-authorization") {
                        continue;
                    }
                    request_headers.push((name.to_string(), val.to_string()));
                } else {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Invalid request header value for {k}"),
                    ));
                }
            }
        }

        if destination == DESTINATION_NON_DOWNLOADMANAGER_DOWNLOAD {
            let raw_path = values.get("_data").map(String::as_str).unwrap_or("");
            let validated = validate_destination_path(raw_path, &caller_pkg, &root, true)?;
            let file_size = match &validated.kind {
                DestKind::PrivateData { root_rel } => {
                    let file = open_regular_rel(&root, root_rel, false).map_err(|error| {
                        map_existing_private_error(&validated.guest_path, error)
                    })?;
                    i64::try_from(file.metadata().map(|m| m.len()).unwrap_or(0)).unwrap_or(0)
                }
                DestKind::Shared { rel } => {
                    let caller = self.storage_caller(uid);
                    let mut shared = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Err(code) = shared.access(&caller, rel, R_OK) {
                        return match shared.stat(&caller, rel) {
                            Err(ENOENT) => Err(ServiceError::android(
                                crate::exception::EX_ILLEGAL_ARGUMENT,
                                format!("File doesn't exist: {}", validated.guest_path),
                            )),
                            _ => Err(ServiceError::android(
                                crate::exception::EX_SECURITY,
                                format!(
                                    "Permission Denial: cannot read {} (errno {code})",
                                    validated.guest_path
                                ),
                            )),
                        };
                    }
                    if allow_write != 0 && shared.access(&caller, rel, W_OK).is_err() {
                        return Err(ServiceError::android(
                            crate::exception::EX_SECURITY,
                            format!("Permission Denial: cannot write {}", validated.guest_path),
                        ));
                    }
                    let stat = shared.stat(&caller, rel).map_err(|code| {
                        ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("Cannot stat {}: errno {code}", validated.guest_path),
                        )
                    })?;
                    if stat.is_dir {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("File doesn't exist: {}", validated.guest_path),
                        ));
                    }
                    stat.size
                }
                DestKind::Cache { .. } => {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        "Invalid cache destination",
                    ));
                }
            };
            let total_bytes = values
                .get("total_bytes")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(file_size);
            let (scanned, visible_ui) =
                default_scan_columns(destination, Some(&validated.guest_path));
            let should_scan = visible_ui != 0 || scanned != MEDIA_NOT_SCANNABLE;
            let mediaprovider_uri = if should_scan {
                self.scan_if_shared(&validated, &caller_pkg, Some(&mimetype))
            } else {
                None
            };
            let stored_scanned = if mediaprovider_uri.is_some() {
                MEDIA_SCANNED
            } else {
                scanned
            };

            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(&root)?;
            let id = db
                .execute_for_last_inserted_row_id(
                    "INSERT INTO downloads (uri, hint, _data, mimetype, destination, visibility, \
                     status, lastmod, notificationpackage, total_bytes, current_bytes, uid, \
                     title, description, is_public_api, allowed_network_types, allow_roaming, \
                     allow_metered, is_visible_in_downloads_ui, deleted, mediaprovider_uri, \
                     scanned, allow_write, flags) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0, ?11, ?12, ?13, 1, \
                     ?14, ?15, ?16, ?17, 0, ?18, ?19, ?20, ?21)",
                    &[
                        SqlValue::Text(uri_str),
                        SqlValue::Null,
                        SqlValue::Text(validated.guest_path),
                        SqlValue::Text(mimetype),
                        SqlValue::Integer(destination),
                        SqlValue::Integer(visibility),
                        SqlValue::Integer(STATUS_SUCCESS),
                        SqlValue::Integer(now_ms),
                        SqlValue::Text(notification_package),
                        SqlValue::Integer(total_bytes),
                        SqlValue::Integer(i64::from(uid)),
                        SqlValue::Text(title),
                        SqlValue::Text(description),
                        SqlValue::Integer(allowed_network_types),
                        SqlValue::Integer(allow_roaming),
                        SqlValue::Integer(allow_metered),
                        SqlValue::Integer(visible_ui),
                        mediaprovider_uri.map_or(SqlValue::Null, SqlValue::Text),
                        SqlValue::Integer(stored_scanned),
                        SqlValue::Integer(allow_write),
                        SqlValue::Integer(flags),
                    ],
                )
                .map_err(|e| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "insert".into(),
                    detail: e.message,
                })?;
            return Ok(format!("content://downloads/my_downloads/{id}"));
        }

        self.enforce_permission(PERMISSION_INTERNET)?;

        let validated_dest = if destination == DESTINATION_FILE_URI {
            let hint = values.get("hint").map(String::as_str).ok_or_else(|| {
                ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "DESTINATION_FILE_URI must include a file URI under hint",
                )
            })?;
            let path = parse_file_uri_path(hint)?;
            let validated = validate_destination_path(&path, &caller_pkg, &root, false)?;
            match &validated.kind {
                DestKind::Shared { rel } => {
                    let caller = self.storage_caller(uid);
                    let mut shared = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    match shared.stat(&caller, rel) {
                        Ok(_) => {
                            if shared.access(&caller, rel, W_OK).is_err() {
                                return Err(ServiceError::android(
                                    crate::exception::EX_SECURITY,
                                    format!(
                                        "Permission Denial: cannot overwrite {}",
                                        validated.guest_path
                                    ),
                                ));
                            }
                            return Err(ServiceError::android(
                                crate::exception::EX_ILLEGAL_ARGUMENT,
                                format!("File already exists: {}", validated.guest_path),
                            ));
                        }
                        Err(ENOENT) => {
                            if !shared_parent_writable(&mut shared, &caller, rel) {
                                return Err(ServiceError::android(
                                    crate::exception::EX_SECURITY,
                                    format!(
                                        "Permission Denial: cannot create {}",
                                        validated.guest_path
                                    ),
                                ));
                            }
                        }
                        Err(_) => {
                            return Err(ServiceError::android(
                                crate::exception::EX_SECURITY,
                                format!("Permission Denial: cannot access {}", validated.guest_path),
                            ));
                        }
                    }
                }
                DestKind::PrivateData { root_rel } => match inspect_beneath(&root, root_rel) {
                    Ok(Inspect::Missing) => {}
                    Ok(_) => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            format!("File already exists: {}", validated.guest_path),
                        ));
                    }
                    Err(InspectError::Symlink) => {
                        return Err(ServiceError::android(
                            crate::exception::EX_SECURITY,
                            format!(
                                "Destination path contains a symbolic link: {}",
                                validated.guest_path
                            ),
                        ));
                    }
                    Err(InspectError::Io(_)) => {
                        return Err(ServiceError::android(
                            crate::exception::EX_SECURITY,
                            format!("Permission Denial: cannot access {}", validated.guest_path),
                        ));
                    }
                },
                DestKind::Cache { .. } => {}
            }
            Some(validated)
        } else if matches!(
            destination,
            DESTINATION_CACHE_PARTITION
                | DESTINATION_CACHE_PARTITION_PURGEABLE
                | DESTINATION_CACHE_PARTITION_NOROAMING
                | DESTINATION_EXTERNAL
        ) {
            None
        } else {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Invalid destination {destination}"),
            ));
        };

        let hint_col = validated_dest
            .as_ref()
            .map(|d| format!("file://{}", d.guest_path))
            .or_else(|| values.get("hint").cloned());
        let data_col = validated_dest.as_ref().map(|d| d.guest_path.clone());
        let (scanned, visible_ui) = default_scan_columns(
            destination,
            validated_dest.as_ref().map(|d| d.guest_path.as_str()),
        );
        let scannable = visible_ui != 0 || scanned != MEDIA_NOT_SCANNABLE;

        let (id, cancel, target) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(&root)?;
            let id = db
                .execute_for_last_inserted_row_id(
                    "INSERT INTO downloads (uri, hint, _data, mimetype, destination, visibility, \
                     status, lastmod, notificationpackage, total_bytes, current_bytes, uid, \
                     title, description, is_public_api, allowed_network_types, allow_roaming, \
                     allow_metered, is_visible_in_downloads_ui, deleted, scanned, allow_write, flags) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, -1, 0, ?10, ?11, ?12, 1, \
                     ?13, ?14, ?15, ?16, 0, ?17, ?18, ?19)",
                    &[
                        SqlValue::Text(uri_str.clone()),
                        hint_col.map_or(SqlValue::Null, SqlValue::Text),
                        data_col.map_or(SqlValue::Null, SqlValue::Text),
                        if mimetype.is_empty() {
                            SqlValue::Null
                        } else {
                            SqlValue::Text(mimetype.clone())
                        },
                        SqlValue::Integer(destination),
                        SqlValue::Integer(visibility),
                        SqlValue::Integer(STATUS_PENDING),
                        SqlValue::Integer(now_ms),
                        SqlValue::Text(notification_package.clone()),
                        SqlValue::Integer(i64::from(uid)),
                        SqlValue::Text(title),
                        SqlValue::Text(description),
                        SqlValue::Integer(allowed_network_types),
                        SqlValue::Integer(allow_roaming),
                        SqlValue::Integer(allow_metered),
                        SqlValue::Integer(visible_ui),
                        SqlValue::Integer(scanned),
                        SqlValue::Integer(allow_write),
                        SqlValue::Integer(flags),
                    ],
                )
                .map_err(|e| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "insert".into(),
                    detail: e.message,
                })?;

            let target = match validated_dest {
                Some(dest) => dest,
                None => {
                    let name = format!("download-{id}.bin");
                    ValidatedDest {
                        guest_path: format!("{CACHE_GUEST_PREFIX}{name}"),
                        kind: DestKind::Cache { name },
                        shared_rel: None,
                    }
                }
            };
            let db = state.ensure_db(&root)?;
            let _ = db.execute(
                "UPDATE downloads SET _data = ?1 WHERE _id = ?2",
                &[
                    SqlValue::Text(target.guest_path.clone()),
                    SqlValue::Integer(id),
                ],
                false,
            );
            let cancel = Arc::new(AtomicBool::new(false));
            state.cancels.insert(id, Arc::clone(&cancel));
            (id, cancel, target)
        };

        let job = DownloadJob {
            id,
            url: uri_str,
            headers: request_headers,
            target,
            caller_pkg,
            notification_package,
            mime_hint: mimetype,
            scannable,
            uid,
            permissions: Arc::clone(&self.permissions),
            cancel,
            state: Arc::clone(&self.state),
            shared: Arc::clone(&self.shared),
            storage_root: root,
        };
        if let Err(error) = enqueue_download(&self.state, job) {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.cancels.remove(&id);
            if let Ok(db) = state.ensure_db(&self.storage_root()?) {
                let _ = db.execute(
                    "DELETE FROM downloads WHERE _id = ?1",
                    &[SqlValue::Integer(id)],
                    false,
                );
            }
            return Err(error);
        }

        Ok(format!("content://downloads/my_downloads/{id}"))
    }

    fn delete(&mut self, uri: &str, extras: Option<&Bundle>) -> Result<usize> {
        let root = self.storage_root()?;
        let parsed = parse_download_uri(uri)?;
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let (selection, selection_args, _) = parse_query_args(extras);
        let (where_sql, binds) =
            build_where_clause(&parsed, uid, has_all, selection.as_deref(), &selection_args)?;
        let caller = self.storage_caller(uid);

        let targets: Vec<(i64, Option<String>)> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(&root)?;
            let q = db
                .query_all(
                    &format!("SELECT _id, uid, _data FROM downloads{where_sql}"),
                    &binds,
                    None,
                )
                .map_err(|e| {
                    ServiceError::android(crate::exception::EX_ILLEGAL_ARGUMENT, e.message)
                })?;
            let mut targets = Vec::with_capacity(q.rows.len());
            let mut ids = Vec::with_capacity(q.rows.len());
            for row in q.rows {
                let id = sql_int(row.first());
                let row_uid = sql_int(row.get(1));
                if !has_all && row_uid != i64::from(uid) {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        "Permission Denial: cannot delete another app's download",
                    ));
                }
                targets.push((id, sql_opt_text(row.get(2))));
                ids.push(id);
            }
            for id in &ids {
                if let Some(flag) = state.cancels.remove(id) {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            if !ids.is_empty() {
                let placeholders = vec!["?"; ids.len()].join(",");
                let delete_binds: Vec<SqlValue> =
                    ids.iter().map(|id| SqlValue::Integer(*id)).collect();
                let db = state.ensure_db(&root)?;
                db.execute(
                    &format!("DELETE FROM downloads WHERE _id IN ({placeholders})"),
                    &delete_binds,
                    false,
                )
                .map_err(|e| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "delete".into(),
                    detail: e.message,
                })?;
            }
            targets
        };

        for (_id, data) in &targets {
            if let Some(guest_path) = data.as_deref() {
                self.remove_backing_file(&root, guest_path, &caller);
            }
        }
        Ok(targets.len())
    }

    fn remove_backing_file(&self, root: &Path, guest_path: &str, caller: &StorageCaller) {
        match classify_existing_path(guest_path) {
            Some(ExistingPath::Cache(name)) => {
                let rel = format!("{DOWNLOADS_DIR}/{name}");
                let _ = unlink_beneath(root, &rel);
            }
            Some(ExistingPath::PrivateData(root_rel)) => {
                let _ = unlink_beneath(root, &root_rel);
            }
            Some(ExistingPath::Shared(rel)) => {
                let mut shared = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let _ = shared.unlink(caller, &rel);
            }
            None => {}
        }
    }

    fn update(&mut self, uri: &str, values: &Values, extras: Option<&Bundle>) -> Result<usize> {
        let root = self.storage_root()?;
        let parsed = parse_download_uri(uri)?;
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let (selection, selection_args, _) = parse_query_args(extras);
        let (where_sql, where_binds) =
            build_where_clause(&parsed, uid, has_all, selection.as_deref(), &selection_args)?;

        let mut set_parts = Vec::new();
        let mut set_binds = Vec::new();
        for (k, v) in values {
            let (col, integer) = match k.as_str() {
                "title" => ("title", false),
                "description" => ("description", false),
                "visibility" => ("visibility", true),
                "mimetype" if has_all => ("mimetype", false),
                "media_type" if has_all => ("mimetype", false),
                "status" if has_all => ("status", true),
                "mediaprovider_uri" if has_all => ("mediaprovider_uri", false),
                "deleted" if has_all => ("deleted", true),
                "control" if has_all => ("control", true),
                "is_visible_in_downloads_ui" if has_all => ("is_visible_in_downloads_ui", true),
                _ => continue,
            };
            let bind = if integer {
                let parsed = v.trim().parse::<i64>().map_err(|_| {
                    ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Invalid integer for {col}: {v}"),
                    )
                })?;
                SqlValue::Integer(parsed)
            } else {
                SqlValue::Text(v.clone())
            };
            set_parts.push(format!("{col} = ?"));
            set_binds.push(bind);
        }
        if set_parts.is_empty() {
            return Ok(0);
        }
        set_parts.push("lastmod = ?".to_string());
        set_binds.push(SqlValue::Integer(now_millis()));

        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let db = state.ensure_db(&root)?;
        let q = db
            .query_all(
                &format!("SELECT _id, uid FROM downloads{where_sql}"),
                &where_binds,
                None,
            )
            .map_err(|e| ServiceError::android(crate::exception::EX_ILLEGAL_ARGUMENT, e.message))?;
        let mut ids = Vec::with_capacity(q.rows.len());
        for row in q.rows {
            let id = sql_int(row.first());
            let row_uid = sql_int(row.get(1));
            if !has_all && row_uid != i64::from(uid) {
                return Err(ServiceError::android(
                    crate::exception::EX_SECURITY,
                    "Permission Denial: cannot update another app's download",
                ));
            }
            ids.push(id);
        }
        if ids.is_empty() {
            return Ok(0);
        }
        let placeholders = vec!["?"; ids.len()].join(",");
        let mut binds = set_binds;
        for id in &ids {
            binds.push(SqlValue::Integer(*id));
        }
        db.execute(
            &format!(
                "UPDATE downloads SET {} WHERE _id IN ({placeholders})",
                set_parts.join(", ")
            ),
            &binds,
            false,
        )
        .map_err(|e| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "update".into(),
            detail: e.message,
        })?;
        Ok(ids.len())
    }

    fn get_type(&mut self, uri: &str) -> Result<String> {
        let root = self.storage_root()?;
        let parsed = parse_download_uri(uri)?;
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let Some(id) = parsed.id else {
            if parsed.all_downloads && !has_all {
                return Err(ServiceError::android(
                    crate::exception::EX_SECURITY,
                    "Permission Denial: ACCESS_ALL_DOWNLOADS required",
                ));
            }
            return Ok("vnd.android.cursor.dir/download".to_string());
        };
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let db = state.ensure_db(&root)?;
        let res = db
            .query_all(
                "SELECT mimetype, uid FROM downloads WHERE _id = ?1",
                &[SqlValue::Integer(id)],
                Some(1),
            )
            .map_err(|e| ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "getType".into(),
                detail: e.message,
            })?;
        let Some(row) = res.rows.first() else {
            return Ok("application/octet-stream".to_string());
        };
        let row_uid = sql_int(row.get(1));
        if !has_all && row_uid != i64::from(uid) {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                "Permission Denial: download belongs to another app",
            ));
        }
        Ok(sql_opt_text(row.first())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_string()))
    }

    fn open_file(&mut self, uri: &str, mode: &str) -> Result<ParcelFd> {
        let root = self.storage_root()?;
        let parsed = parse_download_uri(uri)?;
        let Some(id) = parsed.id else {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("download URI has no id: {uri}"),
            });
        };
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let (data_path, row_uid, allow_write) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(&root)?;
            let res = db
                .query_all(
                    "SELECT _data, uid, allow_write FROM downloads WHERE _id = ?1",
                    &[SqlValue::Integer(id)],
                    Some(1),
                )
                .map_err(|e| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "openFile".into(),
                    detail: e.message,
                })?;
            let Some(row) = res.rows.first() else {
                return Err(ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "openFile".into(),
                    detail: format!("No download entry for {uri}"),
                });
            };
            (
                sql_opt_text(row.first()),
                sql_int(row.get(1)),
                sql_int(row.get(2)) != 0,
            )
        };
        if !has_all && row_uid != i64::from(uid) {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Permission Denial: cannot open download {uri}"),
            ));
        }
        let Some(guest_path) = data_path.filter(|s| !s.is_empty()) else {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("No file path for {uri}"),
            });
        };
        let want_write = mode.contains('w');
        if want_write && !allow_write {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("No write access to {uri}"),
            ));
        }
        let Some(existing) = classify_existing_path(&guest_path) else {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("File not found: {guest_path}"),
            });
        };
        let fd = match existing {
            ExistingPath::Cache(name) => {
                let rel = format!("{DOWNLOADS_DIR}/{name}");
                let file = open_regular_rel(&root, &rel, want_write)
                    .map_err(|error| map_open_io_error(&guest_path, error))?;
                <File as Into<OwnedFd>>::into(file)
            }
            ExistingPath::PrivateData(root_rel) => {
                let file = open_regular_rel(&root, &root_rel, want_write)
                    .map_err(|error| map_open_io_error(&guest_path, error))?;
                <File as Into<OwnedFd>>::into(file)
            }
            ExistingPath::Shared(rel) => {
                let caller = self.storage_caller(uid);
                let mut shared = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let flags = if want_write {
                    (OFlags::RDWR).bits() as i32
                } else {
                    (OFlags::RDONLY).bits() as i32
                };
                let opened = shared
                    .open(&caller, &rel, flags)
                    .map_err(|code| map_shared_open_error(code, &guest_path))?;
                opened.fd
            }
        };
        Ok(ParcelFd::from_owned(fd))
    }

    fn call_provider(
        &mut self,
        method: &str,
        _arg: Option<&str>,
        extras: Option<&Bundle>,
    ) -> Result<Bundle> {
        match method {
            CALL_CREATE_EXTERNAL_PUBLIC_DIR => {
                let dir_type = extras
                    .and_then(|b| b.get("dir_type"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let canonical = DEFAULT_DIRECTORIES
                    .iter()
                    .find(|d| d.eq_ignore_ascii_case(dir_type))
                    .copied()
                    .ok_or_else(|| {
                        ServiceError::android(
                            crate::exception::EX_ILLEGAL_STATE,
                            format!("Not one of standard directories: {dir_type}"),
                        )
                    })?;
                let mut shared = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let caller = StorageCaller::shell();
                match shared.stat(&caller, canonical) {
                    Ok(stat) if stat.is_dir => {}
                    Ok(_) => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_STATE,
                            format!("{canonical} already exists and is not a directory"),
                        ));
                    }
                    Err(code) if code == ENOENT => match shared.mkdir(&caller, canonical) {
                        Ok(()) | Err(EEXIST) => {}
                        Err(code) => {
                            return Err(ServiceError::android(
                                crate::exception::EX_ILLEGAL_STATE,
                                format!("Unable to create directory {canonical}: errno {code}"),
                            ));
                        }
                    },
                    Err(code) => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_STATE,
                            format!("Unable to access directory {canonical}: errno {code}"),
                        ));
                    }
                }
                Ok(Bundle::new())
            }
            CALL_REVOKE_MEDIASTORE_URI_PERMS => {
                self.enforce_permission(PERMISSION_WRITE_MEDIA_STORAGE)?;
                Ok(Bundle::new())
            }
            CALL_MEDIASTORE_DOWNLOADS_DELETED => {
                self.enforce_permission(PERMISSION_WRITE_MEDIA_STORAGE)?;
                let ids: Vec<i64> = extras
                    .and_then(|b| b.get("ids"))
                    .and_then(|v| match v {
                        Value::LongArray(Some(items)) => Some(items.clone()),
                        _ => None,
                    })
                    .unwrap_or_default();
                if !ids.is_empty() {
                    let root = self.storage_root()?;
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let db = state.ensure_db(&root)?;
                    for media_id in ids {
                        let suffix = format!("/{media_id}");
                        let _ = db.execute(
                            "DELETE FROM downloads WHERE mediaprovider_uri LIKE ?1",
                            &[SqlValue::Text(format!("%{suffix}"))],
                            false,
                        );
                    }
                }
                Ok(Bundle::new())
            }
            other => Err(ServiceError::UnsupportedAndroidApi {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                code: tx::CALL,
                method: format!("call({other})"),
            }),
        }
    }

    fn scan_if_shared(
        &self,
        dest: &ValidatedDest,
        owner: &str,
        mime_hint: Option<&str>,
    ) -> Option<String> {
        let rel = dest.shared_rel.as_deref()?;
        let row = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .scan_downloaded_file(rel, Some(owner), mime_hint)
            .ok()??;
        Some(media_uri_for_row(&row))
    }
}

impl Drop for DownloadProviderService {
    fn drop(&mut self) {
        if !self.owned {
            return;
        }
        let queue = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.shutdown();
            Arc::clone(&state.queue)
        };
        let handles = {
            let mut inner = queue
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.closed = true;
            inner.jobs.clear();
            let handles = std::mem::take(&mut inner.handles);
            drop(inner);
            queue.ready.notify_all();
            handles
        };
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl ServiceObject for DownloadProviderService {
    fn call(
        &mut self,
        interface: &str,
        method: &MethodInfo,
        _args: &[Value],
    ) -> Result<CallResult> {
        Err(ServiceError::UnsupportedAndroidApi {
            interface: interface.to_string(),
            code: method.code,
            method: method.name.clone(),
        })
    }

    fn content_query(
        &mut self,
        interface: &str,
        data: &mut Parcel,
    ) -> Result<Option<CursorResult>> {
        if interface != CONTENT_PROVIDER_DESCRIPTOR {
            return Ok(None);
        }
        let request = QueryRequest::read(data)?;
        if !request.uri.starts_with("content://downloads") {
            return Ok(None);
        }
        let cursor = self.query(
            &request.uri,
            request.projection.as_deref(),
            request.query_args.as_ref(),
        )?;
        Ok(Some(cursor))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != CONTENT_PROVIDER_DESCRIPTOR {
            return Ok(false);
        }
        match code {
            tx::GET_TYPE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "getType")?;
                let mime = self.get_type(&uri)?;
                reply.reset();
                write_no_exception(reply);
                reply.write_string16(&mime)?;
                Ok(true)
            }
            tx::INSERT => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "insert")?;
                let values = read_content_values(data)?;
                let _extras = parcelable::read_bundle(data)?;
                let inserted = self.insert(&uri, &values)?;
                reply.reset();
                write_no_exception(reply);
                write_uri_payload(reply, &inserted)?;
                Ok(true)
            }
            tx::UPDATE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "update")?;
                let values = read_content_values(data)?;
                let extras = parcelable::read_bundle(data)?;
                let count = self.update(&uri, &values, extras.as_ref())?;
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(i32::try_from(count).unwrap_or(i32::MAX));
                Ok(true)
            }
            tx::DELETE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "delete")?;
                let extras = parcelable::read_bundle(data)?;
                let count = self.delete(&uri, extras.as_ref())?;
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(i32::try_from(count).unwrap_or(i32::MAX));
                Ok(true)
            }
            tx::OPEN_FILE | tx::OPEN_ASSET_FILE | tx::OPEN_TYPED_ASSET_FILE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "openFile")?;
                let text = data.read_string16()?;
                let mode = if code == tx::OPEN_TYPED_ASSET_FILE {
                    let _options = parcelable::read_bundle(data)?;
                    "r".to_string()
                } else {
                    text.unwrap_or_else(|| "r".into())
                };
                let _signal = data.read_strong_binder()?;
                let fd = match self.open_file(&uri, &mode) {
                    Ok(fd) => fd,
                    Err(error @ ServiceError::Android { .. }) => return Err(error),
                    Err(error) => {
                        reply.reset();
                        reply.write_int32(DB_EX_FILE_NOT_FOUND);
                        reply.write_string16(&error.exception_message())?;
                        return Ok(true);
                    }
                };
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(1);
                reply.write_int32(0);
                reply.write_file_descriptor(fd.as_fd())?;
                if code != tx::OPEN_FILE {
                    reply.write_int64(0);
                    reply.write_int64(ASSET_UNKNOWN_LENGTH);
                    reply.write_int32(0);
                }
                Ok(true)
            }
            tx::CANONICALIZE | tx::UNCANONICALIZE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "canonicalize")?;
                reply.reset();
                write_no_exception(reply);
                write_uri_payload(reply, &uri)?;
                Ok(true)
            }
            tx::CALL => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let _authority = data.read_string16()?.unwrap_or_default();
                let method = data.read_string16()?.unwrap_or_default();
                let arg = data.read_string16()?;
                let extras = parcelable::read_bundle(data)?;
                let bundle = self.call_provider(&method, arg.as_deref(), extras.as_ref())?;
                reply.reset();
                write_no_exception(reply);
                parcelable::write_bundle(reply, Some(&bundle))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_broadcasts()
    }
}

struct DownloadJob {
    id: i64,
    url: String,
    headers: Vec<(String, String)>,
    target: ValidatedDest,
    caller_pkg: String,
    notification_package: String,
    mime_hint: String,
    scannable: bool,
    uid: u32,
    permissions: Arc<Mutex<PermissionStore>>,
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<DownloadState>>,
    shared: Arc<Mutex<SharedStorage>>,
    storage_root: PathBuf,
}

fn enqueue_download(
    state: &Arc<Mutex<DownloadState>>,
    job: DownloadJob,
) -> Result<()> {
    let queue = {
        let state = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.shutdown {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_STATE,
                "downloads provider is shutting down",
            ));
        }
        Arc::clone(&state.queue)
    };
    let mut inner = queue
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if inner.closed {
        return Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_STATE,
            "downloads provider is shutting down",
        ));
    }
    inner.jobs.push_back(job);
    if inner.workers < MAX_DOWNLOAD_WORKERS {
        let worker_queue = Arc::clone(&queue);
        match std::thread::Builder::new()
            .name("acos-download".into())
            .spawn(move || download_worker(worker_queue))
        {
            Ok(handle) => {
                inner.workers += 1;
                inner.handles.push(handle);
            }
            Err(_) => {
                inner.jobs.pop_back();
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_STATE,
                    "cannot start download worker",
                ));
            }
        }
    }
    drop(inner);
    queue.ready.notify_one();
    Ok(())
}

fn download_worker(queue: Arc<DownloadQueue>) {
    loop {
        let job = {
            let mut inner = queue
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                if inner.closed {
                    return;
                }
                if let Some(job) = inner.jobs.pop_front() {
                    break Some(job);
                }
                inner = queue
                    .ready
                    .wait(inner)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        };
        if let Some(job) = job {
            run_download_job(job);
        }
    }
}

fn storage_caller_for(
    permissions: &Arc<Mutex<PermissionStore>>,
    uid: u32,
) -> StorageCaller {
    let store = permissions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    StorageCaller::for_uid(&store, uid)
}

fn remove_final_target(job: &DownloadJob) {
    match &job.target.kind {
        DestKind::Cache { name } => {
            let rel = format!("{DOWNLOADS_DIR}/{name}");
            let _ = unlink_beneath(&job.storage_root, &rel);
        }
        DestKind::PrivateData { root_rel } => {
            let _ = unlink_beneath(&job.storage_root, root_rel);
        }
        DestKind::Shared { rel } => {
            let caller = storage_caller_for(&job.permissions, job.uid);
            let mut shared = job
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = shared.unlink(&caller, rel);
        }
    }
}

fn run_download_job(job: DownloadJob) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }
    if !crate::network::session_has_network() || crate::network::offline() {
        update_download_row(
            &job.state,
            &job.storage_root,
            job.id,
            STATUS_WAITING_FOR_NETWORK,
            -1,
            0,
            None,
            None,
        );
        job.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancels
            .remove(&job.id);
        return;
    }

    update_download_row(
        &job.state,
        &job.storage_root,
        job.id,
        STATUS_RUNNING,
        -1,
        0,
        None,
        None,
    );

    let outcome = execute_download(&job);

    if job.cancel.load(Ordering::SeqCst) {
        remove_final_target(&job);
        job.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancels
            .remove(&job.id);
        return;
    }

    match outcome {
        Ok(done) => {
            let final_mime = if !job.mime_hint.is_empty() {
                job.mime_hint.clone()
            } else if let Some(ct) = done.content_type.filter(|s| !s.is_empty()) {
                ct
            } else {
                shared_storage::mime_of_name(&job.target.guest_path)
                    .unwrap_or("application/octet-stream")
                    .to_string()
            };
            let mediaprovider_uri = if job.scannable {
                job.target.shared_rel.as_deref().and_then(|rel| {
                    job.shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .scan_downloaded_file(rel, Some(&job.caller_pkg), Some(&final_mime))
                        .ok()
                        .flatten()
                        .map(|row| media_uri_for_row(&row))
                })
            } else {
                None
            };
            update_download_row(
                &job.state,
                &job.storage_root,
                job.id,
                STATUS_SUCCESS,
                done.bytes_written,
                done.bytes_written,
                Some(&final_mime),
                mediaprovider_uri.as_deref(),
            );
            if mediaprovider_uri.is_some() {
                mark_download_scanned(&job.state, &job.storage_root, job.id);
            }
            let mut state = job
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.cancels.remove(&job.id);
            state.notify_complete(job.id, &job.notification_package);
        }
        Err(DownloadFailure::PausedNoNetwork) => {
            update_download_row(
                &job.state,
                &job.storage_root,
                job.id,
                STATUS_WAITING_FOR_NETWORK,
                -1,
                0,
                None,
                None,
            );
            job.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .cancels
                .remove(&job.id);
        }
        Err(DownloadFailure::Status(code)) => {
            update_download_row(
                &job.state,
                &job.storage_root,
                job.id,
                code,
                -1,
                0,
                None,
                None,
            );
            let mut state = job
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.cancels.remove(&job.id);
            state.notify_complete(job.id, &job.notification_package);
        }
    }
}

struct DownloadDone {
    bytes_written: i64,
    content_type: Option<String>,
}

enum DownloadFailure {
    PausedNoNetwork,
    Status(i64),
}

struct StagedFile {
    dir_fd: OwnedFd,
    path: PathBuf,
    name: String,
    removed: bool,
}

impl StagedFile {
    fn create(root: &Path, id: i64) -> io::Result<Self> {
        let dir_fd = open_dir_components(
            root,
            &[DOWNLOADS_DIR.to_string(), "staging".to_string()],
            true,
        )?;
        let _ = rustix::fs::fchmod(&dir_fd, Mode::RWXU);
        let mut last_error = io::Error::new(io::ErrorKind::AlreadyExists, "staging name");
        for _ in 0..16 {
            let nonce = random_hex(16)?;
            let name = format!("{id}-{nonce}.part");
            let flag = OFlags::WRONLY
                | OFlags::CREATE
                | OFlags::EXCL
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC;
            match rustix::fs::openat(&dir_fd, name.as_str(), flag, Mode::RUSR | Mode::WUSR) {
                Ok(fd) => {
                    drop(fd);
                    let path = root
                        .join(DOWNLOADS_DIR)
                        .join("staging")
                        .join(&name);
                    return Ok(Self {
                        dir_fd,
                        path,
                        name,
                        removed: false,
                    });
                }
                Err(error) if error == Errno::EXIST => {
                    last_error = errno_to_io(error);
                }
                Err(error) => return Err(errno_to_io(error)),
            }
        }
        Err(last_error)
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn open_read(&self) -> io::Result<File> {
        let fd = rustix::fs::openat(
            &self.dir_fd,
            self.name.as_str(),
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(errno_to_io)?;
        let stat = rustix::fs::fstat(&fd).map_err(errno_to_io)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "staged download is not a regular file",
            ));
        }
        Ok(File::from(fd))
    }

    fn size(&self) -> Option<u64> {
        let stat = rustix::fs::statat(
            &self.dir_fd,
            self.name.as_str(),
            AtFlags::SYMLINK_NOFOLLOW,
        )
        .ok()?;
        (FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile)
            .then(|| u64::try_from(stat.st_size).unwrap_or(0))
    }

    fn remove(&mut self) {
        if !self.removed {
            let _ = rustix::fs::unlinkat(&self.dir_fd, self.name.as_str(), AtFlags::empty());
            self.removed = true;
        }
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        self.remove();
    }
}

fn execute_download(job: &DownloadJob) -> std::result::Result<DownloadDone, DownloadFailure> {
    let mut staged = StagedFile::create(&job.storage_root, job.id)
        .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
    let mut headers = job.headers.clone();
    let mut current_url = job.url.clone();
    for _hop in 0..=MAX_REDIRECTS {
        if job.cancel.load(Ordering::SeqCst) {
            return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
        }
        if !crate::network::session_has_network() || crate::network::offline() {
            return Err(DownloadFailure::PausedNoNetwork);
        }
        let parsed = ParsedUrl::parse(&current_url)
            .ok_or(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;

        let ip = resolve_session_host(&parsed.host)?;
        let egress_sock = job
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resolve_egress_socket()
            .map_err(|_| DownloadFailure::PausedNoNetwork)?;

        let step = download_hop(
            &parsed,
            ip,
            &egress_sock,
            &headers,
            &staged,
            &job.cancel,
            &job.state,
            &job.storage_root,
            job.id,
        )?;

        match step {
            HopOutcome::Complete(done) => {
                write_staged_to_target(job, &mut staged)?;
                staged.remove();
                return Ok(done);
            }
            HopOutcome::Redirect(location) => {
                let next_raw = resolve_redirect_url(&parsed, &location)
                    .ok_or(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
                let next_parsed = ParsedUrl::parse(&next_raw)
                    .ok_or(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
                if !same_origin(&parsed, &next_parsed) {
                    strip_sensitive_headers(&mut headers);
                }
                current_url = next_raw;
            }
        }
    }
    Err(DownloadFailure::Status(STATUS_TOO_MANY_REDIRECTS))
}

fn write_staged_to_target(
    job: &DownloadJob,
    staged: &StagedFile,
) -> std::result::Result<(), DownloadFailure> {
    let mut src = staged
        .open_read()
        .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
    let mut dst = match &job.target.kind {
        DestKind::Shared { rel } => {
            let caller = storage_caller_for(&job.permissions, job.uid);
            let parent = rel.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
            let mut shared = job
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !parent.is_empty() {
                shared
                    .make_directories(parent)
                    .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
            }
            let flags = (OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL).bits() as i32;
            let opened = shared
                .open(&caller, rel, flags)
                .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
            File::from(opened.fd)
        }
        DestKind::PrivateData { root_rel } => create_regular_excl_rel(&job.storage_root, root_rel)
            .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?,
        DestKind::Cache { name } => {
            let rel = format!("{DOWNLOADS_DIR}/{name}");
            create_regular_excl_rel(&job.storage_root, &rel)
                .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?
        }
    };
    io::copy(&mut src, &mut dst).map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
    dst.flush()
        .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
    Ok(())
}

enum HopOutcome {
    Complete(DownloadDone),
    Redirect(String),
}

#[allow(clippy::too_many_arguments)]
fn download_hop(
    url: &ParsedUrl,
    ip: IpAddr,
    egress_sock: &Path,
    headers: &[(String, String)],
    staged: &StagedFile,
    cancel: &AtomicBool,
    state: &Arc<Mutex<DownloadState>>,
    storage_root: &Path,
    id: i64,
) -> std::result::Result<HopOutcome, DownloadFailure> {
    let token = random_hex(16).map_err(|_| DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
    let bridge_port = listener
        .local_addr()
        .map_err(|_| DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?
        .port();
    let mut bridge = BridgeGuard::spawn(
        listener,
        token.clone(),
        url.host.clone(),
        url.port,
        egress_sock.to_path_buf(),
        ip,
    );

    let mut cmd = Command::new("curl");
    cmd.arg("--disable")
        .arg("--silent")
        .arg("--show-error")
        .arg("--globoff")
        .arg("--proto")
        .arg("=http,https")
        .arg("--proto-redir")
        .arg("=http,https")
        .arg("--proxy")
        .arg(format!("http://127.0.0.1:{bridge_port}"))
        .arg("--proxytunnel")
        .arg("--proxy-header")
        .arg(format!("Proxy-Authorization: Bearer {token}"))
        .arg("--noproxy")
        .arg("")
        .arg("--max-filesize")
        .arg(MAX_DOWNLOAD_BYTES)
        .arg("--connect-timeout")
        .arg("15")
        .arg("--max-time")
        .arg("180")
        .arg("--output")
        .arg(staged.path())
        .arg("--write-out")
        .arg("%{http_code}\n%{content_type}\n%{redirect_url}\n%{size_download}\n");
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
    {
        cmd.arg("--user-agent").arg("AndroidDownloadManager");
    }
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("proxy-authorization") {
            continue;
        }
        if valid_header_name(name) && valid_header_value(value) {
            cmd.arg("-H").arg(format!("{name}: {value}"));
        }
    }
    cmd.arg("--")
        .arg(&url.raw)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = ChildGuard::spawn(&mut cmd)
        .map_err(|_| DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
    let mut stdout = child.child.stdout.take();
    let mut last_bytes: i64 = 0;
    let mut last_report = Instant::now();
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
        }
        if !crate::network::session_has_network() || crate::network::offline() {
            return Err(DownloadFailure::PausedNoNetwork);
        }
        if let Some(len) = staged.size() {
            let len = i64::try_from(len).unwrap_or(0);
            if len != last_bytes
                && (last_report.elapsed() >= Duration::from_millis(500)
                    || (len - last_bytes).abs() >= 1024 * 1024)
            {
                update_download_progress(state, storage_root, id, len);
                last_bytes = len;
                last_report = Instant::now();
            }
        }
        match child.child.try_wait() {
            Ok(Some(status)) => {
                child.reaped = true;
                break status;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR)),
        }
    };
    bridge.finish();

    let mut out = String::new();
    if let Some(mut pipe) = stdout.take() {
        let _ = pipe.read_to_string(&mut out);
    }
    if !status.success() {
        return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
    }
    let mut lines = out.lines();
    let http_status = lines
        .next()
        .map(str::trim)
        .and_then(|line| line.parse::<i64>().ok())
        .ok_or(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
    let content_type = lines
        .next()
        .map(|value| value.split(';').next().unwrap_or("").trim().to_string())
        .filter(|value| !value.is_empty());
    let redirect = lines.next().unwrap_or("").trim().to_string();
    let size_download = lines
        .next()
        .and_then(|line| line.trim().parse::<i64>().ok())
        .unwrap_or_else(|| {
            staged
                .size()
                .map(|len| i64::try_from(len).unwrap_or(0))
                .unwrap_or(0)
        });

    if matches!(http_status, 301 | 302 | 303 | 307 | 308) {
        if !redirect.is_empty() {
            return Ok(HopOutcome::Redirect(redirect));
        }
        return Err(DownloadFailure::Status(STATUS_UNHANDLED_HTTP_CODE));
    }
    if !(200..300).contains(&http_status) {
        let code = if (400..600).contains(&http_status) {
            http_status
        } else {
            STATUS_UNHANDLED_HTTP_CODE
        };
        return Err(DownloadFailure::Status(code));
    }

    Ok(HopOutcome::Complete(DownloadDone {
        bytes_written: size_download.max(0),
        content_type,
    }))
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}

impl ChildGuard {
    fn spawn(cmd: &mut Command) -> io::Result<Self> {
        let child = cmd.spawn()?;
        Ok(Self {
            child,
            reaped: false,
        })
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct BridgeGuard {
    done: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl BridgeGuard {
    fn spawn(
        listener: TcpListener,
        token: String,
        host: String,
        port: u16,
        egress_sock: PathBuf,
        ip: IpAddr,
    ) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let done_bridge = Arc::clone(&done);
        let handle = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            loop {
                if done_bridge.load(Ordering::SeqCst) {
                    return;
                }
                match listener.accept() {
                    Ok((tcp, _)) => {
                        let _ = handle_bridge_connection(
                            tcp,
                            &token,
                            &host,
                            port,
                            &egress_sock,
                            ip,
                            &done_bridge,
                        );
                        if done_bridge.load(Ordering::SeqCst) {
                            return;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => return,
                }
            }
        });
        Self {
            done,
            handle: Some(handle),
        }
    }

    fn finish(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        self.finish();
    }
}

fn handle_bridge_connection(
    mut tcp: TcpStream,
    token: &str,
    expected_host: &str,
    expected_port: u16,
    egress_sock: &Path,
    ip: IpAddr,
    done: &AtomicBool,
) -> io::Result<()> {
    let _ = tcp.set_nodelay(true);
    let timeout = Some(Duration::from_millis(100));
    let _ = tcp.set_read_timeout(timeout);
    let _ = tcp.set_write_timeout(timeout);
    let mut header = Vec::with_capacity(512);
    let mut buf = [0u8; 512];
    let deadline = Instant::now() + Duration::from_secs(5);
    let (head, leftover) = loop {
        if done.load(Ordering::SeqCst) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = tcp.write_all(b"HTTP/1.1 408 Request Timeout\r\nContent-Length: 0\r\n\r\n");
            return Ok(());
        }
        match tcp.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                header.extend_from_slice(&buf[..n]);
                if header.len() > MAX_CONNECT_HEADER_BYTES {
                    let _ = tcp.write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\n\r\n");
                    return Ok(());
                }
                if let Some(pos) = header
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                {
                    let head = String::from_utf8_lossy(&header[..pos]).into_owned();
                    let leftover = header[pos + 4..].to_vec();
                    break (head, leftover);
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => return Ok(()),
        }
    };
    if !bridge_request_authorized(&head, token, expected_host, expected_port) {
        let _ = tcp.write_all(
            b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n",
        );
        return Ok(());
    }
    let mut unix = match connect_via_egress(egress_sock, ip, expected_port) {
        Ok(stream) => stream,
        Err(_) => {
            let _ = tcp.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            return Ok(());
        }
    };
    if tcp
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_err()
    {
        return Ok(());
    }
    if !leftover.is_empty() && unix.write_all(&leftover).is_err() {
        return Ok(());
    }
    bridge_connection(tcp, unix, done);
    Ok(())
}

fn bridge_request_authorized(head: &str, token: &str, expected_host: &str, expected_port: u16) -> bool {
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    if parts.next() != Some("CONNECT") {
        return false;
    }
    let Some(target) = parts.next() else {
        return false;
    };
    let Some(version) = parts.next() else {
        return false;
    };
    if !version.starts_with("HTTP/1.") || parts.next().is_some() {
        return false;
    }
    if !connect_target_matches(target, expected_host, expected_port) {
        return false;
    }
    let expected = format!("Bearer {token}");
    let mut authorized = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("proxy-authorization") {
            if !constant_time_eq(value.trim().as_bytes(), expected.as_bytes()) {
                return false;
            }
            authorized = true;
        }
    }
    authorized
}

fn connect_target_matches(target: &str, expected_host: &str, expected_port: u16) -> bool {
    let Some((target_host, target_port)) = parse_connect_target(target) else {
        return false;
    };
    if target_port != expected_port {
        return false;
    }
    if let (Ok(target_ip), Ok(expected_ip)) = (
        target_host.parse::<IpAddr>(),
        expected_host.parse::<IpAddr>(),
    ) {
        return target_ip == expected_ip;
    }
    target_host.eq_ignore_ascii_case(expected_host)
}

fn parse_connect_target(target: &str) -> Option<(String, u16)> {
    if let Some(rest) = target.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let port_str = rest[end + 1..].strip_prefix(':')?;
        let port = parse_strict_port(port_str)?;
        Some((host.to_string(), port))
    } else {
        let (host, port_str) = target.rsplit_once(':')?;
        if host.is_empty() || host.contains(':') {
            return None;
        }
        let port = parse_strict_port(port_str)?;
        Some((host.to_string(), port))
    }
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

fn bridge_connection(mut tcp: TcpStream, mut unix: UnixStream, done: &AtomicBool) {
    let _ = tcp.set_nodelay(true);
    let timeout = Some(Duration::from_millis(100));
    let _ = tcp.set_read_timeout(timeout);
    let _ = tcp.set_write_timeout(timeout);
    let _ = unix.set_read_timeout(timeout);
    let _ = unix.set_write_timeout(timeout);
    let (Ok(mut tcp_read), Ok(mut unix_read)) = (tcp.try_clone(), unix.try_clone()) else {
        return;
    };
    std::thread::scope(|scope| {
        let up = scope.spawn(|| {
            pump_stream(&mut tcp_read, &mut unix, done, |stream: &mut UnixStream| {
                let _ = stream.shutdown(Shutdown::Write);
            });
        });
        pump_stream(
            &mut unix_read,
            &mut tcp,
            done,
            |stream: &mut TcpStream| {
                let _ = stream.shutdown(Shutdown::Write);
            },
        );
        let _ = up.join();
    });
}

fn pump_stream<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    done: &AtomicBool,
    mut shutdown: impl FnMut(&mut W),
) {
    let mut buf = [0u8; STREAM_CHUNK_BYTES];
    while !done.load(Ordering::SeqCst) {
        match reader.read(&mut buf) {
            Ok(0) => {
                shutdown(writer);
                return;
            }
            Ok(n) => {
                let mut offset = 0;
                while offset < n {
                    if done.load(Ordering::SeqCst) {
                        return;
                    }
                    match writer.write(&buf[offset..n]) {
                        Ok(0) => {
                            shutdown(writer);
                            return;
                        }
                        Ok(written) => offset += written,
                        Err(error)
                            if error.kind() == io::ErrorKind::WouldBlock
                                || error.kind() == io::ErrorKind::TimedOut => {}
                        Err(_) => {
                            shutdown(writer);
                            return;
                        }
                    }
                }
            }
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock
                    || error.kind() == io::ErrorKind::TimedOut => {}
            Err(_) => {
                shutdown(writer);
                return;
            }
        }
    }
}

fn request_session_proxy(
    netd_socket: &Path,
    relay_session: &str,
) -> std::result::Result<PathBuf, String> {
    let mut stream = UnixStream::connect(netd_socket).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    let req = serde_json::json!({"op": "session-proxy", "session": relay_session});
    let mut line = req.to_string();
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.flush())
        .map_err(|e| e.to_string())?;
    let mut reader = BufReader::new(stream);
    let mut reply_line = String::new();
    let n = reader.read_line(&mut reply_line).map_err(|e| e.to_string())?;
    if n == 0 {
        return Err("netd closed connection".to_string());
    }
    let reply: serde_json::Value =
        serde_json::from_str(reply_line.trim()).map_err(|e| e.to_string())?;
    if reply["ok"].as_bool() != Some(true) {
        return Err(reply["error"]["message"]
            .as_str()
            .unwrap_or("session-proxy failed")
            .to_string());
    }
    let path = reply["socket"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "session-proxy reply missing socket".to_string())?;
    Ok(PathBuf::from(path))
}

fn connect_via_egress(egress_sock: &Path, ip: IpAddr, port: u16) -> io::Result<UnixStream> {
    let mut stream = UnixStream::connect(egress_sock)?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let req = format!("CONNECT {ip} {port}\n");
    stream.write_all(req.as_bytes())?;
    stream.flush()?;
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if stream.read(&mut byte)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "egress closed before reply",
            ));
        }
        if byte[0] == b'\n' {
            break;
        }
        line.push(byte[0]);
        if line.len() > 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "egress reply too long",
            ));
        }
    }
    let reply = String::from_utf8_lossy(&line);
    if reply.trim() != "OK" {
        return Err(io::Error::new(
            io::ErrorKind::ConnectionRefused,
            reply.trim().to_string(),
        ));
    }
    Ok(stream)
}

fn resolve_session_host(host: &str) -> std::result::Result<IpAddr, DownloadFailure> {
    let trimmed = host.trim_end_matches('.');
    let bare = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    if crate::network::host_blocked(bare) {
        crate::network::note_blocked_lookup();
        return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
    }
    if bare.eq_ignore_ascii_case("localhost")
        || bare.to_ascii_lowercase().ends_with(".localhost")
    {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(ip);
    }
    if !is_valid_ldh_hostname(bare) || looks_numeric_host(bare) {
        return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
    }
    let egress = crate::network::session_egress().ok_or(DownloadFailure::PausedNoNetwork)?;
    resolve_via_dnsproxyd(&egress.dns_socket, bare)
        .ok_or(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))
}

fn resolve_via_dnsproxyd(path: &Path, host: &str) -> Option<IpAddr> {
    if !is_valid_ldh_hostname(host) {
        return None;
    }
    let mut stream = UnixStream::connect(path).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok()?;
    let request = format!("getaddrinfo {host} ^ 1024 0 1 0 0\0");
    stream.write_all(request.as_bytes()).ok()?;
    stream.flush().ok()?;
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).ok()?;
    if &head != b"222\0" {
        return None;
    }
    loop {
        let mut tag = [0u8; 4];
        stream.read_exact(&mut tag).ok()?;
        if i32::from_be_bytes(tag) != 1 {
            return None;
        }
        let mut fields = [0u8; 20];
        stream.read_exact(&mut fields).ok()?;
        let family = i32::from_be_bytes([fields[4], fields[5], fields[6], fields[7]]);
        let addrlen = i32::from_be_bytes([fields[16], fields[17], fields[18], fields[19]]);
        if !(0..=64).contains(&addrlen) {
            return None;
        }
        let mut addr = vec![0u8; addrlen as usize];
        stream.read_exact(&mut addr).ok()?;
        let mut name_len = [0u8; 4];
        stream.read_exact(&mut name_len).ok()?;
        let name_len = i32::from_be_bytes(name_len);
        if !(0..=1024).contains(&name_len) {
            return None;
        }
        if name_len > 0 {
            let mut name = vec![0u8; name_len as usize];
            stream.read_exact(&mut name).ok()?;
        }
        if family == 2 && addr.len() >= 8 {
            return Some(IpAddr::V4(Ipv4Addr::new(
                addr[4], addr[5], addr[6], addr[7],
            )));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn update_download_row(
    state: &Arc<Mutex<DownloadState>>,
    storage_root: &Path,
    id: i64,
    status: i64,
    total_bytes: i64,
    current_bytes: i64,
    mimetype: Option<&str>,
    mediaprovider_uri: Option<&str>,
) {
    let mut guard = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Ok(db) = guard.ensure_db(storage_root) {
        let _ = db.execute(
            "UPDATE downloads SET status = ?1, total_bytes = CASE WHEN ?2 >= 0 THEN ?2 ELSE total_bytes END, \
             current_bytes = ?3, lastmod = ?4, \
             mimetype = COALESCE(?5, mimetype), \
             mediaprovider_uri = COALESCE(?6, mediaprovider_uri) \
             WHERE _id = ?7",
            &[
                SqlValue::Integer(status),
                SqlValue::Integer(total_bytes),
                SqlValue::Integer(current_bytes),
                SqlValue::Integer(now_millis()),
                mimetype.map_or(SqlValue::Null, |m| SqlValue::Text(m.to_string())),
                mediaprovider_uri.map_or(SqlValue::Null, |u| SqlValue::Text(u.to_string())),
                SqlValue::Integer(id),
            ],
            false,
        );
    }
}

fn update_download_progress(
    state: &Arc<Mutex<DownloadState>>,
    storage_root: &Path,
    id: i64,
    current_bytes: i64,
) {
    let mut guard = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Ok(db) = guard.ensure_db(storage_root) {
        let _ = db.execute(
            "UPDATE downloads SET current_bytes = ?1, lastmod = ?2 WHERE _id = ?3",
            &[
                SqlValue::Integer(current_bytes),
                SqlValue::Integer(now_millis()),
                SqlValue::Integer(id),
            ],
            false,
        );
    }
}

fn mark_download_scanned(
    state: &Arc<Mutex<DownloadState>>,
    storage_root: &Path,
    id: i64,
) {
    let mut guard = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Ok(db) = guard.ensure_db(storage_root) {
        let _ = db.execute(
            "UPDATE downloads SET scanned = ?1 WHERE _id = ?2",
            &[
                SqlValue::Integer(MEDIA_SCANNED),
                SqlValue::Integer(id),
            ],
            false,
        );
    }
}

#[derive(Debug, Clone)]
struct ParsedUrl {
    raw: String,
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

impl ParsedUrl {
    fn parse(raw: &str) -> Option<Self> {
        let raw_no_frag = raw.split('#').next().unwrap_or(raw);
        if raw_no_frag.is_empty()
            || raw_no_frag
                .bytes()
                .any(|b| b <= 0x20 || b == 0x7f || b == b'\\')
        {
            return None;
        }
        let (https, rest) = if raw_no_frag
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
        {
            (false, &raw_no_frag[7..])
        } else if raw_no_frag
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https://"))
        {
            (true, &raw_no_frag[8..])
        } else {
            return None;
        };
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') {
            return None;
        }
        let (authority, path_and_query) = match rest.find(['/', '?']) {
            Some(idx) if rest.as_bytes()[idx] == b'?' => {
                (&rest[..idx], format!("/{}", &rest[idx..]))
            }
            Some(idx) => (&rest[..idx], rest[idx..].to_string()),
            None => (rest, "/".to_string()),
        };
        if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
            return None;
        }
        let default_port = if https { 443 } else { 80 };
        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let end = bracketed.find(']')?;
            let inner = &bracketed[..end];
            let ipv6: Ipv6Addr = inner.parse().ok()?;
            let after = &bracketed[end + 1..];
            let port = if after.is_empty() {
                default_port
            } else if let Some(port_str) = after.strip_prefix(':') {
                parse_strict_port(port_str)?
            } else {
                return None;
            };
            (ipv6.to_string(), port)
        } else {
            if authority.contains('[') || authority.contains(']') {
                return None;
            }
            if let Some((host_part, port_str)) = authority.rsplit_once(':') {
                if host_part.is_empty() || host_part.contains(':') {
                    return None;
                }
                let port = parse_strict_port(port_str)?;
                (validate_authority_host(host_part)?, port)
            } else {
                (validate_authority_host(authority)?, default_port)
            }
        };
        let canonical_host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let canonical_authority = if port == default_port {
            canonical_host
        } else {
            format!("{canonical_host}:{port}")
        };
        let scheme = if https { "https" } else { "http" };
        Some(Self {
            raw: format!("{scheme}://{canonical_authority}{path_and_query}"),
            https,
            host,
            port,
            path_and_query,
        })
    }

    fn authority_host(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }
}

fn parse_strict_port(port: &str) -> Option<u16> {
    if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok()?;
    (port != 0).then_some(port)
}

fn validate_authority_host(host: &str) -> Option<String> {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return None;
    }
    if let Some(ipv4) = parse_strict_ipv4(host) {
        return Some(ipv4.to_string());
    }
    if !is_valid_ldh_hostname(host) || looks_numeric_host(host) {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

fn parse_strict_ipv4(input: &str) -> Option<Ipv4Addr> {
    let mut parts = input.split('.');
    let mut octets = [0u8; 4];
    for octet in &mut octets {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        let value: u16 = part.parse().ok()?;
        if value > 255 {
            return None;
        }
        *octet = value as u8;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(Ipv4Addr::from(octets))
}

fn is_valid_ldh_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.iter().any(|label| {
        label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    }) {
        return false;
    }
    let last = labels.last().copied().unwrap_or("");
    !last.bytes().all(|b| b.is_ascii_digit())
}

fn looks_numeric_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.is_empty() {
        return true;
    }
    labels.iter().all(|label| {
        if label.is_empty() {
            return false;
        }
        if label.bytes().all(|b| b.is_ascii_digit()) {
            return true;
        }
        let lower = label.to_ascii_lowercase();
        lower
            .strip_prefix("0x")
            .is_some_and(|tail| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

fn same_origin(left: &ParsedUrl, right: &ParsedUrl) -> bool {
    left.https == right.https
        && left.host.eq_ignore_ascii_case(&right.host)
        && left.port == right.port
}

fn strip_sensitive_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| {
        !(name.eq_ignore_ascii_case("authorization")
            || name.eq_ignore_ascii_case("cookie")
            || name.eq_ignore_ascii_case("proxy-authorization"))
    });
}

fn resolve_redirect_url(base: &ParsedUrl, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Some(loc.to_string());
    }
    let scheme = if base.https { "https" } else { "http" };
    let default_port = if base.https { 443 } else { 80 };
    let host = base.authority_host();
    let host_port = if base.port == default_port {
        host
    } else {
        format!("{host}:{}", base.port)
    };
    if let Some(rest) = loc.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    if loc.starts_with('/') {
        return Some(format!("{scheme}://{host_port}{loc}"));
    }
    if let Some(query) = loc.strip_prefix('?') {
        let path = base
            .path_and_query
            .split('?')
            .next()
            .unwrap_or("/");
        return Some(format!("{scheme}://{host_port}{path}?{query}"));
    }
    let base_dir = base
        .path_and_query
        .split('?')
        .next()
        .unwrap_or("/")
        .rsplit_once('/')
        .map(|(dir, _)| dir)
        .unwrap_or("");
    Some(format!("{scheme}://{host_port}{base_dir}/{loc}"))
}

fn random_hex(bytes: usize) -> io::Result<String> {
    let mut buf = vec![0u8; bytes];
    let mut file = File::open("/dev/urandom")?;
    file.read_exact(&mut buf)?;
    let mut out = String::with_capacity(bytes * 2);
    for byte in buf {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn valid_header_value(value: &str) -> bool {
    !value.bytes().any(|b| b < 0x20 || b == 0x7f)
}

struct ParsedDownloadUri {
    id: Option<i64>,
    all_downloads: bool,
}

fn parse_download_uri(uri: &str) -> Result<ParsedDownloadUri> {
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let rest = path
        .strip_prefix("content://downloads")
        .ok_or_else(|| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "downloads".into(),
            detail: format!("not a downloads URI: {uri}"),
        })?;
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["my_downloads"] | ["download"] | ["public_downloads"] => Ok(ParsedDownloadUri {
            id: None,
            all_downloads: false,
        }),
        ["my_downloads", id] | ["download", id] | ["public_downloads", id] => {
            let id = id.parse::<i64>().map_err(|_| {
                ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    format!("Invalid download id in {uri}"),
                )
            })?;
            Ok(ParsedDownloadUri {
                id: Some(id),
                all_downloads: false,
            })
        }
        ["all_downloads"] => Ok(ParsedDownloadUri {
            id: None,
            all_downloads: true,
        }),
        ["all_downloads", id] => {
            let id = id.parse::<i64>().map_err(|_| {
                ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    format!("Invalid download id in {uri}"),
                )
            })?;
            Ok(ParsedDownloadUri {
                id: Some(id),
                all_downloads: true,
            })
        }
        _ => Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Unknown/Invalid URI {uri}"),
        )),
    }
}

enum DestKind {
    Shared { rel: String },
    PrivateData { root_rel: String },
    Cache { name: String },
}

struct ValidatedDest {
    guest_path: String,
    kind: DestKind,
    shared_rel: Option<String>,
}

enum ExistingPath {
    Cache(String),
    PrivateData(String),
    Shared(String),
}

fn parse_file_uri_path(raw: &str) -> Result<String> {
    let rest = raw.strip_prefix("file://").ok_or_else(|| {
        ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Not a file URI: {raw}"),
        )
    })?;
    let path = rest.split(['?', '#']).next().unwrap_or(rest);
    if path.is_empty() || !path.starts_with('/') {
        return Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Invalid file URI: {raw}"),
        ));
    }
    Ok(percent_decode(path))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn checked_components(rel: &str) -> std::result::Result<Vec<String>, String> {
    if rel.is_empty() {
        return Ok(Vec::new());
    }
    if rel.starts_with('/') {
        return Err("absolute path".into());
    }
    for component in Path::new(rel).components() {
        match component {
            Component::Normal(name) => {
                let Some(name) = name.to_str() else {
                    return Err("non-UTF-8 path".into());
                };
                if name.as_bytes().contains(&0) || name.contains('\\') {
                    return Err("invalid path character".into());
                }
            }
            _ => return Err("path traversal component".into()),
        }
    }
    let mut out = Vec::new();
    for part in rel.split('/') {
        if part.is_empty() {
            return Err("empty path component".into());
        }
        out.push(part.to_string());
    }
    Ok(out)
}

fn validate_destination_path(
    raw_path: &str,
    caller_pkg: &str,
    root: &Path,
    allow_downloads_dir_only: bool,
) -> Result<ValidatedDest> {
    if raw_path.is_empty()
        || raw_path.split('/').any(|part| part == "..")
        || raw_path.contains('\0')
        || raw_path.contains('\\')
    {
        return Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Invalid file path: {raw_path}"),
        ));
    }
    let Some(rel) = shared_storage::relative(raw_path) else {
        return Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("Destination must be on external storage: {raw_path}"),
        ));
    };
    checked_components(&rel).map_err(|detail| {
        ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Invalid file path: {raw_path}: {detail}"),
        )
    })?;
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("Cannot download directly to external storage root: {raw_path}"),
        ));
    }
    let guest_path = format!("{GUEST_ROOT}/{rel}");

    if is_android_private_rel(&rel) {
        let owner_pkg = parts.get(2).copied().unwrap_or("");
        if parts.len() < 4 || owner_pkg.is_empty() || owner_pkg != caller_pkg {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Cannot download files into other app's private directories: {guest_path}"),
            ));
        }
        if is_android_data_rel(&rel) {
            let root_rel = format!("{owner_pkg}/{rel}");
            match inspect_beneath(root, &root_rel) {
                Ok(_) | Err(InspectError::Io(_)) => {}
                Err(InspectError::Symlink) => {
                    return Err(ServiceError::android(
                        crate::exception::EX_SECURITY,
                        format!("Destination path contains a symbolic link: {guest_path}"),
                    ));
                }
            }
            return Ok(ValidatedDest {
                guest_path,
                kind: DestKind::PrivateData { root_rel },
                shared_rel: None,
            });
        }
        let volume_rel = format!("{}/volume/{rel}", shared_storage::SHARED_DIR);
        match inspect_beneath(root, &volume_rel) {
            Ok(_) | Err(InspectError::Io(_)) => {}
            Err(InspectError::Symlink) => {
                return Err(ServiceError::android(
                    crate::exception::EX_SECURITY,
                    format!("Destination path contains a symbolic link: {guest_path}"),
                ));
            }
        }
        return Ok(ValidatedDest {
            guest_path,
            kind: DestKind::Shared { rel: rel.clone() },
            shared_rel: Some(rel),
        });
    }

    let top = parts[0];
    let allowed = if allow_downloads_dir_only {
        top.eq_ignore_ascii_case("Download")
    } else {
        DEFAULT_DIRECTORIES
            .iter()
            .any(|dir| dir.eq_ignore_ascii_case(top))
    };
    if !allowed {
        return Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("Unsupported path {guest_path}"),
        ));
    }
    let volume_rel = format!("{}/volume/{rel}", shared_storage::SHARED_DIR);
    match inspect_beneath(root, &volume_rel) {
        Ok(_) | Err(InspectError::Io(_)) => {}
        Err(InspectError::Symlink) => {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Destination path contains a symbolic link: {guest_path}"),
            ));
        }
    }
    Ok(ValidatedDest {
        guest_path,
        kind: DestKind::Shared { rel: rel.clone() },
        shared_rel: Some(rel),
    })
}

fn is_android_private_rel(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').filter(|part| !part.is_empty()).collect();
    parts.len() >= 2
        && parts[0].eq_ignore_ascii_case("Android")
        && (parts[1].eq_ignore_ascii_case("data")
            || parts[1].eq_ignore_ascii_case("obb")
            || parts[1].eq_ignore_ascii_case("media"))
}

fn is_android_data_rel(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').filter(|part| !part.is_empty()).collect();
    parts.len() >= 2
        && parts[0].eq_ignore_ascii_case("Android")
        && parts[1].eq_ignore_ascii_case("data")
}

fn classify_existing_path(guest_path: &str) -> Option<ExistingPath> {
    if let Some(name) = guest_path.strip_prefix(CACHE_GUEST_PREFIX) {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
            || name.as_bytes().contains(&0)
        {
            return None;
        }
        return Some(ExistingPath::Cache(name.to_string()));
    }
    if guest_path.split('/').any(|part| part == "..")
        || guest_path.contains('\0')
        || guest_path.contains('\\')
    {
        return None;
    }
    let rel = shared_storage::relative(guest_path)?;
    if checked_components(&rel).is_err() {
        return None;
    }
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2
        && parts[0].eq_ignore_ascii_case("Android")
        && parts[1].eq_ignore_ascii_case("data")
    {
        if parts.len() < 3 {
            return None;
        }
        let owner = parts[2];
        return Some(ExistingPath::PrivateData(format!("{owner}/{rel}")));
    }
    Some(ExistingPath::Shared(rel))
}

fn default_scan_columns(destination: i64, path: Option<&str>) -> (i64, i64) {
    match destination {
        DESTINATION_EXTERNAL => (MEDIA_NOT_SCANNED, 1),
        DESTINATION_FILE_URI | DESTINATION_NON_DOWNLOADMANAGER_DOWNLOAD => {
            let Some(rel) = path.and_then(shared_storage::relative) else {
                return (MEDIA_NOT_SCANNED, 0);
            };
            if is_android_private_rel(&rel) {
                (MEDIA_NOT_SCANNABLE, 0)
            } else {
                let top = rel.split('/').next().unwrap_or("");
                if top.eq_ignore_ascii_case("Download") {
                    (MEDIA_NOT_SCANNED, 1)
                } else {
                    (MEDIA_NOT_SCANNED, 0)
                }
            }
        }
        _ => (MEDIA_NOT_SCANNABLE, 0),
    }
}

fn errno_to_io(error: Errno) -> io::Error {
    io::Error::from_raw_os_error(error.raw_os_error())
}

fn open_root_dir(root: &Path) -> io::Result<OwnedFd> {
    rustix::fs::open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(errno_to_io)
}

fn open_dir_components(root: &Path, components: &[String], create: bool) -> io::Result<OwnedFd> {
    let mut dir = open_root_dir(root)?;
    for component in components {
        match rustix::fs::openat(
            &dir,
            component.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => dir = fd,
            Err(Errno::NOENT) if create => {
                match rustix::fs::mkdirat(&dir, component.as_str(), Mode::RWXU) {
                    Ok(()) | Err(Errno::EXIST) => {}
                    Err(error) => return Err(errno_to_io(error)),
                }
                dir = rustix::fs::openat(
                    &dir,
                    component.as_str(),
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(errno_to_io)?;
            }
            Err(error) => return Err(errno_to_io(error)),
        }
    }
    Ok(dir)
}

fn split_rel_parent_name(rel: &str) -> io::Result<(String, String)> {
    let mut components = checked_components(rel)
        .map_err(|detail| io::Error::new(io::ErrorKind::InvalidInput, detail))?;
    let name = components
        .pop()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "empty path"))?;
    Ok((components.join("/"), name))
}

fn open_regular_rel(root: &Path, rel: &str, write: bool) -> io::Result<File> {
    let (parent_rel, name) = split_rel_parent_name(rel)?;
    let mut components = Vec::new();
    if !parent_rel.is_empty() {
        components = parent_rel
            .split('/')
            .map(str::to_string)
            .collect::<Vec<_>>();
    }
    let parent = open_dir_components(root, &components, false)?;
    let flags = if write {
        OFlags::RDWR
    } else {
        OFlags::RDONLY
    } | OFlags::NOFOLLOW
        | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(&parent, name.as_str(), flags, Mode::empty())
        .map_err(errno_to_io)?;
    let stat = rustix::fs::fstat(&fd).map_err(errno_to_io)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(File::from(fd))
}

fn create_regular_excl_rel(root: &Path, rel: &str) -> io::Result<File> {
    let (parent_rel, name) = split_rel_parent_name(rel)?;
    let mut components = Vec::new();
    if !parent_rel.is_empty() {
        components = parent_rel
            .split('/')
            .map(str::to_string)
            .collect::<Vec<_>>();
    }
    let parent = open_dir_components(root, &components, true)?;
    let flags = OFlags::WRONLY
        | OFlags::CREATE
        | OFlags::EXCL
        | OFlags::NOFOLLOW
        | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(
        &parent,
        name.as_str(),
        flags,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(errno_to_io)?;
    let stat = rustix::fs::fstat(&fd).map_err(errno_to_io)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(File::from(fd))
}

fn unlink_beneath(root: &Path, rel: &str) -> io::Result<()> {
    let (parent_rel, name) = split_rel_parent_name(rel)?;
    let mut components = Vec::new();
    if !parent_rel.is_empty() {
        components = parent_rel
            .split('/')
            .map(str::to_string)
            .collect::<Vec<_>>();
    }
    let parent = open_dir_components(root, &components, false)?;
    let stat = match rustix::fs::statat(&parent, name.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(()),
        Err(error) => return Err(errno_to_io(error)),
    };
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile | FileType::Symlink => {
            rustix::fs::unlinkat(&parent, name.as_str(), AtFlags::empty()).map_err(errno_to_io)
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        )),
    }
}

enum Inspect {
    Missing,
    File,
    Dir,
    Other,
}

enum InspectError {
    Symlink,
    Io(io::Error),
}

fn inspect_beneath(root: &Path, rel: &str) -> std::result::Result<Inspect, InspectError> {
    let components = checked_components(rel).map_err(|detail| {
        InspectError::Io(io::Error::new(io::ErrorKind::InvalidInput, detail))
    })?;
    if components.is_empty() {
        return Ok(Inspect::Dir);
    }
    let mut dir = open_root_dir(root).map_err(InspectError::Io)?;
    for (index, component) in components.iter().enumerate() {
        let is_last = index + 1 == components.len();
        let stat = match rustix::fs::statat(&dir, component.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Ok(Inspect::Missing),
            Err(error) => return Err(InspectError::Io(errno_to_io(error))),
        };
        let file_type = FileType::from_raw_mode(stat.st_mode);
        if file_type == FileType::Symlink {
            return Err(InspectError::Symlink);
        }
        if is_last {
            return Ok(match file_type {
                FileType::RegularFile => Inspect::File,
                FileType::Directory => Inspect::Dir,
                _ => Inspect::Other,
            });
        }
        if file_type != FileType::Directory {
            return Err(InspectError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a directory",
            )));
        }
        dir = rustix::fs::openat(
            &dir,
            component.as_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| InspectError::Io(errno_to_io(error)))?;
    }
    Ok(Inspect::Missing)
}

fn map_existing_private_error(guest_path: &str, error: io::Error) -> ServiceError {
    if error.kind() == io::ErrorKind::NotFound {
        return ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("File doesn't exist: {guest_path}"),
        );
    }
    if matches!(
        error.raw_os_error().map(|code| Errno::from_raw_os_error(code)),
        Some(Errno::LOOP) | Some(Errno::NOTDIR) | Some(Errno::PERM) | Some(Errno::ACCESS)
    ) {
        return ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("Permission Denial: cannot access {guest_path}"),
        );
    }
    ServiceError::android(
        crate::exception::EX_ILLEGAL_ARGUMENT,
        format!("File doesn't exist: {guest_path}"),
    )
}

fn map_open_io_error(guest_path: &str, error: io::Error) -> ServiceError {
    if error.kind() == io::ErrorKind::NotFound {
        return ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "openFile".into(),
            detail: format!("File not found: {guest_path}"),
        };
    }
    if matches!(
        error.raw_os_error().map(|code| Errno::from_raw_os_error(code)),
        Some(Errno::LOOP) | Some(Errno::NOTDIR) | Some(Errno::PERM) | Some(Errno::ACCESS)
    ) {
        return ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("Permission Denial: cannot open {guest_path}"),
        );
    }
    ServiceError::BadRequest {
        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
        method: "openFile".into(),
        detail: format!("Failed to open {guest_path}: {error}"),
    }
}

fn map_shared_open_error(code: i32, guest_path: &str) -> ServiceError {
    if code == ENOENT {
        return ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "openFile".into(),
            detail: format!("File not found: {guest_path}"),
        };
    }
    if code == EACCES || code == EPERM {
        return ServiceError::android(
            crate::exception::EX_SECURITY,
            format!("Permission Denial: cannot open {guest_path}"),
        );
    }
    ServiceError::BadRequest {
        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
        method: "openFile".into(),
        detail: format!("Failed to open {guest_path}: errno {code}"),
    }
}

fn shared_parent_writable(
    shared: &mut SharedStorage,
    caller: &StorageCaller,
    rel: &str,
) -> bool {
    let mut parent = rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    while !parent.is_empty() {
        match shared.stat(caller, parent) {
            Ok(stat) if stat.is_dir => {
                return shared.access(caller, parent, W_OK).is_ok();
            }
            Ok(_) => return false,
            Err(code) if code == ENOENT => {
                parent = parent.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
            }
            Err(_) => return false,
        }
    }
    false
}

fn build_where_clause(
    parsed: &ParsedDownloadUri,
    uid: u32,
    has_all: bool,
    selection: Option<&str>,
    selection_args: &[String],
) -> Result<(String, Vec<SqlValue>)> {
    if parsed.all_downloads && !has_all {
        return Err(ServiceError::android(
            crate::exception::EX_SECURITY,
            "Permission Denial: ACCESS_ALL_DOWNLOADS required",
        ));
    }
    let mut clauses: Vec<String> = Vec::new();
    let mut binds: Vec<SqlValue> = Vec::new();
    if let Some(id) = parsed.id {
        clauses.push("_id = ?".to_string());
        binds.push(SqlValue::Integer(id));
    }
    if !has_all {
        clauses.push("uid = ?".to_string());
        binds.push(SqlValue::Integer(i64::from(uid)));
    }
    if let Some(sel) = selection.map(str::trim).filter(|s| !s.is_empty()) {
        let (canonical, params) = parse_selection(sel).map_err(|detail| {
            ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("Invalid selection: {detail}"),
            )
        })?;
        if params != selection_args.len() {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!(
                    "Selection argument count mismatch: expected {params}, got {}",
                    selection_args.len()
                ),
            ));
        }
        clauses.push(format!("({canonical})"));
        for arg in selection_args {
            binds.push(SqlValue::Text(arg.clone()));
        }
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    Ok((where_sql, binds))
}

#[derive(Debug, Clone, PartialEq)]
enum SelToken {
    Ident(String),
    Number(String),
    Str(String),
    Param,
    LParen,
    RParen,
    Comma,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    Like,
    In,
    Is,
    Null,
    Collate,
    NoCase,
    Asc,
    Desc,
}

fn tokenize_selection(input: &str) -> std::result::Result<Vec<SelToken>, String> {
    let bytes = input.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if byte < 0x20 || byte == 0x7f {
            return Err("control character".into());
        }
        match byte {
            b';' => return Err("statement separator".into()),
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => return Err("comment".into()),
            b'*' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => return Err("comment".into()),
            b'-' if i + 1 < bytes.len() && bytes[i + 1] == b'-' => return Err("comment".into()),
            b'\\' => return Err("backslash".into()),
            b'?' => {
                tokens.push(SelToken::Param);
                i += 1;
            }
            b'(' => {
                tokens.push(SelToken::LParen);
                i += 1;
            }
            b')' => {
                tokens.push(SelToken::RParen);
                i += 1;
            }
            b',' => {
                tokens.push(SelToken::Comma);
                i += 1;
            }
            b'=' => {
                tokens.push(SelToken::Eq);
                i += 1;
            }
            b'!' => {
                if bytes.get(i + 1) != Some(&b'=') {
                    return Err("unexpected '!'".into());
                }
                tokens.push(SelToken::Ne);
                i += 2;
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(SelToken::Le);
                    i += 2;
                } else if bytes.get(i + 1) == Some(&b'>') {
                    tokens.push(SelToken::Ne);
                    i += 2;
                } else {
                    tokens.push(SelToken::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    tokens.push(SelToken::Ge);
                    i += 2;
                } else {
                    tokens.push(SelToken::Gt);
                    i += 1;
                }
            }
            b'\'' | b'"' => {
                let quote = byte;
                i += 1;
                let mut value = String::new();
                let mut closed = false;
                while i < bytes.len() {
                    let ch = bytes[i];
                    if ch == quote {
                        if bytes.get(i + 1) == Some(&quote) {
                            value.push(quote as char);
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    if ch < 0x20 || ch == 0x7f {
                        return Err("control character in literal".into());
                    }
                    let rest = &input[i..];
                    let Some(c) = rest.chars().next() else {
                        break;
                    };
                    value.push(c);
                    i += c.len_utf8();
                }
                if !closed {
                    return Err("unterminated literal".into());
                }
                tokens.push(SelToken::Str(value));
            }
            b'-' | b'0'..=b'9' => {
                if byte == b'-' && !bytes.get(i + 1).is_some_and(|b| b.is_ascii_digit()) {
                    return Err("unexpected '-'".into());
                }
                let start = i;
                if byte == b'-' {
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                tokens.push(SelToken::Number(input[start..i].to_string()));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let start = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                tokens.push(ident_or_keyword(&input[start..i]));
            }
            _ => return Err("invalid character".into()),
        }
    }
    Ok(tokens)
}

fn ident_or_keyword(word: &str) -> SelToken {
    if word.eq_ignore_ascii_case("AND") {
        SelToken::And
    } else if word.eq_ignore_ascii_case("OR") {
        SelToken::Or
    } else if word.eq_ignore_ascii_case("NOT") {
        SelToken::Not
    } else if word.eq_ignore_ascii_case("LIKE") {
        SelToken::Like
    } else if word.eq_ignore_ascii_case("IN") {
        SelToken::In
    } else if word.eq_ignore_ascii_case("IS") {
        SelToken::Is
    } else if word.eq_ignore_ascii_case("NULL") {
        SelToken::Null
    } else if word.eq_ignore_ascii_case("COLLATE") {
        SelToken::Collate
    } else if word.eq_ignore_ascii_case("NOCASE") {
        SelToken::NoCase
    } else if word.eq_ignore_ascii_case("ASC") {
        SelToken::Asc
    } else if word.eq_ignore_ascii_case("DESC") {
        SelToken::Desc
    } else {
        SelToken::Ident(word.to_string())
    }
}

struct SelectionParser {
    tokens: Vec<SelToken>,
    pos: usize,
    params: usize,
}

impl SelectionParser {
    fn peek(&self) -> Option<&SelToken> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<SelToken> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn parse_or(&mut self) -> std::result::Result<String, String> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(SelToken::Or)) {
            self.next();
            let right = self.parse_and()?;
            left = format!("({left} OR {right})");
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> std::result::Result<String, String> {
        let mut left = self.parse_not()?;
        while matches!(self.peek(), Some(SelToken::And)) {
            self.next();
            let right = self.parse_not()?;
            left = format!("({left} AND {right})");
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> std::result::Result<String, String> {
        if matches!(self.peek(), Some(SelToken::Not)) {
            self.next();
            let inner = self.parse_not()?;
            return Ok(format!("(NOT {inner})"));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> std::result::Result<String, String> {
        if matches!(self.peek(), Some(SelToken::LParen)) {
            self.next();
            let expr = self.parse_or()?;
            if !matches!(self.next(), Some(SelToken::RParen)) {
                return Err("expected ')'".into());
            }
            return Ok(format!("({expr})"));
        }
        self.parse_predicate()
    }

    fn parse_value(&mut self) -> std::result::Result<String, String> {
        match self.next() {
            Some(SelToken::Param) => {
                self.params += 1;
                Ok("?".to_string())
            }
            Some(SelToken::Str(value)) => {
                Ok(format!("'{}'", value.replace('\'', "''")))
            }
            Some(SelToken::Number(value)) => Ok(value),
            _ => Err("expected value".into()),
        }
    }

    fn parse_predicate(&mut self) -> std::result::Result<String, String> {
        let Some(SelToken::Ident(column)) = self.next() else {
            return Err("expected column".into());
        };
        let expr = column_sql_expr_opt(&column)
            .ok_or_else(|| format!("unknown column {column}"))?
            .to_string();
        match self.next() {
            Some(SelToken::Eq) => Ok(format!("{expr} = {}", self.parse_value()?)),
            Some(SelToken::Ne) => Ok(format!("{expr} != {}", self.parse_value()?)),
            Some(SelToken::Lt) => Ok(format!("{expr} < {}", self.parse_value()?)),
            Some(SelToken::Le) => Ok(format!("{expr} <= {}", self.parse_value()?)),
            Some(SelToken::Gt) => Ok(format!("{expr} > {}", self.parse_value()?)),
            Some(SelToken::Ge) => Ok(format!("{expr} >= {}", self.parse_value()?)),
            Some(SelToken::Like) => Ok(format!("{expr} LIKE {}", self.parse_value()?)),
            Some(SelToken::Is) => {
                let negated = if matches!(self.peek(), Some(SelToken::Not)) {
                    self.next();
                    true
                } else {
                    false
                };
                if !matches!(self.next(), Some(SelToken::Null)) {
                    return Err("expected NULL".into());
                }
                if negated {
                    Ok(format!("{expr} IS NOT NULL"))
                } else {
                    Ok(format!("{expr} IS NULL"))
                }
            }
            Some(SelToken::In) => self.parse_in_list(&expr, false),
            Some(SelToken::Not) => match self.next() {
                Some(SelToken::Like) => Ok(format!("{expr} NOT LIKE {}", self.parse_value()?)),
                Some(SelToken::In) => self.parse_in_list(&expr, true),
                _ => Err("expected LIKE or IN after NOT".into()),
            },
            _ => Err("expected comparison operator".into()),
        }
    }

    fn parse_in_list(
        &mut self,
        expr: &str,
        negated: bool,
    ) -> std::result::Result<String, String> {
        if !matches!(self.next(), Some(SelToken::LParen)) {
            return Err("expected '(' after IN".into());
        }
        let mut values = Vec::new();
        loop {
            values.push(self.parse_value()?);
            match self.next() {
                Some(SelToken::Comma) => continue,
                Some(SelToken::RParen) => break,
                _ => return Err("expected ',' or ')' in IN list".into()),
            }
        }
        if negated {
            Ok(format!("{expr} NOT IN ({})", values.join(", ")))
        } else {
            Ok(format!("{expr} IN ({})", values.join(", ")))
        }
    }
}

fn parse_selection(input: &str) -> std::result::Result<(String, usize), String> {
    let tokens = tokenize_selection(input)?;
    if tokens.is_empty() {
        return Err("empty selection".into());
    }
    let mut parser = SelectionParser {
        tokens,
        pos: 0,
        params: 0,
    };
    let sql = parser.parse_or()?;
    if parser.pos != parser.tokens.len() {
        return Err("unexpected token".into());
    }
    Ok((sql, parser.params))
}

fn parse_sort(input: &str) -> Result<String> {
    let tokens = tokenize_selection(input).map_err(|detail| {
        ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            format!("Invalid sort order: {detail}"),
        )
    })?;
    let mut parser = SelectionParser {
        tokens,
        pos: 0,
        params: 0,
    };
    let mut items = Vec::new();
    if parser.tokens.is_empty() {
        return Err(ServiceError::android(
            crate::exception::EX_ILLEGAL_ARGUMENT,
            "Invalid sort order",
        ));
    }
    loop {
        let Some(SelToken::Ident(column)) = parser.next() else {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                "Invalid sort column",
            ));
        };
        let expr = column_sql_expr_opt(&column).ok_or_else(|| {
            ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("Invalid sort column {column}"),
            )
        })?;
        let mut item = expr.to_string();
        if matches!(parser.peek(), Some(SelToken::Collate)) {
            parser.next();
            if !matches!(parser.next(), Some(SelToken::NoCase)) {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "Only COLLATE NOCASE is allowed",
                ));
            }
            item.push_str(" COLLATE NOCASE");
        }
        match parser.peek() {
            Some(SelToken::Asc) => {
                parser.next();
                item.push_str(" ASC");
            }
            Some(SelToken::Desc) => {
                parser.next();
                item.push_str(" DESC");
            }
            _ => {}
        }
        items.push(item);
        match parser.next() {
            None => break,
            Some(SelToken::Comma) => continue,
            Some(_) => {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "Invalid sort order",
                ));
            }
        }
    }
    Ok(items.join(", "))
}

fn select_projection(projection: Option<&[String]>) -> Result<Vec<String>> {
    let Some(cols) = projection.filter(|c| !c.is_empty()) else {
        return Ok(DEFAULT_COLUMNS.iter().map(|c| (*c).to_string()).collect());
    };
    let mut out = Vec::with_capacity(cols.len());
    for col in cols {
        let name = col.trim();
        if column_sql_expr_opt(name).is_none() {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("Invalid column {name}"),
            ));
        }
        out.push(name.to_string());
    }
    Ok(out)
}

fn column_sql_expr(column: &str) -> &'static str {
    column_sql_expr_opt(column).unwrap_or("NULL")
}

fn column_sql_expr_opt(column: &str) -> Option<&'static str> {
    Some(match column {
        "_id" => "_id",
        "_data" | "local_filename" => "_data",
        "mediaprovider_uri" => "mediaprovider_uri",
        "destination" => "destination",
        "title" => "title",
        "description" => "description",
        "uri" => "uri",
        "status" => "status",
        "hint" => "hint",
        "media_type" | "mimetype" => "mimetype",
        "total_size" | "total_bytes" => "total_bytes",
        "last_modified_timestamp" | "lastmod" => "lastmod",
        "bytes_so_far" | "current_bytes" => "current_bytes",
        "allow_write" => "allow_write",
        "local_uri" => "'placeholder'",
        "reason" => "'placeholder'",
        "deleted" => "deleted",
        "visibility" => "visibility",
        "control" => "control",
        "is_visible_in_downloads_ui" => "is_visible_in_downloads_ui",
        "notificationpackage" => "notificationpackage",
        "scanned" => "scanned",
        "uid" => "uid",
        "flags" => "flags",
        "errorMsg" => "errorMsg",
        "entity" => "entity",
        "numfailed" => "numfailed",
        _ => return None,
    })
}

fn sql_to_field(value: &SqlValue, _column: &str) -> Field {
    match value {
        SqlValue::Null => Field::Null,
        SqlValue::Integer(n) => Field::Long(*n),
        SqlValue::Real(f) => Field::Double(*f),
        SqlValue::Text(s) => Field::text(s.clone()),
        SqlValue::Blob(b) => Field::Blob(b.clone()),
    }
}

fn sql_int(value: Option<&SqlValue>) -> i64 {
    match value {
        Some(SqlValue::Integer(n)) => *n,
        Some(SqlValue::Text(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn sql_opt_text(value: Option<&SqlValue>) -> Option<String> {
    match value {
        Some(SqlValue::Text(s)) => Some(s.clone()),
        _ => None,
    }
}

fn parse_int_bool(val: Option<&String>, default: i64) -> i64 {
    let Some(s) = val else {
        return default;
    };
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => 1,
        "0" | "false" => 0,
        other => other.parse::<i64>().unwrap_or(default),
    }
}

fn parse_query_args(bundle: Option<&Bundle>) -> (Option<String>, Vec<String>, Option<String>) {
    let Some(bundle) = bundle else {
        return (None, Vec::new(), None);
    };
    let selection = bundle
        .get("android:query-arg-sql-selection")
        .and_then(Value::as_str)
        .map(str::to_string);
    let selection_args = match bundle.get("android:query-arg-sql-selection-args") {
        Some(Value::StringArray(Some(args))) => args
            .iter()
            .map(|a| a.clone().unwrap_or_default())
            .collect(),
        Some(Value::List(Some(items))) => items
            .iter()
            .map(|item| match item {
                Value::Str(Some(v)) | Value::Str8(Some(v)) => v.clone(),
                _ => String::new(),
            })
            .collect(),
        _ => Vec::new(),
    };
    let sort = bundle
        .get("android:query-arg-sql-sort-order")
        .and_then(Value::as_str)
        .map(str::to_string);
    (selection, selection_args, sort)
}

fn media_uri_for_row(row: &Row) -> String {
    let collection = match row.media_type {
        shared_storage::TYPE_IMAGE => Collection::Images,
        shared_storage::TYPE_AUDIO => Collection::Audio,
        shared_storage::TYPE_VIDEO => Collection::Video,
        _ if row.rel.to_ascii_lowercase().starts_with("download/") => Collection::Downloads,
        _ => Collection::Files,
    };
    match collection {
        Collection::Images | Collection::Audio | Collection::Video => {
            format!(
                "content://media/external/{}/media/{}",
                collection.segment(),
                row.id
            )
        }
        Collection::Files | Collection::Downloads => {
            format!(
                "content://media/external/{}/{}",
                collection.segment(),
                row.id
            )
        }
    }
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn write_uri_payload(parcel: &mut Parcel, uri: &str) -> Result<()> {
    let p = crate::value::Parcelable::ordered(
        "android.net.Uri",
        vec![Value::Int(1), Value::Str8(Some(uri.to_string()))],
    );
    parcelable::write_payload(parcel, &p)
}

fn read_uri(parcel: &mut Parcel, method: &str) -> Result<String> {
    let uri = parcelable::read_payload("android.net.Uri", parcel)?;
    uri_string(&uri).ok_or_else(|| ServiceError::BadRequest {
        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
        method: method.into(),
        detail: "could not decode Uri".into(),
    })
}

fn read_content_values(parcel: &mut Parcel) -> Result<Values> {
    let _outer = parcel.read_int32()?;
    let count = parcel.read_int32()?;
    if count < 0 {
        return Ok(BTreeMap::new());
    }
    let cap = usize::try_from(count).unwrap_or(0).min(parcel.remaining() / 4);
    let mut values = Values::new();
    for _ in 0..cap {
        let key = parcel.read_string16()?.unwrap_or_default();
        let value = parcelable::read_dynamic(parcel)?;
        let text = match value {
            DynamicValue::Null | DynamicValue::String(None) => String::new(),
            DynamicValue::String(Some(s)) => s,
            DynamicValue::Int(n) => n.to_string(),
            DynamicValue::Short(n) => n.to_string(),
            DynamicValue::Long(n) => n.to_string(),
            DynamicValue::Float(n) => n.to_string(),
            DynamicValue::Double(n) => n.to_string(),
            DynamicValue::Bool(b) => i32::from(b).to_string(),
            DynamicValue::Byte(n) => n.to_string(),
            other => {
                return Err(ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "ContentValues".into(),
                    detail: format!("unsupported value type {other:?}"),
                })
            }
        };
        values.insert(key, text);
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "acos-download-test-{name}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct IdentityGuard;

    impl IdentityGuard {
        fn push(uid: u32) -> Self {
            acos_parcel::push_calling_identity(uid, 1000);
            Self
        }
    }

    impl Drop for IdentityGuard {
        fn drop(&mut self) {
            let _ = acos_parcel::registry::pop_calling_identity();
        }
    }

    fn bound_provider(
        root: &Path,
    ) -> (
        Arc<Mutex<DownloadState>>,
        Arc<Mutex<SharedStorage>>,
        Arc<Mutex<PermissionStore>>,
        DownloadProviderService,
    ) {
        let state = Arc::new(Mutex::new(DownloadState::default()));
        let shared = Arc::new(Mutex::new(SharedStorage::default()));
        SharedStorage::bind(&shared, root);
        let perms = Arc::new(Mutex::new(PermissionStore::default()));
        let svc = DownloadProviderService::new(
            Arc::clone(&state),
            Arc::clone(&shared),
            Arc::clone(&perms),
        );
        (state, shared, perms, svc)
    }

    #[test]
    fn validates_destination_paths_per_aosp_rules() {
        let root = TempRoot::new("dest");
        let ok_pub = validate_destination_path(
            "/storage/emulated/0/Download/sub/file.bin",
            "com.example.app",
            root.path(),
            false,
        )
        .expect("standard public dir allowed");
        assert_eq!(
            ok_pub.guest_path,
            "/storage/emulated/0/Download/sub/file.bin"
        );
        assert_eq!(ok_pub.shared_rel.as_deref(), Some("Download/sub/file.bin"));
        assert!(matches!(ok_pub.kind, DestKind::Shared { .. }));

        let ok_own = validate_destination_path(
            "/sdcard/Android/data/com.example.app/files/out.bin",
            "com.example.app",
            root.path(),
            false,
        )
        .expect("own private dir allowed");
        assert!(matches!(
            ok_own.kind,
            DestKind::PrivateData { ref root_rel }
                if root_rel == "com.example.app/Android/data/com.example.app/files/out.bin"
        ));

        assert!(validate_destination_path(
            "/sdcard/Android/data/com.android.shell/files/x",
            "com.example.app",
            root.path(),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/storage/emulated/0/TestDir/uriFile.bin",
            "com.example.app",
            root.path(),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/sdcard/uriFile.bin",
            "com.example.app",
            root.path(),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/sdcard/Android/data/com.example.app/../uriFile.bin",
            "com.example.app",
            root.path(),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/storage/emulated/0/Documents/colors.txt",
            "com.example.app",
            root.path(),
            true,
        )
        .is_err());

        assert!(validate_destination_path(
            "/data/user/0/com.example.app/files/colors.txt",
            "com.example.app",
            root.path(),
            true,
        )
        .is_err());

        let owner_dir = root
            .path()
            .join("com.example.app/Android/data/com.example.app");
        fs::create_dir_all(&owner_dir).unwrap();
        symlink("/etc", owner_dir.join("files")).unwrap();
        let symlinked = validate_destination_path(
            "/storage/emulated/0/Android/data/com.example.app/files/out.bin",
            "com.example.app",
            root.path(),
            false,
        );
        assert!(symlinked.is_err());
    }

    #[test]
    fn parses_urls_and_redirects_strictly() {
        let u = ParsedUrl::parse("http://127.0.0.1:8080/test?x=1").unwrap();
        assert!(!u.https);
        assert_eq!(u.host, "127.0.0.1");
        assert_eq!(u.port, 8080);
        assert_eq!(u.path_and_query, "/test?x=1");

        let s = ParsedUrl::parse("https://www.example.com#frag").unwrap();
        assert!(s.https);
        assert_eq!(s.host, "www.example.com");
        assert_eq!(s.port, 443);
        assert_eq!(s.path_and_query, "/");
        assert!(!s.raw.contains('#'));

        assert_eq!(
            resolve_redirect_url(&s, "/next").as_deref(),
            Some("https://www.example.com/next")
        );
        assert_eq!(
            resolve_redirect_url(&s, "https://other.example/x").as_deref(),
            Some("https://other.example/x")
        );

        for bad in [
            "http://127.1:8080/",
            "http://2130706433:8080/",
            "http://0x7f000001:8080/",
            "http://localhost.:8080/",
            "http://user:pass@example.com/",
            "http://exa mple.com/",
            "http://example.com\\@evil/",
            "ftp://example.com/x",
            "http://example.com:0/",
            "http://example.com:+80/",
            "http://example.com:99999/",
            "http://[::1]x/",
        ] {
            assert!(ParsedUrl::parse(bad).is_none(), "accepted {bad}");
        }
        let v6 = ParsedUrl::parse("http://[2001:db8::1]:8080/x").unwrap();
        assert_eq!(v6.host, "2001:db8::1");
        assert_eq!(v6.port, 8080);
        assert_eq!(v6.authority_host(), "[2001:db8::1]");
        assert_eq!(v6.raw, "http://[2001:db8::1]:8080/x");
    }

    #[test]
    fn default_scan_columns_follow_aosp_download_provider() {
        assert_eq!(
            default_scan_columns(DESTINATION_EXTERNAL, None),
            (MEDIA_NOT_SCANNED, 1)
        );
        assert_eq!(
            default_scan_columns(
                DESTINATION_FILE_URI,
                Some("/storage/emulated/0/Download/sub/test.mp3")
            ),
            (MEDIA_NOT_SCANNED, 1)
        );
        assert_eq!(
            default_scan_columns(
                DESTINATION_FILE_URI,
                Some("/sdcard/Android/data/com.example.app/files/test.mp3")
            ),
            (MEDIA_NOT_SCANNABLE, 0)
        );
        assert_eq!(
            default_scan_columns(
                DESTINATION_FILE_URI,
                Some("/storage/emulated/0/Music/test.mp3")
            ),
            (MEDIA_NOT_SCANNED, 0)
        );
        assert_eq!(
            default_scan_columns(DESTINATION_CACHE_PARTITION_PURGEABLE, None),
            (MEDIA_NOT_SCANNABLE, 0)
        );
    }

    #[test]
    fn offline_download_pauses_without_touching_host_network() {
        crate::network::clear();
        let root = TempRoot::new("offline");
        let (_state, _shared, _perms, mut svc) = bound_provider(root.path());

        let mut vals = Values::new();
        vals.insert("uri".into(), "http://www.example.com/file".into());
        vals.insert(
            "destination".into(),
            DESTINATION_CACHE_PARTITION_PURGEABLE.to_string(),
        );
        vals.insert("is_public_api".into(), "1".into());
        let inserted = svc
            .insert("content://downloads/my_downloads", &vals)
            .expect("insert");
        assert!(inserted.starts_with("content://downloads/my_downloads/"));

        let mut paused = false;
        for _ in 0..80 {
            let cur = svc
                .query(
                    "content://downloads/my_downloads",
                    Some(&["status".into()]),
                    None,
                )
                .expect("query");
            if let Some(row) = cur.rows.first() {
                if row[0] == Field::Long(STATUS_WAITING_FOR_NETWORK) {
                    paused = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(paused, "expected download to stay paused while offline");
        drop(svc);
    }

    #[test]
    fn selection_and_sort_reject_sql_injection() {
        let (sql, params) =
            parse_selection("(_id = ? OR _id = ? ) AND (status >= '400' AND status < '600')")
                .expect("valid selection");
        assert_eq!(params, 2);
        assert!(sql.contains("_id = ?"));
        assert!(sql.contains("status >= '400'"));
        assert_eq!(parse_selection("title LIKE ?").unwrap().1, 1);
        assert_eq!(parse_selection("(_id IN (?,?))").unwrap().1, 2);
        assert_eq!(parse_selection("deleted != '1'").unwrap().1, 0);

        for injection in [
            "1=1) OR (1=1",
            "_id = ? --",
            "_id = ?; DROP TABLE downloads",
            "_id = ? /* comment */",
            "unknown_column = '1'",
            "(_id = ?",
            "_id = ?)",
        ] {
            assert!(
                parse_selection(injection).is_err(),
                "accepted selection {injection}"
            );
        }
        assert_eq!(parse_selection("_id = ? OR _id = ?").unwrap().1, 2);
        let mismatch = build_where_clause(
            &ParsedDownloadUri {
                id: None,
                all_downloads: false,
            },
            1,
            false,
            Some("_id = ? OR _id = ?"),
            &[],
        );
        assert!(matches!(mismatch, Err(ServiceError::Android { .. })));
        assert!(parse_sort("lastmod DESC").is_ok());
        assert!(parse_sort("total_size ASC, lastmod DESC").is_ok());
        assert!(parse_sort("lastmod DESC; DROP TABLE downloads").is_err());
        assert!(parse_sort("unknown DESC").is_err());
        assert!(parse_sort("lastmod COLLATE BINARY").is_err());
    }

    #[test]
    fn ownership_and_unprivileged_update_are_enforced() {
        let root = TempRoot::new("ownership");
        let (_state, _shared, perms, mut svc) = bound_provider(root.path());
        {
            let mut store = perms.lock().unwrap();
            store.uid_grants = vec![
                (
                    10_101,
                    "com.example.attacker".into(),
                    vec![PERMISSION_INTERNET.to_string()],
                ),
                (
                    10_202,
                    "com.example.victim".into(),
                    vec![PERMISSION_INTERNET.to_string()],
                ),
            ];
        }

        let mut insert_victim = Values::new();
        insert_victim.insert("uri".into(), "http://www.example.com/v".into());
        insert_victim.insert(
            "destination".into(),
            DESTINATION_CACHE_PARTITION_PURGEABLE.to_string(),
        );
        insert_victim.insert("title".into(), "victim".into());
        let victim_uri = {
            let _id = IdentityGuard::push(10_202);
            svc.insert("content://downloads/my_downloads", &insert_victim)
                .expect("victim insert")
        };
        let victim_id: i64 = victim_uri.rsplit('/').next().unwrap().parse().unwrap();

        let _id = IdentityGuard::push(10_101);
        for uri in [
            "content://downloads/all_downloads".to_string(),
            format!("content://downloads/all_downloads/{victim_id}"),
        ] {
            assert!(matches!(
                svc.query(&uri, None, None),
                Err(ServiceError::Android { .. })
            ));
        }
        assert_eq!(
            svc.delete(
                &format!("content://downloads/my_downloads/{victim_id}"),
                None
            )
            .expect("my_downloads delete filters to caller rows"),
            0
        );
        assert!(matches!(
            svc.delete(
                &format!("content://downloads/all_downloads/{victim_id}"),
                None
            ),
            Err(ServiceError::Android { .. })
        ));
        assert!(matches!(
            svc.update(
                &format!("content://downloads/all_downloads/{victim_id}"),
                &{
                    let mut v = Values::new();
                    v.insert("title".into(), "pwned".into());
                    v
                },
                None,
            ),
            Err(ServiceError::Android { .. })
        ));
        assert!(matches!(
            svc.query(
                "content://downloads/my_downloads",
                None,
                Some(&{
                    let mut b = Bundle::new();
                    b.put(
                        "android:query-arg-sql-selection",
                        Value::Str(Some("1=1) OR (1=1".into())),
                    );
                    b
                }),
            ),
            Err(ServiceError::Android { .. })
        ));
        assert!(matches!(
            svc.get_type(&format!("content://downloads/my_downloads/{victim_id}")),
            Err(ServiceError::Android { .. })
        ));
        assert!(svc
            .open_file(&format!("content://downloads/all_downloads/{victim_id}"), "r")
            .is_err());

        let attacker_id = {
            let mut vals = Values::new();
            vals.insert("uri".into(), "http://www.example.com/a".into());
            vals.insert(
                "destination".into(),
                DESTINATION_CACHE_PARTITION_PURGEABLE.to_string(),
            );
            let uri = svc
                .insert("content://downloads/my_downloads", &vals)
                .expect("attacker insert");
            uri.rsplit('/').next().unwrap().parse::<i64>().unwrap()
        };

        let mut update = Values::new();
        update.insert("status".into(), "200".into());
        update.insert("title".into(), "changed".into());
        let updated = svc
            .update(
                &format!("content://downloads/my_downloads/{attacker_id}"),
                &update,
                None,
            )
            .expect("update");
        assert_eq!(updated, 1);
        let cursor = svc
            .query(
                &format!("content://downloads/my_downloads/{attacker_id}"),
                Some(&["status".into(), "title".into()]),
                None,
            )
            .expect("query after update");
        assert!(matches!(
            cursor.rows[0][0],
            Field::Long(STATUS_PENDING) | Field::Long(STATUS_WAITING_FOR_NETWORK)
        ));
        assert_eq!(cursor.rows[0][1], Field::text("changed".to_string()));

        assert!(svc
            .query(
                &format!("content://downloads/my_downloads/{victim_id}"),
                Some(&["title".into()]),
                None,
            )
            .expect("foreign row is filtered")
            .rows
            .is_empty());
        assert_eq!(
            svc.delete(
                &format!("content://downloads/my_downloads/{attacker_id}"),
                None
            )
            .expect("own delete"),
            1
        );

        drop(_id);
        let _victim = IdentityGuard::push(10_202);
        let victim_cursor = svc
            .query(
                &format!("content://downloads/my_downloads/{victim_id}"),
                Some(&["title".into()]),
                None,
            )
            .expect("victim query");
        assert_eq!(
            victim_cursor.rows[0][0],
            Field::text("victim".to_string())
        );
        drop(_victim);
        drop(svc);
    }

    #[test]
    fn add_completed_download_checks_shared_ownership() {
        let root = TempRoot::new("addcompleted");
        let (_state, shared, perms, mut svc) = bound_provider(root.path());
        {
            let mut store = perms.lock().unwrap();
            store.uid_grants = vec![
                (
                    10_101,
                    "com.example.attacker".into(),
                    vec![PERMISSION_INTERNET.to_string()],
                ),
                (
                    10_202,
                    "com.example.victim".into(),
                    vec![
                        PERMISSION_INTERNET.to_string(),
                        "android.permission.WRITE_EXTERNAL_STORAGE".to_string(),
                    ],
                ),
            ];
            store.set_storage_targets(vec![
                ("com.example.attacker".into(), 34, false),
                ("com.example.victim".into(), 34, false),
            ]);
        }
        {
            let mut volume = shared.lock().unwrap();
            let caller = StorageCaller::for_uid(&perms.lock().unwrap(), 10_202);
            volume.make_directories("Download").unwrap();
            let file = volume
                .open(
                    &caller,
                    "Download/victim.txt",
                    (OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL).bits() as i32,
                )
                .unwrap();
            let mut f = File::from(file.fd);
            f.write_all(b"secret").unwrap();
        }
        let _id = IdentityGuard::push(10_101);
        let mut vals = Values::new();
        vals.insert(
            "_data".into(),
            "/storage/emulated/0/Download/victim.txt".into(),
        );
        vals.insert(
            "destination".into(),
            DESTINATION_NON_DOWNLOADMANAGER_DOWNLOAD.to_string(),
        );
        vals.insert("allow_write".into(), "1".into());
        let result = svc.insert("content://downloads/my_downloads", &vals);
        assert!(
            result.is_err(),
            "attacker must not register a victim's shared file"
        );
        drop(_id);
        drop(svc);
    }

    #[test]
    fn proxy_bridge_requires_matching_token_and_target() {
        let token = ["test", "bearer", "token", "sample"].concat();
        let good = format!(
            "CONNECT 127.0.0.1:8080 HTTP/1.1\r\nHost: 127.0.0.1:8080\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
        );
        assert!(bridge_request_authorized(&good, &token, "127.0.0.1", 8080));
        let wrong_token = "CONNECT 127.0.0.1:8080 HTTP/1.1\r\nProxy-Authorization: Bearer wrong\r\n\r\n";
        assert!(!bridge_request_authorized(
            wrong_token,
            &token,
            "127.0.0.1",
            8080
        ));
        let missing = "CONNECT 127.0.0.1:8080 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert!(!bridge_request_authorized(
            missing,
            &token,
            "127.0.0.1",
            8080
        ));
        let wrong_port = format!(
            "CONNECT 127.0.0.1:8081 HTTP/1.1\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
        );
        assert!(!bridge_request_authorized(
            &wrong_port,
            &token,
            "127.0.0.1",
            8080
        ));
        let wrong_host = format!(
            "CONNECT 127.0.0.2:8080 HTTP/1.1\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
        );
        assert!(!bridge_request_authorized(
            &wrong_host,
            &token,
            "127.0.0.1",
            8080
        ));
        let good_v6 = format!(
            "CONNECT [2001:db8::1]:443 HTTP/1.1\r\nProxy-Authorization: Bearer {token}\r\n\r\n"
        );
        assert!(bridge_request_authorized(
            &good_v6,
            &token,
            "2001:db8::1",
            443
        ));
        assert!(valid_header_name("X-Test_1"));
        assert!(!valid_header_name("@file"));
        assert!(!valid_header_name("X-Test\r\n"));
        assert!(!valid_header_value("a\r\nb"));
    }

    #[test]
    fn staged_files_are_unique_and_removed_on_drop() {
        let root = TempRoot::new("staging");
        fs::create_dir_all(root.path().join("@downloads/staging")).unwrap();
        let staged = StagedFile::create(root.path(), 7).expect("stage");
        let path = staged.path().to_path_buf();
        assert!(path.exists());
        assert!(path.starts_with(root.path().join("@downloads/staging")));
        drop(staged);
        assert!(!path.exists());
        let mut first = StagedFile::create(root.path(), 8).expect("stage");
        let second = StagedFile::create(root.path(), 8).expect("stage");
        assert_ne!(first.path(), second.path());
        first.remove();
        assert!(!first.path().exists());
        assert!(second.path().exists());
        drop(second);
    }

    #[test]
    fn shell_helpers_use_explicit_shell_identity() {
        let root = TempRoot::new("shell");
        let (state, _shared, perms, mut svc) = bound_provider(root.path());
        let _id = IdentityGuard::push(10_555);
        let mut vals = Values::new();
        vals.insert("status".into(), "204".into());
        let updated = DownloadProviderService::shell_update(
            &state,
            &_shared,
            &perms,
            "content://downloads/my_downloads/1",
            &vals,
            None,
        );
        assert!(updated.is_ok());
        let queried = DownloadProviderService::shell_query(
            &state,
            &_shared,
            &perms,
            "content://downloads/my_downloads",
            Some(&["status".into()]),
            None,
        );
        assert!(queried.is_ok());
        drop(svc);
    }
}
