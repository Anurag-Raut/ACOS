//! The row index of the shared volume and the small query layer of MediaStore.
//!
//! One SQLite database beside the volume holds one row per file. The path rules
//! of [`super::paths`] and the `content://media` provider read and write this
//! same table.

use std::collections::{BTreeMap, HashMap};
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

const EACCES: i32 = rustix::io::Errno::ACCESS.raw_os_error();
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

/// The SQL parts of a MediaStore query, as the app wrote them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryOptions {
    /// SQL selection without the collection filter.
    pub selection: Option<String>,
    /// Selection arguments.
    pub selection_args: Vec<String>,
    /// `GROUP BY` expression.
    pub group_by: Option<String>,
    /// `HAVING` expression.
    pub having: Option<String>,
    /// `ORDER BY` expression.
    pub sort: Option<String>,
    /// Maximum rows, `None` for no limit.
    pub limit: Option<i64>,
    /// Row offset.
    pub offset: Option<i64>,
}

/// Every column of `MediaStore` for files. ACOS does not extract media metadata,
/// so a column that only the content of a file can answer is `NULL`, as for a
/// file that the scanner has not read yet.
pub const COLUMNS: [&str; 95] = [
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
    "bucket_id",
    "bucket_display_name",
    "is_download",
    "is_trashed",
    "is_favorite",
    "is_drm",
    "is_music",
    "is_podcast",
    "is_ringtone",
    "is_alarm",
    "is_notification",
    "is_audiobook",
    "is_recording",
    "_user_id",
    "datetaken",
    "date_expires",
    "width",
    "height",
    "resolution",
    "group_id",
    "document_id",
    "instance_id",
    "original_document_id",
    "orientation",
    "generation_added",
    "generation_modified",
    "xmp",
    "cd_track_number",
    "album",
    "artist",
    "composer",
    "genre",
    "year",
    "duration",
    "num_tracks",
    "writer",
    "album_artist",
    "disc_number",
    "compilation",
    "bitrate",
    "capture_framerate",
    "storage_id",
    "format",
    "parent",
    "_modifier",
    "_transcode_status",
    "_video_codec_type",
    "redacted_uri_id",
    "_special_format",
    "picasa_id",
    "isprivate",
    "latitude",
    "longitude",
    "mini_thumb_magic",
    "description",
    "exposure_time",
    "f_number",
    "iso",
    "scene_capture_type",
    "title_key",
    "bookmark",
    "artist_id",
    "artist_key",
    "album_id",
    "album_key",
    "track",
    "genre_id",
    "genre_key",
    "title_resource_uri",
    "tags",
    "category",
    "language",
    "color_standard",
    "color_transfer",
    "color_range",
    "name",
    "_count",
    "number_of_albums",
    "number_of_tracks",
    "numsongs",
    "minyear",
    "maxyear",
];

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

/// `String.hashCode`, which `MediaProvider` uses for a bucket id.
fn java_hash(text: &str) -> i32 {
    text.encode_utf16()
        .fold(0i32, |hash, unit| hash.wrapping_mul(31).wrapping_add(i32::from(unit)))
}

impl Row {
    /// The value of a [`COLUMNS`] entry. The `is_*` columns follow
    /// `AbstractMediaProvider.computeAudioTypeValuesFromData`: the directory
    /// decides, and audio in no special directory is music.
    #[must_use]
    pub fn column(&self, column: &str) -> SqlValue {
        let top = self.rel.split('/').next().unwrap_or("");
        let audio_in = |directory: &str| {
            if self.media_type != TYPE_AUDIO {
                return SqlValue::Null;
            }
            SqlValue::Integer(i64::from(top.eq_ignore_ascii_case(directory)))
        };
        let parent = self.rel.rsplit_once('/').map(|(parent, _)| parent);
        match column {
            "_id" => SqlValue::Integer(self.id),
            "_data" => SqlValue::Text(data_path(&self.rel)),
            "_display_name" => SqlValue::Text(self.display_name.clone()),
            "_size" => SqlValue::Integer(self.size),
            "mime_type" => SqlValue::Text(self.mime_type.clone()),
            "media_type" => SqlValue::Integer(self.media_type),
            "relative_path" => SqlValue::Text(self.relative_path.clone()),
            "owner_package_name" => {
                self.owner.clone().map_or(SqlValue::Null, SqlValue::Text)
            }
            "date_added" => SqlValue::Integer(self.date_added),
            "date_modified" => SqlValue::Integer(self.date_modified),
            "is_pending" => SqlValue::Integer(i64::from(self.pending)),
            "title" => SqlValue::Text(
                self.display_name
                    .rsplit_once('.')
                    .map_or(self.display_name.as_str(), |(stem, _)| stem)
                    .to_string(),
            ),
            "volume_name" => SqlValue::Text("external_primary".into()),
            "bucket_id" => {
                let path = parent.map_or_else(|| GUEST_ROOT.to_string(), data_path);
                SqlValue::Integer(i64::from(java_hash(&path.to_lowercase())))
            }
            "bucket_display_name" => {
                let name = parent.map_or("0", |parent| parent.rsplit('/').next().unwrap_or(""));
                SqlValue::Text(name.to_string())
            }
            "is_download" => SqlValue::Integer(i64::from(is_download(&self.rel))),
            "is_music" => {
                let special = [
                    "Ringtones",
                    "Notifications",
                    "Alarms",
                    "Podcasts",
                    "Audiobooks",
                    "Recordings",
                ];
                if self.media_type != TYPE_AUDIO {
                    return SqlValue::Null;
                }
                let music = !special.iter().any(|name| top.eq_ignore_ascii_case(name));
                SqlValue::Integer(i64::from(music))
            }
            "is_podcast" => audio_in("Podcasts"),
            "is_ringtone" => audio_in("Ringtones"),
            "is_alarm" => audio_in("Alarms"),
            "is_notification" => audio_in("Notifications"),
            "is_audiobook" => audio_in("Audiobooks"),
            "is_recording" => audio_in("Recordings"),
            "is_trashed" | "is_favorite" | "is_drm" | "_user_id" => SqlValue::Integer(0),
            _ => SqlValue::Null,
        }
    }
}

fn is_download(rel: &str) -> bool {
    rel.get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case("download/"))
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
        "md" => Some("text/markdown"),
        "txt" | "log" => Some("text/plain"),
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
            if is_download(&row.rel) {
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
        // The Session Controller and the agent file commands use one index from two
        // processes. It dies with the Session, so it needs no `fsync`.
        for pragma in ["PRAGMA busy_timeout = 2000", "PRAGMA synchronous = OFF"] {
            database
                .query_all(pragma, &[], None)
                .map_err(|error| StorageError::new(error.code, error.message))?;
        }
        for statement in SCHEMA {
            database
                .execute(statement, &[], false)
                .map_err(|error| StorageError::new(error.code, error.message))?;
        }
        self.db = Some(database);
        Ok(())
    }

    /// The visibility facts of the rows directly in `rel`, keyed by relative
    /// path: `(owner, media_type, is_pending)`.
    ///
    /// A directory listing needs this for every file; querying the rows of the
    /// directory once avoids one SQLite query per directory entry.
    pub(super) fn visibility_rows(
        &mut self,
        rel: &str,
    ) -> Result<HashMap<String, (Option<String>, i64, bool)>, i32> {
        let parent = if rel.is_empty() {
            "/".to_string()
        } else {
            format!("{rel}/")
        };
        let sql = "SELECT rel, owner_package_name, media_type, is_pending \
            FROM files WHERE relative_path = ?1";
        let result = self
            .database()?
            .query_all(sql, &[SqlValue::Text(parent)], None)
            .map_err(|_| EIO)?;
        Ok(result
            .rows
            .iter()
            .map(|values| {
                let rel = values.first().map_or_else(String::new, text);
                let owner = values
                    .get(1)
                    .and_then(optional_text)
                    .filter(|name| !name.is_empty());
                let media_type = values.get(2).map_or(0, integer);
                let pending = values.get(3).map_or(0, integer) != 0;
                (rel, (owner, media_type, pending))
            })
            .collect())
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
                    _ if is_download(rel) => "downloads",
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
        self.volume()
            .map_err(|code| StorageError::new(code, "shared storage is not open"))?;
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
                Collection::Downloads => is_download(&row.rel),
                other => row.media_type == other.media_type(),
            };
            if !in_collection || id.is_some_and(|wanted| wanted != row.id) {
                return false;
            }
            let owner = row.owner.as_deref();
            (!row.pending || caller.owns(owner)) && caller.can_read(owner, row.media_type)
        });
        if options == &QueryOptions::default() {
            return Ok(rows);
        }
        select(rows, options)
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

    /// The rows that a change reaches: only the ones the caller may write. An
    /// item URI of another app's file is a `SecurityException`.
    fn writable_rows(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        id: Option<i64>,
        options: &QueryOptions,
    ) -> StorageResult<Vec<Row>> {
        let mut rows = self.query_rows(caller, collection, id, options)?;
        let found = rows.len();
        rows.retain(|row| caller.can_write(row.owner.as_deref()));
        if let (Some(id), true) = (id, rows.len() < found) {
            return Err(StorageError::new(
                EACCES,
                format!(
                    "{} has no access to content://media/external/{}/media/{id}",
                    caller.package,
                    collection.segment()
                ),
            ));
        }
        Ok(rows)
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
        let rows = self.writable_rows(caller, collection, id, options)?;
        let mut changed = 0;
        for row in rows {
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
                            return Err(StorageError::invalid("Invalid display name"));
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
        let rows = self.writable_rows(caller, collection, id, options)?;
        let mut deleted = 0;
        for row in rows {
            self.notify_row(&row.rel, NOTIFY_DELETE);
            let _ = self.remove_file(&row.rel);
            self.drop_row_at(&row.rel)
                .map_err(|code| StorageError::new(code, "cannot delete row"))?;
            deleted += 1;
        }
        Ok(deleted)
    }

    /// `MediaStore.scanFile`: index a file that the caller may see, and refresh
    /// the row of a known file. `None` for a missing or hidden file.
    pub fn scan_file(&mut self, caller: &StorageCaller, rel: &str) -> StorageResult<Option<Row>> {
        let fail = |code| StorageError::new(code, "cannot scan the file");
        self.volume().map_err(fail)?;
        let rel = &self.stored_name(rel).map_err(fail)?;
        if self.file_facts(rel).is_none() {
            return Ok(None);
        }
        if self.row_at(rel).map_err(fail)?.is_none() {
            // An unknown file has no owner, so only a caller that sees every file
            // may learn that it exists.
            if !caller.bypass(false) {
                return Ok(None);
            }
            let mime = mime_of_name(rel).unwrap_or(MIME_UNKNOWN);
            self.add_file_row(rel, mime, None).map_err(fail)?;
            self.notify_row(rel, NOTIFY_INSERT);
        } else {
            self.refresh_row(rel);
        }
        Ok(self.row_at(rel).map_err(fail)?.filter(|row| {
            caller.can_read(row.owner.as_deref(), row.media_type)
        }))
    }

    /// Bring the index in step after the agent changed `rel` in the volume: scan
    /// a file that is there, and drop the rows of one that is gone.
    pub fn note_change(&mut self, rel: &str) -> StorageResult<()> {
        if self.scan_file(&StorageCaller::shell(), rel)?.is_some() {
            return Ok(());
        }
        let fail = |code| StorageError::new(code, "cannot update the index");
        for row in self.rows_below(rel).map_err(fail)? {
            self.notify_row(&row.rel, NOTIFY_DELETE);
            self.drop_row_at(&row.rel).map_err(fail)?;
        }
        self.drop_row_at(rel).map_err(fail)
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
        let mime = values
            .get("mime_type")
            .cloned()
            .or_else(|| mime_of_name(&name).map(str::to_string))
            .unwrap_or_else(|| MIME_UNKNOWN.into());
        // `FileUtils.splitFileName`: a name whose extension does not say the MIME
        // type gets the extension of the MIME type.
        let name = match extension_of_mime(&mime) {
            Some(extension) if mime_of_name(&name) != Some(mime.as_str()) => {
                format!("{name}.{extension}")
            }
            _ => name,
        };
        let media_type = media_type_of(&mime);
        let fits = match collection {
            Collection::Images => media_type == TYPE_IMAGE,
            Collection::Audio => media_type == TYPE_AUDIO,
            Collection::Video => media_type == TYPE_VIDEO,
            Collection::Downloads | Collection::Files => true,
        };
        if !fits {
            return Err(StorageError::invalid(format!(
                "MIME type {mime} cannot be inserted into content://media/external/{}/media; \
                 expected MIME type under {}/*",
                collection.segment(),
                collection.segment().trim_end_matches('s')
            )));
        }
        let allowed: &[&str] = match (collection, media_type) {
            (Collection::Downloads, _) => &["Download"],
            (_, TYPE_IMAGE) => &["DCIM", "Pictures"],
            (_, TYPE_VIDEO) => &["DCIM", "Movies", "Pictures"],
            (_, TYPE_AUDIO) => &[
                "Alarms",
                "Audiobooks",
                "Music",
                "Notifications",
                "Podcasts",
                "Recordings",
                "Ringtones",
            ],
            _ => &["Download", "Documents"],
        };
        let top = relative.split('/').next().unwrap_or("");
        let in_shared = collection == Collection::Files
            && ["Download", "Documents"].iter().any(|name| name.eq_ignore_ascii_case(top));
        if !caller.bypass(true)
            && !in_shared
            && !allowed.iter().any(|name| name.eq_ignore_ascii_case(top))
        {
            return Err(StorageError::invalid(format!(
                "Primary directory {top} not allowed for \
                 content://media/external/{}/media; allowed directories are [{}]",
                collection.segment(),
                allowed.join(", ")
            )));
        }
        self.unique_path(relative, &name)
    }

    /// `FileUtils.buildUniqueFile`: `name.ext`, then `name (1).ext` and so on.
    fn unique_path(&mut self, relative: &str, name: &str) -> StorageResult<String> {
        self.volume()
            .map_err(|code| StorageError::new(code, "shared storage is not open"))?;
        let (stem, extension) = name
            .rsplit_once('.')
            .map_or((name, String::new()), |(stem, ext)| (stem, format!(".{ext}")));
        for number in 0..32 {
            let rel = if number == 0 {
                format!("{relative}/{name}")
            } else {
                format!("{relative}/{stem} ({number}){extension}")
            };
            let taken = self.file_facts(&rel).is_some()
                || self.row_at(&rel).map_err(|code| StorageError::new(code, "index"))?.is_some();
            if !taken {
                return Ok(rel);
            }
        }
        Err(StorageError::new(
            INVALID,
            format!("Failed to build unique file: {relative}/{name}"),
        ))
    }
}

/// The preferred extension of a MIME type whose file names the scanner checks.
fn extension_of_mime(mime: &str) -> Option<&'static str> {
    [
        "jpg", "png", "gif", "webp", "bmp", "heic", "dng", "mp4", "3gp", "mkv", "webm", "avi",
        "mov", "mp3", "m4a", "aac", "wav", "ogg", "flac", "opus", "amr", "mid", "m3u", "srt",
        "vtt", "txt", "md", "html", "xml", "json", "pdf", "zip", "apk",
    ]
    .into_iter()
    .find(|extension| mime_of_name(&format!("x.{extension}")) == Some(mime))
}

/// Run the SQL of the app on a database that holds only the rows it may see.
/// The app writes free SQL, so the real index must not be in reach.
fn select(rows: Vec<Row>, options: &QueryOptions) -> StorageResult<Vec<Row>> {
    let sql_error = |error: acos_sqlite::EngineError| StorageError::invalid(error.message);
    let view = Database::open(":memory:", false, true).map_err(sql_error)?;
    let columns = COLUMNS.map(|column| format!("\"{column}\"")).join(", ");
    view.execute(&format!("CREATE TABLE files ({columns})"), &[], false)
        .map_err(sql_error)?;
    let insert = format!(
        "INSERT INTO files VALUES ({})",
        vec!["?"; COLUMNS.len()].join(", ")
    );
    for row in &rows {
        view.execute(&insert, &COLUMNS.map(|column| row.column(column)), false)
            .map_err(sql_error)?;
    }
    let part = |keyword: &str, text: &Option<String>| match text.as_deref().map(str::trim) {
        Some(text) if !text.is_empty() => format!(" {keyword} {text}"),
        _ => String::new(),
    };
    let mut sql = String::from("SELECT _id FROM files");
    if let Some(selection) = options.selection.as_deref().filter(|text| !text.trim().is_empty()) {
        sql.push_str(&format!(" WHERE ({selection})"));
    }
    sql.push_str(&part("GROUP BY", &options.group_by));
    sql.push_str(&part("HAVING", &options.having));
    sql.push_str(&part("ORDER BY", &options.sort));
    if options.limit.is_some() || options.offset.is_some() {
        sql.push_str(&format!(
            " LIMIT {} OFFSET {}",
            options.limit.unwrap_or(-1),
            options.offset.unwrap_or(0)
        ));
    }
    let binds: Vec<SqlValue> = options
        .selection_args
        .iter()
        .map(|arg| SqlValue::Text(arg.clone()))
        .collect();
    let ids = view.query_all(&sql, &binds, None).map_err(sql_error)?;
    let mut rows: BTreeMap<i64, Row> = rows.into_iter().map(|row| (row.id, row)).collect();
    Ok(ids
        .rows
        .iter()
        .filter_map(|id| rows.remove(&id.first().map_or(0, integer)))
        .collect())
}

fn parse_bool(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}
