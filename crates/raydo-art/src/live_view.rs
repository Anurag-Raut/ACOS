//! Live view, producer side (VIEW1a): protocol v1 on a per-session Unix socket.
//!
//! A live ART session can stream its screen and an action/event feed to any
//! number of local viewers (a browser hub, a probe script). The owner decision
//! is ADR-0027: frames stream **only while a viewer is connected**, never force
//! a present, never change `frame_seq`/`generation`/damage, never block the
//! compositor or an agent command.
//!
//! The wire protocol is documented in `docs/LIVE_VIEW.md` and is a contract with
//! the separate consumer track (VIEW1b). In one paragraph:
//!
//! * client → server: one JSON line
//!   `{"v":1,"subscribe":{"frames":true,"events":true,"max_fps":15,
//!   "scale":0.5,"format":"jpeg"}}`;
//! * server → client: `4-byte big-endian length (type + payload)`, one type
//!   byte, then the payload. `H` = hello JSON, `F` = a JSON header line
//!   terminated by `\n` immediately followed by the encoded image bytes,
//!   `E` = one event JSON.
//!
//! ## Cost model (hard rules)
//!
//! * **No subscriber**: [`LiveView::tick`] performs one atomic load and
//!   returns. No lock, no copy, no encode, no allocation. (The launcher's tap
//!   thread also blocks on a condvar between probe wakes, so an idle session
//!   with no viewer costs one atomic load per probe sample and nothing else.)
//! * **With a subscriber**: on a *new* composited frame (the source reports a
//!   `seq` newer than the last one tapped) the frame is box-filtered down to
//!   `scale` and stored in a single "latest" slot under a short lock; a writer
//!   thread is signalled. The writer drops intermediate frames (latest wins),
//!   rate-limits to `max_fps`, and writes to each subscriber with non-blocking
//!   sends — a viewer that cannot keep up is disconnected, never back-pressured.
//! * Events go through a bounded queue that drops the oldest when full.
//!
//! The module is deliberately independent of the compositor: [`SourceFrame`] is
//! plain RGBA, so the tests drive the whole protocol with a synthetic source and
//! a real Unix socket.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Protocol version this producer speaks.
pub const PROTOCOL_VERSION: u32 = 1;
/// Message type: hello JSON.
pub const TYPE_HELLO: u8 = b'H';
/// Message type: frame (JSON header line + image bytes).
pub const TYPE_FRAME: u8 = b'F';
/// Message type: event JSON.
pub const TYPE_EVENT: u8 = b'E';
/// Subscribers a session serves at once (the oldest is dropped when a fifth
/// connects, so a viewer that reconnects is never locked out).
pub const MAX_SUBSCRIBERS: usize = 4;
/// Largest subscribe line accepted from a client.
pub const MAX_SUBSCRIBE_LINE: usize = 4096;
/// Subscribe lines served at once. A connection beyond this cap is closed
/// immediately instead of getting a thread, so a hostile local peer cannot
/// exhaust the host's threads by holding the socket without a newline.
pub const MAX_SUBSCRIBE_THREADS: usize = 8;
/// Total time to send the subscribe line — **one** deadline for the whole line,
/// not a per-read timeout, so a byte-at-a-time peer cannot hold a slot forever.
pub const SUBSCRIBE_DEADLINE: Duration = Duration::from_secs(5);
/// Bytes queued for a subscriber that is not reading right now. Beyond this the
/// subscriber is dropped (the producer never blocks on a viewer).
pub const MAX_QUEUED_BYTES: usize = 8 * 1024 * 1024;
/// The mode the view socket file is given right after `bind` (see
/// [`bind_private`]): owner read/write only.
pub const SOCKET_MODE: libc::mode_t = 0o600;
/// Largest message this producer will ever emit (a guard for consumers).
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Default frame rate cap.
pub const DEFAULT_MAX_FPS: u32 = 15;
/// Default image format: **PNG**.
///
/// Measured on this host at scale 0.5 (540x1200), producer-side encoder clock,
/// 2026-11-14: PNG (fast deflate + adaptive filter) costs 1.1-1.3 ms and
/// 20-54 KB per frame; JPEG q75 costs 9.4-11.6 ms and 23-38 KB. PNG is 8-9x
/// cheaper in CPU (which is the scarce resource: the encoder shares the host
/// with the real guest) and smaller on a flat UI screen, and it is lossless so
/// half-resolution text is exactly the framework's pixels. `jpeg` stays
/// selectable per subscriber / `RAYDO_VIEW_FORMAT`; it wins on bytes for
/// image-heavy screens. See `docs/LIVE_VIEW.md` §7.
pub const DEFAULT_FORMAT: FrameFormat = FrameFormat::Png;
/// Default downscale factor (half resolution: 1080x2400 → 540x1200).
pub const DEFAULT_SCALE: f32 = 0.5;
/// Default JPEG quality (readable UI text at scale 0.5).
pub const DEFAULT_JPEG_QUALITY: u8 = 75;
/// Events buffered before the oldest is dropped.
pub const EVENT_QUEUE: usize = 64;
/// Text in an event is always truncated to this many characters.
pub const EVENT_TEXT_CHARS: usize = 64;
/// What a masked (password-field) text is replaced with.
pub const MASKED_TEXT: &str = "[masked]";

/// Image format of the frame stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameFormat {
    /// JPEG (lossy; smaller than PNG on image-heavy screens, ~8x the encoder
    /// CPU). Selectable per subscriber, not the default (see
    /// [`DEFAULT_FORMAT`]).
    Jpeg,
    /// PNG (lossless).
    Png,
}

impl FrameFormat {
    /// Wire name (`"jpeg"` | `"png"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
        }
    }

    /// Parse a wire name.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            _ => None,
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::Jpeg => 1,
            Self::Png => 2,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Jpeg),
            2 => Some(Self::Png),
            _ => None,
        }
    }
}

/// Stream configuration. `None` fields are decided by the **first** subscriber's
/// `subscribe` request (so a viewer that asks for PNG gets PNG when it is alone),
/// and a later subscriber is told the active values in its hello.
#[derive(Clone, Debug)]
pub struct LiveViewConfig {
    /// Frame image format; `None` = the first subscriber's choice (jpeg default).
    pub format: Option<FrameFormat>,
    /// Downscale factor `0.1..=1.0`; `None` = the first subscriber's choice.
    pub scale: Option<f32>,
    /// Frames per second cap `1..=30`; `None` = the first subscriber's choice.
    pub max_fps: Option<u32>,
    /// JPEG quality (ignored for PNG).
    pub jpeg_quality: u8,
    /// Whether this session has an installed `CATEGORY_HOME` activity.
    pub has_home: Option<bool>,
}

impl Default for LiveViewConfig {
    fn default() -> Self {
        Self {
            format: None,
            scale: None,
            max_fps: None,
            jpeg_quality: DEFAULT_JPEG_QUALITY,
            has_home: None,
        }
    }
}

impl LiveViewConfig {
    /// Read the launcher's defaults from `RAYDO_VIEW_FORMAT`, `RAYDO_VIEW_SCALE`
    /// and `RAYDO_VIEW_MAX_FPS` (all optional; a bad value is ignored, never a
    /// failure — a viewer must never be able to break a session).
    #[must_use]
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Ok(text) = std::env::var("RAYDO_VIEW_FORMAT") {
            if let Some(format) = FrameFormat::parse(&text) {
                config.format = Some(format);
            }
        }
        if let Ok(text) = std::env::var("RAYDO_VIEW_SCALE") {
            if let Ok(scale) = text.trim().parse::<f32>() {
                if scale > 0.0 && scale <= 1.0 {
                    config.scale = Some(scale);
                }
            }
        }
        if let Ok(text) = std::env::var("RAYDO_VIEW_MAX_FPS") {
            if let Ok(fps) = text.trim().parse::<u32>() {
                if fps > 0 && fps <= 30 {
                    config.max_fps = Some(fps);
                }
            }
        }
        if let Ok(text) = std::env::var("RAYDO_VIEW_JPEG_QUALITY") {
            if let Ok(q) = text.trim().parse::<u8>() {
                if (20..=95).contains(&q) {
                    config.jpeg_quality = q;
                }
            }
        }
        config
    }
}

/// One composited frame handed over by the launcher's frame source.
///
/// `seq` must advance for every new picture the compositor can show (it is the
/// C1 composite revision); the tap only copies a frame whose `seq` is newer than the one
/// it already tapped, so an unchanged screen costs nothing.
pub struct SourceFrame {
    /// Monotonic frame id (C1 `composite_revision`).
    pub seq: u64,
    /// The C1 store counter at the capture.
    pub generation: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Row stride in **pixels** (the buffer may be padded).
    pub stride: u32,
    /// Premultiplied RGBA8 pixels, `stride * height * 4` bytes.
    pub rgba: Vec<u8>,
    /// `true` when a `FLAG_SECURE` window is on screen: the pixels are a blank
    /// placeholder, never the app's content (the `F` header repeats it).
    pub secure: bool,
}

/// Counters for the cost rules and the acceptance measurements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveViewStats {
    /// Tap calls (one per probe wake / poll tick).
    pub ticks: u64,
    /// Tap calls that actually asked the source for a frame. With no subscriber
    /// this must stay 0 — that is the "one atomic load and nothing else" rule.
    pub source_calls: u64,
    /// Frames the source produced and were downscaled into the slot.
    pub frames_captured: u64,
    /// Frames encoded and written to the subscribers.
    pub encodes: u64,
    /// Total time spent encoding (microseconds).
    pub encode_us_total: u64,
    /// Total bytes of encoded images.
    pub encode_bytes_total: u64,
    /// Frames written to at least one subscriber.
    pub frames_sent: u64,
    /// Events written to at least one subscriber.
    pub events_sent: u64,
    /// Events dropped because the queue was full.
    pub events_dropped: u64,
    /// Subscribers disconnected for not keeping up.
    pub subscribers_dropped: u64,
    /// Frames superseded in the slot before they were encoded (latest wins).
    pub frames_dropped_latest: u64,
    /// Taps skipped by the capture rate gate.
    pub captures_rate_limited: u64,
    /// Microseconds spent in the last encode.
    pub last_encode_us: u64,
    /// Bytes of the last encoded image.
    pub last_encode_bytes: u64,
    /// Subscribers currently attached.
    pub subscribers: u64,
}

impl LiveViewStats {
    /// Mean encode time per encoded frame in milliseconds.
    #[must_use]
    pub fn mean_encode_ms(&self) -> f64 {
        if self.encodes == 0 {
            0.0
        } else {
            self.encode_us_total as f64 / self.encodes as f64 / 1000.0
        }
    }

    /// Mean encoded image size in bytes.
    #[must_use]
    pub fn mean_bytes(&self) -> f64 {
        if self.encodes == 0 {
            0.0
        } else {
            self.encode_bytes_total as f64 / self.encodes as f64
        }
    }
}

/// The condvar the tap thread waits on between frames.
///
/// The launcher implements it on top of the condvar the guest's own probe
/// samples already signal, so the tap adds no polling of its own: an unviewed
/// session has no tap thread at all, and a viewed one wakes on real frames.
pub trait FrameWake: Send + Sync {
    /// Wait until the next wake or `timeout`.
    fn wait(&self, timeout: Duration);
}

/// A frame downscaled and waiting for the encoder ("latest wins").
struct Slot {
    seq: u64,
    generation: u64,
    /// Attachment epoch, read before the capture scale.
    epoch: u64,
    width: u32,
    height: u32,
    ts_ms: u64,
    rgba: Vec<u8>,
    /// The source frame was a blank `FLAG_SECURE` placeholder.
    secure: bool,
}

/// One connected viewer.
struct Subscriber {
    stream: UnixStream,
    wants_frames: bool,
    wants_events: bool,
    /// Message bytes queued for this viewer and not yet written.
    pending: Vec<u8>,
    /// How much of [`Self::pending`] has been written already.
    offset: usize,
}

impl Subscriber {
    fn new(stream: UnixStream, wants_frames: bool, wants_events: bool) -> Self {
        Self {
            stream,
            wants_frames,
            wants_events,
            pending: Vec::new(),
            offset: 0,
        }
    }

    /// Queue one message and try to write what the socket takes.
    ///
    /// The socket is non-blocking, so a partial write is **not** a dead viewer:
    /// the unwritten tail stays queued at `offset` and the next flush continues
    /// it (a frame larger than `SO_SNDBUF`, ~208 KB, would otherwise never be
    /// delivered). Only a real write error, a `WriteZero`, or crossing
    /// [`MAX_QUEUED_BYTES`] drops the subscriber, and the producer never blocks.
    fn send(&mut self, message: &[u8]) -> io::Result<()> {
        self.pending.extend_from_slice(message);
        if self.pending.len() - self.offset > MAX_QUEUED_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the subscriber is too far behind",
            ));
        }
        self.flush()
    }

    /// `true` once the peer has closed its end of the Unix socket (even while
    /// the screen is idle and we are not writing frames).
    fn is_peer_closed(&self) -> bool {
        use std::os::unix::io::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: self.stream.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            return false;
        }
        (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
    }

    /// Write as much of the queue as the socket accepts right now.
    fn flush(&mut self) -> io::Result<()> {
        while self.offset < self.pending.len() {
            match self.stream.write(&self.pending[self.offset..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "the subscriber closed the connection",
                    ))
                }
                Ok(n) => self.offset += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            }
        }
        if self.offset == self.pending.len() {
            self.pending.clear();
            self.offset = 0;
        }
        Ok(())
    }

    /// Bytes queued but not yet written.
    fn queued(&self) -> usize {
        self.pending.len() - self.offset
    }
}

struct Inner {
    config: LiveViewConfig,
    display: (u32, u32),
    session_pid: u32,
    /// Serializes `attach()` so empty-subscriber resets and config selection never race.
    attach_lock: Mutex<()>,
    /// Incremented on every `attach()` so `live_view_source` re-emits the current
    /// frame immediately on an idle screen.
    attach_epoch: Arc<AtomicU64>,
    /// The values the stream is actually using (fixed by the first subscriber).
    active_format: AtomicU32,
    active_scale: AtomicU32,
    active_max_fps: AtomicU32,
    subscribers: Mutex<Vec<Subscriber>>,
    subscriber_count: AtomicUsize,
    slot: Mutex<Option<Slot>>,
    last_encoded_seq: AtomicU64,
    events: Mutex<VecDeque<serde_json::Value>>,
    /// Wake for the writer thread (frames, events, subscribers, shutdown).
    wake_lock: Mutex<()>,
    wake: Condvar,
    shutdown: AtomicBool,
    ticks: AtomicU64,
    source_calls: AtomicU64,
    frames_captured: AtomicU64,
    encodes: AtomicU64,
    encode_us_total: AtomicU64,
    encode_bytes_total: AtomicU64,
    frames_sent: AtomicU64,
    events_sent: AtomicU64,
    events_dropped: AtomicU64,
    subscribers_dropped: AtomicU64,
    frames_dropped_latest: AtomicU64,
    /// Taps skipped by the capture rate gate (the encoder would have dropped the
    /// frame anyway: it only sends `max_fps` frames per second).
    captures_rate_limited: AtomicU64,
    /// Millis since `started` at the last capture (the rate gate's clock).
    last_capture_ms: AtomicU64,
    /// Process-local monotonic origin for `last_capture_ms`.
    started: Instant,
    last_encode_us: AtomicU64,
    last_encode_bytes: AtomicU64,
    /// The focus state that decides whether typed input is masked.
    ///
    /// `None` means "not proven safe", which **masks**: masking is the default
    /// and only a tree from the reply of the command being described may
    /// unmask it (see [`LiveView::observe_request`] / [`LiveView::observe_reply`]).
    password_state: Mutex<Option<bool>>,
    /// The focused activity the feed last reported (a change emits an
    /// `activity` event).
    last_activity: Mutex<Option<String>>,
    /// The command the launcher is currently executing. The event feed reports
    /// the *request*'s coordinates/key/text (a reply need not echo them).
    pending_request: Mutex<Option<serde_json::Value>>,
    /// The launcher's frame source (one composite of the C1 state, or `None`
    /// when nothing new landed). Only called while a subscriber exists.
    source: Arc<dyn Fn() -> Option<SourceFrame> + Send + Sync>,
    /// The wake the tap thread blocks on.
    frame_wake: Arc<dyn FrameWake>,
    /// `true` while a tap thread is running (it exists only between the first
    /// subscriber and the last).
    tap_running: AtomicBool,
    /// Subscribe threads currently alive (capped at [`MAX_SUBSCRIBE_THREADS`]).
    subscribe_threads: AtomicUsize,
    /// Connections refused because that cap was reached.
    subscribe_rejected: AtomicU64,
}

impl Inner {
    fn notify(&self) {
        let _guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let guard = self.wake_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self
            .wake
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
    }

    fn format(&self) -> FrameFormat {
        FrameFormat::from_code(self.active_format.load(Ordering::Relaxed) as u8)
            .unwrap_or(DEFAULT_FORMAT)
    }

    fn scale(&self) -> f32 {
        let milli = self.active_scale.load(Ordering::Relaxed);
        if milli == 0 {
            DEFAULT_SCALE
        } else {
            milli as f32 / 1000.0
        }
    }

    fn max_fps(&self) -> u32 {
        let fps = self.active_max_fps.load(Ordering::Relaxed);
        if fps == 0 {
            DEFAULT_MAX_FPS
        } else {
            fps
        }
    }

    fn interval(&self) -> Duration {
        Duration::from_micros(1_000_000 / u64::from(self.max_fps().max(1)))
    }

    /// The first subscriber fixes the stream's format/scale/rate; a request that
    /// arrives later is told the active values instead (one encoder, one shape).
    fn configure_from_request(&self, request: &serde_json::Value) {
        let subscribe = request.get("subscribe").unwrap_or(request);
        if self.active_format.load(Ordering::Acquire) == 0 {
            let requested = subscribe
                .get("format")
                .and_then(|v| v.as_str())
                .and_then(FrameFormat::parse)
                .or(self.config.format)
                .unwrap_or(DEFAULT_FORMAT);
            self.active_format
                .store(u32::from(requested.code()), Ordering::Release);
        }
        if self.active_scale.load(Ordering::Acquire) == 0 {
            let requested = subscribe
                .get("scale")
                .and_then(|v| v.as_f64())
                .map(|v| v as f32)
                .filter(|v| *v > 0.0 && *v <= 1.0)
                .or(self.config.scale)
                .unwrap_or(DEFAULT_SCALE);
            self.active_scale
                .store((requested * 1000.0).round() as u32, Ordering::Release);
        }
        if self.active_max_fps.load(Ordering::Acquire) == 0 {
            let requested = subscribe
                .get("max_fps")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .filter(|v| *v > 0 && *v <= 30)
                .or(self.config.max_fps)
                .unwrap_or(DEFAULT_MAX_FPS);
            self.active_max_fps.store(requested, Ordering::Release);
        }
    }

    fn hello(&self) -> serde_json::Value {
        let (w, h) = self.display;
        let mut doc = serde_json::json!({
            "v": PROTOCOL_VERSION,
            "session": self.session_pid,
            "display": {"w": w, "h": h},
            "format": self.format().as_str(),
            "scale": self.scale(),
        });
        if let Some(has_home) = self.config.has_home {
            doc["has_home"] = serde_json::json!(has_home);
        }
        doc
    }

    fn attach(self: &Arc<Self>, stream: UnixStream, request: &serde_json::Value) -> io::Result<()> {
        let _attach_guard = self.attach_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.prune_closed_subscribers();
        let was_empty = {
            let subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
            subscribers.is_empty()
        };
        if was_empty {
            // Once all viewers detach, the next viewer starts fresh and may
            // negotiate a different format/scale/max_fps (e.g. watch-only PNG
            // @ 0.5 vs. interactive PNG @ 1.0).
            self.active_format.store(0, Ordering::Release);
            self.active_scale.store(0, Ordering::Release);
            self.active_max_fps.store(0, Ordering::Release);
            self.last_capture_ms.store(0, Ordering::Release);
            *self.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
            *self
                .password_state
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        self.configure_from_request(request);
        let subscribe = request.get("subscribe").unwrap_or(request);
        let wants_frames = subscribe
            .get("frames")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let wants_events = subscribe
            .get("events")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        stream.set_nonblocking(true)?;
        let hello = frame_message(TYPE_HELLO, self.hello().to_string().as_bytes());
        let mut subscriber = Subscriber::new(stream, wants_frames, wants_events);
        subscriber.send(&hello)?;
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        while subscribers.len() + 1 > self.config_max_subscribers() {
            // Cap: drop the oldest so a reconnecting viewer is never locked out.
            let mut oldest = subscribers.remove(0);
            let _ = oldest.flush();
            self.subscribers_dropped.fetch_add(1, Ordering::Relaxed);
            self.subscriber_count.fetch_sub(1, Ordering::AcqRel);
        }
        if subscribers.is_empty() {
            // First viewer after none: whatever focus state was remembered
            // belongs to an earlier watch; masking is the default again.
            *self
                .password_state
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        // A viewer that arrives after another one left (or joins a running
        // stream) must see the screen *now*, not at the next redraw: the encoder
        // only sends a frame newer than the last one it sent, so on an idle
        // screen the newcomer would stare at black until something repainted.
        // Advancing `attach_epoch` and clearing `last_encoded_seq` while holding
        // `subscribers` and `slot` (and BEFORE incrementing `subscriber_count`)
        // guarantees:
        // 1. An in-flight encode from an earlier epoch cannot update
        //    `last_encoded_seq` OR broadcast its stale frame to this viewer;
        // 2. `has_subscribers()` only becomes true once the new `attach_epoch`
        //    is committed for `tap_once` and `writer_loop`.
        {
            let _slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            self.attach_epoch.fetch_add(1, Ordering::AcqRel);
            self.last_encoded_seq.store(0, Ordering::Release);
        }
        subscribers.push(subscriber);
        self.subscriber_count.fetch_add(1, Ordering::AcqRel);
        drop(subscribers);
        self.notify();
        // The tap thread exists only while someone watches: with no subscriber
        // the session runs exactly as it did before the viewer existed.
        self.ensure_tap();
        Ok(())
    }

    fn stats_json(&self) -> serde_json::Value {
        let stats = LiveViewStats {
            ticks: self.ticks.load(Ordering::Relaxed),
            source_calls: self.source_calls.load(Ordering::Relaxed),
            frames_captured: self.frames_captured.load(Ordering::Relaxed),
            encodes: self.encodes.load(Ordering::Relaxed),
            encode_us_total: self.encode_us_total.load(Ordering::Relaxed),
            encode_bytes_total: self.encode_bytes_total.load(Ordering::Relaxed),
            frames_sent: self.frames_sent.load(Ordering::Relaxed),
            events_sent: self.events_sent.load(Ordering::Relaxed),
            events_dropped: self.events_dropped.load(Ordering::Relaxed),
            subscribers_dropped: self.subscribers_dropped.load(Ordering::Relaxed),
            frames_dropped_latest: self.frames_dropped_latest.load(Ordering::Relaxed),
            captures_rate_limited: self.captures_rate_limited.load(Ordering::Relaxed),
            last_encode_us: self.last_encode_us.load(Ordering::Relaxed),
            last_encode_bytes: self.last_encode_bytes.load(Ordering::Relaxed),
            subscribers: self.subscriber_count.load(Ordering::Acquire) as u64,
        };
        serde_json::json!({
            "format": self.format().as_str(),
            "scale": self.scale(),
            "max_fps": self.max_fps(),
            "jpeg_quality": self.config.jpeg_quality,
            "display": {"w": self.display.0, "h": self.display.1},
            "stats": {
                "ticks": stats.ticks,
                "source_calls": stats.source_calls,
                "frames_captured": stats.frames_captured,
                "encodes": stats.encodes,
                "mean_encode_ms": stats.mean_encode_ms(),
                "mean_bytes": stats.mean_bytes(),
                "last_encode_us": stats.last_encode_us,
                "last_encode_bytes": stats.last_encode_bytes,
                "frames_sent": stats.frames_sent,
                "events_sent": stats.events_sent,
                "events_dropped": stats.events_dropped,
                "subscribers_dropped": stats.subscribers_dropped,
                "frames_dropped_latest": stats.frames_dropped_latest,
                "captures_rate_limited": stats.captures_rate_limited,
                "subscribers": stats.subscribers,
                "subscribe_rejected": self.subscribe_rejected.load(Ordering::Relaxed),
            },
        })
    }

    fn config_max_subscribers(&self) -> usize {
        MAX_SUBSCRIBERS
    }

    /// Start the frame-tap thread if it is not running (first subscriber).
    fn ensure_tap(self: &Arc<Self>) {
        if self.tap_running.swap(true, Ordering::AcqRel) {
            return;
        }
        let inner = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("raydo-live-view-tap".to_string())
            .spawn(move || {
                loop {
                    if inner.shutdown.load(Ordering::Acquire)
                        || inner.subscriber_count.load(Ordering::Acquire) == 0
                    {
                        break;
                    }
                    let wait = inner.tap_once().unwrap_or(Duration::from_millis(200));
                    inner.frame_wake.wait(wait);
                }
                inner.tap_running.store(false, Ordering::Release);
                // A subscriber may have attached while this thread was exiting;
                // it saw `tap_running == true` and did not spawn. Re-check so the
                // stream can never go silently dead.
                if !inner.shutdown.load(Ordering::Acquire)
                    && inner.subscriber_count.load(Ordering::Acquire) > 0
                {
                    inner.ensure_tap();
                }
            });
        if spawned.is_err() {
            self.tap_running.store(false, Ordering::Release);
        }
    }

    /// One tap step: the cost rule and the capture path.
    ///
    /// Returns `Some(remaining)` when the rate gate skipped a wake so the tap
    /// thread sleeps only until the current frame interval expires instead of a
    /// full 200 ms idle timeout.
    fn tap_once(&self) -> Option<Duration> {
        self.ticks.fetch_add(1, Ordering::Relaxed);
        // **The cost rule**: with no subscriber this is one atomic load and a
        // return — no lock, no capture, no copy, no encode.
        if self.subscriber_count.load(Ordering::Acquire) == 0 {
            return None;
        }
        // A capture is a full composite of the display (1080x2400 RGBA), so it
        // is rate-limited to the stream's own frame rate: a frame captured more
        // often than `max_fps` could never be sent (the encoder drops it as
        // "latest wins" anyway). This keeps a viewer cheap for the guest.
        let tick_ms = self.started.elapsed().as_millis() as u64;
        let interval_ms = (1000 / u64::from(self.max_fps().max(1))).max(1);
        let last_ms = self.last_capture_ms.load(Ordering::Relaxed);
        if last_ms != 0 && tick_ms.saturating_sub(last_ms) < interval_ms {
            self.captures_rate_limited.fetch_add(1, Ordering::Relaxed);
            let remaining = interval_ms.saturating_sub(tick_ms.saturating_sub(last_ms)).max(1);
            return Some(Duration::from_millis(remaining));
        }
        self.source_calls.fetch_add(1, Ordering::Relaxed);
        let source = Arc::clone(&self.source);
        let Some(mut frame) = source() else {
            return None;
        };
        self.last_capture_ms.store(tick_ms, Ordering::Relaxed);
        if frame.secure {
            // Defence in depth (VIEW1c L1): whatever the source handed over, a
            // `FLAG_SECURE` frame's pixels never reach the encoder.
            frame.rgba.fill(0);
        }
        let epoch = self.attach_epoch.load(Ordering::Acquire);
        let scale = self.scale();
        let clamped_scale = scale.clamp(0.05, 1.0);
        let out_w = ((frame.width as f32 * clamped_scale).round() as u32).clamp(1, frame.width.max(1));
        let out_h = ((frame.height as f32 * clamped_scale).round() as u32).clamp(1, frame.height.max(1));
        let expected_bytes = frame.width as usize * frame.height as usize * 4;
        let (width, height, rgba) = if out_w == frame.width
            && out_h == frame.height
            && frame.stride == frame.width
            && frame.rgba.len() >= expected_bytes
        {
            if frame.rgba.len() > expected_bytes {
                frame.rgba.truncate(expected_bytes);
            }
            (frame.width, frame.height, frame.rgba)
        } else {
            downscale_box(&frame.rgba, frame.width, frame.height, frame.stride, scale)
        };
        {
            let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(previous) = slot.as_ref() {
                if previous.seq != frame.seq
                    && previous.seq > self.last_encoded_seq.load(Ordering::Relaxed)
                {
                    // Superseded before the encoder got to it: latest wins.
                    self.frames_dropped_latest.fetch_add(1, Ordering::Relaxed);
                }
            }
            *slot = Some(Slot {
                seq: frame.seq,
                generation: frame.generation,
                epoch,
                width,
                height,
                ts_ms: now_ms(),
                rgba,
                secure: frame.secure,
            });
        }
        self.frames_captured.fetch_add(1, Ordering::Relaxed);
        self.notify();
        None
    }

    fn broadcast(&self, message: &[u8], frames: bool) {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if subscribers.is_empty() {
            return;
        }
        let mut dead: Vec<usize> = Vec::new();
        for (index, subscriber) in subscribers.iter_mut().enumerate() {
            if frames && !subscriber.wants_frames {
                continue;
            }
            if !frames && !subscriber.wants_events {
                continue;
            }
            if subscriber.send(message).is_err() {
                dead.push(index);
            }
        }
        for index in dead.into_iter().rev() {
            subscribers.remove(index);
            self.subscriber_count.fetch_sub(1, Ordering::AcqRel);
            self.subscribers_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Deliver an encoded frame only while `attach_epoch` still matches
    /// `frame_epoch` under `self.subscribers`, so an in-flight encode started
    /// for an earlier attachment (e.g. `0.5` scale) can never be written to a
    /// newly attached viewer (e.g. `1.0` scale).
    fn broadcast_frame_for_epoch(&self, message: &[u8], frame_epoch: u64) -> bool {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if self.attach_epoch.load(Ordering::Acquire) != frame_epoch {
            return false;
        }
        if subscribers.is_empty() {
            return false;
        }
        let mut dead: Vec<usize> = Vec::new();
        for (index, subscriber) in subscribers.iter_mut().enumerate() {
            if !subscriber.wants_frames {
                continue;
            }
            if subscriber.send(message).is_err() {
                dead.push(index);
            }
        }
        for index in dead.into_iter().rev() {
            subscribers.remove(index);
            self.subscriber_count.fetch_sub(1, Ordering::AcqRel);
            self.subscribers_dropped.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Remove any subscriber whose client socket was closed, so `subscriber_count`
    /// returns to zero promptly even while the guest screen is completely idle.
    fn prune_closed_subscribers(&self) {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if subscribers.is_empty() {
            return;
        }
        let mut closed: Vec<usize> = Vec::new();
        for (index, subscriber) in subscribers.iter().enumerate() {
            if subscriber.is_peer_closed() {
                closed.push(index);
            }
        }
        for index in closed.into_iter().rev() {
            subscribers.remove(index);
            self.subscriber_count.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Retry the queued tail of every subscriber that was not ready to take a
    /// whole message. Called from the writer loop while a viewer is behind, so a
    /// slow-but-alive reader still receives a message larger than `SO_SNDBUF`.
    fn flush_pending(&self) -> bool {
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        if subscribers
            .iter()
            .all(|subscriber| subscriber.queued() == 0)
        {
            return false;
        }
        let mut dead: Vec<usize> = Vec::new();
        for (index, subscriber) in subscribers.iter_mut().enumerate() {
            if subscriber.queued() > 0 && subscriber.flush().is_err() {
                dead.push(index);
            }
        }
        for index in dead.into_iter().rev() {
            subscribers.remove(index);
            self.subscriber_count.fetch_sub(1, Ordering::AcqRel);
            self.subscribers_dropped.fetch_add(1, Ordering::Relaxed);
        }
        subscribers.iter().any(|subscriber| subscriber.queued() > 0)
    }

    /// Enqueue one event, dropping the oldest when the queue is full.
    fn enqueue_event(&self, event: serde_json::Value) {
        {
            let mut queue = self.events.lock().unwrap_or_else(|e| e.into_inner());
            while queue.len() >= EVENT_QUEUE {
                queue.pop_front();
                self.events_dropped.fetch_add(1, Ordering::Relaxed);
            }
            queue.push_back(event);
        }
        self.notify();
    }

    fn push_event(&self, event: serde_json::Value) {
        // No subscriber: an event costs nothing at all (not even a queue push).
        if self.subscriber_count.load(Ordering::Acquire) == 0 {
            return;
        }
        self.enqueue_event(event);
    }

    fn drain_events(&self) -> Vec<serde_json::Value> {
        let mut queue = self.events.lock().unwrap_or_else(|e| e.into_inner());
        queue.drain(..).collect()
    }
}

/// The producer handle a live session holds.
pub struct LiveView {
    inner: Arc<Inner>,
    path: PathBuf,
}

impl LiveView {
    /// Bind the stream socket and start the writer thread.
    ///
    /// The socket must be bound in a **host-only** directory: 0700, owned by
    /// this uid, and never bind-mounted into a guest (see [`secure_dir`]). Its
    /// mode is 0600, set with `fchmodat(dirfd, name, AT_SYMLINK_NOFOLLOW)` on the
    /// verified directory's file descriptor: never a path `chmod` (which follows
    /// a symlink swapped in after the bind) and never the process-wide `umask`
    /// (which would turn concurrently created files and directories of other
    /// threads unusable).
    pub fn bind(
        socket_path: &Path,
        config: LiveViewConfig,
        display: (u32, u32),
        session_pid: u32,
        source: Arc<dyn Fn() -> Option<SourceFrame> + Send + Sync>,
        frame_wake: Arc<dyn FrameWake>,
    ) -> io::Result<Arc<Self>> {
        if socket_path.as_os_str().len() > 100 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "stream socket path {} is too long for a unix socket",
                    socket_path.display()
                ),
            ));
        }
        let parent = socket_path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the stream socket needs a parent directory",
            )
        })?;
        secure_dir(parent)?;
        // Only a socket we created may be unlinked here; a non-socket (or a
        // symlink) at the path is refused rather than followed.
        match std::fs::symlink_metadata(socket_path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                let _ = std::fs::remove_file(socket_path);
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} exists and is not a socket", socket_path.display()),
                ))
            }
            Err(_) => {}
        }
        let listener = bind_private(socket_path)?;
        let inner = Arc::new(Inner {
            config,
            display,
            session_pid,
            attach_lock: Mutex::new(()),
            attach_epoch: Arc::new(AtomicU64::new(0)),
            active_format: AtomicU32::new(0),
            active_scale: AtomicU32::new(0),
            active_max_fps: AtomicU32::new(0),
            subscribers: Mutex::new(Vec::new()),
            subscriber_count: AtomicUsize::new(0),
            slot: Mutex::new(None),
            last_encoded_seq: AtomicU64::new(0),
            events: Mutex::new(VecDeque::new()),
            wake_lock: Mutex::new(()),
            wake: Condvar::new(),
            shutdown: AtomicBool::new(false),
            ticks: AtomicU64::new(0),
            source_calls: AtomicU64::new(0),
            frames_captured: AtomicU64::new(0),
            encodes: AtomicU64::new(0),
            encode_us_total: AtomicU64::new(0),
            encode_bytes_total: AtomicU64::new(0),
            frames_sent: AtomicU64::new(0),
            events_sent: AtomicU64::new(0),
            events_dropped: AtomicU64::new(0),
            subscribers_dropped: AtomicU64::new(0),
            frames_dropped_latest: AtomicU64::new(0),
            captures_rate_limited: AtomicU64::new(0),
            last_capture_ms: AtomicU64::new(0),
            started: Instant::now(),
            last_encode_us: AtomicU64::new(0),
            last_encode_bytes: AtomicU64::new(0),
            password_state: Mutex::new(None),
            last_activity: Mutex::new(None),
            pending_request: Mutex::new(None),
            source,
            frame_wake,
            tap_running: AtomicBool::new(false),
            subscribe_threads: AtomicUsize::new(0),
            subscribe_rejected: AtomicU64::new(0),
        });
        let view = Arc::new(Self {
            inner: Arc::clone(&inner),
            path: socket_path.to_path_buf(),
        });
        // Writer: one thread, one socket per subscriber, non-blocking sends.
        {
            let inner = Arc::clone(&inner);
            std::thread::Builder::new()
                .name("raydo-live-view-writer".to_string())
                .spawn(move || writer_loop(inner))
                .map_err(io::Error::other)?;
        }
        // Acceptor: a blocking accept (zero idle cost); shutdown wakes it with a
        // self-connection.
        {
            let inner = Arc::clone(&inner);
            let path = socket_path.to_path_buf();
            std::thread::Builder::new()
                .name("raydo-live-view-accept".to_string())
                .spawn(move || accept_loop(listener, inner, path))
                .map_err(io::Error::other)?;
        }
        Ok(view)
    }

    /// The socket path reported in the session's ready line.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.path
    }

    /// Shared attach counter, bumped on every subscriber `attach()` so a
    /// stateful frame source can re-emit the latest frame on an idle screen.
    #[must_use]
    pub fn attach_epoch(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.inner.attach_epoch)
    }

    /// Whether at least one viewer is attached (the fast-path predicate).
    #[must_use]
    pub fn has_subscribers(&self) -> bool {
        self.inner.subscriber_count.load(Ordering::Acquire) > 0
    }

    /// One frame-tap step, driven by the caller instead of the tap thread.
    ///
    /// **The cost rule lives here**: with no subscriber this is one atomic load
    /// and a return — the source is never called, so no pixels are copied and
    /// nothing is encoded. Tests drive the tap with this; the launcher lets
    /// [`LiveView::bind`]'s own tap thread do it (it exists only while a
    /// subscriber is attached).
    pub fn tick(&self) {
        let _ = self.inner.tap_once();
    }

    /// Record the command the launcher is about to execute, so its reply's
    /// event carries the request's own coordinates/key/text.
    ///
    /// A command that carries **input** (`type_text`, `key`, `panel_key`,
    /// `panel_text`) drops the remembered focus state: from then on the typed
    /// value is masked unless *this* command's own reply carries a fresh tree
    /// that proves the focused field is not a password. Masking is the default;
    /// a stale tree must never unmask a secret.
    pub fn observe_request(&self, request: &serde_json::Value) {
        let carries_input = matches!(
            request.get("cmd").and_then(serde_json::Value::as_str),
            Some("type_text" | "key" | "panel_key" | "panel_text")
        );
        // The reset runs *before* the no-subscriber early return: a "proven
        // non-password" state recorded while a viewer was attached must not
        // survive a detach and be reused by a viewer that attaches during a
        // later input command whose reply carries no tree.
        if carries_input {
            *self
                .inner
                .password_state
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = None;
        }
        if self.inner.subscriber_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut slot = self
            .inner
            .pending_request
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(request.clone());
    }

    pub fn observe_reply(&self, reply: &serde_json::Value) {
        if self.inner.subscriber_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let request = self
            .inner
            .pending_request
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        // **Masking is the default.** Only a tree in *this* reply can prove that
        // the focused field is not a password field; with no tree (or with a
        // state left over from an earlier command that was not consumed here) the
        // input stays masked.
        let masked = {
            let mut state = self
                .inner
                .password_state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match reply.get("tree") {
                Some(tree) => {
                    let masked = !tree_proves_non_password_focus(tree);
                    *state = Some(masked);
                    masked
                }
                None => state.take().unwrap_or(true),
            }
        };
        // A focused-activity change is its own event (the feed's `activity`
        // kind), emitted once per distinct value.
        if let Some(activity) = reply
            .get("activity")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
        {
            let changed = {
                let mut last = self
                    .inner
                    .last_activity
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if last.as_deref() == Some(activity) {
                    false
                } else {
                    *last = Some(activity.to_string());
                    true
                }
            };
            if changed {
                let frame_seq = reply.get("frame_seq").and_then(|v| v.as_u64());
                self.inner.push_event(activity_event(activity, frame_seq));
            }
        }
        if let Some(mut event) = event_from_reply(reply, masked) {
            if let Some(request) = request.as_ref() {
                merge_request(&mut event, request, masked);
            }
            self.inner.push_event(event);
        }
    }

    /// `true` once the producer has been shut down (the tap thread exits).
    #[must_use]
    pub fn is_shutdown(&self) -> bool {
        self.inner.shutdown.load(Ordering::Acquire)
    }

    /// Push a caller-built event (the launcher uses this for lifecycle).
    pub fn push_event(&self, event: serde_json::Value) {
        self.inner.push_event(event);
    }

    #[cfg(test)]
    fn enqueue_event(&self, event: serde_json::Value) {
        self.inner.enqueue_event(event);
    }

    #[cfg(test)]
    fn queued_events(&self) -> Vec<serde_json::Value> {
        self.inner
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Counters (acceptance evidence and the bench).
    #[must_use]
    pub fn stats(&self) -> LiveViewStats {
        let inner = &*self.inner;
        LiveViewStats {
            ticks: inner.ticks.load(Ordering::Relaxed),
            source_calls: inner.source_calls.load(Ordering::Relaxed),
            frames_captured: inner.frames_captured.load(Ordering::Relaxed),
            encodes: inner.encodes.load(Ordering::Relaxed),
            encode_us_total: inner.encode_us_total.load(Ordering::Relaxed),
            encode_bytes_total: inner.encode_bytes_total.load(Ordering::Relaxed),
            frames_sent: inner.frames_sent.load(Ordering::Relaxed),
            events_sent: inner.events_sent.load(Ordering::Relaxed),
            events_dropped: inner.events_dropped.load(Ordering::Relaxed),
            subscribers_dropped: inner.subscribers_dropped.load(Ordering::Relaxed),
            frames_dropped_latest: inner.frames_dropped_latest.load(Ordering::Relaxed),
            captures_rate_limited: inner.captures_rate_limited.load(Ordering::Relaxed),
            last_encode_us: inner.last_encode_us.load(Ordering::Relaxed),
            last_encode_bytes: inner.last_encode_bytes.load(Ordering::Relaxed),
            subscribers: inner.subscriber_count.load(Ordering::Acquire) as u64,
        }
    }

    /// The producer's counters and active shape as one JSON object.
    ///
    /// Used by the dev-only `RAYDO_VIEW_STATS_FILE` seam (the launcher writes it
    /// when a session ends) so a measurement run can report the encoder's own
    /// per-frame cost and bytes without adding a protocol message.
    #[must_use]
    pub fn stats_json(&self) -> serde_json::Value {
        self.inner.stats_json()
    }

    /// Stop the threads and remove the socket. Idempotent.
    pub fn shutdown(&self) {
        let already = self.inner.shutdown.swap(true, Ordering::AcqRel);
        if !already {
            // Dev-only measurement seam (never in user docs): the producer's own
            // counters, so an A/B can report the encoder's per-frame ms/bytes.
            // Written here, synchronously, because the tap thread may be killed
            // by process exit before it notices the shutdown.
            if let Some(path) = std::env::var_os("RAYDO_VIEW_STATS_FILE") {
                let _ = std::fs::write(path, self.stats_json().to_string());
            }
        }
        self.inner.notify();
        // Wake the blocking accept with a self-connection.
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for LiveView {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Create (or verify) a **host-only** directory: 0700, owned by this uid.
///
/// Used for the directory the view socket lives in. That directory must never be
/// bind-mounted into a guest (the guest is the same uid, so file modes are not a
/// boundary between the two: the mount namespace is). A directory that already
/// exists is verified *and* tightened; a directory owned by someone else, or not
/// a directory, is refused — never silently ignored.
pub fn secure_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a directory", path.display()),
        ));
    }
    let uid = unsafe { libc::getuid() };
    if metadata.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is owned by uid {} (expected {uid}): refusing to use it",
                path.display(),
                metadata.uid()
            ),
        ));
    }
    let mode = metadata.permissions().mode() & 0o777;
    if mode != 0o700 {
        // We own it: tighten it, then verify. A failure is an error, not a
        // silent ignore (a too-open socket directory leaks the screen).
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        let mode = std::fs::symlink_metadata(path)?.permissions().mode() & 0o777;
        if mode != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "{} has mode {mode:o}, could not make it 0700",
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

/// `bind(2)` a Unix listener and give the socket file mode 0600.
///
/// The directory is private (0700, ours, host-only), so the socket is never
/// reachable by another uid even in the instant between `bind` and the mode
/// change. The mode is then set **relative to a directory file descriptor** with
/// `AT_SYMLINK_NOFOLLOW`: if the path were swapped for a symlink the call fails
/// rather than changing the mode of whatever the link points at. (`fchmod` on a
/// socket fd does not touch the inode on Linux, and the process-wide `umask`
/// would race with every other thread creating files, so neither is used.)
fn bind_private(path: &Path) -> io::Result<UnixListener> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let listener = UnixListener::bind(path)?;
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the socket needs a parent directory",
        )
    })?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the socket needs a name"))?;
    let parent_c = CString::new(parent.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in the socket path"))?;
    let name_c = CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in the socket name"))?;
    let dirfd = unsafe {
        libc::open(
            parent_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dirfd < 0 {
        return Err(io::Error::last_os_error());
    }
    let code = unsafe {
        libc::fchmodat(
            dirfd,
            name_c.as_ptr(),
            SOCKET_MODE,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    let error = (code != 0).then(io::Error::last_os_error);
    unsafe { libc::close(dirfd) };
    if let Some(error) = error {
        return Err(error);
    }
    let metadata = std::fs::symlink_metadata(path)?;
    let mode = metadata.permissions().mode() & 0o777;
    if !metadata.file_type().is_socket() || mode & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} was bound with mode {mode:o} (expected 0600)",
                path.display()
            ),
        ));
    }
    Ok(listener)
}

/// The uid at the other end of a connected Unix socket (`SO_PEERCRED`).
///
/// A producer only trusts a subscribe stream from its own uid: a shared zygote,
/// another session or any other local peer must not be able to read a session's
/// screen even if it reaches the path.
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::unix::io::AsRawFd;
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let code = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &mut length,
        )
    };
    if code != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(credentials.uid)
}

/// The accept loop: a blocking `accept()` so an unviewed session has no idle
/// poll cost at all.
fn accept_loop(listener: UnixListener, inner: Arc<Inner>, path: PathBuf) {
    loop {
        if inner.shutdown.load(Ordering::Acquire) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if inner.shutdown.load(Ordering::Acquire) {
                    break;
                }
                // Thread cap: a peer that holds a connection without sending
                // its subscribe line must not be able to spawn threads without
                // bound (each slot is released when its thread ends).
                if inner.subscribe_threads.fetch_add(1, Ordering::AcqRel) >= MAX_SUBSCRIBE_THREADS {
                    inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
                    inner.subscribe_rejected.fetch_add(1, Ordering::Relaxed);
                    drop(stream);
                    continue;
                }
                let subscriber_inner = Arc::clone(&inner);
                let spawned = std::thread::Builder::new()
                    .name("raydo-live-view-subscribe".to_string())
                    .spawn(move || {
                        subscribe(stream, subscriber_inner);
                    });
                if spawned.is_err() {
                    inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                if inner.shutdown.load(Ordering::Acquire) {
                    break;
                }
                // A transient accept error must not spin.
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    let _ = std::fs::remove_file(&path);
}

/// Read one subscribe line, answer with the hello, attach the subscriber.
///
/// **One total deadline** for the whole line (`SUBSCRIBE_DEADLINE`), not a
/// per-read timeout: a peer sending a byte every four seconds would otherwise
/// keep the slot forever. The peer's uid must be ours (`SO_PEERCRED`) before
/// the stream is trusted with a session's screen.
fn subscribe(mut stream: UnixStream, inner: Arc<Inner>) {
    let uid = unsafe { libc::getuid() };
    match peer_uid(&stream) {
        Ok(peer) if peer == uid => {}
        Ok(peer) => {
            eprintln!("raydo-art: live view: refused a subscriber from uid {peer} (own uid {uid})");
            inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        Err(error) => {
            eprintln!(
                "raydo-art: live view: refused a subscriber with no peer credentials: {error}"
            );
            inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
            return;
        }
    }
    let deadline = Instant::now() + SUBSCRIBE_DEADLINE;
    let _ = stream.set_nonblocking(false);
    let mut line = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        if stream.set_read_timeout(Some(remaining)).is_err() {
            inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
            return;
        }
        match stream.read(&mut buffer) {
            Ok(0) => {
                inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
                return;
            }
            Ok(read) => {
                line.extend_from_slice(&buffer[..read]);
                if let Some(newline) = line.iter().position(|byte| *byte == b'\n') {
                    line.truncate(newline);
                    break;
                }
                if line.len() > MAX_SUBSCRIBE_LINE {
                    inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
                return;
            }
        }
    }
    // The slot is released once the subscribe line has been read: the attached
    // subscriber no longer needs a thread of its own (the writer thread serves
    // it).
    let Ok(request) = serde_json::from_slice::<serde_json::Value>(&line) else {
        inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
        return;
    };
    if let Some(version) = request.get("v").and_then(serde_json::Value::as_u64) {
        if version != u64::from(PROTOCOL_VERSION) {
            // A future consumer is refused loudly rather than silently misread.
            let message = serde_json::json!({
                "v": PROTOCOL_VERSION,
                "error": format!("unsupported protocol version {version}"),
            });
            let _ = stream.set_nonblocking(true);
            let _ = stream.write_all(&frame_message(TYPE_EVENT, message.to_string().as_bytes()));
            inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
            return;
        }
    }
    if request
        .get("panel_input_ignored")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
    {
        inner.push_event(serde_json::json!({
            "ts_ms": now_ms(),
            "kind": "action",
            "source": "panel",
            "status": "VERIFY_WATCH_ONLY",
            "note": "panel input ignored: verify run",
        }));
        inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
        return;
    }
    let _ = inner.attach(stream, &request);
    inner.subscribe_threads.fetch_sub(1, Ordering::AcqRel);
}

/// The writer thread: rate-limited, latest-wins, one encode per frame.
fn writer_loop(inner: Arc<Inner>) {
    let mut next_at = Instant::now();
    // Dev-only measurement seam (never in user docs): while a viewer is
    // attached, refresh the stats file every 2 s, so an A/B can report the
    // encoder's own per-frame ms/bytes even when teardown kills the session
    // before it can exit cleanly.
    let stats_path = std::env::var_os("RAYDO_VIEW_STATS_FILE");
    let mut stats_at = Instant::now();
    let mut was_watching = false;
    let mut rgb_scratch: Vec<u8> = Vec::new();
    let mut encode_scratch: Vec<u8> = Vec::new();
    loop {
        if inner.shutdown.load(Ordering::Acquire) {
            return;
        }
        if let Some(path) = stats_path.as_ref() {
            let subscribers = inner.subscriber_count.load(Ordering::Acquire);
            // While a viewer is attached, refresh every 2 s; and once when the
            // last one leaves, so the seam can show the count back at zero
            // (a teardown write is not guaranteed: the launcher may be killed).
            let due = (subscribers > 0 && stats_at.elapsed() >= Duration::from_secs(2))
                || (subscribers == 0 && was_watching);
            if due {
                if let Ok(text) = serde_json::to_string(&inner.stats_json()) {
                    let _ = std::fs::write(path, text);
                }
                stats_at = Instant::now();
            }
            was_watching = subscribers > 0;
        }
        inner.prune_closed_subscribers();
        if inner.subscriber_count.load(Ordering::Acquire) == 0 {
            // No viewer: release scratch buffers and block until a viewer
            // attaches (or the session ends). No periodic wakeup, no work.
            if !rgb_scratch.is_empty() || rgb_scratch.capacity() > 0 {
                rgb_scratch = Vec::new();
            }
            if !encode_scratch.is_empty() || encode_scratch.capacity() > 0 {
                encode_scratch = Vec::new();
            }
            inner.wait(Duration::from_secs(60));
            continue;
        }
        // Events first: an action feed is never delayed behind a frame.
        for event in inner.drain_events() {
            let message = frame_message(TYPE_EVENT, event.to_string().as_bytes());
            inner.broadcast(&message, false);
            inner.events_sent.fetch_add(1, Ordering::Relaxed);
        }
        let now = Instant::now();
        if now < next_at {
            // Keep the newest slot (latest wins) while the rate limiter runs,
            // but wake up early while a subscriber still has bytes queued.
            let mut wait = next_at - now;
            if inner.flush_pending() {
                wait = wait.min(Duration::from_millis(1));
            }
            inner.wait(wait);
            continue;
        }
        let (pending, frame_epoch) = {
            let mut slot = inner.slot.lock().unwrap_or_else(|e| e.into_inner());
            let epoch = inner.attach_epoch.load(Ordering::Acquire);
            let frame = match slot.as_ref() {
                Some(frame) if frame.seq > inner.last_encoded_seq.load(Ordering::Acquire) => {
                    slot.take().filter(|taken| taken.epoch == epoch)
                }
                _ => None,
            };
            (frame, epoch)
        };
        let Some(frame) = pending else {
            let wait = if inner.flush_pending() {
                Duration::from_millis(1)
            } else {
                Duration::from_millis(20)
            };
            inner.wait(wait);
            continue;
        };
        let format = inner.format();
        let started = Instant::now();
        let encoded = encode_into(
            &frame,
            format,
            inner.config.jpeg_quality,
            &mut rgb_scratch,
            &mut encode_scratch,
        );
        let encode_us = started.elapsed().as_micros() as u64;
        {
            let _slot = inner.slot.lock().unwrap_or_else(|e| e.into_inner());
            if inner.attach_epoch.load(Ordering::Acquire) == frame_epoch {
                inner.last_encoded_seq.store(frame.seq, Ordering::Release);
            }
        }
        next_at = started + inner.interval();
        if encoded.is_err() {
            continue;
        }
        let encoded_len = encode_scratch.len();
        inner.encodes.fetch_add(1, Ordering::Relaxed);
        inner
            .encode_us_total
            .fetch_add(encode_us, Ordering::Relaxed);
        inner
            .encode_bytes_total
            .fetch_add(encoded_len as u64, Ordering::Relaxed);
        inner.last_encode_us.store(encode_us, Ordering::Relaxed);
        inner
            .last_encode_bytes
            .store(encoded_len as u64, Ordering::Relaxed);
        let header = serde_json::json!({
            "seq": frame.seq,
            "generation": frame.generation,
            "w": frame.width,
            "h": frame.height,
            "format": format.as_str(),
            "ts_ms": frame.ts_ms,
            // A blank placeholder published while a `FLAG_SECURE` window is on
            // screen. The bytes are not the app's content.
            "secure": frame.secure,
        });
        let header_str = header.to_string();
        let payload_len = header_str.len() + 1 + encoded_len;
        let total_len = (payload_len + 1) as u32;
        let mut message = Vec::with_capacity(4 + 1 + payload_len);
        message.extend_from_slice(&total_len.to_be_bytes());
        message.push(TYPE_FRAME);
        message.extend_from_slice(header_str.as_bytes());
        message.push(b'\n');
        message.extend_from_slice(&encode_scratch);
        if inner.broadcast_frame_for_epoch(&message, frame_epoch) {
            inner.frames_sent.fetch_add(1, Ordering::Relaxed);
        } else {
            // Attachment epoch changed while encoding; encode the new viewer's
            // frame immediately without waiting for the previous interval.
            next_at = Instant::now();
        }
        // Keep draining a viewer that could not take the whole message right
        // away: a frame larger than `SO_SNDBUF` is delivered across a few
        // writes, and the loop below retries while anything is still queued.
        inner.flush_pending();
    }
}

/// Frame one protocol message: 4-byte big-endian length of `type + payload`,
/// then the type byte, then the payload.
#[must_use]
pub fn frame_message(type_byte: u8, payload: &[u8]) -> Vec<u8> {
    let length = (payload.len() + 1) as u32;
    let mut message = Vec::with_capacity(payload.len() + 5);
    message.extend_from_slice(&length.to_be_bytes());
    message.push(type_byte);
    message.extend_from_slice(payload);
    message
}

/// Read one protocol message from `reader` (the consumer side of the framing).
///
/// Returns `(type, payload)`. Used by the tests and by the probe script's Rust
/// sibling; the wire format is the contract in `docs/LIVE_VIEW.md`.
pub fn read_message<R: Read>(reader: &mut R) -> io::Result<(u8, Vec<u8>)> {
    let mut length = [0u8; 4];
    reader.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("protocol message length {length} is out of range"),
        ));
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let type_byte = body[0];
    body.remove(0);
    Ok((type_byte, body))
}

/// Box-filter downscale of an RGBA8 image with an arbitrary stride.
///
/// Every output pixel is the area average of its source rectangle, which is the
/// "box filter, scale 0.5" the protocol names (at scale 0.5 each output pixel
/// averages 2x2 source pixels). Returns `(width, height, rgba)`.
#[must_use]
pub fn downscale_box(
    rgba: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    scale: f32,
) -> (u32, u32, Vec<u8>) {
    let scale = scale.clamp(0.05, 1.0);
    let out_w = ((width as f32 * scale).round() as u32).clamp(1, width.max(1));
    let out_h = ((height as f32 * scale).round() as u32).clamp(1, height.max(1));
    if out_w == width && out_h == height && stride == width {
        return (width, height, rgba.to_vec());
    }
    let stride = stride.max(width) as usize;
    let mut out = vec![0u8; out_w as usize * out_h as usize * 4];
    for oy in 0..out_h {
        let y0 = (u64::from(oy) * u64::from(height) / u64::from(out_h)) as u32;
        let y1 = ((u64::from(oy + 1) * u64::from(height) / u64::from(out_h)) as u32)
            .max(y0 + 1)
            .min(height);
        for ox in 0..out_w {
            let x0 = (u64::from(ox) * u64::from(width) / u64::from(out_w)) as u32;
            let x1 = ((u64::from(ox + 1) * u64::from(width) / u64::from(out_w)) as u32)
                .max(x0 + 1)
                .min(width);
            let mut acc = [0u32; 4];
            let mut count = 0u32;
            for y in y0..y1 {
                let row = y as usize * stride;
                for x in x0..x1 {
                    let index = (row + x as usize) * 4;
                    if index + 3 >= rgba.len() {
                        continue;
                    }
                    acc[0] += u32::from(rgba[index]);
                    acc[1] += u32::from(rgba[index + 1]);
                    acc[2] += u32::from(rgba[index + 2]);
                    acc[3] += u32::from(rgba[index + 3]);
                    count += 1;
                }
            }
            let out_index = (oy as usize * out_w as usize + ox as usize) * 4;
            if count == 0 {
                continue;
            }
            for channel in 0..4 {
                out[out_index + channel] = (acc[channel] / count) as u8;
            }
        }
    }
    (out_w, out_h, out)
}

/// Drop the alpha channel into a reusable RGB buffer: the stream is an opaque
/// display image, and RGB is both smaller to encode and smaller on the wire.
fn copy_rgba_to_rgb(rgba: &[u8], rgb: &mut Vec<u8>) {
    let needed = (rgba.len() / 4) * 3;
    rgb.resize(needed, 0);
    for (dst, src) in rgb.chunks_exact_mut(3).zip(rgba.chunks_exact(4)) {
        dst[0] = src[0];
        dst[1] = src[1];
        dst[2] = src[2];
    }
}

/// Encode one downscaled frame into reusable `rgb` and `out` buffers.
fn encode_into(
    frame: &Slot,
    format: FrameFormat,
    jpeg_quality: u8,
    rgb: &mut Vec<u8>,
    out: &mut Vec<u8>,
) -> io::Result<()> {
    copy_rgba_to_rgb(&frame.rgba, rgb);
    out.clear();
    match format {
        FrameFormat::Jpeg => {
            let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                out,
                jpeg_quality.clamp(10, 100),
            );
            encoder
                .encode(
                    rgb,
                    frame.width,
                    frame.height,
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(io::Error::other)?;
        }
        FrameFormat::Png => {
            let encoder = image::codecs::png::PngEncoder::new_with_quality(
                out,
                image::codecs::png::CompressionType::Fast,
                image::codecs::png::FilterType::Adaptive,
            );
            image::ImageEncoder::write_image(
                encoder,
                rgb,
                frame.width,
                frame.height,
                image::ExtendedColorType::Rgb8,
            )
            .map_err(io::Error::other)?;
        }
    }
    Ok(())
}

/// `true` when the probe tree has a **focused** node that is a password field.
#[must_use]
pub fn tree_has_focused_password(tree: &serde_json::Value) -> bool {
    fn walk(node: &serde_json::Value) -> bool {
        match node {
            serde_json::Value::Array(items) => items.iter().any(walk),
            serde_json::Value::Object(map) => {
                let password = map
                    .get("password")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let focused = map
                    .get("focused")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if password && focused {
                    return true;
                }
                map.values().any(walk)
            }
            _ => false,
        }
    }
    walk(tree)
}

/// `true` only when a **fresh** probe tree proves that input goes to a focused,
/// non-password field: some node is focused and no focused node is a password
/// field. A tree with no focused node proves nothing (focus is unknown), so the
/// answer is `false` and the input stays masked.
#[must_use]
pub fn tree_proves_non_password_focus(tree: &serde_json::Value) -> bool {
    fn walk(node: &serde_json::Value, saw_focused: &mut bool, password: &mut bool) {
        match node {
            serde_json::Value::Array(items) => {
                items
                    .iter()
                    .for_each(|item| walk(item, saw_focused, password));
            }
            serde_json::Value::Object(map) => {
                if map
                    .get("focused")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
                {
                    *saw_focused = true;
                    if map
                        .get("password")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(false)
                        || map
                            .get("password_unknown")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false)
                    {
                        *password = true;
                    }
                }
                map.values()
                    .for_each(|value| walk(value, saw_focused, password));
            }
            _ => {}
        }
    }
    let (mut saw_focused, mut password) = (false, false);
    walk(tree, &mut saw_focused, &mut password);
    saw_focused && !password
}

/// Truncate event text to [`EVENT_TEXT_CHARS`] characters (never mid-codepoint).
#[must_use]
pub fn truncate_text(text: &str) -> String {
    if text.chars().count() <= EVENT_TEXT_CHARS {
        return text.to_string();
    }
    let mut out: String = text.chars().take(EVENT_TEXT_CHARS).collect();
    out.push('…');
    out
}

/// Map one launcher reply to a protocol event, or `None` when it is not
/// interesting (a reply the feed does not describe).
///
/// `masked` masks typed text **and key codes**: the launcher's own probe tree
/// marks password fields, and nothing that could be a secret leaves the process
/// in the feed. Masking is the default (see [`LiveView::observe_reply`]).
pub fn event_from_reply(reply: &serde_json::Value, masked: bool) -> Option<serde_json::Value> {
    let cmd = reply.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
    let ok = reply
        .get("ok")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let ts_ms = now_ms();
    let status = if ok {
        "ok".to_string()
    } else {
        reply
            .get("code")
            .and_then(|v| v.as_str())
            .unwrap_or("error")
            .to_string()
    };
    let mut event = serde_json::json!({"ts_ms": ts_ms, "status": status});
    let map = event.as_object_mut().expect("event is an object");
    match cmd {
        "tap" | "key" | "type_text" | "swipe" | "rotate" | "tree" | "screenshot" => {
            map.insert("kind".into(), serde_json::json!("action"));
            let wire_cmd = if cmd == "type_text" { "text" } else { cmd };
            map.insert("cmd".into(), serde_json::json!(wire_cmd));
            map.insert("source".into(), serde_json::json!("agent"));
        }
        // HUMANVIEW1 §4.3: input from the interactive `raydo view` browser panel
        // is labelled `source: panel`. A drag has many moves: only down/up/cancel
        // edges reach the event feed, never every move.
        "panel_touch" | "panel_key" | "panel_text" | "panel_rotate" => {
            let wire_cmd = match cmd {
                "panel_touch" => {
                    let phase = match reply
                        .get("action")
                        .and_then(serde_json::Value::as_i64)
                        .map(|a| a & 0xff)
                    {
                        Some(0) | Some(5) => "down",
                        Some(1) | Some(6) => "up",
                        Some(3) => "cancel",
                        _ => return None,
                    };
                    map.insert("phase".into(), serde_json::json!(phase));
                    if let Some(gesture) = reply.get("gesture").and_then(serde_json::Value::as_str)
                    {
                        if matches!(gesture, "scroll" | "pinch") {
                            map.insert("gesture".into(), serde_json::json!(gesture));
                        }
                    }
                    "touch"
                }
                "panel_key" => "key",
                "panel_rotate" => "rotate",
                _ => "text",
            };
            map.insert("kind".into(), serde_json::json!("action"));
            map.insert("cmd".into(), serde_json::json!(wire_cmd));
            map.insert("source".into(), serde_json::json!("panel"));
        }
        "ready" => {
            map.insert("kind".into(), serde_json::json!("lifecycle"));
            map.insert("cmd".into(), serde_json::json!("launch"));
        }
        "close" | "reset" => {
            map.insert("kind".into(), serde_json::json!("lifecycle"));
            map.insert("cmd".into(), serde_json::json!(cmd));
        }
        "session" => {
            map.insert("kind".into(), serde_json::json!("lifecycle"));
            map.insert("cmd".into(), serde_json::json!("session"));
        }
        _ => return None,
    }
    for key in ["x", "y", "x2", "y2", "rotation"] {
        if let Some(value) = reply.get(key) {
            map.insert(key.to_string(), value.clone());
        }
    }
    if let Some(key) = reply.get("key") {
        map.insert("key".into(), masked_key(key, masked));
    } else if cmd == "key" || cmd == "panel_key" {
        if let Some(code) = reply.get("code").and_then(serde_json::Value::as_i64) {
            map.insert("key".into(), masked_key(&serde_json::json!(code), masked));
        }
    }
    if let Some(text) = reply.get("text").and_then(|v| v.as_str()) {
        let text = if masked {
            MASKED_TEXT.to_string()
        } else {
            truncate_text(text)
        };
        map.insert("text".into(), serde_json::json!(text));
    }
    if let Some(activity) = reply.get("activity").and_then(|v| v.as_str()) {
        if !activity.is_empty() {
            map.insert("activity".into(), serde_json::json!(activity));
        }
    }
    if let Some(seq) = reply.get("frame_seq") {
        map.insert("frame_seq".into(), seq.clone());
    }
    if let Some(settle) = reply.get("settle") {
        if settle
            .get("settled")
            .and_then(serde_json::Value::as_bool)
            .is_some_and(|settled| !settled)
        {
            map.insert("settle".into(), settle.clone());
        }
    }
    Some(event)
}

/// Fill an event's input fields from the command request that produced it.
///
/// A reply does not echo `x`/`y`/`key`/`text`; the request is the record of what
/// the agent asked for. When `masked` (the default, see
/// [`LiveView::observe_reply`]) the typed text **and** the key code are replaced
/// with [`MASKED_TEXT`], and the reply's own value (when it has one) always wins.
pub fn merge_request(event: &mut serde_json::Value, request: &serde_json::Value, masked: bool) {
    let Some(map) = event.as_object_mut() else {
        return;
    };
    for key in ["x", "y", "x2", "y2"] {
        if !map.contains_key(key) {
            if let Some(value) = request.get(key).filter(|value| value.is_i64()) {
                map.insert(key.to_string(), value.clone());
            }
        }
    }
    if !map.contains_key("key") {
        if let Some(value) = request.get("key").or_else(|| request.get("code")) {
            if value.is_i64() {
                map.insert("key".to_string(), masked_key(value, masked));
            }
        }
    }
    if !map.contains_key("text") {
        if let Some(text) = request.get("text").and_then(|value| value.as_str()) {
            let text = if masked {
                MASKED_TEXT.to_string()
            } else {
                truncate_text(text)
            };
            map.insert("text".to_string(), serde_json::json!(text));
        }
    }
}

/// A key code in an event: the code itself, or [`MASKED_TEXT`] when masking.
fn masked_key(value: &serde_json::Value, masked: bool) -> serde_json::Value {
    if masked {
        serde_json::json!(MASKED_TEXT)
    } else {
        value.clone()
    }
}

/// Build the `activity` event a session emits when the focused activity changes.
#[must_use]
pub fn activity_event(activity: &str, frame_seq: Option<u64>) -> serde_json::Value {
    let mut event = serde_json::json!({
        "ts_ms": now_ms(),
        "kind": "activity",
        "activity": activity,
        "status": "ok",
    });
    if let Some(seq) = frame_seq {
        event
            .as_object_mut()
            .expect("event is an object")
            .insert("frame_seq".into(), serde_json::json!(seq));
    }
    event
}

/// Host wall clock in milliseconds since the Unix epoch (the protocol's `ts_ms`).
#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "live_view_tests.rs"]
mod tests;
