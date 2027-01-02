use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use raydo_aidl::MethodInfo;
use raydo_parcel::{BinderId, Parcel, ParcelFd};
use serde_json::{json, Value as JsonValue};
use sha2::{Digest, Sha256};

use crate::ams::IntentFacts;
use crate::error::{Result, ServiceError};
use crate::exception::write_no_exception;
use crate::host::{CallResult, CompositorSlot, NodeRegistrar, PendingDelivery, ServiceHost, ServiceObject};
use crate::module::{
    AttachMode, Budget, ControlOp, Module, ModuleConfig, ModuleManifest, ModuleReport, Profile,
    SecurityClass, ServiceProvide,
};
use crate::permissions::{PermissionStore, PERMISSION_GRANTED, SYSTEM_UID};
use crate::refs::GuestRefs;
use crate::value::{Parcelable, Value};

mod capture;
mod effects;
mod record;
mod sink;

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
pub const AUDIO_RECORD_DESCRIPTOR: &str = "android.media.IAudioRecord";
pub const AUDIO_FOCUS_DISPATCHER_DESCRIPTOR: &str = "android.media.IAudioFocusDispatcher";

const CBLK_HEADER_BYTES: usize = 0xe8;
const CBLK_OFF_SERVER: u64 = 0x00;
const CBLK_OFF_FUTEX: u64 = 0x08;
const CBLK_OFF_START_THRESHOLD: u64 = 0xac;
const CBLK_OFF_FLAGS: u64 = 0xb0;
const CBLK_OFF_FRONT: u64 = 0xb8;
const CBLK_OFF_REAR: u64 = 0xbc;
const CBLK_OFF_STATIC_SEQ: u64 = 0xdc;
const CBLK_OFF_STATIC_POS: u64 = 0xe0;
const CBLK_OFF_STATIC_LOOP: u64 = 0xe4;
const CBLK_FLAG_INVALID: u32 = 0x04;

const MAX_EVENTS: usize = 128;
const MAX_TRANSFER_BYTES: usize = 16 * 1024 * 1024;
const MAX_RETAINED_RELEASED_TRACKS: usize = 32;
const MAX_RETAINED_RELEASED_RECORDS: usize = 32;
const MAX_RECORD_SAMPLE_RATE: i32 = 192_000;
const STATUS_PERMISSION_DENIED: i32 = -1;
const MAX_CAPTURED_PCM_BYTES: usize = 2 * 1024 * 1024;
const MAX_CODEC_CLIENTS: usize = 64;
const EX_SERVICE_SPECIFIC: i32 = -8;
const STATUS_NO_INIT: i32 = -19;
const STATUS_NAME_NOT_FOUND: i32 = -2;
const STATUS_BAD_VALUE: i32 = -22;
const STATUS_INVALID_OPERATION: i32 = -38;
const DEFAULT_SAMPLE_RATE: i32 = 48_000;
const OUTPUT_FRAMES: usize = 960;
const OUTPUT_LATENCY_MS: i32 = 20;
const PRIMARY_OUTPUT_HANDLE: i32 = 2;
const SPEAKER_DEVICE_ID: i32 = 1;
const STREAM_COUNT: usize = 12;
const STREAM_MUSIC: i32 = 3;

const TX_METRICS_SUBMIT_BUFFER: u32 = 1;

const TX_RM_CONFIG: u32 = 1;
const TX_RM_ADD_RESOURCE: u32 = 2;
const TX_RM_REMOVE_RESOURCE: u32 = 3;
const TX_RM_REMOVE_CLIENT: u32 = 4;
const TX_RM_RECLAIM_RESOURCE: u32 = 5;
const TX_RM_NOTIFY_CLIENT_CREATED: u32 = 10;
const TX_RM_NOTIFY_CLIENT_STARTED: u32 = 11;
const TX_RM_NOTIFY_CLIENT_STOPPED: u32 = 12;
const TX_RM_NOTIFY_CLIENT_CONFIG_CHANGED: u32 = 13;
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
const TX_AF_SET_PARAMETERS: u32 = 21;
const TX_AF_GET_PARAMETERS: u32 = 22;
const TX_AF_REGISTER_CLIENT: u32 = 23;
const TX_AF_GET_INPUT_BUFFER_SIZE: u32 = 24;
const TX_AF_NEW_AUDIO_UNIQUE_ID: u32 = 35;
const TX_AF_ACQUIRE_AUDIO_SESSION_ID: u32 = 36;
const TX_AF_RELEASE_AUDIO_SESSION_ID: u32 = 37;
const TX_AF_QUERY_NUMBER_EFFECTS: u32 = 38;
const TX_AF_QUERY_EFFECT: u32 = 39;
const TX_AF_GET_EFFECT_DESCRIPTOR: u32 = 40;
const TX_AF_CREATE_EFFECT: u32 = 41;
const TX_AF_CREATE_RECORD: u32 = 2;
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
const TX_AP_GET_OFFLOAD_SUPPORT: u32 = 41;
const TX_AP_IS_DIRECT_OUTPUT_SUPPORTED: u32 = 42;
const TX_AP_LIST_AUDIO_PORTS: u32 = 43;
const TX_AP_LIST_DECLARED_DEVICE_PORTS: u32 = 44;
const TX_AP_GET_AUDIO_PORT: u32 = 45;
const TX_AP_LIST_AUDIO_PATCHES: u32 = 48;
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

const TX_RECORD_START: u32 = 1;
const TX_RECORD_STOP: u32 = 2;
const TX_RECORD_GET_ACTIVE_MICROPHONES: u32 = 3;
const TX_RECORD_SET_PREFERRED_MICROPHONE_DIRECTION: u32 = 4;
const TX_RECORD_SET_PREFERRED_MICROPHONE_FIELD_DIMENSION: u32 = 5;
const TX_RECORD_SHARE_AUDIO_HISTORY: u32 = 6;

const AUDIO_RECORDING_CONFIGURATION_CLASS: &str = "android.media.AudioRecordingConfiguration";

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

const CONTROL_OPS: [ControlOp; 11] = [
    ControlOp {
        name: "status",
        args: "none",
    },
    ControlOp {
        name: "codecs",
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
        name: "set_frame",
        args: "{source: string, pattern?: string, path?: string, base64?: string, width?: u32, height?: u32, count?: u64}",
    },
    ControlOp {
        name: "capture_audio",
        args: "{path: string, track_id?: u32}",
    },
    ControlOp {
        name: "set_microphone",
        args: "optional {source?: \"silence\"|\"wav\", path?: string, loop?: bool}",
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
        summary: "In-process APEX Codec2/Extractor/MediaPlayer bridge, AudioFlinger/AudioPolicy/AudioTrack PCM sink, AudioRecord microphone source, and Surface/GLES video frame accounting",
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
        attach: AttachMode::AtLaunch,
        controls: &CONTROL_OPS,
        security: SecurityClass::InProcess,
    };
    &MANIFEST
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackState {
    Stopped,
    Playing,
    /// Stopped by the client: the rest of the buffer still plays.
    Stopping,
    Paused,
    Released,
}

impl TrackState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Playing => "playing",
            Self::Stopping => "stopping",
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
    /// Its client called `acquireAudioSessionId`.
    holds_session: bool,
    owner_pid: i32,
    owner_uid: u32,
    usage: i32,
    source: i32,
    attr_flags: i32,
    tags: String,
    stream_type: i32,
    sample_rate: i32,
    channels: usize,
    bits_per_sample: usize,
    is_float_pcm: bool,
    frame_size: usize,
    frame_count: usize,
    mode: TrackMode,
    state: TrackState,
    cblk_file: Option<File>,
    static_file: Option<(File, u64, usize)>,
    frames_written: u64,
    non_silent_frames: u64,
    head_advanced: bool,
    underruns: u64,
    read_errors: u64,
    peak_pcm: f64,
    sum_sq: f64,
    sample_count: u64,
    pcm_hasher: Sha256,
    captured_pcm: VecDeque<u8>,
    captured_pcm_dropped: u64,
    emitted_pcm: VecDeque<u8>,
    emitted_pcm_dropped: u64,
    clock: sink::SinkClock,
}

const MAX_TRACK_CAPTURED_PCM_BYTES: usize = 512 * 1024;
const MAX_PCM_CAPTURED_BYTES: usize = MAX_TRACK_CAPTURED_PCM_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PcmFormat {
    sample_rate: i32,
    channels: usize,
    bits_per_sample: usize,
    is_float: bool,
    frame_size: usize,
}

#[derive(Debug)]
struct PcmCapture {
    record_wav: bool,
    hasher: Sha256,
    wav_ring: VecDeque<u8>,
    dropped_bytes: u64,
    format: Option<PcmFormat>,
    mixed_formats: bool,
}

impl PcmCapture {
    fn new(record_wav: bool) -> Self {
        Self {
            record_wav,
            hasher: Sha256::new(),
            wav_ring: VecDeque::new(),
            dropped_bytes: 0,
            format: None,
            mixed_formats: false,
        }
    }

    fn clear(&mut self) {
        self.hasher = Sha256::new();
        self.wav_ring.clear();
        self.dropped_bytes = 0;
        self.format = None;
        self.mixed_formats = false;
    }

    fn record(&mut self, bytes: &[u8], format: PcmFormat) {
        self.hasher.update(bytes);
        if !self.record_wav || bytes.is_empty() {
            return;
        }
        match self.format {
            Some(current) if current != format => self.mixed_formats = true,
            _ => {}
        }
        self.format = Some(format);
        push_ring_bounded(
            &mut self.wav_ring,
            &mut self.dropped_bytes,
            bytes,
            MAX_CAPTURED_PCM_BYTES,
            format.frame_size,
        );
    }

    fn sha256_hex(&self) -> String {
        format_hex(&self.hasher.clone().finalize())
    }
}

fn push_ring_bounded(
    ring: &mut VecDeque<u8>,
    dropped: &mut u64,
    bytes: &[u8],
    cap: usize,
    frame_size: usize,
) {
    let frame = frame_size.max(1);
    let cap = cap - cap % frame;
    let bytes = &bytes[..bytes.len() - bytes.len() % frame];
    if bytes.is_empty() || cap == 0 {
        return;
    }
    if bytes.len() >= cap {
        let overflow = ring.len() as u64 + (bytes.len() - cap) as u64;
        *dropped = dropped.saturating_add(overflow);
        ring.clear();
        ring.extend(&bytes[bytes.len() - cap..]);
        return;
    }
    let excess = (ring.len() + bytes.len()).saturating_sub(cap);
    if excess > 0 {
        let evict = excess.div_ceil(frame) * frame;
        let evict = evict.min(ring.len());
        ring.drain(..evict);
        *dropped = dropped.saturating_add(evict as u64);
    }
    ring.extend(bytes);
}

impl AudioTrackRecord {
    fn read_cblk_u32(&self, offset: u64) -> u32 {
        let mut buf = [0u8; 4];
        match self.cblk_file.as_ref().map(|f| f.read_exact_at(&mut buf, offset)) {
            Some(Ok(())) => u32::from_le_bytes(buf),
            _ => 0,
        }
    }

    fn write_cblk_u32(&self, offset: u64, value: u32) {
        if let Some(file) = self.cblk_file.as_ref() {
            let _ = file.write_all_at(&value.to_le_bytes(), offset);
        }
    }

    fn live_fds(&self) -> usize {
        usize::from(self.cblk_file.is_some()) + usize::from(self.static_file.is_some())
    }

    fn clear_stats(&mut self) {
        self.frames_written = 0;
        self.non_silent_frames = 0;
        self.head_advanced = false;
        self.underruns = 0;
        self.read_errors = 0;
        self.peak_pcm = 0.0;
        self.sum_sq = 0.0;
        self.sample_count = 0;
        self.pcm_hasher = Sha256::new();
        self.captured_pcm.clear();
        self.captured_pcm_dropped = 0;
        self.emitted_pcm.clear();
        self.emitted_pcm_dropped = 0;
    }

    fn release_resources(&mut self) {
        if self.cblk_file.is_some() {
            let flags = self.read_cblk_u32(CBLK_OFF_FLAGS);
            self.write_cblk_u32(CBLK_OFF_FLAGS, flags | CBLK_FLAG_INVALID);
        }
        self.cblk_file = None;
        self.static_file = None;
        self.captured_pcm.clear();
        self.emitted_pcm.clear();
        self.state = TrackState::Released;
        self.clock.active = false;
    }

    fn pcm_format(&self) -> PcmFormat {
        PcmFormat {
            sample_rate: self.sample_rate.max(1),
            channels: self.channels.max(1),
            bits_per_sample: self.bits_per_sample.max(8),
            is_float: self.is_float_pcm,
            frame_size: self.frame_size.max(1),
        }
    }

    fn ingest_pcm_bytes(&mut self, capture: &mut PcmCapture, bytes: &[u8]) {
        if bytes.is_empty() || self.frame_size == 0 {
            return;
        }
        let frames = bytes.len() / self.frame_size;
        if frames == 0 {
            return;
        }
        let valid_bytes = &bytes[..frames * self.frame_size];
        self.pcm_hasher.update(valid_bytes);
        capture.record(valid_bytes, self.pcm_format());
        if capture.record_wav {
            push_ring_bounded(
                &mut self.captured_pcm,
                &mut self.captured_pcm_dropped,
                valid_bytes,
                MAX_TRACK_CAPTURED_PCM_BYTES,
                self.frame_size,
            );
        }
        push_ring_bounded(
            &mut self.emitted_pcm,
            &mut self.emitted_pcm_dropped,
            valid_bytes,
            MAX_TRACK_CAPTURED_PCM_BYTES,
            self.frame_size,
        );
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

    fn rms_db(&self) -> f64 {
        rms_db_of(self.sum_sq, self.sample_count)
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
            "server_head": self.clock.released,
            "head_advanced": self.head_advanced,
            "peak_pcm": self.peak_pcm,
            "rms_db": self.rms_db(),
            "pcm_sha256": self.pcm_sha256_hex(),
            "underruns": self.underruns,
            "read_errors": self.read_errors,
            "live_fds": self.live_fds(),
        })
    }
}

fn rms_db_of(sum_sq: f64, samples: u64) -> f64 {
    if samples == 0 || sum_sq <= 0.0 {
        return -96.0;
    }
    let rms = (sum_sq / samples as f64).sqrt();
    if rms <= 1e-12 {
        -96.0
    } else {
        (20.0 * rms.log10()).max(-96.0)
    }
}

#[derive(Debug, Default, Clone)]
struct RetiredTotals {
    tracks: usize,
    frames_written: u64,
    non_silent_frames: u64,
    peak_pcm: f64,
    sum_sq: f64,
    sample_count: u64,
    underruns: u64,
    read_errors: u64,
    head_advanced: bool,
}

impl RetiredTotals {
    fn absorb(&mut self, track: &AudioTrackRecord) {
        self.tracks = self.tracks.saturating_add(1);
        self.frames_written = self.frames_written.saturating_add(track.frames_written);
        self.non_silent_frames = self.non_silent_frames.saturating_add(track.non_silent_frames);
        if track.peak_pcm > self.peak_pcm {
            self.peak_pcm = track.peak_pcm;
        }
        self.sum_sq += track.sum_sq;
        self.sample_count = self.sample_count.saturating_add(track.sample_count);
        self.underruns = self.underruns.saturating_add(track.underruns);
        self.read_errors = self.read_errors.saturating_add(track.read_errors);
        self.head_advanced |= track.head_advanced;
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
    owner_pid: i32,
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

#[derive(Debug, Clone)]
struct CodecClientRecord {
    id: i64,
    owner_pid: i32,
    pid: i32,
    uid: i32,
    name: String,
    state: String,
    is_encoder: bool,
    is_hardware: bool,
    width: i32,
    height: i32,
}

impl CodecClientRecord {
    fn to_json(&self) -> JsonValue {
        json!({
            "id": self.id,
            "pid": self.pid,
            "uid": self.uid,
            "name": self.name,
            "state": self.state,
            "is_encoder": self.is_encoder,
            "is_hardware": self.is_hardware,
            "width": self.width,
            "height": self.height,
        })
    }
}

#[derive(Debug)]
struct MediaPlaybackState {
    profile: Profile,
    detached: bool,
    /// The Session's one owner of stream volume, mute and audio mode, shared
    /// with the core `audio` service and `media.session`.
    shared: SharedAudio,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    ringer_mode_external: i32,
    ringer_mode_internal: i32,
    master_volume: f32,
    speakerphone_on: bool,
    bluetooth_sco_on: bool,
    bluetooth_a2dp_on: bool,
    tracks: Vec<AudioTrackRecord>,
    records: Vec<record::AudioRecordRecord>,
    policies: Vec<capture::Policy>,
    projection: Option<Arc<crate::projection::ProjectionState>>,
    next_policy_id: u32,
    microphone: record::MicrophoneSource,
    next_track_id: u32,
    next_record_id: u32,
    next_input_id: i32,
    next_unique_id: i32,
    /// `acquireAudioSessionId` counts per session and process.
    session_refs: BTreeMap<(i32, i32), u32>,
    next_port_id: i32,
    focus_stack: Vec<FocusClient>,
    submix_full_volume: Vec<(BinderId, i32)>,
    effects: effects::EffectTable,
    refs: GuestRefs,
    events: VecDeque<JsonValue>,
    injected_errors: BTreeMap<String, i32>,
    last_attr: OutputAttrSummary,
    active_outputs: i32,
    capture: PcmCapture,
    retired: RetiredTotals,
    retired_records: record::RetiredRecordTotals,
    codec_clients: Vec<CodecClientRecord>,
    video_frames_baseline: u64,
    scripted_video_frames: u64,
    scripted_frame_source: Option<JsonValue>,
}

impl MediaPlaybackState {
    fn new(profile: Profile, shared: SharedAudio) -> Self {
        Self::with_permissions(profile, shared, None)
    }

    fn with_permissions(
        profile: Profile,
        shared: SharedAudio,
        permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
    ) -> Self {
        Self {
            profile,
            detached: false,
            shared,
            permissions,
            ringer_mode_external: 2,
            ringer_mode_internal: 2,
            master_volume: 1.0,
            speakerphone_on: false,
            bluetooth_sco_on: false,
            bluetooth_a2dp_on: false,
            tracks: Vec::new(),
            records: Vec::new(),
            policies: Vec::new(),
            projection: None,
            next_policy_id: 1,
            microphone: record::MicrophoneSource::default(),
            next_track_id: 1,
            next_record_id: 1,
            next_input_id: 1,
            next_unique_id: 100,
            session_refs: BTreeMap::new(),
            next_port_id: 10,
            focus_stack: Vec::new(),
            submix_full_volume: Vec::new(),
            effects: effects::EffectTable::default(),
            refs: GuestRefs::new(),
            events: VecDeque::new(),
            injected_errors: BTreeMap::new(),
            last_attr: OutputAttrSummary::default(),
            active_outputs: 0,
            capture: PcmCapture::new(profile == Profile::Real),
            retired: RetiredTotals::default(),
            retired_records: record::RetiredRecordTotals::default(),
            codec_clients: Vec::new(),
            video_frames_baseline: 0,
            scripted_video_frames: 0,
            scripted_frame_source: None,
        }
    }

    fn reset(&mut self) {
        self.tracks.retain(|t| t.state != TrackState::Released);
        for track in &mut self.tracks {
            track.clear_stats();
        }
        self.records.retain(|r| r.state != record::RecordState::Released);
        for rec in &mut self.records {
            rec.clear_stats();
        }
        self.effects.reset();
        self.capture.clear();
        self.retired = RetiredTotals::default();
        self.retired_records = record::RetiredRecordTotals::default();
        self.events.clear();
        self.injected_errors.clear();
        self.scripted_video_frames = 0;
        self.scripted_frame_source = None;
    }

    fn release_record(&mut self, record_id: u32) -> bool {
        self.pump_records();
        let Some(rec) = self
            .records
            .iter_mut()
            .find(|r| r.id == record_id && r.state != record::RecordState::Released)
        else {
            return false;
        };
        rec.release_resources();
        self.push_event("record_release", json!({ "record_id": record_id }));
        self.prune_released_records();
        true
    }

    fn release_records_where(
        &mut self,
        kind: &str,
        pred: impl Fn(&record::AudioRecordRecord) -> bool,
    ) -> usize {
        self.pump_records();
        let ids: Vec<u32> = self
            .records
            .iter()
            .filter(|r| r.state != record::RecordState::Released && pred(r))
            .map(|r| r.id)
            .collect();
        for id in &ids {
            if let Some(rec) = self.records.iter_mut().find(|r| r.id == *id) {
                rec.release_resources();
            }
            self.push_event(kind, json!({ "record_id": id }));
        }
        self.prune_released_records();
        ids.len()
    }

    fn prune_released_records(&mut self) {
        let mut released = self
            .records
            .iter()
            .filter(|r| r.state == record::RecordState::Released)
            .count();
        while released > MAX_RETAINED_RELEASED_RECORDS {
            let Some(pos) = self
                .records
                .iter()
                .position(|r| r.state == record::RecordState::Released)
            else {
                break;
            };
            let old = self.records.remove(pos);
            self.retired_records.absorb(&old);
            released -= 1;
        }
    }

    fn pump_records(&mut self) {
        let audio = lock_audio(&self.shared);
        capture::route_playback_capture(
            &mut self.tracks,
            &mut self.records,
            &self.policies,
            &audio,
        );
        drop(audio);
        let Self {
            records,
            microphone,
            ..
        } = self;
        let now = sink::sink_now();
        for rec in records.iter_mut() {
            rec.pump(&microphone.source, now);
        }
    }

    fn package_for_uid(&self, uid: u32) -> String {
        self.permissions
            .as_ref()
            .and_then(|store| {
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .package_for_uid(uid)
            })
            .unwrap_or_default()
    }

    fn microphone_json(&self) -> JsonValue {
        let source = &self.microphone.source;
        let source_frames = if source.channels > 0 {
            source.frames.len() / source.channels
        } else {
            0
        };
        let duration_ms = if source.sample_rate > 0 {
            source_frames as u64 * 1000 / u64::from(source.sample_rate)
        } else {
            0
        };
        let mut frames_read = self.retired_records.frames_read;
        let mut frames_produced = self.retired_records.frames_produced;
        let mut overruns = self.retired_records.overruns;
        let mut active_records = 0usize;
        for rec in &self.records {
            frames_read = frames_read.saturating_add(rec.frames_read);
            frames_produced = frames_produced.saturating_add(rec.frames_produced);
            overruns = overruns.saturating_add(rec.overruns);
            if rec.state == record::RecordState::Recording {
                active_records += 1;
            }
        }
        let records: Vec<JsonValue> = self.records.iter().map(record::AudioRecordRecord::to_json).collect();
        json!({
            "source": source.kind,
            "path": source.path,
            "loop": source.loop_playback,
            "sample_rate": source.sample_rate,
            "channels": source.channels,
            "source_frames": source_frames,
            "duration_ms": duration_ms,
            "source_config": source.summary_json(),
            "recording": active_records > 0,
            "active_records": active_records,
            "frames_read": frames_read,
            "frames_produced": frames_produced,
            "overruns": overruns,
            "live_fds": self.records.iter().map(record::AudioRecordRecord::live_fds).sum::<usize>(),
            "records": records,
        })
    }

    fn release_track(&mut self, track_id: u32) -> bool {
        self.pump_playing();
        let Some(track) = self
            .tracks
            .iter_mut()
            .find(|t| t.id == track_id && t.state != TrackState::Released)
        else {
            return false;
        };
        track.release_resources();
        self.push_event("track_release", json!({ "track_id": track_id }));
        self.prune_released();
        self.publish_music_active();
        true
    }

    fn release_tracks_where(&mut self, kind: &str, pred: impl Fn(&AudioTrackRecord) -> bool) -> usize {
        self.pump_playing();
        let ids: Vec<u32> = self
            .tracks
            .iter()
            .filter(|t| t.state != TrackState::Released && pred(t))
            .map(|t| t.id)
            .collect();
        for id in &ids {
            if let Some(track) = self.tracks.iter_mut().find(|t| t.id == *id) {
                track.release_resources();
            }
            self.push_event(kind, json!({ "track_id": id }));
        }
        self.prune_released();
        self.publish_music_active();
        ids.len()
    }

    /// Count one `acquireAudioSessionId` of the calling process. An
    /// `AudioTrack` or `AudioRecord` makes this call right after its creation.
    fn acquire_audio_session(&mut self, session: i32) {
        let pid = raydo_parcel::calling_pid();
        *self.session_refs.entry((session, pid)).or_insert(0) += 1;
        let new_track = |t: &&mut AudioTrackRecord| {
            t.session_id == session && t.owner_pid == pid && !t.holds_session
        };
        if let Some(track) = self.tracks.iter_mut().find(new_track) {
            track.holds_session = true;
            return;
        }
        let new_record = |r: &&mut record::AudioRecordRecord| {
            r.session_id == session && r.owner_pid == pid && !r.holds_session
        };
        if let Some(rec) = self.records.iter_mut().find(new_record) {
            rec.holds_session = true;
        }
    }

    /// Drop one `acquireAudioSessionId` of the calling process. The destructor
    /// of an `AudioTrack` or `AudioRecord` stops it and then makes this call;
    /// an `AudioEffect` makes it too. An object is gone when the process holds
    /// the session fewer times than it has live holders: this is the oldest
    /// track that does not play, else the oldest record.
    fn release_audio_session(&mut self, session: i32) {
        let pid = raydo_parcel::calling_pid();
        let Some(count) = self.session_refs.get_mut(&(session, pid)) else {
            self.release_tracks_where("track_release", |t| t.session_id == session);
            self.release_records_where("record_release", |r| {
                r.session_id == session && r.owner_pid == pid
            });
            return;
        };
        *count -= 1;
        let count = *count as usize;
        if count == 0 {
            self.session_refs.remove(&(session, pid));
        }
        let mut holders: Vec<&AudioTrackRecord> = self
            .tracks
            .iter()
            .filter(|t| t.session_id == session && t.owner_pid == pid && t.holds_session)
            .filter(|t| t.state != TrackState::Released)
            .collect();
        let record_ids: Vec<u32> = self
            .records
            .iter()
            .filter(|r| {
                r.session_id == session
                    && r.owner_pid == pid
                    && r.holds_session
                    && r.state != record::RecordState::Released
            })
            .map(|r| r.id)
            .collect();
        if holders.len() + record_ids.len() > count {
            if holders.is_empty() {
                self.release_record(record_ids[0]);
            } else {
                holders.sort_by_key(|t| t.state == TrackState::Playing);
                let gone = holders[0].id;
                self.release_track(gone);
            }
        }
    }

    fn prune_released(&mut self) {
        let mut released = self
            .tracks
            .iter()
            .filter(|t| t.state == TrackState::Released)
            .count();
        while released > MAX_RETAINED_RELEASED_TRACKS {
            let Some(pos) = self
                .tracks
                .iter()
                .position(|t| t.state == TrackState::Released)
            else {
                break;
            };
            let old = self.tracks.remove(pos);
            self.retired.absorb(&old);
            released -= 1;
        }
    }

    fn live_track(&mut self, track_id: u32) -> Option<&mut AudioTrackRecord> {
        self.tracks
            .iter_mut()
            .find(|t| t.id == track_id && t.state != TrackState::Released)
    }

    fn release_focus_refs(&mut self, old: &FocusClient) {
        for id in [old.dispatcher, old.token].into_iter().flatten() {
            if !capture::refs_in_use(
                &self.policies,
                &self.focus_stack,
                &self.submix_full_volume,
                id,
            ) {
                self.refs.release(id);
            }
        }
    }

    fn live_fds(&self) -> usize {
        self.tracks.iter().map(AudioTrackRecord::live_fds).sum()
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

    /// Tell the shared audio state whether a track plays now
    /// (`IAudioService.isMusicActive` and the `musicOnly` volume keys).
    fn publish_music_active(&self) {
        lock_audio(&self.shared).set_music_active(self.any_playing());
    }

    fn pump_playing(&mut self) {
        let Self {
            tracks,
            capture,
            ..
        } = self;
        let now = sink::sink_now();
        let was_active = tracks.iter().any(AudioTrackRecord::is_active);
        for track in tracks.iter_mut() {
            track.pump(capture, now);
        }
        if was_active && !self.any_playing() {
            self.publish_music_active();
        }
        self.pump_records();
    }

    pub(super) fn has_permission(&self, uid: u32, permission: &str) -> bool {
        match &self.permissions {
            Some(store) => {
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .check_uid_permission(uid, permission)
                    == crate::permissions::PERMISSION_GRANTED
            }
            None => matches!(uid % 100_000, 0 | 1000),
        }
    }

    fn any_playing(&self) -> bool {
        self.tracks.iter().any(AudioTrackRecord::is_active)
    }

    /// The profile's label. It names every effect that was enabled while the
    /// samples were measured, because no effect changes a sample here.
    fn fidelity(&self) -> String {
        let base = fidelity_label(self.profile);
        let Some(names) = self.effects.mark() else {
            return base.to_string();
        };
        let mark = format!("effects-unprocessed:{names}");
        match base.strip_suffix(')') {
            Some(open) => format!("{open},{mark})"),
            None => format!("{base}({mark})"),
        }
    }

    fn audio_metrics_json(&self) -> JsonValue {
        let mut total_frames = self.retired.frames_written;
        let mut total_non_silent = self.retired.non_silent_frames;
        let mut peak_pcm = self.retired.peak_pcm;
        let mut total_sum_sq = self.retired.sum_sq;
        let mut total_samples = self.retired.sample_count;
        let mut total_underruns = self.retired.underruns;
        let mut total_read_errors = self.retired.read_errors;
        let mut any_head_advanced = self.retired.head_advanced;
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
            total_read_errors = total_read_errors.saturating_add(track.read_errors);
            any_head_advanced |= track.head_advanced;
            if track.is_active() {
                active_tracks += 1;
            }
        }
        let combined_sha256 = self.capture.sha256_hex();
        let tracks_json: Vec<JsonValue> = self.tracks.iter().map(AudioTrackRecord::to_json).collect();
        json!({
            "fidelity": self.fidelity(),
            "has_audio_frames": total_frames > 0,
            "has_non_silent_audio": total_non_silent > 0,
            "head_advanced": any_head_advanced,
            "frames_written": total_frames,
            "non_silent_frames": total_non_silent,
            "peak_pcm": peak_pcm,
            "rms_db": rms_db_of(total_sum_sq, total_samples),
            "pcm_sha256": combined_sha256,
            "underruns": total_underruns,
            "read_errors": total_read_errors,
            "active_tracks": active_tracks,
            "total_tracks": self.tracks.len() + self.retired.tracks,
            "retired_tracks": self.retired.tracks,
            "live_fds": self.live_fds(),
            "tracks": tracks_json,
            "effects": self.effects.to_json(),
            "effects_note": self.effects.note(),
        })
    }

    fn video_frames_rendered(&self, host_video_frames: u64) -> u64 {
        let host_delta = host_video_frames.saturating_sub(self.video_frames_baseline);
        host_delta.saturating_add(self.scripted_video_frames)
    }

    fn codecs_json(&self) -> JsonValue {
        let active: Vec<JsonValue> = self
            .codec_clients
            .iter()
            .filter(|c| c.state != "removed")
            .map(CodecClientRecord::to_json)
            .collect();
        json!({
            "fidelity": self.fidelity(),
            "active_count": active.len(),
            "active": active,
            "seen_total": self.codec_clients.len(),
        })
    }

    fn status_json_with_video(&self, host_video_frames: u64) -> JsonValue {
        let audio = self.audio_metrics_json();
        let video_frames = self.video_frames_rendered(host_video_frames);
        let active_codecs: Vec<JsonValue> = self
            .codec_clients
            .iter()
            .filter(|c| c.state != "removed")
            .map(CodecClientRecord::to_json)
            .collect();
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
            "fidelity": self.fidelity(),
            "mode": lock_audio(&self.shared).mode(),
            "is_music_active": self.any_playing(),
            "stream_volumes": lock_audio(&self.shared).stream_volumes(),
            "focus_owner": focus_owner,
            "focus_stack_len": self.focus_stack.len(),
            "audio_policies": capture::policies_json(&self.policies),
            "events_count": self.events.len(),
            "injected_errors": self.injected_errors,
            "audio_tracks": audio["active_tracks"],
            "audio_focus_owner": focus_owner,
            "frames_written": audio["frames_written"],
            "non_silent_frames": audio["non_silent_frames"],
            "rms_db": audio["rms_db"],
            "has_audio_frames": audio["has_audio_frames"],
            "has_non_silent_audio": audio["has_non_silent_audio"],
            "head_advanced": audio["head_advanced"],
            "video_frames_rendered": video_frames,
            "has_video_frames": video_frames > 0,
            "has_at_least_3_video_frames": video_frames >= 3,
            "codecs": active_codecs,
            "effects": audio["effects"],
            "effects_note": audio["effects_note"],
            "audio": audio,
            "microphone": self.microphone_json(),
        })
    }

    fn upsert_codec_client(
        &mut self,
        id: i64,
        pid: i32,
        uid: i32,
        name: String,
        state: &str,
        config: Option<(bool, bool, i32, i32)>,
    ) {
        let owner_pid = raydo_parcel::calling_pid();
        if let Some(existing) = self
            .codec_clients
            .iter_mut()
            .find(|c| c.id == id && c.owner_pid == owner_pid)
        {
            if !name.is_empty() {
                existing.name = name;
            }
            existing.state = state.to_string();
            if let Some((is_encoder, is_hardware, width, height)) = config {
                existing.is_encoder = is_encoder;
                existing.is_hardware = is_hardware;
                if width > 0 {
                    existing.width = width;
                }
                if height > 0 {
                    existing.height = height;
                }
            }
            return;
        }
        if self.codec_clients.len() >= MAX_CODEC_CLIENTS {
            if let Some(pos) = self.codec_clients.iter().position(|c| c.state == "removed") {
                self.codec_clients.remove(pos);
            } else {
                self.codec_clients.remove(0);
            }
        }
        let (is_encoder, is_hardware, width, height) = config.unwrap_or((false, false, 0, 0));
        self.codec_clients.push(CodecClientRecord {
            id,
            owner_pid,
            pid,
            uid,
            name,
            state: state.to_string(),
            is_encoder,
            is_hardware,
            width,
            height,
        });
    }
}

fn encode_wav_bytes(pcm: &[u8], format: PcmFormat) -> Vec<u8> {
    let sr = u32::try_from(format.sample_rate.max(1)).unwrap_or(44_100);
    let ch = u16::try_from(format.channels.max(1)).unwrap_or(1);
    let bps = u16::try_from(format.bits_per_sample.max(8)).unwrap_or(16);
    let block_align = ch.saturating_mul(bps / 8).max(1);
    let byte_rate = sr.saturating_mul(u32::from(block_align));
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let tag: u16 = if format.is_float { 3 } else { 1 };
    let fmt_len: u32 = if format.is_float { 18 } else { 16 };
    let fact_len: u32 = if format.is_float { 12 } else { 0 };
    let pad = data_len & 1;
    let riff_len = 4u32
        .saturating_add(8)
        .saturating_add(fmt_len)
        .saturating_add(fact_len)
        .saturating_add(8)
        .saturating_add(data_len)
        .saturating_add(pad);
    let mut out = Vec::with_capacity(12 + 8 + fmt_len as usize + fact_len as usize + 8 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&fmt_len.to_le_bytes());
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bps.to_le_bytes());
    if format.is_float {
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(b"fact");
        out.extend_from_slice(&4u32.to_le_bytes());
        let frames = u32::try_from(pcm.len() / usize::from(block_align)).unwrap_or(u32::MAX);
        out.extend_from_slice(&frames.to_le_bytes());
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&pcm[..data_len as usize]);
    if pad == 1 {
        out.push(0);
    }
    out
}

fn lock(state: &Arc<Mutex<MediaPlaybackState>>) -> MutexGuard<'_, MediaPlaybackState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

type SharedAudio = Arc<Mutex<crate::misc::AudioState>>;

fn lock_audio(state: &SharedAudio) -> MutexGuard<'_, crate::misc::AudioState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn fidelity_label(profile: Profile) -> &'static str {
    match profile {
        Profile::Real => "real(swcodec,null-audio-sink)",
        Profile::Scripted => "scripted",
        Profile::Stub => "stub",
        Profile::Off => "off",
        Profile::Microg => "microg",
    }
}

fn profile_budget(profile: Profile) -> Budget {
    match profile {
        Profile::Off | Profile::Microg => Budget {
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

fn write_service_specific(reply: &mut Parcel, message: &str, code: i32) -> Result<()> {
    reply.write_int32(EX_SERVICE_SPECIFIC);
    reply.write_string16(message)?;
    reply.write_int32(0);
    reply.write_int32(code);
    Ok(())
}

fn reject_record_permission_denied(
    st: &mut MediaPlaybackState,
    reply: &mut Parcel,
    detail: &str,
) -> Result<bool> {
    write_service_specific(reply, detail, STATUS_PERMISSION_DENIED)?;
    st.push_event(
        "record_rejected",
        json!({ "code": STATUS_PERMISSION_DENIED, "detail": detail }),
    );
    Ok(true)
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
    let mut cloned_fd: Option<File> = None;
    let mut offset = 0i64;
    let mut size = 0i64;
    read_parcelable_bounded(data, |p, end| {
        if p.data_position() < end && p.read_parcelable_marker()? {
            let has_comm = p.read_int32()?;
            let raw_fd = p.read_file_descriptor()?.ok_or_else(|| {
                rejected("createTrack: shared buffer region carries a null descriptor")
            })?;
            let borrowed = p.borrowed_file_descriptor(raw_fd).ok_or_else(|| {
                rejected("createTrack: shared buffer descriptor is not owned by the request")
            })?;
            if !ParcelFd::is_shared_memory(borrowed) {
                return Err(rejected("createTrack: shared buffer is not shared memory"));
            }
            let duped = ParcelFd::dup(borrowed).map_err(|e| {
                rejected(format!("createTrack: cannot duplicate shared buffer descriptor: {e}"))
            })?;
            cloned_fd = Some(File::from(duped.into_owned()));
            if has_comm != 0 && p.data_position() < end {
                let _ = p.read_file_descriptor();
            }
        }
        if p.data_position() < end {
            offset = p.read_int64()?;
        }
        if p.data_position() < end {
            size = p.read_int64()?;
        }
        if p.data_position() < end {
            let _writable = p.read_bool()?;
        }
        Ok(())
    })?;
    let file = cloned_fd
        .ok_or_else(|| rejected("createTrack: shared buffer region has no descriptor"))?;
    Ok(Some((file, offset, size)))
}

fn validate_static_region(
    file: &File,
    offset: i64,
    size: i64,
    frame_size: usize,
) -> std::result::Result<(u64, usize), String> {
    let off = u64::try_from(offset)
        .map_err(|_| format!("createTrack: shared buffer offset {offset} is negative"))?;
    let len = usize::try_from(size)
        .ok()
        .filter(|len| *len > 0)
        .ok_or_else(|| format!("createTrack: shared buffer size {size} is not positive"))?;
    if len > MAX_TRANSFER_BYTES {
        return Err(format!(
            "createTrack: shared buffer size {len} exceeds the {MAX_TRANSFER_BYTES}-byte transfer cap"
        ));
    }
    if len < frame_size {
        return Err(format!(
            "createTrack: shared buffer size {len} cannot hold one {frame_size}-byte frame"
        ));
    }
    let end = off
        .checked_add(len as u64)
        .ok_or_else(|| "createTrack: shared buffer offset + size overflows".to_string())?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("createTrack: cannot fstat shared buffer: {e}"))?
        .len();
    if end > file_len {
        return Err(format!(
            "createTrack: shared buffer region [{off}, {end}) exceeds the descriptor size {file_len}"
        ));
    }
    Ok((off, len))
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

/// `AudioSystem::calculateMinFrameCount` for this output: two mixer buffers.
fn min_stream_frames(sample_rate: i32) -> usize {
    let rate = usize::try_from(sample_rate).unwrap_or(1);
    let output_rate = DEFAULT_SAMPLE_RATE as usize;
    let source = OUTPUT_FRAMES.saturating_mul(rate) / output_rate;
    2 * if rate == output_rate { source } else { source.saturating_add(2) }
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

fn is_system_only_record_source(source: i32) -> bool {
    !matches!(source, 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 9 | 10)
}

fn build_audio_recording_configuration(
    rec: &record::AudioRecordRecord,
    client_uid: i32,
    package: &str,
) -> Value {
    let format = || {
        Value::IntArray(Some(vec![
            0x07,
            record::java_encoding(rec.pcm_type),
            rec.sample_rate,
            rec.channel_mask,
            0,
        ]))
    };
    Value::Parcelable(Parcelable::ordered(
        AUDIO_RECORDING_CONFIGURATION_CLASS,
        vec![
            Value::Int(rec.session_id),
            Value::Int(rec.source),
            format(),
            format(),
            Value::Int(0),
            Value::Str(Some(package.to_string())),
            Value::Int(client_uid),
            Value::Int(rec.port_id),
            Value::Bool(false),
            Value::Int(rec.source),
            Value::Int(0),
            Value::Int(0),
        ],
    ))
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

/// `IAudioService` methods that need audio output or focus. The core `audio`
/// service refuses them, so the first one attaches `media.playback`.
const FIRST_USE_AUDIO_METHODS: &[&str] = &[
    "portEvent",
    "recorderEvent",
    "releaseRecorder",
    "trackRecorder",
    "loadSoundEffects",
    "unloadSoundEffects",
    "isSpatializerEnabled",
    "isSpatializerAvailable",
    "isSpatializerAvailableForDevice",
    "canBeSpatialized",
    "hasHeadTracker",
    "isHeadTrackerEnabled",
    "isHeadTrackerAvailable",
    "getSpatializerImmersiveAudioLevel",
    "registerSpatializerCallback",
    "unregisterSpatializerCallback",
    "registerSpatializerHeadTrackingCallback",
    "unregisterSpatializerHeadTrackingCallback",
    "registerHeadTrackerAvailableCallback",
    "registerSpatializerOutputCallback",
    "unregisterSpatializerOutputCallback",
    "isMicrophoneMuted",
    "setMicrophoneMute",
    "setMicrophoneMuteFromSwitch",
    "getRingerModeExternal",
    "getRingerModeInternal",
    "setRingerModeExternal",
    "setRingerModeInternal",
    "isValidRingerMode",
    "isSpeakerphoneOn",
    "setSpeakerphoneOn",
    "isBluetoothScoOn",
    "setBluetoothScoOn",
    "stopBluetoothSco",
    "isBluetoothA2dpOn",
    "setBluetoothA2dpOn",
    "isCameraSoundForced",
    "getUiSoundsStreamType",
    "isVolumeControlUsingVolumeGroups",
    "isStreamAffectedByRingerMode",
    "requestAudioFocus",
    "unregisterAudioFocusClient",
    "getCurrentAudioFocus",
    "getActiveRecordingConfigurations",
    "registerAudioPolicy",
    "unregisterAudioPolicyAsync",
    "unregisterAudioPolicy",
    "addMixForPolicy",
    "removeMixForPolicy",
    "hasRegisteredDynamicPolicy",
];

/// Whether transaction `code` on the service `descriptor` needs
/// `media.playback`: any app transaction on a media service, and only the
/// [`FIRST_USE_AUDIO_METHODS`] on `IAudioService`.
#[must_use]
pub fn is_first_use_op(descriptor: &str, code: u32) -> bool {
    if !(1..=0x00ff_ffff).contains(&code) {
        return false;
    }
    descriptor != AUDIO_SERVICE_DESCRIPTOR
        || raydo_aidl::lookup(descriptor, code)
            .is_some_and(|method| FIRST_USE_AUDIO_METHODS.contains(&method.name.as_str()))
}

/// The attached `audio` service: focus, routing and recorder tracking are
/// answered here, everything else by the core service on the shared state.
struct AudioServiceNode {
    state: Arc<Mutex<MediaPlaybackState>>,
    core: crate::misc::AudioService,
    queued_deliveries: Vec<PendingDelivery>,
}

impl AudioServiceNode {
    fn new(state: Arc<Mutex<MediaPlaybackState>>, core: crate::misc::AudioService) -> Self {
        Self {
            state,
            core,
            queued_deliveries: Vec::new(),
        }
    }
}

impl ServiceObject for AudioServiceNode {
    fn serves_raw(&self, interface: &str, method: &str) -> bool {
        crate::misc::is_audio_player_method(interface, method)
            || (interface == AUDIO_SERVICE_DESCRIPTOR && method == "portEvent")
    }

    fn raw_transact(
        &mut self,
        interface: &str,
        code: u32,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != AUDIO_SERVICE_DESCRIPTOR {
            return Ok(false);
        }
        if lock(&self.state).detached {
            return Err(unsupported(interface, code, "detached"));
        }
        if self.core.raw_transact(interface, code, data, reply)? {
            return Ok(true);
        }
        match code {
            9 => {
                write_no_exception(reply);
                Ok(true)
            }
            _ => Ok(false),
        }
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
            // No SCO link exists, so there is none to stop.
            "stopBluetoothSco" => Vec::new(),
            "portEvent" | "recorderEvent" | "releaseRecorder" => Vec::new(),
            "trackRecorder" => vec![Value::Int(1)],
            "loadSoundEffects" | "unloadSoundEffects" => Vec::new(),
            "isSpatializerEnabled"
            | "isSpatializerAvailable"
            | "isSpatializerAvailableForDevice"
            | "canBeSpatialized"
            | "hasHeadTracker"
            | "isHeadTrackerEnabled"
            | "isHeadTrackerAvailable" => vec![Value::Bool(false)],
            "getSpatializerImmersiveAudioLevel" => vec![Value::Int(0)],
            "registerSpatializerCallback"
            | "unregisterSpatializerCallback"
            | "registerSpatializerHeadTrackingCallback"
            | "unregisterSpatializerHeadTrackingCallback"
            | "registerHeadTrackerAvailableCallback"
            | "registerSpatializerOutputCallback"
            | "unregisterSpatializerOutputCallback" => Vec::new(),
            "isMicrophoneMuted" => vec![Value::Bool(false)],
            "setMicrophoneMute" | "setMicrophoneMuteFromSwitch" => Vec::new(),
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
            "requestAudioFocus" if st.profile == Profile::Stub => vec![Value::Int(1)],
            "abandonAudioFocus" if st.profile == Profile::Stub => vec![Value::Int(1)],
            "unregisterAudioFocusClient" if st.profile == Profile::Stub => Vec::new(),
            "getCurrentAudioFocus" if st.profile == Profile::Stub => vec![Value::Int(0)],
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
                    let replaced = st
                        .focus_stack
                        .iter()
                        .position(|f| f.client_id == client_id)
                        .map(|pos| st.focus_stack.remove(pos));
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
                        owner_pid: raydo_parcel::calling_pid(),
                    });
                    if let Some(old) = replaced {
                        st.release_focus_refs(&old);
                    }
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
                let found = st.focus_stack.iter().position(|f| {
                    f.client_id == client_id
                        && dispatcher.is_none_or(|d| f.dispatcher == Some(d))
                });
                if let Some(pos) = found {
                    let was_owner = pos + 1 == st.focus_stack.len();
                    let old = st.focus_stack.remove(pos);
                    st.release_focus_refs(&old);
                    if was_owner {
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
                    st.release_focus_refs(&old);
                }
                Vec::new()
            }
            "getCurrentAudioFocus" => {
                let gain = st.focus_stack.last().map_or(0, |f| f.focus_gain);
                vec![Value::Int(gain)]
            }
            "registerAudioPolicy" => {
                let uid = raydo_parcel::calling_uid();
                let pid = raydo_parcel::calling_pid();
                let config = args.first().and_then(Value::as_parcelable);
                let callback = args.get(1).and_then(Value::as_binder);
                let has_focus_listener = args.get(2).and_then(Value::as_bool).unwrap_or(false);
                let is_focus_policy = args.get(3).and_then(Value::as_bool).unwrap_or(false);
                let is_test_focus_policy = args.get(4).and_then(Value::as_bool).unwrap_or(false);
                let is_volume_controller = args.get(5).and_then(Value::as_bool).unwrap_or(false);
                let projection = args.get(6).and_then(Value::as_binder);
                let registration = capture::register_audio_policy(
                    &mut st,
                    uid,
                    pid,
                    config,
                    callback,
                    has_focus_listener,
                    is_focus_policy,
                    is_test_focus_policy,
                    is_volume_controller,
                    projection,
                );
                vec![Value::Str(registration)]
            }
            "unregisterAudioPolicyAsync" | "unregisterAudioPolicy" => {
                let callback = args.first().and_then(Value::as_binder);
                capture::unregister_audio_policy(&mut st, callback);
                Vec::new()
            }
            "forceRemoteSubmixFullVolume" => {
                let start = args.first().and_then(Value::as_bool).unwrap_or(false);
                if let Some(callback) = args
                    .get(1)
                    .and_then(Value::as_binder)
                    .filter(|id| !id.is_null())
                {
                    let uid = raydo_parcel::calling_uid();
                    if !st.has_permission(uid, "android.permission.CAPTURE_AUDIO_OUTPUT") {
                        st.push_event("submix_full_volume_denied", json!({ "uid": uid }));
                    } else if start {
                        if !st.submix_full_volume.iter().any(|(id, _)| *id == callback) {
                            st.refs.hold(callback);
                            st.submix_full_volume
                                .push((callback, raydo_parcel::calling_pid()));
                        }
                        let count = st.submix_full_volume.len();
                        st.push_event(
                            "submix_full_volume",
                            json!({ "start": true, "refcount": count }),
                        );
                    } else {
                        let before = st.submix_full_volume.len();
                        st.submix_full_volume.retain(|(id, _)| *id != callback);
                        let changed = st.submix_full_volume.len() != before;
                        let still_used = capture::refs_in_use(
                            &st.policies,
                            &st.focus_stack,
                            &st.submix_full_volume,
                            callback,
                        );
                        if changed && !still_used {
                            st.refs.release(callback);
                        }
                        let count = st.submix_full_volume.len();
                        st.push_event(
                            "submix_full_volume",
                            json!({ "start": false, "refcount": count }),
                        );
                    }
                }
                Vec::new()
            }
            "addMixForPolicy" => {
                let uid = raydo_parcel::calling_uid();
                let config = args.first().and_then(Value::as_parcelable);
                let callback = args.get(1).and_then(Value::as_binder);
                vec![Value::Int(capture::add_mix_for_policy(
                    &mut st, uid, config, callback,
                ))]
            }
            "removeMixForPolicy" => {
                let uid = raydo_parcel::calling_uid();
                let config = args.first().and_then(Value::as_parcelable);
                let callback = args.get(1).and_then(Value::as_binder);
                vec![Value::Int(capture::remove_mix_for_policy(
                    &mut st, uid, config, callback,
                ))]
            }
            "hasRegisteredDynamicPolicy" => vec![Value::Bool(!st.policies.is_empty())],
            "getActiveRecordingConfigurations" => {
                st.pump_records();
                let uid = raydo_parcel::calling_uid();
                let privileged = uid == SYSTEM_UID
                    || st.has_permission(uid, "android.permission.MODIFY_AUDIO_ROUTING");
                let mut configs = Vec::new();
                for rec in st.records.iter().filter(|r| {
                    r.state == record::RecordState::Recording
                        && !is_system_only_record_source(r.source)
                }) {
                    let (client_uid, package) = if privileged {
                        let owner = u32::try_from(rec.uid).unwrap_or(0);
                        (rec.uid, st.package_for_uid(owner))
                    } else {
                        (-1, String::new())
                    };
                    configs.push(build_audio_recording_configuration(
                        rec, client_uid, &package,
                    ));
                }
                vec![Value::List(Some(configs))]
            }
            _ => {
                let settings = |st: &MediaPlaybackState| {
                    let audio = lock_audio(&st.shared);
                    (audio.mode(), audio.stream_volumes())
                };
                let before = settings(&st);
                let result = self.core.call(interface, method, args)?;
                let after = settings(&st);
                if after.0 != before.0 {
                    st.push_event("set_mode", json!({ "mode": after.0 }));
                }
                for (stream, (prev, index)) in before.1.iter().zip(after.1).enumerate() {
                    if *prev != index {
                        st.push_event(
                            "volume",
                            json!({ "stream": stream, "index": index, "prev": prev }),
                        );
                    }
                }
                if method.name == "playSoundEffect" {
                    st.push_event(
                        "sound_effect",
                        json!({
                            "effect": args.first().and_then(Value::as_int).unwrap_or(0),
                            "user": args.get(1).and_then(Value::as_int).unwrap_or(0),
                        }),
                    );
                }
                return Ok(result);
            }
        };
        Ok(CallResult { reply, deliveries })
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        let mut deliveries = std::mem::take(&mut self.queued_deliveries);
        deliveries.append(&mut self.core.drain_raw_deliveries());
        deliveries
    }

    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        self.core.drain_broadcasts()
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        let mut ids = self.core.drain_retained();
        ids.append(&mut lock(&self.state).refs.drain_retained());
        ids
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        let mut ids = self.core.drain_released();
        ids.append(&mut lock(&self.state).refs.drain_released());
        ids
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        let mut ids = self.core.release_all_refs();
        ids.append(&mut self.release_scope_refs());
        ids
    }

    /// Detach gives back only the focus references: player and dispatcher
    /// registrations stay with the core service that takes over again.
    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        let mut st = lock(&self.state);
        st.submix_full_volume.clear();
        st.refs.release_all()
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        if pid <= 0 {
            return Vec::new();
        }
        let mut released = self.core.process_died(pid);
        let mut st = lock(&self.state);
        let st = &mut *st;
        capture::prune_policies_for_pid(st, pid);
        let died: Vec<BinderId> = st
            .submix_full_volume
            .iter()
            .filter(|(_, owner)| *owner == pid)
            .map(|(id, _)| *id)
            .collect();
        st.submix_full_volume.retain(|(_, owner)| *owner != pid);
        for id in died {
            if !capture::refs_in_use(
                &st.policies,
                &st.focus_stack,
                &st.submix_full_volume,
                id,
            ) {
                st.refs.release(id);
            }
        }
        let old_top = st.focus_stack.last().map(|f| f.client_id.clone());
        let mut removed = Vec::new();
        st.focus_stack.retain(|f| {
            if f.owner_pid == pid {
                removed.push(f.clone());
                false
            } else {
                true
            }
        });
        if removed.is_empty() {
            released.append(&mut st.refs.drain_released());
            return released;
        }
        for old in &removed {
            st.release_focus_refs(old);
        }
        let new_top = st.focus_stack.last().cloned();
        if let Some(next_owner) = new_top {
            if old_top.as_deref() != Some(next_owner.client_id.as_str()) {
                if let Some(target) = next_owner.dispatcher {
                    self.queued_deliveries
                        .push(build_focus_delivery(target, 1, &next_owner.client_id));
                }
            }
        }
        for old in &removed {
            st.push_event(
                "focus_owner_died",
                json!({ "client_id": old.client_id, "pid": pid }),
            );
        }
        released.append(&mut st.refs.drain_released());
        released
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

    fn reject_track(&self, reply: &mut Parcel, code: i32, detail: &str) -> Result<bool> {
        write_service_specific(reply, detail, code)?;
        lock(&self.state).push_event(
            "track_rejected",
            json!({ "code": code, "detail": detail }),
        );
        Ok(true)
    }

    fn reject_record(&self, reply: &mut Parcel, code: i32, detail: &str) -> Result<bool> {
        write_service_specific(reply, detail, code)?;
        lock(&self.state).push_event(
            "record_rejected",
            json!({ "code": code, "detail": detail }),
        );
        Ok(true)
    }

    fn handle_create_record(&mut self, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        if lock(&self.state).profile == Profile::Stub {
            return self.reject_record(
                reply,
                STATUS_NO_INIT,
                "media.playback:stub has no microphone; createRecord answers NO_INIT",
            );
        }
        let mut attr = OutputAttrSummary::default();
        attr.channel_tag = 0;
        attr.channel_mask = 0;
        attr.sample_rate = 0;
        attr.format_type = 0;
        attr.pcm_type = -1;
        let mut flags = 0i32;
        let mut req_frame_count = 0i64;
        let mut req_notification = 0i64;
        let mut selected_device_id = 0i32;
        let mut session_id = 0i32;
        let parsed = if data.read_parcelable_marker()? {
            read_parcelable_bounded(data, |p, end| {
                if p.data_position() < end {
                    read_audio_attributes_internal(p, &mut attr)?;
                }
                if p.data_position() < end {
                    read_audio_config_base(p, &mut attr)?;
                }
                if p.data_position() < end {
                    skip_parcelable(p)?;
                }
                if p.data_position() + 32 > end {
                    return Err(rejected("createRecord: request is truncated"));
                }
                let _riid = p.read_int32()?;
                flags = p.read_int32()?;
                req_frame_count = p.read_int64()?;
                req_notification = p.read_int64()?;
                selected_device_id = p.read_int32()?;
                session_id = p.read_int32()?;
                Ok(())
            })
        } else {
            Ok(())
        };
        match parsed {
            Ok(()) => {}
            Err(ServiceError::ModuleRejected { detail, .. }) => {
                return self.reject_record(reply, STATUS_BAD_VALUE, &detail);
            }
            Err(other) => return Err(other),
        }

        let source = attr.source;
        if source < 0 || !((0..=10).contains(&source) || (1997..=2000).contains(&source)) {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                &format!("createRecord: audio source {source} is not valid"),
            );
        }
        let reported_source = if source == 0 { 1 } else { source };
        let capture_address = if reported_source == 8 {
            capture::extract_capture_address(&attr.tags)
        } else {
            None
        };
        if attr.format_type != 1 || !matches!(attr.pcm_type, 0..=5) {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                &format!(
                    "createRecord: invalid audio format type {} pcm {}",
                    attr.format_type, attr.pcm_type
                ),
            );
        }
        let sample_rate = attr.sample_rate;
        if !(8_000..=MAX_RECORD_SAMPLE_RATE).contains(&sample_rate) {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                &format!("createRecord: sample rate {sample_rate} is not supported"),
            );
        }
        let channel_bits = match attr.channel_tag {
            2 => (attr.channel_mask as u32).count_ones(),
            3 => ((attr.channel_mask as u32) & 0x3fff_ffff).count_ones(),
            _ => (attr.channel_mask as u32).count_ones(),
        };
        let channels = channel_bits as usize;
        if attr.channel_mask == 0 || !(1..=8).contains(&channels) {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                &format!(
                    "createRecord: channel layout tag {} mask {} is not valid",
                    attr.channel_tag, attr.channel_mask
                ),
            );
        }
        if session_id < 0 {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                &format!("createRecord: session {session_id} is not an audio session"),
            );
        }
        if req_frame_count < 0 || req_notification < 0 {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                "createRecord: frame counts must not be negative",
            );
        }
        let frame_size = channels * record::sample_bytes(attr.pcm_type).max(1);
        let (bits_per_sample, is_float) = sample_format_info(attr.pcm_type);
        let (min_frames, max_notification) = record::min_record_frame_count(sample_rate);
        let requested_frames = usize::try_from(req_frame_count).unwrap_or(usize::MAX);
        let frame_count = requested_frames.max(min_frames);
        let notification_frame_count =
            if (1..=i64::try_from(max_notification).unwrap_or(i64::MAX)).contains(&req_notification) {
                req_notification as usize
            } else {
                max_notification
            };
        let ring_frames = match frame_count.checked_next_power_of_two() {
            Some(frames) => frames,
            None => {
                return self.reject_record(
                    reply,
                    STATUS_BAD_VALUE,
                    "createRecord: frame count overflows the ring size",
                )
            }
        };
        let cblk_bytes = ring_frames
            .checked_mul(frame_size)
            .and_then(|bytes| bytes.checked_add(CBLK_HEADER_BYTES))
            .filter(|bytes| *bytes <= MAX_TRANSFER_BYTES);
        let Some(cblk_bytes) = cblk_bytes else {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                &format!(
                    "createRecord: ring of {frame_count} frames x {frame_size} bytes exceeds the {MAX_TRANSFER_BYTES}-byte transfer cap"
                ),
            );
        };
        if frame_count
            .checked_mul(frame_size)
            .is_none_or(|bytes| bytes > MAX_TRANSFER_BYTES)
        {
            return self.reject_record(
                reply,
                STATUS_BAD_VALUE,
                &format!(
                    "createRecord: frameCount {req_frame_count} x frameSize {frame_size} exceeds the {MAX_TRANSFER_BYTES}-byte transfer cap"
                ),
            );
        }

        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(
                AUDIO_FLINGER_DESCRIPTOR,
                TX_AF_CREATE_RECORD,
                "createRecord",
            ));
        }
        let uid = raydo_parcel::calling_uid();
        let pid = raydo_parcel::calling_pid();
        let record_audio = st.has_permission(uid, "android.permission.RECORD_AUDIO");
        let exempt_record = matches!(reported_source, 8 | 1997 | 1998);
        if !exempt_record && !record_audio {
            return reject_record_permission_denied(
                &mut st,
                reply,
                "createRecord: Permission denial: RECORD_AUDIO is not granted",
            );
        }
        let can_capture_output =
            st.has_permission(uid, "android.permission.CAPTURE_AUDIO_OUTPUT");
        let is_call_source = matches!(reported_source, 2 | 3 | 4);
        if is_call_source && !can_capture_output {
            return reject_record_permission_denied(
                &mut st,
                reply,
                "createRecord: Permission denial: CAPTURE_AUDIO_OUTPUT is required",
            );
        }
        if reported_source == 1997 && !can_capture_output {
            return reject_record_permission_denied(
                &mut st,
                reply,
                "createRecord: Permission denial: CAPTURE_AUDIO_OUTPUT is required",
            );
        }
        if reported_source == 1998
            && !can_capture_output
            && !st.has_permission(uid, "android.permission.CAPTURE_TUNER_AUDIO_INPUT")
        {
            return reject_record_permission_denied(
                &mut st,
                reply,
                "createRecord: Permission denial: CAPTURE_AUDIO_OUTPUT is required",
            );
        }
        let can_capture_hotword =
            st.has_permission(uid, "android.permission.CAPTURE_AUDIO_HOTWORD");
        if reported_source == 1999 && !can_capture_hotword {
            return reject_record_permission_denied(
                &mut st,
                reply,
                "createRecord: Permission denial: CAPTURE_AUDIO_HOTWORD is required",
            );
        }
        if flags & ((1 << 2) | (1 << 7) | (1 << 8)) != 0 && !can_capture_hotword {
            return reject_record_permission_denied(
                &mut st,
                reply,
                "createRecord: Permission denial: CAPTURE_AUDIO_HOTWORD is required",
            );
        }
        if source == 2000
            && !st.has_permission(uid, "android.permission.ACCESS_ULTRASOUND")
        {
            return reject_record_permission_denied(
                &mut st,
                reply,
                "createRecord: Permission denial: ACCESS_ULTRASOUND is required",
            );
        }
        if let Some(address) = capture_address.as_deref() {
            if let Err(detail) = capture::validate_recording_mix(
                &st.policies,
                address,
                sample_rate,
                attr.pcm_type,
                channels,
            ) {
                write_service_specific(reply, &detail, STATUS_BAD_VALUE)?;
                st.push_event(
                    "record_rejected",
                    json!({ "code": STATUS_BAD_VALUE, "detail": detail }),
                );
                return Ok(true);
            }
        }

        let flinger_cblk = ParcelFd::memfd_sealed_sized(
            "raydo-audiorecord-cblk",
            cblk_bytes as u64,
        )
        .map_err(|e| ServiceError::Internal(format!("memfd_sized failed: {e}")))?;
        let cblk_file = File::from(
            ParcelFd::dup(flinger_cblk.as_fd())
                .map_err(|e| ServiceError::Internal(format!("dup cblk failed: {e}")))?
                .into_owned(),
        );
        let record_id = st.next_record_id;
        st.next_record_id = st.next_record_id.saturating_add(1);
        let port_id = st.next_port_id;
        st.next_port_id = st.next_port_id.saturating_add(1);
        let input_id = st.next_input_id;
        st.next_input_id = st.next_input_id.saturating_add(1);
        if session_id == 0 {
            session_id = st.next_unique_id;
            st.next_unique_id = st.next_unique_id.saturating_add(1);
        }
        let rec = record::AudioRecordRecord {
            id: record_id,
            port_id,
            session_id,
            holds_session: false,
            owner_pid: pid,
            uid: i32::try_from(uid).unwrap_or(-1),
            source: reported_source,
            sample_rate,
            channels,
            channel_mask: attr.channel_mask,
            pcm_type: attr.pcm_type,
            bits_per_sample,
            is_float,
            frame_size,
            frame_count,
            notification_frame_count,
            flags,
            cblk_file: Some(cblk_file),
            state: record::RecordState::Stopped,
            last_tick: None,
            credit: 0.0,
            timeline: 0,
            front_seen: 0,
            server_pos: 0,
            frames_produced: 0,
            frames_read: 0,
            overruns: 0,
            timestamp_seq: 0,
            capture_address: capture_address.clone(),
            capture_pcm: VecDeque::new(),
            capture_dropped_bytes: 0,
            capture_phases: BTreeMap::new(),
        };
        rec.init_cblk();
        st.records.push(rec);
        st.push_event(
            "record_create",
            json!({
                "record_id": record_id,
                "session_id": session_id,
                "source": reported_source,
                "sample_rate": sample_rate,
                "channels": channels,
                "bits_per_sample": bits_per_sample,
                "frame_count": frame_count,
                "notification_frame_count": notification_frame_count,
                "capture_address": capture_address,
            }),
        );
        drop(st);

        let record_binder = self.nodes.register(
            AUDIO_RECORD_DESCRIPTOR,
            Box::new(AudioRecordNode {
                record_id,
                state: Arc::clone(&self.state),
            }),
        );

        write_status_ok(reply);
        reply.write_parcelable_marker(true);
        write_parcelable_sized(reply, |p| {
            p.write_int32(flags & !1);
            p.write_int64(frame_count as i64);
            p.write_int64(notification_frame_count as i64);
            p.write_int32(selected_device_id);
            p.write_int32(session_id);
            p.write_int32(sample_rate);
            p.write_int32(input_id);
            p.write_int32(1);
            write_shared_file_region(p, flinger_cblk.as_fd(), 0, cblk_bytes as i64, true)?;
            p.write_int32(0);
            p.write_int32(port_id);
            p.write_strong_binder(record_binder);
            write_audio_config_base(p, &attr)?;
            write_audio_config_base(p, &attr)?;
            Ok(())
        })?;
        Ok(true)
    }

    fn handle_get_input_buffer_size(
        &self,
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        let sample_rate = data.read_int32().unwrap_or(0);
        let (format_type, pcm_type, _encoding) =
            read_audio_format_description(data).unwrap_or((0, -1, String::new()));
        let (channel_tag, channel_mask) =
            read_audio_channel_layout(data).unwrap_or((0, 0));
        let channel_bits = match channel_tag {
            2 => (channel_mask as u32).count_ones(),
            3 => ((channel_mask as u32) & 0x3fff_ffff).count_ones(),
            _ => (channel_mask as u32).count_ones(),
        };
        let channels = channel_bits as usize;
        let bytes = if (1..=MAX_RECORD_SAMPLE_RATE).contains(&sample_rate)
            && format_type == 1
            && matches!(pcm_type, 0..=5)
            && channel_mask != 0
            && (1..=8).contains(&channels)
        {
            let frames = (u64::from(sample_rate as u32) * 16 / 1000) & !3;
            frames
                .saturating_mul(channels as u64)
                .saturating_mul(record::sample_bytes(pcm_type) as u64)
        } else {
            0
        };
        write_status_ok(reply);
        reply.write_int64(bytes.min(i64::MAX as u64) as i64);
        Ok(true)
    }

    fn handle_create_track(&mut self, data: &mut Parcel, reply: &mut Parcel) -> Result<bool> {
        if lock(&self.state).profile == Profile::Stub {
            return self.reject_track(
                reply,
                STATUS_NO_INIT,
                "media.playback:stub has no PCM sink; createTrack answers NO_INIT",
            );
        }
        let mut attr = OutputAttrSummary::default();
        let mut req_frame_count = 0i64;
        let mut session_id = 0;
        let mut shared_buf = None;
        let parsed = if data.read_parcelable_marker()? {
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
                    p.set_data_position(end - 4);
                    session_id = p.read_int32()?;
                }
                Ok(())
            })
        } else {
            Ok(())
        };
        match parsed {
            Ok(()) => {}
            Err(ServiceError::ModuleRejected { detail, .. }) => {
                return self.reject_track(reply, STATUS_BAD_VALUE, &detail);
            }
            Err(other) => return Err(other),
        }

        let channels = channel_count_from_layout(attr.channel_tag, attr.channel_mask);
        let (bits_per_sample, is_float_pcm) = sample_format_info(attr.pcm_type);
        let frame_size = (channels * (bits_per_sample / 8)).max(1);
        let sample_rate = if attr.sample_rate > 0 {
            attr.sample_rate
        } else {
            DEFAULT_SAMPLE_RATE
        };
        if session_id < 0 {
            return self.reject_track(
                reply,
                STATUS_BAD_VALUE,
                &format!("createTrack: session {session_id} is not an audio session"),
            );
        }
        let requested_frames = usize::try_from(req_frame_count.max(0)).unwrap_or(usize::MAX);
        if requested_frames
            .checked_mul(frame_size)
            .is_none_or(|bytes| bytes > MAX_TRANSFER_BYTES)
        {
            return self.reject_track(
                reply,
                STATUS_BAD_VALUE,
                &format!(
                    "createTrack: frameCount {req_frame_count} x frameSize {frame_size} exceeds the {MAX_TRANSFER_BYTES}-byte transfer cap"
                ),
            );
        }
        let static_file = match shared_buf {
            None => None,
            Some((file, off, sz)) => match validate_static_region(&file, off, sz, frame_size) {
                Ok((off_u, len)) => Some((file, off_u, len)),
                Err(detail) => return self.reject_track(reply, STATUS_BAD_VALUE, &detail),
            },
        };
        let mode = if static_file.is_some() {
            TrackMode::Static
        } else {
            TrackMode::Stream
        };
        let frame_count = match (&static_file, mode) {
            (Some((_, _, len)), TrackMode::Static) => {
                let region_frames = len / frame_size;
                if requested_frames > 0 {
                    requested_frames.min(region_frames).max(1)
                } else {
                    region_frames.max(1)
                }
            }
            _ => requested_frames.max(min_stream_frames(sample_rate)),
        };
        let cblk_bytes = match mode {
            TrackMode::Static => Some(CBLK_HEADER_BYTES),
            TrackMode::Stream => frame_count
                .checked_next_power_of_two()
                .and_then(|frames| frames.checked_mul(frame_size))
                .filter(|bytes| *bytes <= MAX_TRANSFER_BYTES)
                .and_then(|bytes| bytes.checked_add(CBLK_HEADER_BYTES)),
        };
        let Some(cblk_bytes) = cblk_bytes else {
            return self.reject_track(
                reply,
                STATUS_BAD_VALUE,
                &format!(
                    "createTrack: stream ring of {frame_count} frames x {frame_size} bytes exceeds the {MAX_TRANSFER_BYTES}-byte transfer cap"
                ),
            );
        };

        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(AUDIO_FLINGER_DESCRIPTOR, TX_AF_CREATE_TRACK, "createTrack"));
        }
        if let Some(err_code) = st.take_injected_error("create_track") {
            write_service_specific(reply, "injected createTrack error", err_code)?;
            st.push_event(
                "error",
                json!({ "target": "create_track", "code": err_code }),
            );
            return Ok(true);
        }

        let cblk_pfd = ParcelFd::memfd_sealed_sized("raydo-audiotrack-cblk", cblk_bytes as u64)
            .map_err(|e| ServiceError::Internal(format!("memfd_sized failed: {e}")))?;
        let cblk_file = File::from(cblk_pfd.into_owned());
        let volume_lr: u32 = 0xe000_e000;
        let _ = cblk_file.write_all_at(&volume_lr.to_le_bytes(), 0x10);

        let track_id = st.next_track_id;
        st.next_track_id = st.next_track_id.saturating_add(1);
        let port_id = st.next_port_id;
        st.next_port_id = st.next_port_id.saturating_add(1);
        if session_id == 0 {
            session_id = st.next_unique_id;
            st.next_unique_id = st.next_unique_id.saturating_add(1);
        }
        let stream_type = stream_type_from_usage(attr.usage);
        let owner_uid = raydo_parcel::calling_uid();

        let track_record = AudioTrackRecord {
            id: track_id,
            port_id,
            session_id,
            holds_session: false,
            owner_pid: raydo_parcel::calling_pid(),
            owner_uid,
            usage: attr.usage,
            source: attr.source,
            attr_flags: attr.flags,
            tags: attr.tags.clone(),
            stream_type,
            sample_rate,
            channels,
            bits_per_sample,
            is_float_pcm,
            frame_size,
            frame_count,
            mode,
            state: TrackState::Stopped,
            cblk_file: Some(cblk_file),
            static_file,
            frames_written: 0,
            non_silent_frames: 0,
            head_advanced: false,
            underruns: 0,
            read_errors: 0,
            peak_pcm: 0.0,
            sum_sq: 0.0,
            sample_count: 0,
            pcm_hasher: Sha256::new(),
            captured_pcm: VecDeque::new(),
            captured_pcm_dropped: 0,
            emitted_pcm: VecDeque::new(),
            emitted_pcm_dropped: 0,
            clock: sink::SinkClock::default(),
        };
        track_record.init_cblk();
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
            p.write_int64(OUTPUT_FRAMES as i64);
            p.write_int32(sample_rate);
            write_audio_channel_layout(p, attr.channel_tag, attr.channel_mask);
            write_audio_format_description(
                p,
                attr.format_type,
                attr.pcm_type,
                &attr.format_encoding,
            )?;
            p.write_int32(OUTPUT_LATENCY_MS);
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
                reply.write_int64(OUTPUT_FRAMES as i64);
            }
            TX_AF_LATENCY => {
                write_status_ok(reply);
                reply.write_int32(OUTPUT_LATENCY_MS);
            }
            TX_AF_SET_MASTER_VOLUME => {
                let vol = data.read_float()?;
                lock(&self.state).master_volume = vol;
                write_status_ok(reply);
            }
            TX_AF_SET_MASTER_MUTE => {
                let muted = data.read_bool()?;
                lock_audio(&lock(&self.state).shared).set_master_muted(muted);
                write_status_ok(reply);
            }
            TX_AF_MASTER_VOLUME => {
                let vol = lock(&self.state).master_volume;
                write_status_ok(reply);
                reply.write_float(vol);
            }
            TX_AF_MASTER_MUTE => {
                let muted = lock_audio(&lock(&self.state).shared).master_muted();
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
                let muted = lock_audio(&lock(&self.state).shared).stream_muted(stream)?;
                write_status_ok(reply);
                reply.write_bool(muted);
            }
            TX_AF_SET_MODE => {
                let mode = data.read_int32()?;
                lock_audio(&lock(&self.state).shared).set_mode_value(mode);
                write_status_ok(reply);
            }
            TX_AF_SET_PARAMETERS => {
                return Err(unsupported(interface, code, "setParameters"))
            }
            TX_AF_GET_PARAMETERS => {
                write_status_ok(reply);
                reply.write_string16("")?;
            }
            TX_AF_ACQUIRE_AUDIO_SESSION_ID => {
                let session = data.read_int32()?;
                lock(&self.state).acquire_audio_session(session);
                write_status_ok(reply);
            }
            TX_AF_REGISTER_CLIENT
            | TX_AF_GET_AUDIO_POLICY_CONFIG => {
                write_status_ok(reply);
            }
            TX_AF_RELEASE_AUDIO_SESSION_ID => {
                let session = data.read_int32()?;
                lock(&self.state).release_audio_session(session);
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
            TX_AF_GET_INPUT_BUFFER_SIZE => {
                return self.handle_get_input_buffer_size(data, reply);
            }
            TX_AF_QUERY_NUMBER_EFFECTS => {
                write_status_ok(reply);
                reply.write_int32(2);
            }
            TX_AF_QUERY_EFFECT | TX_AF_GET_EFFECT_DESCRIPTOR => {
                let kind = if code == TX_AF_QUERY_EFFECT {
                    effects::effect_by_index(data.read_int32()?)
                } else {
                    let uuid = effects::read_uuid(data)?;
                    effects::effect_kind(effects::read_uuid(data)?, uuid)
                };
                if let Some(kind) = kind {
                    write_status_ok(reply);
                    effects::write_effect_descriptor(reply, kind)?;
                } else {
                    write_service_specific(reply, "no such audio effect", STATUS_NAME_NOT_FOUND)?;
                }
            }
            TX_AF_CREATE_EFFECT => {
                return effects::create_effect(&self.state, &self.nodes, data, reply)
            }
            TX_AF_CREATE_RECORD => return self.handle_create_record(data, reply),
            _ => return Err(unsupported(interface, code, format!("tx_{code}"))),
        }
        Ok(true)
    }

    fn next_delivery_deadline(&self) -> Option<Instant> {
        let st = lock(&self.state);
        st.tracks
            .iter()
            .filter_map(AudioTrackRecord::next_tick)
            .chain(
                st.records
                    .iter()
                    .filter_map(record::AudioRecordRecord::next_tick),
            )
            .min()
    }

    fn advance_timed(&mut self, _now: Instant) {
        let mut st = lock(&self.state);
        if !st.detached {
            st.pump_playing();
        }
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        let mut st = lock(&self.state);
        if pid > 0 {
            st.session_refs.retain(|(_, owner), _| *owner != pid);
            st.release_tracks_where("track_owner_died", |t| t.owner_pid == pid);
            st.release_records_where("record_owner_died", |r| r.owner_pid == pid);
            st.effects.process_died(pid);
        }
        st.effects.refs().drain_released()
    }

    fn drain_raw_deliveries(&mut self) -> Vec<PendingDelivery> {
        lock(&self.state).effects.drain_deliveries()
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        lock(&self.state).effects.refs().drain_retained()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        lock(&self.state).effects.refs().drain_released()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        let mut st = lock(&self.state);
        st.effects.clear();
        st.effects.refs().drain_released()
    }

    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        self.release_all_refs()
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
                            CBLK_HEADER_BYTES
                                + t.frame_count.next_power_of_two().saturating_mul(t.frame_size)
                        };
                        let file = t.cblk_file.as_ref()?;
                        ParcelFd::dup(file.as_fd()).ok().map(|fd| (fd, size))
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
                st.pump_playing();
                if let Some(track) = st.live_track(self.track_id) {
                    track.start(sink::sink_now());
                }
                st.publish_music_active();
                st.push_event("track_start", json!({ "track_id": self.track_id }));
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_TRACK_STOP | TX_TRACK_PAUSE => {
                let now = sink::sink_now();
                let MediaPlaybackState {
                    tracks,
                    capture,
                    ..
                } = &mut *st;
                if let Some(track) = tracks
                    .iter_mut()
                    .find(|t| t.id == self.track_id && t.state != TrackState::Released)
                {
                    if code == TX_TRACK_STOP {
                        track.stop(capture, now);
                    } else {
                        track.pause(capture, now);
                    }
                }
                st.pump_records();
                st.publish_music_active();
                let kind = if code == TX_TRACK_STOP { "track_stop" } else { "track_pause" };
                st.push_event(kind, json!({ "track_id": self.track_id }));
                write_status_ok(reply);
            }
            TX_TRACK_FLUSH => {
                if let Some(track) = st.live_track(self.track_id) {
                    track.flush(sink::sink_now());
                }
                st.publish_music_active();
                st.push_event("track_flush", json!({ "track_id": self.track_id }));
                write_status_ok(reply);
            }
            TX_TRACK_SIGNAL => {
                st.pump_playing();
                write_status_ok(reply);
            }
            // AudioFlinger answers this only for a direct or offloaded track.
            // A mixed track has its timestamp in the control block.
            TX_TRACK_GET_TIMESTAMP => {
                write_status_ok(reply);
                reply.write_int32(STATUS_INVALID_OPERATION);
                reply.write_parcelable_marker(true);
                write_parcelable_sized(reply, |p| {
                    p.write_int32(0);
                    p.write_int64(0);
                    p.write_int32(0);
                    Ok(())
                })?;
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

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        lock(&self.state).release_track(self.track_id);
        Vec::new()
    }

    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        self.release_all_refs()
    }
}

struct AudioRecordNode {
    record_id: u32,
    state: Arc<Mutex<MediaPlaybackState>>,
}

impl ServiceObject for AudioRecordNode {
    fn serves_raw(&self, interface: &str, _method: &str) -> bool {
        interface == AUDIO_RECORD_DESCRIPTOR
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
        if interface != AUDIO_RECORD_DESCRIPTOR {
            return Ok(false);
        }
        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(interface, code, "detached"));
        }
        match code {
            TX_RECORD_START => {
                let _event = data.read_int32().unwrap_or(0);
                let _trigger_session = data.read_int32().unwrap_or(0);
                let now = sink::sink_now();
                if let Some(rec) = st
                    .records
                    .iter_mut()
                    .find(|r| r.id == self.record_id && r.state != record::RecordState::Released)
                {
                    if !rec.is_recording() {
                        rec.start(now);
                    }
                }
                st.push_event("record_start", json!({ "record_id": self.record_id }));
                write_status_ok(reply);
            }
            TX_RECORD_STOP => {
                let now = sink::sink_now();
                let MediaPlaybackState {
                    records,
                    microphone,
                    ..
                } = &mut *st;
                if let Some(rec) = records
                    .iter_mut()
                    .find(|r| r.id == self.record_id && r.state != record::RecordState::Released)
                {
                    if rec.is_recording() {
                        rec.stop(&microphone.source, now);
                    }
                }
                st.push_event("record_stop", json!({ "record_id": self.record_id }));
                write_status_ok(reply);
            }
            TX_RECORD_GET_ACTIVE_MICROPHONES => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_RECORD_SET_PREFERRED_MICROPHONE_DIRECTION
            | TX_RECORD_SET_PREFERRED_MICROPHONE_FIELD_DIMENSION
            | TX_RECORD_SHARE_AUDIO_HISTORY => {
                write_status_ok(reply);
            }
            _ => return Err(unsupported(interface, code, format!("tx_{code}"))),
        }
        Ok(true)
    }

    fn finished(&self) -> bool {
        let st = lock(&self.state);
        st.detached
            || st
                .records
                .iter()
                .find(|r| r.id == self.record_id)
                .is_none_or(|r| r.state == record::RecordState::Released)
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        lock(&self.state).release_record(self.record_id);
        Vec::new()
    }

    fn release_scope_refs(&mut self) -> Vec<BinderId> {
        self.release_all_refs()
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
    fn drain_broadcasts(&mut self) -> Vec<IntentFacts> {
        lock_audio(&lock(&self.state).shared).drain_broadcasts()
    }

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
                lock_audio(&lock(&self.state).shared).set_mode_value(phone_state);
                write_status_ok(reply);
            }
            TX_AP_GET_OFFLOAD_SUPPORT => {
                write_status_ok(reply);
                reply.write_int32(0);
            }
            TX_AP_IS_DIRECT_OUTPUT_SUPPORTED => {
                write_status_ok(reply);
                reply.write_bool(false);
            }
            TX_AP_GET_PHONE_STATE => {
                let mode = lock_audio(&lock(&self.state).shared).mode();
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
                let (prev, clamped) = {
                    let mut audio = lock_audio(&st.shared);
                    (audio.stream_volume(stream)?, audio.set_stream_volume(stream, index)?)
                };
                st.push_event(
                    "volume",
                    json!({ "stream": stream, "index": clamped, "prev": prev }),
                );
                write_status_ok(reply);
            }
            TX_AP_GET_STREAM_VOLUME_INDEX => {
                let stream = data.read_int32()?;
                let vol = lock_audio(&lock(&self.state).shared).stream_volume(stream)?;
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
                        .any(|t| t.is_active() && t.stream_type == stream)
                };
                write_status_ok(reply);
                reply.write_bool(active);
            }
            TX_AP_LIST_AUDIO_PORTS
            | TX_AP_LIST_DECLARED_DEVICE_PORTS
            | TX_AP_LIST_AUDIO_PATCHES => {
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

fn read_client_info_parcel(data: &mut Parcel) -> Option<(i32, i32, i64, String)> {
    let first = data.read_int32().ok()?;
    let size = if first == 1 {
        let maybe_size = data.read_int32().ok()?;
        if maybe_size >= 4 {
            maybe_size
        } else {
            return None;
        }
    } else if first >= 4 {
        first
    } else {
        return None;
    };
    let end = data
        .data_position()
        .saturating_add((size as usize).saturating_sub(4))
        .min(data.data_size());
    let pid = data.read_int32().ok()?;
    let uid = data.read_int32().ok()?;
    let id = data.read_int64().ok()?;
    let name = data.read_string16().ok()?.unwrap_or_default();
    data.set_data_position(end);
    Some((pid, uid, id, name))
}

fn read_client_config_parcel(data: &mut Parcel) -> Option<(i32, i32, i64, String, bool, bool, i32, i32)> {
    let first = data.read_int32().ok()?;
    let size = if first == 1 {
        let maybe_size = data.read_int32().ok()?;
        if maybe_size >= 4 {
            maybe_size
        } else {
            return None;
        }
    } else if first >= 4 {
        first
    } else {
        return None;
    };
    let end = data
        .data_position()
        .saturating_add((size as usize).saturating_sub(4))
        .min(data.data_size());
    let _client_info = read_client_info_parcel(data)?;
    let _codec_type = data.read_int32().ok().unwrap_or(0);
    let is_encoder = data.read_bool().ok().unwrap_or(false);
    let is_hardware = data.read_bool().ok().unwrap_or(false);
    let width = data.read_int32().ok().unwrap_or(0);
    let height = data.read_int32().ok().unwrap_or(0);
    let _timestamp = data.read_int64().ok().unwrap_or(0);
    let _metrics_id = data.read_int64().ok().unwrap_or(0);
    data.set_data_position(end);
    Some((
        _client_info.0,
        _client_info.1,
        _client_info.2,
        _client_info.3,
        is_encoder,
        is_hardware,
        width,
        height,
    ))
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
        data: &mut Parcel,
        reply: &mut Parcel,
    ) -> Result<bool> {
        if interface != RESOURCE_MANAGER_DESCRIPTOR {
            return Ok(false);
        }
        let mut st = lock(&self.state);
        if st.detached {
            return Err(unsupported(interface, code, "detached"));
        }
        match code {
            TX_RM_NOTIFY_CLIENT_CREATED => {
                if let Some((pid, uid, id, name)) = read_client_info_parcel(data) {
                    st.upsert_codec_client(id, pid, uid, name.clone(), "created", None);
                    st.push_event("codec_created", json!({ "id": id, "name": name }));
                }
                write_status_ok(reply);
                Ok(true)
            }
            TX_RM_NOTIFY_CLIENT_STARTED => {
                if let Some((pid, uid, id, name, enc, hw, w, h)) = read_client_config_parcel(data) {
                    st.upsert_codec_client(
                        id,
                        pid,
                        uid,
                        name.clone(),
                        "started",
                        Some((enc, hw, w, h)),
                    );
                    st.push_event(
                        "codec_started",
                        json!({ "id": id, "name": name, "width": w, "height": h }),
                    );
                }
                write_status_ok(reply);
                Ok(true)
            }
            TX_RM_NOTIFY_CLIENT_CONFIG_CHANGED => {
                if let Some((pid, uid, id, name, enc, hw, w, h)) = read_client_config_parcel(data) {
                    st.upsert_codec_client(
                        id,
                        pid,
                        uid,
                        name,
                        "started",
                        Some((enc, hw, w, h)),
                    );
                }
                write_status_ok(reply);
                Ok(true)
            }
            TX_RM_NOTIFY_CLIENT_STOPPED => {
                if let Some((pid, uid, id, name, enc, hw, w, h)) = read_client_config_parcel(data) {
                    st.upsert_codec_client(
                        id,
                        pid,
                        uid,
                        name.clone(),
                        "stopped",
                        Some((enc, hw, w, h)),
                    );
                    st.push_event("codec_stopped", json!({ "id": id, "name": name }));
                }
                write_status_ok(reply);
                Ok(true)
            }
            TX_RM_REMOVE_CLIENT => {
                if let Some((pid, uid, id, name)) = read_client_info_parcel(data) {
                    st.upsert_codec_client(id, pid, uid, name.clone(), "removed", None);
                    st.push_event("codec_removed", json!({ "id": id, "name": name }));
                }
                write_status_ok(reply);
                Ok(true)
            }
            TX_RM_CONFIG | TX_RM_ADD_RESOURCE | TX_RM_REMOVE_RESOURCE..=TX_RM_MAX => {
                write_status_ok(reply);
                if code == TX_RM_RECLAIM_RESOURCE {
                    reply.write_bool(true);
                }
                Ok(true)
            }
            _ => Err(unsupported(interface, code, format!("tx_{code}"))),
        }
    }

    fn process_died(&mut self, pid: i32) -> Vec<BinderId> {
        if pid <= 0 {
            return Vec::new();
        }
        let mut st = lock(&self.state);
        let mut gone = Vec::new();
        for client in &mut st.codec_clients {
            if client.owner_pid == pid && client.state != "removed" {
                client.state = "removed".to_string();
                gone.push((client.id, client.name.clone()));
            }
        }
        for (id, name) in gone {
            st.push_event(
                "codec_removed",
                json!({ "id": id, "name": name, "reason": "owner_died" }),
            );
        }
        Vec::new()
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
    compositor: Option<CompositorSlot>,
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
            compositor: None,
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
        let shared = host.audio_state().unwrap_or_default();
        let permissions = host.permission_store();
        let mut initial = MediaPlaybackState::with_permissions(
            profile,
            Arc::clone(&shared),
            permissions.clone(),
        );
        initial.projection = host.projection_state();
        let state = Arc::new(Mutex::new(initial));
        let audio_state = Arc::clone(&state);
        host.register(AUDIO_SERVICE_NAME, AUDIO_SERVICE_DESCRIPTOR, move |_| {
            let core = crate::misc::AudioService::with_permissions(
                Arc::clone(&shared),
                permissions.clone(),
            );
            Box::new(AudioServiceNode::new(Arc::clone(&audio_state), core)) as Box<dyn ServiceObject>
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
        self.compositor = Some(host.compositor_slot());
        self.profile = profile;
        Ok(())
    }

    fn detach(&mut self, _host: &mut ServiceHost) -> Result<()> {
        if let Some(state) = self.state.take() {
            let mut st = lock(&state);
            st.detached = true;
            for track in &mut st.tracks {
                track.release_resources();
            }
            st.tracks.clear();
            for rec in &mut st.records {
                rec.release_resources();
            }
            st.records.clear();
            st.retired_records = record::RetiredRecordTotals::default();
            st.publish_music_active();
            st.focus_stack.clear();
            st.policies.clear();
            st.projection = None;
            st.next_policy_id = 1;
            st.session_refs.clear();
            st.effects.clear();
            st.capture.clear();
            st.codec_clients.clear();
        }
        self.compositor = None;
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
                let host_video_frames = host.compositor_video_frames_posted();
                let mut st = lock(&shared);
                st.pump_records();
                Ok(st.status_json_with_video(host_video_frames))
            }
            "codecs" => {
                let map = as_optional_object(args, "codecs")?;
                ensure_only_keys(map, &[], "codecs")?;
                Ok(lock(&shared).codecs_json())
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
                    st.pump_playing();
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
                let (prev, next, intents) = {
                    let mut st = lock(&shared);
                    let mut audio = lock_audio(&st.shared);
                    let min_v = audio.stream_min_volume(stream)?;
                    let max_v = audio.stream_max_volume(stream)?;
                    if index < min_v || index > max_v {
                        return Err(rejected(format!(
                            "set_volume: index {index} out of range [{min_v}, {max_v}]"
                        )));
                    }
                    let prev = audio.stream_volume(stream)?;
                    audio.set_stream_volume(stream, index)?;
                    let intents = audio.drain_broadcasts();
                    drop(audio);
                    st.push_event(
                        "volume_ctl",
                        json!({ "stream": stream, "index": index, "prev": prev }),
                    );
                    (prev, index, intents)
                };
                let mut delivered = 0;
                for intent in &intents {
                    delivered += host.broadcast_intent(intent).unwrap_or(0);
                }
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
                    "create_track" | "get_output" | "focus" | "start"
                ) {
                    return Err(rejected(format!(
                        "inject_error: unsupported target {target:?}; valid targets: create_track, get_output, focus, start (codec, player and extractor run inside the guest process and cannot be failed from the Session Controller)"
                    )));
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
            "set_frame" => {
                let map = as_optional_object(args, "set_frame")?;
                ensure_only_keys(
                    map,
                    &["source", "pattern", "path", "base64", "width", "height", "count"],
                    "set_frame",
                )?;
                let Some(source) = map.get("source").and_then(JsonValue::as_str) else {
                    return Err(rejected("set_frame: requires string `source`"));
                };
                if !matches!(source, "test_pattern" | "path" | "base64") {
                    return Err(rejected(format!("set_frame: unknown source {source:?}")));
                }
                let count = match map.get("count") {
                    None => 1u64,
                    Some(v) => v
                        .as_u64()
                        .filter(|c| (1..=1000).contains(c))
                        .ok_or_else(|| rejected("set_frame: `count` must be 1..=1000"))?,
                };
                let host_video_frames = host.compositor_video_frames_posted();
                let mut st = lock(&shared);
                if st.profile != Profile::Scripted {
                    return Err(rejected("set_frame is only supported in scripted profile"));
                }
                st.scripted_video_frames = st.scripted_video_frames.saturating_add(count);
                st.scripted_frame_source = Some(JsonValue::Object(map.clone()));
                let total = st.video_frames_rendered(host_video_frames);
                st.push_event(
                    "set_frame",
                    json!({ "source": source, "count": count, "video_frames_rendered": total }),
                );
                Ok(json!({
                    "source": source,
                    "count": count,
                    "video_frames_rendered": total,
                    "has_video_frames": total > 0,
                }))
            }
            "capture_audio" => {
                let map = as_optional_object(args, "capture_audio")?;
                ensure_only_keys(map, &["path", "track_id"], "capture_audio")?;
                let Some(path_str) = map.get("path").and_then(JsonValue::as_str) else {
                    return Err(rejected("capture_audio: requires string `path`"));
                };
                if path_str.is_empty() {
                    return Err(rejected("capture_audio: `path` must not be empty"));
                }
                let requested_track = match map.get("track_id") {
                    None => None,
                    Some(v) => Some(
                        v.as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or_else(|| rejected("capture_audio: `track_id` must be integer"))?,
                    ),
                };
                let (pcm_bytes, format, truncated, effects, effects_note) = {
                    let mut st = lock(&shared);
                    if st.profile != Profile::Real {
                        return Err(rejected("capture_audio is only supported in real profile"));
                    }
                    st.pump_playing();
                    if let Some(tid) = requested_track {
                        let Some(track) = st.tracks.iter().find(|t| t.id == tid) else {
                            return Err(rejected(format!("capture_audio: unknown track_id {tid}")));
                        };
                        let bytes: Vec<u8> = track.captured_pcm.iter().copied().collect();
                        let dropped = track.captured_pcm_dropped > 0;
                        (bytes, track.pcm_format(), dropped, st.effects.to_json(), st.effects.note())
                    } else {
                        if st.capture.mixed_formats {
                            return Err(rejected(
                                "capture_audio: captured tracks differ in sample rate, channel count or sample type; pass `track_id`",
                            ));
                        }
                        let bytes: Vec<u8> = st.capture.wav_ring.iter().copied().collect();
                        let format = st.capture.format.unwrap_or(PcmFormat {
                            sample_rate: 44_100,
                            channels: 1,
                            bits_per_sample: 16,
                            is_float: false,
                            frame_size: 2,
                        });
                        let dropped = st.capture.dropped_bytes > 0;
                        (bytes, format, dropped, st.effects.to_json(), st.effects.note())
                    }
                };
                let wav = encode_wav_bytes(&pcm_bytes, format);
                let out_path = std::path::Path::new(path_str);
                if let Some(parent) = out_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent).map_err(|e| {
                            rejected(format!("capture_audio: mkdir failed: {e}"))
                        })?;
                    }
                }
                std::fs::write(out_path, &wav)
                    .map_err(|e| rejected(format!("capture_audio: write failed: {e}")))?;
                Ok(json!({
                    "path": path_str,
                    "bytes": wav.len(),
                    "pcm_bytes": pcm_bytes.len(),
                    "sample_rate": format.sample_rate,
                    "channels": format.channels,
                    "bits_per_sample": format.bits_per_sample,
                    "sample_format": if format.is_float { "float" } else { "pcm" },
                    "frames": pcm_bytes.len() / format.frame_size.max(1),
                    "truncated": truncated,
                    "effects": effects,
                    "effects_note": effects_note,
                }))
            }
            "set_microphone" => {
                let map = as_optional_object(args, "set_microphone")?;
                ensure_only_keys(map, &["source", "path", "loop"], "set_microphone")?;
                let source = match map.get("source") {
                    None => {
                        if map.contains_key("path") {
                            "wav"
                        } else {
                            "silence"
                        }
                    }
                    Some(JsonValue::String(s)) if matches!(s.as_str(), "silence" | "wav") => {
                        s.as_str()
                    }
                    Some(_) => {
                        return Err(rejected(
                            "set_microphone: `source` must be \"silence\" or \"wav\"",
                        ))
                    }
                };
                let loop_playback = match map.get("loop") {
                    None => false,
                    Some(JsonValue::Bool(b)) => *b,
                    Some(_) => return Err(rejected("set_microphone: `loop` must be boolean")),
                };
                let path = match map.get("path") {
                    None => None,
                    Some(JsonValue::String(s)) => Some(s.clone()),
                    Some(_) => return Err(rejected("set_microphone: `path` must be a string")),
                };
                let microphone = match source {
                    "silence" => {
                        if let Some(p) = path.as_deref() {
                            return Err(rejected(format!(
                                "set_microphone: `path` {p:?} is not used with source \"silence\""
                            )));
                        }
                        record::MicrophoneSource::set_silence()
                    }
                    _ => {
                        let Some(path) = path.filter(|p| !p.is_empty()) else {
                            return Err(rejected(
                                "set_microphone: source \"wav\" requires a non-empty `path`",
                            ));
                        };
                        let microphone =
                            record::MicrophoneSource::set_wav(&path, loop_playback)
                                .map_err(rejected)?;
                        microphone
                    }
                };
                let summary = microphone.source.summary_json();
                let mut st = lock(&shared);
                st.microphone = microphone;
                st.push_event("microphone_set", summary.clone());
                Ok(summary)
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
                let host_video_frames = host.compositor_video_frames_posted();
                let mut st = lock(&shared);
                st.reset();
                st.video_frames_baseline = host_video_frames;
                Ok(json!({ "reset": true }))
            }
            other => Err(rejected(format!(
                "unknown control op {other:?}; valid ops: status, codecs, audio, focus, set_volume, inject_error, set_frame, capture_audio, set_microphone, events, reset"
            ))),
        }
    }

    fn report(&self) -> ModuleReport {
        let mut report = ModuleReport::of(manifest_ref(), self.profile);
        report.budget = profile_budget(self.profile);
        if self.profile.is_attached() {
            let host_video_frames = self
                .compositor
                .as_ref()
                .map_or(0, CompositorSlot::video_frames_posted);
            let details = self
                .state
                .as_ref()
                .map(|s| lock(s).status_json_with_video(host_video_frames));
            let label = self.state.as_ref().map_or_else(
                || fidelity_label(self.profile).to_string(),
                |s| lock(s).fidelity(),
            );
            report.reason = Some(match self.profile {
                Profile::Real => format!("{label}: in-process APEX Codec2/Extractor/MediaPlayer bridge and AudioFlinger/AudioTrack PCM sink active"),
                Profile::Scripted => format!("{label}: simulated audio policy/flinger/track sink and focus"),
                Profile::Stub => "stub: fixed answers only; focus always granted without tracking, createTrack answers NO_INIT (no PCM sink, no live descriptors)".to_string(),
                Profile::Off => unreachable!(),
                Profile::Microg => unreachable!(),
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

    mod effects;
    mod sink;

    fn audio_node(state: &Arc<Mutex<MediaPlaybackState>>) -> AudioServiceNode {
        let core = crate::misc::AudioService::new(Arc::clone(&lock(state).shared));
        AudioServiceNode::new(Arc::clone(state), core)
    }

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
            p.write_string16("dev.raydo.test").unwrap();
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
        assert!(rep.reason.unwrap().starts_with("real(swcodec,null-audio-sink):"));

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
        cblk_file.write_all_at(&1u32.to_le_bytes(), CBLK_OFF_START_THRESHOLD).unwrap();
        host.transact(track_id, TX_TRACK_START, &mut start_req, &mut start_rep, 0)
            .unwrap();
        play_for(&mut host, 20);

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

    fn attached(profile: Profile) -> (ModuleRegistry, ServiceHost) {
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        let mut host = ServiceHost::new();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        reg.attach(&mut host, MODULE_ID, profile, &ModuleConfig::default())
            .unwrap();
        (reg, host)
    }

    fn create_track_request(frame_count: i64, session: i32) -> Parcel {
        let mut req = Parcel::new();
        let _ = req.write_interface_token(AUDIO_FLINGER_DESCRIPTOR);
        req.write_parcelable_marker(true);
        write_parcelable_sized(&mut req, |p| {
            p.write_parcelable_marker(false);
            p.write_parcelable_marker(false);
            p.write_parcelable_marker(false);
            p.write_int32(0);
            p.write_int64(frame_count);
            p.write_int64(0);
            p.write_int32(0);
            p.write_int32(session);
            Ok(())
        })
        .unwrap();
        req.set_data_position(0);
        req
    }

    struct CreatedTrack {
        binder: BinderId,
        session_id: i32,
    }

    fn create_track_raw(host: &mut ServiceHost, frame_count: i64) -> Parcel {
        create_track_in_session(host, frame_count, 0)
    }

    fn create_track_in_session(host: &mut ServiceHost, frame_count: i64, session: i32) -> Parcel {
        let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
        let mut req = create_track_request(frame_count, session);
        let mut rep = Parcel::new();
        host.transact(af, TX_AF_CREATE_TRACK, &mut req, &mut rep, 0)
            .unwrap();
        rep.set_data_position(0);
        rep
    }

    fn create_track(host: &mut ServiceHost, frame_count: i64) -> CreatedTrack {
        read_created_track(&mut create_track_raw(host, frame_count))
    }

    fn read_created_track(rep: &mut Parcel) -> CreatedTrack {
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert!(rep.read_parcelable_marker().unwrap());
        let _len = rep.read_int32().unwrap();
        let _flags = rep.read_int32().unwrap();
        let _fc = rep.read_int64().unwrap();
        let _nfc = rep.read_int64().unwrap();
        let _dev = rep.read_int32().unwrap();
        let session_id = rep.read_int32().unwrap();
        let _sr = rep.read_int32().unwrap();
        let _st = rep.read_int32().unwrap();
        let _affc = rep.read_int64().unwrap();
        let _afsr = rep.read_int32().unwrap();
        let _ = read_audio_channel_layout(rep).unwrap();
        let _ = read_audio_format_description(rep).unwrap();
        let _lat = rep.read_int32().unwrap();
        let _out = rep.read_int32().unwrap();
        let _port = rep.read_int32().unwrap();
        let binder = rep.read_strong_binder().unwrap().unwrap();
        CreatedTrack { binder, session_id }
    }

    fn track_cblk(host: &mut ServiceHost, track: BinderId) -> File {
        let mut req = Parcel::new();
        req.write_interface_token(AUDIO_TRACK_DESCRIPTOR).unwrap();
        req.set_data_position(0);
        let mut rep = Parcel::new();
        host.transact(track, TX_TRACK_GET_CBLK, &mut req, &mut rep, 0)
            .unwrap();
        rep.set_data_position(0);
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert_eq!(rep.read_int32().unwrap(), 1);
        let _sfr_len = rep.read_int32().unwrap();
        assert!(rep.read_parcelable_marker().unwrap());
        assert_eq!(rep.read_int32().unwrap(), 0);
        let raw_fd = rep.read_file_descriptor().unwrap().unwrap();
        let borrowed = rep.borrowed_file_descriptor(raw_fd).unwrap();
        File::from(ParcelFd::dup(borrowed).unwrap().into_owned())
    }

    fn track_tx(host: &mut ServiceHost, track: BinderId, code: u32) {
        let mut req = Parcel::new();
        req.write_interface_token(AUDIO_TRACK_DESCRIPTOR).unwrap();
        req.set_data_position(0);
        let mut rep = Parcel::new();
        host.transact(track, code, &mut req, &mut rep, 0).unwrap();
    }

    fn acquire_session(host: &mut ServiceHost, session_id: i32) {
        session_tx(host, TX_AF_ACQUIRE_AUDIO_SESSION_ID, session_id);
    }

    fn release_session(host: &mut ServiceHost, session_id: i32) {
        session_tx(host, TX_AF_RELEASE_AUDIO_SESSION_ID, session_id);
    }

    fn session_tx(host: &mut ServiceHost, code: u32, session_id: i32) {
        let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
        let mut req = Parcel::new();
        let _ = req.write_interface_token(AUDIO_FLINGER_DESCRIPTOR);
        req.write_int32(session_id);
        req.write_int32(1);
        req.set_data_position(0);
        let mut rep = Parcel::new();
        host.transact(af, code, &mut req, &mut rep, 0).unwrap();
    }

    #[test]
    fn tracks_that_share_a_session_end_one_by_one() {
        let (mut reg, mut host) = attached(Profile::Real);
        let session = 700;
        let tracks: Vec<BinderId> = (0..2)
            .map(|_| {
                let mut rep = create_track_in_session(&mut host, 0, session);
                acquire_session(&mut host, session);
                read_created_track(&mut rep).binder
            })
            .collect();
        track_tx(&mut host, tracks[0], TX_TRACK_START);
        create_track_in_session(&mut host, 0, session);
        release_session(&mut host, session);
        let audio = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        let states: Vec<_> = audio["tracks"].as_array().unwrap().iter().map(|t| &t["state"]).collect();
        assert_eq!(states, ["playing", "released", "stopped"], "the track that stopped is gone");
    }

    #[test]
    fn a_second_owner_of_the_audio_session_does_not_stop_its_track() {
        let (mut reg, mut host) = attached(Profile::Real);
        let track = create_track(&mut host, 4096);
        acquire_session(&mut host, track.session_id);
        track_tx(&mut host, track.binder, TX_TRACK_START);
        acquire_session(&mut host, track.session_id);
        release_session(&mut host, track.session_id);
        let audio = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(audio["active_tracks"], 1, "the effect left, the track plays");
        release_session(&mut host, track.session_id);
        let audio = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(audio["active_tracks"], 0, "the last owner ends the track");
    }

    fn pattern_pcm(frames: usize) -> Vec<u8> {
        let mut pcm = Vec::with_capacity(frames * 4);
        for i in 0..frames {
            let s = (((i * 7919) % 20000) as i32 - 10000) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
            pcm.extend_from_slice(&s.wrapping_neg().to_le_bytes());
        }
        pcm
    }

    fn write_fifo(cblk: &File, pcm: &[u8], frames: u32) {
        cblk.write_all_at(pcm, CBLK_HEADER_BYTES as u64).unwrap();
        cblk.write_all_at(&frames.to_le_bytes(), CBLK_OFF_REAR).unwrap();
        cblk.write_all_at(&1u32.to_le_bytes(), CBLK_OFF_START_THRESHOLD).unwrap();
    }

    /// Move the clock of the sink and run the timed turns of the peer loop.
    fn play_for(host: &mut ServiceHost, ms: u64) {
        for _ in 0..ms / 10 {
            super::sink::TEST_CLOCK.with(|c| c.set(c.get() + Duration::from_millis(10)));
            host.take_timed_deliveries();
        }
    }

    fn read_u32(cblk: &File, offset: u64) -> u32 {
        let mut buf = [0u8; 4];
        cblk.read_exact_at(&mut buf, offset).unwrap();
        u32::from_le_bytes(buf)
    }

    fn method(name: &str) -> MethodInfo {
        MethodInfo {
            name: name.to_string(),
            signature: String::new(),
            return_type: String::new(),
            code: 0,
            oneway: false,
            args: Vec::new(),
            reply: Vec::new(),
            incomplete: None,
        }
    }

    #[test]
    fn pcm_sha256_is_full_capture_digest_beyond_two_mib() {
        let (mut reg, mut host) = attached(Profile::Real);
        let track = create_track(&mut host, 1 << 20);
        let cblk = track_cblk(&mut host, track.binder);
        let frames = 3 * 1024 * 1024 / 4;
        let pcm = pattern_pcm(frames);
        assert!(pcm.len() > 2 * 1024 * 1024);
        write_fifo(&cblk, &pcm, frames as u32);
        track_tx(&mut host, track.binder, TX_TRACK_START);
        play_for(&mut host, 16_600);

        let expected = format_hex(&Sha256::digest(&pcm));
        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["frames_written"], frames as u64);
        assert_eq!(metrics["pcm_sha256"], expected.as_str());
        assert_eq!(metrics["tracks"][0]["pcm_sha256"], expected.as_str());
        assert_eq!(read_u32(&cblk, CBLK_OFF_FRONT), frames as u32);
        assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), frames as u32);
    }

    #[test]
    fn status_and_audio_reads_do_not_consume_the_fifo() {
        let (mut reg, mut host) = attached(Profile::Real);
        let track = create_track(&mut host, 0);
        let cblk = track_cblk(&mut host, track.binder);
        let pcm = pattern_pcm(256);
        write_fifo(&cblk, &pcm, 256);

        for op in ["status", "audio", "status"] {
            let v = reg.control(&mut host, MODULE_ID, op, &json!({})).unwrap();
            let audio = if op == "status" { &v["audio"] } else { &v };
            assert_eq!(audio["frames_written"], 0);
            assert_eq!(audio["head_advanced"], false);
        }
        assert_eq!(read_u32(&cblk, CBLK_OFF_FRONT), 0);
        assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), 0);

        track_tx(&mut host, track.binder, TX_TRACK_START);
        play_for(&mut host, 20);
        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["frames_written"], 256);
        assert_eq!(read_u32(&cblk, CBLK_OFF_FRONT), 256);
        assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), 256);
    }

    #[test]
    fn oversized_guest_track_requests_are_rejected_before_allocation() {
        let (mut reg, mut host) = attached(Profile::Real);
        for fc in [1i64 << 40, i64::MAX, (MAX_TRANSFER_BYTES / 4) as i64 + 1] {
            let mut rep = create_track_raw(&mut host, fc);
            assert_eq!(rep.read_int32().unwrap(), EX_SERVICE_SPECIFIC);
            let _msg = rep.read_string16().unwrap();
            assert_eq!(rep.read_int32().unwrap(), 0);
            assert_eq!(rep.read_int32().unwrap(), STATUS_BAD_VALUE);
        }
        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["total_tracks"], 0);
        assert_eq!(metrics["live_fds"], 0);
    }

    #[test]
    fn static_region_bounds_are_validated_against_the_descriptor() {
        let memfd = ParcelFd::memfd_sized("raydo-static-test", 4096).unwrap();
        let file = File::from(memfd.into_owned());
        assert_eq!(validate_static_region(&file, 0, 4096, 1).unwrap(), (0, 4096));
        assert!(validate_static_region(&file, 1, 4096, 1).is_err());
        assert!(validate_static_region(&file, -1, 16, 1).is_err());
        assert!(validate_static_region(&file, 0, 0, 1).is_err());
        assert!(validate_static_region(&file, i64::MAX, 16, 1).is_err());
        assert!(validate_static_region(&file, 0, (MAX_TRANSFER_BYTES + 1) as i64, 1).is_err());
    }

    #[test]
    fn stub_profile_creates_no_pcm_ring_and_tracks_no_focus() {
        let (mut reg, mut host) = attached(Profile::Stub);
        let mut rep = create_track_raw(&mut host, 0);
        assert_eq!(rep.read_int32().unwrap(), EX_SERVICE_SPECIFIC);
        let _msg = rep.read_string16().unwrap();
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert_eq!(rep.read_int32().unwrap(), STATUS_NO_INIT);

        let state = Arc::new(Mutex::new(MediaPlaybackState::new(Profile::Stub, SharedAudio::default())));
        let mut node = audio_node(&state);
        let granted = node
            .call(
                AUDIO_SERVICE_DESCRIPTOR,
                &method("requestAudioFocus"),
                &[
                    Value::Unit,
                    Value::Int(1),
                    Value::Binder(Some(BinderId(0x51))),
                    Value::Binder(Some(BinderId(0x52))),
                    Value::Str(Some("client".into())),
                    Value::Str(Some("pkg".into())),
                ],
            )
            .unwrap();
        assert_eq!(granted.reply, vec![Value::Int(1)]);
        assert!(lock(&state).focus_stack.is_empty());
        assert!(lock(&state).refs.is_empty());

        reg.control(&mut host, MODULE_ID, "audio", &json!({ "drain": true }))
            .unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["fidelity"], "stub");
        assert_eq!(status["focus_stack_len"], 0);
        assert_eq!(status["audio"]["total_tracks"], 0);
        assert_eq!(status["audio"]["live_fds"], 0);
        assert_eq!(status["audio"]["frames_written"], 0);
    }

    #[test]
    fn released_tracks_close_descriptors_and_keep_bounded_summaries() {
        let (mut reg, mut host) = attached(Profile::Real);
        let track = create_track(&mut host, 0);
        let cblk = track_cblk(&mut host, track.binder);
        write_fifo(&cblk, &pattern_pcm(128), 128);
        track_tx(&mut host, track.binder, TX_TRACK_START);
        play_for(&mut host, 20);
        track_tx(&mut host, track.binder, TX_TRACK_STOP);
        release_session(&mut host, track.session_id);

        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["live_fds"], 0);
        assert_eq!(metrics["tracks"][0]["state"], "released");
        assert_eq!(metrics["tracks"][0]["live_fds"], 0);
        assert_eq!(metrics["frames_written"], 128);
        assert_ne!(read_u32(&cblk, CBLK_OFF_FLAGS) & CBLK_FLAG_INVALID, 0);

        let cycles = MAX_RETAINED_RELEASED_TRACKS + 8;
        for _ in 0..cycles {
            let t = create_track(&mut host, 0);
            release_session(&mut host, t.session_id);
        }
        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["live_fds"], 0);
        assert_eq!(metrics["total_tracks"], cycles + 1);
        assert_eq!(
            metrics["tracks"].as_array().unwrap().len(),
            MAX_RETAINED_RELEASED_TRACKS
        );
        assert_eq!(metrics["frames_written"], 128);
    }

    #[test]
    fn process_death_reclaims_that_process_tracks() {
        let (mut reg, mut host) = attached(Profile::Real);
        raydo_parcel::push_calling_identity(10_100, 4242);
        let doomed = create_track(&mut host, 0);
        raydo_parcel::registry::pop_calling_identity();
        raydo_parcel::push_calling_identity(10_101, 4343);
        let _survivor = create_track(&mut host, 0);
        raydo_parcel::registry::pop_calling_identity();
        let _ = track_cblk(&mut host, doomed.binder);

        host.objects_process_died(4242);
        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["live_fds"], 1);
        assert_eq!(metrics["tracks"][0]["state"], "released");
        assert_eq!(metrics["tracks"][1]["state"], "stopped");
    }

    #[test]
    fn reset_clears_stats_in_place_and_preserves_tracks_and_focus() {
        let (mut reg, mut host) = attached(Profile::Real);
        let track = create_track(&mut host, 0);
        let cblk = track_cblk(&mut host, track.binder);
        write_fifo(&cblk, &pattern_pcm(64), 64);
        track_tx(&mut host, track.binder, TX_TRACK_START);
        play_for(&mut host, 20);
        track_tx(&mut host, track.binder, TX_TRACK_PAUSE);

        let audio_binder = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let mut p = Parcel::new();
        p.write_interface_token(AUDIO_SERVICE_DESCRIPTOR).unwrap();
        p.write_parcelable_marker(false);
        p.write_int32(1);
        p.write_strong_binder_opt(None);
        p.write_strong_binder_opt(None);
        p.write_string16("client-1").unwrap();
        p.write_string16("dev.raydo.test").unwrap();
        p.write_string16("").unwrap();
        p.write_int32(0);
        p.write_strong_binder_opt(None);
        p.write_int32(34);
        p.set_data_position(0);
        let mut r = Parcel::new();
        host.transact(audio_binder, 70, &mut p, &mut r, 0).unwrap();

        reg.control(&mut host, MODULE_ID, "reset", &json!({})).unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["focus_stack_len"], 1);
        assert_eq!(status["events_count"], 0);
        assert_eq!(status["audio"]["total_tracks"], 1);
        assert_eq!(status["audio"]["live_fds"], 1);
        assert_eq!(status["audio"]["frames_written"], 0);
        assert_eq!(status["audio"]["tracks"][0]["track_id"], 1);
        assert_eq!(status["audio"]["tracks"][0]["server_head"], 64);

        write_fifo(&cblk, &pattern_pcm(96), 64 + 32);
        track_tx(&mut host, track.binder, TX_TRACK_START);
        play_for(&mut host, 20);
        let metrics = reg.control(&mut host, MODULE_ID, "audio", &json!({})).unwrap();
        assert_eq!(metrics["frames_written"], 32);
        assert_eq!(metrics["tracks"][0]["server_head"], 96);
    }

    #[test]
    fn spatializer_queries_answer_unavailable_and_callbacks_register() {
        let state = Arc::new(Mutex::new(MediaPlaybackState::new(Profile::Real, SharedAudio::default())));
        let mut node = audio_node(&state);
        for name in ["isSpatializerEnabled", "isSpatializerAvailable", "canBeSpatialized"] {
            let out = node
                .call(AUDIO_SERVICE_DESCRIPTOR, &method(name), &[])
                .unwrap();
            assert!(
                matches!(out.reply.as_slice(), [Value::Bool(false)]),
                "{name} must answer false, got {:?}",
                out.reply
            );
        }
        let level = node
            .call(AUDIO_SERVICE_DESCRIPTOR, &method("getSpatializerImmersiveAudioLevel"), &[])
            .unwrap();
        assert!(matches!(level.reply.as_slice(), [Value::Int(0)]));
        let reg = node
            .call(AUDIO_SERVICE_DESCRIPTOR, &method("registerSpatializerCallback"), &[])
            .unwrap();
        assert!(reg.reply.is_empty());
    }

    #[test]
    fn a_named_profile_attaches_at_launch_only() {
        assert_eq!(manifest_ref().attach, AttachMode::AtLaunch);
    }

    #[test]
    fn codecs_op_reports_only_observed_codec_clients() {
        let (mut reg, mut host) = attached(Profile::Real);
        let before = reg.control(&mut host, MODULE_ID, "codecs", &json!({})).unwrap();
        assert_eq!(before["active_count"], 0);
        assert!(before.get("available").is_none());
        {
            let state = Arc::new(Mutex::new(MediaPlaybackState::new(Profile::Real, SharedAudio::default())));
            let mut st = lock(&state);
            st.upsert_codec_client(7, 2, 10000, "c2.android.avc.decoder".into(), "started", Some((false, false, 64, 64)));
            let j = st.codecs_json();
            assert_eq!(j["active_count"], 1);
            assert_eq!(j["active"][0]["name"], "c2.android.avc.decoder");
            st.upsert_codec_client(7, 2, 10000, String::new(), "removed", None);
            assert_eq!(st.codecs_json()["active_count"], 0);
        }
    }

    #[test]
    fn focus_abandon_matches_exact_client_and_keeps_shared_refs() {
        let state = Arc::new(Mutex::new(MediaPlaybackState::new(Profile::Real, SharedAudio::default())));
        let mut node = audio_node(&state);
        let shared_dispatcher = BinderId(0x77);
        let request = |node: &mut AudioServiceNode, client: &str, token: u64| {
            node.call(
                AUDIO_SERVICE_DESCRIPTOR,
                &method("requestAudioFocus"),
                &[
                    Value::Unit,
                    Value::Int(1),
                    Value::Binder(Some(BinderId(token))),
                    Value::Binder(Some(shared_dispatcher)),
                    Value::Str(Some(client.into())),
                    Value::Str(Some("pkg".into())),
                ],
            )
            .unwrap();
        };
        request(&mut node, "a", 0x10);
        request(&mut node, "b", 0x11);
        let _ = node.drain_retained();

        node.call(
            AUDIO_SERVICE_DESCRIPTOR,
            &method("abandonAudioFocus"),
            &[
                Value::Binder(Some(shared_dispatcher)),
                Value::Str(Some("zzz".into())),
            ],
        )
        .unwrap();
        assert_eq!(lock(&state).focus_stack.len(), 2);

        node.call(
            AUDIO_SERVICE_DESCRIPTOR,
            &method("abandonAudioFocus"),
            &[
                Value::Binder(Some(BinderId(0x99))),
                Value::Str(Some("a".into())),
            ],
        )
        .unwrap();
        assert_eq!(lock(&state).focus_stack.len(), 2);

        node.call(
            AUDIO_SERVICE_DESCRIPTOR,
            &method("abandonAudioFocus"),
            &[
                Value::Binder(Some(shared_dispatcher)),
                Value::Str(Some("a".into())),
            ],
        )
        .unwrap();
        {
            let st = lock(&state);
            assert_eq!(st.focus_stack.len(), 1);
            assert_eq!(st.focus_stack[0].client_id, "b");
            assert!(st.refs.holds(shared_dispatcher));
            assert!(!st.refs.holds(BinderId(0x10)));
            assert!(st.refs.holds(BinderId(0x11)));
        }

        request(&mut node, "b", 0x12);
        {
            let st = lock(&state);
            assert!(st.refs.holds(shared_dispatcher));
            assert!(!st.refs.holds(BinderId(0x11)));
            assert!(st.refs.holds(BinderId(0x12)));
        }

        node.call(
            AUDIO_SERVICE_DESCRIPTOR,
            &method("unregisterAudioFocusClient"),
            &[Value::Str(Some("b".into()))],
        )
        .unwrap();
        let st = lock(&state);
        assert!(st.focus_stack.is_empty());
        assert!(st.refs.is_empty());
    }

    #[test]
    fn dead_focus_owner_is_removed_and_focus_returns_to_previous_owner() {
        let state = Arc::new(Mutex::new(MediaPlaybackState::new(Profile::Real, SharedAudio::default())));
        let mut node = audio_node(&state);
        let request = |node: &mut AudioServiceNode, client: &str, token: u64, disp: u64| {
            node.call(
                AUDIO_SERVICE_DESCRIPTOR,
                &method("requestAudioFocus"),
                &[
                    Value::Unit,
                    Value::Int(1),
                    Value::Binder(Some(BinderId(token))),
                    Value::Binder(Some(BinderId(disp))),
                    Value::Str(Some(client.into())),
                    Value::Str(Some("pkg".into())),
                ],
            )
            .unwrap()
        };
        raydo_parcel::push_calling_identity(10_100, 4242);
        let first = request(&mut node, "a", 0x10, 0x20);
        raydo_parcel::registry::pop_calling_identity();
        assert!(first.deliveries.is_empty());
        raydo_parcel::push_calling_identity(10_101, 4343);
        let second = request(&mut node, "b", 0x11, 0x21);
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(second.deliveries.len(), 1);
        assert_eq!(second.deliveries[0].target, BinderId(0x20));
        assert!(node.drain_raw_deliveries().is_empty());
        let _ = node.drain_retained();

        assert!(node.process_died(9999).is_empty());
        let mut released = node.process_died(4343);
        released.sort_by_key(|id| id.0);
        assert_eq!(released, vec![BinderId(0x11), BinderId(0x21)]);
        let queued = node.drain_raw_deliveries();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].target, BinderId(0x20));
        let st = lock(&state);
        assert_eq!(st.focus_stack.len(), 1);
        assert_eq!(st.focus_stack[0].client_id, "a");
        assert!(st.refs.holds(BinderId(0x10)));
        assert!(st.refs.holds(BinderId(0x20)));
        assert!(!st.refs.holds(BinderId(0x21)));
    }

    #[test]
    fn audio_flinger_death_hook_drops_finished_track_nodes_from_host() {
        let (_reg, mut host) = attached(Profile::Real);
        raydo_parcel::push_calling_identity(10_100, 4242);
        let doomed = create_track(&mut host, 0);
        raydo_parcel::registry::pop_calling_identity();
        raydo_parcel::push_calling_identity(10_101, 4343);
        let survivor = create_track(&mut host, 0);
        raydo_parcel::registry::pop_calling_identity();
        let before = host.dynamic_objects();

        host.objects_process_died(4242);
        assert_eq!(host.dynamic_objects(), before - 1);
        let mut req = Parcel::new();
        req.write_interface_token(AUDIO_TRACK_DESCRIPTOR).unwrap();
        req.set_data_position(0);
        let mut rep = Parcel::new();
        assert!(host
            .transact(doomed.binder, TX_TRACK_START, &mut req, &mut rep, 0)
            .is_err());
        track_tx(&mut host, survivor.binder, TX_TRACK_START);
    }

    #[test]
    fn static_region_shorter_than_one_frame_is_rejected() {
        let memfd = ParcelFd::memfd_sized("raydo-static-frame", 64).unwrap();
        let file = File::from(memfd.into_owned());
        assert!(validate_static_region(&file, 0, 3, 4).is_err());
        assert_eq!(validate_static_region(&file, 0, 4, 4).unwrap(), (0, 4));
        assert_eq!(validate_static_region(&file, 0, 7, 4).unwrap(), (0, 7));
    }

    #[test]
    fn guest_cannot_truncate_the_shared_cblk() {
        let (mut reg, mut host) = attached(Profile::Real);
        let track = create_track(&mut host, 0);
        let cblk = track_cblk(&mut host, track.binder);
        assert!(cblk.set_len(0).is_err());
        assert!(cblk.set_len(8).is_err());
        write_fifo(&cblk, &pattern_pcm(64), 64);
        track_tx(&mut host, track.binder, TX_TRACK_START);
        play_for(&mut host, 20);
        let metrics = reg
            .control(&mut host, MODULE_ID, "audio", &json!({ "drain": true }))
            .unwrap();
        assert_eq!(metrics["frames_written"], 64);
    }

    fn fmt(sample_rate: i32, channels: usize, bits: usize, is_float: bool) -> PcmFormat {
        PcmFormat {
            sample_rate,
            channels,
            bits_per_sample: bits,
            is_float,
            frame_size: channels * (bits / 8),
        }
    }

    #[test]
    fn capture_rings_keep_whole_frames_when_evicting() {
        let mut ring = VecDeque::new();
        let mut dropped = 0u64;
        let input: Vec<u8> = (0..2_097_156u32).map(|i| (i % 251) as u8).collect();
        push_ring_bounded(&mut ring, &mut dropped, &input, MAX_CAPTURED_PCM_BYTES, 6);
        assert_eq!(ring.len() % 6, 0);
        assert_eq!(ring.len(), MAX_CAPTURED_PCM_BYTES - MAX_CAPTURED_PCM_BYTES % 6);
        let tail = &input[input.len() - ring.len()..];
        assert!(ring.iter().copied().eq(tail.iter().copied()));
        assert_eq!(dropped as usize, input.len() - ring.len());

        let mut small = VecDeque::new();
        let mut small_dropped = 0u64;
        for _ in 0..200 {
            push_ring_bounded(&mut small, &mut small_dropped, &[7u8; 6 * 1000], 512 * 1024, 6);
            assert_eq!(small.len() % 6, 0);
            assert!(small.len() <= 512 * 1024);
        }
    }

    #[test]
    fn capture_flags_mixed_formats_and_clears_with_reset() {
        let mut capture = PcmCapture::new(true);
        capture.record(&[0u8; 8], fmt(44_100, 1, 16, false));
        assert!(!capture.mixed_formats);
        capture.record(&[0u8; 8], fmt(44_100, 1, 16, false));
        assert!(!capture.mixed_formats);
        capture.record(&[0u8; 8], fmt(48_000, 2, 16, false));
        assert!(capture.mixed_formats);
        capture.clear();
        assert!(!capture.mixed_formats);
        assert!(capture.format.is_none());
    }

    #[test]
    fn float_pcm_wav_declares_ieee_float() {
        let pcm: Vec<u8> = [0.5f32, -0.25f32].iter().flat_map(|v| v.to_le_bytes()).collect();
        let wav = encode_wav_bytes(&pcm, fmt(48_000, 1, 32, true));
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), 3);
        assert_eq!(u32::from_le_bytes([wav[16], wav[17], wav[18], wav[19]]), 18);
        assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 32);
        let riff = u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]) as usize;
        assert_eq!(riff, wav.len() - 8);
        assert_eq!(&wav[wav.len() - pcm.len() - 8..wav.len() - pcm.len() - 4], b"data");
        assert_eq!(&wav[wav.len() - pcm.len()..], pcm.as_slice());
        let int_wav = encode_wav_bytes(&[0u8; 4], fmt(44_100, 1, 16, false));
        assert_eq!(u16::from_le_bytes([int_wav[20], int_wav[21]]), 1);
        assert_eq!(int_wav.len(), 44 + 4);
    }

    #[test]
    fn codec_client_ids_are_scoped_to_the_owning_process() {
        let state = Arc::new(Mutex::new(MediaPlaybackState::new(Profile::Real, SharedAudio::default())));
        let as_pid = |pid: i32, name: &str, st: &str| {
            raydo_parcel::push_calling_identity(10_100, pid);
            lock(&state).upsert_codec_client(7, 1, 10_100, name.into(), st, None);
            raydo_parcel::registry::pop_calling_identity();
        };
        as_pid(4242, "c2.android.avc.decoder", "created");
        as_pid(4343, "c2.android.aac.decoder", "started");
        {
            let st = lock(&state);
            assert_eq!(st.codec_clients.len(), 2);
            assert_eq!(st.codecs_json()["active_count"], 2);
        }
        let mut rm = ResourceManagerService { state: Arc::clone(&state) };
        assert!(rm.process_died(4242).is_empty());
        {
            let st = lock(&state);
            let codecs = st.codecs_json();
            assert_eq!(codecs["active_count"], 1);
            assert_eq!(codecs["active"][0]["name"], "c2.android.aac.decoder");
        }
        as_pid(4444, "c2.android.vp9.decoder", "created");
        let st = lock(&state);
        assert_eq!(st.codec_clients.len(), 3);
        assert_eq!(st.codecs_json()["active_count"], 2);
        let reborn = st.codec_clients.iter().find(|c| c.owner_pid == 4444).unwrap();
        assert_eq!(reborn.name, "c2.android.vp9.decoder");
        assert_eq!(reborn.state, "created");
        let dead = st.codec_clients.iter().find(|c| c.owner_pid == 4242).unwrap();
        assert_eq!(dead.state, "removed");
        assert_eq!(dead.name, "c2.android.avc.decoder");
    }

    #[test]
    fn wav_encoder_pads_odd_length_data_chunks() {
        let wav = encode_wav_bytes(&[1u8, 2, 3], fmt(8_000, 1, 8, false));
        assert_eq!(wav.len(), 44 + 3 + 1);
        let riff = u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]) as usize;
        assert_eq!(riff, wav.len() - 8);
        let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
        assert_eq!(data_len, 3);
        assert_eq!(&wav[44..47], &[1u8, 2, 3]);
        assert_eq!(wav[47], 0);
    }

    #[test]
    fn codec_client_records_die_with_their_process() {
        let state = Arc::new(Mutex::new(MediaPlaybackState::new(Profile::Real, SharedAudio::default())));
        raydo_parcel::push_calling_identity(10_100, 4242);
        lock(&state).upsert_codec_client(7, 1, 10_100, "c2.android.avc.decoder".into(), "created", None);
        raydo_parcel::registry::pop_calling_identity();
        raydo_parcel::push_calling_identity(10_101, 4343);
        lock(&state).upsert_codec_client(8, 2, 10_101, "c2.android.aac.decoder".into(), "started", None);
        raydo_parcel::registry::pop_calling_identity();
        let mut rm = ResourceManagerService { state: Arc::clone(&state) };
        assert!(rm.process_died(0).is_empty());
        assert_eq!(lock(&state).codecs_json()["active_count"], 2);
        assert!(rm.process_died(4242).is_empty());
        let codecs = lock(&state).codecs_json();
        assert_eq!(codecs["active_count"], 1);
        assert_eq!(codecs["active"][0]["id"], 8);
    }

    #[test]
    fn client_config_parcel_is_keyed_by_the_client_info_id() {
        let mut p = Parcel::new();
        p.write_parcelable_marker(true);
        write_parcelable_sized(&mut p, |p| {
            p.write_parcelable_marker(true);
            write_parcelable_sized(p, |p| {
                p.write_int32(11);
                p.write_int32(10_100);
                p.write_int64(777);
                p.write_string16("c2.android.avc.decoder").unwrap();
                Ok(())
            })?;
            p.write_int32(0);
            p.write_bool(false);
            p.write_bool(false);
            p.write_int32(64);
            p.write_int32(64);
            p.write_int64(5);
            p.write_int64(999_999);
            Ok(())
        })
        .unwrap();
        p.set_data_position(0);
        let (_, _, id, name, _, _, w, h) = read_client_config_parcel(&mut p).unwrap();
        assert_eq!(id, 777);
        assert_eq!(name, "c2.android.avc.decoder");
        assert_eq!((w, h), (64, 64));
    }

    #[test]
    fn inject_error_rejects_targets_nothing_consumes() {
        let (mut reg, mut host) = attached(Profile::Real);
        for target in ["codec", "player", "extractor", "audio_service", "bogus"] {
            let err = reg
                .control(&mut host, MODULE_ID, "inject_error", &json!({ "target": target }))
                .expect_err("target must be rejected");
            assert!(err.to_string().contains("unsupported target"), "{err}");
        }
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["injected_errors"], json!({}));
        for target in ["create_track", "get_output", "focus", "start"] {
            reg.control(&mut host, MODULE_ID, "inject_error", &json!({ "target": target }))
                .unwrap();
        }
    }

    #[test]
    fn report_uses_the_same_video_frame_count_as_status() {
        let (mut reg, mut host) = attached(Profile::Scripted);
        reg.control(&mut host, MODULE_ID, "set_frame", &json!({ "source": "test_pattern", "count": 3 }))
            .unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        let report = reg.reports().into_iter().find(|r| r.id == MODULE_ID).unwrap();
        let details = report.details.unwrap();
        assert_eq!(status["video_frames_rendered"], 3);
        assert_eq!(details["video_frames_rendered"], status["video_frames_rendered"]);
        assert_eq!(details["has_video_frames"], true);
    }

    fn create_record_request(
        source: i32,
        sample_rate: i32,
        channels: i32,
        frame_count: i64,
    ) -> Parcel {
        create_record_request_with_tags(source, sample_rate, channels, frame_count, "")
    }

    fn create_record_request_with_tags(
        source: i32,
        sample_rate: i32,
        channels: i32,
        frame_count: i64,
        tags: &str,
    ) -> Parcel {
        let channel_mask = if channels == 1 { 1 } else { 3 };
        let mut req = Parcel::new();
        let _ = req.write_interface_token(AUDIO_FLINGER_DESCRIPTOR);
        req.write_parcelable_marker(true);
        write_parcelable_sized(&mut req, |p| {
            let attr = OutputAttrSummary {
                source,
                content_type: 0,
                usage: 0,
                flags: 0,
                tags: tags.to_string(),
                ..OutputAttrSummary::default()
            };
            write_audio_attributes_internal(p, &attr)?;
            let config = OutputAttrSummary {
                sample_rate,
                channel_tag: 3,
                channel_mask,
                format_type: 1,
                pcm_type: 1,
                format_encoding: String::new(),
                ..OutputAttrSummary::default()
            };
            write_audio_config_base(p, &config)?;
            p.write_parcelable_marker(true);
            write_parcelable_sized(p, |_| Ok(()))?;
            p.write_int32(0);
            p.write_int32(0);
            p.write_int64(frame_count);
            p.write_int64(0);
            p.write_int32(0);
            p.write_int32(0);
            Ok(())
        })
        .unwrap();
        req.set_data_position(0);
        req
    }

    struct CreatedRecord {
        binder: BinderId,
        cblk: File,
        session_id: i32,
        port_id: i32,
        frame_count: i64,
        notification_frame_count: i64,
        sample_rate: i32,
        cblk_bytes: usize,
    }

    fn create_record_raw(
        host: &mut ServiceHost,
        source: i32,
        sample_rate: i32,
        channels: i32,
        frame_count: i64,
    ) -> Parcel {
        create_record_raw_with_tags(host, source, sample_rate, channels, frame_count, "")
    }

    fn create_record_raw_with_tags(
        host: &mut ServiceHost,
        source: i32,
        sample_rate: i32,
        channels: i32,
        frame_count: i64,
        tags: &str,
    ) -> Parcel {
        let af = host.check_service(AUDIO_FLINGER_NAME).unwrap().unwrap();
        let mut req = create_record_request_with_tags(
            source,
            sample_rate,
            channels,
            frame_count,
            tags,
        );
        let mut rep = Parcel::new();
        host.transact(af, TX_AF_CREATE_RECORD, &mut req, &mut rep, 0)
            .unwrap();
        rep.set_data_position(0);
        rep
    }

    fn create_record(
        host: &mut ServiceHost,
        source: i32,
        sample_rate: i32,
        channels: i32,
        frame_count: i64,
    ) -> CreatedRecord {
        create_record_with_tags(host, source, sample_rate, channels, frame_count, "")
    }

    fn create_record_with_tags(
        host: &mut ServiceHost,
        source: i32,
        sample_rate: i32,
        channels: i32,
        frame_count: i64,
        tags: &str,
    ) -> CreatedRecord {
        let mut rep = create_record_raw_with_tags(
            host,
            source,
            sample_rate,
            channels,
            frame_count,
            tags,
        );
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert!(rep.read_parcelable_marker().unwrap());
        let start = rep.data_position();
        let len = rep.read_int32().unwrap();
        let _flags = rep.read_int32().unwrap();
        let frame_count = rep.read_int64().unwrap();
        let notification_frame_count = rep.read_int64().unwrap();
        let _device = rep.read_int32().unwrap();
        let session_id = rep.read_int32().unwrap();
        let sample_rate = rep.read_int32().unwrap();
        let _input_id = rep.read_int32().unwrap();
        let _one = rep.read_int32().unwrap();
        let (cblk, _offset, size) = read_optional_shared_file_region(&mut rep)
            .unwrap()
            .expect("record shared control block");
        let _zero = rep.read_int32().unwrap();
        let port_id = rep.read_int32().unwrap();
        let binder = rep.read_strong_binder().unwrap().unwrap();
        let mut attr = OutputAttrSummary::default();
        attr.channel_tag = 0;
        attr.channel_mask = 0;
        attr.sample_rate = 0;
        attr.format_type = 0;
        attr.pcm_type = -1;
        read_audio_config_base(&mut rep, &mut attr).unwrap();
        read_audio_config_base(&mut rep, &mut attr).unwrap();
        assert_eq!(attr.sample_rate, sample_rate);
        assert_eq!(rep.data_position(), start + len as usize);
        CreatedRecord {
            binder,
            cblk,
            session_id,
            port_id,
            frame_count,
            notification_frame_count,
            sample_rate,
            cblk_bytes: size as usize,
        }
    }

    fn record_tx(host: &mut ServiceHost, binder: BinderId, code: u32) {
        let mut req = Parcel::new();
        req.write_interface_token(AUDIO_RECORD_DESCRIPTOR).unwrap();
        if code == TX_RECORD_START {
            req.write_int32(0);
            req.write_int32(0);
        }
        req.set_data_position(0);
        let mut rep = Parcel::new();
        host.transact(binder, code, &mut req, &mut rep, 0).unwrap();
        rep.set_data_position(0);
        assert_eq!(rep.read_int32().unwrap(), 0);
    }

    fn tiny_wav(rate: u32, channels: u16, frames: usize) -> Vec<u8> {
        let data_len = frames * channels as usize * 2;
        let mut out = Vec::with_capacity(44 + data_len);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * channels as u32 * 2).to_le_bytes());
        out.extend_from_slice(&(channels * 2).to_le_bytes());
        out.extend_from_slice(&16u16.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data_len as u32).to_le_bytes());
        for i in 0..frames {
            let v = ((i as f64 * 0.2).sin() * 12000.0) as i16;
            for _ in 0..channels {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn set_microphone_control_validates_and_updates_status() {
        let (mut reg, mut host) = attached(Profile::Real);
        let path = std::env::temp_dir().join(format!("raydo-mic-{}.wav", std::process::id()));
        std::fs::write(&path, tiny_wav(16_000, 1, 1600)).unwrap();
        let summary = reg
            .control(
                &mut host,
                MODULE_ID,
                "set_microphone",
                &json!({ "source": "wav", "path": path, "loop": true }),
            )
            .unwrap();
        assert_eq!(summary["source"], "wav");
        assert_eq!(summary["sample_rate"], 16000);
        assert_eq!(summary["channels"], 1);
        assert_eq!(summary["frames"], 1600);
        assert_eq!(summary["duration_ms"], 100);
        assert_eq!(summary["loop"], true);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["microphone"]["source"], "wav");
        assert_eq!(status["microphone"]["path"], path.to_string_lossy().as_ref());
        assert_eq!(status["microphone"]["loop"], true);
        assert_eq!(status["microphone"]["source_frames"], 1600);
        let implicit = reg
            .control(&mut host, MODULE_ID, "set_microphone", &json!({ "path": path }))
            .unwrap();
        assert_eq!(implicit["source"], "wav");
        assert_eq!(implicit["loop"], false);
        let silence = reg
            .control(&mut host, MODULE_ID, "set_microphone", &json!({ "source": "silence" }))
            .unwrap();
        assert_eq!(silence["source"], "silence");
        assert_eq!(silence["frames"], 0);
        for (args, needle) in [
            (json!({ "source": "bogus" }), "must be"),
            (json!({ "source": "wav" }), "requires"),
            (json!({ "source": "silence", "path": path }), "not used"),
            (json!({ "source": "wav", "path": path, "loop": 1 }), "boolean"),
            (json!({ "source": "wav", "path": path, "extra": true }), "unknown"),
            (json!({ "source": "wav", "path": format!("{}.missing", path.display()) }), "cannot read"),
        ] {
            let err = reg
                .control(&mut host, MODULE_ID, "set_microphone", &args)
                .expect_err("bad microphone arguments rejected");
            assert!(err.to_string().contains(needle), "{args}: {err}");
        }
        let bad_path = std::env::temp_dir().join(format!("raydo-mic-bad-{}.wav", std::process::id()));
        std::fs::write(&bad_path, b"not a wav").unwrap();
        let err = reg
            .control(
                &mut host,
                MODULE_ID,
                "set_microphone",
                &json!({ "source": "wav", "path": bad_path }),
            )
            .expect_err("bad WAV rejected");
        assert!(err.to_string().contains("WAV"), "{err}");
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&bad_path);
    }

    #[test]
    fn create_record_wire_lifecycle_active_configs_and_release() {
        let (mut reg, mut host) = attached(Profile::Real);
        let path = std::env::temp_dir().join(format!("raydo-mic-rec-{}.wav", std::process::id()));
        std::fs::write(&path, tiny_wav(16_000, 1, 16_000)).unwrap();
        reg.control(
            &mut host,
            MODULE_ID,
            "set_microphone",
            &json!({ "source": "wav", "path": path }),
        )
        .unwrap();
        let rec = create_record(&mut host, 1, 16_000, 1, 16_000);
        assert_eq!(rec.frame_count, 16_000);
        assert_eq!(rec.notification_frame_count, 320);
        assert_eq!(rec.sample_rate, 16_000);
        assert!(rec.cblk_bytes >= CBLK_HEADER_BYTES + 16_000 * 2);
        assert_eq!(rec.port_id, 10);
        assert!(rec.session_id > 0);
        acquire_session(&mut host, rec.session_id);

        record_tx(&mut host, rec.binder, TX_RECORD_START);
        play_for(&mut host, 20);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["microphone"]["recording"], true);
        assert_eq!(status["microphone"]["active_records"], 1);
        assert_eq!(status["microphone"]["records"][0]["state"], "recording");
        assert_eq!(status["microphone"]["records"][0]["frames_produced"], 320);
        let mut pcm = vec![0u8; 320 * 2];
        rec.cblk
            .read_exact_at(&mut pcm, CBLK_HEADER_BYTES as u64)
            .unwrap();
        assert!(pcm.iter().any(|byte| *byte != 0), "tone samples in the ring");

        let audio = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let configs = host
            .invoke(audio, AUDIO_SERVICE_DESCRIPTOR, "getActiveRecordingConfigurations", &[])
            .unwrap();
        let Value::List(Some(items)) = &configs[0] else {
            panic!("expected a recording configuration list, got {:?}", configs);
        };
        assert_eq!(items.len(), 1);
        let Value::Parcelable(config) = &items[0] else {
            panic!("expected a parcelable configuration");
        };
        let Parcelable::Ordered { values, .. } = config else {
            panic!("expected an ordered parcelable configuration");
        };
        assert_eq!(values[0], Value::Int(rec.session_id));
        assert_eq!(values[1], Value::Int(1));
        assert_eq!(values[7], Value::Int(rec.port_id));

        let rear = read_u32(&rec.cblk, CBLK_OFF_REAR);
        rec.cblk
            .write_all_at(&rear.to_le_bytes(), CBLK_OFF_FRONT)
            .unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["microphone"]["frames_read"], 320);
        assert_eq!(status["microphone"]["records"][0]["frames_read"], 320);

        record_tx(&mut host, rec.binder, TX_RECORD_STOP);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["microphone"]["recording"], false);
        assert_eq!(status["microphone"]["records"][0]["state"], "stopped");
        let configs = host
            .invoke(audio, AUDIO_SERVICE_DESCRIPTOR, "getActiveRecordingConfigurations", &[])
            .unwrap();
        assert_eq!(configs[0], Value::List(Some(Vec::new())));

        release_session(&mut host, rec.session_id);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["microphone"]["live_fds"], 0);
        assert_eq!(status["microphone"]["records"][0]["state"], "released");
        let flags = read_u32(&rec.cblk, CBLK_OFF_FLAGS);
        assert_ne!(flags & CBLK_FLAG_INVALID, 0);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn create_record_requires_record_audio_permission() {
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        let mut host = ServiceHost::new();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        let store = Arc::new(Mutex::new(crate::permissions::PermissionStore::for_package(
            "dev.acos.fixtures.audiorecordprobe",
            &[],
        )));
        host.set_permission_store(Arc::clone(&store));
        reg.attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
            .unwrap();
        raydo_parcel::push_calling_identity(10_192, 4242);
        let mut rep = create_record_raw(&mut host, 1, 16_000, 1, 16_000);
        assert_eq!(rep.read_int32().unwrap(), EX_SERVICE_SPECIFIC);
        let message = rep.read_string16().unwrap().unwrap_or_default();
        assert!(message.contains("RECORD_AUDIO"), "{message}");
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert_eq!(rep.read_int32().unwrap(), STATUS_PERMISSION_DENIED);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["microphone"]["records"], json!([]));
        assert_eq!(status["microphone"]["live_fds"], 0);
        assert_eq!(status["events_count"], 1);

        store.lock().unwrap().grant("android.permission.RECORD_AUDIO");
        let rec = create_record(&mut host, 1, 16_000, 1, 16_000);
        assert!(rec.binder.0 > 0);
        raydo_parcel::registry::pop_calling_identity();
    }

    #[test]
    fn reset_clears_record_stats_and_preserves_records() {
        let (mut reg, mut host) = attached(Profile::Real);
        let rec = create_record(&mut host, 1, 16_000, 1, 16_000);
        acquire_session(&mut host, rec.session_id);
        record_tx(&mut host, rec.binder, TX_RECORD_START);
        play_for(&mut host, 20);
        record_tx(&mut host, rec.binder, TX_RECORD_STOP);
        reg.control(&mut host, MODULE_ID, "reset", &json!({})).unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["events_count"], 0);
        assert_eq!(status["microphone"]["live_fds"], 1);
        assert_eq!(status["microphone"]["frames_read"], 0);
        assert_eq!(status["microphone"]["frames_produced"], 0);
        assert_eq!(status["microphone"]["records"][0]["state"], "stopped");
    }

    #[test]
    fn process_death_reclaims_that_process_records() {
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        let mut host = ServiceHost::new();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        let store = Arc::new(Mutex::new(crate::permissions::PermissionStore::for_package(
            "dev.acos.fixtures.audiorecordprobe",
            &[],
        )));
        store.lock().unwrap().grant("android.permission.RECORD_AUDIO");
        host.set_permission_store(Arc::clone(&store));
        reg.attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
            .unwrap();
        raydo_parcel::push_calling_identity(10_100, 4242);
        let doomed = create_record(&mut host, 1, 16_000, 1, 16_000);
        raydo_parcel::registry::pop_calling_identity();
        raydo_parcel::push_calling_identity(10_101, 4343);
        let survivor = create_record(&mut host, 1, 16_000, 1, 16_000);
        raydo_parcel::registry::pop_calling_identity();
        host.objects_process_died(4242);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["microphone"]["live_fds"], 1);
        assert_eq!(status["microphone"]["records"][0]["state"], "released");
        assert_eq!(status["microphone"]["records"][1]["state"], "stopped");
        assert_eq!(status["microphone"]["records"][0]["port_id"], doomed.port_id);
        assert_eq!(status["microphone"]["records"][1]["port_id"], survivor.port_id);
    }

    fn capture_test_attr(usage: i32) -> Parcelable {
        Parcelable::ordered(
            crate::parcelable::AUDIO_ATTRIBUTES_CLASS,
            vec![
                Value::Int(usage),
                Value::Int(0),
                Value::Int(-1),
                Value::Int(0),
                Value::Int(1),
                Value::Str(Some(String::new())),
                Value::Cond {
                    present: false,
                    values: Vec::new(),
                },
            ],
        )
    }

    fn capture_test_criterion(rule: i32, usage: i32) -> Parcelable {
        Parcelable::ordered(
            crate::parcelable::AUDIO_MIX_MATCH_CRITERION_CLASS,
            vec![Value::Int(rule), Value::Parcelable(capture_test_attr(usage))],
        )
    }

    fn capture_test_format(sample_rate: i32, channel_mask: i32, encoding: i32) -> Parcelable {
        Parcelable::ordered(
            crate::parcelable::AUDIO_FORMAT_CLASS,
            vec![
                Value::Int(7),
                Value::Int(encoding),
                Value::Int(sample_rate),
                Value::Int(channel_mask),
                Value::Int(0),
            ],
        )
    }

    fn capture_test_mix(
        route_flags: i32,
        sample_rate: i32,
        channel_mask: i32,
        encoding: i32,
        allow_privileged: bool,
        voice_allowed: bool,
        criteria: Vec<Parcelable>,
        token: Option<BinderId>,
    ) -> Parcelable {
        let count = criteria.len() as i32;
        let mut rule_values = vec![
            Value::Bool(allow_privileged),
            Value::Bool(voice_allowed),
            Value::Int(0),
            Value::Int(count),
        ];
        for criterion in criteria {
            rule_values.push(Value::Parcelable(criterion));
        }
        let rule = Parcelable::ordered(crate::parcelable::AUDIO_MIXING_RULE_CLASS, rule_values);
        Parcelable::ordered(
            crate::parcelable::AUDIO_MIX_CLASS,
            vec![
                Value::Int(route_flags),
                Value::Int(0),
                Value::Int(0),
                Value::Str8(Some(String::new())),
                Value::Parcelable(capture_test_format(sample_rate, channel_mask, encoding)),
                Value::Parcelable(rule),
                Value::Binder(token),
            ],
        )
    }

    fn capture_test_policy_config(mixes: Vec<Parcelable>) -> Parcelable {
        let count = mixes.len() as i32;
        let mut values = vec![Value::Int(count)];
        for mix in mixes {
            values.push(Value::Parcelable(mix));
        }
        Parcelable::ordered(crate::parcelable::AUDIO_POLICY_CONFIG_CLASS, values)
    }

    fn invoke_register_policy(
        host: &mut ServiceHost,
        config: Parcelable,
        callback: BinderId,
        has_focus: bool,
        projection: Option<BinderId>,
    ) -> Option<String> {
        let audio = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let reply = host
            .invoke(
                audio,
                AUDIO_SERVICE_DESCRIPTOR,
                "registerAudioPolicy",
                &[
                    Value::Parcelable(config),
                    Value::Binder(Some(callback)),
                    Value::Bool(has_focus),
                    Value::Bool(false),
                    Value::Bool(false),
                    Value::Bool(false),
                    Value::Binder(projection),
                ],
            )
            .unwrap();
        match reply.first() {
            Some(Value::Str(registration)) => registration.clone(),
            other => panic!("unexpected registerAudioPolicy reply {other:?}"),
        }
    }

    fn invoke_policy_mix_op(
        host: &mut ServiceHost,
        method: &str,
        config: Parcelable,
        callback: BinderId,
    ) -> i32 {
        let audio = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let reply = host
            .invoke(
                audio,
                AUDIO_SERVICE_DESCRIPTOR,
                method,
                &[Value::Parcelable(config), Value::Binder(Some(callback))],
            )
            .unwrap();
        match reply.first() {
            Some(Value::Int(value)) => *value,
            other => panic!("unexpected {method} reply {other:?}"),
        }
    }

    fn capture_test_media_mix(usage: i32) -> Parcelable {
        capture_test_mix(
            3,
            48_000,
            3,
            2,
            false,
            false,
            vec![capture_test_criterion(1, usage)],
            None,
        )
    }

    #[test]
    fn capture_helpers_map_policy_flags_and_extract_tags() {
        assert_eq!(
            capture::capture_policy_flags(crate::misc::ALLOW_CAPTURE_BY_ALL),
            0
        );
        assert_eq!(
            capture::capture_policy_flags(crate::misc::ALLOW_CAPTURE_BY_SYSTEM),
            0x400
        );
        assert_eq!(
            capture::capture_policy_flags(crate::misc::ALLOW_CAPTURE_BY_NONE),
            0x1400
        );
        assert_eq!(
            capture::extract_capture_address("addr=12:ap:1mixp:0").as_deref(),
            Some("12:ap:1mixp:0")
        );
        assert_eq!(
            capture::extract_capture_address("fixedVolume;addr=regmixp:2;other").as_deref(),
            Some("regmixp:2")
        );
        assert_eq!(capture::extract_capture_address("fixedVolume"), None);
        assert_eq!(capture::extract_capture_address("addr=;next"), None);
    }

    #[test]
    fn capture_policy_lifecycle_register_add_remove_unregister() {
        let (mut reg, mut host) = attached(Profile::Real);
        let callback = BinderId(900);
        let first = capture_test_policy_config(vec![capture_test_media_mix(1)]);
        raydo_parcel::push_calling_identity(SYSTEM_UID, 4321);
        let registration = invoke_register_policy(&mut host, first, callback, false, None)
            .expect("system policy registration succeeds");
        assert!(registration.ends_with(":ap:1"), "{registration}");
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        let policies = status["audio_policies"].as_array().unwrap();
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0]["registration_id"], registration);
        assert_eq!(policies[0]["callback"], 900);
        let mixes = policies[0]["mixes"].as_array().unwrap();
        assert_eq!(mixes.len(), 1);
        let first_registration = format!("{registration}mixp:0");
        assert_eq!(mixes[0]["registration"], first_registration);
        assert_eq!(mixes[0]["device_address"], first_registration);
        assert_eq!(mixes[0]["device_type"], 0x8000);
        assert_eq!(mixes[0]["route_flags"], 3);
        assert_eq!(mixes[0]["sample_rate"], 48000);
        assert_eq!(mixes[0]["channel_count"], 2);
        assert_eq!(mixes[0]["encoding"], 2);
        assert_eq!(mixes[0]["criteria_count"], 1);
        assert_eq!(mixes[0]["voice_allowed"], false);

        let duplicate = capture_test_policy_config(vec![capture_test_media_mix(1)]);
        assert_eq!(
            invoke_register_policy(&mut host, duplicate, callback, false, None),
            None,
            "the same callback cannot register twice"
        );

        let second = capture_test_policy_config(vec![capture_test_mix(
            3,
            48_000,
            3,
            2,
            false,
            false,
            vec![capture_test_criterion(1, 14)],
            None,
        )]);
        assert_eq!(invoke_policy_mix_op(&mut host, "addMixForPolicy", second.clone(), callback), 0);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        let mixes = status["audio_policies"][0]["mixes"].as_array().unwrap();
        assert_eq!(mixes.len(), 2);
        assert_eq!(mixes[1]["registration"], format!("{registration}mixp:1"));
        assert_eq!(invoke_policy_mix_op(&mut host, "removeMixForPolicy", second.clone(), callback), 0);
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["audio_policies"][0]["mixes"].as_array().unwrap().len(), 1);
        assert_eq!(invoke_policy_mix_op(&mut host, "removeMixForPolicy", second, callback), -1);

        let audio = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let reply = host
            .invoke(
                audio,
                AUDIO_SERVICE_DESCRIPTOR,
                "hasRegisteredDynamicPolicy",
                &[],
            )
            .unwrap();
        assert_eq!(reply, vec![Value::Bool(true)]);
        host.invoke(
            audio,
            AUDIO_SERVICE_DESCRIPTOR,
            "unregisterAudioPolicyAsync",
            &[Value::Binder(Some(callback))],
        )
        .unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["audio_policies"], json!([]));
        let reply = host
            .invoke(
                audio,
                AUDIO_SERVICE_DESCRIPTOR,
                "hasRegisteredDynamicPolicy",
                &[],
            )
            .unwrap();
        assert_eq!(reply, vec![Value::Bool(false)]);
        let events = reg.control(&mut host, MODULE_ID, "events", &json!({})).unwrap();
        let kinds: Vec<&str> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["kind"].as_str().unwrap_or(""))
            .collect();
        assert!(kinds.contains(&"policy_rejected"), "{kinds:?}");
        assert!(kinds.contains(&"policy_register"), "{kinds:?}");
        assert!(kinds.contains(&"policy_add_mix"), "{kinds:?}");
        assert!(kinds.contains(&"policy_remove_mix"), "{kinds:?}");
        assert!(kinds.contains(&"policy_unregister"), "{kinds:?}");
        raydo_parcel::registry::pop_calling_identity();
    }

    #[test]
    fn capture_policy_permissions_projection_and_privileged_format() {
        let mut reg = ModuleRegistry::new();
        reg.add(Box::new(CoreModule::new())).unwrap();
        reg.add(Box::new(MediaPlaybackModule::new())).unwrap();
        let mut host = ServiceHost::new();
        reg.attach(&mut host, "core", Profile::Real, &ModuleConfig::default())
            .unwrap();
        let store = Arc::new(Mutex::new(crate::permissions::PermissionStore::for_package(
            "dev.acos.fixtures.mediaprojectionprobe",
            &[],
        )));
        host.set_permission_store(Arc::clone(&store));
        reg.attach(&mut host, MODULE_ID, Profile::Real, &ModuleConfig::default())
            .unwrap();
        raydo_parcel::push_calling_identity(10_200, 4300);

        let media = capture_test_policy_config(vec![capture_test_media_mix(1)]);
        assert_eq!(
            invoke_register_policy(&mut host, media.clone(), BinderId(901), true, None),
            None,
            "focus policy needs MODIFY_AUDIO_ROUTING"
        );
        let empty = capture_test_policy_config(vec![]);
        assert_eq!(
            invoke_register_policy(&mut host, empty, BinderId(902), false, None),
            None,
            "empty policy needs MODIFY_AUDIO_ROUTING"
        );
        assert_eq!(
            invoke_register_policy(
                &mut host,
                media.clone(),
                BinderId(903),
                false,
                Some(BinderId(555))
            ),
            None,
            "a loopback mix with a projection needs a projection that can project audio"
        );
        store
            .lock()
            .unwrap()
            .grant("android.permission.MODIFY_AUDIO_ROUTING");
        let registration = invoke_register_policy(&mut host, media, BinderId(904), false, None)
            .expect("MODIFY_AUDIO_ROUTING allows the policy");
        assert!(registration.ends_with(":ap:1"), "{registration}");

        let voice = capture_test_policy_config(vec![capture_test_mix(
            3,
            48_000,
            3,
            2,
            false,
            false,
            vec![capture_test_criterion(1, 2)],
            None,
        )]);
        assert_eq!(
            invoke_register_policy(&mut host, voice.clone(), BinderId(905), false, None),
            None,
            "voice capture needs CAPTURE_VOICE_COMMUNICATION_OUTPUT"
        );
        store
            .lock()
            .unwrap()
            .grant("android.permission.CAPTURE_VOICE_COMMUNICATION_OUTPUT");
        let voice_registration =
            invoke_register_policy(&mut host, voice, BinderId(906), false, None)
                .expect("voice capture permission allows the mix");
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        let voice_policy = status["audio_policies"]
            .as_array()
            .unwrap()
            .iter()
            .find(|policy| policy["registration_id"] == voice_registration)
            .unwrap();
        assert_eq!(voice_policy["mixes"][0]["voice_allowed"], true);

        let privileged = capture_test_policy_config(vec![capture_test_mix(
            3,
            16_000,
            1,
            2,
            true,
            false,
            vec![capture_test_criterion(1, 1)],
            None,
        )]);
        assert_eq!(
            invoke_register_policy(&mut host, privileged.clone(), BinderId(908), false, None),
            None,
            "privileged capture needs CAPTURE_MEDIA_OUTPUT or CAPTURE_AUDIO_OUTPUT"
        );
        store
            .lock()
            .unwrap()
            .grant("android.permission.CAPTURE_MEDIA_OUTPUT");
        assert!(
            invoke_register_policy(&mut host, privileged, BinderId(909), false, None).is_some()
        );
        raydo_parcel::registry::pop_calling_identity();
    }

    #[test]
    fn capture_policy_rejects_bad_configs_and_inconsistent_criteria() {
        let inconsistent = capture_test_policy_config(vec![capture_test_mix(
            3,
            48_000,
            3,
            2,
            false,
            false,
            vec![capture_test_criterion(1, 1), capture_test_criterion(0x8001, 1)],
            None,
        )]);
        let mut mixes = capture::parse_policy_config(Some(&inconsistent)).unwrap();
        assert_eq!(
            capture::parse_policy_config(Some(&inconsistent))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            capture::prepare_register_mixes(&[], "reg:ap:1", &mut 0, &mut mixes),
            Err("mix contains inconsistent criteria".to_string())
        );
        let mismatched = Parcelable::ordered(
            crate::parcelable::AUDIO_POLICY_CONFIG_CLASS,
            vec![Value::Int(2), Value::Parcelable(capture_test_media_mix(1))],
        );
        assert!(capture::parse_policy_config(Some(&mismatched)).is_err());
        let malformed = Parcelable::ordered(
            crate::parcelable::AUDIO_MIX_CLASS,
            vec![Value::Int(3)],
        );
        assert!(capture::parse_policy_config(Some(&malformed)).is_err());
        assert!(capture::parse_policy_config(None).is_err());

        let (mut reg, mut host) = attached(Profile::Real);
        raydo_parcel::push_calling_identity(SYSTEM_UID, 4400);
        let config = capture_test_policy_config(vec![capture_test_media_mix(1)]);
        let second = capture_test_policy_config(vec![capture_test_media_mix(1)]);
        assert!(
            invoke_register_policy(&mut host, config.clone(), BinderId(912), false, None)
                .is_some()
        );
        assert_eq!(
            invoke_register_policy(&mut host, config, BinderId(912), false, None),
            None,
            "a callback cannot be registered twice"
        );
        assert_eq!(
            invoke_policy_mix_op(&mut host, "addMixForPolicy", second, BinderId(999)),
            -1
        );
        let audio = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        host.invoke(
            audio,
            AUDIO_SERVICE_DESCRIPTOR,
            "unregisterAudioPolicy",
            &[Value::Binder(Some(BinderId(999)))],
        )
        .unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["audio_policies"].as_array().unwrap().len(), 1);
        let events = reg.control(&mut host, MODULE_ID, "events", &json!({})).unwrap();
        let reasons: Vec<&str> = events["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|event| event["kind"] == "policy_rejected")
            .map(|event| event["data"]["reason"].as_str().unwrap_or(""))
            .collect();
        assert!(reasons.contains(&"duplicate_callback"), "{reasons:?}");
        raydo_parcel::registry::pop_calling_identity();
    }

    #[test]
    fn playback_capture_recording_accepts_only_registered_matching_mixes() {
        let (mut reg, mut host) = attached(Profile::Real);
        raydo_parcel::push_calling_identity(SYSTEM_UID, 4410);
        let registration =
            invoke_register_policy(&mut host, capture_test_policy_config(vec![capture_test_media_mix(1)]), BinderId(920), false, None)
                .expect("policy registration");
        raydo_parcel::registry::pop_calling_identity();
        let address = format!("{registration}mixp:0");

        raydo_parcel::push_calling_identity(10_300, 4411);
        let mut rep = create_record_raw_with_tags(&mut host, 8, 48_000, 2, 48_000, "addr=missingmixp:0");
        assert_eq!(rep.read_int32().unwrap(), EX_SERVICE_SPECIFIC);
        let message = rep.read_string16().unwrap().unwrap_or_default();
        assert!(message.contains("no registered audio policy mix"), "{message}");
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert_eq!(rep.read_int32().unwrap(), STATUS_BAD_VALUE);

        let mut rep = create_record_raw_with_tags(&mut host, 8, 44_100, 2, 44_100, &format!("addr={address}"));
        assert_eq!(rep.read_int32().unwrap(), EX_SERVICE_SPECIFIC);
        let message = rep.read_string16().unwrap().unwrap_or_default();
        assert!(message.contains("sample rate 44100 does not match mix rate 48000"), "{message}");
        assert_eq!(rep.read_int32().unwrap(), 0);
        assert_eq!(rep.read_int32().unwrap(), STATUS_BAD_VALUE);

        let record = create_record_with_tags(&mut host, 8, 48_000, 2, 48_000, &format!("addr={address}"));
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        let rec_json = &status["microphone"]["records"][0];
        assert_eq!(rec_json["playback_capture"], true);
        assert_eq!(rec_json["capture_address"], address);
        assert_eq!(rec_json["source"], 8);
        assert_eq!(record.sample_rate, 48_000);
        raydo_parcel::registry::pop_calling_identity();
    }

    fn capture_ring_pcm(policy: i32, mix_allow_privileged: bool) -> Vec<u8> {
        let (mut reg, mut host) = attached(Profile::Real);
        let (sample_rate, channels, channel_mask) = if mix_allow_privileged {
            (16_000, 1, 1)
        } else {
            (48_000, 2, 3)
        };
        raydo_parcel::push_calling_identity(SYSTEM_UID, 4500);
        let mix = capture_test_mix(
            3,
            sample_rate,
            channel_mask,
            2,
            mix_allow_privileged,
            false,
            vec![capture_test_criterion(1, 1)],
            None,
        );
        let registration =
            invoke_register_policy(&mut host, capture_test_policy_config(vec![mix]), BinderId(930), false, None)
                .expect("policy registration");
        raydo_parcel::registry::pop_calling_identity();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        assert_eq!(status["audio_policies"][0]["mixes"][0]["allow_privileged"], mix_allow_privileged);
        let address = format!("{registration}mixp:0");

        raydo_parcel::push_calling_identity(10_300, 4501);
        let audio = host.check_service(AUDIO_SERVICE_NAME).unwrap().unwrap();
        let set = host
            .invoke(audio, AUDIO_SERVICE_DESCRIPTOR, "setAllowedCapturePolicy", &[Value::Int(policy)])
            .unwrap();
        assert_eq!(set, vec![Value::Int(0)]);
        let track = create_track(&mut host, 4800);
        let cblk = track_cblk(&mut host, track.binder);
        let mut pcm = Vec::with_capacity(4800 * 4);
        for i in 0..4800usize {
            let s = (((i * 7919) % 20000) as i32 - 10000) as i16;
            pcm.extend_from_slice(&s.to_le_bytes());
            pcm.extend_from_slice(&s.to_le_bytes());
        }
        write_fifo(&cblk, &pcm, 4800);
        track_tx(&mut host, track.binder, TX_TRACK_START);
        let frame_count = i64::from(sample_rate);
        let record = create_record_with_tags(
            &mut host,
            8,
            sample_rate,
            channels as i32,
            frame_count,
            &format!("addr={address}"),
        );
        acquire_session(&mut host, record.session_id);
        record_tx(&mut host, record.binder, TX_RECORD_START);
        raydo_parcel::registry::pop_calling_identity();
        play_for(&mut host, 60);
        let mut pcm = vec![0u8; sample_rate as usize / 1000 * 50 * channels * 2];
        record.cblk.read_exact_at(&mut pcm, CBLK_HEADER_BYTES as u64).unwrap();
        let status = reg.control(&mut host, MODULE_ID, "status", &json!({})).unwrap();
        let expected_frames = sample_rate / 1000 * 10 * 6;
        assert_eq!(status["microphone"]["records"][0]["frames_produced"], expected_frames);
        pcm
    }

    #[test]
    fn playback_capture_routes_playback_pcm_and_honours_allow_capture_policy() {
        let all = capture_ring_pcm(crate::misc::ALLOW_CAPTURE_BY_ALL, false);
        assert!(all.iter().any(|byte| *byte != 0), "ALL capture must route PCM");
        let system = capture_ring_pcm(crate::misc::ALLOW_CAPTURE_BY_SYSTEM, false);
        assert!(
            system.iter().all(|byte| *byte == 0),
            "SYSTEM policy must silence public projection capture"
        );
        let none = capture_ring_pcm(crate::misc::ALLOW_CAPTURE_BY_NONE, false);
        assert!(
            none.iter().all(|byte| *byte == 0),
            "NONE policy must silence all capture"
        );
        let privileged_system = capture_ring_pcm(crate::misc::ALLOW_CAPTURE_BY_SYSTEM, true);
        assert!(
            privileged_system.iter().any(|byte| *byte != 0),
            "privileged mixes ignore ALLOW_CAPTURE_BY_SYSTEM"
        );
        let privileged_none = capture_ring_pcm(crate::misc::ALLOW_CAPTURE_BY_NONE, true);
        assert!(
            privileged_none.iter().all(|byte| *byte == 0),
            "ALLOW_CAPTURE_BY_NONE silences even privileged mixes"
        );
    }
}
