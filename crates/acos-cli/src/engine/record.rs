use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use acos_art::live_view::{TYPE_EVENT, TYPE_FRAME, TYPE_HELLO};
use acos_protocol::ErrorCode;
use acos_verify::BackendError;
use serde_json::{json, Value};

pub const DEFAULT_MAX_FPS: u32 = 10;
pub const MAX_FPS_CAP: u32 = 30;
pub const DEFAULT_SCALE: f32 = 0.5;
pub const DEFAULT_MAX_DURATION_MS: u64 = 120_000;
pub const DEFAULT_MAX_FRAMES: u64 = 3600;
pub const DEFAULT_MAX_BYTES: u64 = 256 * 1024 * 1024;
const FFMPEG_TIMEOUT: Duration = Duration::from_secs(120);
const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

static NEXT_RECORDING: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordFormat {
    Frames,
    Apng,
    Mp4,
}

impl RecordFormat {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "frames" | "png" | "pngs" => Some(Self::Frames),
            "apng" => Some(Self::Apng),
            "mp4" => Some(Self::Mp4),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Frames => "frames",
            Self::Apng => "apng",
            Self::Mp4 => "mp4",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RecordOptions {
    pub max_fps: u32,
    pub scale: f32,
    pub format: RecordFormat,
    pub max_duration_ms: u64,
    pub max_frames: u64,
    pub max_bytes: u64,
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self {
            max_fps: DEFAULT_MAX_FPS,
            scale: DEFAULT_SCALE,
            format: RecordFormat::Frames,
            max_duration_ms: DEFAULT_MAX_DURATION_MS,
            max_frames: DEFAULT_MAX_FRAMES,
            max_bytes: DEFAULT_MAX_BYTES,
        }
    }
}

impl RecordOptions {
    pub fn to_json(&self) -> Value {
        json!({
            "max_fps": self.max_fps,
            "scale": self.scale,
            "format": self.format.as_str(),
            "max_duration_ms": self.max_duration_ms,
            "max_frames": self.max_frames,
            "max_bytes": self.max_bytes,
        })
    }
}

fn invalid(field: &str, detail: impl Into<String>) -> BackendError {
    BackendError::Failed {
        code: ErrorCode::InvalidArgument,
        detail: format!("record `{field}`: {}", detail.into()),
    }
}

pub fn parse_record_options(args: &Value) -> Result<RecordOptions, BackendError> {
    let mut options = RecordOptions::default();
    if let Some(value) = args.get("max_fps").filter(|value| !value.is_null()) {
        let fps = value
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| invalid("max_fps", "must be an integer in 1..=30"))?;
        if !(1..=MAX_FPS_CAP).contains(&fps) {
            return Err(invalid("max_fps", "must be in 1..=30"));
        }
        options.max_fps = fps;
    }
    if let Some(value) = args.get("scale").filter(|value| !value.is_null()) {
        let scale = value
            .as_f64()
            .filter(|value| value.is_finite())
            .map(|value| value as f32)
            .ok_or_else(|| invalid("scale", "must be a number in 0.05..=1.0"))?;
        if !(0.05..=1.0).contains(&scale) {
            return Err(invalid("scale", "must be in 0.05..=1.0"));
        }
        options.scale = scale;
    }
    if let Some(value) = args.get("format").filter(|value| !value.is_null()) {
        let text = value
            .as_str()
            .ok_or_else(|| invalid("format", "must be one of frames, apng, mp4"))?;
        options.format = RecordFormat::parse(text)
            .ok_or_else(|| invalid("format", "must be one of frames, apng, mp4"))?;
    }
    if let Some(value) = args.get("max_duration_ms").filter(|value| !value.is_null()) {
        let ms = value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid("max_duration_ms", "must be an integer > 0"))?;
        options.max_duration_ms = ms;
    }
    if let Some(value) = args.get("max_frames").filter(|value| !value.is_null()) {
        let frames = value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid("max_frames", "must be an integer > 0"))?;
        options.max_frames = frames;
    }
    if let Some(value) = args.get("max_bytes").filter(|value| !value.is_null()) {
        let bytes = value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid("max_bytes", "must be an integer > 0"))?;
        options.max_bytes = bytes;
    }
    Ok(options)
}

pub fn find_ffmpeg() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    find_ffmpeg_in(&path)
}

pub fn find_ffmpeg_in(path: &std::ffi::OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join("ffmpeg");
        let Ok(metadata) = std::fs::metadata(&candidate) else {
            continue;
        };
        if metadata.is_file() && metadata.permissions().mode() & 0o111 != 0 {
            return Some(candidate);
        }
    }
    None
}

fn now_wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn io_error(context: &str, error: impl std::fmt::Display) -> BackendError {
    BackendError::Error {
        code: ErrorCode::RenderIo,
        detail: format!("{context}: {error}"),
    }
}

fn sanitize_component(value: &str) -> String {
    let safe: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if safe.is_empty() {
        "session".to_string()
    } else {
        safe
    }
}

fn round3(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

fn dropped_between(previous_seq: u64, next_seq: u64) -> u64 {
    next_seq.saturating_sub(previous_seq.saturating_add(1))
}

fn limit_reason(
    elapsed_ms: u64,
    frames: u64,
    bytes: u64,
    options: &RecordOptions,
    next_frame_bytes: u64,
) -> Option<&'static str> {
    if elapsed_ms >= options.max_duration_ms {
        return Some("max_duration_ms");
    }
    if frames >= options.max_frames {
        return Some("max_frames");
    }
    if frames > 0 && bytes >= options.max_bytes {
        return Some("max_bytes");
    }
    if frames > 0 && bytes.saturating_add(next_frame_bytes) > options.max_bytes {
        return Some("max_bytes");
    }
    if frames == 0 && next_frame_bytes > options.max_bytes {
        return Some("max_bytes");
    }
    None
}

struct MessageReader {
    stream: UnixStream,
    buffer: Vec<u8>,
}

impl MessageReader {
    fn new(stream: UnixStream) -> io::Result<Self> {
        stream.set_read_timeout(Some(Duration::from_millis(50)))?;
        Ok(Self {
            stream,
            buffer: Vec::new(),
        })
    }

    fn parse_buffered(&mut self) -> io::Result<Option<(u8, Vec<u8>)>> {
        if self.buffer.len() < 4 {
            return Ok(None);
        }
        let length = u32::from_be_bytes([
            self.buffer[0],
            self.buffer[1],
            self.buffer[2],
            self.buffer[3],
        ]) as usize;
        if length == 0 || length > 64 * 1024 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("live-view message length {length} is out of range"),
            ));
        }
        if self.buffer.len() < 4 + length {
            return Ok(None);
        }
        let type_byte = self.buffer[4];
        let payload = self.buffer[5..4 + length].to_vec();
        self.buffer.drain(..4 + length);
        Ok(Some((type_byte, payload)))
    }

    fn read_until(&mut self, deadline: Instant) -> io::Result<Option<(u8, Vec<u8>)>> {
        loop {
            if let Some(message) = self.parse_buffered()? {
                return Ok(Some(message));
            }
            let mut chunk = [0u8; 8192];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "live-view stream closed",
                    ))
                }
                Ok(read) => self.buffer.extend_from_slice(&chunk[..read]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

struct StreamHello {
    display_width: u32,
    display_height: u32,
    format: String,
    scale: f32,
}

fn read_hello(reader: &mut MessageReader, deadline: Instant) -> Result<StreamHello, BackendError> {
    loop {
        let message = reader
            .read_until(deadline)
            .map_err(|error| io_error("recording: reading live-view hello", error))?;
        let Some((type_byte, payload)) = message else {
            return Err(BackendError::Failed {
                code: ErrorCode::Timeout,
                detail: "recording: timed out waiting for the live-view hello".to_string(),
            });
        };
        if type_byte == TYPE_EVENT {
            let event: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
            return Err(BackendError::unsupported(
                "live_view",
                format!("the live-view producer refused the recording subscriber: {event}"),
            ));
        }
        if type_byte != TYPE_HELLO {
            continue;
        }
        let hello: Value = serde_json::from_slice(&payload)
            .map_err(|error| io_error("recording: bad live-view hello JSON", error))?;
        let display_width = hello
            .pointer("/display/w")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let display_height = hello
            .pointer("/display/h")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let format = hello
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("png")
            .to_string();
        let scale = hello
            .get("scale")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_SCALE as f64) as f32;
        return Ok(StreamHello {
            display_width,
            display_height,
            format,
            scale,
        });
    }
}

struct SharedSnapshot {
    frames: u64,
    dropped: u64,
    bytes: u64,
    width: u32,
    height: u32,
    last_seq: Option<u64>,
}

struct Shared {
    stop: AtomicBool,
    snapshot: Mutex<SharedSnapshot>,
}

struct ActiveRecording {
    id: String,
    session_id: String,
    paths: Value,
    options: RecordOptions,
    hello_format: String,
    hello_scale: f32,
    started: Instant,
    shared: Arc<Shared>,
    join: Option<JoinHandle<Result<Value, BackendError>>>,
}

#[derive(Default)]
pub struct SessionRecorder {
    active: Option<ActiveRecording>,
    last: Option<Value>,
    auto_pending: bool,
    auto_error: Option<BackendError>,
}

impl SessionRecorder {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    fn reap_finished(&mut self) {
        let finished = self
            .active
            .as_ref()
            .is_some_and(|active| active.join.as_ref().is_some_and(JoinHandle::is_finished));
        if !finished {
            return;
        }
        let mut active = self.active.take().expect("finished active recording");
        if let Some(join) = active.join.take() {
            match join.join() {
                Ok(Ok(value)) => {
                    self.last = Some(value);
                    self.auto_pending = true;
                    self.auto_error = None;
                }
                Ok(Err(error)) => {
                    self.last = Some(json!({
                        "recording_id": active.id,
                        "active": false,
                        "error": error.to_protocol_error().message,
                    }));
                    self.auto_pending = true;
                    self.auto_error = Some(error);
                }
                Err(_) => {
                    self.last = Some(json!({
                        "recording_id": active.id,
                        "active": false,
                        "error": "recording thread panicked",
                    }));
                    self.auto_pending = true;
                    self.auto_error = Some(BackendError::Error {
                        code: ErrorCode::Internal,
                        detail: "recording thread panicked".to_string(),
                    });
                }
            }
        }
    }

    fn active_snapshot(&self, active: &ActiveRecording) -> Value {
        let snapshot = active
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let duration_ms = active.started.elapsed().as_millis() as u64;
        let fps = if duration_ms > 0 {
            round3(snapshot.frames as f64 * 1000.0 / duration_ms as f64)
        } else {
            0.0
        };
        json!({
            "recording_id": active.id,
            "active": true,
            "session_id": active.session_id,
            "frames": snapshot.frames,
            "dropped": snapshot.dropped,
            "duration_ms": duration_ms,
            "fps": fps,
            "actual_fps": fps,
            "variable_frame_rate": true,
            "bytes": snapshot.bytes,
            "width": snapshot.width,
            "height": snapshot.height,
            "format": active.options.format.as_str(),
            "requested": active.options.to_json(),
            "stream": {
                "format": active.hello_format,
                "scale": active.hello_scale,
            },
            "paths": active.paths,
        })
    }

    pub fn action(
        &mut self,
        args: &Value,
        stream_socket: Option<&Path>,
        artifacts: &Path,
        session_id: &str,
    ) -> Result<Value, BackendError> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("status");
        match action {
            "start" => self.start(args, stream_socket, artifacts, session_id),
            "stop" => self.stop(),
            "status" => self.status(),
            other => Err(invalid(
                "action",
                format!("unknown action {other:?}; use start, stop or status"),
            )),
        }
    }

    pub fn start(
        &mut self,
        args: &Value,
        stream_socket: Option<&Path>,
        artifacts: &Path,
        session_id: &str,
    ) -> Result<Value, BackendError> {
        self.reap_finished();
        if let Some(active) = &self.active {
            return Err(invalid(
                "action",
                format!(
                    "a recording is already active for this session ({}); stop it first",
                    active.id
                ),
            ));
        }
        self.auto_error = None;
        let options = parse_record_options(args)?;
        if options.format == RecordFormat::Mp4 && find_ffmpeg().is_none() {
            return Err(BackendError::unsupported(
                "ffmpeg",
                "mp4 recording needs an `ffmpeg` binary on PATH; use format frames or apng, or install ffmpeg",
            ));
        }
        let Some(socket_path) = stream_socket else {
            return Err(BackendError::unsupported(
                "stream_socket",
                "this session has no live-view stream socket, so there is nothing to record",
            ));
        };
        let stream = UnixStream::connect(socket_path).map_err(|error| {
            io_error(
                &format!(
                    "recording: cannot connect to live-view socket {}",
                    socket_path.display()
                ),
                error,
            )
        })?;
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| io_error("recording: set write timeout", error))?;
        let line = json!({
            "v": acos_art::live_view::PROTOCOL_VERSION,
            "subscribe": {
                "frames": true,
                "events": false,
                "max_fps": options.max_fps,
                "scale": options.scale,
                "format": "png",
            }
        });
        let mut subscriber = stream
            .try_clone()
            .map_err(|error| io_error("recording: clone live-view socket", error))?;
        subscriber
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|error| io_error("recording: writing live-view subscribe", error))?;
        subscriber
            .flush()
            .map_err(|error| io_error("recording: flushing live-view subscribe", error))?;
        let mut reader = MessageReader::new(stream)
            .map_err(|error| io_error("recording: configure live-view socket", error))?;
        let hello = read_hello(&mut reader, Instant::now() + Duration::from_secs(5))?;
        if hello.format != "png" {
            return Err(BackendError::unsupported(
                "stream_format",
                format!(
                    "the live-view stream is using {} (another viewer fixed the encoder); recording needs png",
                    hello.format
                ),
            ));
        }
        let started_wall_ms = now_wall_ms();
        let started = Instant::now();
        let recording_id = format!(
            "rec-{started_wall_ms}-{}",
            NEXT_RECORDING.fetch_add(1, Ordering::Relaxed)
        );
        let recordings_root = artifacts.join("recordings");
        let dir = recordings_root
            .join(sanitize_component(session_id))
            .join(&recording_id);
        let frames_dir = dir.join("frames");
        std::fs::create_dir_all(&frames_dir).map_err(|error| {
            io_error(
                &format!("recording: create {}", frames_dir.display()),
                error,
            )
        })?;
        let abs_dir = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        let abs_frames = abs_dir.join("frames");
        let manifest_path = abs_dir.join("manifest.json");
        let apng_path = abs_dir.join("recording.apng");
        let mp4_path = abs_dir.join("recording.mp4");
        let paths = json!({
            "dir": abs_dir.display().to_string(),
            "frames_dir": abs_frames.display().to_string(),
            "manifest": manifest_path.display().to_string(),
            "apng": if options.format == RecordFormat::Apng { Some(apng_path.display().to_string()) } else { None },
            "mp4": if options.format == RecordFormat::Mp4 { Some(mp4_path.display().to_string()) } else { None },
        });
        let shared = Arc::new(Shared {
            stop: AtomicBool::new(false),
            snapshot: Mutex::new(SharedSnapshot {
                frames: 0,
                dropped: 0,
                bytes: 0,
                width: 0,
                height: 0,
                last_seq: None,
            }),
        });
        let job = RecordingJob {
            id: recording_id.clone(),
            session_id: session_id.to_string(),
            dir: abs_dir.clone(),
            frames_dir: abs_frames,
            manifest_path,
            apng_path,
            mp4_path,
            options: options.clone(),
            hello_format: hello.format.clone(),
            display_width: hello.display_width,
            display_height: hello.display_height,
            hello_scale: hello.scale,
            started_wall_ms,
            started,
            shared: Arc::clone(&shared),
        };
        let join = std::thread::Builder::new()
            .name("acos-record".to_string())
            .spawn(move || job.run(reader))
            .map_err(|error| io_error("recording: spawn thread", error))?;
        self.active = Some(ActiveRecording {
            id: recording_id.clone(),
            session_id: session_id.to_string(),
            paths: paths.clone(),
            options: options.clone(),
            hello_format: hello.format.clone(),
            hello_scale: hello.scale,
            started,
            shared,
            join: Some(join),
        });
        self.auto_pending = false;
        self.auto_error = None;
        Ok(json!({
            "recording_id": recording_id,
            "active": true,
            "session_id": session_id,
            "frames": 0,
            "dropped": 0,
            "duration_ms": 0,
            "fps": 0.0,
            "actual_fps": 0.0,
            "variable_frame_rate": true,
            "format": options.format.as_str(),
            "requested": options.to_json(),
            "stream": {
                "format": hello.format,
                "scale": hello.scale,
                "display": {"w": hello.display_width, "h": hello.display_height},
            },
            "paths": paths,
        }))
    }

    pub fn stop(&mut self) -> Result<Value, BackendError> {
        self.reap_finished();
        if self.active.is_none() {
            if self.auto_pending {
                self.auto_pending = false;
                if let Some(error) = self.auto_error.take() {
                    return Err(error);
                }
                return Ok(self
                    .last
                    .clone()
                    .unwrap_or_else(|| json!({"active": false})));
            }
            return Err(invalid("action", "no active recording to stop"));
        }
        let mut active = self.active.take().expect("active recording");
        active.shared.stop.store(true, Ordering::Release);
        let join = active.join.take().expect("recording thread");
        let result = join
            .join()
            .map_err(|_| io_error("recording: join thread", "recording thread panicked"))?;
        match result {
            Ok(mut value) => {
                if value.get("stop_reason").and_then(Value::as_str) == Some("stopped") {
                    value["recording_id"] = json!(active.id);
                }
                self.last = Some(value.clone());
                self.auto_pending = false;
                Ok(value)
            }
            Err(error) => {
                self.last = Some(json!({
                    "recording_id": active.id,
                    "active": false,
                    "error": error.to_protocol_error().message,
                    "paths": active.paths,
                }));
                self.auto_pending = false;
                Err(error)
            }
        }
    }

    pub fn status(&mut self) -> Result<Value, BackendError> {
        self.reap_finished();
        if let Some(active) = &self.active {
            return Ok(self.active_snapshot(active));
        }
        if let Some(last) = &self.last {
            let mut value = last.clone();
            if let Some(object) = value.as_object_mut() {
                object.insert("active".to_string(), json!(false));
            }
            return Ok(value);
        }
        Ok(json!({
            "active": false,
            "recording": Value::Null,
            "last_recording": Value::Null,
        }))
    }

    pub fn stop_on_close(&mut self) {
        self.reap_finished();
        if let Some(mut active) = self.active.take() {
            active.shared.stop.store(true, Ordering::Release);
            if let Some(join) = active.join.take() {
                let _ = join.join();
            }
        }
    }
}

impl Drop for SessionRecorder {
    fn drop(&mut self) {
        self.stop_on_close();
    }
}

struct FrameEntry {
    index: u64,
    file: String,
    frame_seq: u64,
    monotonic_ms: u64,
    wall_ms: u64,
    width: u32,
    height: u32,
    secure: bool,
}

impl FrameEntry {
    fn to_json(&self) -> Value {
        json!({
            "index": self.index,
            "file": self.file,
            "frame_seq": self.frame_seq,
            "monotonic_ms": self.monotonic_ms,
            "wall_ms": self.wall_ms,
            "width": self.width,
            "height": self.height,
            "secure": self.secure,
        })
    }
}

struct RecordingJob {
    id: String,
    session_id: String,
    dir: PathBuf,
    frames_dir: PathBuf,
    manifest_path: PathBuf,
    apng_path: PathBuf,
    mp4_path: PathBuf,
    options: RecordOptions,
    hello_format: String,
    display_width: u32,
    display_height: u32,
    hello_scale: f32,
    started_wall_ms: u64,
    started: Instant,
    shared: Arc<Shared>,
}

impl RecordingJob {
    fn run(self, mut reader: MessageReader) -> Result<Value, BackendError> {
        let mut frames: Vec<FrameEntry> = Vec::new();
        let mut dropped: u64 = 0;
        let mut bytes_written: u64 = 0;
        let mut last_seq: Option<u64> = None;
        let mut width: u32 = 0;
        let mut height: u32 = 0;
        let mut stop_reason = "stream_closed";
        let mut stream_error: Option<String> = None;
        loop {
            let elapsed_ms = self.started.elapsed().as_millis() as u64;
            if self.shared.stop.load(Ordering::Acquire) {
                stop_reason = "stopped";
                break;
            }
            if let Some(reason) = limit_reason(
                elapsed_ms,
                frames.len() as u64,
                bytes_written,
                &self.options,
                0,
            ) {
                stop_reason = reason;
                break;
            }
            let message = match reader.read_until(Instant::now() + Duration::from_millis(50)) {
                Ok(Some(message)) => message,
                Ok(None) => continue,
                Err(error) => {
                    if self.shared.stop.load(Ordering::Acquire) {
                        stop_reason = "stopped";
                    } else {
                        stop_reason = "stream_closed";
                        stream_error = Some(error.to_string());
                    }
                    break;
                }
            };
            let (type_byte, payload) = message;
            if type_byte == TYPE_EVENT {
                continue;
            }
            if type_byte != TYPE_FRAME {
                continue;
            }
            let Some(newline) = payload.iter().position(|byte| *byte == b'\n') else {
                stop_reason = "protocol_error";
                stream_error = Some("frame message has no header newline".to_string());
                break;
            };
            let header: Value = match serde_json::from_slice(&payload[..newline]) {
                Ok(header) => header,
                Err(error) => {
                    stop_reason = "protocol_error";
                    stream_error = Some(format!("bad frame header JSON: {error}"));
                    break;
                }
            };
            let image = &payload[newline + 1..];
            let Some(seq) = header.get("seq").and_then(Value::as_u64) else {
                stop_reason = "protocol_error";
                stream_error = Some("frame header has no seq".to_string());
                break;
            };
            if let Some(previous) = last_seq {
                if seq <= previous {
                    continue;
                }
                dropped += dropped_between(previous, seq);
            }
            let Some(frame_w) = header
                .get("w")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
            else {
                stop_reason = "protocol_error";
                stream_error = Some("frame header has no width".to_string());
                break;
            };
            let Some(frame_h) = header
                .get("h")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
            else {
                stop_reason = "protocol_error";
                stream_error = Some("frame header has no height".to_string());
                break;
            };
            let frame_format = header
                .get("format")
                .and_then(Value::as_str)
                .unwrap_or("png");
            if frame_format != "png" {
                stop_reason = "protocol_error";
                stream_error = Some(format!("unexpected frame format {frame_format:?}"));
                break;
            }
            let wall_ms = header.get("ts_ms").and_then(Value::as_u64).unwrap_or(0);
            let secure = header
                .get("secure")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(reason) = limit_reason(
                elapsed_ms,
                frames.len() as u64,
                bytes_written,
                &self.options,
                image.len() as u64,
            ) {
                stop_reason = reason;
                break;
            }
            let index = frames.len() as u64 + 1;
            let name = format!("frame_{index:06}_{wall_ms}.png");
            let relative = format!("frames/{name}");
            let path = self.frames_dir.join(&name);
            if let Err(error) = std::fs::write(&path, image) {
                stop_reason = "write_error";
                stream_error = Some(format!("write {}: {error}", path.display()));
                break;
            }
            bytes_written = bytes_written.saturating_add(image.len() as u64);
            let monotonic_ms = self.started.elapsed().as_millis() as u64;
            frames.push(FrameEntry {
                index,
                file: relative,
                frame_seq: seq,
                monotonic_ms,
                wall_ms,
                width: frame_w,
                height: frame_h,
                secure,
            });
            last_seq = Some(seq);
            width = frame_w;
            height = frame_h;
            {
                let mut snapshot = self
                    .shared
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                snapshot.frames = frames.len() as u64;
                snapshot.dropped = dropped;
                snapshot.bytes = bytes_written;
                snapshot.width = width;
                snapshot.height = height;
                snapshot.last_seq = last_seq;
            }
            if let Some(reason) = limit_reason(
                self.started.elapsed().as_millis() as u64,
                frames.len() as u64,
                bytes_written,
                &self.options,
                0,
            ) {
                stop_reason = reason;
                break;
            }
        }
        let duration_ms = self.started.elapsed().as_millis() as u64;
        let frame_count = frames.len() as u64;
        let fps = if duration_ms > 0 {
            round3(frame_count as f64 * 1000.0 / duration_ms as f64)
        } else {
            0.0
        };
        let mut extra_error: Option<BackendError> = None;
        let mut apng_output: Option<String> = None;
        let mut mp4_output: Option<String> = None;
        match self.options.format {
            RecordFormat::Frames => {}
            RecordFormat::Apng => {
                if frames.is_empty() {
                    extra_error = Some(BackendError::Protocol {
                        code: ErrorCode::NoFreshFrame,
                        detail:
                            "recording produced 0 frames; apng cannot be encoded without frames"
                                .to_string(),
                        hint: None,
                        details: Some(json!({
                            "recording_id": self.id,
                            "dir": self.dir.display().to_string(),
                            "manifest_path": self.manifest_path.display().to_string(),
                        })),
                    });
                } else {
                    match encode_apng(&self.dir, &frames, duration_ms, &self.apng_path) {
                        Ok(()) => apng_output = Some(self.apng_path.display().to_string()),
                        Err(error) => extra_error = Some(error),
                    }
                }
            }
            RecordFormat::Mp4 => {
                if frames.is_empty() {
                    extra_error = Some(BackendError::Protocol {
                        code: ErrorCode::NoFreshFrame,
                        detail: "recording produced 0 frames; mp4 cannot be encoded without frames"
                            .to_string(),
                        hint: None,
                        details: Some(json!({
                            "recording_id": self.id,
                            "dir": self.dir.display().to_string(),
                            "manifest_path": self.manifest_path.display().to_string(),
                        })),
                    });
                } else if find_ffmpeg().is_none() {
                    extra_error = Some(BackendError::unsupported(
                        "ffmpeg",
                        "mp4 recording needs an `ffmpeg` binary on PATH; the frames and manifest were kept",
                    ));
                } else {
                    match encode_mp4(&self.dir, &frames, duration_ms, &self.mp4_path) {
                        Ok(()) => mp4_output = Some(self.mp4_path.display().to_string()),
                        Err(error) => extra_error = Some(error),
                    }
                }
            }
        }
        let paths = json!({
            "dir": self.dir.display().to_string(),
            "frames_dir": self.frames_dir.display().to_string(),
            "manifest": self.manifest_path.display().to_string(),
            "apng": apng_output,
            "mp4": mp4_output,
        });
        let manifest = json!({
            "recording_id": self.id,
            "session_id": self.session_id,
            "started_wall_ms": self.started_wall_ms,
            "duration_ms": duration_ms,
            "width": width,
            "height": height,
            "display": {"w": self.display_width, "h": self.display_height},
            "frames": frames.iter().map(FrameEntry::to_json).collect::<Vec<_>>(),
            "frame_count": frame_count,
            "dropped": dropped,
            "fps": fps,
            "actual_fps": fps,
            "variable_frame_rate": true,
            "requested": self.options.to_json(),
            "stream_format": self.hello_format,
            "stream_scale": self.hello_scale,
            "format": self.options.format.as_str(),
            "stop_reason": stop_reason,
            "stream_error": stream_error,
            "bytes": bytes_written,
            "paths": paths,
        });
        std::fs::write(
            &self.manifest_path,
            serde_json::to_string_pretty(&manifest).unwrap_or_else(|_| "{}".to_string()),
        )
        .map_err(|error| {
            io_error(
                &format!("recording: write manifest {}", self.manifest_path.display()),
                error,
            )
        })?;
        if let Some(error) = extra_error {
            let error = match error {
                BackendError::Unsupported { capability, detail } => BackendError::Protocol {
                    code: ErrorCode::UnsupportedBackend,
                    detail: format!("{detail} (missing capability `{capability}`)"),
                    hint: None,
                    details: Some(json!({
                        "capability": capability,
                        "recording_id": self.id,
                        "paths": paths.clone(),
                    })),
                },
                other => {
                    let protocol = other.to_protocol_error();
                    BackendError::Protocol {
                        code: protocol.code,
                        detail: protocol.message,
                        hint: Some(protocol.hint).filter(|hint| !hint.is_empty()),
                        details: Some(json!({
                            "recording_id": self.id,
                            "paths": paths.clone(),
                            "cause": protocol.details,
                        })),
                    }
                }
            };
            return Err(error);
        }
        Ok(json!({
            "recording_id": self.id,
            "active": false,
            "stopped": true,
            "stop_reason": stop_reason,
            "stream_error": stream_error,
            "frames": frame_count,
            "dropped": dropped,
            "duration_ms": duration_ms,
            "fps": fps,
            "actual_fps": fps,
            "variable_frame_rate": true,
            "bytes": bytes_written,
            "width": width,
            "height": height,
            "format": self.options.format.as_str(),
            "requested": self.options.to_json(),
            "manifest_path": self.manifest_path.display().to_string(),
            "frames_dir": self.frames_dir.display().to_string(),
            "apng_path": apng_output,
            "mp4_path": mp4_output,
            "paths": paths,
        }))
    }
}

fn png_chunks(bytes: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIGNATURE {
        return Err("not a PNG".to_string());
    }
    let mut pos = 8;
    let mut ihdr: Option<Vec<u8>> = None;
    let mut idat = Vec::new();
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
            as usize;
        if pos + 12 + len > bytes.len() {
            return Err("truncated PNG chunk".to_string());
        }
        let kind = &bytes[pos + 4..pos + 8];
        let data = &bytes[pos + 8..pos + 8 + len];
        match kind {
            b"IHDR" => ihdr = Some(data.to_vec()),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    let ihdr = ihdr.ok_or_else(|| "PNG has no IHDR".to_string())?;
    if idat.is_empty() {
        return Err("PNG has no IDAT".to_string());
    }
    Ok((ihdr, idat))
}

fn write_chunk(out: &mut impl Write, kind: &[u8; 4], data: &[u8]) -> io::Result<()> {
    out.write_all(&(data.len() as u32).to_be_bytes())?;
    out.write_all(kind)?;
    out.write_all(data)?;
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(kind);
    hasher.update(data);
    out.write_all(&hasher.finalize().to_be_bytes())
}

fn frame_delay_ms(frames: &[FrameEntry], index: usize, duration_ms: u64) -> u64 {
    let current = frames[index].monotonic_ms;
    let end = if index + 1 < frames.len() {
        frames[index + 1].monotonic_ms
    } else {
        duration_ms.max(current)
    };
    end.saturating_sub(current).max(1)
}

fn encode_apng(
    dir: &Path,
    frames: &[FrameEntry],
    duration_ms: u64,
    output: &Path,
) -> Result<(), BackendError> {
    let mut first_ihdr: Option<Vec<u8>> = None;
    let mut data: Vec<Vec<u8>> = Vec::with_capacity(frames.len());
    for entry in frames {
        let path = dir.join(&entry.file);
        let bytes = std::fs::read(&path)
            .map_err(|error| io_error(&format!("recording: read {}", path.display()), error))?;
        let (ihdr, idat) = png_chunks(&bytes)
            .map_err(|error| io_error(&format!("recording: parse {}", path.display()), error))?;
        match &first_ihdr {
            Some(expected) if *expected != ihdr => {
                return Err(BackendError::Error {
                    code: ErrorCode::RenderIo,
                    detail: format!(
                        "recording: frame {} has a different PNG header than frame 1",
                        entry.index
                    ),
                });
            }
            None => first_ihdr = Some(ihdr),
            _ => {}
        }
        data.push(idat);
    }
    let ihdr = first_ihdr.ok_or_else(|| BackendError::Error {
        code: ErrorCode::NoFreshFrame,
        detail: "recording: apng needs at least one frame".to_string(),
    })?;
    let tmp = output.with_extension("apng.tmp");
    let file = File::create(&tmp)
        .map_err(|error| io_error(&format!("recording: create {}", tmp.display()), error))?;
    let mut out = std::io::BufWriter::new(file);
    out.write_all(&PNG_SIGNATURE)
        .map_err(|error| io_error("recording: write APNG signature", error))?;
    write_chunk(&mut out, b"IHDR", &ihdr)
        .map_err(|error| io_error("recording: write APNG IHDR", error))?;
    let mut actl = Vec::with_capacity(8);
    actl.extend_from_slice(&(frames.len() as u32).to_be_bytes());
    actl.extend_from_slice(&0u32.to_be_bytes());
    write_chunk(&mut out, b"acTL", &actl)
        .map_err(|error| io_error("recording: write APNG acTL", error))?;
    let mut sequence: u32 = 0;
    for (index, (entry, idat)) in frames.iter().zip(data.iter()).enumerate() {
        let delay = frame_delay_ms(frames, index, duration_ms).min(65535) as u16;
        let mut fctl = Vec::with_capacity(26);
        fctl.extend_from_slice(&sequence.to_be_bytes());
        fctl.extend_from_slice(&entry.width.to_be_bytes());
        fctl.extend_from_slice(&entry.height.to_be_bytes());
        fctl.extend_from_slice(&0u32.to_be_bytes());
        fctl.extend_from_slice(&0u32.to_be_bytes());
        fctl.extend_from_slice(&delay.to_be_bytes());
        fctl.extend_from_slice(&1000u16.to_be_bytes());
        fctl.push(0);
        fctl.push(0);
        sequence = sequence.wrapping_add(1);
        write_chunk(&mut out, b"fcTL", &fctl)
            .map_err(|error| io_error("recording: write APNG fcTL", error))?;
        if index == 0 {
            write_chunk(&mut out, b"IDAT", idat)
                .map_err(|error| io_error("recording: write APNG IDAT", error))?;
        } else {
            let mut fdat = Vec::with_capacity(4 + idat.len());
            fdat.extend_from_slice(&sequence.to_be_bytes());
            fdat.extend_from_slice(idat);
            sequence = sequence.wrapping_add(1);
            write_chunk(&mut out, b"fdAT", &fdat)
                .map_err(|error| io_error("recording: write APNG fdAT", error))?;
        }
    }
    write_chunk(&mut out, b"IEND", &[])
        .map_err(|error| io_error("recording: write APNG IEND", error))?;
    out.flush()
        .map_err(|error| io_error("recording: flush APNG", error))?;
    drop(out);
    std::fs::rename(&tmp, output).map_err(|error| io_error("recording: finalize APNG", error))?;
    Ok(())
}

fn encode_mp4(
    dir: &Path,
    frames: &[FrameEntry],
    duration_ms: u64,
    output: &Path,
) -> Result<(), BackendError> {
    let Some(ffmpeg) = find_ffmpeg() else {
        return Err(BackendError::unsupported(
            "ffmpeg",
            "mp4 recording needs an `ffmpeg` binary on PATH",
        ));
    };
    let concat_path = dir.join("concat.txt");
    let mut concat = String::new();
    for (index, entry) in frames.iter().enumerate() {
        let delay = frame_delay_ms(frames, index, duration_ms);
        concat.push_str(&format!(
            "file '{}'\nduration {:.6}\n",
            entry.file,
            delay as f64 / 1000.0
        ));
    }
    std::fs::write(&concat_path, concat)
        .map_err(|error| io_error("recording: write ffmpeg concat list", error))?;
    let mut child = Command::new(&ffmpeg)
        .current_dir(dir)
        .args([
            "-y",
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            "concat.txt",
            "-fps_mode",
            "vfr",
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "20",
            "-movflags",
            "+faststart",
        ])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| io_error("recording: spawn ffmpeg", error))?;
    let deadline = Instant::now() + FFMPEG_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&concat_path);
                return Err(BackendError::Failed {
                    code: ErrorCode::Timeout,
                    detail: format!(
                        "ffmpeg did not encode the mp4 within {} ms",
                        FFMPEG_TIMEOUT.as_millis()
                    ),
                });
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&concat_path);
                return Err(io_error("recording: wait for ffmpeg", error));
            }
        }
    }
    let result = child
        .wait_with_output()
        .map_err(|error| io_error("recording: collect ffmpeg output", error))?;
    let _ = std::fs::remove_file(&concat_path);
    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr);
        return Err(BackendError::Error {
            code: ErrorCode::RenderIo,
            detail: format!(
                "recording: ffmpeg exited with {}: {}",
                result.status,
                stderr.trim()
            ),
        });
    }
    if !output.is_file()
        || std::fs::metadata(output)
            .map(|meta| meta.len())
            .unwrap_or(0)
            == 0
    {
        return Err(BackendError::Error {
            code: ErrorCode::RenderIo,
            detail: "recording: ffmpeg reported success but wrote no mp4".to_string(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_options_defaults_and_ranges() {
        let options = parse_record_options(&json!({})).expect("defaults");
        assert_eq!(options.max_fps, 10);
        assert_eq!(options.scale, 0.5);
        assert_eq!(options.format, RecordFormat::Frames);
        assert_eq!(options.max_duration_ms, 120_000);
        assert_eq!(options.max_frames, 3600);
        assert_eq!(options.max_bytes, 256 * 1024 * 1024);
        let custom = parse_record_options(&json!({
            "max_fps": 30,
            "scale": 1.0,
            "format": "apng",
            "max_duration_ms": 5000,
            "max_frames": 100,
            "max_bytes": 123456
        }))
        .expect("custom");
        assert_eq!(custom.max_fps, 30);
        assert_eq!(custom.scale, 1.0);
        assert_eq!(custom.format, RecordFormat::Apng);
        assert_eq!(custom.max_duration_ms, 5000);
        assert_eq!(custom.max_frames, 100);
        assert_eq!(custom.max_bytes, 123456);
        for bad in [
            json!({"max_fps": 0}),
            json!({"max_fps": 31}),
            json!({"max_fps": "10"}),
            json!({"scale": 0.0}),
            json!({"scale": 1.5}),
            json!({"scale": "0.5"}),
            json!({"format": "gif"}),
            json!({"format": 3}),
            json!({"max_duration_ms": 0}),
            json!({"max_frames": 0}),
            json!({"max_bytes": 0}),
        ] {
            let error = parse_record_options(&bad).expect_err("must reject");
            assert_eq!(error.code(), ErrorCode::InvalidArgument, "{bad}");
        }
    }

    #[test]
    fn dropped_counts_skipped_c1_sequences() {
        assert_eq!(dropped_between(10, 11), 0);
        assert_eq!(dropped_between(10, 12), 1);
        assert_eq!(dropped_between(10, 17), 6);
        assert_eq!(dropped_between(10, 10), 0);
    }

    #[test]
    fn limits_report_their_stop_reason() {
        let options = RecordOptions {
            max_duration_ms: 1000,
            max_frames: 3,
            max_bytes: 100,
            ..RecordOptions::default()
        };
        assert_eq!(limit_reason(999, 0, 0, &options, 10), None);
        assert_eq!(
            limit_reason(1000, 0, 0, &options, 10),
            Some("max_duration_ms")
        );
        assert_eq!(limit_reason(0, 3, 0, &options, 10), Some("max_frames"));
        assert_eq!(limit_reason(0, 1, 95, &options, 10), Some("max_bytes"));
        assert_eq!(limit_reason(0, 1, 100, &options, 0), Some("max_bytes"));
        assert_eq!(limit_reason(0, 0, 0, &options, 101), Some("max_bytes"));
        assert_eq!(limit_reason(0, 1, 90, &options, 10), None);
    }

    #[test]
    fn frame_manifest_entries_are_ordered_and_complete() {
        let frames = vec![
            FrameEntry {
                index: 1,
                file: "frames/frame_000001_1000.png".to_string(),
                frame_seq: 42,
                monotonic_ms: 0,
                wall_ms: 1000,
                width: 540,
                height: 1200,
                secure: false,
            },
            FrameEntry {
                index: 2,
                file: "frames/frame_000002_1250.png".to_string(),
                frame_seq: 45,
                monotonic_ms: 250,
                wall_ms: 1250,
                width: 540,
                height: 1200,
                secure: false,
            },
        ];
        let manifest = json!({
            "frames": frames.iter().map(FrameEntry::to_json).collect::<Vec<_>>(),
            "frame_count": frames.len(),
            "dropped": dropped_between(frames[0].frame_seq, frames[1].frame_seq),
            "variable_frame_rate": true,
            "duration_ms": 500,
            "fps": round3(frames.len() as f64 * 1000.0 / 500.0),
        });
        assert_eq!(manifest["frame_count"], 2);
        assert_eq!(manifest["dropped"], 2);
        assert_eq!(manifest["variable_frame_rate"], true);
        assert_eq!(manifest["fps"], 4.0);
        let entries = manifest["frames"].as_array().expect("frames array");
        assert!(entries[0]["monotonic_ms"].as_u64() < entries[1]["monotonic_ms"].as_u64());
        assert!(entries[0]["wall_ms"].as_u64() < entries[1]["wall_ms"].as_u64());
        for entry in entries {
            assert!(entry["frame_seq"].is_u64());
            assert!(entry["monotonic_ms"].is_u64());
            assert!(entry["wall_ms"].is_u64());
            assert!(entry["width"].is_u64());
            assert!(entry["height"].is_u64());
        }
    }

    #[test]
    fn ffmpeg_lookup_honours_path() {
        let dir = std::env::temp_dir().join(format!(
            "acos-record-ffmpeg-{}-{}",
            std::process::id(),
            next_wall_ms()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).expect("empty dir");
        assert!(find_ffmpeg_in(empty.as_os_str()).is_none());
        let tool = empty.join("ffmpeg");
        std::fs::write(&tool, b"#!/bin/sh\nexit 0\n").expect("write fake ffmpeg");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake ffmpeg");
        assert_eq!(find_ffmpeg_in(empty.as_os_str()), Some(tool));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn next_wall_ms() -> u64 {
        now_wall_ms()
    }
}
