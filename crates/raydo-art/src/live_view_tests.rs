    use super::*;

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> Vec<u8> {
        rgba.iter()
            .copied()
            .cycle()
            .take(width as usize * height as usize * 4)
            .collect()
    }

    /// Root for the small files and Unix sockets these tests create.
    ///
    /// It must stay **short**: a `sun_path` is 108 bytes including the NUL, and
    /// `<worktree>/.cache/live-view-test/<pid>-<tag>/stream.sock` is over that in
    /// an agent worktree (the checkout path alone is ~70 bytes), so six of these
    /// tests failed with "stream socket path ... is too long for a unix socket"
    /// before reaching an assertion. The rule is the shared one
    /// ([`raydo_test_support::short_scratch_root`]): `RAYDO_VIEW_TEST_DIR` when it
    /// fits the socket budget, else the checkout path when that is short enough,
    /// else a fixed short RAM-backed directory - these tests write a few KB,
    /// never artifacts. A `RAYDO_VIEW_TEST_DIR` too long for a socket is reported
    /// once and ignored instead of failing every test that binds a socket.
    fn scratch_root() -> PathBuf {
        let candidates: Vec<PathBuf> = crate::repo_root()
            .ok()
            .map(|root| vec![root.join(".cache/live-view-test")])
            .unwrap_or_default();
        raydo_test_support::short_scratch_root(
            "RAYDO_VIEW_TEST_DIR",
            &candidates,
            "raydo-live-view-tests",
        )
    }

    /// The deepest socket these tests bind below the scratch root; the shared
    /// budget is sized from this shape (see
    /// `raydo_test_support::SCRATCH_ROOT_BUDGET`).
    fn deepest_stream_socket(root: &Path) -> PathBuf {
        root.join(format!("{}-maskdetach", std::process::id()))
            .join("stream.sock")
    }

    #[test]
    fn the_scratch_root_leaves_room_for_the_stream_socket() {
        let deepest = deepest_stream_socket(&scratch_root());
        let len = deepest.as_os_str().as_encoded_bytes().len();
        assert!(
            len <= raydo_test_support::SUN_PATH_MAX,
            "{} is {len} bytes, too long for sun_path ({} with the NUL)",
            deepest.display(),
            raydo_test_support::SUN_PATH_MAX + 1
        );
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = scratch_root().join(format!("{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// A wake the tests can nudge (the launcher uses the guest's probe condvar).
    struct TestWake {
        tick: Mutex<u64>,
        signal: Condvar,
    }

    impl TestWake {
        fn new() -> Self {
            Self {
                tick: Mutex::new(0),
                signal: Condvar::new(),
            }
        }

        fn nudge(&self) {
            let mut tick = self.tick.lock().unwrap_or_else(|e| e.into_inner());
            *tick = tick.wrapping_add(1);
            self.signal.notify_all();
        }
    }

    impl FrameWake for TestWake {
        fn wait(&self, timeout: Duration) {
            let tick = self.tick.lock().unwrap_or_else(|e| e.into_inner());
            let _ = self
                .signal
                .wait_timeout(tick, timeout)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// A source the test drives by hand: `next` produces frames with a rising
    /// store counter, and every call is counted.
    struct HandSource {
        calls: AtomicU64,
        width: u32,
        height: u32,
        noise: bool,
        fill: AtomicU64,
        secure: AtomicBool,
    }

    impl HandSource {
        fn new(width: u32, height: u32, noise: bool) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicU64::new(0),
                width,
                height,
                noise,
                fill: AtomicU64::new(0),
                secure: AtomicBool::new(false),
            })
        }

        fn as_source(self: &Arc<Self>) -> Arc<dyn Fn() -> Option<SourceFrame> + Send + Sync> {
            let this = Arc::clone(self);
            Arc::new(move || {
                let seq = this.calls.fetch_add(1, Ordering::Relaxed) + 1;
                let value = this.fill.load(Ordering::Relaxed) as u8;
                let pixels = this.width as usize * this.height as usize * 4;
                let rgba = if this.noise {
                    (0..pixels).map(|i| (i as u8).wrapping_mul(37)).collect()
                } else {
                    vec![value; pixels]
                };
                Some(SourceFrame {
                    seq,
                    generation: seq,
                    width: this.width,
                    height: this.height,
                    stride: this.width,
                    rgba,
                    secure: this.secure.load(Ordering::Relaxed),
                })
            })
        }
    }

    fn wait_for<F: FnMut() -> bool>(mut predicate: F, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        predicate()
    }

    #[test]
    fn framing_round_trips_a_hello_a_frame_and_an_event() {
        for (type_byte, payload) in [
            (TYPE_HELLO, br#"{"v":1}"#.to_vec()),
            (TYPE_FRAME, vec![b'x'; 5]),
            (TYPE_EVENT, Vec::new()),
        ] {
            let message = frame_message(type_byte, &payload);
            assert_eq!(&message[..4], &((payload.len() + 1) as u32).to_be_bytes());
            assert_eq!(message[4], type_byte);
            let (read_type, read_payload) = read_message(&mut message.as_slice()).expect("read");
            assert_eq!(read_type, type_byte);
            assert_eq!(read_payload, payload);
        }
        // A truncated frame is an error, never a silent short read.
        assert!(read_message(&mut &[0u8, 0, 0, 8, b'H'][..]).is_err());
        // A zero length is refused.
        assert!(read_message(&mut &[0u8, 0, 0, 0][..]).is_err());
    }

    #[test]
    fn no_subscriber_means_no_source_call_and_no_encode() {
        let dir = scratch_dir("cost");
        let source = HandSource::new(1080, 2400, false);
        let view = LiveView::bind(
            &dir.join("stream.sock"),
            LiveViewConfig::default(),
            (1080, 2400),
            4242,
            source.as_source(),
            Arc::new(TestWake::new()),
        )
        .expect("bind");
        for _ in 0..10 {
            view.tick();
        }
        let stats = view.stats();
        assert_eq!(
            source.calls.load(Ordering::Relaxed),
            0,
            "the source must not be called with no subscriber"
        );
        assert_eq!(stats.ticks, 10);
        assert_eq!(stats.source_calls, 0);
        assert_eq!(stats.encodes, 0);
        assert_eq!(stats.frames_captured, 0);
        assert!(!view.has_subscribers());
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_subscriber_receives_hello_frames_and_events() {
        let dir = scratch_dir("stream");
        let path = dir.join("stream.sock");
        let source = HandSource::new(1080, 2400, false);
        let view = LiveView::bind(
            &path,
            LiveViewConfig::default(),
            (1080, 2400),
            77,
            source.as_source(),
            Arc::new(TestWake::new()),
        )
        .expect("bind");
        let mut client = UnixStream::connect(&path).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        client
            .write_all(b"{\"v\":1,\"subscribe\":{\"frames\":true,\"events\":true,\"max_fps\":30,\"scale\":0.5,\"format\":\"jpeg\"}}\n")
            .expect("subscribe");
        let (type_byte, payload) = read_message(&mut client).expect("hello");
        assert_eq!(type_byte, TYPE_HELLO);
        let hello: serde_json::Value = serde_json::from_slice(&payload).expect("hello json");
        assert_eq!(hello["v"], 1);
        assert_eq!(hello["session"], 77);
        assert_eq!(hello["display"]["w"], 1080);
        assert_eq!(hello["display"]["h"], 2400);
        assert_eq!(hello["format"], "jpeg");
        assert_eq!(hello["scale"], 0.5);
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));

        view.observe_reply(&serde_json::json!({
            "ok": true, "cmd": "tap", "x": 540, "y": 1200, "status": "ok",
            "frame_seq": 3,
        }));
        let mut frames = 0;
        let mut events = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        while frames < 2 && Instant::now() < deadline {
            source.fill.fetch_add(40, Ordering::Relaxed);
            view.tick();
            // Drain whatever arrived without blocking the tick loop.
            client
                .set_read_timeout(Some(Duration::from_millis(200)))
                .expect("timeout");
            match read_message(&mut client) {
                Ok((TYPE_FRAME, payload)) => {
                    let newline = payload.iter().position(|b| *b == b'\n').expect("header");
                    let header: serde_json::Value =
                        serde_json::from_slice(&payload[..newline]).expect("frame header");
                    assert_eq!(header["format"], "jpeg");
                    assert_eq!(header["w"], 540);
                    assert_eq!(header["h"], 1200);
                    assert!(header["seq"].as_u64().unwrap() >= 1);
                    assert!(!payload[newline + 1..].is_empty());
                    frames += 1;
                }
                Ok((TYPE_EVENT, payload)) => {
                    let event: serde_json::Value = serde_json::from_slice(&payload).expect("event");
                    assert_eq!(event["kind"], "action");
                    assert_eq!(event["cmd"], "tap");
                    assert_eq!(event["x"], 540);
                    assert_eq!(event["status"], "ok");
                    events += 1;
                }
                Ok((other, _)) => panic!("unexpected message type {other}"),
                Err(_) => continue,
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(frames >= 2, "expected at least two frames, got {frames}");
        assert_eq!(events, 1, "one tap event");
        let stats = view.stats();
        assert!(stats.encodes >= 2);
        assert_eq!(stats.subscribers_dropped, 0);
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_viewer_that_arrives_on_an_idle_screen_still_gets_the_current_frame() {
        // The screen never changes (constant store `seq`): the second viewer
        // must still be sent a frame on attach, not wait for a repaint.
        let dir = scratch_dir("idle-attach");
        let path = dir.join("stream.sock");
        let source: Arc<dyn Fn() -> Option<SourceFrame> + Send + Sync> = Arc::new(|| {
            Some(SourceFrame {
                seq: 7,
                generation: 1,
                width: 108,
                height: 240,
                stride: 108,
                rgba: vec![200u8; 108 * 240 * 4],
                secure: false,
            })
        });
        let view = LiveView::bind(
            &path,
            LiveViewConfig::default(),
            (108, 240),
            78,
            source,
            Arc::new(TestWake::new()),
        )
        .expect("bind");
        let mut first_frame_for = |label: &str| -> bool {
            let mut client = UnixStream::connect(&path).expect("connect");
            client
                .write_all(b"{\"v\":1,\"subscribe\":{\"frames\":true,\"events\":false,\"max_fps\":30,\"scale\":0.5,\"format\":\"jpeg\"}}\n")
                .expect("subscribe");
            client
                .set_read_timeout(Some(Duration::from_millis(200)))
                .expect("timeout");
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut got = false;
            while !got && Instant::now() < deadline {
                view.tick();
                if let Ok((TYPE_FRAME, _)) = read_message(&mut client) {
                    got = true;
                }
            }
            // The viewer leaves. A dead subscriber is only noticed by the next
            // failed send, and an idle screen sends nothing, so it may linger:
            // the next attach's re-send is what clears it.
            let _ = label;
            drop(client);
            got
        };
        assert!(first_frame_for("first viewer"), "first viewer gets a frame");
        assert!(
            first_frame_for("second viewer"),
            "a second viewer on an unchanged screen must still get a frame"
        );
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_subscriber_is_dropped_without_blocking_the_encoder() {
        let dir = scratch_dir("slow");
        let path = dir.join("stream.sock");
        let source = HandSource::new(540, 1200, true);
        let view = LiveView::bind(
            &path,
            LiveViewConfig::default(),
            (1080, 2400),
            9,
            source.as_source(),
            Arc::new(TestWake::new()),
        )
        .expect("bind");
        let mut client = UnixStream::connect(&path).expect("connect");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        client
            .write_all(
                b"{\"v\":1,\"subscribe\":{\"frames\":true,\"events\":true,\"max_fps\":30}}\n",
            )
            .expect("subscribe");
        let _ = read_message(&mut client).expect("hello");
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));
        // Never read: the socket buffer fills and the subscriber must be dropped
        // instead of stalling the writer or the tap. The source produces
        // incompressible noise so the frames are big enough to fill the socket
        // buffer quickly.
        let started = Instant::now();
        for _ in 0..4000 {
            view.tick();
            std::thread::sleep(Duration::from_millis(1));
            if view.stats().subscribers_dropped > 0 {
                break;
            }
        }
        let elapsed = started.elapsed();
        assert!(
            view.stats().subscribers_dropped >= 1,
            "the slow subscriber must be dropped (stats: {:?})",
            view.stats()
        );
        assert!(!view.has_subscribers());
        assert!(
            elapsed < Duration::from_secs(30),
            "the tap must never block on a slow viewer (took {elapsed:?})"
        );
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn downscale_box_averages_2x2_blocks() {
        // 4x2 image: left half black, right half white.
        let mut rgba = Vec::new();
        for _y in 0..2 {
            for x in 0..4 {
                let value = if x < 2 { 0 } else { 255 };
                rgba.extend_from_slice(&[value, value, value, 255]);
            }
        }
        let (w, h, out) = downscale_box(&rgba, 4, 2, 4, 0.5);
        assert_eq!((w, h), (2, 1));
        assert_eq!(&out[..4], &[0, 0, 0, 255]);
        assert_eq!(&out[4..8], &[255, 255, 255, 255]);
        // A stride larger than the width must be honoured, not read as pixels.
        let mut padded = Vec::new();
        for _y in 0..2 {
            padded.extend_from_slice(&[10, 20, 30, 255, 10, 20, 30, 255]);
            padded.extend_from_slice(&[200, 200, 200, 200, 200, 200, 200, 200]);
        }
        let (w, h, out) = downscale_box(&padded, 2, 2, 4, 0.5);
        assert_eq!((w, h), (1, 1));
        assert_eq!(&out[..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn event_text_is_truncated_and_password_text_masked() {
        let long = "a".repeat(200);
        let event = event_from_reply(
            &serde_json::json!({"ok": true, "cmd": "type_text", "text": long}),
            false,
        )
        .expect("event");
        assert_eq!(event["kind"], "action");
        assert_eq!(event["cmd"], "text");
        let text = event["text"].as_str().expect("text");
        assert_eq!(text.chars().count(), EVENT_TEXT_CHARS + 1);
        assert!(text.ends_with('…'));

        let masked = event_from_reply(
            &serde_json::json!({"ok": true, "cmd": "type_text", "text": "hunter2"}),
            true,
        )
        .expect("event");
        assert_eq!(masked["text"], MASKED_TEXT);
        assert!(!masked.to_string().contains("hunter2"));

        let key = event_from_reply(
            &serde_json::json!({"ok": true, "cmd": "key", "code": 4, "key": 4}),
            false,
        )
        .expect("event");
        assert_eq!(key["cmd"], "key");
        assert_eq!(key["key"], 4);

        let tap = event_from_reply(
            &serde_json::json!({"ok": false, "cmd": "tap", "x": 1, "y": 2, "code": "ELEMENT_OFFSCREEN"}),
            false,
        )
        .expect("event");
        assert_eq!(tap["status"], "ELEMENT_OFFSCREEN");

        assert!(event_from_reply(&serde_json::json!({"ok": true, "cmd": "logs"}), false).is_none());
    }

    #[test]
    fn focused_password_nodes_are_detected_in_the_probe_tree() {
        let tree = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "text": "", "password": true, "focused": false},
            {"class": "android.widget.Button", "text": "Sign in", "password": false, "focused": true},
        ]});
        assert!(!tree_has_focused_password(&tree));
        let focused = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "password": true, "focused": true},
        ]});
        assert!(tree_has_focused_password(&focused));
    }

    #[test]
    fn event_queue_drops_the_oldest_when_full() {
        let dir = scratch_dir("queue");
        let path = dir.join("stream.sock");
        let source = HandSource::new(10, 10, false);
        let view = LiveView::bind(
            &path,
            LiveViewConfig::default(),
            (10, 10),
            1,
            source.as_source(),
            Arc::new(TestWake::new()),
        )
        .expect("bind");
        // No subscriber: events are discarded before the queue (zero cost).
        for index in 0..(EVENT_QUEUE * 2) {
            view.push_event(serde_json::json!({"ts_ms": index, "kind": "action"}));
        }
        assert_eq!(view.stats().events_dropped, 0);
        assert_eq!(view.queued_events().len(), 0);
        // The queue itself is bounded and drops the *oldest*: the newest
        // EVENT_QUEUE events survive.
        for index in 0..(EVENT_QUEUE + 5) {
            view.enqueue_event(serde_json::json!({"ts_ms": index, "kind": "action"}));
        }
        let queued = view.queued_events();
        assert_eq!(queued.len(), EVENT_QUEUE);
        assert_eq!(view.stats().events_dropped, 5);
        assert_eq!(queued[0]["ts_ms"], 5);
        assert_eq!(queued[EVENT_QUEUE - 1]["ts_ms"], EVENT_QUEUE + 4);
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn subscribe_line(client: &mut UnixStream, extra: &str) {
        client
            .write_all(format!("{{\"v\":1,\"subscribe\":{{{extra}\"events\":true}}}}\n").as_bytes())
            .expect("subscribe");
    }

    fn bound(dir: &Path, tag: &str, source: &Arc<HandSource>) -> Arc<LiveView> {
        LiveView::bind(
            &dir.join(tag),
            LiveViewConfig::default(),
            (source.width, source.height),
            1,
            source.as_source(),
            Arc::new(TestWake::new()),
        )
        .expect("bind")
    }

    /// Read events until `n` arrived (skipping the hello and any frame).
    fn read_events(client: &mut UnixStream, n: usize) -> Vec<serde_json::Value> {
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut out = Vec::new();
        while out.len() < n {
            match read_message(client).expect("message") {
                (TYPE_EVENT, payload) => out.push(serde_json::from_slice(&payload).expect("event")),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn the_view_socket_is_private_in_a_private_directory_never_chmodded_by_path() {
        let dir = scratch_dir("private");
        // A too-open parent we own is tightened to 0700 before the bind.
        let parent = dir.join("open");
        std::fs::create_dir_all(&parent).expect("mkdir");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).expect("chmod");
        let source = HandSource::new(8, 8, false);
        let view = bound(&parent, "view.sock", &source);
        let dir_mode = std::fs::metadata(&parent)
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "socket directory is 0700");
        let socket_mode = std::fs::symlink_metadata(&parent.join("view.sock"))
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            socket_mode & 0o077,
            0,
            "socket has no group/other access: {socket_mode:o}"
        );
        view.shutdown();
        // A symlink at the socket path is refused, not followed (the old path
        // `chmod` would have changed the mode of whatever it pointed at).
        let target = dir.join("victim");
        std::fs::write(&target, b"x").expect("victim");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        std::os::unix::fs::symlink(&target, parent.join("trap.sock")).expect("symlink");
        assert!(LiveView::bind(
            &parent.join("trap.sock"),
            LiveViewConfig::default(),
            (8, 8),
            1,
            source.as_source(),
            Arc::new(TestWake::new()),
        )
        .is_err());
        assert_eq!(
            std::fs::metadata(&target)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777,
            0o644,
            "the symlink target's mode is untouched"
        );
        // A directory that is not ours / not a directory is refused.
        assert!(
            secure_dir(&target).is_err(),
            "a file is not a socket directory"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn peer_credentials_report_our_own_uid() {
        let dir = scratch_dir("cred");
        let path = dir.join("p.sock");
        let listener = UnixListener::bind(&path).expect("bind");
        let client = UnixStream::connect(&path).expect("connect");
        let (server, _) = listener.accept().expect("accept");
        let uid = unsafe { libc::getuid() };
        assert_eq!(peer_uid(&server).expect("server side"), uid);
        assert_eq!(peer_uid(&client).expect("client side"), uid);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subscribe_threads_are_capped_and_a_trickling_peer_is_cut_off_by_one_deadline() {
        let dir = scratch_dir("cap");
        let source = HandSource::new(8, 8, false);
        let view = bound(&dir, "v.sock", &source);
        let path = view.socket_path().to_path_buf();
        // MAX_SUBSCRIBE_THREADS silent peers hold every slot...
        let mut silent: Vec<UnixStream> = (0..MAX_SUBSCRIBE_THREADS)
            .map(|_| UnixStream::connect(&path).expect("connect"))
            .collect();
        assert!(wait_for(
            || view.inner.subscribe_threads.load(Ordering::Acquire) == MAX_SUBSCRIBE_THREADS,
            Duration::from_secs(3)
        ));
        // ...so more are closed at accept, with no thread of their own.
        let mut extra = Vec::new();
        for _ in 0..6 {
            extra.push(UnixStream::connect(&path).expect("connect"));
        }
        assert!(
            wait_for(
                || view.inner.subscribe_rejected.load(Ordering::Relaxed) >= 6,
                Duration::from_secs(3)
            ),
            "connections beyond the thread cap are rejected"
        );
        assert!(view.inner.subscribe_threads.load(Ordering::Acquire) <= MAX_SUBSCRIBE_THREADS);
        // One total deadline: the silent peers are released together at about
        // SUBSCRIBE_DEADLINE, not one per read timeout.
        let started = Instant::now();
        for peer in &mut silent {
            peer.set_read_timeout(Some(SUBSCRIBE_DEADLINE + Duration::from_secs(4)))
                .expect("timeout");
            let mut byte = [0u8; 1];
            assert_eq!(
                peer.read(&mut byte).unwrap_or(0),
                0,
                "closed by the producer"
            );
        }
        assert!(
            started.elapsed() < SUBSCRIBE_DEADLINE + Duration::from_secs(3),
            "all silent peers were cut off by the total deadline: {:?}",
            started.elapsed()
        );
        // A byte-at-a-time peer does not outlive the deadline either.
        let mut trickle = UnixStream::connect(&path).expect("connect");
        let begun = Instant::now();
        let mut closed_at = None;
        for _ in 0..40 {
            if trickle.write_all(b" ").is_err() {
                closed_at = Some(begun.elapsed());
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            if begun.elapsed() > SUBSCRIBE_DEADLINE + Duration::from_secs(3) {
                break;
            }
        }
        let closed_at = closed_at.expect("the trickling peer was cut off");
        assert!(
            closed_at < SUBSCRIBE_DEADLINE + Duration::from_secs(3),
            "trickle outlived the total deadline: {closed_at:?}"
        );
        // A real subscriber still gets in afterwards (slots were released).
        assert!(wait_for(
            || view.inner.subscribe_threads.load(Ordering::Acquire) == 0,
            Duration::from_secs(3)
        ));
        let mut client = UnixStream::connect(&path).expect("connect");
        subscribe_line(&mut client, "\"frames\":false,");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
        drop(extra);
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typed_input_is_masked_unless_a_fresh_tree_proves_a_non_password_focus() {
        let dir = scratch_dir("mask");
        let source = HandSource::new(8, 8, false);
        let view = bound(&dir, "v.sock", &source);
        let mut client = UnixStream::connect(view.socket_path()).expect("connect");
        subscribe_line(&mut client, "\"frames\":false,");
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("timeout");
        assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));

        let plain = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "password": false, "focused": true}]});
        let password = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "password": true, "focused": true}]});
        let nothing_focused = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "password": false, "focused": false}]});

        let mut run = |request: serde_json::Value, reply: serde_json::Value| {
            view.observe_request(&request);
            view.observe_reply(&reply);
            read_events(&mut client, 1).remove(0)
        };
        // Default: no tree at all -> text and key code are masked.
        let event = run(
            serde_json::json!({"cmd": "type_text", "text": "hunter2"}),
            serde_json::json!({"ok": true, "cmd": "type_text"}),
        );
        assert_eq!(event["text"], MASKED_TEXT);
        assert!(!event.to_string().contains("hunter2"));
        let event = run(
            serde_json::json!({"cmd": "key", "key": 66}),
            serde_json::json!({"ok": true, "cmd": "key", "code": 66}),
        );
        assert_eq!(event["key"], MASKED_TEXT, "key codes are masked too");
        // A tree that proves a focused non-password field unmasks *that* input.
        let event = run(
            serde_json::json!({"cmd": "type_text", "text": "visible"}),
            serde_json::json!({"ok": true, "cmd": "type_text", "tree": plain}),
        );
        assert_eq!(event["text"], "visible");
        // ...and only that input: the next one has no fresh tree -> masked again.
        let event = run(
            serde_json::json!({"cmd": "type_text", "text": "stale"}),
            serde_json::json!({"ok": true, "cmd": "type_text"}),
        );
        assert_eq!(event["text"], MASKED_TEXT, "a stale tree never unmasks");
        // A focused password field, and a tree with no focus at all: masked.
        for tree in [password, nothing_focused] {
            let event = run(
                serde_json::json!({"cmd": "type_text", "text": "secret"}),
                serde_json::json!({"ok": true, "cmd": "type_text", "tree": tree}),
            );
            assert_eq!(event["text"], MASKED_TEXT);
        }
        assert!(tree_proves_non_password_focus(&plain));
        assert!(!tree_proves_non_password_focus(&serde_json::json!({})));
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_password_state_does_not_survive_a_detach() {
        let dir = scratch_dir("maskdetach");
        let source = HandSource::new(8, 8, false);
        let view = bound(&dir, "v.sock", &source);
        let plain = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "password": false, "focused": true}]});
        let attach = |view: &LiveView| {
            let mut client = UnixStream::connect(view.socket_path()).expect("connect");
            subscribe_line(&mut client, "\"frames\":false,");
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("timeout");
            assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
            assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));
            client
        };
        // A viewer is attached and a fresh tree proves a non-password focus.
        let mut client = attach(&view);
        view.observe_request(&serde_json::json!({"cmd": "type_text", "text": "a"}));
        view.observe_reply(&serde_json::json!({"ok": true, "cmd": "type_text", "tree": plain}));
        assert_eq!(read_events(&mut client, 1).remove(0)["text"], "a");
        // Detach; a text command runs with nobody watching.
        drop(client);
        // The producer notices a closed peer on its next write: keep poking.
        assert!(wait_for(
            || {
                view.push_event(serde_json::json!({"kind": "lifecycle", "event": "poke"}));
                !view.has_subscribers()
            },
            Duration::from_secs(10)
        ));
        view.observe_request(&serde_json::json!({"cmd": "key", "key": 66}));
        // A viewer attaches mid-command; the reply carries no tree: masked.
        let mut client = attach(&view);
        view.observe_reply(&serde_json::json!({"ok": true, "cmd": "key", "code": 66}));
        let event = (0..8)
            .map(|_| read_events(&mut client, 1).remove(0))
            .find(|event| event.get("cmd") == Some(&serde_json::json!("key")))
            .expect("the key event");
        assert_eq!(
            event["key"], MASKED_TEXT,
            "a key code must not leak after a detach"
        );
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fallback_shaped_tree_masks_a_password_or_undecidable_focus() {
        let fallback_password = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "password": true, "focused": true,
             "source": "view-fallback"}]});
        let undecided = serde_json::json!({"nodes": [
            {"class": "android.widget.EditText", "focused": true, "password": false,
             "password_unknown": true, "source": "view-fallback"}]});
        assert!(!tree_proves_non_password_focus(&fallback_password));
        assert!(!tree_proves_non_password_focus(&undecided));
    }

    #[test]
    fn a_secure_frame_is_published_blank_and_flagged() {
        let dir = scratch_dir("secure");
        // A noisy (non-blank) source that says the screen is secure: the pixels
        // must still be all zero by the time they are encoded.
        let source = HandSource::new(64, 64, true);
        source.secure.store(true, Ordering::Relaxed);
        let view = bound(&dir, "v.sock", &source);
        let mut client = UnixStream::connect(view.socket_path()).expect("connect");
        subscribe_line(
            &mut client,
            "\"frames\":true,\"format\":\"png\",\"scale\":1.0,\"max_fps\":30,",
        );
        client
            .set_read_timeout(Some(Duration::from_millis(300)))
            .expect("timeout");
        assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut seen = false;
        while !seen && Instant::now() < deadline {
            view.tick();
            if let Ok((TYPE_FRAME, payload)) = read_message(&mut client) {
                let newline = payload.iter().position(|b| *b == b'\n').expect("header");
                let header: serde_json::Value =
                    serde_json::from_slice(&payload[..newline]).expect("header json");
                assert_eq!(header["secure"], true);
                let image = image::load_from_memory(&payload[newline + 1..])
                    .expect("png")
                    .to_rgb8();
                assert!(
                    image.as_raw().iter().all(|byte| *byte == 0),
                    "secure frame is blank"
                );
                seen = true;
            }
        }
        assert!(seen, "a frame arrived");
        // Turning it off publishes real pixels again.
        source.secure.store(false, Ordering::Relaxed);
        let mut real = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !real && Instant::now() < deadline {
            view.tick();
            if let Ok((TYPE_FRAME, payload)) = read_message(&mut client) {
                let newline = payload.iter().position(|b| *b == b'\n').expect("header");
                let header: serde_json::Value =
                    serde_json::from_slice(&payload[..newline]).expect("header json");
                if header["secure"] == false {
                    let image = image::load_from_memory(&payload[newline + 1..])
                        .expect("png")
                        .to_rgb8();
                    assert!(image.as_raw().iter().any(|byte| *byte != 0));
                    real = true;
                }
            }
        }
        assert!(real, "an unsecured screen streams again");
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_frame_larger_than_the_socket_buffer_is_delivered_to_a_slow_reader() {
        let dir = scratch_dir("large");
        // 800x1200 noise at scale 1.0 PNG is ~2.9 MB: far beyond SO_SNDBUF
        // (~208 KB), so it cannot be written in one non-blocking send.
        let source = HandSource::new(800, 1200, true);
        let view = bound(&dir, "v.sock", &source);
        let mut client = UnixStream::connect(view.socket_path()).expect("connect");
        subscribe_line(
            &mut client,
            "\"frames\":true,\"format\":\"png\",\"scale\":1.0,\"max_fps\":2,",
        );
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));
        view.tick();
        // The reader is slow: it does not read for a while.
        std::thread::sleep(Duration::from_millis(900));
        let (kind, payload) = loop {
            let message = read_message(&mut client).unwrap_or_else(|error| {
                panic!("a large frame arrives intact: {error} {:?}", view.stats())
            });
            if message.0 == TYPE_FRAME {
                break message;
            }
        };
        assert_eq!(kind, TYPE_FRAME);
        let newline = payload.iter().position(|b| *b == b'\n').expect("header");
        assert!(
            payload.len() > 1_000_000,
            "frame was {} bytes",
            payload.len()
        );
        let image =
            image::load_from_memory(&payload[newline + 1..]).expect("a whole, decodable PNG");
        assert_eq!((image.width(), image.height()), (800, 1200));
        assert_eq!(
            view.stats().subscribers_dropped,
            0,
            "the viewer was not dropped"
        );
        assert!(view.has_subscribers());
        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reattach_after_idle_disconnect_resets_format_scale_and_fps() {
        let dir = scratch_dir("reattach-reset");
        let source = HandSource::new(4, 2, false);
        let view = bound(&dir, "v.sock", &source);
        let epoch = view.attach_epoch();
        assert_eq!(epoch.load(Ordering::Acquire), 0);

        // First subscriber negotiates PNG @ scale 0.5, then disconnects cleanly.
        let mut png_client = UnixStream::connect(view.socket_path()).expect("connect png");
        subscribe_line(
            &mut png_client,
            "\"frames\":true,\"format\":\"png\",\"scale\":0.5,\"max_fps\":10,",
        );
        png_client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        let (kind, payload) = read_message(&mut png_client).expect("hello");
        assert_eq!(kind, TYPE_HELLO);
        let hello: serde_json::Value = serde_json::from_slice(&payload).expect("hello json");
        assert_eq!(hello["format"], "png");
        assert_eq!(hello["scale"], 0.5);
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));
        assert_eq!(epoch.load(Ordering::Acquire), 1);

        // Close while idle: writer_loop prunes closed subscriber without needing a new frame.
        drop(png_client);
        assert!(
            wait_for(|| !view.has_subscribers(), Duration::from_secs(2)),
            "subscriber_count returns to 0 on idle disconnect"
        );

        // Second subscriber requests JPEG @ scale 1.0 @ 30fps: reset lets it negotiate fresh.
        let mut raw_client = UnixStream::connect(view.socket_path()).expect("connect jpeg");
        subscribe_line(
            &mut raw_client,
            "\"frames\":true,\"format\":\"jpeg\",\"scale\":1.0,\"max_fps\":30,",
        );
        raw_client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        let (kind, payload) = read_message(&mut raw_client).expect("hello 2");
        assert_eq!(kind, TYPE_HELLO);
        let hello2: serde_json::Value = serde_json::from_slice(&payload).expect("hello2 json");
        assert_eq!(hello2["format"], "jpeg");
        assert_eq!(hello2["scale"], 1.0);
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));
        assert_eq!(epoch.load(Ordering::Acquire), 2);

        view.tick();
        let (kind, payload) = loop {
            let msg = read_message(&mut raw_client).expect("frame");
            if msg.0 == TYPE_FRAME {
                break msg;
            }
        };
        assert_eq!(kind, TYPE_FRAME);
        let newline = payload.iter().position(|b| *b == b'\n').expect("header");
        let header: serde_json::Value =
            serde_json::from_slice(&payload[..newline]).expect("header json");
        assert_eq!(header["format"], "jpeg");
        assert_eq!(header["w"], 4);
        assert_eq!(header["h"], 2);
        let image =
            image::load_from_memory(&payload[newline + 1..]).expect("decodable JPEG frame");
        assert_eq!((image.width(), image.height()), (4, 2));

        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_input_ignored_emits_verify_watch_only_without_attaching() {
        let dir = scratch_dir("panel-ignored");
        let source = HandSource::new(4, 2, false);
        let view = bound(&dir, "v.sock", &source);

        // Attach an events-only observer first.
        let mut viewer = UnixStream::connect(view.socket_path()).expect("connect viewer");
        subscribe_line(&mut viewer, "\"frames\":false,");
        viewer
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        let (kind, _) = read_message(&mut viewer).expect("hello");
        assert_eq!(kind, TYPE_HELLO);
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));

        // Send a watch-only dropped-input notification; it must not attach as a subscriber.
        let mut notify = UnixStream::connect(view.socket_path()).expect("connect notify");
        notify
            .write_all(b"{\"v\":1,\"panel_input_ignored\":true}\n")
            .expect("write notify");
        drop(notify);

        let (kind, payload) = loop {
            let msg = read_message(&mut viewer).expect("event");
            if msg.0 == TYPE_EVENT {
                break msg;
            }
        };
        assert_eq!(kind, TYPE_EVENT);
        let event: serde_json::Value = serde_json::from_slice(&payload).expect("event json");
        assert_eq!(event["kind"], "action");
        assert_eq!(event["source"], "panel");
        assert_eq!(event["status"], "VERIFY_WATCH_ONLY");
        assert_eq!(event["note"], "panel input ignored: verify run");
        assert_eq!(view.attach_epoch().load(Ordering::Acquire), 1);

        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn idle_screen_flushes_pending_large_tail_to_slow_reader() {
        let dir = scratch_dir("large-tail");
        // 800x1200 noisy PNG at scale 1.0 is ~2.9 MiB, far exceeding the Unix socket buffer.
        let sent = Arc::new(AtomicBool::new(false));
        let sent_src = Arc::clone(&sent);
        let mut noisy = vec![0u8; 800 * 1200 * 4];
        let mut state: u32 = 0x9E37_79B9;
        for chunk in noisy.chunks_exact_mut(4) {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            chunk[0] = (state >> 24) as u8;
            chunk[1] = (state >> 16) as u8;
            chunk[2] = (state >> 8) as u8;
            chunk[3] = 0xff;
        }
        let source: Arc<dyn Fn() -> Option<SourceFrame> + Send + Sync> = Arc::new(move || {
            if sent_src.swap(true, Ordering::AcqRel) {
                return None;
            }
            Some(SourceFrame {
                seq: 1,
                generation: 1,
                width: 800,
                height: 1200,
                stride: 800,
                rgba: noisy.clone(),
                secure: false,
            })
        });
        let view = LiveView::bind(
            &dir.join("v.sock"),
            LiveViewConfig::default(),
            (800, 1200),
            1,
            source,
            Arc::new(TestWake::new()),
        )
        .expect("bind");
        let mut client = UnixStream::connect(view.socket_path()).expect("connect");
        subscribe_line(
            &mut client,
            "\"frames\":true,\"format\":\"png\",\"scale\":1.0,\"max_fps\":30,",
        );
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
        assert!(wait_for(
            || view.has_subscribers() && view.attach_epoch().load(Ordering::Acquire) >= 1,
            Duration::from_secs(2)
        ));

        // Emit one frame and then keep the screen completely idle (`source` returns None).
        view.tick();
        assert!(wait_for(
            || view.stats().frames_sent == 1,
            Duration::from_secs(2)
        ));
        // Wait longer than the 33ms frame interval AFTER broadcast so `now >= next_at`
        // runs on an empty slot while the multi-megabyte frame tail is still queued.
        std::thread::sleep(Duration::from_millis(80));

        let (kind, payload) = loop {
            let msg = read_message(&mut client).unwrap_or_else(|error| {
                panic!(
                    "pending large PNG tail stalled on idle screen: {error} {:?}",
                    view.stats()
                )
            });
            if msg.0 == TYPE_FRAME {
                break msg;
            }
        };
        assert_eq!(kind, TYPE_FRAME);
        let newline = payload.iter().position(|b| *b == b'\n').expect("header");
        let image =
            image::load_from_memory(&payload[newline + 1..]).expect("decodable PNG frame");
        assert_eq!((image.width(), image.height()), (800, 1200));

        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_source_poll_does_not_rate_limit_next_frame() {
        struct ParkWake {
            entered: AtomicBool,
            released: Mutex<bool>,
            cv: Condvar,
        }

        impl ParkWake {
            fn new() -> Arc<Self> {
                Arc::new(Self {
                    entered: AtomicBool::new(false),
                    released: Mutex::new(false),
                    cv: Condvar::new(),
                })
            }

            fn release(&self) {
                let mut g = self.released.lock().unwrap_or_else(|e| e.into_inner());
                *g = true;
                self.cv.notify_all();
            }
        }

        impl FrameWake for ParkWake {
            fn wait(&self, _timeout: Duration) {
                self.entered.store(true, Ordering::Release);
                let mut g = self.released.lock().unwrap_or_else(|e| e.into_inner());
                while !*g {
                    g = self.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
            }
        }

        let dir = scratch_dir("empty-poll");
        let seq = Arc::new(AtomicU64::new(0));
        let emitted = Arc::new(AtomicU64::new(0));
        let seq_src = Arc::clone(&seq);
        let emitted_src = Arc::clone(&emitted);
        let source: Arc<dyn Fn() -> Option<SourceFrame> + Send + Sync> = Arc::new(move || {
            let s = seq_src.load(Ordering::Acquire);
            if s == 0 || s <= emitted_src.load(Ordering::Acquire) {
                return None;
            }
            emitted_src.store(s, Ordering::Release);
            Some(SourceFrame {
                seq: s,
                generation: s,
                width: 64,
                height: 64,
                stride: 64,
                rgba: vec![0x80; 64 * 64 * 4],
                secure: false,
            })
        });
        let wake = ParkWake::new();
        let view = LiveView::bind(
            &dir.join("v.sock"),
            LiveViewConfig::default(),
            (64, 64),
            1,
            source,
            Arc::clone(&wake) as Arc<dyn FrameWake>,
        )
        .expect("bind");
        let mut client = UnixStream::connect(view.socket_path()).expect("connect");
        subscribe_line(&mut client, "\"frames\":true,\"format\":\"jpeg\",\"scale\":1.0,\"max_fps\":15,");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
        assert!(wait_for(|| view.has_subscribers(), Duration::from_secs(2)));
        // Wait until the background tap thread finishes its initial empty poll
        // and parks on `ParkWake`, so only the test's `view.tick()` calls drive
        // capture timing.
        assert!(wait_for(
            || wake.entered.load(Ordering::Acquire),
            Duration::from_secs(2)
        ));

        // Emit frame 1 and wait past the 66 ms (15 fps) interval.
        seq.store(1, Ordering::Release);
        view.tick();
        assert!(wait_for(
            || view.stats().frames_captured == 1,
            Duration::from_secs(2)
        ));
        std::thread::sleep(Duration::from_millis(80));

        // Empty poll (`seq == 1` already emitted -> None) must NOT stamp `last_capture_ms`.
        view.tick();
        assert_eq!(view.stats().frames_captured, 1);

        // Immediate real frame right after empty poll must be captured immediately
        // without getting rate-limited.
        seq.store(2, Ordering::Release);
        view.tick();
        assert!(wait_for(
            || view.stats().frames_captured == 2,
            Duration::from_secs(2)
        ));
        let stats = view.stats();
        assert_eq!(stats.captures_rate_limited, 0);

        view.shutdown();
        wake.release();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_epoch_frame_is_not_broadcast_to_newly_attached_viewer() {
        let dir = scratch_dir("stale-epoch-bcast");
        let source: Arc<dyn Fn() -> Option<SourceFrame> + Send + Sync> = Arc::new(|| None);
        let view = LiveView::bind(
            &dir.join("v.sock"),
            LiveViewConfig::default(),
            (64, 64),
            1,
            source,
            Arc::new(TestWake::new()),
        )
        .expect("bind");
        let mut client = UnixStream::connect(view.socket_path()).expect("connect");
        subscribe_line(
            &mut client,
            "\"frames\":true,\"format\":\"png\",\"scale\":1.0,\"max_fps\":30,",
        );
        client
            .set_read_timeout(Some(Duration::from_millis(200)))
            .expect("timeout");
        assert_eq!(read_message(&mut client).expect("hello").0, TYPE_HELLO);
        assert!(wait_for(
            || view.has_subscribers() && view.attach_epoch().load(Ordering::Acquire) >= 1,
            Duration::from_secs(2)
        ));
        let current_epoch = view.attach_epoch().load(Ordering::Acquire);
        let stale_msg = frame_message(TYPE_FRAME, b"{\"seq\":1}\nSTALE");
        assert!(
            !view
                .inner
                .broadcast_frame_for_epoch(&stale_msg, current_epoch - 1),
            "stale-epoch frame must not be broadcast to newer attachment"
        );
        let fresh_msg = frame_message(TYPE_FRAME, b"{\"seq\":2}\nFRESH");
        assert!(
            view.inner
                .broadcast_frame_for_epoch(&fresh_msg, current_epoch),
            "current-epoch frame must be broadcast"
        );
        let (kind, payload) = read_message(&mut client).expect("fresh frame");
        assert_eq!(kind, TYPE_FRAME);
        assert_eq!(payload, b"{\"seq\":2}\nFRESH");

        view.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_touch_event_from_reply_maps_primary_and_secondary_edges() {
        for (action, expected_phase) in [
            (0_i64, Some("down")),
            (5_i64, Some("down")),
            ((1 << 8) | 5_i64, Some("down")),
            (1_i64, Some("up")),
            (6_i64, Some("up")),
            ((1 << 8) | 6_i64, Some("up")),
            (3_i64, Some("cancel")),
            (2_i64, None),
        ] {
            let reply = serde_json::json!({
                "ok": true,
                "cmd": "panel_touch",
                "action": action,
                "x": 120,
                "y": 240,
            });
            let ev = event_from_reply(&reply, true);
            match expected_phase {
                Some(phase) => {
                    let ev = ev.unwrap_or_else(|| panic!("expected event for action {action}"));
                    assert_eq!(ev["kind"], "action");
                    assert_eq!(ev["cmd"], "touch");
                    assert_eq!(ev["source"], "panel");
                    assert_eq!(ev["phase"], phase);
                }
                None => assert!(ev.is_none(), "action {action} should be omitted: {ev:?}"),
            }
        }

        let scroll = event_from_reply(
            &serde_json::json!({
                "ok": true,
                "cmd": "panel_touch",
                "action": 1,
                "x": 120,
                "y": 240,
                "gesture": "scroll",
            }),
            false,
        )
        .expect("scroll event");
        assert_eq!(scroll["gesture"], "scroll");

        let pinch = event_from_reply(
            &serde_json::json!({
                "ok": true,
                "cmd": "panel_touch",
                "action": 0,
                "x": 120,
                "y": 240,
                "gesture": "pinch",
            }),
            false,
        )
        .expect("pinch event");
        assert_eq!(pinch["gesture"], "pinch");

        let unknown = event_from_reply(
            &serde_json::json!({
                "ok": true,
                "cmd": "panel_touch",
                "action": 0,
                "x": 120,
                "y": 240,
                "gesture": "bogus",
            }),
            false,
        )
        .expect("unknown gesture omitted");
        assert!(unknown.get("gesture").is_none());
    }
