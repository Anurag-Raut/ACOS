//! The real-time clock of the null audio sink.
//!
//! The sink takes frames at the rate of the track, as the mixer thread of
//! AudioFlinger does. It follows the server side of AOSP 14's
//! `AudioTrackShared.cpp` and `PlaybackThread::prepareTracks_l`. There is no
//! thread: [`TICK`] is a deadline of the peer loop, and it exists only while a
//! track is on the active list.

use super::*;

const OFF_SAMPLE_RATE: u64 = 0x14;
const OFF_RATE_SEQ: u64 = 0x1c;
const OFF_RATE_SPEED: u64 = 0x20;
const OFF_TIMESTAMP_SEQ: u64 = 0x3c;
const OFF_TIMESTAMP: u64 = 0x40;
const OFF_BUFFER_SIZE: u64 = 0xa8;
const OFF_FLUSH: u64 = 0xc0;
const OFF_STOP: u64 = 0xc4;
const OFF_UNDERRUN_FRAMES: u64 = 0xc8;
const OFF_UNDERRUN_COUNT: u64 = 0xcc;
const OFF_MINIMUM: u64 = 0x0c;
const OFF_STATIC_ACK: u64 = 0xb8;
const OFF_STATIC_STATE_SEQ: u64 = 0xbc;
const OFF_STATIC_STATE: u64 = 0xc0;

const FLAG_UNDERRUN: u32 = 0x01;
const FLAG_DISABLED: u32 = 0x08;
const FLAG_LOOP_CYCLE: u32 = 0x20;
const FLAG_LOOP_FINAL: u32 = 0x40;
const FLAG_BUFFER_END: u32 = 0x80;

/// The time between two reads of a playing track.
pub(super) const TICK: Duration = Duration::from_millis(10);
/// A frame is presented this long after the mixer took it (`afLatencyMs`).
const OUTPUT_LATENCY: Duration = Duration::from_millis(OUTPUT_LATENCY_MS as u64);
/// AudioFlinger disables a track after about this long without data.
const STARVED_LIMIT: Duration = Duration::from_secs(1);
/// The longest stall of the Session Controller that playback makes up for.
const MAX_CATCH_UP: Duration = Duration::from_secs(1);
const MAX_RATE: f64 = 48_000.0 * 256.0;

/// The server's copy of `StaticAudioTrackState`.
#[derive(Debug, Clone, Copy, Default)]
struct StaticState {
    loop_start: u32,
    loop_end: u32,
    loop_count: i32,
    loop_seq: u32,
    position: u32,
    position_seq: u32,
}

impl StaticState {
    /// Apply the loop or the position that the client pushed. `None` means that
    /// the client pushed an invalid state.
    fn update(self, new: Self, frame_count: u32) -> Option<Self> {
        let apply_loop = |mut s: Self| {
            if s.loop_seq != new.loop_seq {
                if new.loop_count != 0 {
                    let long_enough = new.loop_end.checked_sub(new.loop_start)? >= 16;
                    if new.loop_count < -1 || new.loop_end > frame_count || !long_enough {
                        return None;
                    }
                    if s.position >= new.loop_end {
                        s.position = new.loop_start;
                    }
                }
                s = Self { position: s.position, position_seq: s.position_seq, ..new };
            }
            Some(s)
        };
        let apply_position = |mut s: Self| {
            if s.position_seq != new.position_seq {
                if new.position > frame_count {
                    return None;
                }
                if s.loop_count != 0 && new.position >= s.loop_end {
                    s.loop_count = 0;
                }
                s.position = new.position;
                s.position_seq = new.position_seq;
            }
            Some(s)
        };
        if (new.loop_seq.wrapping_sub(new.position_seq) as i32) < 0 {
            apply_position(apply_loop(self)?)
        } else {
            apply_loop(apply_position(self)?)
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct SinkClock {
    /// On AudioFlinger's active list: only such a track needs a deadline.
    pub(super) active: bool,
    /// A stream does not start before its buffer reaches the start threshold.
    filling: bool,
    last_tick: Option<Instant>,
    starved_since: Option<Instant>,
    /// Frames that are due but not yet taken.
    credit: f64,
    /// Frames taken since the track was created (`mServer` is its low half).
    pub(super) released: u64,
    flushed: i64,
    flush_seen: i32,
    stop_seen: i32,
    underrunning: bool,
    underrun_count: u32,
    static_state: StaticState,
    static_seen: u32,
    static_pushes: u32,
    timestamp_seq: u32,
    /// When frames were taken, for the timestamp of the presented frame.
    history: VecDeque<(Instant, u64)>,
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_CLOCK: std::cell::Cell<Instant> = std::cell::Cell::new(Instant::now());
}

/// The monotonic clock of the sink. In a test it moves only when the test says so.
pub(super) fn sink_now() -> Instant {
    #[cfg(test)]
    return TEST_CLOCK.with(std::cell::Cell::get);
    #[cfg(not(test))]
    Instant::now()
}

pub(super) fn clock_ns(id: rustix::time::ClockId) -> i64 {
    let t = rustix::time::clock_gettime(id);
    t.tv_sec * 1_000_000_000 + t.tv_nsec
}

impl AudioTrackRecord {
    /// Set the fields of a new control block that AudioFlinger initializes.
    pub(super) fn init_cblk(&self) {
        self.write_cblk_u32(OFF_SAMPLE_RATE, self.sample_rate as u32);
        self.write_cblk_u32(OFF_BUFFER_SIZE, self.frame_count as u32);
        self.write_cblk_u32(CBLK_OFF_START_THRESHOLD, self.frame_count as u32);
    }

    pub(super) fn is_active(&self) -> bool {
        self.clock.active
    }

    pub(super) fn next_tick(&self) -> Option<Instant> {
        let last = self.clock.last_tick.filter(|_| self.clock.active)?;
        Some(last + TICK)
    }

    fn set_flag(&self, flag: u32) {
        if let Some(file) = self.cblk_file.as_ref() {
            let _ = raydo_shm::set_bit_and_wake(file, CBLK_OFF_FLAGS, flag, 0);
        }
    }

    fn wake_client(&self) {
        if let Some(file) = self.cblk_file.as_ref() {
            let _ = raydo_shm::set_bit_and_wake(file, CBLK_OFF_FUTEX, 1, i32::MAX as u32);
        }
    }

    pub(super) fn start(&mut self, now: Instant) {
        if self.mode == TrackMode::Stream {
            self.clock.stop_seen = self.read_cblk_u32(OFF_STOP) as i32;
        }
        if !self.clock.active {
            self.apply_flush();
            self.poll_static_state();
            self.clock.active = true;
            self.clock.filling = self.mode == TrackMode::Stream && !self.is_filled();
            self.clock.last_tick = Some(now);
            self.clock.starved_since = None;
            self.clock.credit = 0.0;
            if self.clock.released > 0 {
                let presented = now.checked_sub(OUTPUT_LATENCY).unwrap_or(now);
                self.clock.history.push_back((presented, self.clock.released));
            }
        }
        self.state = TrackState::Playing;
    }

    /// A playing stream plays what is in its buffer and then stops. All other
    /// tracks stop at once, and a static track does not play its rest.
    pub(super) fn stop(&mut self, capture: &mut PcmCapture, now: Instant) {
        self.pump(capture, now);
        if self.state == TrackState::Released || self.state == TrackState::Stopped {
            return;
        }
        if self.clock.active && self.mode == TrackMode::Stream {
            self.state = TrackState::Stopping;
            self.clock.filling = false;
        } else {
            self.state = TrackState::Stopped;
            self.deactivate(now);
        }
    }

    pub(super) fn pause(&mut self, capture: &mut PcmCapture, now: Instant) {
        self.pump(capture, now);
        if self.state == TrackState::Playing {
            self.state = TrackState::Paused;
            self.deactivate(now);
        }
    }

    /// Discard the frames that the client flushed. They were never played, so
    /// they are in no level and no capture.
    pub(super) fn flush(&mut self, now: Instant) {
        if self.mode == TrackMode::Stream && self.state != TrackState::Playing {
            self.apply_flush();
            self.state = TrackState::Stopped;
            self.deactivate(now);
        }
    }

    pub(super) fn deactivate(&mut self, now: Instant) {
        self.clock.active = false;
        self.clock.underrunning = false;
        self.clock.history.clear();
        if self.clock.released > 0 {
            self.publish_timestamp(now, Some((now, self.clock.released)));
        }
    }

    fn ring_frames(&self) -> usize {
        self.frame_count.next_power_of_two()
    }

    /// `ServerProxy::flushBufferIfNeeded`: move `front` to the flush position.
    fn apply_flush(&mut self) {
        let flush = self.read_cblk_u32(OFF_FLUSH) as i32;
        if self.mode == TrackMode::Static || flush == self.clock.flush_seen {
            return;
        }
        let front = self.read_cblk_u32(CBLK_OFF_FRONT) as i32;
        let rear = self.read_cblk_u32(CBLK_OFF_REAR) as i32;
        let overflow = (self.ring_frames() as i32) << 1;
        let mask = overflow - 1;
        let mut new_front = (front & !mask) | (flush & mask);
        let mut filled = rear.wrapping_sub(new_front);
        if filled >= overflow {
            new_front = new_front.wrapping_add(overflow);
            filled -= overflow;
        }
        if !(0..=self.frame_count as i32).contains(&filled) {
            new_front = rear;
        }
        self.clock.flush_seen = flush;
        self.clock.flushed += i64::from(new_front.wrapping_sub(front) & mask);
        self.write_cblk_u32(CBLK_OFF_FRONT, new_front as u32);
        self.wake_client();
    }

    /// The frames that the client wrote and the sink did not take, up to the
    /// position of a pending stop (`AudioTrackServerProxy::getRear`).
    fn stream_ready(&mut self) -> usize {
        self.apply_flush();
        let front = self.read_cblk_u32(CBLK_OFF_FRONT) as i32;
        let mut rear = self.read_cblk_u32(CBLK_OFF_REAR) as i32;
        let stop = self.read_cblk_u32(OFF_STOP) as i32;
        let valid = 0..=self.frame_count as i32;
        if stop != self.clock.stop_seen {
            let overflow = (self.ring_frames() as i32) << 1;
            let mask = overflow - 1;
            let mut stop_rear = (rear & !mask) | (stop & mask);
            if stop_rear.wrapping_sub(front) >= overflow {
                stop_rear = stop_rear.wrapping_sub(overflow);
            }
            if valid.contains(&stop_rear.wrapping_sub(front)) {
                rear = stop_rear;
            }
        }
        let filled = rear.wrapping_sub(front);
        if valid.contains(&filled) { filled as usize } else { 0 }
    }

    /// `Track::isReady`: the stream holds as many frames as its client wants
    /// before the start.
    fn is_filled(&mut self) -> bool {
        let size = self.read_cblk_u32(OFF_BUFFER_SIZE) as usize;
        let threshold = self.read_cblk_u32(CBLK_OFF_START_THRESHOLD) as usize;
        self.stream_ready() >= size.min(threshold).clamp(1, self.frame_count.max(1))
    }

    /// Frames each second: the client's sample rate and playback speed.
    fn frame_rate(&self) -> f64 {
        let rate = match self.read_cblk_u32(OFF_SAMPLE_RATE) {
            0 => f64::from(self.sample_rate),
            rate => f64::from(rate),
        };
        let speed = f32::from_bits(self.read_cblk_u32(OFF_RATE_SPEED));
        let pushed = self.read_cblk_u32(OFF_RATE_SEQ) != 0;
        let speed = if pushed && (0.01..=20.0).contains(&speed) { f64::from(speed) } else { 1.0 };
        (rate * speed).min(MAX_RATE)
    }

    /// Take the frames that are due at `now`. Frames are never dropped or made
    /// up: when the client is late, the position waits (an underrun).
    pub(super) fn pump(&mut self, capture: &mut PcmCapture, now: Instant) {
        let Some(last) = self.clock.last_tick.filter(|_| self.clock.active) else {
            return;
        };
        if self.cblk_file.is_none() || now <= last {
            return;
        }
        self.clock.last_tick = Some(now);
        self.poll_static_state();
        let is_stream = self.mode == TrackMode::Stream;
        let ready = if is_stream { self.stream_ready() } else { usize::MAX };
        if self.clock.filling {
            if self.is_filled() {
                self.clock.filling = false;
                self.clock.starved_since = None;
            } else {
                self.starve(now);
            }
            return;
        }
        let rate = self.frame_rate();
        let elapsed = now.duration_since(last).min(MAX_CATCH_UP).as_secs_f64();
        self.clock.credit = (self.clock.credit + rate * elapsed).min(rate * MAX_CATCH_UP.as_secs_f64());
        let due = (self.clock.credit + 1e-6) as usize;
        let taken = if is_stream {
            self.take_stream(capture, due.min(ready))
        } else {
            self.take_static(capture, due)
        };
        self.clock.credit -= taken as f64;
        if taken > 0 {
            self.clock.released += taken as u64;
            self.write_cblk_u32(CBLK_OFF_SERVER, self.clock.released as u32);
            self.head_advanced = true;
            self.clock.starved_since = None;
            self.clock.history.push_back((now, self.clock.released));
        }
        self.publish_presented(now);
        if taken == due {
            self.clock.underrunning = false;
            return;
        }
        if !is_stream {
            self.set_flag(FLAG_UNDERRUN);
            self.deactivate(now);
        } else if self.state == TrackState::Stopping {
            if self.stream_ready() == 0 {
                self.state = TrackState::Stopped;
                self.deactivate(now);
            }
        } else if (ready as f64) < rate * TICK.as_secs_f64() {
            self.tally_underrun((due - taken) as u32);
            self.clock.credit = 0.0;
            if taken == 0 {
                self.starve(now);
            }
        }
    }

    /// Count the time without data. After [`STARVED_LIMIT`] the track leaves
    /// the active list, and its client starts it again with the next write.
    fn starve(&mut self, now: Instant) {
        let since = *self.clock.starved_since.get_or_insert(now);
        if now.duration_since(since) >= STARVED_LIMIT {
            self.deactivate(now);
            self.set_flag(FLAG_DISABLED);
            self.wake_client();
        }
    }

    fn tally_underrun(&mut self, frames: u32) {
        let total = self.read_cblk_u32(OFF_UNDERRUN_FRAMES).wrapping_add(frames);
        self.write_cblk_u32(OFF_UNDERRUN_FRAMES, total);
        if !self.clock.underrunning {
            self.clock.underrunning = true;
            self.clock.underrun_count += 1;
            self.underruns = self.underruns.saturating_add(1);
            self.write_cblk_u32(OFF_UNDERRUN_COUNT, self.clock.underrun_count);
        }
        self.set_flag(FLAG_UNDERRUN);
    }

    /// Read `frames` frames from the ring and wake a waiting client when half
    /// of the buffer is free (`ServerProxy::releaseBuffer`).
    fn take_stream(&mut self, capture: &mut PcmCapture, frames: usize) -> usize {
        let Some(file) = self.cblk_file.as_ref().filter(|_| frames > 0) else {
            return 0;
        };
        let front = self.read_cblk_u32(CBLK_OFF_FRONT);
        let ring = self.ring_frames();
        let at = front as usize & (ring - 1);
        let first = frames.min(ring - at) * self.frame_size;
        let mut bytes = vec![0u8; frames * self.frame_size];
        let (head, tail) = bytes.split_at_mut(first);
        let offset = (CBLK_HEADER_BYTES + at * self.frame_size) as u64;
        if file.read_exact_at(head, offset).is_err()
            || file.read_exact_at(tail, CBLK_HEADER_BYTES as u64).is_err()
        {
            self.read_errors = self.read_errors.saturating_add(1);
            return 0;
        }
        self.ingest_pcm_bytes(capture, &bytes);
        let front = front.wrapping_add(frames as u32);
        self.write_cblk_u32(CBLK_OFF_FRONT, front);
        let filled = self.read_cblk_u32(CBLK_OFF_REAR).wrapping_sub(front) as usize;
        let half = (self.frame_count / 2).max(1);
        let minimum = match self.read_cblk_u32(OFF_MINIMUM) as usize {
            0 => half,
            minimum => minimum.min(half),
        };
        if self.frame_count.saturating_sub(filled) >= minimum {
            self.wake_client();
        }
        frames
    }

    /// Play up to `due` frames of a static buffer through its loops
    /// (`StaticAudioTrackServerProxy::obtainBuffer` and `releaseBuffer`).
    fn take_static(&mut self, capture: &mut PcmCapture, due: usize) -> usize {
        let Some((file, base)) =
            self.static_file.as_ref().and_then(|(f, at, _)| Some((f.try_clone().ok()?, *at)))
        else {
            return 0;
        };
        let mut taken = 0;
        let mut flags = 0;
        while taken < due {
            let state = &mut self.clock.static_state;
            let end = if state.loop_count != 0 { state.loop_end } else { self.frame_count as u32 };
            let step = (due - taken).min(end.saturating_sub(state.position) as usize);
            if step == 0 {
                break;
            }
            let mut bytes = vec![0u8; step * self.frame_size];
            let offset = base + u64::from(state.position) * self.frame_size as u64;
            state.position += step as u32;
            if state.loop_count != 0 && state.position == state.loop_end {
                state.position = state.loop_start;
                state.loop_count -= i32::from(state.loop_count > 0);
                flags |= if state.loop_count == 0 { FLAG_LOOP_FINAL } else { FLAG_LOOP_CYCLE };
            }
            if state.position == self.frame_count as u32 {
                flags |= FLAG_BUFFER_END;
            }
            taken += step;
            match file.read_exact_at(&mut bytes, offset) {
                Ok(()) => self.ingest_pcm_bytes(capture, &bytes),
                Err(_) => self.read_errors = self.read_errors.saturating_add(1),
            }
        }
        if taken > 0 {
            self.push_static_position();
        }
        if flags != 0 {
            self.set_flag(flags);
        }
        taken
    }

    /// `StaticAudioTrackServerProxy::pollPosition`: take a new loop or position
    /// from the client. An invalid one ends the track.
    fn poll_static_state(&mut self) {
        let seq = self.read_cblk_u32(OFF_STATIC_STATE_SEQ);
        if self.mode != TrackMode::Static || seq & 1 != 0 || seq == self.clock.static_seen {
            return;
        }
        let word = |n: u64| self.read_cblk_u32(OFF_STATIC_STATE + n * 4);
        let new = StaticState {
            loop_start: word(0),
            loop_end: word(1),
            loop_count: word(2) as i32,
            loop_seq: word(3),
            position: word(4),
            position_seq: word(5),
        };
        if self.read_cblk_u32(OFF_STATIC_STATE_SEQ) != seq {
            return;
        }
        self.clock.static_seen = seq;
        match self.clock.static_state.update(new, self.frame_count as u32) {
            Some(state) => {
                self.clock.static_state = state;
                self.push_static_position();
            }
            None => {
                let position = self.frame_count as u32;
                self.clock.static_state = StaticState { position, loop_count: 0, ..new };
            }
        }
        self.write_cblk_u32(OFF_STATIC_ACK, seq + 1);
    }

    fn push_static_position(&mut self) {
        let state = self.clock.static_state;
        self.write_cblk_u32(CBLK_OFF_STATIC_SEQ, self.clock.static_pushes.wrapping_add(1));
        self.write_cblk_u32(CBLK_OFF_STATIC_POS, state.position);
        self.write_cblk_u32(CBLK_OFF_STATIC_LOOP, state.loop_count as u32);
        self.clock.static_pushes = self.clock.static_pushes.wrapping_add(2);
        self.write_cblk_u32(CBLK_OFF_STATIC_SEQ, self.clock.static_pushes);
    }

    /// Publish the newest frames that left the output at `now`.
    fn publish_presented(&mut self, now: Instant) {
        let history = &mut self.clock.history;
        while history.get(1).is_some_and(|(at, _)| *at + OUTPUT_LATENCY <= now) {
            history.pop_front();
        }
        let presented = history
            .front()
            .map(|(at, frames)| (*at + OUTPUT_LATENCY, *frames))
            .filter(|(at, _)| *at <= now);
        self.publish_timestamp(now, presented);
    }

    /// Write the `ExtendedTimestamp` that `AudioTrack.getTimestamp` reads:
    /// positions, times and time base offsets of the client, the server, the
    /// kernel, and the last valid pair of the two.
    fn publish_timestamp(&mut self, now: Instant, presented: Option<(Instant, u64)>) {
        let monotonic = clock_ns(rustix::time::ClockId::Monotonic);
        let boot_offset = clock_ns(rustix::time::ClockId::Boottime) - monotonic;
        let real_now = sink_now();
        let ns = |at: Instant| monotonic - real_now.saturating_duration_since(at).as_nanos() as i64;
        let server = (self.clock.released as i64, ns(now));
        let kernel = presented.map_or((0, -1), |(at, frames)| (frames as i64, ns(at)));
        let last_server = if presented.is_some() { server } else { (0, -1) };
        let words = [
            0, server.0, kernel.0, last_server.0, kernel.0,
            -1, server.1, kernel.1, last_server.1, kernel.1,
            0, boot_offset, self.clock.flushed,
        ];
        let bytes: Vec<u8> = words.iter().flat_map(|w: &i64| w.to_le_bytes()).collect();
        self.write_cblk_u32(OFF_TIMESTAMP_SEQ, self.clock.timestamp_seq.wrapping_add(1));
        if let Some(file) = self.cblk_file.as_ref() {
            let _ = file.write_all_at(&bytes, OFF_TIMESTAMP);
        }
        self.clock.timestamp_seq = self.clock.timestamp_seq.wrapping_add(2);
        self.write_cblk_u32(OFF_TIMESTAMP_SEQ, self.clock.timestamp_seq);
    }
}
