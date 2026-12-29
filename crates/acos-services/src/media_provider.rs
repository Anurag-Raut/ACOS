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
use crate::permissions::PermissionStore;
use crate::picker_provider::CONTENT_PROVIDER_DESCRIPTOR;
use crate::shared_storage::{
    self as shared_storage, Collection, MatchTrashed, QueryOptions, Row, SharedStorage, StorageCaller,
    StorageError, Values, COLUMNS,
};
use acos_sqlite::SqlValue;

use crate::value::{Bundle, DynamicValue, Value};

/// Provider authority.
pub const MEDIA_AUTHORITY: &str = "media";
/// Provider package.
pub const MEDIA_PACKAGE: &str = "com.android.providers.media";
/// Provider class.
pub const MEDIA_CLASS: &str = "com.android.providers.media.MediaProvider";
/// Provider process.
pub const MEDIA_PROCESS: &str = "android.process.media";


const ASSET_UNKNOWN_LENGTH: i64 = -1;
/// `DatabaseUtils.writeExceptionToParcel` code for `FileNotFoundException`.
const DB_EX_FILE_NOT_FOUND: i32 = 1;

/// `DatabaseUtils.writeExceptionToParcel` code for `SQLiteConstraintException`.
const DB_EX_SQLITE_CONSTRAINT: i32 = 5;

mod tx {
    pub const GET_TYPE: u32 = 2;
    pub const INSERT: u32 = 3;
    pub const DELETE: u32 = 4;
    pub const UPDATE: u32 = 10;
    pub const OPEN_FILE: u32 = 14;
    pub const OPEN_ASSET_FILE: u32 = 15;
    pub const CALL: u32 = 21;
    pub const GET_STREAM_TYPES: u32 = 22;
    pub const OPEN_TYPED_ASSET_FILE: u32 = 23;
    pub const CANONICALIZE: u32 = 25;
    pub const UNCANONICALIZE: u32 = 26;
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

    fn caller(&self) -> StorageCaller {
        StorageCaller::for_uid(
            &self
                .permissions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            acos_parcel::calling_uid(),
        )
    }

    /// Queue one `onChangeEtc` for each observer of a change. In a `Uri[]` a presence
    /// marker comes before each element, as `Parcel.createTypedArray` reads it.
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
                data.write_int32(1);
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
        if let Some(cursor) = self.query_audio_view(uri, projection)? {
            return Ok(cursor);
        }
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
                cells.push(row_field(row, column));
            }
            out.push(cells);
        }
        Ok(CursorResult::new(columns, out))
    }

    /// Query a view that `MediaProvider` derives from the tags of audio files
    /// (`audio/artists`, `albums`, `genres`, `playlists`). ACOS does not read
    /// tags: with no audio in reach the answer is empty, as on a device, and
    /// with audio in reach it is a refusal. `None` for any other URI.
    fn query_audio_view(
        &mut self,
        uri: &str,
        projection: Option<&[String]>,
    ) -> Result<Option<CursorResult>> {
        let path = uri.split(['?', '#']).next().unwrap_or(uri);
        let view = path
            .strip_prefix("content://media/external")
            .and_then(|rest| rest.split_once("/audio/"))
            .and_then(|(_, view)| view.split('/').next());
        let Some(view @ ("artists" | "albums" | "genres" | "playlists")) = view else {
            return Ok(None);
        };
        let columns: Vec<String> = projection.unwrap_or_default().to_vec();
        for column in columns.iter().filter(|column| *column != "album_art") {
            projection_columns(Some(std::slice::from_ref(column)))?;
        }
        let caller = self.caller();
        let audio = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .all_rows()
            .map_err(storage_error)?
            .into_iter()
            .any(|row| {
                matches!(
                    row.media_type,
                    shared_storage::TYPE_AUDIO | shared_storage::TYPE_PLAYLIST
                ) && caller.can_read(row.owner.as_deref(), row.media_type)
            });
        if audio {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                code: 1,
                method: format!("query of audio/{view}: ACOS does not read audio tags"),
            });
        }
        let columns = if columns.is_empty() {
            vec!["_id".to_string()]
        } else {
            columns
        };
        Ok(Some(CursorResult::new(columns, Vec::new())))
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
        if flags.intersects(OFlags::RDWR | OFlags::WRONLY)
            && !caller.can_write(row.owner.as_deref())
        {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("{} has no access to {uri}", caller.package),
            ));
        }
        let fd = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .open_row(&row.rel, flags)
            .map_err(errno_error("openFile"))?;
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
                let row = {
                    let mut shared = self
                        .shared
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    shared.scan_file(&caller, &rel).map_err(storage_error)?
                };
                self.flush_notifications();
                let mut reply = Bundle::new();
                if let Some(row) = row {
                    // `Intent.EXTRA_STREAM`, which `MediaStore.scanFile` reads.
                    reply.put(
                        "android.intent.extra.STREAM",
                        Value::NamedParcelable(uri_parcelable(&item_uri(
                            collection_for_row(&row),
                            row.id,
                        ))),
                    );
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
            tx::OPEN_FILE | tx::OPEN_ASSET_FILE | tx::OPEN_TYPED_ASSET_FILE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "openFile")?;
                let text = data.read_string16()?;
                let mode = if code == tx::OPEN_TYPED_ASSET_FILE {
                    // `EXTRA_SIZE` asks for a thumbnail; ACOS sends the file and
                    // `ContentResolver.loadThumbnail` scales it.
                    let _options = parcelable::read_bundle(data)?;
                    let mime = self.get_type(&uri)?;
                    if !mime_matches(text.as_deref().unwrap_or("*/*"), &mime) {
                        reply.reset();
                        reply.write_int32(DB_EX_FILE_NOT_FOUND);
                        reply.write_string16(&format!("Can't open {uri} as type {mime}"))?;
                        return Ok(true);
                    }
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
                write_pfd(reply, &fd)?;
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
        // A path operation or an agent operation also changes rows.
        self.flush_notifications();
        std::mem::take(&mut self.deliveries)
    }
}

fn storage_error(error: StorageError) -> ServiceError {
    if error.code == rustix::io::Errno::ACCESS.raw_os_error() {
        return ServiceError::android(crate::exception::EX_SECURITY, error.message);
    }
    if error.code == shared_storage::CONSTRAINT {
        return ServiceError::android(DB_EX_SQLITE_CONSTRAINT, error.message);
    }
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

fn uri_parcelable(uri: &str) -> crate::value::Parcelable {
    crate::value::Parcelable::ordered(
        "android.net.Uri",
        vec![Value::Int(1), Value::Str8(Some(uri.to_string()))],
    )
}

fn write_uri_payload(parcel: &mut Parcel, uri: &str) -> Result<()> {
    parcelable::write_payload(parcel, &uri_parcelable(uri))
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

pub fn shell_query_media(
    shared: &Arc<Mutex<SharedStorage>>,
    uri: &str,
    projection: Option<&[String]>,
    selection: Option<&str>,
) -> Result<CursorResult> {
    let (collection, id) = parse_uri(uri)?;
    let columns = projection_columns(projection)?;
    let options = QueryOptions {
        selection: selection.map(str::to_string),
        ..QueryOptions::default()
    };
    let caller = StorageCaller::shell();
    let rows = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .query_rows(&caller, collection, id, &options)
        .map_err(storage_error)?;
    let width = columns.len();
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let mut cells = Vec::with_capacity(width);
        for column in &columns {
            cells.push(row_field(row, column));
        }
        out.push(cells);
    }
    Ok(CursorResult::new(columns, out))
}

pub fn shell_update_media(
    shared: &Arc<Mutex<SharedStorage>>,
    uri: &str,
    values: &Values,
    selection: Option<&str>,
) -> Result<usize> {
    let (collection, id) = parse_uri(uri)?;
    let options = QueryOptions {
        selection: selection.map(str::to_string),
        ..QueryOptions::default()
    };
    let caller = StorageCaller::shell();
    shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .update_rows(&caller, collection, id, &options, values)
        .map_err(storage_error)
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
        if !COLUMNS.contains(&column) {
            return Err(ServiceError::android(
                crate::exception::EX_ILLEGAL_ARGUMENT,
                format!("Invalid column {column}"),
            ));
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
    let text = |key: &str| bundle.get(key).and_then(Value::as_str).map(str::to_string);
    let mut sort = text("android:query-arg-sql-sort-order");
    if let (None, Some(Value::StringArray(Some(columns)))) =
        (&sort, bundle.get("android:query-arg-sort-columns"))
    {
        let direction = match bundle
            .get("android:query-arg-sort-direction")
            .and_then(Value::as_int)
        {
            Some(1) => " DESC",
            _ => "",
        };
        let columns: Vec<String> = columns
            .iter()
            .flatten()
            .map(|column| format!("{column}{direction}"))
            .collect();
        sort = Some(columns.join(", "));
    }
    let limit = bundle
        .get("android:query-arg-sql-limit")
        .or_else(|| bundle.get("android:query-arg-limit"))
        .and_then(value_as_i64);
    let offset = bundle
        .get("android:query-arg-offset")
        .and_then(value_as_i64);
    Ok(QueryOptions {
        selection,
        selection_args,
        group_by: text("android:query-arg-sql-group-by"),
        having: text("android:query-arg-sql-having"),
        sort,
        limit,
        offset,
        match_trashed: match bundle
            .get("android:query-arg-match-trashed")
            .and_then(Value::as_int)
        {
            Some(1) => MatchTrashed::Include,
            Some(3) => MatchTrashed::Only,
            _ => MatchTrashed::Exclude,
        },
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

fn row_field(row: &Row, column: &str) -> Field {
    match row.column(column) {
        SqlValue::Null => Field::Null,
        SqlValue::Integer(value) => Field::Long(value),
        SqlValue::Real(value) => Field::Double(value),
        SqlValue::Text(value) => Field::text(value),
        SqlValue::Blob(value) => Field::Blob(value),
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
    use acos_parcel::BinderId;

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
    #[test]
    fn a_change_reaches_an_observer_as_a_typed_array_of_uris() {
        let shared = Arc::new(Mutex::new(SharedStorage::default()));
        let permissions = Arc::new(Mutex::new(PermissionStore::default()));
        let mut provider = MediaProviderService::new(Arc::clone(&shared), permissions);
        let uris = ["content://media/external/file/7", "content://media/external/downloads/7"];
        {
            let mut shared = shared.lock().unwrap();
            assert!(shared.observe("content://media/external", true, BinderId(5)));
            shared.queue_change(shared_storage::MediaChange {
                uris: uris.map(String::from).to_vec(),
                flags: shared_storage::NOTIFY_UPDATE,
            });
        }
        let mut sent = provider.drain_raw_deliveries();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].target, BinderId(5));
        let data = &mut sent[0].data;
        data.set_data_position(0);
        data.enforce_interface("android.database.IContentObserver").unwrap();
        assert_eq!(data.read_int32().unwrap(), 0);
        assert_eq!(data.read_int32().unwrap(), 2);
        for uri in uris {
            assert_eq!(data.read_int32().unwrap(), 1, "the element is present");
            assert_eq!(read_uri(data, "onChangeEtc").unwrap(), uri);
        }
        assert_eq!(data.read_int32().unwrap(), shared_storage::NOTIFY_UPDATE | 1);
        assert_eq!(data.read_int32().unwrap(), 0);
        assert_eq!(data.remaining(), 0);
    }
}
