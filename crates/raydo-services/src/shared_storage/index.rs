//! The row index of the shared volume and the small query layer of MediaStore.
//!
//! One SQLite database beside the volume holds one row per file. The path rules
//! of [`super::paths`] and the `content://media` provider read and write this
//! same table.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use raydo_sqlite::{Database, SqlValue};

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
/// `SQLITE_CONSTRAINT`: `MediaProvider` lets the exception of SQLite reach the app.
pub(crate) const CONSTRAINT: i32 = 19;
/// `FileUtils.DEFAULT_DURATION_PENDING`, in seconds.
const PENDING_SECONDS: i64 = 7 * 24 * 60 * 60;
/// `FileUtils.DEFAULT_DURATION_TRASHED`, in seconds.
const TRASHED_SECONDS: i64 = 30 * 24 * 60 * 60;
/// `MediaProvider.sPlacementColumns` that an app may change.
const PLACEMENT_COLUMNS: [&str; 6] = [
    "relative_path",
    "_display_name",
    "display_name",
    "mime_type",
    "is_pending",
    "is_trashed",
];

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
    /// `QUERY_ARG_MATCH_TRASHED` of a collection query.
    pub match_trashed: MatchTrashed,
}

/// `MediaStore.MATCH_*` for trashed rows. An item URI always reaches its row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MatchTrashed {
    /// `MATCH_DEFAULT` and `MATCH_EXCLUDE`.
    #[default]
    Exclude,
    /// `MATCH_INCLUDE`.
    Include,
    /// `MATCH_ONLY`.
    Only,
}

/// Every column of `MediaStore` for files. Raydo does not extract media metadata,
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
    /// `duration` in milliseconds for media files when parsed.
    pub duration_ms: Option<i64>,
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
            "is_trashed" => SqlValue::Integer(i64::from(self.trashed())),
            "date_expires" => {
                expiring(&self.rel).map_or(SqlValue::Null, |file| SqlValue::Integer(file.expires))
            }
            "is_favorite" | "is_drm" | "_user_id" => SqlValue::Integer(0),
            "duration" => self.duration_ms.map_or(SqlValue::Null, SqlValue::Integer),
            _ => SqlValue::Null,
        }
    }
}

impl Row {
    /// `is_trashed`.
    #[must_use]
    pub fn trashed(&self) -> bool {
        is_trashed(&self.rel)
    }
}

/// The parts of the name of a pending or trashed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Expiring<'a> {
    trashed: bool,
    expires: i64,
    name: &'a str,
}

/// `FileUtils.PATTERN_EXPIRES_FILE`. MediaStore keeps a pending or trashed file as
/// `.pending-<seconds>-<name>` or `.trashed-<seconds>-<name>`, so it does not use
/// the name that the app sees.
fn expiring(rel: &str) -> Option<Expiring<'_>> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let (kind, rest) = name.strip_prefix('.')?.split_once('-')?;
    let (expires, name) = rest.split_once('-')?;
    let trashed = kind.eq_ignore_ascii_case("trashed");
    if !(trashed || kind.eq_ignore_ascii_case("pending"))
        || name.is_empty()
        || !expires.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(Expiring {
        trashed,
        expires: expires.parse().ok()?,
        name,
    })
}

pub(super) fn is_trashed(rel: &str) -> bool {
    expiring(rel).is_some_and(|file| file.trashed)
}

fn is_download(rel: &str) -> bool {
    rel.get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case("download/"))
}

const ROW_COLUMNS: &str = "_id, rel, owner_package_name, media_type, mime_type, \
    _display_name, relative_path, date_added, date_modified, _size, is_pending, duration";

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
        is_pending INTEGER NOT NULL DEFAULT 0, \
        duration INTEGER)",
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

fn optional_integer(value: &SqlValue) -> Option<i64> {
    match value {
        SqlValue::Integer(value) => Some(*value),
        _ => None,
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
        duration_ms: values.get(11).and_then(optional_integer),
    }
}

fn parse_mp4_duration_ms(path: &Path) -> Option<i64> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let flags = rustix::fs::OFlags::RDONLY
        | rustix::fs::OFlags::NOFOLLOW
        | rustix::fs::OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, rustix::fs::Mode::empty()).ok()?;
    let mut file = std::fs::File::from(fd);
    let file_len = file.metadata().ok()?.len();
    let mut boxes = 0u32;
    fn walk(
        file: &mut std::fs::File,
        start: u64,
        end: u64,
        depth: u8,
        boxes: &mut u32,
    ) -> Option<i64> {
        if depth > 4 {
            return None;
        }
        let mut pos = start;
        let mut header = [0u8; 8];
        while pos + 8 <= end {
            *boxes = boxes.saturating_add(1);
            if *boxes > 4096 {
                return None;
            }
            file.seek(SeekFrom::Start(pos)).ok()?;
            if file.read_exact(&mut header).is_err() {
                break;
            }
            let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
            let typ = &header[4..8];
            let (box_size, header_len) = match size32 {
                0 => (end - pos, 8u64),
                1 => {
                    let mut ext = [0u8; 8];
                    if pos + 16 > end || file.read_exact(&mut ext).is_err() {
                        break;
                    }
                    (u64::from_be_bytes(ext), 16u64)
                }
                n => (u64::from(n), 8u64),
            };
            if box_size < header_len || pos.saturating_add(box_size) > end {
                break;
            }
            let body_start = pos + header_len;
            let body_end = pos + box_size;
            if typ == b"moov" {
                if let Some(ms) = walk(file, body_start, body_end, depth + 1, boxes) {
                    return Some(ms);
                }
            } else if typ == b"mvhd" && body_end - body_start >= 20 {
                let mut version = [0u8; 1];
                file.seek(SeekFrom::Start(body_start)).ok()?;
                file.read_exact(&mut version).ok()?;
                if version[0] == 0 && body_end - body_start >= 20 {
                    let mut buf = [0u8; 8];
                    file.seek(SeekFrom::Start(body_start + 12)).ok()?;
                    file.read_exact(&mut buf).ok()?;
                    let timescale = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64;
                    let duration = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as u64;
                    if timescale > 0 {
                        return i64::try_from(duration.saturating_mul(1000) / timescale).ok();
                    }
                } else if version[0] == 1 && body_end - body_start >= 32 {
                    let mut buf = [0u8; 12];
                    file.seek(SeekFrom::Start(body_start + 20)).ok()?;
                    file.read_exact(&mut buf).ok()?;
                    let timescale = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as u64;
                    let duration = u64::from_be_bytes([
                        buf[4], buf[5], buf[6], buf[7], buf[8], buf[9], buf[10], buf[11],
                    ]);
                    if timescale > 0 {
                        return i64::try_from(duration.saturating_mul(1000) / timescale).ok();
                    }
                }
            }
            pos = body_end;
        }
        None
    }
    walk(&mut file, 0, file_len, 0, &mut boxes)
}

fn display_name(rel: &str) -> String {
    expiring(rel)
        .map_or_else(|| rel.rsplit('/').next().unwrap_or(rel), |file| file.name)
        .to_string()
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

/// `MediaProvider.acceptWithExpansion`: the URIs that name one row, on the primary
/// volume and on the `external` view of all volumes.
fn change_uris(id: i64, media_type: i64, download: bool) -> Vec<String> {
    let mut uris = Vec::new();
    for volume in ["external_primary", "external"] {
        let root = format!("content://media/{volume}");
        match media_type {
            TYPE_AUDIO => {
                uris.push(format!("{root}/audio/media/{id}"));
                for view in ["genres", "playlists", "artists", "albums"] {
                    uris.push(format!("{root}/audio/{view}"));
                }
            }
            TYPE_VIDEO => uris.push(format!("{root}/video/media/{id}")),
            TYPE_IMAGE => uris.push(format!("{root}/images/media/{id}")),
            TYPE_PLAYLIST => uris.push(format!("{root}/audio/playlists/{id}")),
            _ => {}
        }
        uris.push(format!("{root}/file/{id}"));
        if download {
            uris.push(format!("{root}/downloads/{id}"));
        }
    }
    uris
}

/// `FileUtils.trimFilename` for the 255 bytes of a file name.
fn trim_name(name: &str) -> String {
    if name.len() <= 255 {
        return name.to_string();
    }
    let mut chars: Vec<char> = name.chars().collect();
    while chars.iter().map(|c| c.len_utf8()).sum::<usize>() > 252 {
        chars.remove(chars.len() / 2);
    }
    let middle = chars.len() / 2;
    chars.splice(middle..middle, "...".chars());
    chars.into_iter().collect()
}

/// `FileUtils.sanitizeDisplayName` with `rewriteHiddenFileName`.
fn sanitize_name(name: &str) -> String {
    if name.is_empty() {
        return "(invalid)".into();
    }
    if name.starts_with('.') {
        return format!("_{name}");
    }
    let valid: String = name
        .chars()
        .map(|c| if c == '/' || !paths::is_fat_char(c) { '_' } else { c })
        .collect();
    trim_name(&valid)
}

/// `FileUtils.splitFileName`: a name whose extension does not say the MIME type
/// keeps it as a part of the name and gets the extension of the MIME type.
pub(crate) fn split_file_name(mime: &str, name: &str) -> (String, String) {
    let extension = extension_of_mime(mime);
    match name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
        Some((stem, own))
            if mime_of_name(name).unwrap_or(MIME_UNKNOWN).eq_ignore_ascii_case(mime)
                || extension.is_some_and(|extension| extension.eq_ignore_ascii_case(own)) =>
        {
            (stem.into(), own.into())
        }
        _ => (name.into(), extension.unwrap_or("").into()),
    }
}

fn join_path(directory: &str, stem: &str, extension: &str) -> String {
    let slash = if directory.is_empty() { "" } else { "/" };
    let dot = if extension.is_empty() { "" } else { "." };
    format!("{directory}{slash}{stem}{dot}{extension}")
}

/// `FileUtils.buildUniqueNameIterator`: `IMG_1001`, `IMG_20190102_030405~2` in a
/// `DCIM` directory, else `name (1)`.
fn candidate_names(directory: &str, stem: &str) -> Box<dyn Iterator<Item = String>> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    if directory.split('/').any(|name| name == "DCIM") {
        if let Some((prefix, number)) = stem.split_at_checked(4) {
            let strict = prefix
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
            if strict && number.len() == 4 && digits(number) {
                let prefix = prefix.to_string();
                let first = number.parse().unwrap_or(0);
                return Box::new((first..=9999).map(move |number: u32| format!("{prefix}{number:04}")));
            }
        }
        let (prefix, copy) = match stem.split_once('~') {
            Some((prefix, copy)) => (prefix, Some(copy)),
            None => (stem, None),
        };
        let parts: Vec<&str> = prefix.split('_').collect();
        if let (["IMG" | "MVIMG" | "VID", date, time], true) =
            (parts.as_slice(), copy.is_none_or(digits))
        {
            if date.len() == 8 && digits(date) && time.len() == 6 && digits(time) {
                let prefix = prefix.to_string();
                let first = copy.map_or(1, |copy| copy.parse().unwrap_or(100));
                return Box::new((first..=99).map(move |copy: u32| match copy {
                    1 => prefix.clone(),
                    _ => format!("{prefix}~{copy}"),
                }));
            }
        }
    }
    let stem = stem.to_string();
    Box::new((0..32).map(move |copy: u32| match copy {
        0 => stem.clone(),
        _ => format!("{stem} ({copy})"),
    }))
}

/// Where MediaStore puts a file: `MediaProvider.ensureFileColumns` before the name
/// is made unique.
struct Placement {
    directory: String,
    stem: String,
    extension: String,
}

/// The columns that decide a [`Placement`].
struct PlacementValues<'a> {
    relative_path: &'a str,
    name: &'a str,
    mime: &'a str,
    /// `(is_trashed, date_expires)` of a pending or trashed file.
    hidden: Option<(bool, i64)>,
    /// The path before the change. Its directory stays valid.
    current: Option<&'a str>,
}

impl SharedStorage {
    fn database(&self) -> Result<&Database, i32> {
        self.db.as_ref().ok_or(EIO)
    }

    /// Run `op` in one exclusive transaction of the index: an error of `op` leaves
    /// every row as it was.
    pub(super) fn transaction<T>(
        &mut self,
        op: impl FnOnce(&mut Self) -> Result<T, i32>,
    ) -> Result<T, i32> {
        let run = |storage: &Self, sql: &str| {
            storage.database()?.execute(sql, &[], false).map_err(|_| EIO)
        };
        run(self, "BEGIN EXCLUSIVE")?;
        let result = op(self).and_then(|value| run(self, "COMMIT").map(|_| value));
        if result.is_err() {
            if let Err(code) = run(self, "ROLLBACK") {
                eprintln!("raydo-services: cannot roll back the shared storage index: errno {code}");
            }
        }
        result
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
        let _ = database.execute("ALTER TABLE files ADD COLUMN duration INTEGER", &[], false);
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
        let media_type = media_type_of(mime);
        let duration_ms = if matches!(media_type, TYPE_VIDEO | TYPE_AUDIO) {
            self.volume_dir()
                .ok()
                .and_then(|vol| parse_mp4_duration_ms(&vol.join(rel)))
        } else {
            None
        };
        let sql = "INSERT INTO files (rel, owner_package_name, media_type, mime_type, \
            _display_name, relative_path, _data, date_added, date_modified, _size, is_pending, duration) \
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)";
        let id = self
            .database()?
            .execute_for_last_inserted_row_id(
                sql,
                &[
                    SqlValue::Text(rel.to_string()),
                    owner.map_or(SqlValue::Null, |owner| SqlValue::Text(owner.to_string())),
                    SqlValue::Integer(media_type),
                    SqlValue::Text(mime.to_string()),
                    SqlValue::Text(display_name(rel)),
                    SqlValue::Text(relative_path(rel)),
                    SqlValue::Text(data_path(rel)),
                    SqlValue::Integer(now),
                    SqlValue::Integer(modified),
                    SqlValue::Integer(size.max(0)),
                    SqlValue::Integer(i64::from(expiring(rel).is_some_and(|file| !file.trashed))),
                    duration_ms.map_or(SqlValue::Null, SqlValue::Integer),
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

    /// Remove one row.
    pub(super) fn drop_row(&mut self, id: i64) -> Result<(), i32> {
        self.database()?
            .execute("DELETE FROM files WHERE _id = ?1", &[SqlValue::Integer(id)], false)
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

    /// Move the row of an id to a new relative path. `mime` is the type of a name
    /// that does not say one. A name of a pending or trashed file sets the flag.
    pub(super) fn move_row(&mut self, id: i64, new_rel: &str, mime: &str) -> Result<(), i32> {
        let mime = mime_of_name(new_rel).unwrap_or(mime);
        let sql = "UPDATE files SET rel = ?1, _display_name = ?2, relative_path = ?3, \
            _data = ?4, mime_type = ?5, media_type = ?6, \
            is_pending = COALESCE(?7, is_pending) WHERE _id = ?8";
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
                    expiring(new_rel).map_or(SqlValue::Null, |file| {
                        SqlValue::Integer(i64::from(!file.trashed))
                    }),
                    SqlValue::Integer(id),
                ],
                false,
            )
            .map_err(|_| EIO)?;
        Ok(())
    }

    /// Set the owner of a row.
    fn set_mime(&mut self, id: i64, mime: &str) -> Result<(), i32> {
        self.database()?
            .execute(
                "UPDATE files SET mime_type = ?1, media_type = ?2 WHERE _id = ?3",
                &[
                    SqlValue::Text(mime.to_string()),
                    SqlValue::Integer(media_type_of(mime)),
                    SqlValue::Integer(id),
                ],
                false,
            )
            .map_err(|_| EIO)?;
        Ok(())
    }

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
        let duration_ms = parse_mp4_duration_ms(&volume.join(rel));
        let _ = self.database().and_then(|db| {
            db.execute(
                "UPDATE files SET _size = ?1, date_modified = ?2, duration = COALESCE(?3, duration) WHERE rel = ?4",
                &[
                    SqlValue::Integer(size),
                    SqlValue::Integer(modified),
                    duration_ms.map_or(SqlValue::Null, SqlValue::Integer),
                    SqlValue::Text(rel.to_string()),
                ],
                false,
            )
            .map_err(|_| EIO)
        });
    }

    /// Notify the observers of one row. A file without a row has no URI.
    pub(crate) fn notify_row(&mut self, rel: &str, flags: i32) {
        if self.observers.is_empty() {
            return;
        }
        if let Some(row) = self.row_at(rel).ok().flatten() {
            self.notify(&row, flags);
        }
    }

    /// Notify the observers of a row that the caller holds.
    pub(super) fn notify(&mut self, row: &Row, flags: i32) {
        self.queue_change(MediaChange {
            uris: change_uris(row.id, row.media_type, is_download(&row.rel)),
            flags,
        });
    }

    /// `MediaProvider`'s `OnFilesChangeListener.onUpdate`: a row that changes its
    /// media type notifies the old and the new collection.
    pub(super) fn notify_update(&mut self, old: &Row, new_rel: &str) {
        if self.observers.is_empty() {
            return;
        }
        let Some(new) = self.row_at(new_rel).ok().flatten() else {
            return;
        };
        let download = is_download(&old.rel) || is_download(&new.rel);
        let mut uris = change_uris(old.id, old.media_type, download);
        if new.media_type != old.media_type {
            for uri in change_uris(old.id, new.media_type, download) {
                if !uris.contains(&uri) {
                    uris.push(uri);
                }
            }
        }
        self.queue_change(MediaChange {
            uris,
            flags: NOTIFY_UPDATE,
        });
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
            let trashed = match options.match_trashed {
                _ if id.is_some() => true,
                MatchTrashed::Include => true,
                MatchTrashed::Exclude => !row.trashed(),
                MatchTrashed::Only => row.trashed(),
            };
            let owner = row.owner.as_deref();
            trashed && (!row.pending || caller.owns(owner)) && caller.can_read(owner, row.media_type)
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
        let fail = |code| StorageError::new(code, "cannot insert row");
        // `insertAllowingUpsert`: an app that made the file through its path
        // already has a row for it.
        let own_row = self.row_at(&rel).map_err(fail)?.filter(|row| {
            row.owner.as_deref() == Some(caller.package.as_str())
        });
        let id = match own_row {
            Some(row) => {
                self.set_mime(row.id, &mime).map_err(fail)?;
                self.refresh(&rel);
                row.id
            }
            None => self
                .add_file_row(&rel, &mime, Some(&caller.package))
                .map_err(fail)?,
        };
        self.assign_owner(caller, id, values)?;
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

    /// Update rows from MediaStore update values, as `MediaProvider.updateInternal`.
    ///
    /// A change of a placement column gives the file one new path. The file moves
    /// once, and the row changes in the same step.
    pub fn update_rows(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        id: Option<i64>,
        options: &QueryOptions,
        values: &Values,
    ) -> StorageResult<usize> {
        let placed = PLACEMENT_COLUMNS.iter().any(|column| values.contains_key(*column));
        if placed && id.is_none() {
            return Err(StorageError::invalid(format!(
                "Movement of content://media/external/{}/media which isn't part of \
                 well-defined collection not allowed",
                collection.segment()
            )));
        }
        let rows = self.writable_rows(caller, collection, id, options)?;
        for row in &rows {
            let rel = if placed {
                self.place_again(caller, collection, row, values)?
            } else {
                row.rel.clone()
            };
            self.assign_owner(caller, row.id, values)?;
            self.notify_update(row, &rel);
        }
        Ok(rows.len())
    }

    fn assign_owner(
        &mut self,
        caller: &StorageCaller,
        id: i64,
        values: &Values,
    ) -> StorageResult<()> {
        match values.get("owner_package_name") {
            Some(owner) if caller.all_files => self
                .set_owner(id, owner)
                .map_err(|code| StorageError::new(code, "cannot set owner")),
            _ => Ok(()),
        }
    }

    /// Give the file of `row` the place that `values` ask for, and return its path.
    ///
    /// A used name gets a number (`FileUtils.buildUniqueFile`), so the move never
    /// replaces a file. A row without a file can still hold the new path. Then an
    /// app that targets API 30 or higher gets the SQLite error, and an older app
    /// replaces its own row (`MediaProvider.updateAllowingReplace`).
    fn place_again(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        row: &Row,
        values: &Values,
    ) -> StorageResult<String> {
        let fail = |code: i32| {
            let cause = std::io::Error::from_raw_os_error(code);
            StorageError::new(code, format!("Failed to move {}: {cause}", data_path(&row.rel)))
        };
        let flag = |column: &str| values.get(column).map(|value| parse_bool(value));
        let old = expiring(&row.rel);
        let pending = flag("is_pending").unwrap_or(row.pending);
        let trashed = !pending && flag("is_trashed").unwrap_or(row.trashed());
        let expires = match old {
            Some(old) if flag("is_pending").is_none() && flag("is_trashed").is_none() => old.expires,
            _ if trashed => now_seconds() + TRASHED_SECONDS,
            _ => now_seconds() + PENDING_SECONDS,
        };
        let value = |columns: &[&str], current: &str| {
            let given = columns.iter().find_map(|column| values.get(*column));
            given.cloned().unwrap_or_else(|| current.to_string())
        };
        let mime = value(&["mime_type"], &row.mime_type);
        let place = self.place(
            caller,
            collection,
            &PlacementValues {
                relative_path: &value(&["relative_path"], &row.relative_path),
                name: &value(&["_display_name", "display_name"], &row.display_name),
                mime: &mime,
                hidden: (pending || trashed).then_some((trashed, expires)),
                current: Some(&row.rel),
            },
        )?;
        let mut rel = join_path(&place.directory, &place.stem, &place.extension);
        if !rel.eq_ignore_ascii_case(&row.rel) {
            rel = self.unique_path(&place, false)?;
        }
        let present = self.file_facts(&row.rel).is_some();
        let holder = self.row_at(&rel).map_err(fail)?.filter(|other| other.id != row.id);
        if let Some(holder) = &holder {
            let replaces = caller.target_sdk < 30 && present && caller.owns(holder.owner.as_deref());
            if !replaces {
                return Err(StorageError::new(
                    CONSTRAINT,
                    "UNIQUE constraint failed: files._data (code 2067 SQLITE_CONSTRAINT_UNIQUE)",
                ));
            }
        }
        if rel != row.rel {
            self.make_directories(&place.directory).map_err(fail)?;
        }
        self.relocate(&row.rel, &rel, false, |storage| {
            if let Some(holder) = &holder {
                storage.drop_row(holder.id)?;
            }
            storage.move_row(row.id, &rel, &mime)?;
            storage.set_pending(row.id, pending)
        })
        .map_err(fail)?;
        if let Some(holder) = &holder {
            self.notify(holder, NOTIFY_DELETE);
        }
        self.refresh(&rel);
        Ok(rel)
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
        for row in &rows {
            self.remove_file(&row.rel).map_err(|code| {
                let cause = std::io::Error::from_raw_os_error(code);
                StorageError::new(code, format!("Failed to delete {}: {cause}", data_path(&row.rel)))
            })?;
        }
        Ok(rows.len())
    }

    /// `MediaStore.scanFile`: index a file that the caller may see, and refresh
    /// the row of a known file. `None` for a missing or hidden file.
    pub fn scan_file(&mut self, caller: &StorageCaller, rel: &str) -> StorageResult<Option<Row>> {
        let fail = |code| StorageError::new(code, "cannot scan the file");
        self.volume().map_err(fail)?;
        let rel = &self.stored_name(rel).map_err(fail)?;
        let private = super::paths::is_package_private(&super::paths::parts(rel));
        if private || self.file_facts(rel).is_none() {
            return Ok(None);
        }
        if let Some(row) = self.row_at(rel).map_err(fail)? {
            if let Some(mime) = mime_of_name(rel) {
                self.set_mime(row.id, mime).map_err(fail)?;
            }
            self.refresh_row(rel);
        } else {
            // An unknown file has no owner, so only a caller that sees every file
            // may learn that it exists.
            if !caller.bypass(false) {
                return Ok(None);
            }
            let mime = mime_of_name(rel).unwrap_or(MIME_UNKNOWN);
            self.add_file_row(rel, mime, None).map_err(fail)?;
            self.notify_row(rel, NOTIFY_INSERT);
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

    fn set_pending(&mut self, id: i64, pending: bool) -> Result<(), i32> {
        self.database()?
            .execute(
                "UPDATE files SET is_pending = ?1 WHERE _id = ?2",
                &[SqlValue::Integer(i64::from(pending)), SqlValue::Integer(id)],
                false,
            )
            .map_err(|_| EIO)?;
        Ok(())
    }

    /// The path of a new row. Only a legacy app with the write grant and an app with
    /// all-files access may name a raw path: any other app would become the owner of
    /// a file that it did not make. API 34 refuses the column, and an older target
    /// loses it.
    fn resolve_insert_path(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        values: &Values,
    ) -> StorageResult<String> {
        if let Some(data) = values.get("_data") {
            if caller.bypass(true) {
                return paths::relative(data)
                    .filter(|rel| !rel.is_empty())
                    .ok_or_else(|| StorageError::new(1, "Invalid file path"));
            }
            if caller.target_sdk >= 34 {
                return Err(StorageError::invalid("Mutation of _data is not allowed."));
            }
        }
        let name = values
            .get("_display_name")
            .or_else(|| values.get("display_name"))
            .cloned()
            .unwrap_or_default();
        let mime = values
            .get("mime_type")
            .cloned()
            .or_else(|| mime_of_name(&name).map(str::to_string))
            .unwrap_or_else(|| MIME_UNKNOWN.into());
        let flag = |column: &str| values.get(column).is_some_and(|value| parse_bool(value));
        let hidden = if flag("is_pending") {
            Some((false, now_seconds() + PENDING_SECONDS))
        } else if flag("is_trashed") {
            Some((true, now_seconds() + TRASHED_SECONDS))
        } else {
            None
        };
        let place = self.place(
            caller,
            collection,
            &PlacementValues {
                relative_path: values.get("relative_path").map_or("", String::as_str),
                name: &name,
                mime: &mime,
                hidden,
                current: None,
            },
        )?;
        self.unique_path(&place, true)
    }

    /// `MediaProvider.ensureFileColumns`: check that the caller may put this file in
    /// this directory of this collection, and make its name valid.
    fn place(
        &mut self,
        caller: &StorageCaller,
        collection: Collection,
        wanted: &PlacementValues<'_>,
    ) -> StorageResult<Placement> {
        let mime = wanted.mime;
        let media_type = media_type_of(mime);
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
        let relative = if wanted.relative_path.is_empty() {
            match collection {
                Collection::Images => "Pictures",
                Collection::Audio => "Music",
                Collection::Video => "Movies",
                Collection::Downloads | Collection::Files => "Download",
            }
        } else {
            wanted.relative_path
        };
        let directory = relative
            .split('/')
            .filter(|part| !part.is_empty())
            .map(sanitize_name)
            .collect::<Vec<_>>()
            .join("/");
        let name = if wanted.name.is_empty() {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_millis())
                .to_string()
        } else {
            sanitize_name(wanted.name)
        };
        let name = match wanted.hidden {
            Some((trashed, expires)) => {
                let kind = if trashed { "trashed" } else { "pending" };
                trim_name(&format!(".{kind}-{expires}-{name}"))
            }
            None => name,
        };
        let (stem, extension) = split_file_name(mime, &name);

        let current = wanted.current.map(|rel| rel.rsplit_once('/').map_or("", |(parent, _)| parent));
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
        let top = directory.split('/').next().unwrap_or("");
        let in_shared = collection == Collection::Files
            && ["Download", "Documents"].iter().any(|name| name.eq_ignore_ascii_case(top));
        let owner = paths::owner_of_path(&directory);
        if !caller.bypass(true)
            && current != Some(directory.as_str())
            && !in_shared
            && !allowed.iter().any(|name| name.eq_ignore_ascii_case(top))
            && !paths::is_media_directory_of(&directory, &caller.package)
        {
            return Err(StorageError::invalid(format!(
                "Primary directory {top} not allowed for \
                 content://media/external/{}/media; allowed directories are [{}]",
                collection.segment(),
                allowed.join(", ")
            )));
        }
        let foreign = |owner: Option<&str>| owner.is_some_and(|owner| owner != caller.package);
        let before = current.and_then(paths::owner_of_path);
        if !caller.all_files && before != owner && (foreign(before) || foreign(owner)) {
            return Err(StorageError::invalid(format!(
                "Changing ownership from {} to {} not allowed",
                data_path(current.unwrap_or("")),
                data_path(&directory)
            )));
        }
        let directory = self
            .stored_name(&directory)
            .map_err(|code| StorageError::new(code, "shared storage is not open"))?;
        Ok(Placement {
            directory,
            stem,
            extension,
        })
    }

    /// `FileUtils.buildUniqueFile`: the first candidate name that no file uses.
    /// `rows` also counts a row whose file does not exist yet.
    fn unique_path(&mut self, place: &Placement, rows: bool) -> StorageResult<String> {
        let fail = |code| StorageError::new(code, "cannot look up a file name");
        for stem in candidate_names(&place.directory, &place.stem) {
            let rel = join_path(&place.directory, &stem, &place.extension);
            let stored = self.stored_name(&rel).map_err(fail)?;
            let taken = self.exists(&stored).map_err(fail)?
                || (rows && self.row_at(&rel).map_err(fail)?.is_some());
            if !taken {
                return Ok(rel);
            }
        }
        Err(StorageError::new(
            INVALID,
            format!(
                "Failed to build unique file: {}",
                join_path(&place.directory, &place.stem, &place.extension)
            ),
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
    let sql_error = |error: raydo_sqlite::EngineError| StorageError::invalid(error.message);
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
