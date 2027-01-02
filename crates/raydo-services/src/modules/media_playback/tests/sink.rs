use super::*;

const FRAMES: u32 = 4800;
const FLAG_DISABLED: u32 = 0x08;

fn put(cblk: &File, offset: u64, value: u32) {
    cblk.write_all_at(&value.to_le_bytes(), offset).unwrap();
}

fn playing(frames: i64, filled: u32) -> (ModuleRegistry, ServiceHost, BinderId, File, Vec<u8>) {
    let (reg, mut host) = attached(Profile::Real);
    let track = create_track(&mut host, frames).binder;
    let cblk = track_cblk(&mut host, track);
    let pcm = pattern_pcm(filled as usize);
    cblk.write_all_at(&pcm, CBLK_HEADER_BYTES as u64).unwrap();
    put(&cblk, CBLK_OFF_REAR, filled);
    track_tx(&mut host, track, TX_TRACK_START);
    (reg, host, track, cblk, pcm)
}

fn audio(reg: &mut ModuleRegistry, host: &mut ServiceHost) -> JsonValue {
    reg.control(host, MODULE_ID, "audio", &json!({})).unwrap()
}

fn assert_head(cblk: &File, frames: u32) {
    assert_eq!(read_u32(cblk, CBLK_OFF_SERVER), frames);
}

/// The client half of `stop` and `flush`: a counter above the ring position.
fn client_mark(cblk: &File, offsets: &[u64], ring: u32) {
    let rear = read_u32(cblk, CBLK_OFF_REAR) & (2 * ring - 1);
    for offset in offsets {
        let old = read_u32(cblk, *offset) & !(2 * ring - 1);
        put(cblk, *offset, rear | (old + 2 * ring));
    }
}

#[test]
fn a_stream_is_taken_at_its_rate_and_wakes_the_client_at_half() {
    let (_reg, mut host, _, cblk, _) = playing(i64::from(FRAMES), FRAMES);
    play_for(&mut host, 40);
    assert_head(&cblk, 1920);
    assert_eq!(read_u32(&cblk, CBLK_OFF_FUTEX), 0, "less than half is free");
    play_for(&mut host, 30);
    assert_head(&cblk, 3360);
    assert_eq!(read_u32(&cblk, CBLK_OFF_FUTEX), 1);
}

#[test]
fn an_underrun_holds_the_position_and_a_starved_track_costs_nothing() {
    let (mut reg, mut host, track, cblk, pcm) = playing(i64::from(FRAMES), FRAMES);
    play_for(&mut host, 300);
    assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), FRAMES);
    assert_eq!(read_u32(&cblk, 0xcc), 1, "one underrun");
    assert!(host.next_timed_deadline().is_some());
    let level = audio(&mut reg, &mut host);
    assert_eq!(level["frames_written"], FRAMES);
    assert_eq!(level["underruns"], 1);
    assert_eq!(level["pcm_sha256"], format_hex(&Sha256::digest(&pcm)).as_str());

    play_for(&mut host, 1000);
    assert_ne!(read_u32(&cblk, CBLK_OFF_FLAGS) & FLAG_DISABLED, 0);
    assert_eq!(host.next_timed_deadline(), None);
    assert_eq!(audio(&mut reg, &mut host)["active_tracks"], 0);
    put(&cblk, CBLK_OFF_REAR, 2 * FRAMES);
    track_tx(&mut host, track, TX_TRACK_START);
    play_for(&mut host, 40);
    assert_head(&cblk, FRAMES + 1920);
}

#[test]
fn a_stream_waits_for_a_full_buffer_and_stop_plays_the_rest() {
    let (mut reg, mut host, track, cblk, pcm) = playing(i64::from(FRAMES), 1000);
    play_for(&mut host, 100);
    assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), 0, "below the start threshold");
    client_mark(&cblk, &[0xc4], 8192);
    track_tx(&mut host, track, TX_TRACK_STOP);
    assert_eq!(audio(&mut reg, &mut host)["tracks"][0]["state"], "stopping");
    put(&cblk, CBLK_OFF_REAR, 1500);
    play_for(&mut host, 60);
    let level = audio(&mut reg, &mut host);
    assert_eq!(level["frames_written"], 1000, "nothing after the stop position");
    assert_eq!(level["pcm_sha256"], format_hex(&Sha256::digest(&pcm)).as_str());
    assert_eq!(level["tracks"][0]["state"], "stopped");
    assert_eq!(level["underruns"], 0);
    assert_eq!(host.next_timed_deadline(), None);
}

#[test]
fn pause_keeps_the_buffer_and_flush_discards_it() {
    let (mut reg, mut host, track, cblk, _) = playing(i64::from(FRAMES), FRAMES);
    play_for(&mut host, 50);
    track_tx(&mut host, track, TX_TRACK_PAUSE);
    let head = read_u32(&cblk, CBLK_OFF_SERVER);
    assert_eq!(host.next_timed_deadline(), None);
    play_for(&mut host, 200);
    assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), head);
    assert_eq!(read_u32(&cblk, CBLK_OFF_REAR) - read_u32(&cblk, CBLK_OFF_FRONT), FRAMES - head);

    client_mark(&cblk, &[0xc4, 0xc0], 8192);
    track_tx(&mut host, track, TX_TRACK_FLUSH);
    assert_eq!(read_u32(&cblk, CBLK_OFF_FRONT), FRAMES, "the buffer is empty");
    assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), head, "flushed frames were not played");
    assert_eq!(audio(&mut reg, &mut host)["frames_written"], head);
    put(&cblk, CBLK_OFF_REAR, 2 * FRAMES);
    track_tx(&mut host, track, TX_TRACK_START);
    play_for(&mut host, 50);
    assert_head(&cblk, head + 2400);
}

#[test]
fn the_client_sets_sample_rate_and_speed() {
    let (_reg, mut host, _, cblk, _) = playing(i64::from(4 * FRAMES), 4 * FRAMES);
    play_for(&mut host, 10);
    let head = read_u32(&cblk, CBLK_OFF_SERVER);
    put(&cblk, 0x20, 1.5f32.to_bits());
    put(&cblk, 0x1c, 2);
    play_for(&mut host, 50);
    assert_head(&cblk, head + 3600);
    put(&cblk, 0x14, 24_000);
    play_for(&mut host, 50);
    assert_head(&cblk, head + 3600 + 1800);
}

#[test]
fn a_stall_of_the_controller_is_made_up_and_is_no_underrun() {
    let (mut reg, mut host, _, cblk, _) = playing(i64::from(FRAMES), FRAMES);
    super::super::sink::TEST_CLOCK.with(|c| c.set(c.get() + Duration::from_millis(250)));
    host.take_timed_deliveries();
    assert_eq!(read_u32(&cblk, CBLK_OFF_SERVER), FRAMES);
    for _ in 0..3 {
        put(&cblk, CBLK_OFF_REAR, read_u32(&cblk, CBLK_OFF_FRONT) + FRAMES);
        play_for(&mut host, 10);
    }
    assert_head(&cblk, 13_440);
    assert_eq!(audio(&mut reg, &mut host)["underruns"], 0);
}

#[test]
fn the_timestamp_is_behind_the_position_by_the_output_latency() {
    let (_reg, mut host, _, cblk, _) = playing(i64::from(2 * FRAMES), 2 * FRAMES);
    let read = |offset: u64| {
        let mut buf = [0u8; 8];
        cblk.read_exact_at(&mut buf, offset).unwrap();
        i64::from_le_bytes(buf)
    };
    play_for(&mut host, 20);
    assert_eq!(read(0x78), -1, "no frame was presented yet");
    play_for(&mut host, 80);
    assert_eq!(read_u32(&cblk, 0x3c) % 2, 0);
    assert_eq!(read(0x48), i64::from(read_u32(&cblk, CBLK_OFF_SERVER)));
    assert_eq!(read(0x48) - read(0x50), 960);
    assert!((read(0x70) - read(0x78)).abs() < 2_000_000, "both are valid now");
}

fn static_track(loops: Option<(u32, u32, i32)>) -> (AudioTrackRecord, PcmCapture, Vec<u8>, File) {
    let (reg, mut host) = attached(Profile::Real);
    let track = create_track(&mut host, 0);
    let cblk = track_cblk(&mut host, track.binder);
    drop((reg, host));
    let pcm = pattern_pcm(960);
    let file = File::from(ParcelFd::memfd_sealed_sized("static", pcm.len() as u64).unwrap().into_owned());
    file.write_all_at(&pcm, 0).unwrap();
    put(&cblk, CBLK_OFF_FLAGS, 0);
    let record = AudioTrackRecord {
        id: 1, port_id: 1, session_id: 1, holds_session: false, owner_pid: 1, owner_uid: 10_000,
        usage: 1, source: -1, attr_flags: 0, tags: String::new(), stream_type: 3, sample_rate: 48_000,
        channels: 2, bits_per_sample: 16, is_float_pcm: false, frame_size: 4, frame_count: 960,
        mode: TrackMode::Static, state: TrackState::Stopped,
        cblk_file: Some(cblk.try_clone().unwrap()),
        static_file: Some((file, 0, pcm.len())),
        frames_written: 0, non_silent_frames: 0, head_advanced: false, underruns: 0, read_errors: 0,
        peak_pcm: 0.0, sum_sq: 0.0, sample_count: 0, pcm_hasher: Sha256::new(),
        captured_pcm: VecDeque::new(), captured_pcm_dropped: 0,
        emitted_pcm: VecDeque::new(), emitted_pcm_dropped: 0, clock: super::super::sink::SinkClock::default(),
    };
    record.init_cblk();
    for n in 0..12 {
        put(&cblk, 0xb8 + n * 4, 0);
    }
    if let Some((start, end, count)) = loops {
        for (n, value) in [start, end, count as u32, 1].into_iter().enumerate() {
            put(&cblk, 0xc0 + n as u64 * 4, value);
        }
        put(&cblk, 0xbc, 2);
    }
    (record, PcmCapture::new(true), pcm, cblk)
}

#[test]
fn a_static_track_takes_its_length_and_then_ends() {
    let (mut track, mut capture, pcm, cblk) = static_track(None);
    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    track.start(at(0));
    track.pump(&mut capture, at(10));
    assert_eq!(track.frames_written, 480);
    assert_eq!(read_u32(&cblk, CBLK_OFF_STATIC_POS), 480);
    track.pump(&mut capture, at(20));
    track.pump(&mut capture, at(30));
    assert_eq!(track.frames_written, 960);
    assert_eq!(track.pcm_sha256_hex(), format_hex(&Sha256::digest(&pcm)));
    assert_ne!(read_u32(&cblk, CBLK_OFF_FLAGS) & 0x80, 0, "buffer end");
    assert!(!track.is_active());
    assert_eq!(track.next_tick(), None);
}

#[test]
fn a_static_loop_repeats_its_frames_and_stop_ends_it_at_once() {
    let (mut track, mut capture, _, cblk) = static_track(Some((240, 480, 2)));
    let t0 = Instant::now();
    let at = |ms| t0 + Duration::from_millis(ms);
    track.start(at(0));
    assert_eq!(read_u32(&cblk, 0xb8), 3, "the client sees that its loop is applied");
    track.pump(&mut capture, at(100));
    assert_eq!(track.frames_written, 960 + 2 * 240, "the loop repeats twice");
    assert_eq!(read_u32(&cblk, CBLK_OFF_FLAGS) & 0xe0, 0xe0);

    let (mut track, mut capture, _, _) = static_track(Some((0, 960, -1)));
    track.start(at(0));
    track.pump(&mut capture, at(100));
    assert_eq!(track.frames_written, 4800, "an endless loop keeps the rate");
    track.stop(&mut capture, at(100));
    assert_eq!(track.state, TrackState::Stopped);
    track.pump(&mut capture, at(200));
    assert_eq!(track.frames_written, 4800);

    let (mut track, mut capture, _, _) = static_track(Some((0, 5000, 1)));
    track.start(at(0));
    track.pump(&mut capture, at(100));
    assert_eq!(track.frames_written, 0, "an invalid loop ends the track");
}

#[test]
fn a_track_uses_the_session_that_the_app_asks_for() {
    let (_reg, mut host) = attached(Profile::Real);
    let mut session_of = |asked: i32| {
        let mut rep = create_track_in_session(&mut host, 0, asked);
        let exception = rep.read_int32().unwrap();
        if exception != 0 {
            return Err(exception);
        }
        rep.set_data_position(rep.data_position() + 32);
        Ok(rep.read_int32().unwrap())
    };
    assert_eq!(session_of(4321), Ok(4321));
    let allocated = session_of(0).unwrap();
    assert!(allocated > 0);
    assert_ne!(session_of(0), Ok(allocated));
    assert_eq!(session_of(-1), Err(EX_SERVICE_SPECIFIC));
}
