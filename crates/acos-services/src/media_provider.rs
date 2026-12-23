//! In-process MediaStore provider (`content://media/...`) over the Session's
//! shared volume. Zero cost until the first guest transaction.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use acos_aidl::MethodInfo;
use acos_parcel::{Parcel, ParcelFd};
use rustix::fs::OFlags;

use crate::cursor::{uri_string, CursorResult, Field, QueryRequest};
use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, PendingDelivery, ServiceObject};
use crate::parcelable;
use crate::permissions::{PermissionStore, PERMISSION_GRANTED};
use crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR;
use crate::shared_storage::{
    self as shared_storage, Collection, Order, QueryOptions, Row, SharedStorage, StorageCaller,
    StorageError, Values,
};
use crate::value::{Bundle, DynamicValue, Value};

/// Provider authority.
pub const MEDIA_AUTHORITY: &str = "media";
/// Provider package.
pub const MEDIA_PACKAGE: &str = "com.android.providers.media";
/// Provider class.
pub const MEDIA_CLASS: &str = "com.android.providers.media.MediaProvider";
/// Provider process.
pub const MEDIA_PROCESS: &str = "android.process.media";

const MANAGE_EXTERNAL_STORAGE: &str = "android.permission.MANAGE_EXTERNAL_STORAGE";
const READ_EXTERNAL_STORAGE: &str = "android.permission.READ_EXTERNAL_STORAGE";
const WRITE_EXTERNAL_STORAGE: &str = "android.permission.WRITE_EXTERNAL_STORAGE";
const READ_MEDIA_IMAGES: &str = "android.permission.READ_MEDIA_IMAGES";
const READ_MEDIA_VIDEO: &str = "android.permission.READ_MEDIA_VIDEO";
const READ_MEDIA_AUDIO: &str = "android.permission.READ_MEDIA_AUDIO";
const SHELL_UID: i32 = 2000;

const ASSET_UNKNOWN_LENGTH: i64 = -1;
/// `DatabaseUtils.writeExceptionToParcel` code for `FileNotFoundException`.
const DB_EX_FILE_NOT_FOUND: i32 = 1;

mod tx {
    pub const GET_TYPE: u32 = 2;
    pub const INSERT: u32 = 3;
    pub const DELETE: u32 = 4;
    pub const UPDATE: u32 = 10;
    pub const OPEN_FILE: u32 = 14;
    pub const OPEN_ASSET_FILE: u32 = 15;
    pub const CALL: u32 = 21;
    pub const GET_STREAM_TYPES: u32 = 22;
}

const DEFAULT_COLUMNS: [&str; 11] = [
    "_id",
    "_data",
    "_display_name",
    "_size",
    "mime_type",
    "media_type",
    "relative_path",
    "owner_package_name",
    "date_added",
    "date_modified",
    "is_pending",
];

const ALL_COLUMNS: [&str; 22] = [
    "_id",
    "_data",
    "_display_name",
    "_size",
    "mime_type",
    "media_type",
    "relative_path",
    "owner_package_name",
    "date_added",
    "date_modified",
    "is_pending",
    "title",
    "volume_name",
    "width",
    "height",
    "duration",
    "orientation",
    "is_trashed",
    "is_favorite",
    "document_id",
    "flags",
    "primary_directory",
];

/// In-process `IContentProvider` for `content://media`.
pub struct MediaProviderService {
    shared: Arc<Mutex<SharedStorage>>,
    permissions: Arc<Mutex<PermissionStore>>,
    deliveries: Vec<PendingDelivery>,
}

impl MediaProviderService {
    /// Build the provider over the session's shared state and permissions.
    #[must_use]
    pub fn new(
        shared: Arc<Mutex<SharedStorage>>,
        permissions: Arc<Mutex<PermissionStore>>,
    ) -> Self {
        Self {
            shared,
            permissions,
            deliveries: Vec::new(),
        }
    }

    fn store(&self) -> std::sync::MutexGuard<'_, PermissionStore> {
        self.permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn caller(&self) -> StorageCaller {
        let uid = acos_parcel::calling_uid() as i32;
        let app_id = uid % 100_000;
        if app_id == 0 || app_id == 1000 || uid == SHELL_UID {
            return StorageCaller::shell();
        }
        let store = self.store();
        let package = store.package_for_uid(uid as u32).unwrap_or_default();
        let granted = |permission: &str| {
            store.check_uid_permission(uid as u32, permission) == PERMISSION_GRANTED
        };
        let all_files = store
            .entry(MANAGE_EXTERNAL_STORAGE)
            .is_some_and(|entry| entry.granted)
            || granted(MANAGE_EXTERNAL_STORAGE);
        StorageCaller {
            package,
            target_sdk: 34,
            legacy: false,
            read_external: granted(READ_EXTERNAL_STORAGE),
            write_external: granted(WRITE_EXTERNAL_STORAGE),
            images: granted(READ_MEDIA_IMAGES),
            video: granted(READ_MEDIA_VIDEO),
            audio: granted(READ_MEDIA_AUDIO),
            all_files,
        }
    }

    fn flush_notifications(&mut self) {
        let notifications = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take_notifications();
        for (binder, uris, flags) in notifications {
            let mut data = Parcel::new();
            if data
                .write_interface_token("android.database.IContentObserver")
                .is_err()
            {
                continue;
            }
            data.write_int32(0); // selfUpdate false
            data.write_int32(i32::try_from(uris.len()).unwrap_or(0));
            for uri in &uris {
                if write_uri_payload(&mut data, uri).is_err() {
                    break;
                }
            }
            data.write_int32(flags);
            data.write_int32(0); // userId
            self.deliveries.push(PendingDelivery {
                target: binder,
                interface: "android.database.IContentObserver".to_string(),
                code: 2,
                method: "onChangeEtc".to_string(),
                data,
            });
        }
    }

    fn query(
        &mut self,
        uri: &str,
        projection: Option<&[String]>,
        query_args: Option<&Bundle>,
    ) -> Result<CursorResult> {
        let (collection, id) = parse_uri(uri)?;
        let columns = projection_columns(projection)?;
        let options = parse_query_options(query_args)?;
        let caller = self.caller();
        let rows = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .query_rows(&caller, collection, id, &options)
                .map_err(storage_error)?
        };
        let width = columns.len();
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let mut cells = Vec::with_capacity(width);
            for column in &columns {
                cells.push(row_field(row, column, collection));
            }
            out.push(cells);
        }
        Ok(CursorResult::new(columns, out))
    }

    fn get_type(&self, uri: &str) -> Result<String> {
        let (collection, id) = parse_uri(uri)?;
        if let Some(id) = id {
            let caller = self.caller();
            let row = {
                let mut shared = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                shared
                    .query_rows(&caller, collection, Some(id), &QueryOptions::default())
                    .map_err(storage_error)?
                    .into_iter()
                    .next()
            };
            if let Some(row) = row {
                return Ok(row.mime_type);
            }
        }
        Ok(match collection {
            Collection::Images => "vnd.android.cursor.dir/image",
            Collection::Audio => "vnd.android.cursor.dir/audio",
            Collection::Video => "vnd.android.cursor.dir/video",
            Collection::Files => "vnd.android.cursor.dir/file",
            Collection::Downloads => "vnd.android.cursor.dir/download",
        }
        .to_string())
    }

    fn open_file(&mut self, uri: &str, mode: &str) -> Result<ParcelFd> {
        let (collection, id) = parse_uri(uri)?;
        let id = id.ok_or_else(|| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "openFile".into(),
            detail: format!("media URI {uri:?} does not name a row"),
        })?;
        let caller = self.caller();
        let row = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .query_rows(&caller, collection, Some(id), &QueryOptions::default())
                .map_err(storage_error)?
                .into_iter()
                .next()
                .ok_or_else(|| ServiceError::BadRequest {
                    interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                    method: "openFile".into(),
                    detail: format!("media row {id} not found"),
                })?
        };
        let flags = flags_for_mode(mode)?;
        let fd = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if flags.contains(OFlags::CREATE) {
                if let Some((parent, _)) = row.rel.rsplit_once('/') {
                    shared
                        .make_directories(parent)
                        .map_err(errno_error("openFile"))?;
                }
            }
            shared
                .open(&caller, &row.rel, flags.bits() as i32)
                .map_err(errno_error("openFile"))?
                .fd
        };
        Ok(ParcelFd::from_owned(fd))
    }

    fn insert(&mut self, uri: &str, values: &Values) -> Result<String> {
        let (collection, id) = parse_uri(uri)?;
        if id.is_some() {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "insert".into(),
                detail: format!("cannot insert into item URI {uri:?}"),
            });
        }
        let caller = self.caller();
        let new_id = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .insert_row(&caller, collection, values)
                .map_err(storage_error)?
        };
        self.flush_notifications();
        Ok(item_uri(collection, new_id))
    }

    fn update(&mut self, uri: &str, values: &Values, extras: Option<&Bundle>) -> Result<i64> {
        let (collection, id) = parse_uri(uri)?;
        let options = parse_query_options(extras)?;
        let caller = self.caller();
        let changed = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .update_rows(&caller, collection, id, &options, values)
                .map_err(storage_error)?
        };
        self.flush_notifications();
        Ok(changed as i64)
    }

    fn delete(&mut self, uri: &str, extras: Option<&Bundle>) -> Result<i64> {
        let (collection, id) = parse_uri(uri)?;
        let options = parse_query_options(extras)?;
        let caller = self.caller();
        let deleted = {
            let mut shared = self
                .shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            shared
                .delete_rows(&caller, collection, id, &options)
                .map_err(storage_error)?
        };
        self.flush_notifications();
        Ok(deleted as i64)
    }

    fn call_provider(
        &mut self,
        _authority: &str,
        method: &str,
        arg: Option<&str>,
        extras: Option<&Bundle>,
    ) -> Result<Bundle> {
        match method {
            "scan_file" => {
                let path = arg
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        extras.and_then(|bundle| {
                            bundle
                                .get("android:query-arg-file-path")
                                .or_else(|| bundle.get("file_path"))
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                    })
                    .ok_or_else(|| ServiceError::BadRequest {
                        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                        method: "call(scan_file)".into(),
                        detail: "scan_file needs a file path".into(),
                    })?;
                let rel = shared_storage::relative(&path).ok_or_else(|| {
                    ServiceError::BadRequest {
                        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                        method: "call(scan_file)".into(),
                        detail: format!("path {path:?} is outside shared storage"),
                    }
                })?;
                if rel.is_empty() {
                    return Ok(Bundle::new());
                }
                let caller = self.caller();
                let mut shared = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let mut row;
                {
                    let rows = shared
                        .query_rows(
                            &caller,
                            Collection::Files,
                            None,
                            &QueryOptions {
                                selection: Some("rel = ?".into()),
                                selection_args: vec![rel.clone()],
                                ..QueryOptions::default()
                            },
                        )
                        .map_err(storage_error)?;
                    row = rows.into_iter().next();
                }
                if row.is_none() {
                    if shared.file_facts(&rel).is_none() {
                        drop(shared);
                        return Ok(Bundle::new());
                    }
                    let mime = shared_storage::mime_of_name(&rel).unwrap_or(shared_storage::MIME_UNKNOWN);
                    let id = shared
                        .add_file_row(&rel, mime, Some(&caller.package))
                        .map_err(|code| storage_error(StorageError::new(code, "scan_file failed")))?;
                    shared.notify_row(&rel, crate::shared_storage::NOTIFY_INSERT);
                    let _ = id;
                    let rows = shared
                        .query_rows(
                            &caller,
                            Collection::Files,
                            None,
                            &QueryOptions {
                                selection: Some("rel = ?".into()),
                                selection_args: vec![rel.clone()],
                                ..QueryOptions::default()
                            },
                        )
                        .map_err(storage_error)?;
                    row = rows.into_iter().next();
                }
                drop(shared);
                self.flush_notifications();
                let mut reply = Bundle::new();
                if let Some(row) = row {
                    let collection = collection_for_row(&row);
                    let uri = item_uri(collection, row.id);
                    reply.put("uri", Value::Str(Some(uri.clone())));
                    reply.put("android:query-arg-resolved-file", Value::Str(Some(uri.clone())));
                    reply.put("resolved_file", Value::Str(Some(uri)));
                }
                Ok(reply)
            }
            "scan_volume" => Ok(Bundle::new()),
            other => Err(ServiceError::UnsupportedAndroidApi {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                code: 21,
                method: format!("call({other})"),
            }),
        }
    }
}

impl ServiceObject for MediaProviderService {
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
        if !request.uri.starts_with("content://media") {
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
            tx::GET_STREAM_TYPES => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "getStreamTypes")?;
                let filter = data.read_string16()?.unwrap_or_else(|| "*/*".into());
                let mime = self.get_type(&uri)?;
                reply.reset();
                write_no_exception(reply);
                if mime_matches(&filter, &mime) {
                    reply.write_int32(1);
                    reply.write_string16(&mime)?;
                } else {
                    reply.write_int32(0);
                }
                Ok(true)
            }
            tx::OPEN_FILE | tx::OPEN_ASSET_FILE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "openFile")?;
                let mode = data.read_string16()?.unwrap_or_else(|| "r".into());
                let _signal = data.read_strong_binder()?;
                let fd = match self.open_file(&uri, &mode) {
                    Ok(fd) => fd,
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
                write_pfd(reply, &fd)?;
                if code == tx::OPEN_ASSET_FILE {
                    reply.write_int64(0);
                    reply.write_int64(ASSET_UNKNOWN_LENGTH);
                    reply.write_int32(0);
                }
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
            tx::CALL => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let authority = data.read_string16()?.unwrap_or_default();
                let method = data.read_string16()?.unwrap_or_default();
                let arg = data.read_string16()?;
                let extras = parcelable::read_bundle(data)?;
                let bundle = self.call_provider(
                    &authority,
                    &method,
                    arg.as_deref(),
                    extras.as_ref(),
                )?;
                reply.reset();
                write_no_exception(reply);
                parcelable::write_bundle(reply, Some(&bundle))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.deliveries)
    }
}

fn storage_error(error: StorageError) -> ServiceError {
    ServiceError::BadRequest {
        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
        method: "query".into(),
        detail: error.message,
    }
}

fn errno_error(method: &'static str) -> impl FnOnce(i32) -> ServiceError {
    move |code| ServiceError::BadRequest {
        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
        method: method.into(),
        detail: std::io::Error::from_raw_os_error(code).to_string(),
    }
}

fn write_pfd(reply: &mut Parcel, fd: &ParcelFd) -> Result<()> {
    reply.write_int32(0);
    reply.write_file_descriptor(fd.as_fd())?;
    Ok(())
}

fn write_uri_payload(parcel: &mut Parcel, uri: &str) -> Result<()> {
    parcelable::write_payload(
        parcel,
        &crate::value::Parcelable::ordered(
            "android.net.Uri",
            vec![Value::Int(1), Value::Str8(Some(uri.to_string()))],
        ),
    )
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
        values.insert(key, dynamic_to_string(value)?);
    }
    Ok(values)
}

fn dynamic_to_string(value: DynamicValue) -> Result<String> {
    Ok(match value {
        DynamicValue::Null => String::new(),
        DynamicValue::String(Some(text)) => text,
        DynamicValue::String(None) => String::new(),
        DynamicValue::Int(value) => value.to_string(),
        DynamicValue::Short(value) => value.to_string(),
        DynamicValue::Long(value) => value.to_string(),
        DynamicValue::Float(value) => value.to_string(),
        DynamicValue::Double(value) => value.to_string(),
        DynamicValue::Bool(value) => i32::from(value).to_string(),
        DynamicValue::Byte(value) => value.to_string(),
        other => {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "ContentValues".into(),
                detail: format!("unsupported value type {other:?}"),
            })
        }
    })
}

fn flags_for_mode(mode: &str) -> Result<OFlags> {
    match mode {
        "r" => Ok(OFlags::RDONLY),
        "w" | "wt" => Ok(OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC),
        "wa" => Ok(OFlags::WRONLY | OFlags::CREATE | OFlags::APPEND),
        "rw" => Ok(OFlags::RDWR | OFlags::CREATE),
        "rwt" => Ok(OFlags::RDWR | OFlags::CREATE | OFlags::TRUNC),
        other => Err(ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "openFile".into(),
            detail: format!("unsupported file mode {other:?}"),
        }),
    }
}

fn parse_uri(uri: &str) -> Result<(Collection, Option<i64>)> {
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let rest = path
        .strip_prefix("content://media/")
        .ok_or_else(|| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "media".into(),
            detail: format!("not a media content URI: {uri}"),
        })?;
    let segments: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
    if segments.is_empty() {
        return Err(ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "media".into(),
            detail: format!("media URI has no volume: {uri}"),
        });
    }
    let (volume_index, collection) = if segments[0].starts_with("external") {
        let collection = segments
            .get(1)
            .and_then(|segment| Collection::from_segment(segment))
            .ok_or_else(|| ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "media".into(),
                detail: format!("unknown media collection in {uri}"),
            })?;
        (1, collection)
    } else if segments[0] == "internal" {
        return Err(ServiceError::UnsupportedAndroidApi {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            code: 1,
            method: format!("internal volume URI {uri}"),
        });
    } else {
        let collection = Collection::from_segment(segments[0]).ok_or_else(|| {
            ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "media".into(),
                detail: format!("unknown media collection in {uri}"),
            }
        })?;
        (0, collection)
    };
    let tail = &segments[volume_index + 1..];
    let id = match tail {
        [] => None,
        ["media"] => None,
        ["media", id] => Some(parse_id(id, uri)?),
        [id] if id.chars().all(|c| c.is_ascii_digit()) && !id.is_empty() => {
            Some(parse_id(id, uri)?)
        }
        ["items"] => None,
        _ => {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "media".into(),
                detail: format!("unsupported media URI path {uri}"),
            })
        }
    };
    Ok((collection, id))
}

fn parse_id(raw: &str, uri: &str) -> Result<i64> {
    raw.parse::<i64>()
        .map_err(|_| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "media".into(),
            detail: format!("invalid row id in {uri}"),
        })
}

fn projection_columns(projection: Option<&[String]>) -> Result<Vec<String>> {
    let Some(projection) = projection.filter(|columns| !columns.is_empty()) else {
        return Ok(DEFAULT_COLUMNS.iter().map(|c| (*c).to_string()).collect());
    };
    let mut columns = Vec::with_capacity(projection.len());
    for column in projection {
        let column = column.trim();
        if !ALL_COLUMNS.contains(&column) {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "query".into(),
                detail: format!("no such column: {column}"),
            });
        }
        columns.push(column.to_string());
    }
    Ok(columns)
}

fn parse_query_options(bundle: Option<&Bundle>) -> Result<QueryOptions> {
    let Some(bundle) = bundle else {
        return Ok(QueryOptions::default());
    };
    let selection = bundle
        .get("android:query-arg-sql-selection")
        .and_then(Value::as_str)
        .map(str::to_string);
    let selection_args = match bundle.get("android:query-arg-sql-selection-args") {
        Some(Value::StringArray(Some(args))) => args
            .iter()
            .map(|arg| arg.clone().unwrap_or_default())
            .collect(),
        Some(Value::List(Some(items))) => items
            .iter()
            .map(|item| match item {
                Value::Str(Some(value)) | Value::Str8(Some(value)) => value.clone(),
                _ => String::new(),
            })
            .collect(),
        Some(_) => {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "query".into(),
                detail: "selection args must be a string array".into(),
            })
        }
        None => Vec::new(),
    };
    let mut order = Vec::new();
    if let Some(sort) = bundle
        .get("android:query-arg-sql-sort-order")
        .and_then(Value::as_str)
    {
        for part in sort.split(',') {
            let mut words = part.split_whitespace();
            let Some(column) = words.next() else {
                continue;
            };
            let descending = words
                .next()
                .is_some_and(|direction| direction.eq_ignore_ascii_case("DESC"));
            order.push(Order {
                column: column.to_string(),
                descending,
            });
        }
    } else if let Some(Value::StringArray(Some(columns))) =
        bundle.get("android:query-arg-sort-columns")
    {
        let descending = bundle
            .get("android:query-arg-sort-direction")
            .and_then(Value::as_int)
            == Some(1);
        for column in columns.iter().flatten() {
            order.push(Order {
                column: column.clone(),
                descending,
            });
        }
    }
    let limit = bundle
        .get("android:query-arg-sql-limit")
        .or_else(|| bundle.get("android:query-arg-limit"))
        .and_then(value_as_i64);
    let offset = bundle
        .get("android:query-arg-offset")
        .and_then(value_as_i64);
    let include_pending = false;
    Ok(QueryOptions {
        selection,
        selection_args,
        order,
        limit,
        offset,
        include_pending,
    })
}

fn value_as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Int(value) => Some(i64::from(*value)),
        Value::Long(value) => Some(*value),
        Value::Str(Some(value)) | Value::Str8(Some(value)) => value.trim().parse().ok(),
        _ => None,
    }
}

fn row_field(row: &Row, column: &str, collection: Collection) -> Field {
    match column {
        "_id" => Field::Long(row.id),
        "_data" => Field::text(format!("/storage/emulated/0/{}", row.rel)),
        "_display_name" => Field::text(row.display_name.clone()),
        "_size" => Field::Long(row.size),
        "mime_type" => Field::text(row.mime_type.clone()),
        "media_type" => Field::Long(row.media_type),
        "relative_path" => Field::text(row.relative_path.clone()),
        "owner_package_name" => match &row.owner {
            Some(owner) => Field::text(owner.clone()),
            None => Field::Null,
        },
        "date_added" => Field::Long(row.date_added),
        "date_modified" => Field::Long(row.date_modified),
        "is_pending" => Field::Long(i64::from(row.pending)),
        "title" => Field::text(
            row.display_name
                .rsplit_once('.')
                .map_or(row.display_name.clone(), |(stem, _)| stem.to_string()),
        ),
        "volume_name" => Field::text("external_primary"),
        "width" | "height" | "duration" | "orientation" => Field::Null,
        "is_trashed" | "is_favorite" | "flags" => Field::Long(0),
        "document_id" => Field::text(format!("{}:{}", collection.segment(), row.id)),
        "primary_directory" => {
            let top = row.rel.split('/').next().unwrap_or("");
            Field::text(top.to_ascii_lowercase())
        }
        _ => Field::Null,
    }
}

fn item_uri(collection: Collection, id: i64) -> String {
    match collection {
        Collection::Images | Collection::Audio | Collection::Video => {
            format!("content://media/external/{}/media/{id}", collection.segment())
        }
        Collection::Files | Collection::Downloads => {
            format!("content://media/external/{}/{id}", collection.segment())
        }
    }
}

fn collection_for_row(row: &Row) -> Collection {
    match row.media_type {
        shared_storage::TYPE_IMAGE => Collection::Images,
        shared_storage::TYPE_AUDIO => Collection::Audio,
        shared_storage::TYPE_VIDEO => Collection::Video,
        _ if row.rel.to_ascii_lowercase().starts_with("download/") => Collection::Downloads,
        _ => Collection::Files,
    }
}

fn mime_matches(filter: &str, mime: &str) -> bool {
    filter == "*/*"
        || filter.eq_ignore_ascii_case(mime)
        || filter
            .strip_suffix("/*")
            .is_some_and(|prefix| mime.starts_with(prefix) && mime.as_bytes().get(prefix.len()) == Some(&b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_media_uris() {
        assert_eq!(
            parse_uri("content://media/external/images/media").unwrap(),
            (Collection::Images, None)
        );
        assert_eq!(
            parse_uri("content://media/external/images/media/7").unwrap(),
            (Collection::Images, Some(7))
        );
        assert_eq!(
            parse_uri("content://media/external/downloads/3").unwrap(),
            (Collection::Downloads, Some(3))
        );
        assert_eq!(
            parse_uri("content://media/external/file/9").unwrap(),
            (Collection::Files, Some(9))
        );
        assert!(parse_uri("content://media/external/unknown").is_err());
        assert!(parse_uri("content://media/external/images/media/abc").is_err());
    }

    #[test]
    fn unknown_projection_column_is_an_error() {
        assert!(projection_columns(Some(&["secret".into()])).is_err());
        assert!(projection_columns(None).is_ok());
    }
}
