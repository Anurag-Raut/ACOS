//! Host-backed `com.android.externalstorage.documents` provider for selected
//! shared-storage directory trees.
//!
//! The provider serves `DocumentsProvider` URIs only inside directories that
//! the user selected with `ACTION_OPEN_DOCUMENT_TREE` and that
//! [`crate::picker_provider::PickerRegistry::register_tree`] recorded. Every
//! query, open, create, rename, delete and child check enforces the selected
//! tree root before touching the shared volume.

use std::sync::{Arc, Mutex};

use raydo_aidl::MethodInfo;
use raydo_parcel::{Parcel, ParcelFd};
use rustix::fs::OFlags;

use crate::cursor::{uri_string, CursorResult, Field, QueryRequest};
use crate::error::{Result, ServiceError};
use crate::exception::{write_no_exception, EX_UNSUPPORTED_OPERATION};
use crate::host::{CallResult, PendingDelivery, ServiceObject};
use crate::parcelable;
use crate::picker_provider::{
    percent_encode_segment, PickerRegistry, CONTENT_PROVIDER_DESCRIPTOR, EXTERNAL_STORAGE_AUTHORITY,
};
use crate::shared_storage::{mime_of_name, split_file_name, PathStat, SharedStorage, StorageCaller};
use crate::value::{Bundle, Value};

/// Provider package reported in `ProviderInfo`.
pub const EXTERNAL_STORAGE_PACKAGE: &str = "com.android.externalstorage";
/// Provider class reported in `ProviderInfo`.
pub const EXTERNAL_STORAGE_CLASS: &str =
    "com.android.externalstorage.ExternalStorageProvider";
/// Provider process reported in `ProviderInfo`.
pub const EXTERNAL_STORAGE_PROCESS: &str = "android.process.media";

const MIME_TYPE_DIR: &str = "vnd.android.document/directory";
const MIME_TYPE_ROOT: &str = "vnd.android.document/root";
const DEFAULT_MIME: &str = "application/octet-stream";

const DOC_FLAG_SUPPORTS_WRITE: i64 = 0x2;
const DOC_FLAG_SUPPORTS_DELETE: i64 = 0x4;
const DOC_FLAG_DIR_SUPPORTS_CREATE: i64 = 0x8;
const DOC_FLAG_SUPPORTS_RENAME: i64 = 0x40;

const ROOT_FLAG_SUPPORTS_CREATE: i64 = 0x1;
const ROOT_FLAG_LOCAL_ONLY: i64 = 0x2;
const ROOT_FLAG_SUPPORTS_IS_CHILD: i64 = 0x10;

const ROOT_ID: &str = "primary";
const ROOT_TITLE: &str = "Internal storage";

const ASSET_UNKNOWN_LENGTH: i64 = -1;
const DB_EX_FILE_NOT_FOUND: i32 = 1;
const ENOENT: i32 = rustix::io::Errno::NOENT.raw_os_error();

const EXTRA_URI: &str = "uri";
const EXTRA_TARGET_URI: &str = "android.content.extra.TARGET_URI";
const EXTRA_RESULT: &str = "result";
const COLUMN_MIME_TYPE: &str = "mime_type";
const COLUMN_DISPLAY_NAME: &str = "_display_name";

const METHOD_CREATE_DOCUMENT: &str = "android:createDocument";
const METHOD_RENAME_DOCUMENT: &str = "android:renameDocument";
const METHOD_DELETE_DOCUMENT: &str = "android:deleteDocument";
const METHOD_IS_CHILD_DOCUMENT: &str = "android:isChildDocument";
const METHOD_FIND_DOCUMENT_PATH: &str = "android:findDocumentPath";

mod tx {
    pub const GET_TYPE: u32 = 2;
    pub const OPEN_FILE: u32 = 14;
    pub const OPEN_ASSET_FILE: u32 = 15;
    pub const CALL: u32 = 21;
    pub const GET_STREAM_TYPES: u32 = 22;
    pub const OPEN_TYPED_ASSET_FILE: u32 = 23;
    pub const CREATE_CANCELLATION_SIGNAL: u32 = 24;
    pub const GET_TYPE_ASYNC: u32 = 29;
    pub const GET_TYPE_ANONYMOUS_ASYNC: u32 = 32;
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DocumentUri {
    tree: Option<String>,
    doc_id: String,
    children: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProviderUri {
    Roots,
    RootItem(String),
    Document(DocumentUri),
}

/// In-process `IContentProvider` for `com.android.externalstorage.documents`.
pub struct ExternalStorageProviderService {
    shared: Arc<Mutex<SharedStorage>>,
    picker: Arc<Mutex<PickerRegistry>>,
    raw_deliveries: Vec<PendingDelivery>,
}

impl ExternalStorageProviderService {
    /// Build the provider over the session's shared storage and picker trees.
    #[must_use]
    pub fn new(shared: Arc<Mutex<SharedStorage>>, picker: Arc<Mutex<PickerRegistry>>) -> Self {
        Self {
            shared,
            picker,
            raw_deliveries: Vec::new(),
        }
    }

    fn enforce_document(&self, document: &DocumentUri) -> Result<String> {
        let rel = doc_rel(&document.doc_id)?;
        let picker = self
            .picker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let allowed = match &document.tree {
            Some(tree) => {
                doc_rel(tree)?;
                picker.has_tree(tree) && picker.tree_contains(tree, &document.doc_id)
            }
            None => picker.any_tree_contains(&document.doc_id),
        };
        if !allowed {
            return Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!(
                    "URI document {} is not inside a selected document tree",
                    document.doc_id
                ),
            ));
        }
        Ok(rel)
    }

    fn write_pfd(reply: &mut Parcel, fd: &ParcelFd) -> Result<()> {
        reply.write_int32(0);
        reply.write_file_descriptor(fd.as_fd())?;
        Ok(())
    }

    fn write_afd(reply: &mut Parcel, fd: &ParcelFd) -> Result<()> {
        Self::write_pfd(reply, fd)?;
        reply.write_int64(0);
        reply.write_int64(ASSET_UNKNOWN_LENGTH);
        reply.write_int32(0);
        Ok(())
    }

    fn queue_get_type_async(&mut self, callback: raydo_parcel::BinderId, mime: Option<&str>) {
        let mut bundle_parcel = Parcel::new();
        if bundle_parcel
            .write_interface_token(crate::a11y_bind::REMOTE_CALLBACK)
            .is_err()
        {
            return;
        }
        bundle_parcel.write_int32(1);
        let mut bundle = Bundle::new();
        if let Some(mime) = mime {
            bundle.put("result", Value::Str(Some(mime.to_string())));
        }
        if parcelable::write_bundle(&mut bundle_parcel, Some(&bundle)).is_err() {
            return;
        }
        self.raw_deliveries.push(PendingDelivery {
            target: callback,
            interface: crate::a11y_bind::REMOTE_CALLBACK.to_string(),
            code: 1,
            method: "sendResult".to_string(),
            data: bundle_parcel,
        });
    }

    fn query(&self, uri: &str, projection: Option<&[String]>) -> Result<CursorResult> {
        match parse_uri(uri)? {
            ProviderUri::Roots => Ok(self.query_roots(projection)),
            ProviderUri::RootItem(root_id) => Ok(self.query_root(&root_id, projection)),
            ProviderUri::Document(document) => {
                let rel = self.enforce_document(&document)?;
                if document.children {
                    self.query_children(&rel, projection)
                } else {
                    self.query_document(&document.doc_id, &rel, projection)
                }
            }
        }
    }

    fn query_roots(&self, projection: Option<&[String]>) -> CursorResult {
        let columns = root_columns(projection);
        let row = self.root_row(&columns);
        CursorResult {
            name: "externalstorage-roots".to_string(),
            start_pos: 0,
            columns,
            rows: vec![row],
            wants_all_on_move_calls: false,
        }
    }

    fn query_root(&self, root_id: &str, projection: Option<&[String]>) -> CursorResult {
        let columns = root_columns(projection);
        let rows = if root_id == ROOT_ID {
            vec![self.root_row(&columns)]
        } else {
            Vec::new()
        };
        CursorResult {
            name: "externalstorage-root".to_string(),
            start_pos: 0,
            columns,
            rows,
            wants_all_on_move_calls: false,
        }
    }

    fn root_row(&self, columns: &[String]) -> Vec<Field> {
        columns
            .iter()
            .map(|column| match column.as_str() {
                "root_id" => Field::Text(ROOT_ID.to_string()),
                "flags" => Field::Long(
                    ROOT_FLAG_SUPPORTS_CREATE | ROOT_FLAG_LOCAL_ONLY | ROOT_FLAG_SUPPORTS_IS_CHILD,
                ),
                "title" => Field::Text(ROOT_TITLE.to_string()),
                "document_id" => Field::Text("primary:".to_string()),
                "available_bytes" => Field::Long(-1),
                _ => Field::Null,
            })
            .collect()
    }

    fn query_document(
        &self,
        doc_id: &str,
        rel: &str,
        projection: Option<&[String]>,
    ) -> Result<CursorResult> {
        let columns = document_columns(projection);
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let caller = StorageCaller::shell();
        let stat = match shared.stat(&caller, rel) {
            Ok(stat) => stat,
            Err(code) if code == ENOENT => {
                return Ok(CursorResult {
                    name: "externalstorage-document".to_string(),
                    start_pos: 0,
                    columns,
                    rows: Vec::new(),
                    wants_all_on_move_calls: false,
                });
            }
            Err(code) => {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_STATE,
                    format!("stat {rel:?} failed: {}", std::io::Error::from_raw_os_error(code)),
                ));
            }
        };
        let row = document_row(&columns, doc_id, rel, &stat);
        Ok(CursorResult {
            name: "externalstorage-document".to_string(),
            start_pos: 0,
            columns,
            rows: vec![row],
            wants_all_on_move_calls: false,
        })
    }

    fn query_children(
        &self,
        rel: &str,
        projection: Option<&[String]>,
    ) -> Result<CursorResult> {
        let columns = document_columns(projection);
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let caller = StorageCaller::shell();
        let parent_stat = match shared.stat(&caller, rel) {
            Ok(stat) => stat,
            Err(code) if code == ENOENT => {
                return Ok(CursorResult {
                    name: "externalstorage-children".to_string(),
                    start_pos: 0,
                    columns,
                    rows: Vec::new(),
                    wants_all_on_move_calls: false,
                });
            }
            Err(code) => {
                return Err(ServiceError::android(
                    crate::exception::EX_ILLEGAL_STATE,
                    format!("stat {rel:?} failed: {}", std::io::Error::from_raw_os_error(code)),
                ));
            }
        };
        if !parent_stat.is_dir {
            return Ok(CursorResult {
                name: "externalstorage-children".to_string(),
                start_pos: 0,
                columns,
                rows: Vec::new(),
                wants_all_on_move_calls: false,
            });
        }
        let entries = shared.list(&caller, rel).map_err(|code| {
            ServiceError::android(
                crate::exception::EX_ILLEGAL_STATE,
                format!("list {rel:?} failed: {}", std::io::Error::from_raw_os_error(code)),
            )
        })?;
        let mut rows = Vec::new();
        for (name, _is_dir, _ino) in entries {
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let Ok(stat) = shared.stat(&caller, &child_rel) else {
                continue;
            };
            let child_doc_id = format!("primary:{child_rel}");
            rows.push(document_row(&columns, &child_doc_id, &child_rel, &stat));
        }
        Ok(CursorResult {
            name: "externalstorage-children".to_string(),
            start_pos: 0,
            columns,
            rows,
            wants_all_on_move_calls: false,
        })
    }

    fn get_type(&self, uri: &str) -> Result<Option<String>> {
        match parse_uri(uri)? {
            ProviderUri::Roots | ProviderUri::RootItem(_) => Ok(Some(MIME_TYPE_ROOT.to_string())),
            ProviderUri::Document(document) => {
                let rel = self.enforce_document(&document)?;
                let mut shared = self
                    .shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let caller = StorageCaller::shell();
                let Ok(stat) = shared.stat(&caller, &rel) else {
                    return Ok(None);
                };
                Ok(Some(document_mime(&document.doc_id, &rel, &stat)))
            }
        }
    }

    fn get_stream_types(&self, uri: &str, mime_filter: &str) -> Result<Vec<String>> {
        let Some(mime) = self.get_type(uri)? else {
            return Ok(Vec::new());
        };
        if mime_matches(mime_filter, &mime) {
            Ok(vec![mime])
        } else {
            Ok(Vec::new())
        }
    }

    fn open_document(&self, uri: &str, mode: &str) -> Result<ParcelFd> {
        let ProviderUri::Document(document) = parse_uri(uri)? else {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("URI {uri:?} is not a document"),
            });
        };
        let rel = self.enforce_document(&document)?;
        if rel.is_empty() {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: "cannot open the storage root as a file".into(),
            });
        }
        let flags = flags_for_mode(mode)?;
        let caller = StorageCaller::shell();
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stat = shared.stat(&caller, &rel).map_err(|code| ServiceError::BadRequest {
            interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
            method: "openFile".into(),
            detail: format!("{}: {rel}", std::io::Error::from_raw_os_error(code)),
        })?;
        if stat.is_dir {
            return Err(ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("{rel:?} is a directory"),
            });
        }
        let opened = shared
            .open(&caller, &rel, flags.bits() as i32)
            .map_err(|code| ServiceError::BadRequest {
                interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
                method: "openFile".into(),
                detail: format!("{}: {rel}", std::io::Error::from_raw_os_error(code)),
            })?;
        Ok(ParcelFd::from_owned(opened.fd))
    }

    fn create_document(&self, extras: Option<&Bundle>) -> Result<String> {
        let uri = extras
            .and_then(|bundle| bundle_uri(bundle, EXTRA_URI))
            .ok_or_else(|| bad_call("createDocument", "missing parent uri"))?;
        let ProviderUri::Document(parent) = parse_uri(&uri)? else {
            return Err(bad_call("createDocument", "parent uri is not a document"));
        };
        let parent_rel = self.enforce_document(&parent)?;
        let mime = extras
            .and_then(|bundle| bundle_string(bundle, COLUMN_MIME_TYPE))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| DEFAULT_MIME.to_string());
        let display_name = extras
            .and_then(|bundle| bundle_string(bundle, COLUMN_DISPLAY_NAME))
            .unwrap_or_else(|| "(invalid)".to_string());
        let caller = StorageCaller::shell();
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let parent_stat = shared
            .stat(&caller, &parent_rel)
            .map_err(|code| bad_call("createDocument", &format!("parent: {}", std::io::Error::from_raw_os_error(code))))?;
        if !parent_stat.is_dir {
            return Err(bad_call("createDocument", "parent is not a directory"));
        }
        let name = valid_fat_name(&display_name);
        let (stem, extension) = if mime == MIME_TYPE_DIR {
            (name, String::new())
        } else {
            split_file_name(&mime, &name)
        };
        let child_rel = unique_named_child(&mut shared, &parent_rel, &stem, &extension)?;
        if mime == MIME_TYPE_DIR {
            shared.mkdir(&caller, &child_rel).map_err(|code| {
                bad_call(
                    "createDocument",
                    &format!("mkdir {child_rel}: {}", std::io::Error::from_raw_os_error(code)),
                )
            })?;
        } else {
            let opened = shared
                .open(
                    &caller,
                    &child_rel,
                    (OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL).bits() as i32,
                )
                .map_err(|code| {
                    bad_call(
                        "createDocument",
                        &format!("create {child_rel}: {}", std::io::Error::from_raw_os_error(code)),
                    )
                })?;
            drop(opened);
        }
        let new_id = format!("primary:{child_rel}");
        Ok(match &parent.tree {
            Some(tree) => tree_document_uri(tree, &new_id),
            None => document_uri(&new_id),
        })
    }

    fn delete_document(&self, extras: Option<&Bundle>) -> Result<()> {
        let uri = extras
            .and_then(|bundle| bundle_uri(bundle, EXTRA_URI))
            .ok_or_else(|| bad_call("deleteDocument", "missing document uri"))?;
        let ProviderUri::Document(document) = parse_uri(&uri)? else {
            return Err(bad_call("deleteDocument", "uri is not a document"));
        };
        let rel = self.enforce_document(&document)?;
        if rel.is_empty() {
            return Err(bad_call("deleteDocument", "cannot delete the storage root"));
        }
        let caller = StorageCaller::shell();
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stat = shared.stat(&caller, &rel).map_err(|code| {
            bad_call(
                "deleteDocument",
                &format!("{}: {rel}", std::io::Error::from_raw_os_error(code)),
            )
        })?;
        if stat.is_dir {
            remove_directory(&mut shared, &caller, &rel)?;
        } else {
            shared.unlink(&caller, &rel).map_err(|code| {
                bad_call(
                    "deleteDocument",
                    &format!("unlink {rel}: {}", std::io::Error::from_raw_os_error(code)),
                )
            })?;
        }
        Ok(())
    }

    fn rename_document(&self, extras: Option<&Bundle>) -> Result<String> {
        let uri = extras
            .and_then(|bundle| bundle_uri(bundle, EXTRA_URI))
            .ok_or_else(|| bad_call("renameDocument", "missing document uri"))?;
        let ProviderUri::Document(document) = parse_uri(&uri)? else {
            return Err(bad_call("renameDocument", "uri is not a document"));
        };
        let rel = self.enforce_document(&document)?;
        if rel.is_empty() {
            return Err(bad_call("renameDocument", "cannot rename the storage root"));
        }
        let display_name = extras
            .and_then(|bundle| bundle_string(bundle, COLUMN_DISPLAY_NAME))
            .ok_or_else(|| bad_call("renameDocument", "missing display name"))?;
        let caller = StorageCaller::shell();
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        shared.stat(&caller, &rel).map_err(|code| {
            bad_call(
                "renameDocument",
                &format!("{}: {rel}", std::io::Error::from_raw_os_error(code)),
            )
        })?;
        let (parent, current_name) = rel
            .rsplit_once('/')
            .map_or(("", rel.as_str()), |(parent, name)| (parent, name));
        let sanitized = valid_fat_name(&display_name);
        let target_rel = if sanitized == current_name {
            rel.clone()
        } else {
            let (stem, extension) = split_name(&sanitized);
            unique_named_child(&mut shared, parent, stem, extension)?
        };
        if target_rel != rel {
            shared.rename(&caller, &rel, &target_rel).map_err(|code| {
                bad_call(
                    "renameDocument",
                    &format!(
                        "rename {rel} to {target_rel}: {}",
                        std::io::Error::from_raw_os_error(code)
                    ),
                )
            })?;
        }
        let new_id = format!("primary:{target_rel}");
        Ok(match &document.tree {
            Some(tree) => tree_document_uri(tree, &new_id),
            None => document_uri(&new_id),
        })
    }

    fn call_provider(
        &self,
        authority: &str,
        method: &str,
        _arg: Option<&str>,
        extras: Option<&Bundle>,
    ) -> Result<Bundle> {
        if authority != EXTERNAL_STORAGE_AUTHORITY {
            return Err(bad_call(method, &format!("unexpected authority {authority}")));
        }
        match method {
            METHOD_CREATE_DOCUMENT => {
                let uri = self.create_document(extras)?;
                let mut bundle = Bundle::new();
                bundle.put(EXTRA_URI, Value::Parcelable(uri_parcelable(&uri)));
                Ok(bundle)
            }
            METHOD_DELETE_DOCUMENT => {
                self.delete_document(extras)?;
                Ok(Bundle::new())
            }
            METHOD_RENAME_DOCUMENT => {
                let uri = self.rename_document(extras)?;
                let mut bundle = Bundle::new();
                bundle.put(EXTRA_URI, Value::Parcelable(uri_parcelable(&uri)));
                Ok(bundle)
            }
            METHOD_IS_CHILD_DOCUMENT => {
                let parent_uri = extras
                    .and_then(|bundle| bundle_uri(bundle, EXTRA_URI))
                    .ok_or_else(|| bad_call("isChildDocument", "missing parent uri"))?;
                let child_uri = extras
                    .and_then(|bundle| bundle_uri(bundle, EXTRA_TARGET_URI))
                    .ok_or_else(|| bad_call("isChildDocument", "missing child uri"))?;
                let ProviderUri::Document(parent) = parse_uri(&parent_uri)? else {
                    return Err(bad_call("isChildDocument", "parent uri is not a document"));
                };
                let ProviderUri::Document(child) = parse_uri(&child_uri)? else {
                    return Err(bad_call("isChildDocument", "child uri is not a document"));
                };
                let parent_rel = self.enforce_document(&parent)?;
                let child_rel = self.enforce_document(&child)?;
                let result = is_child(&parent_rel, &child_rel);
                let mut bundle = Bundle::new();
                bundle.put(EXTRA_RESULT, Value::Bool(result));
                Ok(bundle)
            }
            METHOD_FIND_DOCUMENT_PATH => Err(ServiceError::android(
                EX_UNSUPPORTED_OPERATION,
                "findDocumentPath not supported",
            )),
            other => Err(bad_call(other, "unsupported provider call")),
        }
    }
}

impl ServiceObject for ExternalStorageProviderService {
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
        let cursor = self.query(&request.uri, request.projection.as_deref())?;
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
                reply.write_string16_opt(mime.as_deref())?;
                Ok(true)
            }
            tx::GET_TYPE_ASYNC => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "getTypeAsync")?;
                let callback = data.read_strong_binder()?;
                let mime = self.get_type(&uri).ok().flatten();
                if let Some(cb) = callback {
                    self.queue_get_type_async(cb, mime.as_deref());
                }
                Ok(true)
            }
            tx::GET_TYPE_ANONYMOUS_ASYNC => {
                let uri = read_uri(data, "getTypeAnonymousAsync")?;
                let callback = data.read_strong_binder()?;
                let mime = self.get_type(&uri).ok().flatten();
                if let Some(cb) = callback {
                    self.queue_get_type_async(cb, mime.as_deref());
                }
                Ok(true)
            }
            tx::GET_STREAM_TYPES => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "getStreamTypes")?;
                let filter = data.read_string16()?.unwrap_or_else(|| "*/*".to_string());
                let types = self.get_stream_types(&uri, &filter)?;
                reply.reset();
                write_no_exception(reply);
                reply.write_int32(i32::try_from(types.len()).unwrap_or(0));
                for item in &types {
                    reply.write_string16(item)?;
                }
                Ok(true)
            }
            tx::OPEN_FILE | tx::OPEN_ASSET_FILE | tx::OPEN_TYPED_ASSET_FILE => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let uri = read_uri(data, "openFile")?;
                let text = data.read_string16()?;
                let mode = if code == tx::OPEN_TYPED_ASSET_FILE {
                    let _options = parcelable::read_bundle(data)?;
                    let mime = self.get_type(&uri)?.unwrap_or_default();
                    if !mime_matches(text.as_deref().unwrap_or("*/*"), &mime) {
                        reply.reset();
                        reply.write_int32(DB_EX_FILE_NOT_FOUND);
                        reply.write_string16(&format!("Can't open {uri} as type {mime}"))?;
                        return Ok(true);
                    }
                    "r".to_string()
                } else {
                    text.unwrap_or_else(|| "r".to_string())
                };
                let _signal = data.read_strong_binder()?;
                let fd = match self.open_document(&uri, &mode) {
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
                if code == tx::OPEN_FILE {
                    Self::write_pfd(reply, &fd)?;
                } else {
                    Self::write_afd(reply, &fd)?;
                }
                Ok(true)
            }
            tx::CALL => {
                let _attr = parcelable::read_payload("android.content.AttributionSource", data)?;
                let authority = data.read_string16()?.unwrap_or_default();
                let method = data.read_string16()?.unwrap_or_default();
                let arg = data.read_string16()?;
                let extras = parcelable::read_bundle(data)?;
                let bundle =
                    self.call_provider(&authority, &method, arg.as_deref(), extras.as_ref())?;
                reply.reset();
                write_no_exception(reply);
                parcelable::write_bundle(reply, Some(&bundle))?;
                Ok(true)
            }
            tx::CREATE_CANCELLATION_SIGNAL => {
                reply.reset();
                write_no_exception(reply);
                reply.write_strong_binder_opt(None);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.raw_deliveries)
    }
}

fn bad_call(method: &str, detail: &str) -> ServiceError {
    ServiceError::BadRequest {
        interface: CONTENT_PROVIDER_DESCRIPTOR.into(),
        method: method.into(),
        detail: detail.to_string(),
    }
}

fn doc_rel(doc_id: &str) -> Result<String> {
    let Some(rel) = doc_id.strip_prefix("primary:") else {
        return Err(bad_call("documentId", &format!("unknown root in {doc_id:?}")));
    };
    if rel.contains('\0') || rel.contains('\\') {
        return Err(bad_call("documentId", &format!("invalid document id {doc_id:?}")));
    }
    if rel.starts_with('/') || rel.ends_with('/') {
        return Err(bad_call("documentId", &format!("invalid document id {doc_id:?}")));
    }
    if !rel.is_empty() {
        for part in rel.split('/') {
            if part.is_empty() || part == "." || part == ".." {
                return Err(bad_call("documentId", &format!("invalid document id {doc_id:?}")));
            }
        }
    }
    Ok(rel.to_string())
}

fn percent_decode_segment(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(bad_call("uri", "truncated percent escape"));
            }
            let high = hex_digit(bytes[index + 1])
                .ok_or_else(|| bad_call("uri", "invalid percent escape"))?;
            let low = hex_digit(bytes[index + 2])
                .ok_or_else(|| bad_call("uri", "invalid percent escape"))?;
            out.push((high << 4) | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| bad_call("uri", "percent escape is not UTF-8"))
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn parse_uri(uri: &str) -> Result<ProviderUri> {
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let rest = path
        .strip_prefix("content://")
        .ok_or_else(|| bad_call("uri", &format!("not a content URI: {uri:?}")))?;
    let Some((authority, path_part)) = rest.split_once('/') else {
        return Err(bad_call("uri", &format!("URI has no path: {uri:?}")));
    };
    if authority != EXTERNAL_STORAGE_AUTHORITY {
        return Err(bad_call(
            "uri",
            &format!("URI authority {authority:?} is not {EXTERNAL_STORAGE_AUTHORITY}"),
        ));
    }
    let mut segments = Vec::new();
    for raw in path_part.split('/') {
        if raw.is_empty() {
            return Err(bad_call("uri", &format!("empty path segment in {uri:?}")));
        }
        segments.push(percent_decode_segment(raw)?);
    }
    match segments.first().map(String::as_str) {
        Some("root") => match segments.len() {
            1 => Ok(ProviderUri::Roots),
            2 => Ok(ProviderUri::RootItem(segments[1].clone())),
            _ => Err(bad_call("uri", &format!("unsupported root URI {uri:?}"))),
        },
        Some("tree") => match segments.as_slice() {
            [_, tree] => Ok(ProviderUri::Document(DocumentUri {
                tree: Some(tree.clone()),
                doc_id: tree.clone(),
                children: false,
            })),
            [_, tree, document, doc_id] if document == "document" => {
                Ok(ProviderUri::Document(DocumentUri {
                    tree: Some(tree.clone()),
                    doc_id: doc_id.clone(),
                    children: false,
                }))
            }
            [_, tree, document, doc_id, children]
                if document == "document" && children == "children" =>
            {
                Ok(ProviderUri::Document(DocumentUri {
                    tree: Some(tree.clone()),
                    doc_id: doc_id.clone(),
                    children: true,
                }))
            }
            _ => Err(bad_call("uri", &format!("unsupported tree URI {uri:?}"))),
        },
        Some("document") => match segments.as_slice() {
            [_, doc_id] => Ok(ProviderUri::Document(DocumentUri {
                tree: None,
                doc_id: doc_id.clone(),
                children: false,
            })),
            [_, doc_id, children] if children == "children" => {
                Ok(ProviderUri::Document(DocumentUri {
                    tree: None,
                    doc_id: doc_id.clone(),
                    children: true,
                }))
            }
            _ => Err(bad_call("uri", &format!("unsupported document URI {uri:?}"))),
        },
        _ => Err(bad_call("uri", &format!("unsupported provider URI {uri:?}"))),
    }
}

fn document_uri(doc_id: &str) -> String {
    format!(
        "content://{EXTERNAL_STORAGE_AUTHORITY}/document/{}",
        percent_encode_segment(doc_id)
    )
}

fn tree_document_uri(tree_id: &str, doc_id: &str) -> String {
    format!(
        "content://{EXTERNAL_STORAGE_AUTHORITY}/tree/{}/document/{}",
        percent_encode_segment(tree_id),
        percent_encode_segment(doc_id)
    )
}

fn uri_parcelable(uri: &str) -> crate::value::Parcelable {
    crate::value::Parcelable::ordered(
        "android.net.Uri",
        vec![Value::Int(1), Value::Str8(Some(uri.to_string()))],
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

fn bundle_uri(bundle: &Bundle, key: &str) -> Option<String> {
    bundle
        .get(key)
        .and_then(Value::as_parcelable)
        .and_then(uri_string)
}

fn bundle_string(bundle: &Bundle, key: &str) -> Option<String> {
    bundle.get(key).and_then(Value::as_str).map(str::to_string)
}

fn root_columns(projection: Option<&[String]>) -> Vec<String> {
    match projection {
        Some(columns) if !columns.is_empty() => columns.to_vec(),
        _ => [
            "root_id",
            "flags",
            "icon",
            "title",
            "document_id",
            "available_bytes",
            "query_args",
        ]
        .iter()
        .map(ToString::to_string)
        .collect(),
    }
}

fn document_columns(projection: Option<&[String]>) -> Vec<String> {
    match projection {
        Some(columns) if !columns.is_empty() => columns.to_vec(),
        _ => [
            "document_id",
            "mime_type",
            "_display_name",
            "last_modified",
            "flags",
            "_size",
        ]
        .iter()
        .map(ToString::to_string)
        .collect(),
    }
}

fn document_mime(doc_id: &str, rel: &str, stat: &PathStat) -> String {
    if stat.is_dir {
        return MIME_TYPE_DIR.to_string();
    }
    mime_of_name(rel)
        .or_else(|| mime_of_name(doc_id))
        .map_or_else(|| DEFAULT_MIME.to_string(), str::to_string)
}

fn document_row(columns: &[String], doc_id: &str, rel: &str, stat: &PathStat) -> Vec<Field> {
    let mime = document_mime(doc_id, rel, stat);
    let flags = if stat.is_dir {
        DOC_FLAG_SUPPORTS_DELETE | DOC_FLAG_DIR_SUPPORTS_CREATE | DOC_FLAG_SUPPORTS_RENAME
    } else {
        DOC_FLAG_SUPPORTS_WRITE | DOC_FLAG_SUPPORTS_DELETE | DOC_FLAG_SUPPORTS_RENAME
    };
    let display_name = rel
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("0")
        .to_string();
    let last_modified = stat.mtime.0.saturating_mul(1000);
    let parent_id = rel
        .rsplit_once('/')
        .map(|(parent, _)| format!("primary:{parent}"))
        .or_else(|| (!rel.is_empty()).then(|| "primary:".to_string()));
    columns
        .iter()
        .map(|column| match column.as_str() {
            "document_id" => Field::Text(doc_id.to_string()),
            "mime_type" => Field::Text(mime.clone()),
            "_display_name" => Field::Text(display_name.clone()),
            "_size" => Field::Long(if stat.is_dir { 0 } else { stat.size }),
            "last_modified" => Field::Long(last_modified),
            "flags" => Field::Long(flags),
            "root_id" => Field::Text(ROOT_ID.to_string()),
            "container_id" => parent_id
                .as_ref()
                .map_or(Field::Null, |id| Field::Text(id.clone())),
            "is_pending" => Field::Long(0),
            _ => Field::Null,
        })
        .collect()
}

fn mime_matches(filter: &str, mime: &str) -> bool {
    filter == "*/*" || filter == mime || filter.eq_ignore_ascii_case(mime)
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

fn valid_fat_name(name: &str) -> String {
    if name.is_empty() || name == "." || name == ".." {
        return "(invalid)".to_string();
    }
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        let code = ch as u32;
        let valid = code > 0x1f
            && code != 0x7f
            && !matches!(ch, '"' | '*' | '/' | ':' | '<' | '>' | '?' | '\\' | '|');
        out.push(if valid { ch } else { '_' });
    }
    while out.len() > 255 {
        out.pop();
    }
    out
}

fn split_name(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index + 1..]),
        Some(_) => ("", &name[1..]),
        None => (name, ""),
    }
}

fn join_name(name: &str, ext: &str) -> String {
    if ext.is_empty() {
        name.to_string()
    } else {
        format!("{name}.{ext}")
    }
}

fn child_rel(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

fn path_exists(shared: &mut SharedStorage, caller: &StorageCaller, rel: &str) -> Result<bool> {
    match shared.stat(caller, rel) {
        Ok(_) => Ok(true),
        Err(code) if code == ENOENT => Ok(false),
        Err(code) => Err(bad_call(
            "createDocument",
            &format!("stat {rel}: {}", std::io::Error::from_raw_os_error(code)),
        )),
    }
}

fn unique_named_child(
    shared: &mut SharedStorage,
    parent: &str,
    name: &str,
    ext: &str,
) -> Result<String> {
    let caller = StorageCaller::shell();
    let first = child_rel(parent, &join_name(name, ext));
    if !path_exists(shared, &caller, &first)? {
        return Ok(first);
    }
    for n in 1..=32 {
        let candidate_name = format!("{name} ({n})");
        let candidate = child_rel(parent, &join_name(&candidate_name, ext));
        if !path_exists(shared, &caller, &candidate)? {
            return Ok(candidate);
        }
    }
    Err(bad_call(
        "createDocument",
        &format!("too many files named {name:?}"),
    ))
}

fn remove_directory(shared: &mut SharedStorage, caller: &StorageCaller, rel: &str) -> Result<()> {
    let entries = shared.list(caller, rel).map_err(|code| {
        bad_call(
            "deleteDocument",
            &format!("list {rel}: {}", std::io::Error::from_raw_os_error(code)),
        )
    })?;
    for (name, is_dir, _ino) in entries {
        let child = child_rel(rel, &name);
        if is_dir {
            remove_directory(shared, caller, &child)?;
        } else {
            shared.unlink(caller, &child).map_err(|code| {
                bad_call(
                    "deleteDocument",
                    &format!("unlink {child}: {}", std::io::Error::from_raw_os_error(code)),
                )
            })?;
        }
    }
    shared.rmdir(caller, rel).map_err(|code| {
        bad_call(
            "deleteDocument",
            &format!("rmdir {rel}: {}", std::io::Error::from_raw_os_error(code)),
        )
    })
}

fn is_child(parent_rel: &str, child_rel: &str) -> bool {
    parent_rel.is_empty()
        || child_rel == parent_rel
        || child_rel
            .strip_prefix(parent_rel)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_tree_and_document_uris() {
        let tree = parse_uri(
            "content://com.android.externalstorage.documents/tree/primary%3ARecordings",
        )
        .expect("tree uri");
        assert_eq!(
            tree,
            ProviderUri::Document(DocumentUri {
                tree: Some("primary:Recordings".into()),
                doc_id: "primary:Recordings".into(),
                children: false,
            })
        );
        let child = parse_uri(
            "content://com.android.externalstorage.documents/tree/primary%3ARecordings/document/primary%3ARecordings%2Fnote.txt/children",
        )
        .expect("children uri");
        assert_eq!(
            child,
            ProviderUri::Document(DocumentUri {
                tree: Some("primary:Recordings".into()),
                doc_id: "primary:Recordings/note.txt".into(),
                children: true,
            })
        );
    }

    #[test]
    fn rejects_traversal_doc_ids() {
        assert!(doc_rel("primary:../secret").is_err());
        assert!(doc_rel("secondary:Recordings").is_err());
        assert!(doc_rel("primary:Recordings\\secret").is_err());
        assert_eq!(doc_rel("primary:").expect("root rel"), "");
    }

    #[test]
    fn tree_registry_enforces_tree_roots() {
        let mut registry = PickerRegistry::new();
        let entry = registry
            .register_tree("Recordings")
            .expect("valid tree");
        assert!(registry.has_tree(&entry.doc_id));
        assert!(registry.tree_contains("primary:Recordings", "primary:Recordings"));
        assert!(registry.tree_contains(
            "primary:Recordings",
            "primary:Recordings/voice.m4a"
        ));
        assert!(!registry.tree_contains(
            "primary:Recordings",
            "primary:RecordingsOther/voice.m4a"
        ));
        assert!(!registry.any_tree_contains("primary:Download/voice.m4a"));
        let root = registry.register_tree("").expect("root tree");
        assert_eq!(root.doc_id, "primary:");
        assert!(registry.any_tree_contains("primary:Download/voice.m4a"));
    }
}
