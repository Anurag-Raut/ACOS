//! The row index of the shared volume and the small query layer of MediaStore.
//!
//! One SQLite database beside the volume holds one row per file. The path rules
//! of [`super::paths`] and the `content://media` provider read and write this
//! same table.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use acos_sqlite::{Database, SqlValue};

use super::paths;
use super::{MediaChange, SharedStorage, StorageCaller, GUEST_ROOT, NOTIFY_DELETE, NOTIFY_INSERT, NOTIFY_UPDATE};

/// `MediaStore.Files.FileColumns.MEDIA_TYPE_IMAGE`.
pub const TYPE_IMAGE: i64 = 1;
/// `MediaStore.Files.FileColumns.MEDIA_TYPE_AUDIO`.
pub const TYPE_AUDIO: i64 = 2;
/// `MediaStore.Files.FileColumns.MEDIA_TYPE_VIDEO`.
pub const TYPE_VIDEO: i64 = 3;
/// `MediaStore.Files.FileColumns.MEDIA_TYPE_PLAYLIST`.
pub const TYPE_PLAYLIST: i64 = 4;
/// `MediaStore.Files.FileColumns.MEDIA_TYPE_SUBTITLE`.
pub const TYPE_SUBTITLE: i64 = 5;
/// `MediaStore.MIME_TYPE_UNKNOWN`.
pub const MIME_UNKNOWN: &str = "application/octet-stream";

const EIO: i32 = rustix::io::Errno::IO.raw_os_error();
const INVALID: i32 = 22;

/// Columns to insert or update.
pub type Values = BTreeMap<String, String>;

/// One MediaStore collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collection {
    /// `images`.
    Images,
    /// `audio`.
    Audio,
    /// `video`.
    Video,
    /// `file`.
    Files,
    /// `downloads`.
    Downloads,
}

impl Collection {
    /// Parse the collection segment of a `content://media` URI.
    #[must_use]
    pub fn from_segment(segment: &str) -> Option<Self> {
        match segment {
            "images" => Some(Self::Images),
            "audio" => Some(Self::Audio),
            "video" => Some(Self::Video),
            "file" | "files" => Some(Self::Files),
            "downloads" => Some(Self::Downloads),
            _ => None,
        }
    }

    /// The URI segment of the collection.
    #[must_use]
    pub fn segment(self) -> &'static str {
        match self {
            Self::Images => "images",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Files => "file",
            Self::Downloads => "downloads",
        }
    }

    /// The media type of rows in this collection, or `0` for a mixed collection.
    #[must_use]
    pub fn media_type(self) -> i64 {
        match self {
            Self::Images => TYPE_IMAGE,
            Self::Audio => TYPE_AUDIO,
            Self::Video => TYPE_VIDEO,
            Self::Files | Self::Downloads => 0,
        }
    }
}

/// One sort key of a query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    /// The column name.
    pub column: String,
    /// Whether the order is descending.
    pub descending: bool,
}

/// The query arguments of a MediaStore query.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryOptions {
    /// SQL selection without the collection filter.
    pub selection: Option<String>,
    /// Selection arguments.
    pub selection_args: Vec<String>,
    /// Order by columns.
    pub order: Vec<Order>,
    /// Maximum rows, `None` for no limit.
    pub limit: Option<i64>,
    /// Row offset.
    pub offset: Option<i64>,
    /// Include pending rows of other apps.
    pub include_pending: bool,
}

/// An error of the shared-storage state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError {
    /// An Android or SQLite error code.
    pub code: i32,
    /// The error message.
    pub message: String,
}

impl StorageError {
    /// Build an error.
    #[must_use]
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// An invalid argument or unsupported column.
    #[must_use]
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(INVALID, message)
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for StorageError {}

/// A result of the shared-storage state.
pub type StorageResult<T> = Result<T, StorageError>;

/// One file of the volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// `_id`.
    pub id: i64,
    /// Path relative to the volume root.
    pub rel: String,
    /// `owner_package_name`.
    pub owner: Option<String>,
    /// `media_type`.
    pub media_type: i64,
    /// `mime_type`.
    pub mime_type: String,
    /// `_display_name`.
    pub display_name: String,
    /// `relative_path`, with a trailing slash.
    pub relative_path: String,
    /// `date_added`, seconds.
    pub date_added: i64,
    /// `date_modified`, seconds.
    pub date_modified: i64,
    /// `_size`.
    pub size: i64,
    /// `is_pending`.
    pub pending: bool,
}

const ROW_COLUMNS: &str = "_id, rel, owner_package_name, media_type, mime_type, \
    _display_name, relative_path, date_added, date_modified, _size, is_pending";

const SCHEMA: [&str; 2] = [
    "CREATE TABLE IF NOT EXISTS files (\
        _id INTEGER PRIMARY KEY AUTOINCREMENT, \
        rel TEXT NOT NULL UNIQUE, \
        owner_package_name TEXT, \
        media_type INTEGER NOT NULL DEFAULT 0, \
        mime_type TEXT NOT NULL, \
        _display_name TEXT NOT NULL, \
        relative_path TEXT NOT NULL DEFAULT '', \
        _data TEXT NOT NULL, \
        date_added INTEGER NOT NULL DEFAULT 0, \
        date_modified INTEGER NOT NULL DEFAULT 0, \
        _size INTEGER NOT NULL DEFAULT 0, \
        is_pending INTEGER NOT NULL DEFAULT 0)",
    "CREATE INDEX IF NOT EXISTS files_media_type ON files(media_type)",
];

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn text(value: &SqlValue) -> String {
    match value {
        SqlValue::Null => String::new(),
        SqlValue::Integer(value) => value.to_string(),
        SqlValue::Real(value) => value.to_string(),
        SqlValue::Text(value) => value.clone(),
        SqlValue::Blob(value) => String::from_utf8_lossy(value).into_owned(),
    }
}

fn integer(value: &SqlValue) -> i64 {
    match value {
        SqlValue::Integer(value) => *value,
        SqlValue::Real(value) => *value as i64,
        SqlValue::Text(value) => value.trim().parse().unwrap_or(0),
        SqlValue::Null | SqlValue::Blob(_) => 0,
    }
}

fn optional_text(value: &SqlValue) -> Option<String> {
    match value {
        SqlValue::Null => None,
        other => Some(text(other)),
    }
}

fn row_from(values: &[SqlValue]) -> Row {
    Row {
        id: values.first().map_or(0, integer),
        rel: values.get(1).map_or_else(String::new, text),
        owner: values.get(2).and_then(optional_text).filter(|name| !name.is_empty()),
        media_type: values.get(3).map_or(0, integer),
        mime_type: values.get(4).map_or_else(|| MIME_UNKNOWN.into(), text),
        display_name: values.get(5).map_or_else(String::new, text),
        relative_path: values.get(6).map_or_else(String::new, text),
        date_added: values.get(7).map_or(0, integer),
        date_modified: values.get(8).map_or(0, integer),
        size: values.get(9).map_or(0, integer),
        pending: values.get(10).map_or(0, integer) != 0,
    }
}

fn display_name(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).to_string()
}

fn relative_path(rel: &str) -> String {
    match rel.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => format!("{parent}/"),
        _ => "/".into(),
    }
}

fn data_path(rel: &str) -> String {
    format!("{GUEST_ROOT}/{rel}")
}

/// `MediaStore.getMediaTypeForMimeType`.
#[must_use]
pub fn media_type_of(mime: &str) -> i64 {
    let mime = mime.to_ascii_lowercase();
    if mime.starts_with("image/") {
        TYPE_IMAGE
    } else if mime.starts_with("audio/") {
        if matches!(
            mime.as_str(),
            "audio/mpegurl" | "audio/x-mpegurl" | "audio/x-scpls"
        ) {
            TYPE_PLAYLIST
        } else {
            TYPE_AUDIO
        }
    } else if mime.starts_with("video/") {
        TYPE_VIDEO
    } else if matches!(
        mime.as_str(),
        "application/vnd.apple.mpegurl"
            | "application/x-mpegurl"
            | "application/vnd.ms-asf"
            | "application/octet-stream.m3u"
    ) {
        TYPE_PLAYLIST
    } else if matches!(
        mime.as_str(),
        "application/x-subrip"
            | "application/smil+xml"
            | "text/vtt"
            | "text/x-ssa"
            | "text/x-ass"
            | "application/ttml+xml"
    ) {
        TYPE_SUBTITLE
    } else {
        0
    }
}

/// MIME type from the file name extension.
#[must_use]
pub fn mime_of_name(rel: &str) -> Option<&'static str> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let (_, extension) = name.rsplit_once('.')?;
    let extension = extension.to_ascii_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" | "jpe" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "heic" | "heif" => Some("image/heif"),
        "dng" => Some("image/x-adobe-dng"),
        "mp4" | "m4v" => Some("video/mp4"),
        "3gp" | "3g2" => Some("video/3gpp"),
        "mkv" => Some("video/x-matroska"),
        "webm" => Some("video/webm"),
        "avi" => Some("video/avi"),
        "mov" => Some("video/quicktime"),
        "ts" => Some("video/mp2ts"),
        "mp3" => Some("audio/mpeg"),
        "m4a" => Some("audio/mp4"),
        "aac" => Some("audio/aac"),
        "wav" => Some("audio/x-wav"),
        "ogg" | "oga" => Some("audio/ogg"),
        "flac" => Some("audio/flac"),
        "opus" => Some("audio/opus"),
        "amr" => Some("audio/amr"),
        "mid" | "midi" => Some("audio/midi"),
        "m3u" | "m3u8" => Some("audio/x-mpegurl"),
        "pls" => Some("audio/x-scpls"),
        "srt" => Some("application/x-subrip"),
        "vtt" => Some("text/vtt"),
        "ssa" | "ass" => Some("text/x-ssa"),
        "txt" | "log" | "md" => Some("text/plain"),
        "html" | "htm" => Some("text/html"),
        "xml" => Some("text/xml"),
        "json" => Some("application/json"),
        "pdf" => Some("application/pdf"),
        "zip" => Some("application/zip"),
        "gz" => Some("application/gzip"),
        "apk" => Some("application/vnd.android.package-archive"),
        "bin" => Some("application/octet-stream"),
        _ => None,
    }
}

fn collection_for(row: &Row) -> &'static str {
    match row.media_type {
        TYPE_IMAGE => "images",
        TYPE_AUDIO => "audio",
        TYPE_VIDEO => "video",
        _ => {
            if row.rel.to_ascii_lowercase().starts_with("download/") {
                "downloads"
            } else {
                "file"
            }
        }
    }
}

impl SharedStorage {
    fn database(&self) -> Result<&Database, i32> {
        self.db.as_ref().ok_or(EIO)
    }

    fn volume_dir(&self) -> Result<std::path::PathBuf, i32> {
        self.dir.as_ref().map(|dir| dir.join("volume")).ok_or(EIO)
    }

    /// Open the index beside the volume and create its schema.
    pub(super) fn open_index(&mut self, dir: &Path) -> StorageResult<()> {
        if self.db.is_some() {
            return Ok(());
        }
        use std::os::unix::fs::DirBuilderExt;
        if !dir.exists() {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder
                .create(dir)
                .map_err(|error| StorageError::new(error.raw_os_error().unwrap_or(EIO), error.to_string()))?;
        }
        let path = dir.join("index.db");
        let path = path
            .to_str()
            .ok_or_else(|| StorageError::new(INVALID, "index path is not UTF-8"))?;
        let database = Database::open(path, false, true)
            .map_err(|error| StorageError::new(error.code, error.message))?;
        for statement in SCHEMA {
            database
                .execute(statement, &[], false)
                .map_err(|error| StorageError::new(error.code, error.message))?;
        }
        self.db = Some(database);
        Ok(())
    }

    /// Find the row of a relative path.
    pub(super) fn row_at(&mut self, rel: &str) -> Result<Option<Row>, i32> {
        let sql = format!("SELECT {ROW_COLUMNS} FROM files WHERE rel = ?1");
        let result = self
            .database()?
            .query_all(&sql, &[SqlValue::Text(rel.to_string())], Some(1))
            .map_err(|_| EIO)?;
        Ok(result.rows.first().map(|row| row_from(row)))
    }

    /// Add a row for a new file. The caller is its owner.
    pub(crate) fn add_file_row(
        &mut self,
        rel: &str,
        mime: &str,
        owner: Option<&str>,
    ) -> Result<i64, i32> {
        let now = now_seconds();
        let (size, modified) = self
            .file_facts(rel)
            .map_or((0, now), |(size, modified)| (size, modified));
        let mime = if mime.is_empty() { MIME_UNKNOWN } else { mime };
        let sql = "INSERT INTO files (rel, owner_package_name, media_type, mime_type, \
            _display_name, relative_path, _data, date_added, date_modified, _size, is_pending) \
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 0)";
        let id = self
            .database()?
            .execute_for_last_inserted_row_id(
                sql,
                &[
                    SqlValue::Text(rel.to_string()),
                    owner.map_or(SqlValue::Null, |owner| SqlValue::Text(owner.to_string())),
                    SqlValue::Integer(media_type_of(mime)),
                    SqlValue::Text(mime.to_string()),
                    SqlValue::Text(display_name(rel)),
                    SqlValue::Text(relative_path(rel)),
                    SqlValue::Text(data_path(rel)),
                    SqlValue::Integer(now),
                    SqlValue::Integer(modified),
                    SqlValue::Integer(size.max(0)),
                ],
            )
            .map_err(|_| EIO)?;
        Ok(id)
    }

    /// Remove the row of a relative path.
    pub(super) fn drop_row_at(&mut self, rel: &str) -> Result<(), i32> {
        self.database()?
            .execute(
                "DELETE FROM files WHERE rel = ?1",
                &[SqlValue::Text(rel.to_string())],
                false,
            )
            .map_err(|_| EIO)?;
        Ok(())
    }

    /// Every row below a directory, in path order.
    pub(super) fn rows_below(&mut self, rel: &str) -> Result<Vec<Row>, i32> {
        let prefix = format!("{rel}/");
        let sql = format!("SELECT {ROW_COLUMNS} FROM files ORDER BY rel");
        let result = self
            .database()?
            .query_all(&sql, &[], None)
            .map_err(|_| EIO)?;
        Ok(result
            .rows
            .iter()
            .map(|row| row_from(row))
            .filter(|row| row.rel.starts_with(&prefix))
            .collect())
    }

    /// Move the row of an id to a new relative path.
    pub(super) fn move_row(&mut self, id: i64, new_rel: &str) -> Result<(), i32> {
        let mime = mime_of_name(new_rel).unwrap_or(MIME_UNKNOWN);
        let sql = "UPDATE files SET rel = ?1, _display_name = ?2, relative_path = ?3, \
            _data = ?4, mime_type = ?5, media_type = ?6 WHERE _id = ?7";
        self.database()?
            .execute(
                sql,
                &[
                    SqlValue::Text(new_rel.to_string()),
                    SqlValue::Text(display_name(new_rel)),
                    SqlValue::Text(relative_path(new_rel)),
                    SqlValue::Text(data_path(new_rel)),
                    SqlValue::Text(mime.to_string()),
                    SqlValue::Integer(media_type_of(mime)),
                    SqlValue::Integer(id),
                ],
                false,
            )
            .map_err(|_| EIO)?;
        Ok(())
    }

    /// Set the owner of a row.
    pub(super) fn set_owner(&mut self, id: i64, package: &str) -> Result<(), i32> {
        self.database()?
            .execute(
                "UPDATE files SET owner_package_name = ?1 WHERE _id = ?2",
                &[
                    SqlValue::Text(package.to_string()),
                    SqlValue::Integer(id),
                ],
                false,
            )
            .map_err(|_| EIO)?;
        Ok(())
    }

    /// Refresh the size and modification time of a row after a write, and notify
    /// the observers of the change.
    pub fn refresh_row(&mut self, rel: &str) {
        self.refresh(rel);
        self.notify_row(rel, NOTIFY_UPDATE);
    }

    /// Refresh the size and modification time of a row from the file.
    pub(super) fn refresh(&mut self, rel: &str) {
        let volume = match self.volume_dir() {
            Ok(volume) => volume,
            Err(_) => return,
        };
        let metadata = match std::fs::metadata(volume.join(rel)) {
            Ok(metadata) => metadata,
            Err(_) => return,
        };
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(0))
            .unwrap_or_else(now_seconds);
        let size = i64::try_from(metadata.len()).unwrap_or(i64::MAX);
        let _ = self.database().and_then(|db| {
            db.execute(
                "UPDATE files SET _size = ?1, date_modified = ?2 WHERE rel = ?3",
                &[
                    SqlValue::Integer(size),
                    SqlValue::Integer(modified),
                    SqlValue::Text(rel.to_string()),
                ],
                false,
            )
            .map_err(|_| EIO)
        });
    }

    /// Queue the notifications for one row.
    pub(crate) fn notify_row(&mut self, rel: &str, flags: i32) {
        if self.observers.is_empty() {
            return;
        }
        let row = self.row_at(rel).ok().flatten();
        let (collection, id) = match &row {
            Some(row) => (collection_for(row), Some(row.id)),
            None => {
                let mime = mime_of_name(rel).unwrap_or(MIME_UNKNOWN);
                let collection = match media_type_of(mime) {
                    TYPE_IMAGE => "images",
                    TYPE_AUDIO => "audio",
                    TYPE_VIDEO => "video",
                    _ if rel.to_ascii_lowercase().starts_with("download/") => "downloads",
                    _ => "file",
                };
                (collection, None)
            }
        };
        let mut uris = vec![
            format!("content://media/external/{collection}/media"),
            format!("content://media/external/{collection}"),
        ];
        if let Some(id) = id {
            uris.push(format!("content://media/external/{collection}/media/{id}"));
        }
        uris.push(format!("content://media/external/file/{}", data_path(rel)));
        let flags = match flags {
            NOTIFY_INSERT | NOTIFY_UPDATE | NOTIFY_DELETE => flags,
            _ => NOTIFY_UPDATE,
        };
        self.queue_change(MediaChange { uris, flags });
    }

    /// Every row of the index.
    pub fn all_rows(&mut self) -> StorageResult<Vec<Row>> {
        let sql = format!("SELECT {ROW_COLUMNS} FROM files ORDER BY _id");
        let result = self
            .database()
            .map_err(|code| StorageError::new(code, "shared storage is not open"))?
            .query_all(&sql, &[], None)
            .map_err(|error| StorageError::new(error.code, error.message))?;
        Ok(result.rows.iter().map(|row| row_from(row)).collect())
    }

    /// Query rows of one collection with the MediaStore visibility rules.
    pub fn query_rows(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        id: Option<i64>,
        options: &QueryOptions,
    ) -> StorageResult<Vec<Row>> {
        if !self.written.is_empty() {
            let written: Vec<String> = self.written.iter().cloned().collect();
            for rel in written {
                self.refresh(&rel);
            }
        }
        let mut rows = self.all_rows()?;
        rows.retain(|row| {
            let in_collection = match collection {
                Collection::Files => true,
                Collection::Downloads => row.rel.to_ascii_lowercase().starts_with("download/"),
                other => row.media_type == other.media_type(),
            };
            if !in_collection || id.is_some_and(|wanted| wanted != row.id) {
                return false;
            }
            if row.pending && !caller.owns(row.owner.as_deref()) && !options.include_pending {
                return false;
            }
            if caller.all_files || caller.owns(row.owner.as_deref()) {
                return true;
            }
            let readable = if row.media_type == 0 {
                caller.read_external || caller.legacy
            } else {
                let type_read = match row.media_type {
                    TYPE_IMAGE => caller.images,
                    TYPE_AUDIO => caller.audio,
                    TYPE_VIDEO => caller.video,
                    _ => false,
                };
                if caller.target_sdk < 33 {
                    caller.read_external
                } else {
                    type_read
                }
            };
            readable || caller.bypass(false)
        });
        let selection = options
            .selection
            .as_deref()
            .map(str::trim)
            .filter(|selection| !selection.is_empty());
        if let Some(selection) = selection {
            let expression = selection_expression(selection, &options.selection_args)?;
            let test = SelectionTest::parse(&expression, &options.selection_args)?;
            rows.retain(|row| test.matches(row));
        }
        for order in options.order.iter().rev() {
            let mut failed = None;
            rows.sort_by(|left, right| match compare_order(left, right, &order.column) {
                Ok(ordering) => {
                    if order.descending {
                        ordering.reverse()
                    } else {
                        ordering
                    }
                }
                Err(error) => {
                    failed = Some(error);
                    std::cmp::Ordering::Equal
                }
            });
            if let Some(error) = failed {
                return Err(error);
            }
        }
        let offset = options.offset.unwrap_or(0).max(0) as usize;
        let limit = options.limit.unwrap_or(-1);
        let rows = rows.into_iter().skip(offset).take(if limit < 0 {
            usize::MAX
        } else {
            limit as usize
        });
        Ok(rows.collect())
    }

    /// Add a row from MediaStore insert values.
    pub fn insert_row(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        values: &Values,
    ) -> StorageResult<i64> {
        let rel = self.resolve_insert_path(caller, collection, values)?;
        let mime = values
            .get("mime_type")
            .cloned()
            .or_else(|| mime_of_name(&rel).map(str::to_string))
            .unwrap_or_else(|| MIME_UNKNOWN.into());
        let id = self
            .add_file_row(&rel, &mime, Some(&caller.package))
            .map_err(|code| StorageError::new(code, "cannot insert row"))?;
        if let Some(owner) = values.get("owner_package_name") {
            if caller.all_files {
                self.set_owner(id, owner)
                    .map_err(|code| StorageError::new(code, "cannot set owner"))?;
            }
        }
        if values.get("is_pending").is_some_and(|value| parse_bool(value)) {
            self.set_pending(id, true)?;
        }
        self.notify_row(&rel, NOTIFY_INSERT);
        Ok(id)
    }

    /// Update rows from MediaStore update values.
    pub fn update_rows(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        id: Option<i64>,
        options: &QueryOptions,
        values: &Values,
    ) -> StorageResult<usize> {
        let rows = self.query_rows(caller, collection, id, options)?;
        let mut changed = 0;
        for row in rows {
            if !caller.all_files && !caller.owns(row.owner.as_deref()) {
                return Err(StorageError::new(13, "Permission denial"));
            }
            if let Some(pending) = values.get("is_pending") {
                self.set_pending(row.id, parse_bool(pending))?;
            }
            if let Some(name) = values.get("_display_name").or_else(|| values.get("display_name")) {
                let parent = row.rel.rsplit_once('/').map_or("", |(parent, _)| parent);
                let new_rel = if parent.is_empty() {
                    name.clone()
                } else {
                    format!("{parent}/{name}")
                };
                if new_rel != row.rel {
                    if caller.target_sdk >= 29 && !caller.all_files && row.rel != new_rel {
                        let old_parent = relative_path(&row.rel);
                        let new_parent = relative_path(&new_rel);
                        if old_parent != new_parent {
                            return Err(StorageError::new(13, "Permission denial"));
                        }
                    }
                    let _ = self.move_file(&row.rel, &new_rel);
                    self.move_row(row.id, &new_rel)
                        .map_err(|code| StorageError::new(code, "cannot move row"))?;
                }
            }
            if let Some(rel) = values.get("relative_path") {
                let clean = rel.trim_matches('/');
                let name = values
                    .get("_display_name")
                    .cloned()
                    .unwrap_or_else(|| row.display_name.clone());
                let new_rel = if clean.is_empty() || clean == "." {
                    name
                } else {
                    format!("{clean}/{name}")
                };
                if new_rel != row.rel {
                    let _ = self.make_directories(clean);
                    self.move_file(&row.rel, &new_rel)
                        .map_err(|code| StorageError::new(code, "cannot move file"))?;
                    self.move_row(row.id, &new_rel)
                        .map_err(|code| StorageError::new(code, "cannot move row"))?;
                }
            }
            changed += 1;
        }
        Ok(changed)
    }

    /// Delete rows from MediaStore.
    pub fn delete_rows(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        id: Option<i64>,
        options: &QueryOptions,
    ) -> StorageResult<usize> {
        let rows = self.query_rows(caller, collection, id, options)?;
        let mut deleted = 0;
        for row in rows {
            if !caller.all_files && !caller.owns(row.owner.as_deref()) {
                return Err(StorageError::new(13, "Permission denial"));
            }
            self.notify_row(&row.rel, NOTIFY_DELETE);
            let _ = self.remove_file(&row.rel);
            self.drop_row_at(&row.rel)
                .map_err(|code| StorageError::new(code, "cannot delete row"))?;
            deleted += 1;
        }
        Ok(deleted)
    }

    fn set_pending(&mut self, id: i64, pending: bool) -> StorageResult<()> {
        self.database()
            .map_err(|code| StorageError::new(code, "shared storage is not open"))?
            .execute(
                "UPDATE files SET is_pending = ?1 WHERE _id = ?2",
                &[SqlValue::Integer(i64::from(pending)), SqlValue::Integer(id)],
                false,
            )
            .map_err(|error| StorageError::new(error.code, error.message))?;
        Ok(())
    }

    fn resolve_insert_path(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        values: &Values,
    ) -> StorageResult<String> {
        if values.contains_key("_data") {
            let data = values.get("_data").map_or("", String::as_str);
            if let Some(rel) = paths::relative(data) {
                if !rel.is_empty() {
                    return Ok(rel);
                }
            }
            return Err(StorageError::new(1, "Invalid file path"));
        }
        let name = values
            .get("_display_name")
            .or_else(|| values.get("display_name"))
            .cloned()
            .ok_or_else(|| StorageError::invalid("Missing display name"))?;
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return Err(StorageError::invalid("Invalid display name"));
        }
        let relative = values
            .get("relative_path")
            .cloned()
            .unwrap_or_else(|| match collection {
                Collection::Images => "Pictures/".into(),
                Collection::Audio => "Music/".into(),
                Collection::Video => "Movies/".into(),
                Collection::Downloads | Collection::Files => "Download/".into(),
            });
        let relative = relative.trim_matches('/');
        let rel = if relative.is_empty() {
            name
        } else {
            format!("{relative}/{name}")
        };
        let mime = values
            .get("mime_type")
            .cloned()
            .or_else(|| mime_of_name(&rel).map(str::to_string))
            .unwrap_or_else(|| MIME_UNKNOWN.into());
        let media_type = media_type_of(&mime);
        let fits = match collection {
            Collection::Images => media_type == TYPE_IMAGE,
            Collection::Audio => media_type == TYPE_AUDIO,
            Collection::Video => media_type == TYPE_VIDEO,
            Collection::Downloads | Collection::Files => true,
        };
        if !fits && !caller.all_files {
            return Err(StorageError::new(1, "MIME type does not match collection"));
        }
        if !caller.all_files && !caller.legacy {
            let top = rel.split('/').next().unwrap_or("");
            let allowed = match collection {
                Collection::Downloads | Collection::Files => {
                    top.eq_ignore_ascii_case("Download") || top.eq_ignore_ascii_case("Documents")
                }
                Collection::Images => {
                    top.eq_ignore_ascii_case("Pictures") || top.eq_ignore_ascii_case("DCIM")
                }
                Collection::Audio => top.eq_ignore_ascii_case("Music"),
                Collection::Video => {
                    top.eq_ignore_ascii_case("Movies") || top.eq_ignore_ascii_case("DCIM")
                }
            };
            if !allowed {
                return Err(StorageError::new(13, "Permission denial"));
            }
        }
        Ok(rel)
    }
}

fn parse_bool(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

fn compare_order(left: &Row, right: &Row, column: &str) -> StorageResult<std::cmp::Ordering> {
    let ordering = match column {
        "_id" => left.id.cmp(&right.id),
        "_display_name" => left.display_name.cmp(&right.display_name),
        "mime_type" => left.mime_type.cmp(&right.mime_type),
        "media_type" => left.media_type.cmp(&right.media_type),
        "relative_path" => left.relative_path.cmp(&right.relative_path),
        "_data" => left.rel.cmp(&right.rel),
        "date_added" => left.date_added.cmp(&right.date_added),
        "date_modified" => left.date_modified.cmp(&right.date_modified),
        "_size" => left.size.cmp(&right.size),
        "is_pending" => left.pending.cmp(&right.pending),
        "owner_package_name" => left.owner.cmp(&right.owner),
        other => {
            return Err(StorageError::invalid(format!(
                "Unsupported sort column: {other}"
            )))
        }
    };
    Ok(ordering)
}

fn selection_expression(selection: &str, args: &[String]) -> StorageResult<String> {
    let mut out = String::new();
    let mut chars = selection.chars().peekable();
    let mut index = 0usize;
    while let Some(character) = chars.next() {
        if character == '\'' {
            out.push(character);
            while let Some(inner) = chars.next() {
                out.push(inner);
                if inner == '\'' {
                    if chars.peek() == Some(&'\'') {
                        out.push(chars.next().unwrap_or('\''));
                    } else {
                        break;
                    }
                }
            }
            continue;
        }
        if character == '?' {
            if index >= args.len() {
                return Err(StorageError::invalid("Selection arguments do not match"));
            }
            let literal = format!("'{}'", args[index].replace('\'', "''"));
            out.push_str(&literal);
            index += 1;
            continue;
        }
        out.push(character);
    }
    Ok(out)
}

enum SelectionTest {
    True,
    Compare {
        column: String,
        operator: CompareOp,
        value: String,
    },
    And(Box<SelectionTest>, Box<SelectionTest>),
    Or(Box<SelectionTest>, Box<SelectionTest>),
    Not(Box<SelectionTest>),
    IsNull { column: String, negated: bool },
    In { column: String, values: Vec<String>, negated: bool },
    Like { column: String, pattern: String, negated: bool },
}

#[derive(Clone, Copy)]
enum CompareOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

impl SelectionTest {
    fn parse(input: &str, _args: &[String]) -> StorageResult<Self> {
        let mut parser = Parser {
            chars: input.chars().collect(),
            pos: 0,
        };
        let test = parser.parse_or()?;
        parser.skip_space();
        if parser.pos < parser.chars.len() {
            return Err(StorageError::invalid("Unsupported selection expression"));
        }
        Ok(test)
    }

    fn matches(&self, row: &Row) -> bool {
        match self {
            Self::True => true,
            Self::And(left, right) => left.matches(row) && right.matches(row),
            Self::Or(left, right) => left.matches(row) || right.matches(row),
            Self::Not(inner) => !inner.matches(row),
            Self::IsNull { column, negated } => {
                let Some(value) = column_value(row, column) else {
                    return *negated;
                };
                value.is_none() != *negated
            }
            Self::In {
                column,
                values,
                negated,
            } => {
                let Some(value) = column_value(row, column) else {
                    return false;
                };
                let found = values.iter().any(|candidate| {
                    value.as_deref() == Some(candidate.as_str())
                        || value
                            .as_deref()
                            .and_then(|text| text.parse::<i64>().ok())
                            .is_some_and(|number| candidate.parse::<i64>().ok() == Some(number))
                });
                found != *negated
            }
            Self::Like {
                column,
                pattern,
                negated,
            } => {
                let Some(Some(value)) = column_value(row, column) else {
                    return false;
                };
                let found = like_matches(&value.to_ascii_lowercase(), &pattern.to_ascii_lowercase());
                found != *negated
            }
            Self::Compare {
                column,
                operator,
                value,
            } => {
                let Some(Some(actual)) = column_value(row, column) else {
                    return false;
                };
                let ordering = match (actual.parse::<i64>(), value.parse::<i64>()) {
                    (Ok(left), Ok(right)) => left.cmp(&right),
                    _ => actual.cmp(value),
                };
                match operator {
                    CompareOp::Eq => ordering == std::cmp::Ordering::Equal,
                    CompareOp::NotEq => ordering != std::cmp::Ordering::Equal,
                    CompareOp::Lt => ordering == std::cmp::Ordering::Less,
                    CompareOp::LtEq => ordering != std::cmp::Ordering::Greater,
                    CompareOp::Gt => ordering == std::cmp::Ordering::Greater,
                    CompareOp::GtEq => ordering != std::cmp::Ordering::Less,
                }
            }
        }
    }
}

fn column_value(row: &Row, column: &str) -> Option<Option<String>> {
    let column = column.trim().trim_matches('`').trim_matches('"');
    let value = match column {
        "_id" => Some(row.id.to_string()),
        "rel" | "_data" => Some(data_path(&row.rel)),
        "owner_package_name" => row.owner.clone(),
        "media_type" => Some(row.media_type.to_string()),
        "mime_type" => Some(row.mime_type.clone()),
        "_display_name" | "display_name" => Some(row.display_name.clone()),
        "relative_path" => Some(row.relative_path.clone()),
        "date_added" => Some(row.date_added.to_string()),
        "date_modified" => Some(row.date_modified.to_string()),
        "_size" | "size" => Some(row.size.to_string()),
        "is_pending" => Some(i64::from(row.pending).to_string()),
        _ => return None,
    };
    Some(value)
}

fn like_matches(value: &str, pattern: &str) -> bool {
    let value: Vec<char> = value.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    let (mut v, mut p) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while v < value.len() {
        if p < pattern.len() && (pattern[p] == '_' || pattern[p] == value[v]) {
            v += 1;
            p += 1;
        } else if p < pattern.len() && pattern[p] == '%' {
            star = Some(p);
            p += 1;
            mark = v;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            mark += 1;
            v = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '%' {
        p += 1;
    }
    p == pattern.len()
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn skip_space(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_space();
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, text: &str) -> bool {
        self.skip_space();
        let lower: String = self.chars[self.pos..]
            .iter()
            .take(text.len())
            .collect::<String>()
            .to_ascii_lowercase();
        if lower == text.to_ascii_lowercase() {
            self.pos += text.chars().count();
            true
        } else {
            false
        }
    }

    fn parse_or(&mut self) -> StorageResult<SelectionTest> {
        let mut left = self.parse_and()?;
        while self.eat("OR") {
            let right = self.parse_and()?;
            left = SelectionTest::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> StorageResult<SelectionTest> {
        let mut left = self.parse_not()?;
        while self.eat("AND") {
            let right = self.parse_not()?;
            left = SelectionTest::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> StorageResult<SelectionTest> {
        if self.eat("NOT") {
            return Ok(SelectionTest::Not(Box::new(self.parse_not()?)));
        }
        if self.peek() == Some('(') {
            self.pos += 1;
            let inner = self.parse_or()?;
            if self.peek() != Some(')') {
                return Err(StorageError::invalid("Unclosed selection group"));
            }
            self.pos += 1;
            return Ok(inner);
        }
        self.parse_comparison()
    }

    fn parse_identifier(&mut self) -> StorageResult<String> {
        self.skip_space();
        let start = self.pos;
        while self.pos < self.chars.len() {
            let character = self.chars[self.pos];
            if character.is_alphanumeric() || character == '_' || character == '.' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if start == self.pos {
            return Err(StorageError::invalid("Expected a column name"));
        }
        let identifier: String = self.chars[start..self.pos].iter().collect();
        if !is_known_column(&identifier) {
            return Err(StorageError::invalid(format!(
                "Unsupported selection column: {identifier}"
            )));
        }
        Ok(identifier)
    }

    fn parse_literal(&mut self) -> StorageResult<String> {
        self.skip_space();
        let Some(first) = self.chars.get(self.pos).copied() else {
            return Err(StorageError::invalid("Expected a value"));
        };
        if first == '\'' {
            self.pos += 1;
            let mut out = String::new();
            while self.pos < self.chars.len() {
                let character = self.chars[self.pos];
                self.pos += 1;
                if character == '\'' {
                    if self.chars.get(self.pos) == Some(&'\'') {
                        out.push('\'');
                        self.pos += 1;
                    } else {
                        return Ok(out);
                    }
                } else {
                    out.push(character);
                }
            }
            return Err(StorageError::invalid("Unclosed string"));
        }
        let start = self.pos;
        while self.pos < self.chars.len() {
            let character = self.chars[self.pos];
            if character.is_alphanumeric() || character == '-' || character == '.' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if start == self.pos {
            return Err(StorageError::invalid("Expected a value"));
        }
        Ok(self.chars[start..self.pos].iter().collect())
    }

    fn parse_comparison(&mut self) -> StorageResult<SelectionTest> {
        self.skip_space();
        if self.chars.get(self.pos) == Some(&'1')
            && !self
                .chars
                .get(self.pos + 1)
                .is_some_and(|character| character.is_alphanumeric() || *character == '_')
        {
            self.pos += 1;
            return Ok(SelectionTest::True);
        }
        let column = self.parse_identifier()?;
        self.skip_space();
        if self.eat("IS") {
            let negated = self.eat("NOT");
            if !self.eat("NULL") {
                return Err(StorageError::invalid("Expected NULL"));
            }
            return Ok(SelectionTest::IsNull { column, negated });
        }
        let mut negated = false;
        if self.eat("NOT") {
            negated = true;
        }
        if self.eat("IN") {
            return self.parse_in(column, negated);
        }
        if self.eat("LIKE") {
            let pattern = self.parse_literal()?;
            return Ok(SelectionTest::Like {
                column,
                pattern,
                negated,
            });
        }
        if negated {
            return Err(StorageError::invalid("Expected IN or LIKE"));
        }
        let operator = if self.eat("!=") || self.eat("<>") {
            CompareOp::NotEq
        } else if self.eat(">=") {
            CompareOp::GtEq
        } else if self.eat("<=") {
            CompareOp::LtEq
        } else if self.eat("=") {
            CompareOp::Eq
        } else if self.eat(">") {
            CompareOp::Gt
        } else if self.eat("<") {
            CompareOp::Lt
        } else {
            return Err(StorageError::invalid("Unsupported selection operator"));
        };
        let value = self.parse_literal()?;
        Ok(SelectionTest::Compare {
            column,
            operator,
            value,
        })
    }

    fn parse_in(&mut self, column: String, negated: bool) -> StorageResult<SelectionTest> {
        if self.peek() != Some('(') {
            return Err(StorageError::invalid("Expected ("));
        }
        self.pos += 1;
        let mut values = Vec::new();
        loop {
            if self.peek() == Some(')') {
                self.pos += 1;
                break;
            }
            values.push(self.parse_literal()?);
            if self.peek() == Some(',') {
                self.pos += 1;
            }
        }
        Ok(SelectionTest::In {
            column,
            values,
            negated,
        })
    }
}

fn is_known_column(column: &str) -> bool {
    matches!(
        column,
        "_id"
            | "rel"
            | "_data"
            | "owner_package_name"
            | "media_type"
            | "mime_type"
            | "_display_name"
            | "display_name"
            | "relative_path"
            | "date_added"
            | "date_modified"
            | "_size"
            | "size"
            | "is_pending"
    )
}
