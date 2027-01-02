use super::*;

pub(super) const MAX_WAV_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SOURCE_SAMPLES: usize = 16 * 1024 * 1024;
const RECORD_TICK: Duration = Duration::from_millis(10);
const RECORD_MAX_CATCH_UP: Duration = Duration::from_secs(1);
const OFF_SAMPLE_RATE: u64 = 0x14;
const OFF_MINIMUM: u64 = 0x0c;
const OFF_TIMESTAMP_SEQ: u64 = 0x3c;
const OFF_TIMESTAMP: u64 = 0x40;
const OFF_BUFFER_SIZE: u64 = 0xa8;
const CBLK_FLAG_OVERRUN: u32 = 0x100;

#[derive(Debug)]
pub(super) struct RecordSource {
    pub(super) kind: &'static str,
    pub(super) path: Option<String>,
    pub(super) loop_playback: bool,
    pub(super) sample_rate: u32,
    pub(super) channels: usize,
    pub(super) frames: Vec<f32>,
}

impl RecordSource {
    pub(super) fn silence() -> Self {
        Self {
            kind: "silence",
            path: None,
            loop_playback: false,
            sample_rate: 0,
            channels: 0,
            frames: Vec::new(),
        }
    }

    pub(super) fn summary_json(&self) -> JsonValue {
        let frames = if self.channels > 0 {
            self.frames.len() / self.channels
        } else {
            0
        };
        let duration_ms = if self.sample_rate > 0 {
            frames as u64 * 1000 / u64::from(self.sample_rate)
        } else {
            0
        };
        json!({
            "source": self.kind,
            "path": self.path,
            "loop": self.loop_playback,
            "sample_rate": self.sample_rate,
            "channels": self.channels,
            "frames": frames,
            "duration_ms": duration_ms,
        })
    }

    fn source_frames(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.frames.len() / self.channels
        }
    }

    fn total_output_frames(&self, out_rate: u32) -> u64 {
        let src_frames = self.source_frames();
        if src_frames == 0 || self.sample_rate == 0 || out_rate == 0 {
            return 0;
        }
        let out = u128::from(src_frames as u64) * u128::from(out_rate);
        let frames = out / u128::from(self.sample_rate);
        u64::try_from(frames).unwrap_or(u64::MAX)
    }

    fn sample_at(&self, frame: u64, channel: usize, out_channels: usize, frac: f64, next_frame: u64) -> f32 {
        let src_ch = self.channels;
        if src_ch == 0 {
            return 0.0;
        }
        let read = |f: u64, ch: usize| -> f32 {
            let base = f as usize * src_ch;
            if base + ch >= self.frames.len() {
                0.0
            } else {
                self.frames[base + ch]
            }
        };
        let mixed = |f: u64| -> f32 {
            if out_channels == 1 {
                if src_ch == 1 {
                    read(f, 0)
                } else {
                    let mut sum = 0.0f32;
                    for ch in 0..src_ch {
                        sum += read(f, ch);
                    }
                    sum / src_ch as f32
                }
            } else if src_ch == 1 {
                read(f, 0)
            } else if channel < src_ch {
                read(f, channel)
            } else {
                0.0
            }
        };
        if frac == 0.0 {
            mixed(frame)
        } else {
            let a = mixed(frame);
            let b = mixed(next_frame);
            a + (b - a) * frac as f32
        }
    }

    pub(super) fn render_pcm(
        &self,
        out_rate: u32,
        out_channels: usize,
        pcm_type: i8,
        timeline_start: u64,
        count: usize,
    ) -> Vec<u8> {
        let frame_size = out_channels * sample_bytes(pcm_type);
        let mut out = Vec::with_capacity(count * frame_size);
        if count == 0 || out_channels == 0 {
            return out;
        }
        let src_frames = self.source_frames();
        let silence = self.kind == "silence" || src_frames == 0 || self.sample_rate == 0;
        let total = self.total_output_frames(out_rate);
        let loop_frames = if self.loop_playback {
            total.max(1)
        } else {
            total
        };
        for i in 0..count {
            let t = timeline_start.saturating_add(i as u64);
            if silence || (!self.loop_playback && t >= total) {
                for _ in 0..out_channels {
                    encode_sample(&mut out, 0.0, pcm_type);
                }
                continue;
            }
            let out_frame = if self.loop_playback { t % loop_frames } else { t };
            let src_pos = out_frame as f64 * f64::from(self.sample_rate)
                / f64::from(out_rate.max(1));
            let frame = src_pos.floor() as u64;
            let frac = src_pos - frame as f64;
            let f0 = if self.loop_playback {
                frame % src_frames as u64
            } else {
                frame.min(src_frames as u64 - 1)
            };
            let f1 = if self.loop_playback {
                (f0 + 1) % src_frames as u64
            } else {
                (f0 + 1).min(src_frames as u64 - 1)
            };
            for ch in 0..out_channels {
                let v = self.sample_at(f0, ch, out_channels, frac, f1);
                encode_sample(&mut out, v, pcm_type);
            }
        }
        out
    }
}

pub(super) fn sample_bytes(pcm_type: i8) -> usize {
    match pcm_type {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 4,
        4 | 5 => 4,
        _ => 2,
    }
}

pub(super) fn java_encoding(pcm_type: i8) -> i32 {
    match pcm_type {
        0 => 3,
        1 => 2,
        2 => 21,
        3 => 4,
        4 | 5 => 22,
        _ => 2,
    }
}

pub(super) fn encoding_name(pcm_type: i8) -> &'static str {
    match pcm_type {
        0 => "pcm_8bit",
        1 => "pcm_16bit",
        2 => "pcm_24bit_packed",
        3 => "pcm_float",
        4 | 5 => "pcm_32bit",
        _ => "unknown",
    }
}

pub(super) fn encode_sample(out: &mut Vec<u8>, value: f32, pcm_type: i8) {
    let v = if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    match pcm_type {
        0 => {
            let n = ((v * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
            out.push(n);
        }
        1 => {
            let n = (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16;
            out.extend_from_slice(&n.to_le_bytes());
        }
        2 => {
            let n = (v * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
            let bytes = n.to_le_bytes();
            out.extend_from_slice(&bytes[..3]);
        }
        3 => out.extend_from_slice(&v.to_le_bytes()),
        4 | 5 => {
            let n = (v * 2_147_483_648.0).round().clamp(-2_147_483_648.0, 2_147_483_647.0) as i32;
            out.extend_from_slice(&n.to_le_bytes());
        }
        _ => out.extend_from_slice(&0i16.to_le_bytes()),
    }
}

#[derive(Debug)]
pub(super) struct MicrophoneSource {
    pub(super) source: Arc<RecordSource>,
}

impl Default for MicrophoneSource {
    fn default() -> Self {
        Self {
            source: Arc::new(RecordSource::silence()),
        }
    }
}

impl MicrophoneSource {
    pub(super) fn set_wav(path: &str, loop_playback: bool) -> std::result::Result<Self, String> {
        if path.is_empty() {
            return Err("set_microphone: `path` must not be empty".into());
        }
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("set_microphone: cannot read {path}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("set_microphone: {path} is not a regular file"));
        }
        if meta.len() > MAX_WAV_FILE_BYTES as u64 {
            return Err(format!(
                "set_microphone: {path} is {} bytes, above the {MAX_WAV_FILE_BYTES}-byte cap",
                meta.len()
            ));
        }
        let bytes = std::fs::read(path)
            .map_err(|e| format!("set_microphone: cannot read {path}: {e}"))?;
        if bytes.len() > MAX_WAV_FILE_BYTES {
            return Err(format!(
                "set_microphone: {path} is {} bytes, above the {MAX_WAV_FILE_BYTES}-byte cap",
                bytes.len()
            ));
        }
        let mut source = parse_wav_bytes(&bytes)?;
        source.path = Some(path.to_string());
        source.loop_playback = loop_playback;
        Ok(Self {
            source: Arc::new(source),
        })
    }

    pub(super) fn set_silence() -> Self {
        Self::default()
    }
}

pub(super) fn parse_wav_bytes(bytes: &[u8]) -> std::result::Result<RecordSource, String> {
    if bytes.len() > MAX_WAV_FILE_BYTES {
        return Err(format!(
            "WAV is {} bytes, above the {MAX_WAV_FILE_BYTES}-byte cap",
            bytes.len()
        ));
    }
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let mut fmt: Option<&[u8]> = None;
    let mut data: Option<&[u8]> = None;
    let mut at = 12usize;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes([
            bytes[at + 4],
            bytes[at + 5],
            bytes[at + 6],
            bytes[at + 7],
        ]) as usize;
        let start = at + 8;
        let end = start
            .checked_add(size)
            .ok_or_else(|| "WAV chunk size overflows".to_string())?;
        if end > bytes.len() {
            return Err(format!("WAV chunk {id:?} is truncated"));
        }
        if id == b"fmt " && fmt.is_none() {
            fmt = Some(&bytes[start..end]);
        } else if id == b"data" && data.is_none() {
            data = Some(&bytes[start..end]);
        }
        at = end + (size & 1);
    }
    let fmt = fmt.ok_or_else(|| "WAV has no fmt chunk".to_string())?;
    let data = data.ok_or_else(|| "WAV has no data chunk".to_string())?;
    if fmt.len() < 16 {
        return Err("WAV fmt chunk is shorter than 16 bytes".into());
    }
    let mut tag = u16::from_le_bytes([fmt[0], fmt[1]]);
    let channels = u16::from_le_bytes([fmt[2], fmt[3]]) as usize;
    let sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
    let block_align = u16::from_le_bytes([fmt[12], fmt[13]]) as usize;
    let bits = u16::from_le_bytes([fmt[14], fmt[15]]) as usize;
    if tag == 0xfffe {
        if fmt.len() < 40 {
            return Err("WAVE_FORMAT_EXTENSIBLE fmt chunk is shorter than 40 bytes".into());
        }
        let suffix = [
            0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
        ];
        if fmt[26..40] != suffix {
            return Err("WAVE_FORMAT_EXTENSIBLE has an unknown subformat".into());
        }
        tag = u16::from_le_bytes([fmt[24], fmt[25]]);
    }
    if !(1..=8).contains(&channels) {
        return Err(format!("WAV has {channels} channels; 1..=8 are supported"));
    }
    if !(8_000..=192_000).contains(&sample_rate) {
        return Err(format!("WAV sample rate {sample_rate} is outside 8000..=192000"));
    }
    let is_float = match tag {
        1 => false,
        3 => true,
        other => return Err(format!("WAV format tag {other} is not PCM or IEEE float")),
    };
    if is_float {
        if bits != 32 {
            return Err(format!("WAV float format with {bits} bits is not supported"));
        }
    } else if !matches!(bits, 8 | 16 | 24 | 32) {
        return Err(format!("WAV PCM format with {bits} bits is not supported"));
    }
    let sample_size = bits / 8;
    let frame_size = channels * sample_size;
    if block_align != frame_size {
        return Err(format!(
            "WAV block align {block_align} does not match {frame_size} bytes per frame"
        ));
    }
    if data.len() % frame_size != 0 {
        return Err("WAV data is not a whole number of frames".into());
    }
    let sample_count = data.len() / sample_size;
    if sample_count > MAX_SOURCE_SAMPLES {
        return Err(format!(
            "WAV has {sample_count} samples, above the {MAX_SOURCE_SAMPLES}-sample cap"
        ));
    }
    let mut frames = Vec::with_capacity(sample_count);
    for sample in data.chunks_exact(sample_size) {
        let value = match (is_float, bits) {
            (true, 32) => {
                let v = f32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]);
                if v.is_finite() { v } else { 0.0 }
            }
            (false, 8) => (f32::from(sample[0]) - 128.0) / 128.0,
            (false, 16) => f32::from(i16::from_le_bytes([sample[0], sample[1]])) / 32768.0,
            (false, 24) => {
                let raw = i32::from(sample[0])
                    | (i32::from(sample[1]) << 8)
                    | (i32::from(sample[2]) << 16);
                let signed = if raw & 0x80_0000 != 0 { raw | !0xff_ffff } else { raw };
                signed as f32 / 8_388_608.0
            }
            (false, 32) => {
                let raw = i32::from_le_bytes([sample[0], sample[1], sample[2], sample[3]]);
                raw as f32 / 2_147_483_648.0
            }
            _ => 0.0,
        };
        frames.push(value);
    }
    Ok(RecordSource {
        kind: "wav",
        path: None,
        loop_playback: false,
        sample_rate,
        channels,
        frames,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecordState {
    Stopped,
    Recording,
    Released,
}

impl RecordState {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Recording => "recording",
            Self::Released => "released",
        }
    }
}

#[derive(Debug)]
pub(super) struct AudioRecordRecord {
    pub(super) id: u32,
    pub(super) port_id: i32,
    pub(super) session_id: i32,
    /// Its client called `acquireAudioSessionId`.
    pub(super) holds_session: bool,
    pub(super) owner_pid: i32,
    pub(super) uid: i32,
    pub(super) source: i32,
    pub(super) sample_rate: i32,
    pub(super) channels: usize,
    pub(super) channel_mask: i32,
    pub(super) pcm_type: i8,
    pub(super) bits_per_sample: usize,
    pub(super) is_float: bool,
    pub(super) frame_size: usize,
    pub(super) frame_count: usize,
    pub(super) notification_frame_count: usize,
    pub(super) flags: i32,
    pub(super) cblk_file: Option<File>,
    pub(super) state: RecordState,
    pub(super) last_tick: Option<Instant>,
    pub(super) credit: f64,
    pub(super) timeline: u64,
    pub(super) front_seen: u32,
    pub(super) server_pos: u32,
    pub(super) frames_produced: u64,
    pub(super) frames_read: u64,
    pub(super) overruns: u64,
    pub(super) timestamp_seq: u32,
    pub(super) capture_address: Option<String>,
    pub(super) capture_pcm: VecDeque<u8>,
    pub(super) capture_dropped_bytes: u64,
    pub(super) capture_phases: BTreeMap<u32, f64>,
}

impl AudioRecordRecord {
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

    pub(super) fn init_cblk(&self) {
        self.write_cblk_u32(OFF_SAMPLE_RATE, self.sample_rate as u32);
        self.write_cblk_u32(OFF_MINIMUM, self.notification_frame_count as u32);
        self.write_cblk_u32(OFF_BUFFER_SIZE, self.frame_count as u32);
        self.write_cblk_u32(CBLK_OFF_START_THRESHOLD, self.frame_count as u32);
    }

    pub(super) fn is_recording(&self) -> bool {
        self.state == RecordState::Recording
    }

    pub(super) fn next_tick(&self) -> Option<Instant> {
        let last = self.last_tick.filter(|_| self.state == RecordState::Recording)?;
        Some(last + RECORD_TICK)
    }

    pub(super) fn live_fds(&self) -> usize {
        usize::from(self.cblk_file.is_some())
    }

    fn ring_frames(&self) -> usize {
        self.frame_count.next_power_of_two().max(1)
    }

    fn wake_client(&self) {
        if let Some(file) = self.cblk_file.as_ref() {
            let _ = raydo_shm::set_bit_and_wake(file, CBLK_OFF_FUTEX, 1, i32::MAX as u32);
        }
    }

    fn filled_frames(&self) -> usize {
        let front = self.read_cblk_u32(CBLK_OFF_FRONT) as i32;
        let rear = self.read_cblk_u32(CBLK_OFF_REAR) as i32;
        let filled = rear.wrapping_sub(front);
        if (0..=self.frame_count as i32).contains(&filled) {
            filled as usize
        } else {
            0
        }
    }

    pub(super) fn sync_read(&mut self) {
        let front = self.read_cblk_u32(CBLK_OFF_FRONT);
        if front == self.front_seen {
            return;
        }
        let delta = front.wrapping_sub(self.front_seen) as i32;
        if delta > 0 {
            self.frames_read = self.frames_read.saturating_add(delta as u64);
        }
        self.front_seen = front;
    }

    pub(super) fn start(&mut self, now: Instant) {
        let rear = self.read_cblk_u32(CBLK_OFF_REAR);
        self.write_cblk_u32(CBLK_OFF_FRONT, rear);
        self.front_seen = rear;
        self.timeline = 0;
        self.frames_produced = 0;
        self.frames_read = 0;
        self.overruns = 0;
        self.credit = 0.0;
        self.capture_pcm.clear();
        self.capture_dropped_bytes = 0;
        self.capture_phases.clear();
        self.last_tick = Some(now);
        self.state = RecordState::Recording;
        self.wake_client();
    }

    pub(super) fn stop(&mut self, source: &RecordSource, now: Instant) {
        self.pump(source, now);
        self.sync_read();
        self.state = RecordState::Stopped;
        self.last_tick = None;
        self.credit = 0.0;
    }

    pub(super) fn clear_stats(&mut self) {
        self.frames_produced = 0;
        self.frames_read = 0;
        self.overruns = 0;
        self.capture_pcm.clear();
        self.capture_dropped_bytes = 0;
        self.capture_phases.clear();
        self.front_seen = self.read_cblk_u32(CBLK_OFF_FRONT);
    }

    pub(super) fn release_resources(&mut self) {
        if let Some(file) = self.cblk_file.as_ref() {
            let flags = self.read_cblk_u32(CBLK_OFF_FLAGS);
            let _ = file.write_all_at(&(flags | CBLK_FLAG_INVALID).to_le_bytes(), CBLK_OFF_FLAGS);
            let _ = raydo_shm::set_bit_and_wake(file, CBLK_OFF_FUTEX, 1, i32::MAX as u32);
        }
        self.cblk_file = None;
        self.state = RecordState::Released;
        self.last_tick = None;
        self.credit = 0.0;
        self.capture_pcm.clear();
        self.capture_phases.clear();
    }

    pub(super) fn pump(&mut self, source: &RecordSource, now: Instant) {
        if self.state != RecordState::Recording {
            return;
        }
        self.sync_read();
        let Some(last) = self.last_tick else {
            self.last_tick = Some(now);
            return;
        };
        if now <= last {
            return;
        }
        self.last_tick = Some(now);
        let elapsed = now.duration_since(last).min(RECORD_MAX_CATCH_UP).as_secs_f64();
        let rate = f64::from(self.sample_rate.max(1));
        self.credit = (self.credit + rate * elapsed).min(rate * RECORD_MAX_CATCH_UP.as_secs_f64());
        let due = (self.credit + 1e-6) as u64;
        if due == 0 {
            return;
        }
        self.credit -= due as f64;
        let filled = self.filled_frames();
        let available = self.frame_count.saturating_sub(filled);
        let take = usize::try_from(due).unwrap_or(usize::MAX).min(available);
        let mut written = 0usize;
        if take > 0 {
            let pcm = if self.capture_address.is_some() {
                let frame_bytes = self.frame_size.max(1);
                let available = (self.capture_pcm.len() / frame_bytes).min(take) * frame_bytes;
                let mut pcm: Vec<u8> = self.capture_pcm.drain(..available).collect();
                let silence_byte = if self.pcm_type == 0 { 0x80 } else { 0x00 };
                pcm.resize(take * frame_bytes, silence_byte);
                pcm
            } else {
                source.render_pcm(
                    self.sample_rate.max(1) as u32,
                    self.channels,
                    self.pcm_type,
                    self.timeline,
                    take,
                )
            };
            if let Some(file) = self.cblk_file.as_ref() {
                let rear = self.read_cblk_u32(CBLK_OFF_REAR);
                let ring = self.ring_frames();
                let at = rear as usize & (ring - 1);
                let first_frames = take.min(ring - at);
                let first_bytes = first_frames * self.frame_size;
                let (head, tail) = pcm.split_at(first_bytes);
                let ok = file
                    .write_all_at(head, (CBLK_HEADER_BYTES + at * self.frame_size) as u64)
                    .is_ok()
                    && (tail.is_empty()
                        || file.write_all_at(tail, CBLK_HEADER_BYTES as u64).is_ok());
                if ok {
                    written = take;
                    self.frames_produced = self.frames_produced.saturating_add(take as u64);
                    let new_rear = rear.wrapping_add(take as u32);
                    self.server_pos = self.server_pos.wrapping_add(take as u32);
                    self.write_cblk_u32(CBLK_OFF_SERVER, self.server_pos);
                    self.write_cblk_u32(CBLK_OFF_REAR, new_rear);
                }
            }
        }
        let dropped = (due as usize).saturating_sub(written);
        if dropped > 0 {
            self.overruns = self.overruns.saturating_add(dropped as u64);
            if let Some(file) = self.cblk_file.as_ref() {
                let _ = raydo_shm::set_bit_and_wake(file, CBLK_OFF_FLAGS, CBLK_FLAG_OVERRUN, 0);
            }
        }
        self.timeline = self.timeline.saturating_add(due);
        if written > 0 {
            self.publish_timestamp(now);
            self.wake_client();
        }
    }

    fn publish_timestamp(&mut self, now: Instant) {
        let monotonic = super::sink::clock_ns(rustix::time::ClockId::Monotonic);
        let boot_offset = super::sink::clock_ns(rustix::time::ClockId::Boottime) - monotonic;
        let real_now = super::sink::sink_now();
        let time_ns = monotonic - real_now.saturating_duration_since(now).as_nanos() as i64;
        let pos = i64::from(self.server_pos);
        let words = [
            0, pos, 0, pos, 0, -1, time_ns, -1, time_ns, -1, 0, boot_offset, 0,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|w: &i64| w.to_le_bytes()).collect();
        self.write_cblk_u32(OFF_TIMESTAMP_SEQ, self.timestamp_seq.wrapping_add(1));
        if let Some(file) = self.cblk_file.as_ref() {
            let _ = file.write_all_at(&bytes, OFF_TIMESTAMP);
        }
        self.timestamp_seq = self.timestamp_seq.wrapping_add(2);
        self.write_cblk_u32(OFF_TIMESTAMP_SEQ, self.timestamp_seq);
    }

    pub(super) fn to_json(&self) -> JsonValue {
        json!({
            "id": self.id,
            "port_id": self.port_id,
            "session_id": self.session_id,
            "owner_pid": self.owner_pid,
            "uid": self.uid,
            "source": self.source,
            "sample_rate": self.sample_rate,
            "channels": self.channels,
            "channel_mask": self.channel_mask,
            "bits_per_sample": self.bits_per_sample,
            "encoding": encoding_name(self.pcm_type),
            "sample_format": if self.is_float { "float" } else { "pcm" },
            "flags": self.flags,
            "frame_size": self.frame_size,
            "frame_count": self.frame_count,
            "notification_frame_count": self.notification_frame_count,
            "state": self.state.as_str(),
            "recording": self.state == RecordState::Recording,
            "frames_read": self.frames_read,
            "frames_produced": self.frames_produced,
            "overruns": self.overruns,
            "playback_capture": self.capture_address.is_some(),
            "capture_address": self.capture_address,
            "capture_dropped_bytes": self.capture_dropped_bytes,
            "live_fds": self.live_fds(),
        })
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct RetiredRecordTotals {
    pub(super) records: usize,
    pub(super) frames_read: u64,
    pub(super) frames_produced: u64,
    pub(super) overruns: u64,
}

impl RetiredRecordTotals {
    pub(super) fn absorb(&mut self, rec: &AudioRecordRecord) {
        self.records = self.records.saturating_add(1);
        self.frames_read = self.frames_read.saturating_add(rec.frames_read);
        self.frames_produced = self.frames_produced.saturating_add(rec.frames_produced);
        self.overruns = self.overruns.saturating_add(rec.overruns);
    }
}

pub(super) fn min_record_frame_count(sample_rate: i32) -> (usize, usize) {
    let rate = u64::try_from(sample_rate.max(1)).unwrap_or(1);
    let max_notification = (OUTPUT_FRAMES as u64 * rate)
        .div_ceil(DEFAULT_SAMPLE_RATE as u64)
        .max(1);
    let min_frames_by_ms = (rate * 30).div_ceil(1000).max(1);
    let min_notifications_by_ms = min_frames_by_ms.div_ceil(max_notification).max(1);
    let min_frame_count = max_notification.saturating_mul(min_notifications_by_ms.max(3));
    let max_notification = usize::try_from(max_notification).unwrap_or(usize::MAX);
    let min_frame_count = usize::try_from(min_frame_count).unwrap_or(usize::MAX);
    (min_frame_count, max_notification)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_bytes(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let block_align = channels * (bits / 8);
        let byte_rate = rate * u32::from(block_align);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36u32 + data.len() as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        out
    }

    fn sine_wav(rate: u32, channels: u16, bits: u16, frames: usize, hz: f64) -> Vec<u8> {
        let mut data = Vec::new();
        for i in 0..frames {
            let v = (2.0 * std::f64::consts::PI * hz * i as f64 / f64::from(rate)).sin();
            for _ in 0..channels {
                match bits {
                    16 => data.extend_from_slice(&((v * 20000.0) as i16).to_le_bytes()),
                    8 => data.push(((v * 100.0) as i32 + 128) as u8),
                    _ => data.extend_from_slice(&((v * 20000.0) as i16).to_le_bytes()),
                }
            }
        }
        wav_bytes(1, channels, rate, bits, &data)
    }

    #[test]
    fn wav_parser_reads_pcm_and_float_and_rejects_bad_files() {
        let src = parse_wav_bytes(&sine_wav(44_100, 1, 16, 441, 440.0)).unwrap();
        assert_eq!(src.kind, "wav");
        assert_eq!(src.sample_rate, 44_100);
        assert_eq!(src.channels, 1);
        assert_eq!(src.frames.len(), 441);
        assert!(src.frames.iter().any(|v| v.abs() > 0.3));
        let f32_bytes: Vec<u8> = [0.5f32, -0.5f32].iter().flat_map(|v| v.to_le_bytes()).collect();
        let src = parse_wav_bytes(&wav_bytes(3, 1, 48_000, 32, &f32_bytes)).unwrap();
        assert_eq!(src.frames, vec![0.5, -0.5]);
        let pcm8 = parse_wav_bytes(&wav_bytes(1, 1, 8_000, 8, &[128, 255, 0])).unwrap();
        assert_eq!(pcm8.frames.len(), 3);
        assert!((pcm8.frames[1] - 0.9921875).abs() < 1e-6);
        assert!(parse_wav_bytes(b"nope").is_err());
        assert!(parse_wav_bytes(&wav_bytes(2, 1, 44_100, 16, &[0, 0])).is_err());
        assert!(parse_wav_bytes(&wav_bytes(1, 1, 44_100, 16, &[0])).is_err());
        assert!(parse_wav_bytes(&wav_bytes(1, 9, 44_100, 16, &[0; 18])).is_err());
    }

    #[test]
    fn source_converts_rate_channels_and_loops() {
        let mut src = parse_wav_bytes(&sine_wav(48_000, 1, 16, 480, 440.0)).unwrap();
        let once = src.render_pcm(24_000, 2, 1, 0, 300);
        assert_eq!(once.len(), 300 * 4);
        assert!(once.iter().any(|b| *b != 0));
        let after = src.render_pcm(24_000, 2, 1, 300, 10);
        assert_eq!(after, vec![0u8; 40]);
        src.loop_playback = true;
        let looped = src.render_pcm(24_000, 1, 1, 300, 10);
        assert!(looped.iter().any(|b| *b != 0));
        let stereo = parse_wav_bytes(&sine_wav(48_000, 2, 16, 48, 440.0)).unwrap();
        let mono = stereo.render_pcm(48_000, 1, 3, 0, 48);
        assert_eq!(mono.len(), 48 * 4);
        let right = stereo.render_pcm(48_000, 4, 1, 0, 1);
        assert_eq!(right.len(), 4 * 2);
    }

    #[test]
    fn record_tick_formula_matches_record_thread() {
        assert_eq!(min_record_frame_count(16_000), (960, 320));
        assert_eq!(min_record_frame_count(48_000), (2880, 960));
        assert_eq!(min_record_frame_count(44_100).0, 3 * ((960 * 44_100 + 47_999) / 48_000));
    }

    #[test]
    fn record_ring_writes_at_rate_and_counts_read_and_overrun() {
        let pcm = sine_wav(16_000, 1, 16, 3200, 440.0);
        let src = Arc::new(parse_wav_bytes(&pcm).unwrap());
        let fd = ParcelFd::memfd_sealed_sized("record-test", (CBLK_HEADER_BYTES + 2048 * 2) as u64).unwrap();
        let file = File::from(fd.into_owned());
        let probe = file.try_clone().unwrap();
        let mut rec = AudioRecordRecord {
            id: 1,
            port_id: 1,
            session_id: 1,
            holds_session: true,
            owner_pid: 1,
            uid: 10_000,
            source: 1,
            sample_rate: 16_000,
            channels: 1,
            channel_mask: 0x10,
            pcm_type: 1,
            bits_per_sample: 16,
            is_float: false,
            frame_size: 2,
            frame_count: 960,
            notification_frame_count: 320,
            flags: 0,
            cblk_file: Some(file.try_clone().unwrap()),
            state: RecordState::Stopped,
            last_tick: None,
            credit: 0.0,
            timeline: 0,
            front_seen: 0,
            server_pos: 0,
            frames_produced: 0,
            frames_read: 0,
            overruns: 0,
            timestamp_seq: 0,
            capture_address: None,
            capture_pcm: VecDeque::new(),
            capture_dropped_bytes: 0,
            capture_phases: BTreeMap::new(),
        };
        rec.init_cblk();
        let t0 = Instant::now();
        rec.start(t0);
        rec.pump(&src, t0 + Duration::from_millis(10));
        assert_eq!(rec.frames_produced, 160);
        let rear = rec.read_cblk_u32(CBLK_OFF_REAR);
        assert_eq!(rear, 160);
        rec.write_cblk_u32(CBLK_OFF_FRONT, 160);
        rec.sync_read();
        assert_eq!(rec.frames_read, 160);
        for n in 1..=120u64 {
            rec.pump(&src, t0 + Duration::from_millis(10 + n * 10));
        }
        assert!(rec.overruns > 0, "ring of 960 frames must overrun");
        assert_eq!(rec.frames_produced, 160 + 960);
        rec.stop(&src, t0 + Duration::from_secs(3));
        assert_eq!(rec.state, RecordState::Stopped);
        rec.release_resources();
        assert_eq!(rec.live_fds(), 0);
        let mut flags = [0u8; 4];
        probe.read_exact_at(&mut flags, CBLK_OFF_FLAGS).unwrap();
        assert_ne!(u32::from_le_bytes(flags) & CBLK_FLAG_INVALID, 0);
    }
}
