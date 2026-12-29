use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpListener};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use acos_aidl::MethodInfo;
use acos_parcel::{Parcel, ParcelFd};
use acos_sqlite::{Database, SqlValue};

use crate::ams::{Extra, IntentFacts};
use crate::cursor::{uri_string, CursorResult, Field, QueryRequest};
use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, DeliveryWake, ServiceObject};
use crate::parcelable;
use crate::permissions::{PermissionStore, PERMISSION_GRANTED};
use crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR;
use crate::shared_storage::{
    self as shared_storage, Collection, Row, SharedStorage, Values, DEFAULT_DIRECTORIES,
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
const STREAM_CHUNK_BYTES: usize = 64 * 1024;
const CACHE_GUEST_PREFIX: &str = "/data/user/0/com.android.providers.downloads/cache/";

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
pub struct DownloadState {
    db: Option<Database>,
    egress_socket: Option<PathBuf>,
    cancels: HashMap<i64, Arc<AtomicBool>>,
    pending_broadcasts: Vec<IntentFacts>,
    delivery_wake: Option<Arc<DeliveryWake>>,
    shutdown: bool,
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

    fn ensure_db(&mut self, storage_root: Option<&Path>) -> Result<&Database> {
        if self.db.is_none() {
            let db = if let Some(root) = storage_root {
                let dir = root.join("@downloads");
                fs::create_dir_all(&dir).map_err(|e| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "downloads".into(),
                    detail: format!("create downloads dir: {e}"),
                })?;
                let path = dir.join("downloads.db");
                let path_str = path.to_str().ok_or_else(|| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "downloads".into(),
                    detail: "non-UTF-8 downloads db path".into(),
                })?;
                Database::open(path_str, false, true)
            } else {
                Database::open(":memory:", false, true)
            }
            .map_err(|e| ServiceError::BadRequest {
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
        let mut intent = IntentFacts::action(ACTION_DOWNLOAD_COMPLETE);
        if !package.is_empty() {
            intent.package = Some(package.to_string());
        }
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
        }
    }

    fn storage_root(&self) -> Option<PathBuf> {
        self.shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .storage_root()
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
        let parsed = parse_download_uri(uri)?;
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let columns = select_projection(projection)?;
        let select_exprs: Vec<String> = columns
            .iter()
            .map(|c| format!("{} AS \"{}\"", column_sql_expr(c), c))
            .collect();

        let (selection, selection_args, sort) = parse_query_args(query_args);
        let mut clauses: Vec<String> = Vec::new();
        let mut binds: Vec<SqlValue> = Vec::new();

        if let Some(id) = parsed.id {
            clauses.push("_id = ?".to_string());
            binds.push(SqlValue::Integer(id));
        }
        if !has_all && !parsed.all_downloads {
            clauses.push("uid = ?".to_string());
            binds.push(SqlValue::Integer(i64::from(uid)));
        }
        if let Some(sel) = selection.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push(format!("({sel})"));
            for arg in &selection_args {
                binds.push(SqlValue::Text(arg.clone()));
            }
        }

        let mut sql = format!("SELECT {} FROM downloads", select_exprs.join(", "));
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        if let Some(order) = sort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            sql.push_str(" ORDER BY ");
            sql.push_str(order);
        }

        let root = self.storage_root();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let db = state.ensure_db(root.as_deref())?;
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
        self.enforce_permission(PERMISSION_INTERNET)?;
        let (uid, caller_pkg, _has_all) = self.caller_identity();
        let root = self.storage_root();

        let destination = values
            .get("destination")
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(DESTINATION_CACHE_PARTITION_PURGEABLE);

        let uri_str = values.get("uri").cloned().unwrap_or_default();
        let notification_package = values
            .get("notificationpackage")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| caller_pkg.clone());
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
                    request_headers.push((name.trim().to_string(), val.trim().to_string()));
                }
            }
        }

        if destination == DESTINATION_NON_DOWNLOADMANAGER_DOWNLOAD {
            let raw_path = values.get("_data").map(String::as_str).unwrap_or("");
            let validated = validate_destination_path(
                raw_path,
                &caller_pkg,
                root.as_deref(),
                true,
            )?;
            if !validated.host_path.is_file() {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    format!("File doesn't exist: {}", validated.guest_path),
                ));
            }
            let total_bytes = values
                .get("total_bytes")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or_else(|| {
                    fs::metadata(&validated.host_path)
                        .map(|m| i64::try_from(m.len()).unwrap_or(0))
                        .unwrap_or(0)
                });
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
            let db = state.ensure_db(root.as_deref())?;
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
                        mediaprovider_uri
                            .map_or(SqlValue::Null, SqlValue::Text),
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

        let validated_dest = if destination == DESTINATION_FILE_URI {
            let hint = values.get("hint").map(String::as_str).ok_or_else(|| {
                ServiceError::android(
                    crate::exception::EX_ILLEGAL_ARGUMENT,
                    "DESTINATION_FILE_URI must include a file URI under hint",
                )
            })?;
            let path = parse_file_uri_path(hint)?;
            Some(validate_destination_path(
                &path,
                &caller_pkg,
                root.as_deref(),
                false,
            )?)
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
        let data_col = validated_dest
            .as_ref()
            .map(|d| d.guest_path.clone());
        let (scanned, visible_ui) = default_scan_columns(
            destination,
            validated_dest.as_ref().map(|d| d.guest_path.as_str()),
        );
        let scannable = visible_ui != 0 || scanned != MEDIA_NOT_SCANNABLE;

        let (id, cancel) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(root.as_deref())?;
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

            let cancel = Arc::new(AtomicBool::new(false));
            state.cancels.insert(id, Arc::clone(&cancel));
            (id, cancel)
        };

        let target = match validated_dest {
            Some(dest) => dest,
            None => {
                let host_path = download_cache_host_path(root.as_deref(), id);
                let guest_path = format!("{CACHE_GUEST_PREFIX}download-{id}.bin");
                ValidatedDest {
                    guest_path,
                    host_path,
                    shared_rel: None,
                }
            }
        };

        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Ok(db) = state.ensure_db(root.as_deref()) {
                let _ = db.execute(
                    "UPDATE downloads SET _data = ?1 WHERE _id = ?2",
                    &[SqlValue::Text(target.guest_path.clone()), SqlValue::Integer(id)],
                    false,
                );
            }
        }

        let job = DownloadJob {
            id,
            url: uri_str,
            headers: request_headers,
            target,
            caller_pkg,
            notification_package,
            mime_hint: mimetype,
            scannable,
            cancel,
            state: Arc::clone(&self.state),
            shared: Arc::clone(&self.shared),
            storage_root: root,
        };
        std::thread::spawn(move || run_download_job(job));

        Ok(format!("content://downloads/my_downloads/{id}"))
    }

    fn delete(&mut self, uri: &str, extras: Option<&Bundle>) -> Result<usize> {
        let parsed = parse_download_uri(uri)?;
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let (selection, selection_args, _) = parse_query_args(extras);

        let mut clauses: Vec<String> = Vec::new();
        let mut binds: Vec<SqlValue> = Vec::new();
        if let Some(id) = parsed.id {
            clauses.push("_id = ?".to_string());
            binds.push(SqlValue::Integer(id));
        }
        if !has_all && !parsed.all_downloads {
            clauses.push("uid = ?".to_string());
            binds.push(SqlValue::Integer(i64::from(uid)));
        }
        if let Some(sel) = selection.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push(format!("({sel})"));
            for arg in &selection_args {
                binds.push(SqlValue::Text(arg.clone()));
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let root = self.storage_root();
        let targets: Vec<(i64, Option<String>, Option<String>)> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(root.as_deref())?;
            let q = db
                .query_all(
                    &format!("SELECT _id, _data, notificationpackage FROM downloads{where_sql}"),
                    &binds,
                    None,
                )
                .map_err(|e| {
                    ServiceError::android(crate::exception::EX_ILLEGAL_ARGUMENT, e.message)
                })?;
            let list: Vec<(i64, Option<String>, Option<String>)> = q
                .rows
                .iter()
                .map(|r| {
                    let id = sql_int(r.first());
                    let data = sql_opt_text(r.get(1));
                    let pkg = sql_opt_text(r.get(2));
                    (id, data, pkg)
                })
                .collect();
            for (id, _, _) in &list {
                if let Some(flag) = state.cancels.remove(id) {
                    flag.store(true, Ordering::SeqCst);
                }
            }
            if !list.is_empty() {
                let db = state.ensure_db(root.as_deref())?;
                db.execute(&format!("DELETE FROM downloads{where_sql}"), &binds, false)
                    .map_err(|e| ServiceError::BadRequest {
                        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                        method: "delete".into(),
                        detail: e.message,
                    })?;
            }
            list
        };

        for (_id, data, pkg) in &targets {
            if let Some(guest_path) = data.as_deref() {
                if let Some(host_path) =
                    resolve_existing_host_path(guest_path, pkg.as_deref(), root.as_deref())
                {
                    let _ = fs::remove_file(&host_path);
                    let _ = fs::remove_file(temp_part_path(&host_path));
                }
                if let Some(rel) = shared_storage::relative(guest_path) {
                    if !is_android_data_rel(&rel) {
                        let _ = self
                            .shared
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .note_change(&rel);
                    }
                }
            }
        }
        Ok(targets.len())
    }

    fn update(&mut self, uri: &str, values: &Values, extras: Option<&Bundle>) -> Result<usize> {
        let parsed = parse_download_uri(uri)?;
        let (uid, _caller_pkg, has_all) = self.caller_identity();
        let (selection, selection_args, _) = parse_query_args(extras);

        let mut set_parts = Vec::new();
        let mut binds = Vec::new();
        for (k, v) in values {
            let col = match k.as_str() {
                "title" | "description" | "mimetype" | "mediaprovider_uri" | "status"
                | "deleted" | "visibility" | "control" | "is_visible_in_downloads_ui" => k.as_str(),
                "media_type" => "mimetype",
                _ => continue,
            };
            set_parts.push(format!("{col} = ?"));
            binds.push(SqlValue::Text(v.clone()));
        }
        if set_parts.is_empty() {
            return Ok(0);
        }
        set_parts.push("lastmod = ?".to_string());
        binds.push(SqlValue::Integer(now_millis()));

        let mut clauses = Vec::new();
        if let Some(id) = parsed.id {
            clauses.push("_id = ?".to_string());
            binds.push(SqlValue::Integer(id));
        }
        if !has_all && !parsed.all_downloads {
            clauses.push("uid = ?".to_string());
            binds.push(SqlValue::Integer(i64::from(uid)));
        }
        if let Some(sel) = selection.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            clauses.push(format!("({sel})"));
            for arg in &selection_args {
                binds.push(SqlValue::Text(arg.clone()));
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let root = self.storage_root();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let db = state.ensure_db(root.as_deref())?;
        let count_q = db
            .query_all(
                &format!("SELECT COUNT(*) FROM downloads{where_sql}"),
                &binds[set_parts.len()..],
                None,
            )
            .map_err(|e| ServiceError::android(crate::exception::EX_ILLEGAL_ARGUMENT, e.message))?;
        let count = count_q
            .rows
            .first()
            .and_then(|r| r.first())
            .map_or(0, |v| match v {
                SqlValue::Integer(n) => usize::try_from(*n).unwrap_or(0),
                _ => 0,
            });
        db.execute(
            &format!("UPDATE downloads SET {}{where_sql}", set_parts.join(", ")),
            &binds,
            false,
        )
        .map_err(|e| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "update".into(),
            detail: e.message,
        })?;
        Ok(count)
    }

    fn get_type(&mut self, uri: &str) -> Result<String> {
        let parsed = parse_download_uri(uri)?;
        let Some(id) = parsed.id else {
            return Ok("vnd.android.cursor.dir/download".to_string());
        };
        let root = self.storage_root();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let db = state.ensure_db(root.as_deref())?;
        let res = db
            .query_all(
                "SELECT mimetype FROM downloads WHERE _id = ?1",
                &[SqlValue::Integer(id)],
                Some(1),
            )
            .map_err(|e| ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "getType".into(),
                detail: e.message,
            })?;
        Ok(res
            .rows
            .first()
            .and_then(|r| sql_opt_text(r.first()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "application/octet-stream".to_string()))
    }

    fn open_file(&mut self, uri: &str, mode: &str) -> Result<ParcelFd> {
        let parsed = parse_download_uri(uri)?;
        let Some(id) = parsed.id else {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("download URI has no id: {uri}"),
            });
        };
        let root = self.storage_root();
        let (data_path, pkg, allow_write) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let db = state.ensure_db(root.as_deref())?;
            let res = db
                .query_all(
                    "SELECT _data, notificationpackage, allow_write FROM downloads WHERE _id = ?1",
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
                sql_opt_text(row.get(1)),
                sql_int(row.get(2)) != 0,
            )
        };
        let Some(guest_path) = data_path.filter(|s| !s.is_empty()) else {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("No file path for {uri}"),
            });
        };
        let Some(host_path) =
            resolve_existing_host_path(&guest_path, pkg.as_deref(), root.as_deref())
        else {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("File not found: {guest_path}"),
            });
        };
        let want_write = mode.contains('w');
        if want_write && !allow_write {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("No write access to {uri}"),
            ));
        }
        let file = if want_write {
            OpenOptions::new().read(true).write(true).open(&host_path)
        } else {
            File::open(&host_path)
        }
        .map_err(|e| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "openFile".into(),
            detail: format!("Failed to open {guest_path}: {e}"),
        })?;
        Ok(ParcelFd::from_owned(file.into()))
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
                if let Ok(volume) = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .volume()
                {
                    let dir_path = volume.join(canonical);
                    if dir_path.exists() && !dir_path.is_dir() {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_STATE,
                            format!("{canonical} already exists and is not a directory"),
                        ));
                    }
                    fs::create_dir_all(&dir_path).map_err(|e| {
                        ServiceError::android(
                            crate::exception::EX_ILLEGAL_STATE,
                            format!("Unable to create directory {canonical}: {e}"),
                        )
                    })?;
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
                    let root = self.storage_root();
                    let mut state = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Ok(db) = state.ensure_db(root.as_deref()) {
                        for media_id in ids {
                            let suffix = format!("/{media_id}");
                            let _ = db.execute(
                                "DELETE FROM downloads WHERE mediaprovider_uri LIKE ?1",
                                &[SqlValue::Text(format!("%{suffix}"))],
                                false,
                            );
                        }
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
        if self.owned {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .shutdown();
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
    cancel: Arc<AtomicBool>,
    state: Arc<Mutex<DownloadState>>,
    shared: Arc<Mutex<SharedStorage>>,
    storage_root: Option<PathBuf>,
}

fn run_download_job(job: DownloadJob) {
    if job.cancel.load(Ordering::SeqCst) {
        return;
    }
    if !crate::network::session_has_network() || crate::network::offline() {
        update_download_row(
            &job.state,
            job.storage_root.as_deref(),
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
        job.storage_root.as_deref(),
        job.id,
        STATUS_RUNNING,
        -1,
        0,
        None,
        None,
    );

    let outcome = execute_download(&job);

    if job.cancel.load(Ordering::SeqCst) {
        let _ = fs::remove_file(&job.target.host_path);
        let _ = fs::remove_file(temp_part_path(&job.target.host_path));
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
                job.storage_root.as_deref(),
                job.id,
                STATUS_SUCCESS,
                done.bytes_written,
                done.bytes_written,
                Some(&final_mime),
                mediaprovider_uri.as_deref(),
            );
            if mediaprovider_uri.is_some() {
                mark_download_scanned(&job.state, job.storage_root.as_deref(), job.id);
            }
            let mut state = job
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.cancels.remove(&job.id);
            state.notify_complete(job.id, &job.notification_package);
        }
        Err(DownloadFailure::PausedNoNetwork) => {
            let _ = fs::remove_file(temp_part_path(&job.target.host_path));
            update_download_row(
                &job.state,
                job.storage_root.as_deref(),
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
            let _ = fs::remove_file(temp_part_path(&job.target.host_path));
            update_download_row(
                &job.state,
                job.storage_root.as_deref(),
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

fn execute_download(job: &DownloadJob) -> std::result::Result<DownloadDone, DownloadFailure> {
    if let Some(root) = job.storage_root.as_deref() {
        if path_has_symlink(root, &job.target.host_path) {
            return Err(DownloadFailure::Status(STATUS_FILE_ERROR));
        }
    }
    if let Some(parent) = job.target.host_path.parent() {
        fs::create_dir_all(parent).map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
    }
    let part_path = temp_part_path(&job.target.host_path);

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
            &job.headers,
            &part_path,
            &job.cancel,
            &job.state,
            job.storage_root.as_deref(),
            job.id,
        )?;

        match step {
            HopOutcome::Complete(done) => {
                if let Some(root) = job.storage_root.as_deref() {
                    if path_has_symlink(root, &job.target.host_path) {
                        return Err(DownloadFailure::Status(STATUS_FILE_ERROR));
                    }
                }
                fs::rename(&part_path, &job.target.host_path)
                    .map_err(|_| DownloadFailure::Status(STATUS_FILE_ERROR))?;
                return Ok(done);
            }
            HopOutcome::Redirect(location) => {
                let _ = fs::remove_file(&part_path);
                current_url = resolve_redirect_url(&parsed, &location)
                    .ok_or(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
            }
        }
    }
    Err(DownloadFailure::Status(STATUS_TOO_MANY_REDIRECTS))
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
    part_path: &Path,
    cancel: &AtomicBool,
    state: &Arc<Mutex<DownloadState>>,
    storage_root: Option<&Path>,
    id: i64,
) -> std::result::Result<HopOutcome, DownloadFailure> {
    let upstream = connect_via_egress(egress_sock, ip, url.port)
        .map_err(|_| DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .map_err(|_| DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?;
    let bridge_port = listener
        .local_addr()
        .map_err(|_| DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))?
        .port();
    let done = Arc::new(AtomicBool::new(false));
    let done_bridge = Arc::clone(&done);
    let bridge = std::thread::spawn(move || {
        let _ = listener.set_nonblocking(true);
        loop {
            if done_bridge.load(Ordering::SeqCst) {
                return;
            }
            match listener.accept() {
                Ok((tcp, _)) => {
                    bridge_connection(tcp, upstream, &done_bridge);
                    return;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return,
            }
        }
    });

    let connect_to = format!("{}:{}:127.0.0.1:{}", url.host, url.port, bridge_port);
    let mut cmd = Command::new("curl");
    cmd.arg("--disable")
        .arg("--silent")
        .arg("--show-error")
        .arg("--proto")
        .arg("=http,https")
        .arg("--proto-redir")
        .arg("=http,https")
        .arg("--noproxy")
        .arg("*")
        .arg("--connect-timeout")
        .arg("15")
        .arg("--max-time")
        .arg("180")
        .arg("--output")
        .arg(part_path)
        .arg("--write-out")
        .arg("%{http_code}\n%{content_type}\n%{redirect_url}\n%{size_download}\n")
        .arg("--connect-to")
        .arg(&connect_to);
    if !headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
    {
        cmd.arg("--user-agent").arg("AndroidDownloadManager");
    }
    for (name, value) in headers {
        if !name.contains('\r')
            && !name.contains('\n')
            && !value.contains('\r')
            && !value.contains('\n')
        {
            cmd.arg("-H").arg(format!("{name}: {value}"));
        }
    }
    cmd.arg("--")
        .arg(&url.raw)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => {
            done.store(true, Ordering::SeqCst);
            let _ = bridge.join();
            return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
        }
    };
    let mut stdout = child.stdout.take();
    let mut last_bytes: i64 = 0;
    let mut last_report = Instant::now();
    let status = loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            done.store(true, Ordering::SeqCst);
            let _ = bridge.join();
            let _ = fs::remove_file(part_path);
            return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
        }
        if !crate::network::session_has_network() || crate::network::offline() {
            let _ = child.kill();
            let _ = child.wait();
            done.store(true, Ordering::SeqCst);
            let _ = bridge.join();
            let _ = fs::remove_file(part_path);
            return Err(DownloadFailure::PausedNoNetwork);
        }
        if let Ok(metadata) = fs::metadata(part_path) {
            let len = i64::try_from(metadata.len()).unwrap_or(0);
            if len != last_bytes
                && (last_report.elapsed() >= Duration::from_millis(500)
                    || (len - last_bytes).abs() >= 1024 * 1024)
            {
                update_download_progress(state, storage_root, id, len);
                last_bytes = len;
                last_report = Instant::now();
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                done.store(true, Ordering::SeqCst);
                let _ = bridge.join();
                let _ = fs::remove_file(part_path);
                return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
            }
        }
    };
    done.store(true, Ordering::SeqCst);
    let _ = bridge.join();

    let mut out = String::new();
    if let Some(mut pipe) = stdout.take() {
        let _ = pipe.read_to_string(&mut out);
    }
    if !status.success() {
        let _ = fs::remove_file(part_path);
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
            fs::metadata(part_path)
                .map(|metadata| i64::try_from(metadata.len()).unwrap_or(0))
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
        let _ = fs::remove_file(part_path);
        return Err(DownloadFailure::Status(code));
    }

    Ok(HopOutcome::Complete(DownloadDone {
        bytes_written: size_download.max(0),
        content_type,
    }))
}

fn bridge_connection(mut tcp: std::net::TcpStream, mut unix: UnixStream, done: &AtomicBool) {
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
            |stream: &mut std::net::TcpStream| {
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

fn request_session_proxy(netd_socket: &Path, relay_session: &str) -> std::result::Result<PathBuf, String> {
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
    if bare.eq_ignore_ascii_case("localhost") || bare.to_ascii_lowercase().ends_with(".localhost") {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return Ok(ip);
    }
    if crate::network::host_blocked(bare) {
        crate::network::note_blocked_lookup();
        return Err(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR));
    }
    let egress = crate::network::session_egress().ok_or(DownloadFailure::PausedNoNetwork)?;
    resolve_via_dnsproxyd(&egress.dns_socket, bare)
        .ok_or(DownloadFailure::Status(STATUS_HTTP_DATA_ERROR))
}

fn resolve_via_dnsproxyd(path: &Path, host: &str) -> Option<IpAddr> {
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
    storage_root: Option<&Path>,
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
    storage_root: Option<&Path>,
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
    storage_root: Option<&Path>,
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
        let (https, rest) = if let Some(rest) = raw.strip_prefix("http://") {
            (false, rest)
        } else if let Some(rest) = raw.strip_prefix("https://") {
            (true, rest)
        } else {
            return None;
        };
        let (authority, path_and_query) = match rest.find(['/', '?']) {
            Some(idx) if rest.as_bytes()[idx] == b'?' => (&rest[..idx], format!("/{}", &rest[idx..])),
            Some(idx) => (&rest[..idx], rest[idx..].to_string()),
            None => (rest, "/".to_string()),
        };
        let authority = authority.split('@').next_back().unwrap_or(authority);
        if authority.is_empty() {
            return None;
        }
        let default_port = if https { 443 } else { 80 };
        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let end = bracketed.find(']')?;
            let host = format!("[{}]", &bracketed[..end]);
            let after = &bracketed[end + 1..];
            let port = if let Some(p) = after.strip_prefix(':') {
                p.parse::<u16>().ok()?
            } else if after.is_empty() {
                default_port
            } else {
                return None;
            };
            (host, port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            (h.to_string(), p.parse::<u16>().ok()?)
        } else {
            (authority.to_string(), default_port)
        };
        if host.is_empty() {
            return None;
        }
        Some(Self {
            raw: raw.to_string(),
            https,
            host,
            port,
            path_and_query,
        })
    }
}

fn resolve_redirect_url(base: &ParsedUrl, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Some(loc.to_string());
    }
    let scheme = if base.https { "https" } else { "http" };
    let default_port = if base.https { 443 } else { 80 };
    let host_port = if base.port == default_port {
        base.host.clone()
    } else {
        format!("{}:{}", base.host, base.port)
    };
    if let Some(rest) = loc.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    if loc.starts_with('/') {
        return Some(format!("{scheme}://{host_port}{loc}"));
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

#[derive(Debug, Clone)]
struct ValidatedDest {
    guest_path: String,
    host_path: PathBuf,
    shared_rel: Option<String>,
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

fn validate_destination_path(
    raw_path: &str,
    caller_pkg: &str,
    storage_root: Option<&Path>,
    allow_downloads_dir_only: bool,
) -> Result<ValidatedDest> {
    if raw_path.is_empty() || raw_path.split('/').any(|part| part == "..") {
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
        let host_path = match storage_root {
            Some(root) => {
                if parts[1].eq_ignore_ascii_case("data") {
                    root.join(owner_pkg).join(&rel)
                } else {
                    root.join(shared_storage::SHARED_DIR)
                        .join("volume")
                        .join(&rel)
                }
            }
            None => PathBuf::from(&guest_path),
        };
        if let Some(root) = storage_root {
            if path_has_symlink(root, &host_path) {
                return Err(ServiceError::android(
                    crate::exception::EX_SECURITY,
                    format!("Destination path contains a symbolic link: {guest_path}"),
                ));
            }
        }
        return Ok(ValidatedDest {
            guest_path,
            host_path,
            shared_rel: None,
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

    let host_path = match storage_root {
        Some(root) => root
            .join(shared_storage::SHARED_DIR)
            .join("volume")
            .join(&rel),
        None => PathBuf::from(&guest_path),
    };
    if let Some(root) = storage_root {
        if path_has_symlink(root, &host_path) {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("Destination path contains a symbolic link: {guest_path}"),
            ));
        }
    }
    Ok(ValidatedDest {
        guest_path,
        host_path,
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

fn download_cache_dir(storage_root: Option<&Path>) -> PathBuf {
    storage_root
        .map(|root| root.join("@downloads"))
        .unwrap_or_else(|| std::env::temp_dir().join("acos-downloads"))
}

fn download_cache_host_path(storage_root: Option<&Path>, id: i64) -> PathBuf {
    download_cache_dir(storage_root).join(format!("download-{id}.bin"))
}

fn path_has_symlink(base: &Path, target: &Path) -> bool {
    let Ok(rel) = target.strip_prefix(base) else {
        return true;
    };
    let mut current = base.to_path_buf();
    if fs::symlink_metadata(&current)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
    {
        return true;
    }
    for component in rel.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return false,
            Err(_) => return true,
        }
    }
    false
}

fn is_android_data_rel(rel: &str) -> bool {
    let mut parts = rel.split('/');
    parts
        .next()
        .is_some_and(|p| p.eq_ignore_ascii_case("Android"))
        && parts
            .next()
            .is_some_and(|p| p.eq_ignore_ascii_case("data"))
}

fn resolve_existing_host_path(
    guest_path: &str,
    pkg_hint: Option<&str>,
    storage_root: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(name) = guest_path.strip_prefix(CACHE_GUEST_PREFIX) {
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
        {
            return None;
        }
        let candidate = download_cache_dir(storage_root).join(name);
        if let Some(root) = storage_root {
            if path_has_symlink(root, &candidate) {
                return None;
            }
        }
        return candidate.is_file().then_some(candidate);
    }
    if guest_path.split('/').any(|part| part == "..") {
        return None;
    }
    let root = storage_root?;
    let rel = shared_storage::relative(guest_path)?;
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 3
        && parts[0].eq_ignore_ascii_case("Android")
        && parts[1].eq_ignore_ascii_case("data")
    {
        let owner = parts[2];
        let candidate = root.join(owner).join(&rel);
        if !path_has_symlink(root, &candidate) && candidate.is_file() {
            return Some(candidate);
        }
        if let Some(pkg) = pkg_hint {
            let candidate = root.join(pkg).join(&rel);
            if !path_has_symlink(root, &candidate) && candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let shared = root
        .join(shared_storage::SHARED_DIR)
        .join("volume")
        .join(&rel);
    if path_has_symlink(root, &shared) {
        return None;
    }
    shared.is_file().then_some(shared)
}

fn temp_part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".acospart");
    PathBuf::from(os)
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

    #[test]
    fn validates_destination_paths_per_aosp_rules() {
        let root = PathBuf::from("/tmp/acos-test-dl-root");
        let ok_pub = validate_destination_path(
            "/storage/emulated/0/Download/sub/file.bin",
            "com.example.app",
            Some(&root),
            false,
        )
        .expect("standard public dir allowed");
        assert_eq!(ok_pub.guest_path, "/storage/emulated/0/Download/sub/file.bin");
        assert_eq!(ok_pub.shared_rel.as_deref(), Some("Download/sub/file.bin"));

        let ok_own = validate_destination_path(
            "/sdcard/Android/data/com.example.app/files/out.bin",
            "com.example.app",
            Some(&root),
            false,
        )
        .expect("own private dir allowed");
        assert_eq!(
            ok_own.host_path,
            root.join("com.example.app/Android/data/com.example.app/files/out.bin")
        );

        assert!(validate_destination_path(
            "/sdcard/Android/data/com.android.shell/files/x",
            "com.example.app",
            Some(&root),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/storage/emulated/0/TestDir/uriFile.bin",
            "com.example.app",
            Some(&root),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/sdcard/uriFile.bin",
            "com.example.app",
            Some(&root),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/sdcard/Android/data/com.example.app/../uriFile.bin",
            "com.example.app",
            Some(&root),
            false,
        )
        .is_err());

        assert!(validate_destination_path(
            "/storage/emulated/0/Documents/colors.txt",
            "com.example.app",
            Some(&root),
            true,
        )
        .is_err());

        assert!(validate_destination_path(
            "/data/user/0/com.example.app/files/colors.txt",
            "com.example.app",
            Some(&root),
            true,
        )
        .is_err());
    }

    #[test]
    fn parses_urls_and_redirects() {
        let u = ParsedUrl::parse("http://127.0.0.1:8080/test?x=1").unwrap();
        assert!(!u.https);
        assert_eq!(u.host, "127.0.0.1");
        assert_eq!(u.port, 8080);
        assert_eq!(u.path_and_query, "/test?x=1");

        let s = ParsedUrl::parse("https://www.example.com").unwrap();
        assert!(s.https);
        assert_eq!(s.host, "www.example.com");
        assert_eq!(s.port, 443);
        assert_eq!(s.path_and_query, "/");

        assert_eq!(
            resolve_redirect_url(&s, "/next").as_deref(),
            Some("https://www.example.com/next")
        );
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
        let state = Arc::new(Mutex::new(DownloadState::default()));
        let shared = Arc::new(Mutex::new(SharedStorage::default()));
        let perms = Arc::new(Mutex::new(PermissionStore::default()));
        let mut svc = DownloadProviderService::new(Arc::clone(&state), shared, perms);

        let mut vals = Values::new();
        vals.insert("uri".into(), "http://www.example.com/file".into());
        vals.insert("destination".into(), DESTINATION_CACHE_PARTITION_PURGEABLE.to_string());
        vals.insert("is_public_api".into(), "1".into());
        let inserted = svc
            .insert("content://downloads/my_downloads", &vals)
            .expect("insert");
        assert!(inserted.starts_with("content://downloads/my_downloads/"));

        for _ in 0..40 {
            let cur = svc
                .query(
                    "content://downloads/my_downloads",
                    Some(&["status".into()]),
                    None,
                )
                .expect("query");
            if let Some(row) = cur.rows.first() {
                if row[0] == Field::Long(STATUS_WAITING_FOR_NETWORK) {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("expected download to stay paused with STATUS_WAITING_FOR_NETWORK while offline");
    }
}
