use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use acos_aidl::MethodInfo;
use acos_parcel::{BinderId, Parcel, ParcelFd};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};

use crate::ams::{Extra, IntentFacts};
use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, NodeRegistrar, PendingDelivery, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::refs::GuestRefs;
use crate::value::Value;

pub const MODULE_ID: &str = "media.playback";

pub const AUDIO_SERVICE_NAME: &str = "audio";
pub const AUDIO_SERVICE_DESCRIPTOR: &str = "android.media.IAudioService";
pub const AUDIO_FLINGER_NAME: &str = "media.audio_flinger";
pub const AUDIO_FLINGER_DESCRIPTOR: &str = "android.media.IAudioFlingerService";
pub const AUDIO_POLICY_NAME: &str = "media.audio_policy";
pub const AUDIO_POLICY_DESCRIPTOR: &str = "android.media.IAudioPolicyService";
pub const MEDIA_METRICS_NAME: &str = "media.metrics";
pub const MEDIA_METRICS_DESCRIPTOR: &str = "android.media.IMediaMetricsService";
pub const RESOURCE_MANAGER_NAME: &str = "media.resource_manager";
pub const RESOURCE_MANAGER_DESCRIPTOR: &str = "android.media.IResourceManagerService";
pub const AAUDIO_NAME: &str = "media.aaudio";
pub const AAUDIO_DESCRIPTOR: &str = "aaudio.IAAudioService";
pub const MEDIA_PLAYER_NAME: &str = "media.player";
pub const MEDIA_PLAYER_DESCRIPTOR: &str = "android.media.IMediaPlayerService";
pub const MEDIA_EXTRACTOR_NAME: &str = "media.extractor";
pub const MEDIA_EXTRACTOR_DESCRIPTOR: &str = "android.IMediaExtractorService";
pub const AUDIO_TRACK_DESCRIPTOR: &str = "android.media.IAudioTrack";
pub const AUDIO_FOCUS_DISPATCHER_DESCRIPTOR: &str = "android.media.IAudioFocusDispatcher";

const CBLK_HEADER_BYTES: usize = 0xe8;
const CBLK_OFF_SERVER: u64 = 0x00;
const CBLK_OFF_FUTEX: u64 = 0x08;
const CBLK_OFF_FLAGS: u64 = 0xb0;
const CBLK_OFF_FRONT: u64 = 0xb8;
const CBLK_OFF_REAR: u64 = 0xbc;
const CBLK_OFF_STATIC_SEQ: u64 = 0xdc;
const CBLK_OFF_STATIC_POS: u64 = 0xe0;
const CBLK_OFF_STATIC_LOOP: u64 = 0xe4;
const CBLK_FLAG_INVALID: u32 = 0x04;
const CBLK_FLAG_FUTEX_WAKE: u32 = 0x100;

const MAX_EVENTS: usize = 128;
const MAX_STORED_PCM_BYTES: usize = 2 * 1024 * 1024;
const DEFAULT_SAMPLE_RATE: i32 = 48_000;
const DEFAULT_STREAM_FRAMES: usize = 4096;
const PRIMARY_OUTPUT_HANDLE: i32 = 2;
const SPEAKER_DEVICE_ID: i32 = 1;
const STREAM_COUNT: usize = 12;
const STREAM_MUSIC: i32 = 3;

const TX_METRICS_SUBMIT_BUFFER: u32 = 1;

const TX_RM_RECLAIM_RESOURCE: u32 = 5;
const TX_RM_MAX: u32 = 13;

const TX_AF_CREATE_TRACK: u32 = 1;
const TX_AF_SAMPLE_RATE: u32 = 3;
const TX_AF_FORMAT: u32 = 4;
const TX_AF_FRAME_COUNT: u32 = 5;
const TX_AF_LATENCY: u32 = 6;
const TX_AF_SET_MASTER_VOLUME: u32 = 7;
const TX_AF_SET_MASTER_MUTE: u32 = 8;
const TX_AF_MASTER_VOLUME: u32 = 9;
const TX_AF_MASTER_MUTE: u32 = 10;
const TX_AF_SET_STREAM_VOLUME: u32 = 13;
const TX_AF_SET_STREAM_MUTE: u32 = 14;
const TX_AF_STREAM_VOLUME: u32 = 15;
const TX_AF_STREAM_MUTE: u32 = 16;
const TX_AF_SET_MODE: u32 = 17;
const TX_AF_GET_PARAMETERS: u32 = 22;
const TX_AF_REGISTER_CLIENT: u32 = 23;
const TX_AF_NEW_AUDIO_UNIQUE_ID: u32 = 35;
const TX_AF_ACQUIRE_AUDIO_SESSION_ID: u32 = 36;
const TX_AF_RELEASE_AUDIO_SESSION_ID: u32 = 37;
const TX_AF_GET_PRIMARY_OUTPUT_SAMPLING_RATE: u32 = 45;
const TX_AF_GET_PRIMARY_OUTPUT_FRAME_COUNT: u32 = 46;
const TX_AF_GET_AUDIO_HW_SYNC_FOR_SESSION: u32 = 53;
const TX_AF_FRAME_COUNT_HAL: u32 = 56;
const TX_AF_GET_MMAP_POLICY_INFOS: u32 = 61;
const TX_AF_GET_AUDIO_POLICY_CONFIG: u32 = 73;

const TX_AP_SET_PHONE_STATE: u32 = 5;
const TX_AP_SET_FORCE_USE: u32 = 6;
const TX_AP_GET_FORCE_USE: u32 = 7;
const TX_AP_GET_OUTPUT: u32 = 8;
const TX_AP_GET_OUTPUT_FOR_ATTR: u32 = 9;
const TX_AP_START_OUTPUT: u32 = 10;
const TX_AP_STOP_OUTPUT: u32 = 11;
const TX_AP_RELEASE_OUTPUT: u32 = 12;
const TX_AP_INIT_STREAM_VOLUME: u32 = 17;
const TX_AP_SET_STREAM_VOLUME_INDEX: u32 = 18;
const TX_AP_GET_STREAM_VOLUME_INDEX: u32 = 19;
const TX_AP_GET_STRATEGY_FOR_STREAM: u32 = 24;
const TX_AP_GET_DEVICES_FOR_ATTRIBUTES: u32 = 25;
const TX_AP_IS_STREAM_ACTIVE: u32 = 31;
const TX_AP_LIST_AUDIO_PORTS: u32 = 43;
const TX_AP_LIST_DECLARED_DEVICE_PORTS: u32 = 44;
const TX_AP_GET_AUDIO_PORT: u32 = 45;
const TX_AP_REGISTER_CLIENT: u32 = 50;
const TX_AP_SET_AUDIO_PORT_CALLBACKS_ENABLED: u32 = 51;
const TX_AP_SET_AUDIO_VOLUME_GROUP_CALLBACKS_ENABLED: u32 = 52;
const TX_AP_GET_PHONE_STATE: u32 = 55;
const TX_AP_GET_STREAM_VOLUME_DB: u32 = 65;
const TX_AP_LIST_AUDIO_PRODUCT_STRATEGIES: u32 = 77;
const TX_AP_GET_PRODUCT_STRATEGY_FROM_ATTR: u32 = 78;
const TX_AP_LIST_AUDIO_VOLUME_GROUPS: u32 = 79;
const TX_AP_GET_VOLUME_GROUP_FROM_ATTR: u32 = 80;
const TX_AP_GET_SPATIALIZER: u32 = 93;

const TX_TRACK_GET_CBLK: u32 = 1;
const TX_TRACK_START: u32 = 2;
const TX_TRACK_STOP: u32 = 3;
const TX_TRACK_FLUSH: u32 = 4;
const TX_TRACK_PAUSE: u32 = 5;
const TX_TRACK_ATTACH_AUX_EFFECT: u32 = 6;
const TX_TRACK_SET_PARAMETERS: u32 = 7;
const TX_TRACK_SELECT_PRESENTATION: u32 = 8;
const TX_TRACK_GET_TIMESTAMP: u32 = 9;
const TX_TRACK_SIGNAL: u32 = 10;
const TX_TRACK_GET_DUAL_MONO_MODE: u32 = 13;
const TX_TRACK_SET_DUAL_MONO_MODE: u32 = 14;
const TX_TRACK_GET_AUDIO_DESC_MIX_LEVEL: u32 = 15;
const TX_TRACK_SET_AUDIO_DESC_MIX_LEVEL: u32 = 16;
const TX_TRACK_GET_PLAYBACK_RATE_PARAMS: u32 = 17;
const TX_TRACK_SET_PLAYBACK_RATE_PARAMS: u32 = 18;

const TX_FOCUS_DISPATCH_CHANGE: u32 = 1;

pub const SERVICES: &[ServiceProvide] = &[
    ServiceProvide {
        name: AUDIO_SERVICE_NAME,
        descriptor: AUDIO_SERVICE_DESCRIPTOR,
    },
    ServiceProvide {
        name: AUDIO_FLINGER_NAME,
        descriptor: AUDIO_FLINGER_DESCRIPTOR,
    },
    ServiceProvide {
        name: AUDIO_POLICY_NAME,
        descriptor: AUDIO_POLICY_DESCRIPTOR,
    },
    ServiceProvide {
        name: MEDIA_METRICS_NAME,
        descriptor: MEDIA_METRICS_DESCRIPTOR,
    },
    ServiceProvide {
        name: RESOURCE_MANAGER_NAME,
        descriptor: RESOURCE_MANAGER_DESCRIPTOR,
    },
    ServiceProvide {
        name: AAUDIO_NAME,
        descriptor: AAUDIO_DESCRIPTOR,
    },
    ServiceProvide {
        name: MEDIA_PLAYER_NAME,
        descriptor: MEDIA_PLAYER_DESCRIPTOR,
    },
    ServiceProvide {
        name: MEDIA_EXTRACTOR_NAME,
        descriptor: MEDIA_EXTRACTOR_DESCRIPTOR,
    },
];

const CONTROL_OPS: [ControlOp; 7] = [
    ControlOp {
        name: "status",
        args: "none",
    },
    ControlOp {
        name: "audio",
        args: "optional {drain?: bool}",
    },
    ControlOp {
        name: "focus",
        args: "{change?: i32, action?: string, client_id?: string}",
    },
    ControlOp {
        name: "set_volume",
        args: "{stream: i32, index: i32, flags?: i32}",
    },
    ControlOp {
        name: "inject_error",
        args: "{target: string, code?: i32, clear?: bool}",
    },
    ControlOp {
        name: "events",
        args: "optional {limit?: usize}",
    },
    ControlOp {
        name: "reset",
        args: "none",
    },
];

fn manifest_ref() -> &'static ModuleManifest {
    static MANIFEST: ModuleManifest = ModuleManifest {
        id: MODULE_ID,
        version: "1.0.0",
        summary: "AudioPolicy/AudioFlinger/AudioService/AudioTrack PCM sink; media.player/extractor/aaudio remain unsupported in M3b",
        services: SERVICES,
        replaces: &[AUDIO_SERVICE_NAME],
        process_initializers: &[],
        features: &[],
        providers: &[],
        broadcasts: &["android.media.VOLUME_CHANGED_ACTION"],
        windows: &[],
        system_apps: &[],
        requires: &[],
        requires_host_tools: &[],
        profiles: &[Profile::Real, Profile::Stub, Profile::Scripted],
        budget: Budget {
            ram_mib: 4,
            startup_ms: 15,
        },
        attach: AttachMode::Hot,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackState {
    Stopped,
    Playing,
    Paused,
    Released,
}

impl TrackState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Released => "released",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackMode {
    Stream,
    Static,
}

impl TrackMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stream => "stream",
            Self::Static => "static",
        }
    }
}

#[derive(Debug)]
struct AudioTrackRecord {
    id: u32,
    port_id: i32,
    session_id: i32,
    stream_type: i32,
    sample_rate: i32,
    channels: usize,
    bits_per_sample: usize,
    is_float_pcm: bool,
    frame_size: usize,
    frame_count: usize,
    mode: TrackMode,
    state: TrackState,
    cblk_file: File,
    static_file: Option<(File, u64, usize)>,
    static_read_done: bool,
    static_state_seq: u32,
    frames_written: u64,
    non_silent_frames: u64,
    server_head: u32,
    head_advanced: bool,
    underruns: u64,
    peak_pcm: f64,
    sum_sq: f64,
    sample_count: u64,
    pcm_hasher: Sha256,
    pcm_captured_bytes: usize,
    pcm_preview: Vec<u8>,
    last_tick_at: Option<Instant>,
}

impl AudioTrackRecord {
    fn read_cblk_u32(&self, offset: u64) -> u32 {
        let mut buf = [0u8; 4];
        match self.cblk_file.read_exact_at(&mut buf, offset) {
            Ok(()) => u32::from_le_bytes(buf),
            Err(_) => 0,
        }
    }

    fn write_cblk_u32(&self, offset: u64, value: u32) {
        let _ = self.cblk_file.write_all_at(&value.to_le_bytes(), offset);
    }

    fn ingest_pcm_bytes(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.frame_size == 0 {
            return;
        }
        let frames = bytes.len() / self.frame_size;
        if frames == 0 {
            return;
        }
        let valid_bytes = &bytes[..frames * self.frame_size];
        self.pcm_hasher.update(valid_bytes);
        if self.pcm_captured_bytes < MAX_STORED_PCM_BYTES {
            let take = (MAX_STORED_PCM_BYTES - self.pcm_captured_bytes).min(valid_bytes.len());
            self.pcm_preview.extend_from_slice(&valid_bytes[..take]);
            self.pcm_captured_bytes += take;
        }
        for frame in valid_bytes.chunks_exact(self.frame_size) {
            let mut frame_non_silent = false;
            let bps = self.bits_per_sample / 8;
            if bps == 2 && !self.is_float_pcm {
                for ch in frame.chunks_exact(2) {
                    let s = i16::from_le_bytes([ch[0], ch[1]]);
                    let norm = f64::from(s).abs() / 32768.0;
                    if s != 0 {
                        frame_non_silent = true;
                    }
                    if norm > self.peak_pcm {
                        self.peak_pcm = norm;
                    }
                    self.sum_sq += norm * norm;
                    self.sample_count = self.sample_count.saturating_add(1);
                }
            } else if bps == 4 && self.is_float_pcm {
                for ch in frame.chunks_exact(4) {
                    let v = f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
                    let norm = if v.is_finite() {
                        f64::from(v.abs()).min(1.0)
                    } else {
                        0.0
                    };
                    if norm > 1e-6 {
                        frame_non_silent = true;
                    }
                    if norm > self.peak_pcm {
                        self.peak_pcm = norm;
                    }
                    self.sum_sq += norm * norm;
                    self.sample_count = self.sample_count.saturating_add(1);
                }
            } else if bps == 1 {
                for &b in frame {
                    let centered = (f64::from(b) - 128.0) / 128.0;
                    if b != 128 && b != 0 {
                        frame_non_silent = true;
                    }
                    let norm = centered.abs();
                    if norm > self.peak_pcm {
                        self.peak_pcm = norm;
                    }
                    self.sum_sq += norm * norm;
                    self.sample_count = self.sample_count.saturating_add(1);
                }
            } else if bps >= 3 {
                for ch in frame.chunks_exact(bps) {
                    let non_zero = ch.iter().any(|&x| x != 0);
                    if non_zero {
                        frame_non_silent = true;
                    }
                    let top = if bps == 4 {
                        i32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]) as f64 / 2_147_483_648.0
                    } else {
                        let sign = if ch[bps - 1] & 0x80 != 0 { 0xff } else { 0x00 };
                        let s = i32::from_le_bytes([ch[0], ch[1], ch[2], sign]);
                        f64::from(s) / 8_388_608.0
                    };
                    let norm = top.abs();
                    if norm > self.peak_pcm {
                        self.peak_pcm = norm;
                    }
                    self.sum_sq += norm * norm;
                    self.sample_count = self.sample_count.saturating_add(1);
                }
            }
            if frame_non_silent {
                self.non_silent_frames = self.non_silent_frames.saturating_add(1);
            }
            self.frames_written = self.frames_written.saturating_add(1);
        }
    }

    fn drain_fifo(&mut self, advance_head: bool) {
        if self.mode == TrackMode::Static {
            if !self.static_read_done {
                if let Some((file, offset, len)) = &self.static_file {
                    let mut buf = vec![0u8; *len];
                    if file.read_exact_at(&mut buf, *offset).is_ok() {
                        let expected_bytes = self.frame_count.saturating_mul(self.frame_size);
                        let capped = expected_bytes.min(buf.len());
                        if capped > 0 {
                            let non_zero = buf[..capped].iter().any(|&b| b != 0);
                            if non_zero {
                                let slice = buf[..capped].to_vec();
                                self.ingest_pcm_bytes(&slice);
                                self.static_read_done = true;
                            } else if advance_head {
                                let slice = buf[..capped].to_vec();
                                self.ingest_pcm_bytes(&slice);
                                self.static_read_done = true;
                            }
                        }
                    }
                }
            }
            if advance_head && self.state == TrackState::Playing {
                let target = self.frame_count as u32;
                if self.server_head < target {
                    self.server_head = target;
                    self.static_state_seq = self.static_state_seq.wrapping_add(2);
                    self.write_cblk_u32(CBLK_OFF_SERVER, self.server_head);
                    self.write_cblk_u32(CBLK_OFF_STATIC_POS, self.server_head);
                    self.write_cblk_u32(CBLK_OFF_STATIC_LOOP, 0);
                    self.write_cblk_u32(CBLK_OFF_STATIC_SEQ, self.static_state_seq);
                    self.write_cblk_u32(CBLK_OFF_FRONT, 1);
                    self.head_advanced = true;
                }
            }
            return;
        }

        if self.frame_count == 0 || !self.frame_count.is_power_of_two() {
            return;
        }
        let rear = self.read_cblk_u32(CBLK_OFF_REAR);
        let front = self.read_cblk_u32(CBLK_OFF_FRONT);
        let avail = rear.wrapping_sub(front) as usize;
        let to_read = avail.min(self.frame_count);
        if to_read > 0 {
            let mask = self.frame_count - 1;
            let mut linear = Vec::with_capacity(to_read * self.frame_size);
            let idx = (front as usize) & mask;
            let first = to_read.min(self.frame_count - idx);
            let mut first_buf = vec![0u8; first * self.frame_size];
            let first_off = (CBLK_HEADER_BYTES + idx * self.frame_size) as u64;
            if self.cblk_file.read_exact_at(&mut first_buf, first_off).is_ok() {
                linear.extend_from_slice(&first_buf);
            }
            let remaining = to_read - first;
            if remaining > 0 {
                let mut second_buf = vec![0u8; remaining * self.frame_size];
                let second_off = CBLK_HEADER_BYTES as u64;
                if self.cblk_file.read_exact_at(&mut second_buf, second_off).is_ok() {
                    linear.extend_from_slice(&second_buf);
                }
            }
            self.ingest_pcm_bytes(&linear);
            let new_front = front.wrapping_add(to_read as u32);
            self.write_cblk_u32(CBLK_OFF_FRONT, new_front);
            if advance_head {
                self.server_head = self.server_head.wrapping_add(to_read as u32);
                self.write_cblk_u32(CBLK_OFF_SERVER, self.server_head);
                self.head_advanced = true;
            }
            let futex = self.read_cblk_u32(CBLK_OFF_FUTEX);
            if futex & 1 == 0 {
                self.write_cblk_u32(CBLK_OFF_FUTEX, futex | 1);
            }
            let flags = self.read_cblk_u32(CBLK_OFF_FLAGS);
            if flags & CBLK_FLAG_FUTEX_WAKE != 0 {
                self.write_cblk_u32(CBLK_OFF_FLAGS, flags & !CBLK_FLAG_FUTEX_WAKE);
            }
        } else if advance_head && self.state == TrackState::Playing {
            let now = Instant::now();
            if let Some(prev) = self.last_tick_at {
                let dt_ms = now.saturating_duration_since(prev).as_millis() as u64;
                if dt_ms >= 25 && self.frames_written > u64::from(self.server_head) {
                    self.server_head = self.frames_written.min(u64::from(u32::MAX)) as u32;
                    self.write_cblk_u32(CBLK_OFF_SERVER, self.server_head);
                    self.head_advanced = true;
                }
            }
        }
        self.last_tick_at = Some(Instant::now());
    }

    fn rms_db(&self) -> f64 {
        if self.sample_count == 0 || self.sum_sq <= 0.0 {
            return -96.0;
        }
        let rms = (self.sum_sq / self.sample_count as f64).sqrt();
        if rms <= 1e-12 {
            -96.0
        } else {
            (20.0 * rms.log10()).max(-96.0)
        }
    }

    fn pcm_sha256_hex(&self) -> String {
        let digest = self.pcm_hasher.clone().finalize();
        format_hex(&digest)
    }

    fn to_json(&self) -> JsonValue {
        json!({
            "track_id": self.id,
            "port_id": self.port_id,
            "session_id": self.session_id,
            "stream_type": self.stream_type,
            "mode": self.mode.as_str(),
            "sample_rate": self.sample_rate,
            "channels": self.channels,
            "bits_per_sample": self.bits_per_sample,
            "frame_size": self.frame_size,
            "frame_count": self.frame_count,
            "state": self.state.as_str(),
            "frames_written": self.frames_written,
            "non_silent_frames": self.non_silent_frames,
            "server_head": self.server_head,
            "head_advanced": self.head_advanced,
            "peak_pcm": self.peak_pcm,
            "rms_db": self.rms_db(),
            "pcm_sha256": self.pcm_sha256_hex(),
            "underruns": self.underruns,
        })
    }
}

fn format_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone)]
struct FocusClient {
    client_id: String,
    package: String,
    token: Option<BinderId>,
    dispatcher: Option<BinderId>,
    focus_gain: i32,
}

#[derive(Debug, Clone)]
struct OutputAttrSummary {
    sample_rate: i32,
    channel_mask: i32,
    channel_tag: i32,
    format_type: i8,
    pcm_type: i8,
    format_encoding: String,
    content_type: i32,
    usage: i32,
    source: i32,
    flags: i32,
    tags: String,
}

impl Default for OutputAttrSummary {
    fn default() -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            channel_mask: 3,
            channel_tag: 3,
            format_type: 1,
            pcm_type: 1,
            format_encoding: String::new(),
            content_type: 0,
            usage: 1,
            source: -1,
            flags: 0,
            tags: String::new(),
        }
    }
}

#[derive(Debug)]
struct MediaPlaybackState {
    profile: Profile,
    detached: bool,
    mode: i32,
    ringer_mode_external: i32,
    ringer_mode_internal: i32,
    master_volume: f32,
    master_mute: bool,
    speakerphone_on: bool,
    bluetooth_sco_on: bool,
    bluetooth_a2dp_on: bool,
    stream_volumes: [i32; STREAM_COUNT],
    stream_min_volumes: [i32; STREAM_COUNT],
    stream_max_volumes: [i32; STREAM_COUNT],
    stream_mutes: [bool; STREAM_COUNT],
    tracks: Vec<AudioTrackRecord>,
    next_track_id: u32,
    next_unique_id: i32,
    next_session_id: i32,
    next_port_id: i32,
    focus_stack: Vec<FocusClient>,
    refs: GuestRefs,
    sound_effects: Vec<(i32, i32)>,
    events: VecDeque<JsonValue>,
    injected_errors: BTreeMap<String, i32>,
    pending_broadcasts: Vec<IntentFacts>,
    last_attr: OutputAttrSummary,
    active_outputs: i32,
}

impl MediaPlaybackState {
    fn new(profile: Profile) -> Self {
        let mut volumes = [10i32; STREAM_COUNT];
        let max_volumes = [15i32; STREAM_COUNT];
        let min_volumes = [0i32; STREAM_COUNT];
        volumes[0] = 5;
        volumes[1] = 7;
        volumes[2] = 7;
        volumes[3] = 10;
        volumes[4] = 7;
        volumes[5] = 7;
        Self {
            profile,
            detached: false,
            mode: 0,
            ringer_mode_external: 2,
            ringer_mode_internal: 2,
            master_volume: 1.0,
            master_mute: false,
            speakerphone_on: false,
            bluetooth_sco_on: false,
            bluetooth_a2dp_on: false,
            stream_volumes: volumes,
            stream_min_volumes: min_volumes,
            stream_max_volumes: max_volumes,
            stream_mutes: [false; STREAM_COUNT],
            tracks: Vec::new(),
            next_track_id: 1,
            next_unique_id: 100,
            next_session_id: 1,
            next_port_id: 10,
            focus_stack: Vec::new(),
            refs: GuestRefs::new(),
            sound_effects: Vec::new(),
            events: VecDeque::new(),
            injected_errors: BTreeMap::new(),
            pending_broadcasts: Vec::new(),
            last_attr: OutputAttrSummary::default(),
            active_outputs: 0,
        }
    }

    fn reset(&mut self) {
        let profile = self.profile;
        let detached = self.detached;
        for focus in self.focus_stack.drain(..) {
            if let Some(d) = focus.dispatcher {
                self.refs.release(d);
            }
            if let Some(t) = focus.token {
                self.refs.release(t);
            }
        }
        *self = Self::new(profile);
        self.detached = detached;
    }

    fn push_event(&mut self, kind: &str, payload: JsonValue) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(json!({
            "kind": kind,
            "data": payload,
        }));
    }

    fn take_injected_error(&mut self, target: &str) -> Option<i32> {
        self.injected_errors.remove(target)
    }

    fn is_music_active(&self) -> bool {
        self.tracks.iter().any(|t| t.state == TrackState::Playing)
    }

    fn sync_tracks(&mut self, advance_head: bool) {
        for track in &mut self.tracks {
            if track.state != TrackState::Released {
                track.drain_fifo(advance_head);
            }
        }
    }

    fn any_playing(&self) -> bool {
        self.tracks.iter().any(|t| t.state == TrackState::Playing)
    }

    fn stream_index(&self, stream: i32) -> usize {
        if (0..STREAM_COUNT as i32).contains(&stream) {
            stream as usize
        } else {
            STREAM_MUSIC as usize
        }
    }

    fn audio_metrics_json(&mut self) -> JsonValue {
        self.sync_tracks(false);
        let mut total_frames = 0u64;
        let mut total_non_silent = 0u64;
        let mut peak_pcm = 0.0f64;
        let mut total_sum_sq = 0.0f64;
        let mut total_samples = 0u64;
        let mut total_underruns = 0u64;
        let mut any_head_advanced = false;
        let mut combined_hasher = Sha256::new();
        let mut active_tracks = 0usize;
        for track in &self.tracks {
            total_frames = total_frames.saturating_add(track.frames_written);
            total_non_silent = total_non_silent.saturating_add(track.non_silent_frames);
            if track.peak_pcm > peak_pcm {
                peak_pcm = track.peak_pcm;
            }
            total_sum_sq += track.sum_sq;
            total_samples = total_samples.saturating_add(track.sample_count);
            total_underruns = total_underruns.saturating_add(track.underruns);
            if track.head_advanced {
                any_head_advanced = true;
            }
            if track.state == TrackState::Playing {
                active_tracks += 1;
            }
            combined_hasher.update(&track.pcm_preview);
        }
        let rms_db = if total_samples == 0 || total_sum_sq <= 0.0 {
            -96.0
        } else {
            let rms = (total_sum_sq / total_samples as f64).sqrt();
            if rms <= 1e-12 {
                -96.0
            } else {
                (20.0 * rms.log10()).max(-96.0)
            }
        };
        let combined_sha256 = format_hex(&combined_hasher.finalize());
        let tracks_json: Vec<JsonValue> = self.tracks.iter().map(AudioTrackRecord::to_json).collect();
        json!({
            "fidelity": fidelity_label(self.profile),
            "has_audio_frames": total_frames > 0,
            "has_non_silent_audio": total_non_silent > 0,
            "head_advanced": any_head_advanced,
            "frames_written": total_frames,
            "non_silent_frames": total_non_silent,
            "peak_pcm": peak_pcm,
            "rms_db": rms_db,
            "pcm_sha256": combined_sha256,
            "underruns": total_underruns,
            "active_tracks": active_tracks,
            "total_tracks": self.tracks.len(),
            "tracks": tracks_json,
        })
    }

    fn status_json(&mut self) -> JsonValue {
        let audio = self.audio_metrics_json();
        let focus_owner = self.focus_stack.last().map(|f| {
            json!({
                "client_id": f.client_id,
                "package": f.package,
                "focus_gain": f.focus_gain,
            })
        });
        json!({
            "module": MODULE_ID,
            "profile": self.profile.as_str(),
            "fidelity": fidelity_label(self.profile),
            "mode": self.mode,
            "is_music_active": self.is_music_active(),
            "stream_volumes": self.stream_volumes,
            "focus_owner": focus_owner,
            "focus_stack_len": self.focus_stack.len(),
            "events_count": self.events.len(),
            "injected_errors": self.injected_errors,
            "has_audio_frames": audio["has_audio_frames"],
            "has_non_silent_audio": audio["has_non_silent_audio"],
            "head_advanced": audio["head_advanced"],
            "audio": audio,
        })
    }
}

fn lock(state: &Arc<Mutex<MediaPlaybackState>>) -> MutexGuard<'_, MediaPlaybackState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn fidelity_label(profile: Profile) -> &'static str {
    match profile {
        Profile::Real => "real(audio-sink)",
        Profile::Scripted => "scripted",
        Profile::Stub => "stub",
        Profile::Off => "off",
    }
}

fn profile_budget(profile: Profile) -> Budget {
    match profile {
        Profile::Off => Budget {
            ram_mib: 0,
            startup_ms: 0,
        },
        Profile::Stub | Profile::Scripted => Budget {
            ram_mib: 2,
            startup_ms: 5,
        },
        Profile::Real => Budget {
            ram_mib: 4,
            startup_ms: 15,
        },
    }
}

fn rejected(detail: impl Into<String>) -> ServiceError {
    ServiceError::ModuleRejected {
        module: MODULE_ID,
        detail: detail.into(),
    }
}

fn unsupported(interface: &str, code: u32, method: impl Into<String>) -> ServiceError {
    ServiceError::UnsupportedAndroidApi {
        interface: interface.to_string(),
        code,
        method: method.into(),
    }
}

fn write_status_ok(reply: &mut Parcel) {
    reply.write_int32(0);
}

fn write_parcelable_sized(
    parcel: &mut Parcel,
    f: impl FnOnce(&mut Parcel) -> Result<()>,
) -> Result<()> {
    let start = parcel.data_position();
    parcel.write_int32(0);
    f(parcel)?;
    let end = parcel.data_position();
    let len = i32::try_from(end.saturating_sub(start)).unwrap_or(i32::MAX);
    parcel.set_data_position(start);
    parcel.write_int32(len);
    parcel.set_data_position(end);
    Ok(())
}

fn write_shared_file_region(
    parcel: &mut Parcel,
    fd: std::os::fd::BorrowedFd<'_>,
    offset: i64,
    size: i64,
    writable: bool,
) -> Result<()> {
    write_parcelable_sized(parcel, |p| {
        p.write_parcelable_marker(true);
        p.write_int32(0);
        p.write_dup_file_descriptor(fd)?;
        p.write_int64(offset);
        p.write_int64(size);
        p.write_bool(writable);
        Ok(())
    })
}

fn write_audio_channel_layout(parcel: &mut Parcel, tag: i32, value: i32) {
    parcel.write_parcelable_marker(true);
    parcel.write_int32(tag);
    parcel.write_int32(value);
}

fn write_audio_format_description(
    parcel: &mut Parcel,
    fmt_type: i8,
    pcm: i8,
    encoding: &str,
) -> Result<()> {
    parcel.write_parcelable_marker(true);
    write_parcelable_sized(parcel, |p| {
        p.write_byte(fmt_type);
        p.write_byte(pcm);
        p.write_string16(encoding)?;
        Ok(())
    })
}

fn write_audio_config_base(parcel: &mut Parcel, attr: &OutputAttrSummary) -> Result<()> {
    parcel.write_parcelable_marker(true);
    write_parcelable_sized(parcel, |p| {
        p.write_int32(attr.sample_rate);
        write_audio_channel_layout(p, attr.channel_tag, attr.channel_mask);
        write_audio_format_description(p, attr.format_type, attr.pcm_type, &attr.format_encoding)?;
        Ok(())
    })
}

fn write_audio_attributes_internal(parcel: &mut Parcel, attr: &OutputAttrSummary) -> Result<()> {
    parcel.write_parcelable_marker(true);
    write_parcelable_sized(parcel, |p| {
        p.write_int32(attr.content_type);
        p.write_int32(attr.usage);
        p.write_int32(attr.source);
        p.write_int32(attr.flags);
        p.write_string16(&attr.tags)?;
        Ok(())
    })
}

fn read_parcelable_bounded(
    data: &mut Parcel,
    f: impl FnOnce(&mut Parcel, usize) -> Result<()>,
) -> Result<()> {
    let start = data.data_position();
    let len = data.read_int32()?;
    if len < 4 {
        return Ok(());
    }
    let end = start.saturating_add(len as usize).min(data.data_size());
    f(data, end)?;
    data.set_data_position(end);
    Ok(())
}

fn read_audio_attributes_internal(data: &mut Parcel, out: &mut OutputAttrSummary) -> Result<()> {
    if !data.read_parcelable_marker()? {
        return Ok(());
    }
    read_parcelable_bounded(data, |p, end| {
        if p.data_position() < end {
            out.content_type = p.read_int32()?;
        }
        if p.data_position() < end {
            out.usage = p.read_int32()?;
        }
        if p.data_position() < end {
            out.source = p.read_int32()?;
        }
        if p.data_position() < end {
            out.flags = p.read_int32()?;
        }
        if p.data_position() < end {
            out.tags = p.read_string16()?.unwrap_or_default();
        }
        Ok(())
    })
}

fn skip_parcelable(data: &mut Parcel) -> Result<()> {
    if !data.read_parcelable_marker()? {
        return Ok(());
    }
    read_parcelable_bounded(data, |_, _| Ok(()))
}

fn read_audio_channel_layout(data: &mut Parcel) -> Result<(i32, i32)> {
    if !data.read_parcelable_marker()? {
        return Ok((3, 3));
    }
    let tag = data.read_int32()?;
    let val = if tag < 5 { data.read_int32()? } else { 0 };
    Ok((tag, val))
}

fn read_audio_format_description(data: &mut Parcel) -> Result<(i8, i8, String)> {
    if !data.read_parcelable_marker()? {
        return Ok((1, 1, String::new()));
    }
    let mut ty = 1i8;
    let mut pcm = 1i8;
    let mut enc = String::new();
    read_parcelable_bounded(data, |p, end| {
        if p.data_position() < end {
            ty = p.read_byte()?;
        }
        if p.data_position() < end {
            pcm = p.read_byte()?;
        }
        if p.data_position() < end {
            enc = p.read_string16()?.unwrap_or_default();
        }
        Ok(())
    })?;
    Ok((ty, pcm, enc))
}

fn read_audio_config_base(data: &mut Parcel, out: &mut OutputAttrSummary) -> Result<()> {
    if !data.read_parcelable_marker()? {
        return Ok(());
    }
    read_parcelable_bounded(data, |p, end| {
        if p.data_position() < end {
            let sr = p.read_int32()?;
            if sr > 0 {
                out.sample_rate = sr;
            }
        }
        if p.data_position() < end {
            let (tag, mask) = read_audio_channel_layout(p)?;
            out.channel_tag = tag;
            if mask != 0 {
                out.channel_mask = mask;
            }
        }
        if p.data_position() < end {
            let (ty, pcm, enc) = read_audio_format_description(p)?;
            out.format_type = ty;
            out.pcm_type = pcm;
            out.format_encoding = enc;
        }
        Ok(())
    })
}

fn read_audio_config(data: &mut Parcel, out: &mut OutputAttrSummary) -> Result<i64> {
    if !data.read_parcelable_marker()? {
        return Ok(0);
    }
    let mut frame_count = 0i64;
    read_parcelable_bounded(data, |p, end| {
        if p.data_position() < end {
            read_audio_config_base(p, out)?;
        }
        if p.data_position() < end && p.read_parcelable_marker()? {
            read_parcelable_bounded(p, |_, _| Ok(()))?;
        }
        if p.data_position() < end {
            frame_count = p.read_int64()?;
        }
        Ok(())
    })?;
    Ok(frame_count)
}

fn read_optional_shared_file_region(
    data: &mut Parcel,
) -> Result<Option<(File, i64, i64)>> {
    let start = data.data_position();
    let tag_or_len = data.read_int32()?;
    if tag_or_len == 0 {
        return Ok(None);
    }
    if tag_or_len >= 4 {
        data.set_data_position(start);
    }
    let mut out: Option<(File, i64, i64)> = None;
    read_parcelable_bounded(data, |p, end| {
        let mut cloned_fd: Option<File> = None;
        if p.data_position() < end && p.read_parcelable_marker()? {
            let has_comm = p.read_int32()?;
            if let Some(raw_fd) = p.read_file_descriptor()? {
                if let Some(borrowed) = p.borrowed_file_descriptor(raw_fd) {
                    if let Ok(duped) = ParcelFd::dup(borrowed) {
                        cloned_fd = Some(File::from(duped.into_owned()));
                    }
                }
            }
            if has_comm != 0 && p.data_position() < end {
                let _ = p.read_file_descriptor();
            }
        }
        let offset = if p.data_position() < end {
            p.read_int64()?
        } else {
            0
        };
        let size = if p.data_position() < end {
            p.read_int64()?
        } else {
            0
        };
        if p.data_position() < end {
            let _writable = p.read_bool()?;
        }
        if let Some(file) = cloned_fd {
            out = Some((file, offset, size));
        }
        Ok(())
    })?;
    Ok(out)
}

fn stream_type_from_usage(usage: i32) -> i32 {
    match usage {
        2 => 0,
        3 | 7 | 8 | 9 => 1,
        6 => 2,
        4 => 4,
        5 => 5,
        _ => STREAM_MUSIC,
    }
}

fn channel_count_from_layout(tag: i32, mask: i32) -> usize {
    let bits = if tag == 2 {
        (mask as u32).count_ones() as usize
    } else if tag == 3 {
        ((mask as u32) & 0x3fff_ffff).count_ones() as usize
    } else {
        (mask as u32).count_ones() as usize
    };
    bits.clamp(1, 8)
}

fn sample_format_info(pcm_type: i8) -> (usize, bool) {
    match pcm_type {
        0 => (8, false),
        1 => (16, false),
        2 => (24, false),
        3 => (32, true),
        4 | 5 => (32, false),
        _ => (16, false),
    }
}

fn build_focus_delivery(target: BinderId, focus_change: i32, client_id: &str) -> PendingDelivery {
    let mut data = Parcel::new();
    let _ = data.write_interface_token(AUDIO_FOCUS_DISPATCHER_DESCRIPTOR);
    data.write_int32(focus_change);
    let _ = data.write_string16_opt(Some(client_id));
    PendingDelivery {
        target,
        interface: AUDIO_FOCUS_DISPATCHER_DESCRIPTOR.to_string(),
        code: TX_FOCUS_DISPATCH_CHANGE,
        method: "dispatchAudioFocusChange".to_string(),
        data,
    }
}

fn build_volume_broadcast(stream: i32, value: i32, prev_value: i32) -> IntentFacts {
    let mut extras = BTreeMap::new();
    extras.insert(
        "android.media.EXTRA_VOLUME_STREAM_TYPE".to_string(),
        Extra::Int(stream),
    );
    extras.insert(
        "android.media.EXTRA_VOLUME_STREAM_VALUE".to_string(),
        Extra::Int(value),
    );
    extras.insert(
        "android.media.EXTRA_PREV_VOLUME_STREAM_VALUE".to_string(),
        Extra::Int(prev_value),
    );
    extras.insert(
        "android.media.EXTRA_VOLUME_STREAM_TYPE_ALIAS".to_string(),
        Extra::Int(stream),
    );
    IntentFacts {
        action: Some("android.media.VOLUME_CHANGED_ACTION".to_string()),
        data: None,
        mime_type: None,
        identifier: None,
        flags: 0x0400_0000,
        package: None,
        component: None,
        source_bounds: None,
        categories: Vec::new(),
        selector: None,
        clip_data: None,
        content_user_hint: -2,
        extras,
    }
}

struct AudioServiceNode {
    state: Arc<Mutex<MediaPlaybackState>>,
    queued_deliveries: Vec<PendingDelivery>,
}

impl AudioServiceNode {
    fn new(state: Arc<Mutex<MediaPlaybackState>>) -> Self {
        Self {
            state,
            queued_deliveries: Vec::new(),
        }
    }
}

impl ServiceObject for AudioServiceNode {
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        interface == AUDIO_SERVICE_DESCRIPTOR
            && matches!(method, "trackPlayer" | "playerAttributes" | "portEvent")
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != AUDIO_SERVICE_DESCRIPTOR {
            return Ok(false);
        }
        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(interface, code, "detached"));
        }
        match code {
            1 => {
                let id = st.next_unique_id;
                st.next_unique_id = st.next_unique_id.saturating_add(1);
                write_no_exception(reply);
                reply.write_int32(id);
            }
            2 | 9 => {
                write_no_exception(reply);
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != AUDIO_SERVICE_DESCRIPTOR {
            return Err(unsupported(interface, method.code, &method.name));
        }
        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(interface, method.code, &method.name));
        }
        let mut deliveries = Vec::new();
        let reply = match method.name.as_str() {
            "trackPlayer" => {
                let id = st.next_unique_id;
                st.next_unique_id = st.next_unique_id.saturating_add(1);
                vec![Value::Int(id)]
            }
            "playerAttributes" | "playerEvent" | "releasePlayer" | "playerSessionId"
            | "portEvent" | "recorderEvent" | "releaseRecorder" => Vec::new(),
            "trackRecorder" => vec![Value::Int(1)],
            "areNavigationRepeatSoundEffectsEnabled" => vec![Value::Bool(false)],
            "playSoundEffect" => {
                let effect = args.first().and_then(Value::as_int).unwrap_or(0);
                let user = args.get(1).and_then(Value::as_int).unwrap_or(0);
                st.sound_effects.push((effect, user));
                st.push_event(
                    "sound_effect",
                    json!({ "effect": effect, "user": user }),
                );
                Vec::new()
            }
            "playSoundEffectVolume" | "loadSoundEffects" | "unloadSoundEffects" => Vec::new(),
            "isMasterMute" => vec![Value::Bool(st.master_mute)],
            "setMasterMute" => {
                st.master_mute = args.first().and_then(Value::as_bool).unwrap_or(false);
                Vec::new()
            }
            "isStreamMute" => {
                let idx = st.stream_index(args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC));
                vec![Value::Bool(st.stream_mutes[idx])]
            }
            "isMusicActive" => vec![Value::Bool(st.is_music_active())],
            "isVolumeFixed" => vec![Value::Bool(false)],
            "isMicrophoneMuted" => vec![Value::Bool(false)],
            "setMicrophoneMute" | "setMicrophoneMuteFromSwitch" => Vec::new(),
            "getMode" => vec![Value::Int(st.mode)],
            "setMode" => {
                let mode = args.first().and_then(Value::as_int).unwrap_or(0);
                st.mode = mode;
                st.push_event("set_mode", json!({ "mode": mode }));
                Vec::new()
            }
            "getStreamMinVolume" => {
                let idx = st.stream_index(args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC));
                vec![Value::Int(st.stream_min_volumes[idx])]
            }
            "getStreamMaxVolume" => {
                let idx = st.stream_index(args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC));
                vec![Value::Int(st.stream_max_volumes[idx])]
            }
            "getStreamVolume" | "getLastAudibleStreamVolume" => {
                let idx = st.stream_index(args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC));
                vec![Value::Int(st.stream_volumes[idx])]
            }
            "setStreamVolume" | "setStreamVolumeWithAttribution" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                let idx = st.stream_index(stream);
                let index = args.get(1).and_then(Value::as_int).unwrap_or(st.stream_volumes[idx]);
                let prev = st.stream_volumes[idx];
                let clamped = index.clamp(st.stream_min_volumes[idx], st.stream_max_volumes[idx]);
                st.stream_volumes[idx] = clamped;
                st.push_event(
                    "volume",
                    json!({ "stream": stream, "index": clamped, "prev": prev }),
                );
                if clamped != prev {
                    st.pending_broadcasts
                        .push(build_volume_broadcast(stream, clamped, prev));
                }
                Vec::new()
            }
            "adjustStreamVolume" | "adjustStreamVolumeWithAttribution" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                let idx = st.stream_index(stream);
                let dir = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let prev = st.stream_volumes[idx];
                let delta = match dir {
                    1 => 1,
                    -1 => -1,
                    _ => 0,
                };
                let next = (prev + delta).clamp(st.stream_min_volumes[idx], st.stream_max_volumes[idx]);
                st.stream_volumes[idx] = next;
                st.push_event(
                    "volume",
                    json!({ "stream": stream, "index": next, "prev": prev, "direction": dir }),
                );
                if next != prev {
                    st.pending_broadcasts
                        .push(build_volume_broadcast(stream, next, prev));
                }
                Vec::new()
            }
            "getRingerModeExternal" => vec![Value::Int(st.ringer_mode_external)],
            "getRingerModeInternal" => vec![Value::Int(st.ringer_mode_internal)],
            "setRingerModeExternal" => {
                st.ringer_mode_external = args.first().and_then(Value::as_int).unwrap_or(2);
                Vec::new()
            }
            "setRingerModeInternal" => {
                st.ringer_mode_internal = args.first().and_then(Value::as_int).unwrap_or(2);
                Vec::new()
            }
            "isValidRingerMode" => {
                let mode = args.first().and_then(Value::as_int).unwrap_or(-1);
                vec![Value::Bool((0..=2).contains(&mode))]
            }
            "isSpeakerphoneOn" => vec![Value::Bool(st.speakerphone_on)],
            "setSpeakerphoneOn" => {
                st.speakerphone_on = args.get(1).and_then(Value::as_bool).unwrap_or(false);
                Vec::new()
            }
            "isBluetoothScoOn" => vec![Value::Bool(st.bluetooth_sco_on)],
            "setBluetoothScoOn" => {
                st.bluetooth_sco_on = args.first().and_then(Value::as_bool).unwrap_or(false);
                Vec::new()
            }
            "isBluetoothA2dpOn" => vec![Value::Bool(st.bluetooth_a2dp_on)],
            "setBluetoothA2dpOn" => {
                st.bluetooth_a2dp_on = args.first().and_then(Value::as_bool).unwrap_or(false);
                Vec::new()
            }
            "isCameraSoundForced" => vec![Value::Bool(false)],
            "getUiSoundsStreamType" => vec![Value::Int(1)],
            "isVolumeControlUsingVolumeGroups" => vec![Value::Bool(false)],
            "isStreamAffectedByRingerMode" => {
                let stream = args.first().and_then(Value::as_int).unwrap_or(STREAM_MUSIC);
                vec![Value::Bool(matches!(stream, 2 | 5))]
            }
            "requestAudioFocus" => {
                if st.take_injected_error("focus").is_some() {
                    st.push_event("error", json!({ "target": "focus", "result": 0 }));
                    vec![Value::Int(0)]
                } else {
                    let focus_gain = args.get(1).and_then(Value::as_int).unwrap_or(1);
                    let token = args.get(2).and_then(Value::as_binder);
                    let dispatcher = args.get(3).and_then(Value::as_binder);
                    let client_id = args
                        .get(4)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let package = args
                        .get(5)
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let loss_code = match focus_gain {
                        2 => -2,
                        3 => -3,
                        _ => -1,
                    };
                    if let Some(prev) = st.focus_stack.last().cloned() {
                        if prev.client_id != client_id {
                            if let Some(target) = prev.dispatcher {
                                deliveries.push(build_focus_delivery(
                                    target,
                                    loss_code,
                                    &prev.client_id,
                                ));
                            }
                        }
                    }
                    if let Some(existing_pos) =
                        st.focus_stack.iter().position(|f| f.client_id == client_id)
                    {
                        let old = st.focus_stack.remove(existing_pos);
                        if let Some(d) = old.dispatcher {
                            if Some(d) != dispatcher {
                                st.refs.release(d);
                            }
                        }
                        if let Some(t) = old.token {
                            if Some(t) != token {
                                st.refs.release(t);
                            }
                        }
                    }
                    if let Some(d) = dispatcher {
                        st.refs.hold(d);
                    }
                    if let Some(t) = token {
                        st.refs.hold(t);
                    }
                    st.focus_stack.push(FocusClient {
                        client_id: client_id.clone(),
                        package: package.clone(),
                        token,
                        dispatcher,
                        focus_gain,
                    });
                    st.push_event(
                        "focus_request",
                        json!({
                            "client_id": client_id,
                            "package": package,
                            "focus_gain": focus_gain,
                            "result": 1,
                        }),
                    );
                    vec![Value::Int(1)]
                }
            }
            "abandonAudioFocus" => {
                let dispatcher = args.first().and_then(Value::as_binder);
                let client_id = args
                    .get(1)
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mut removed = None;
                if let Some(pos) = st
                    .focus_stack
                    .iter()
                    .position(|f| f.client_id == client_id || (dispatcher.is_some() && f.dispatcher == dispatcher))
                {
                    removed = Some(st.focus_stack.remove(pos));
                }
                if let Some(old) = removed {
                    if let Some(d) = old.dispatcher {
                        st.refs.release(d);
                    }
                    if let Some(t) = old.token {
                        st.refs.release(t);
                    }
                    if let Some(next_owner) = st.focus_stack.last().cloned() {
                        if let Some(target) = next_owner.dispatcher {
                            deliveries.push(build_focus_delivery(
                                target,
                                1,
                                &next_owner.client_id,
                            ));
                        }
                    }
                }
                st.push_event("focus_abandon", json!({ "client_id": client_id, "result": 1 }));
                vec![Value::Int(1)]
            }
            "unregisterAudioFocusClient" => {
                let client_id = args
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(pos) = st.focus_stack.iter().position(|f| f.client_id == client_id) {
                    let old = st.focus_stack.remove(pos);
                    if let Some(d) = old.dispatcher {
                        st.refs.release(d);
                    }
                    if let Some(t) = old.token {
                        st.refs.release(t);
                    }
                }
                Vec::new()
            }
            "getCurrentAudioFocus" => {
                let gain = st.focus_stack.last().map_or(0, |f| f.focus_gain);
                vec![Value::Int(gain)]
            }
            _ => {
                if st.take_injected_error("audio_service").is_some() {
                    return Err(unsupported(interface, method.code, &method.name));
                }
                return Err(unsupported(interface, method.code, &method.name));
            }
        };
        self.queued_deliveries.extend(deliveries);
        Ok(CallResult {
            reply,
            deliveries: Vec::new(),
        })
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.queued_deliveries)
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        std::mem::take(&mut lock(&self.state).pending_broadcasts)
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        lock(&self.state).refs.drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        lock(&self.state).refs.drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        lock(&self.state).refs.release_all()
    }
}

struct AudioFlingerService {
    state: Arc<Mutex<MediaPlaybackState>>,
    nodes: NodeRegistrar,
}

impl AudioFlingerService {
    fn new(state: Arc<Mutex<MediaPlaybackState>>, nodes: NodeRegistrar) -> Self {
        Self { state, nodes }
    }

    fn handle_create_track(&mut self, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        let mut attr = OutputAttrSummary::default();
        let mut req_frame_count = 0i64;
        let mut shared_buf = None;
        if data.read_parcelable_marker()? {
            read_parcelable_bounded(data, |p, end| {
                if p.data_position() < end {
                    read_audio_attributes_internal(p, &mut attr)?;
                }
                if p.data_position() < end {
                    req_frame_count = read_audio_config(p, &mut attr)?;
                }
                if p.data_position() < end {
                    skip_parcelable(p)?;
                }
                if p.data_position() < end {
                    shared_buf = read_optional_shared_file_region(p)?;
                }
                if p.data_position() + 24 <= end {
                    p.set_data_position(end - 24);
                    if let Ok(req_fc) = p.read_int64() {
                        req_frame_count = req_frame_count.max(req_fc);
                    }
                }
                Ok(())
            })?;
        }

        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(AUDIO_FLINGER_DESCRIPTOR, TX_AF_CREATE_TRACK, "createTrack"));
        }
        if let Some(err_code) = st.take_injected_error("create_track") {
            reply.write_int32(-8);
            reply.write_string16("injected createTrack error")?;
            reply.write_int32(err_code);
            st.push_event(
                "error",
                json!({ "target": "create_track", "code": err_code }),
            );
            return Ok(true);
        }

        let channels = channel_count_from_layout(attr.channel_tag, attr.channel_mask);
        let (bits_per_sample, is_float_pcm) = sample_format_info(attr.pcm_type);
        let frame_size = (channels * (bits_per_sample / 8)).max(1);
        let sample_rate = if attr.sample_rate > 0 {
            attr.sample_rate
        } else {
            DEFAULT_SAMPLE_RATE
        };
        let requested_frames = if req_frame_count > 0 {
            usize::try_from(req_frame_count).unwrap_or(0)
        } else if let Some((_, _, sz)) = shared_buf {
            usize::try_from(sz.max(0)).unwrap_or(0) / frame_size.max(1)
        } else {
            0
        };
        let mode = if shared_buf.is_some() {
            TrackMode::Static
        } else {
            TrackMode::Stream
        };
        let frame_count = match mode {
            TrackMode::Static => requested_frames.max(1),
            TrackMode::Stream => requested_frames.max(DEFAULT_STREAM_FRAMES).next_power_of_two(),
        };
        let cblk_bytes = match mode {
            TrackMode::Static => CBLK_HEADER_BYTES,
            TrackMode::Stream => CBLK_HEADER_BYTES + frame_count.saturating_mul(frame_size),
        };
        let cblk_pfd = ParcelFd::memfd_sized("acos-audiotrack-cblk", cblk_bytes as u64)
            .map_err(|e| ServiceError::Internal(format!("memfd_sized failed: {e}")))?;
        let cblk_file = File::from(cblk_pfd.into_owned());
        let volume_lr: u32 = 0xe000_e000;
        let _ = cblk_file.write_all_at(&volume_lr.to_le_bytes(), 0x10);

        let track_id = st.next_track_id;
        st.next_track_id = st.next_track_id.saturating_add(1);
        let port_id = st.next_port_id;
        st.next_port_id = st.next_port_id.saturating_add(1);
        let session_id = st.next_session_id;
        st.next_session_id = st.next_session_id.saturating_add(1);
        let stream_type = stream_type_from_usage(attr.usage);

        let static_file = shared_buf.map(|(f, off, sz)| {
            let off_u = u64::try_from(off.max(0)).unwrap_or(0);
            let sz_u = usize::try_from(sz.max(0)).unwrap_or(frame_count * frame_size);
            (f, off_u, sz_u)
        });

        let track_record = AudioTrackRecord {
            id: track_id,
            port_id,
            session_id,
            stream_type,
            sample_rate,
            channels,
            bits_per_sample,
            is_float_pcm,
            frame_size,
            frame_count,
            mode,
            state: TrackState::Stopped,
            cblk_file,
            static_file,
            static_read_done: false,
            static_state_seq: 0,
            frames_written: 0,
            non_silent_frames: 0,
            server_head: 0,
            head_advanced: false,
            underruns: 0,
            peak_pcm: 0.0,
            sum_sq: 0.0,
            sample_count: 0,
            pcm_hasher: Sha256::new(),
            pcm_captured_bytes: 0,
            pcm_preview: Vec::new(),
            last_tick_at: None,
        };
        st.tracks.push(track_record);
        st.push_event(
            "track_create",
            json!({
                "track_id": track_id,
                "mode": mode.as_str(),
                "sample_rate": sample_rate,
                "channels": channels,
                "bits_per_sample": bits_per_sample,
                "frame_count": frame_count,
            }),
        );
        drop(st);

        let track_binder = self.nodes.register(
            AUDIO_TRACK_DESCRIPTOR,
            Box::new(AudioTrackNode {
                track_id,
                state: Arc::clone(&self.state),
            }),
        );

        write_status_ok(reply);
        reply.write_parcelable_marker(true);
        write_parcelable_sized(reply, |p| {
            p.write_int32(0);
            p.write_int64(frame_count as i64);
            p.write_int64((frame_count / 2).max(1) as i64);
            p.write_int32(SPEAKER_DEVICE_ID);
            p.write_int32(session_id);
            p.write_int32(sample_rate);
            p.write_int32(stream_type);
            p.write_int64(960);
            p.write_int32(sample_rate);
            write_audio_channel_layout(p, attr.channel_tag, attr.channel_mask);
            write_audio_format_description(
                p,
                attr.format_type,
                attr.pcm_type,
                &attr.format_encoding,
            )?;
            p.write_int32(20);
            p.write_int32(PRIMARY_OUTPUT_HANDLE);
            p.write_int32(port_id);
            p.write_strong_binder(track_binder);
            Ok(())
        })?;
        Ok(true)
    }
}

impl ServiceObject for AudioFlingerService {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == AUDIO_FLINGER_DESCRIPTOR
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        Err(unsupported(interface, method.code, &method.name))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != AUDIO_FLINGER_DESCRIPTOR {
            return Ok(false);
        }
        if lock(&self.state).detached {
            return Err(unsupported(interface, code, "detached"));
        }
        match code {
            TX_AF_CREATE_TRACK => return self.handle_create_track(data, reply),
            TX_AF_SAMPLE_RATE | TX_AF_GET_PRIMARY_OUTPUT_SAMPLING_RATE => {
                write_status_ok(reply);
                reply.write_int32(DEFAULT_SAMPLE_RATE);
            }
            TX_AF_FORMAT => {
                write_status_ok(reply);
                write_audio_format_description(reply, 1, 1, "")?;
            }
            TX_AF_FRAME_COUNT
            | TX_AF_GET_PRIMARY_OUTPUT_FRAME_COUNT
            | TX_AF_FRAME_COUNT_HAL => {
                write_status_ok(reply);
                reply.write_int64(960);
            }
            TX_AF_LATENCY => {
                write_status_ok(reply);
                reply.write_int32(20);
            }
            TX_AF_SET_MASTER_VOLUME => {
                let vol = data.read_float()?;
                lock(&self.state).master_volume = vol;
                write_status_ok(reply);
            }
            TX_AF_SET_MASTER_MUTE => {
                let muted = data.read_bool()?;
                lock(&self.state).master_mute = muted;
                write_status_ok(reply);
            }
            TX_AF_MASTER_VOLUME => {
                let vol = lock(&self.state).master_volume;
                write_status_ok(reply);
                reply.write_float(vol);
            }
            TX_AF_MASTER_MUTE => {
                let muted = lock(&self.state).master_mute;
                write_status_ok(reply);
                reply.write_bool(muted);
            }
            TX_AF_SET_STREAM_VOLUME | TX_AF_SET_STREAM_MUTE => {
                write_status_ok(reply);
            }
            TX_AF_STREAM_VOLUME => {
                write_status_ok(reply);
                reply.write_float(1.0);
            }
            TX_AF_STREAM_MUTE => {
                let stream = data.read_int32()?;
                let muted = {
                    let st = lock(&self.state);
                    let idx = st.stream_index(stream);
                    st.stream_mutes[idx]
                };
                write_status_ok(reply);
                reply.write_bool(muted);
            }
            TX_AF_SET_MODE => {
                let mode = data.read_int32()?;
                lock(&self.state).mode = mode;
                write_status_ok(reply);
            }
            TX_AF_GET_PARAMETERS => {
                write_status_ok(reply);
                reply.write_string16("")?;
            }
            TX_AF_REGISTER_CLIENT
            | TX_AF_ACQUIRE_AUDIO_SESSION_ID
            | TX_AF_RELEASE_AUDIO_SESSION_ID
            | TX_AF_GET_AUDIO_POLICY_CONFIG => {
                write_status_ok(reply);
            }
            TX_AF_NEW_AUDIO_UNIQUE_ID => {
                let id = {
                    let mut st = lock(&self.state);
                    let id = st.next_unique_id;
                    st.next_unique_id = st.next_unique_id.saturating_add(1);
                    id
                };
                write_status_ok(reply);
                reply.write_int32(id);
            }
            TX_AF_GET_AUDIO_HW_SYNC_FOR_SESSION | TX_AF_GET_MMAP_POLICY_INFOS => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            _ => return Err(unsupported(interface, code, format!("tx_{code}"))),
        }
        Ok(true)
    }

    fn next_delivery_deadline(&self) -> Option<Instant> {
        let st = lock(&self.state);
        if !st.detached && st.any_playing() {
            Some(Instant::now() + std::time::Duration::from_millis(10))
        } else {
            None
        }
    }

    fn advance_timed(&mut self, _now: Instant) {
        let mut st = lock(&self.state);
        if !st.detached {
            st.sync_tracks(true);
        }
    }
}

struct AudioTrackNode {
    track_id: u32,
    state: Arc<Mutex<MediaPlaybackState>>,
}

impl ServiceObject for AudioTrackNode {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == AUDIO_TRACK_DESCRIPTOR
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        Err(unsupported(interface, method.code, &method.name))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != AUDIO_TRACK_DESCRIPTOR {
            return Ok(false);
        }
        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(interface, code, "detached"));
        }
        match code {
            TX_TRACK_GET_CBLK => {
                let cblk_dup = st
                    .tracks
                    .iter()
                    .find(|t| t.id == self.track_id)
                    .and_then(|t| {
                        let size = if t.mode == TrackMode::Static {
                            CBLK_HEADER_BYTES
                        } else {
                            CBLK_HEADER_BYTES + t.frame_count.saturating_mul(t.frame_size)
                        };
                        ParcelFd::dup(t.cblk_file.as_fd()).ok().map(|fd| (fd, size))
                    });
                let Some((fd, size)) = cblk_dup else {
                    write_status_ok(reply);
                    reply.write_int32(0);
                    return Ok(true);
                };
                write_status_ok(reply);
                reply.write_int32(1);
                write_shared_file_region(reply, fd.as_fd(), 0, size as i64, true)?;
            }
            TX_TRACK_START => {
                if let Some(err_code) = st.take_injected_error("start") {
                    write_status_ok(reply);
                    reply.write_int32(err_code);
                    st.push_event("error", json!({ "target": "start", "code": err_code }));
                    return Ok(true);
                }
                if let Some(track) = st.tracks.iter_mut().find(|t| t.id == self.track_id) {
                    track.state = TrackState::Playing;
                    track.drain_fifo(true);
                }
                st.push_event("track_start", json!({ "track_id": self.track_id }));
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_TRACK_STOP => {
                if let Some(track) = st.tracks.iter_mut().find(|t| t.id == self.track_id) {
                    track.drain_fifo(true);
                    track.state = TrackState::Stopped;
                }
                st.push_event("track_stop", json!({ "track_id": self.track_id }));
                write_status_ok(reply);
            }
            TX_TRACK_PAUSE => {
                if let Some(track) = st.tracks.iter_mut().find(|t| t.id == self.track_id) {
                    track.drain_fifo(true);
                    track.state = TrackState::Paused;
                }
                st.push_event("track_pause", json!({ "track_id": self.track_id }));
                write_status_ok(reply);
            }
            TX_TRACK_FLUSH => {
                if let Some(track) = st.tracks.iter_mut().find(|t| t.id == self.track_id) {
                    track.drain_fifo(false);
                    if track.mode == TrackMode::Stream {
                        let rear = track.read_cblk_u32(CBLK_OFF_REAR);
                        track.write_cblk_u32(CBLK_OFF_FRONT, rear);
                    }
                }
                st.push_event("track_flush", json!({ "track_id": self.track_id }));
                write_status_ok(reply);
            }
            TX_TRACK_SIGNAL => {
                if let Some(track) = st.tracks.iter_mut().find(|t| t.id == self.track_id) {
                    track.drain_fifo(track.state == TrackState::Playing);
                }
                write_status_ok(reply);
            }
            TX_TRACK_GET_TIMESTAMP => {
                let mut pos = 0i32;
                if let Some(track) = st.tracks.iter_mut().find(|t| t.id == self.track_id) {
                    track.drain_fifo(track.state == TrackState::Playing);
                    pos = track.server_head as i32;
                }
                let now_ns = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos());
                let sec = (now_ns / 1_000_000_000) as i64;
                let nsec = (now_ns % 1_000_000_000) as i32;
                write_status_ok(reply);
                write_parcelable_sized(reply, |p| {
                    p.write_int32(pos);
                    p.write_int64(sec);
                    p.write_int32(nsec);
                    Ok(())
                })?;
                reply.write_int32(0);
            }
            TX_TRACK_ATTACH_AUX_EFFECT => {
                let _ = data.read_int32();
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_TRACK_SET_PARAMETERS
            | TX_TRACK_SELECT_PRESENTATION
            | TX_TRACK_SET_DUAL_MONO_MODE
            | TX_TRACK_SET_AUDIO_DESC_MIX_LEVEL
            | TX_TRACK_SET_PLAYBACK_RATE_PARAMS => {
                write_status_ok(reply);
            }
            TX_TRACK_GET_DUAL_MONO_MODE | TX_TRACK_GET_AUDIO_DESC_MIX_LEVEL => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_TRACK_GET_PLAYBACK_RATE_PARAMS => {
                write_status_ok(reply);
                write_parcelable_sized(reply, |p| {
                    p.write_float(1.0);
                    p.write_float(1.0);
                    p.write_int32(0);
                    p.write_int32(0);
                    Ok(())
                })?;
            }
            _ => return Err(unsupported(interface, code, format!("tx_{code}"))),
        }
        Ok(true)
    }

    fn finished(&self) -> bool {
        let st = lock(&self.state);
        st.detached
            || st
                .tracks
                .iter()
                .find(|t| t.id == self.track_id)
                .is_none_or(|t| t.state == TrackState::Released)
    }

    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        let mut st = lock(&self.state);
        if let Some(track) = st.tracks.iter_mut().find(|t| t.id == self.track_id) {
            track.drain_fifo(false);
            let flags = track.read_cblk_u32(CBLK_OFF_FLAGS);
            track.write_cblk_u32(CBLK_OFF_FLAGS, flags | CBLK_FLAG_INVALID);
            track.state = TrackState::Released;
        }
        Vec::new()
    }
}

struct AudioPolicyService {
    state: Arc<Mutex<MediaPlaybackState>>,
}

impl AudioPolicyService {
    fn new(state: Arc<Mutex<MediaPlaybackState>>) -> Self {
        Self { state }
    }
}

impl ServiceObject for AudioPolicyService {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == AUDIO_POLICY_DESCRIPTOR
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        Err(unsupported(interface, method.code, &method.name))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != AUDIO_POLICY_DESCRIPTOR {
            return Ok(false);
        }
        if lock(&self.state).detached {
            return Err(unsupported(interface, code, "detached"));
        }
        match code {
            TX_AP_REGISTER_CLIENT
            | TX_AP_SET_AUDIO_PORT_CALLBACKS_ENABLED
            | TX_AP_SET_AUDIO_VOLUME_GROUP_CALLBACKS_ENABLED
            | TX_AP_SET_FORCE_USE
            | TX_AP_RELEASE_OUTPUT
            | TX_AP_INIT_STREAM_VOLUME => {
                write_status_ok(reply);
            }
            TX_AP_SET_PHONE_STATE => {
                let phone_state = data.read_int32()?;
                let mut st = lock(&self.state);
                st.mode = phone_state;
                write_status_ok(reply);
            }
            TX_AP_GET_PHONE_STATE => {
                let mode = lock(&self.state).mode;
                write_status_ok(reply);
                reply.write_int32(mode);
            }
            TX_AP_GET_FORCE_USE => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_AP_GET_OUTPUT => {
                write_status_ok(reply);
                reply.write_int32(PRIMARY_OUTPUT_HANDLE);
            }
            TX_AP_GET_OUTPUT_FOR_ATTR => {
                let mut attr = OutputAttrSummary::default();
                read_audio_attributes_internal(data, &mut attr)?;
                let _session = data.read_int32()?;
                skip_parcelable(data)?;
                let _ = read_audio_config(data, &mut attr)?;
                let mut st = lock(&self.state);
                if let Some(err_code) = st.take_injected_error("get_output") {
                    reply.write_int32(-8);
                    reply.write_string16("injected getOutputForAttr error")?;
                    reply.write_int32(err_code);
                    st.push_event(
                        "error",
                        json!({ "target": "get_output", "code": err_code }),
                    );
                    return Ok(true);
                }
                let port_id = st.next_port_id;
                st.next_port_id = st.next_port_id.saturating_add(1);
                let stream = stream_type_from_usage(attr.usage);
                st.last_attr = attr.clone();
                drop(st);

                write_status_ok(reply);
                reply.write_parcelable_marker(true);
                write_parcelable_sized(reply, |p| {
                    p.write_int32(PRIMARY_OUTPUT_HANDLE);
                    p.write_int32(stream);
                    p.write_int32(SPEAKER_DEVICE_ID);
                    p.write_int32(port_id);
                    p.write_int32(0);
                    p.write_bool(false);
                    write_audio_config_base(p, &attr)?;
                    p.write_bool(false);
                    write_audio_attributes_internal(p, &attr)?;
                    Ok(())
                })?;
            }
            TX_AP_START_OUTPUT => {
                let mut st = lock(&self.state);
                st.active_outputs = st.active_outputs.saturating_add(1);
                write_status_ok(reply);
            }
            TX_AP_STOP_OUTPUT => {
                let mut st = lock(&self.state);
                st.active_outputs = st.active_outputs.saturating_sub(1);
                write_status_ok(reply);
            }
            TX_AP_SET_STREAM_VOLUME_INDEX => {
                let stream = data.read_int32()?;
                let index = data.read_int32()?;
                let mut st = lock(&self.state);
                let idx = st.stream_index(stream);
                let prev = st.stream_volumes[idx];
                let clamped = index.clamp(st.stream_min_volumes[idx], st.stream_max_volumes[idx]);
                st.stream_volumes[idx] = clamped;
                st.push_event(
                    "volume",
                    json!({ "stream": stream, "index": clamped, "prev": prev }),
                );
                write_status_ok(reply);
            }
            TX_AP_GET_STREAM_VOLUME_INDEX => {
                let stream = data.read_int32()?;
                let vol = {
                    let st = lock(&self.state);
                    st.stream_volumes[st.stream_index(stream)]
                };
                write_status_ok(reply);
                reply.write_int32(vol);
            }
            TX_AP_GET_STRATEGY_FOR_STREAM => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_AP_GET_DEVICES_FOR_ATTRIBUTES
            | TX_AP_LIST_AUDIO_PRODUCT_STRATEGIES
            | TX_AP_LIST_AUDIO_VOLUME_GROUPS => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_AP_IS_STREAM_ACTIVE => {
                let stream = data.read_int32()?;
                let active = {
                    let st = lock(&self.state);
                    st.tracks
                        .iter()
                        .any(|t| t.state == TrackState::Playing && t.stream_type == stream)
                };
                write_status_ok(reply);
                reply.write_bool(active);
            }
            TX_AP_LIST_AUDIO_PORTS | TX_AP_LIST_DECLARED_DEVICE_PORTS => {
                write_status_ok(reply);
                reply.write_int32(1);
                reply.write_parcelable_marker(true);
                write_parcelable_sized(reply, |p| {
                    p.write_int32(0);
                    Ok(())
                })?;
                reply.write_int32(0);
            }
            TX_AP_GET_AUDIO_PORT => {
                reply.write_int32(-8);
                reply.write_string16("audio port not found")?;
                reply.write_int32(-2);
            }
            TX_AP_GET_STREAM_VOLUME_DB => {
                write_status_ok(reply);
                reply.write_float(0.0);
            }
            TX_AP_GET_PRODUCT_STRATEGY_FROM_ATTR | TX_AP_GET_VOLUME_GROUP_FROM_ATTR => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_AP_GET_SPATIALIZER => {
                write_status_ok(reply);
                reply.write_parcelable_marker(true);
                reply.write_strong_binder_opt(None);
            }
            _ => return Err(unsupported(interface, code, format!("tx_{code}"))),
        }
        Ok(true)
    }
}

struct MediaMetricsService {
    state: Arc<Mutex<MediaPlaybackState>>,
}

impl ServiceObject for MediaMetricsService {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == MEDIA_METRICS_DESCRIPTOR
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        Err(unsupported(interface, method.code, &method.name))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != MEDIA_METRICS_DESCRIPTOR {
            return Ok(false);
        }
        if lock(&self.state).detached {
            return Err(unsupported(interface, code, "detached"));
        }
        if code == TX_METRICS_SUBMIT_BUFFER {
            write_status_ok(reply);
            return Ok(true);
        }
        Err(unsupported(interface, code, format!("tx_{code}")))
    }
}

struct ResourceManagerService {
    state: Arc<Mutex<MediaPlaybackState>>,
}

impl ServiceObject for ResourceManagerService {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == RESOURCE_MANAGER_DESCRIPTOR
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        Err(unsupported(interface, method.code, &method.name))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != RESOURCE_MANAGER_DESCRIPTOR {
            return Ok(false);
        }
        if lock(&self.state).detached {
            return Err(unsupported(interface, code, "detached"));
        }
        if (1..=TX_RM_MAX).contains(&code) {
            write_status_ok(reply);
            if code == TX_RM_RECLAIM_RESOURCE {
                reply.write_bool(true);
            }
            return Ok(true);
        }
        Err(unsupported(interface, code, format!("tx_{code}")))
    }
}

struct UnsupportedSubservice {
    descriptor: &'static str,
}

impl ServiceObject for UnsupportedSubservice {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == self.descriptor
    }

    fn call(&mut self, interface: &str, method: &MethodInfo, _args: &[Value]) -> Result<CallResult> {
        Err(unsupported(interface, method.code, &method.name))
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        _data: &mut Parcel,
        _reply: &mut Parcel,
    ) -> Result<bool> {
        Err(unsupported(interface, code, format!("tx_{code}")))
    }
}

pub struct MediaPlaybackModule {
    state: Option<Arc<Mutex<MediaPlaybackState>>>,
    profile: Profile,
}

impl Default for MediaPlaybackModule {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaPlaybackModule {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: None,
            profile: Profile::Off,
        }
    }
}

fn ensure_only_keys(obj: &serde_json::Map<String, JsonValue>, allowed: &[&str], op: &str) -> Result<()> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(rejected(format!("{op}: unknown argument {key:?}")));
        }
    }
    Ok(())
}

fn as_optional_object<'a>(
    args: &'a JsonValue,
    op: &str,
) -> Result<&'a serde_json::Map<String, JsonValue>> {
    static EMPTY: std::sync::LazyLock<serde_json::Map<String, JsonValue>> =
        std::sync::LazyLock::new(serde_json::Map::new);
    match args {
        JsonValue::Null => Ok(&EMPTY),
        JsonValue::Object(map) => Ok(map),
        _ => Err(rejected(format!("{op}: expected object args"))),
    }
}

impl Module for MediaPlaybackModule {
    fn manifest(&self) -> &'static ModuleManifest {
        manifest_ref()
    }

    fn attach(
        &mut self,
        host: &mut ServiceHost,
        profile: Profile,
        config: &ModuleConfig,
    ) -> Result<()> {
        if !matches!(profile, Profile::Real | Profile::Stub | Profile::Scripted) {
            return Err(rejected(format!("{profile} is not implemented for {MODULE_ID}")));
        }
        if !config.is_empty() {
            return Err(rejected(format!(
                "this module takes no config, got {}",
                config.to_json()
            )));
        }
        let state = Arc::new(Mutex::new(MediaPlaybackState::new(profile)));
        let audio_state = Arc::clone(&state);
        host.register(AUDIO_SERVICE_NAME, AUDIO_SERVICE_DESCRIPTOR, move |_| {
            Box::new(AudioServiceNode::new(Arc::clone(&audio_state))) as Box<dyn ServiceObject>
        });
        let flinger_state = Arc::clone(&state);
        let nodes = host.node_registrar();
        host.register_dynamic_named(
            AUDIO_FLINGER_NAME,
            AUDIO_FLINGER_DESCRIPTOR,
            Box::new(AudioFlingerService::new(flinger_state, nodes)),
        );
        host.register_dynamic_named(
            AUDIO_POLICY_NAME,
            AUDIO_POLICY_DESCRIPTOR,
            Box::new(AudioPolicyService::new(Arc::clone(&state))),
        );
        host.register_dynamic_named(
            MEDIA_METRICS_NAME,
            MEDIA_METRICS_DESCRIPTOR,
            Box::new(MediaMetricsService {
                state: Arc::clone(&state),
            }),
        );
        host.register_dynamic_named(
            RESOURCE_MANAGER_NAME,
            RESOURCE_MANAGER_DESCRIPTOR,
            Box::new(ResourceManagerService {
                state: Arc::clone(&state),
            }),
        );
        host.register_dynamic_named(
            AAUDIO_NAME,
            AAUDIO_DESCRIPTOR,
            Box::new(UnsupportedSubservice {
                descriptor: AAUDIO_DESCRIPTOR,
            }),
        );
        host.register_dynamic_named(
            MEDIA_PLAYER_NAME,
            MEDIA_PLAYER_DESCRIPTOR,
            Box::new(UnsupportedSubservice {
                descriptor: MEDIA_PLAYER_DESCRIPTOR,
            }),
        );
        host.register_dynamic_named(
            MEDIA_EXTRACTOR_NAME,
            MEDIA_EXTRACTOR_DESCRIPTOR,
            Box::new(UnsupportedSubservice {
                descriptor: MEDIA_EXTRACTOR_DESCRIPTOR,
            }),
        );
        self.state = Some(state);
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        if let Some(state) = self.state.take() {
            let mut st = lock(&state);
            st.detached = true;
            st.tracks.clear();
            st.focus_stack.clear();
        }
        self.profile = Profile::Off;
        Ok(())
    }

    fn control(&mut self, host: &mut ServiceHost, op: &str, args: &JsonValue) -> Result<JsonValue> {
        let Some(shared) = self.state.as_ref().cloned() else {
            return Err(rejected(format!(
                "module is off, so {op:?} was not applied"
            )));
        };
        match op {
            "status" => {
                let map = as_optional_object(args, "status")?;
                ensure_only_keys(map, &[], "status")?;
                Ok(lock(&shared).status_json())
            }
            "audio" => {
                let map = as_optional_object(args, "audio")?;
                ensure_only_keys(map, &["drain"], "audio")?;
                let drain = match map.get("drain") {
                    None => false,
                    Some(JsonValue::Bool(b)) => *b,
                    Some(_) => return Err(rejected("audio: `drain` must be boolean")),
                };
                let mut st = lock(&shared);
                if drain {
                    st.sync_tracks(true);
                }
                Ok(st.audio_metrics_json())
            }
            "focus" => {
                let map = as_optional_object(args, "focus")?;
                ensure_only_keys(map, &["change", "action", "client_id"], "focus")?;
                let change = if let Some(val) = map.get("change") {
                    let Some(c) = val.as_i64().and_then(|n| i32::try_from(n).ok()) else {
                        return Err(rejected("focus: `change` must be an integer"));
                    };
                    c
                } else if let Some(act) = map.get("action").and_then(JsonValue::as_str) {
                    match act {
                        "gain" => 1,
                        "gain_transient" => 2,
                        "loss" => -1,
                        "loss_transient" => -2,
                        "loss_transient_can_duck" => -3,
                        _ => return Err(rejected(format!("focus: unknown action {act:?}"))),
                    }
                } else {
                    return Err(rejected("focus: expected `change` or `action`"));
                };
                let requested_client = match map.get("client_id") {
                    None => None,
                    Some(JsonValue::String(s)) if !s.is_empty() => Some(s.as_str()),
                    Some(_) => return Err(rejected("focus: `client_id` must be a non-empty string")),
                };
                let mut deliveries = Vec::new();
                let (dispatched, target_client) = {
                    let mut st = lock(&shared);
                    let target = match requested_client {
                        Some(cid) => st.focus_stack.iter().find(|f| f.client_id == cid).cloned(),
                        None => st.focus_stack.last().cloned(),
                    };
                    let Some(owner) = target else {
                        return Ok(json!({
                            "dispatched": false,
                            "focus_change": change,
                            "reason": "no_active_focus_owner",
                        }));
                    };
                    let ok = if let Some(binder) = owner.dispatcher {
                        deliveries.push(build_focus_delivery(binder, change, &owner.client_id));
                        true
                    } else {
                        false
                    };
                    st.push_event(
                        "focus_ctl",
                        json!({
                            "client_id": owner.client_id,
                            "change": change,
                            "dispatched": ok,
                        }),
                    );
                    (ok, owner.client_id)
                };
                for d in deliveries {
                    host.queue_delivery(d);
                }
                Ok(json!({
                    "dispatched": dispatched,
                    "focus_change": change,
                    "client_id": target_client,
                }))
            }
            "set_volume" => {
                let map = as_optional_object(args, "set_volume")?;
                ensure_only_keys(map, &["stream", "index", "flags"], "set_volume")?;
                let Some(stream) = map.get("stream").and_then(JsonValue::as_i64).and_then(|v| i32::try_from(v).ok()) else {
                    return Err(rejected("set_volume: requires integer `stream`"));
                };
                if !(0..STREAM_COUNT as i32).contains(&stream) {
                    return Err(rejected(format!("set_volume: invalid stream {stream}")));
                }
                let Some(index) = map.get("index").and_then(JsonValue::as_i64).and_then(|v| i32::try_from(v).ok()) else {
                    return Err(rejected("set_volume: requires integer `index`"));
                };
                let _flags = match map.get("flags") {
                    None => 0,
                    Some(v) => v.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| rejected("set_volume: `flags` must be integer"))?,
                };
                let (prev, next, intent) = {
                    let mut st = lock(&shared);
                    let idx = stream as usize;
                    let min_v = st.stream_min_volumes[idx];
                    let max_v = st.stream_max_volumes[idx];
                    if index < min_v || index > max_v {
                        return Err(rejected(format!(
                            "set_volume: index {index} out of range [{min_v}, {max_v}]"
                        )));
                    }
                    let prev = st.stream_volumes[idx];
                    st.stream_volumes[idx] = index;
                    st.push_event(
                        "volume_ctl",
                        json!({ "stream": stream, "index": index, "prev": prev }),
                    );
                    (prev, index, build_volume_broadcast(stream, index, prev))
                };
                let delivered = host.broadcast_intent(&intent).unwrap_or(0);
                Ok(json!({
                    "stream": stream,
                    "index": next,
                    "prev": prev,
                    "broadcast_receivers": delivered,
                }))
            }
            "inject_error" => {
                let map = as_optional_object(args, "inject_error")?;
                ensure_only_keys(map, &["target", "code", "clear"], "inject_error")?;
                let Some(target) = map.get("target").and_then(JsonValue::as_str) else {
                    return Err(rejected("inject_error: requires string `target`"));
                };
                if !matches!(
                    target,
                    "create_track" | "get_output" | "focus" | "start" | "audio_service"
                ) {
                    return Err(rejected(format!("inject_error: unknown target {target:?}")));
                }
                let clear = match map.get("clear") {
                    None => false,
                    Some(JsonValue::Bool(b)) => *b,
                    Some(_) => return Err(rejected("inject_error: `clear` must be boolean")),
                };
                let code = match map.get("code") {
                    None => -22,
                    Some(v) => v.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| rejected("inject_error: `code` must be integer"))?,
                };
                let mut st = lock(&shared);
                if clear {
                    st.injected_errors.remove(target);
                } else {
                    st.injected_errors.insert(target.to_string(), code);
                }
                st.push_event(
                    "inject_error",
                    json!({ "target": target, "code": code, "cleared": clear }),
                );
                Ok(json!({
                    "target": target,
                    "code": code,
                    "cleared": clear,
                }))
            }
            "events" => {
                let map = as_optional_object(args, "events")?;
                ensure_only_keys(map, &["limit"], "events")?;
                let limit = match map.get("limit") {
                    None => 32,
                    Some(v) => v.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| rejected("events: `limit` must be integer"))?,
                };
                let st = lock(&shared);
                let total = st.events.len();
                let skip = total.saturating_sub(limit);
                let items: Vec<JsonValue> = st.events.iter().skip(skip).cloned().collect();
                Ok(json!({
                    "count": items.len(),
                    "total": total,
                    "events": items,
                }))
            }
            "reset" => {
                let map = as_optional_object(args, "reset")?;
                ensure_only_keys(map, &[], "reset")?;
                let mut st = lock(&shared);
                st.reset();
                Ok(json!({ "reset": true }))
            }
            other => Err(rejected(format!(
                "unknown control op {other:?}; valid ops: status, audio, focus, set_volume, inject_error, events, reset"
            ))),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        report.budget = profile_budget(self.profile);
        if self.profile.is_attached() {
            let details = self
                .state
                .as_ref()
                .map(|s| lock(s).status_json());
            report.reason = Some(match self.profile {
                Profile::Real => "real(audio-sink): AudioFlinger/AudioPolicy/AudioTrack sink active; codec/extractor/player/aaudio remain unsupported".to_string(),
                Profile::Scripted => "scripted: simulated audio policy/flinger/track sink and focus".to_string(),
                Profile::Stub => "stub: minimal audio policy/flinger/track sink".to_string(),
                Profile::Off => unreachable!(),
            });
            report.details = details;
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core_module::CoreModule;
    use crate::module::ModuleRegistry;

    #[test]
    fn manifest_is_valid() {
        manifest_ref().validate().expect("manifest must be valid");
    }

    #[test]
    fn profile_budgets_match_m3b_contract() {
        assert_eq!(profile_budget(Profile::Off), Budget { ram_mib: 0, startup_ms: 0 });
        assert_eq!(profile_budget(Profile::Stub), Budget { ram_mib: 2, startup_ms: 5 });
        assert_eq!(profile_budget(Profile::Scripted), Budget { ram_mib: 2, startup_ms: 5 });
        assert_eq!(profile_budget(Profile::Real), Budget { ram_mib: 4, startup_ms: 15 });
    }

    #[test]
    fn audio_service_replaces_core_and_restores_on_detach() {
        let mut host = ServiceHost::new();
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        reg.install_tombstones(&mut host);

        let build_focus_req = || {
            let mut p = Parcel::new();
            p.write_interface_token(AUDIO_SERVICE_DESCRIPTOR).unwrap();
            p.write_parcelable_marker(false);
            p.write_int32(1);
            p.write_strong_binder_opt(None);
            p.write_strong_binder_opt(None);
            p.write_string16("client-1").unwrap();
            p.write_string16("dev.acos.test").unwrap();
            p.write_string16("").unwrap();
            p.write_int32(0);
            p.write_strong_binder_opt(None);
            p.write_int32(34);
            p.set_data_position(0);
            p
        };

        let audio_binder = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let mut p_before = build_focus_req();
        let mut r_before = Parcel::new();
        let before = host
            .transact(audio_binder, 70, &mut p_before, &mut r_before, 0)
            .expect_err("core refuses requestAudioFocus");
        assert!(matches!(before, ServiceError::UnsupportedAndroidApi { .. }));

        reg.attach(
            &mut host,
            MODULE_ID,
            Profile::Real,
            &ModuleConfig::default(),
        )
        .unwrap();
        let rep = reg
            .reports()
            .into_iter()
            .find(|r| r.id == MODULE_ID)
            .unwrap();
        assert!(rep.attached);
        assert!(rep.reason.unwrap().starts_with("real(audio-sink):"));

        let audio_mod = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let mut p_mod = build_focus_req();
        let mut r_mod = Parcel::new();
        host.transact(audio_mod, 70, &mut p_mod, &mut r_mod, 0)
            .expect("media.playback grants audio focus");
        r_mod.set_data_position(0);
        assert_eq!(r_mod.read_int32().unwrap(), 0);
        assert_eq!(r_mod.read_int32().unwrap(), 1);

        reg.detach(&mut host, MODULE_ID).unwrap();
        let audio_after = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let mut p_after = build_focus_req();
        let mut r_after = Parcel::new();
        let after = host
            .transact(audio_after, 70, &mut p_after, &mut r_after, 0)
            .expect_err("detach restores core refusal");
        assert!(matches!(after, ServiceError::UnsupportedAndroidApi { .. }));
    }

    #[test]
    fn pcm_ingest_computes_metrics_and_sha256() {
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        let mut host = ServiceHost::new();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        reg.attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
            .unwrap();

        let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
        let mut req = Parcel::new();
        let _ = req.write_interface_token(AUDIO_FLINGER_DESCRIPTOR);
        req.write_parcelable_marker(true);
        write_parcelable_sized(&mut req, |p| {
            p.write_parcelable_marker(false);
            p.write_parcelable_marker(false);
            p.write_parcelable_marker(false);
            p.write_int32(0);
            Ok(())
        })
        .unwrap();
        req.set_data_position(0);
        let mut rep = Parcel::new();
        host.transact(af, TX_AF_CREATE_TRACK, &mut req, &mut rep, 0).unwrap();
        rep.set_data_position(0);
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert!(rep.read_parcelable_marker().unwrap());

        let st_ctl = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(st_ctl["has_audio_frames"], false);
        assert_eq!(st_ctl["has_non_silent_audio"], false);

        let err = reg
            .control(&mut host, MODULE_ID, "bogus_op", &JsonValue::Null)
            .expect_err("unknown op rejected");
        assert!(matches!(err, ServiceError::ModuleRejected { .. }));
    }

    #[test]
    fn real_pcm_fifo_ingest_computes_non_silent_metrics_and_head_advance() {
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        let mut host = ServiceHost::new();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        reg.attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
            .unwrap();

        let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
        let mut req = Parcel::new();
        let _ = req.write_interface_token(AUDIO_FLINGER_DESCRIPTOR);
        req.write_parcelable_marker(true);
        write_parcelable_sized(&mut req, |p| {
            p.write_parcelable_marker(false);
            p.write_parcelable_marker(false);
            p.write_parcelable_marker(false);
            p.write_int32(0);
            Ok(())
        })
        .unwrap();
        req.set_data_position(0);
        let mut rep = Parcel::new();
        host.transact(af, TX_AF_CREATE_TRACK, &mut req, &mut rep, 0)
            .unwrap();
        rep.set_data_position(0);
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert!(rep.read_parcelable_marker().unwrap());
        let resp_start = rep.data_position();
        let resp_len = rep.read_int32().unwrap() as usize;
        let _flags = rep.read_int32().unwrap();
        let _fc = rep.read_int64().unwrap();
        let _nfc = rep.read_int64().unwrap();
        let _dev = rep.read_int32().unwrap();
        let _sid = rep.read_int32().unwrap();
        let _sr = rep.read_int32().unwrap();
        let _st = rep.read_int32().unwrap();
        let _affc = rep.read_int64().unwrap();
        let _afsr = rep.read_int32().unwrap();
        let (_tag, _mask) = read_audio_channel_layout(&mut rep).unwrap();
        let (_ft, _pt, _enc) = read_audio_format_description(&mut rep).unwrap();
        let _lat = rep.read_int32().unwrap();
        let _out = rep.read_int32().unwrap();
        let _port = rep.read_int32().unwrap();
        let track_id = rep.read_strong_binder().unwrap().unwrap();
        assert_eq!(rep.data_position(), resp_start + resp_len);

        let mut cblk_req = Parcel::new();
        cblk_req.write_interface_token(AUDIO_TRACK_DESCRIPTOR).unwrap();
        cblk_req.set_data_position(0);
        let mut cblk_rep = Parcel::new();
        host.transact(track_id, TX_TRACK_GET_CBLK, &mut cblk_req, &mut cblk_rep, 0)
            .unwrap();
        cblk_rep.set_data_position(0);
        assert_eq!(cblk_rep.read_int32().unwrap(), 0);
        assert_eq!(cblk_rep.read_int32().unwrap(), 1);
        let _sfr_len = cblk_rep.read_int32().unwrap();
        assert!(cblk_rep.read_parcelable_marker().unwrap());
        assert_eq!(cblk_rep.read_int32().unwrap(), 0);
        let raw_fd = cblk_rep.read_file_descriptor().unwrap().unwrap();
        let borrowed = cblk_rep.borrowed_file_descriptor(raw_fd).unwrap();
        let cblk_file = File::from(ParcelFd::dup(borrowed).unwrap().into_owned());

        let frames = 256u32;
        let mut pcm = Vec::with_capacity(frames as usize * 4);
        for i in 0..frames {
            let s = ((f64::from(i) * 0.25).sin() * 12000.0) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        cblk_file.write_all_at(&pcm, CBLK_HEADER_BYTES as u64).unwrap();
        cblk_file.write_all_at(&frames.to_le_bytes(), CBLK_OFF_REAR).unwrap();

        let mut start_req = Parcel::new();
        start_req.write_interface_token(AUDIO_TRACK_DESCRIPTOR).unwrap();
        start_req.set_data_position(0);
        let mut start_rep = Parcel::new();
        host.transact(track_id, TX_TRACK_START, &mut start_req, &mut start_rep, 0)
            .unwrap();

        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["has_audio_frames"], true);
        assert_eq!(metrics["has_non_silent_audio"], true);
        assert_eq!(metrics["head_advanced"], true);
        assert_eq!(metrics["frames_written"], u64::from(frames));
        assert!(metrics["peak_pcm"].as_f64().unwrap() > 0.3);
        assert!(metrics["rms_db"].as_f64().unwrap() > -20.0);
        assert_eq!(metrics["pcm_sha256"].as_str().unwrap().len(), 64);
    }

    #[test]
    fn set_volume_validates_and_updates_status() {
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        let mut host = ServiceHost::new();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        reg.attach(&mut host, MODULE_ID, Profile::Scripted, &ModuleConfig::default())
            .unwrap();

        let res = reg
            .control(
                &mut host,
                MODULE_ID,
                "set_volume",
                &json!({ "stream": 3, "index": 12 }),
            )
            .unwrap();
        assert_eq!(res["stream"], 3);
        assert_eq!(res["index"], 12);

        let bad = reg
            .control(
                &mut host,
                MODULE_ID,
                "set_volume",
                &json!({ "stream": 99, "index": 1 }),
            )
            .expect_err("bad stream rejected");
        assert!(matches!(bad, ServiceError::ModuleRejected { .. }));

        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["fidelity"], "scripted");
        assert_eq!(status["stream_volumes"][3], 12);
    }
}
