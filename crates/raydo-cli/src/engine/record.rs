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

use raydo_art::live_view::{TYPE_EVENT, TYPE_FRAME, TYPE_HELLO};
use raydo_protocol::ErrorCode;
use raydo_verify::BackendError;
use serde_json::{json, Value};

pub const DEFAULT_MAX_FPS: u32 = 10;
pub const MAX_FPS_CAP: u32 = 30;
pub const DEFAULT_SCALE: f32 = 0.5;
pub const MAX_DURATION_MS_CAP: u64 = 120_000;
pub const MAX_FRAMES_CAP: u64 = 3600;
pub const MAX_BYTES_CAP: u64 = 256 * 1024 * 1024;
pub const DEFAULT_MAX_DURATION_MS: u64 = MAX_DURATION_MS_CAP;
pub const DEFAULT_MAX_FRAMES: u64 = MAX_FRAMES_CAP;
pub const DEFAULT_MAX_BYTES: u64 = MAX_BYTES_CAP;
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
        if ms > MAX_DURATION_MS_CAP {
            return Err(invalid(
                "max_duration_ms",
                format!("must be in 1..={MAX_DURATION_MS_CAP} (maximum hard cap)"),
            ));
        }
        options.max_duration_ms = ms;
    }
    if let Some(value) = args.get("max_frames").filter(|value| !value.is_null()) {
        let frames = value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid("max_frames", "must be an integer > 0"))?;
        if frames > MAX_FRAMES_CAP {
            return Err(invalid(
                "max_frames",
                format!("must be in 1..={MAX_FRAMES_CAP} (maximum hard cap)"),
            ));
        }
        options.max_frames = frames;
    }
    if let Some(value) = args.get("max_bytes").filter(|value| !value.is_null()) {
        let bytes = value
            .as_u64()
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid("max_bytes", "must be an integer > 0"))?;
        if bytes > MAX_BYTES_CAP {
            return Err(invalid(
                "max_bytes",
                format!("must be in 1..={MAX_BYTES_CAP} (maximum hard cap)"),
            ));
        }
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

/// Stored buffers between two recorded frames that no recorded frame shows. The
/// stream `seq` also counts pictures that changed with no new buffer.
fn dropped_between(previous_generation: u64, next_generation: u64) -> u64 {
    next_generation.saturating_sub(previous_generation.saturating_add(1))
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
    cancel: AtomicBool,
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
            "v": raydo_art::live_view::PROTOCOL_VERSION,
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
            cancel: AtomicBool::new(false),
            snapshot: Mutex::new(SharedSnapshot {
                frames: 0,
                dropped: 0,
                bytes: 0,
                width: 0,
                height: 0,
                last_seq: None,
            }),
        });
        let shared_wait = Arc::clone(&shared);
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
            .name("raydo-record".to_string())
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
        let first_frame_deadline = Instant::now() + Duration::from_secs(5);
        let (first_frames, first_width, first_height) = loop {
            let (frames, width, height) = {
                let snapshot = shared_wait
                    .snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                (snapshot.frames, snapshot.width, snapshot.height)
            };
            if frames > 0 {
                break (frames, width, height);
            }
            let finished = self
                .active
                .as_ref()
                .and_then(|active| active.join.as_ref())
                .is_some_and(JoinHandle::is_finished);
            if finished || Instant::now() >= first_frame_deadline {
                if let Some(mut active) = self.active.take() {
                    active.shared.cancel.store(true, Ordering::Release);
                    active.shared.stop.store(true, Ordering::Release);
                    if let Some(join) = active.join.take() {
                        let _ = join.join();
                    }
                }
                return Err(BackendError::Failed {
                    code: ErrorCode::Timeout,
                    detail: format!(
                        "record start: no frame arrived from the live-view stream within 5 s ({}); the recording did not capture the screen",
                        abs_dir.display()
                    ),
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let first_duration_ms = started.elapsed().as_millis() as u64;
        let first_fps = if first_duration_ms > 0 {
            round3(first_frames as f64 * 1000.0 / first_duration_ms as f64)
        } else {
            0.0
        };
        Ok(json!({
            "recording_id": recording_id,
            "active": true,
            "session_id": session_id,
            "frames": first_frames,
            "dropped": 0,
            "duration_ms": first_duration_ms,
            "fps": first_fps,
            "actual_fps": first_fps,
            "variable_frame_rate": true,
            "bytes": 0,
            "width": first_width,
            "height": first_height,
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
            active.shared.cancel.store(true, Ordering::Release);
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
        let mut last_generation: Option<u64> = None;
        let mut width: u32 = 0;
        let mut height: u32 = 0;
        let mut stop_reason = "stream_closed";
        let mut stream_error: Option<String> = None;
        let mut stopping = false;
        let mut drain_deadline: Option<Instant> = None;
        loop {
            let elapsed_ms = self.started.elapsed().as_millis() as u64;
            if self.shared.stop.load(Ordering::Acquire) && !stopping {
                if self.shared.cancel.load(Ordering::Acquire) {
                    stop_reason = "stopped";
                    break;
                }
                stopping = true;
                drain_deadline = Some(Instant::now() + Duration::from_millis(300));
            }
            if stopping {
                if self.shared.cancel.load(Ordering::Acquire)
                    || drain_deadline.is_some_and(|deadline| Instant::now() >= deadline)
                {
                    stop_reason = "stopped";
                    break;
                }
            } else if let Some(reason) = limit_reason(
                elapsed_ms,
                frames.len() as u64,
                bytes_written,
                &self.options,
                0,
            ) {
                stop_reason = reason;
                break;
            }
            let read_wait = if stopping {
                Duration::from_millis(120)
            } else {
                Duration::from_millis(50)
            };
            let message = match reader.read_until(Instant::now() + read_wait) {
                Ok(Some(message)) => message,
                Ok(None) => {
                    continue;
                }
                Err(error) => {
                    if stopping || self.shared.stop.load(Ordering::Acquire) {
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
            let generation = header
                .get("generation")
                .and_then(Value::as_u64)
                .unwrap_or(seq);
            if let Some(previous) = last_generation {
                dropped += dropped_between(previous, generation);
            }
            last_generation = Some(generation);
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
            RecordFormat::Frames => {
                if frames.is_empty() {
                    extra_error = Some(BackendError::Protocol {
                        code: ErrorCode::NoFreshFrame,
                        detail:
                            "recording produced 0 frames; frames cannot be stopped without frames"
                                .to_string(),
                        hint: None,
                        details: Some(json!({
                            "recording_id": self.id,
                            "dir": self.dir.display().to_string(),
                            "manifest_path": self.manifest_path.display().to_string(),
                        })),
                    });
                }
            }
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
                    match encode_mp4(
                        &self.dir,
                        &frames,
                        duration_ms,
                        &self.mp4_path,
                        &self.shared.cancel,
                    ) {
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
            "dropped_note": "observed C1 buffer generation gaps between recorded frames; drops after the last received frame are not observable from the stream",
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

fn png_size(ihdr: &[u8]) -> Option<(u32, u32)> {
    if ihdr.len() < 8 {
        return None;
    }
    let width = u32::from_be_bytes([ihdr[0], ihdr[1], ihdr[2], ihdr[3]]);
    let height = u32::from_be_bytes([ihdr[4], ihdr[5], ihdr[6], ihdr[7]]);
    Some((width, height))
}

fn encode_apng(
    dir: &Path,
    frames: &[FrameEntry],
    duration_ms: u64,
    output: &Path,
) -> Result<(), BackendError> {
    let mut first_ihdr: Option<Vec<u8>> = None;
    let mut first_size: Option<(u32, u32)> = None;
    let mut data: Vec<Vec<u8>> = Vec::with_capacity(frames.len());
    for entry in frames {
        let path = dir.join(&entry.file);
        let bytes = std::fs::read(&path)
            .map_err(|error| io_error(&format!("recording: read {}", path.display()), error))?;
        let (ihdr, idat) = png_chunks(&bytes)
            .map_err(|error| io_error(&format!("recording: parse {}", path.display()), error))?;
        let size = png_size(&ihdr);
        match &first_ihdr {
            Some(expected) if *expected != ihdr => {
                let (fw, fh) = first_size.unwrap_or((0, 0));
                let (w, h) = size.unwrap_or((0, 0));
                return Err(BackendError::Error {
                    code: ErrorCode::RenderIo,
                    detail: format!(
                        "recording: frame {} is {}x{} but frame 1 is {}x{}; APNG requires one frame size, so the APNG was not encoded (PNG frames and manifest were kept; use format frames or mp4 for size changes)",
                        entry.index, w, h, fw, fh
                    ),
                });
            }
            None => {
                first_ihdr = Some(ihdr);
                first_size = size;
            }
            _ => {}
        }
        data.push(idat);
    }
    let ihdr = first_ihdr.ok_or_else(|| BackendError::Error {
        code: ErrorCode::NoFreshFrame,
        detail: "recording: apng needs at least one frame".to_string(),
    })?;
    let tmp = output.with_extension("apng.tmp");
    let result = (|| -> Result<(), BackendError> {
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
        std::fs::rename(&tmp, output)
            .map_err(|error| io_error("recording: finalize APNG", error))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn concat_list(frames: &[FrameEntry], duration_ms: u64) -> String {
    let mut concat = String::new();
    for (index, entry) in frames.iter().enumerate() {
        let delay = frame_delay_ms(frames, index, duration_ms);
        concat.push_str(&format!(
            "file '{}'\nduration {:.6}\n",
            entry.file,
            delay as f64 / 1000.0
        ));
    }
    if let Some(last) = frames.last() {
        concat.push_str(&format!("file '{}'\n", last.file));
    }
    concat
}

fn encode_mp4(
    dir: &Path,
    frames: &[FrameEntry],
    duration_ms: u64,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<(), BackendError> {
    let Some(ffmpeg) = find_ffmpeg() else {
        return Err(BackendError::unsupported(
            "ffmpeg",
            "mp4 recording needs an `ffmpeg` binary on PATH",
        ));
    };
    encode_mp4_at(&ffmpeg, dir, frames, duration_ms, output, cancel)
}

fn encode_mp4_at(
    ffmpeg: &Path,
    dir: &Path,
    frames: &[FrameEntry],
    duration_ms: u64,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<(), BackendError> {
    let concat_path = dir.join("concat.txt");
    std::fs::write(&concat_path, concat_list(frames, duration_ms))
        .map_err(|error| io_error("recording: write ffmpeg concat list", error))?;
    let output_name = output
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("recording.mp4")
        .to_string();
    let mut child = match Command::new(ffmpeg)
        .current_dir(dir)
        .args([
            "-y",
            "-nostdin",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "concat",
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
        .arg(&output_name)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_file(&concat_path);
            return Err(io_error("recording: spawn ffmpeg", error));
        }
    };
    let mut stderr_pipe = child.stderr.take();
    let stderr_reader = std::thread::spawn(move || -> Vec<u8> {
        const MAX_STDERR: usize = 64 * 1024;
        let mut collected = Vec::new();
        if let Some(pipe) = stderr_pipe.as_mut() {
            let mut chunk = [0u8; 8192];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(read) => {
                        if collected.len() < MAX_STDERR {
                            let take = (MAX_STDERR - collected.len()).min(read);
                            collected.extend_from_slice(&chunk[..take]);
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        collected
    });
    let deadline = Instant::now() + FFMPEG_TIMEOUT;
    let status = loop {
        if cancel.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&concat_path);
            let _ = std::fs::remove_file(output);
            return Err(BackendError::Error {
                code: ErrorCode::Internal,
                detail: "recording: mp4 encode cancelled by session close".to_string(),
            });
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&concat_path);
                let _ = std::fs::remove_file(output);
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
                let _ = std::fs::remove_file(output);
                return Err(io_error("recording: wait for ffmpeg", error));
            }
        }
    };
    let stderr = stderr_reader.join().unwrap_or_default();
    let _ = std::fs::remove_file(&concat_path);
    if !status.success() {
        let _ = std::fs::remove_file(output);
        return Err(BackendError::Error {
            code: ErrorCode::RenderIo,
            detail: format!(
                "recording: ffmpeg exited with {}: {}",
                status,
                String::from_utf8_lossy(&stderr).trim()
            ),
        });
    }
    if !output.is_file()
        || std::fs::metadata(output)
            .map(|meta| meta.len())
            .unwrap_or(0)
            == 0
    {
        let _ = std::fs::remove_file(output);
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
        let at_cap = parse_record_options(&json!({
            "max_duration_ms": MAX_DURATION_MS_CAP,
            "max_frames": MAX_FRAMES_CAP,
            "max_bytes": MAX_BYTES_CAP
        }))
        .expect("exact caps accepted");
        assert_eq!(at_cap.max_duration_ms, MAX_DURATION_MS_CAP);
        assert_eq!(at_cap.max_frames, MAX_FRAMES_CAP);
        assert_eq!(at_cap.max_bytes, MAX_BYTES_CAP);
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
            json!({"max_duration_ms": MAX_DURATION_MS_CAP + 1}),
            json!({"max_frames": 0}),
            json!({"max_frames": MAX_FRAMES_CAP + 1}),
            json!({"max_bytes": 0}),
            json!({"max_bytes": MAX_BYTES_CAP + 1}),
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
            "raydo-record-ffmpeg-{}-{}",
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

    fn test_dir(prefix: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("raydo-rec-{prefix}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("test dir");
        dir
    }

    fn frame_entry(
        index: u64,
        file: &str,
        monotonic_ms: u64,
        width: u32,
        height: u32,
    ) -> FrameEntry {
        FrameEntry {
            index,
            file: file.to_string(),
            frame_seq: index,
            monotonic_ms,
            wall_ms: 1000 + index,
            width,
            height,
            secure: false,
        }
    }

    fn fake_ffmpeg(dir: &Path, body: &str) -> PathBuf {
        let path = dir.join("ffmpeg");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write fake ffmpeg");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake ffmpeg");
        path
    }

    fn png_chunk_bytes(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut hasher = crc32fast::Hasher::new();
        hasher.update(kind);
        hasher.update(data);
        out.extend_from_slice(&hasher.finalize().to_be_bytes());
        out
    }

    fn fake_png(width: u32, height: u32) -> Vec<u8> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut out = PNG_SIGNATURE.to_vec();
        out.extend_from_slice(&png_chunk_bytes(b"IHDR", &ihdr));
        out.extend_from_slice(&png_chunk_bytes(b"IDAT", b"z"));
        out.extend_from_slice(&png_chunk_bytes(b"IEND", &[]));
        out
    }

    #[test]
    fn concat_list_repeats_last_file_for_one_frame() {
        let frames = vec![frame_entry(1, "frames/frame_000001_1000.png", 0, 540, 1200)];
        let list = concat_list(&frames, 500);
        assert_eq!(
            list,
            "file 'frames/frame_000001_1000.png'\nduration 0.500000\nfile 'frames/frame_000001_1000.png'\n"
        );
        let two = vec![
            frame_entry(1, "frames/a.png", 0, 540, 1200),
            frame_entry(2, "frames/b.png", 250, 540, 1200),
        ];
        let list = concat_list(&two, 500);
        assert!(list.ends_with("file 'frames/b.png'\n"), "{list}");
        assert_eq!(list.matches("file 'frames/b.png'").count(), 2, "{list}");
        assert_eq!(list.matches("duration ").count(), 2, "{list}");
    }

    #[test]
    fn encode_mp4_drains_large_stderr_and_passes_relative_output() {
        let dir = test_dir("drain");
        std::fs::create_dir_all(dir.join("frames")).expect("frames dir");
        std::fs::write(dir.join("frames/frame_000001_1000.png"), b"png").expect("frame");
        let frames = vec![frame_entry(1, "frames/frame_000001_1000.png", 0, 16, 16)];
        let output = dir.join("recording.mp4");
        let ffmpeg = fake_ffmpeg(
            &dir,
            r#"printf '%s\n' "$@" > args.txt
cp concat.txt concat.copy
i=0
while [ "$i" -lt 6000 ]; do printf '%200s\n' x >&2; i=$((i + 1)); done
printf 'fake-mp4' > recording.mp4
exit 0"#,
        );
        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        encode_mp4_at(&ffmpeg, &dir, &frames, 500, &output, &cancel).expect("encode drains stderr");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "encode took too long: {:?}",
            started.elapsed()
        );
        let args = std::fs::read_to_string(dir.join("args.txt")).expect("args");
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(args.last().copied(), Some("recording.mp4"));
        assert!(!args.contains(&"-safe"), "{args:?}");
        let concat = std::fs::read_to_string(dir.join("concat.copy")).expect("concat copy");
        assert!(
            concat.ends_with("file 'frames/frame_000001_1000.png'\n"),
            "{concat}"
        );
        assert!(output.is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encode_mp4_cancel_kills_ffmpeg_and_removes_partial_outputs() {
        let dir = test_dir("cancel");
        std::fs::create_dir_all(dir.join("frames")).expect("frames dir");
        std::fs::write(dir.join("frames/frame_000001_1000.png"), b"png").expect("frame");
        let ffmpeg = fake_ffmpeg(
            &dir,
            r#"printf 'partial' > recording.mp4
printf '%s\n' "$$" > ffmpeg.pid
: > started.flag
exec sleep 30"#,
        );
        let output = dir.join("recording.mp4");
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_thread = Arc::clone(&cancel);
        let thread_dir = dir.clone();
        let thread_output = output.clone();
        let thread_ffmpeg = ffmpeg.clone();
        let handle = std::thread::spawn(move || {
            let frames = vec![frame_entry(1, "frames/frame_000001_1000.png", 0, 16, 16)];
            encode_mp4_at(
                &thread_ffmpeg,
                &thread_dir,
                &frames,
                500,
                &thread_output,
                &cancel_thread,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !dir.join("started.flag").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            dir.join("started.flag").exists(),
            "fake ffmpeg did not start"
        );
        let cancel_started = Instant::now();
        cancel.store(true, Ordering::Release);
        let result = handle.join().expect("encode thread");
        assert!(
            cancel_started.elapsed() < Duration::from_secs(2),
            "cancel took {:?}",
            cancel_started.elapsed()
        );
        let error = result.expect_err("cancelled encode must fail");
        assert!(
            error.to_protocol_error().message.contains("cancelled"),
            "{error:?}"
        );
        assert!(!output.exists(), "partial output must be removed");
        assert!(
            !dir.join("concat.txt").exists(),
            "concat list must be removed"
        );
        let pid = std::fs::read_to_string(dir.join("ffmpeg.pid"))
            .expect("pid file")
            .trim()
            .to_string();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Path::new(&format!("/proc/{pid}")).exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists(),
            "fake ffmpeg pid {pid} still alive"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encode_apng_rejects_size_change_and_keeps_frames() {
        let dir = test_dir("apng-size");
        std::fs::create_dir_all(dir.join("frames")).expect("frames dir");
        std::fs::write(dir.join("frames/frame_000001_1000.png"), fake_png(8, 8)).expect("png1");
        std::fs::write(dir.join("frames/frame_000002_1250.png"), fake_png(16, 16)).expect("png2");
        let frames = vec![
            frame_entry(1, "frames/frame_000001_1000.png", 0, 8, 8),
            frame_entry(2, "frames/frame_000002_1250.png", 250, 16, 16),
        ];
        let output = dir.join("recording.apng");
        let error = encode_apng(&dir, &frames, 500, &output).expect_err("size change must fail");
        let message = error.to_protocol_error().message;
        assert!(
            message.contains("APNG requires one frame size"),
            "{message}"
        );
        assert!(message.contains("8x8"), "{message}");
        assert!(message.contains("16x16"), "{message}");
        assert!(dir.join("frames/frame_000001_1000.png").exists());
        assert!(dir.join("frames/frame_000002_1250.png").exists());
        assert!(!output.exists());
        assert!(!dir.join("recording.apng.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn encode_apng_removes_tmp_on_write_failure() {
        let dir = test_dir("apng-tmp");
        std::fs::create_dir_all(dir.join("frames")).expect("frames dir");
        std::fs::write(dir.join("frames/frame_000001_1000.png"), fake_png(8, 8)).expect("png");
        let frames = vec![frame_entry(1, "frames/frame_000001_1000.png", 0, 8, 8)];
        let output = dir.join("recording.apng");
        std::fs::create_dir_all(&output).expect("block rename with a directory");
        let error = encode_apng(&dir, &frames, 500, &output).expect_err("rename must fail");
        assert_eq!(error.code(), ErrorCode::RenderIo);
        assert!(dir.join("frames/frame_000001_1000.png").exists());
        assert!(
            !dir.join("recording.apng.tmp").exists(),
            "apng temporary file must be removed on error"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn fake_producer(
        socket: &Path,
        frames: Vec<(u64, Vec<u8>, u64)>,
    ) -> std::thread::JoinHandle<()> {
        use std::io::BufRead;
        let listener = std::os::unix::net::UnixListener::bind(socket).expect("bind producer");
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept recorder");
            let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            let mut writer = stream;
            let hello = json!({
                "v": 1,
                "session": 1,
                "display": {"w": 1080, "h": 2400},
                "format": "png",
                "scale": 0.5
            });
            writer
                .write_all(&raydo_art::live_view::frame_message(
                    TYPE_HELLO,
                    hello.to_string().as_bytes(),
                ))
                .expect("write hello");
            for (seq, image, delay_ms) in frames {
                if delay_ms > 0 {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                }
                let header = json!({
                    "seq": seq,
                    "generation": seq,
                    "w": 540,
                    "h": 1200,
                    "format": "png",
                    "ts_ms": 1000 + seq,
                    "secure": false
                });
                let mut payload = header.to_string().into_bytes();
                payload.push(b'\n');
                payload.extend_from_slice(&image);
                writer
                    .write_all(&raydo_art::live_view::frame_message(TYPE_FRAME, &payload))
                    .expect("write frame");
                writer.flush().expect("flush frame");
            }
            std::thread::sleep(Duration::from_millis(300));
        })
    }

    #[test]
    fn start_waits_for_first_frame_before_returning() {
        let dir = test_dir("start-wait");
        let socket = dir.join("view.sock");
        let producer = fake_producer(&socket, vec![(1, vec![b'a'; 4], 150)]);
        let artifacts = dir.join("artifacts");
        let mut recorder = SessionRecorder::default();
        let started = Instant::now();
        let start = recorder
            .start(
                &json!({"action": "start", "format": "frames"}),
                Some(&socket),
                &artifacts,
                "sess",
            )
            .expect("start waits for first frame");
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "start returned before the delayed first frame: {:?}",
            started.elapsed()
        );
        assert!(start["frames"].as_u64().unwrap_or(0) >= 1, "{start}");
        let stop = recorder.stop().expect("stop");
        assert_eq!(stop["frames"], 1, "{stop}");
        producer.join().expect("producer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_waits_the_full_drain_deadline_for_a_late_frame() {
        let dir = test_dir("stop-late-drain");
        let socket = dir.join("view.sock");
        let producer = fake_producer(
            &socket,
            vec![(1, vec![b'a'; 4], 0), (2, vec![b'b'; 4], 160)],
        );
        let artifacts = dir.join("artifacts");
        let mut recorder = SessionRecorder::default();
        recorder
            .start(
                &json!({"action": "start", "format": "frames"}),
                Some(&socket),
                &artifacts,
                "sess",
            )
            .expect("start");
        let stop = recorder.stop().expect("stop");
        assert_eq!(
            stop["frames"], 2,
            "stop must drain until the 300 ms deadline: {stop}"
        );
        assert_eq!(stop["stop_reason"], "stopped", "{stop}");
        producer.join().expect("producer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stop_drains_frames_that_arrive_after_stop_request() {
        let dir = test_dir("stop-drain");
        let socket = dir.join("view.sock");
        let producer = fake_producer(&socket, vec![(1, vec![b'a'; 4], 0), (2, vec![b'b'; 4], 40)]);
        let artifacts = dir.join("artifacts");
        let mut recorder = SessionRecorder::default();
        recorder
            .start(
                &json!({"action": "start", "format": "frames"}),
                Some(&socket),
                &artifacts,
                "sess",
            )
            .expect("start");
        let stop = recorder.stop().expect("stop");
        assert_eq!(
            stop["frames"], 2,
            "stop must drain queued/pending frames: {stop}"
        );
        assert_eq!(stop["stop_reason"], "stopped", "{stop}");
        producer.join().expect("producer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dropped_does_not_count_a_frame_rejected_on_max_bytes() {
        let dir = test_dir("dropped");
        let socket = dir.join("view.sock");
        let producer = fake_producer(
            &socket,
            vec![(5, vec![b'a'; 4], 0), (8, vec![b'b'; 100], 20)],
        );
        let artifacts = dir.join("artifacts");
        let mut recorder = SessionRecorder::default();
        recorder
            .start(
                &json!({"action": "start", "format": "frames", "max_bytes": 10}),
                Some(&socket),
                &artifacts,
                "sess",
            )
            .expect("start");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = recorder.status().expect("status");
            if status["active"] == false || Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let result = recorder.stop().expect("stop");
        assert_eq!(result["frames"], 1, "{result}");
        assert_eq!(result["dropped"], 0, "{result}");
        assert_eq!(result["stop_reason"], "max_bytes", "{result}");
        producer.join().expect("producer");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
