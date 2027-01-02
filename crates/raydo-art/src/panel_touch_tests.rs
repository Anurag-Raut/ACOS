    use super::*;
    use raydo_services::input_channel::{
        ACTION_CANCEL, ACTION_DOWN, ACTION_POINTER_DOWN, ACTION_POINTER_INDEX_SHIFT,
        ACTION_POINTER_UP, ACTION_UP, LoopbackConsumer, monotonic_nanos,
    };
    use raydo_services::window_session::input_dispatch::InputHost;
    use raydo_services::wms::WmsState;
    use raydo_wm::display::DEFAULT_INSETS_MODE;
    use raydo_wm::layers::TYPE_APPLICATION;

    const ACTIVITY: u64 = 0x6b01;
    const DIALOG: u64 = 0x6b02;

    fn pair(lost: &str, gained: &str) -> Option<(String, String)> {
        Some((lost.to_string(), gained.to_string()))
    }

    #[test]
    fn panel_touch_split_focus_retry_demotes_the_prior_gained_activity() {
        let mut pending = pair("A", "B");
        merge_split_focus_pending(&mut pending, pair("B", "A"), |_, _| true);
        assert_eq!(pending, pair("B", "A"));
    }

    #[test]
    fn panel_touch_split_focus_retry_kept_while_the_split_is_live() {
        let mut pending = pair("A", "B");
        merge_split_focus_pending(&mut pending, None, |_, _| true);
        assert_eq!(pending, pair("A", "B"));
    }

    #[test]
    fn panel_touch_split_focus_pending_dropped_after_split_exit() {
        let mut pending = pair("A", "B");
        merge_split_focus_pending(&mut pending, None, |_, _| false);
        assert_eq!(pending, None);
        let mut pending = pair("A", "B");
        merge_split_focus_pending(&mut pending, pair("C", "D"), |first, _| first != "A");
        assert_eq!(pending, pair("C", "D"));
    }

    fn host_with_dialog_over_activity() -> (
        InputHost,
        Arc<std::sync::Mutex<WmsState>>,
        LoopbackConsumer,
        LoopbackConsumer,
        (f32, f32),
        (f32, f32),
    ) {
        let stack = Arc::new(std::sync::Mutex::new(WmsState::new_with_insets(
            DEFAULT_INSETS_MODE,
        )));
        let (dialog_pt, activity_pt) = {
            let mut wms = stack.lock().expect("wms");
            let session = wms.allocate_session();
            let mut activity = raydo_wm::codec::LayoutParams::application("t", "activity");
            activity.type_ = TYPE_APPLICATION;
            activity.width = -1;
            activity.height = -1;
            wms.wm
                .add_to_display_as_user(session, raydo_parcel::BinderId(ACTIVITY), activity, 0)
                .expect("add activity");

            let mut dialog = raydo_wm::codec::LayoutParams::application("t", "dialog");
            dialog.type_ = TYPE_APPLICATION;
            dialog.flags = raydo_wm::layers::FLAG_NOT_TOUCH_MODAL;
            dialog.width = 600;
            dialog.height = 400;
            wms.wm
                .add_to_display_as_user(session, raydo_parcel::BinderId(DIALOG), dialog, 0)
                .expect("add dialog");

            let df = wms.wm.windows[&DIALOG].frame;
            let af = wms.wm.windows[&ACTIVITY].frame;
            (
                ((df.left + 20) as f32, (df.top + 20) as f32),
                ((af.left + 40) as f32, (af.bottom - 100) as f32),
            )
        };
        let host = InputHost::disabled().with_window_stack(Arc::clone(&stack));
        {
            let mut dispatch = host.state().lock().expect("input dispatch");
            dispatch
                .register_window(raydo_parcel::BinderId(ACTIVITY), "activity")
                .expect("register activity");
            dispatch
                .register_window(raydo_parcel::BinderId(DIALOG), "dialog")
                .expect("register dialog");
        }
        let dialog_fd = host
            .state()
            .lock()
            .expect("input dispatch")
            .duplicate_client_fd(raydo_parcel::BinderId(DIALOG))
            .expect("dialog fd");
        let activity_fd = host
            .state()
            .lock()
            .expect("input dispatch")
            .duplicate_client_fd(raydo_parcel::BinderId(ACTIVITY))
            .expect("activity fd");
        let mut dialog_guest = LoopbackConsumer::new(dialog_fd);
        let mut activity_guest = LoopbackConsumer::new(activity_fd);
        while dialog_guest.recv().expect("drain dialog").is_some() {}
        while activity_guest.recv().expect("drain activity").is_some() {}
        assert_eq!(
            host.touch_target(dialog_pt.0, dialog_pt.1)
                .expect("dialog hit")
                .token,
            raydo_parcel::BinderId(DIALOG)
        );
        assert_eq!(
            host.touch_target(activity_pt.0, activity_pt.1)
                .expect("activity hit")
                .token,
            raydo_parcel::BinderId(ACTIVITY)
        );
        (host, stack, dialog_guest, activity_guest, dialog_pt, activity_pt)
    }

    #[test]
    fn retried_up_after_ended_gesture_does_not_retarget_other_window_or_fail_off_window() {
        let (host, _stack, mut dialog_guest, mut activity_guest, dialog_pt, activity_pt) =
            host_with_dialog_over_activity();
        let mut state = PanelTouchState::default();
        let t0 = monotonic_nanos();

        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_DOWN,
                    t0,
                    t0,
                    &[(0, dialog_pt.0, dialog_pt.1)],
                    Duration::ZERO,
                )
                .expect("down"),
            PanelTouchOutcome::Dispatched
        );
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_UP,
                    t0,
                    t0 + 1_000,
                    &[(0, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("first up"),
            PanelTouchOutcome::Dispatched
        );
        // Drain the two expected events (DOWN + UP) from DIALOG.
        assert!(dialog_guest.recv().expect("dialog down").is_some());
        assert!(dialog_guest.recv().expect("dialog up").is_some());
        assert!(dialog_guest.recv().expect("dialog empty").is_none());
        assert!(activity_guest.recv().expect("activity empty").is_none());

        // Hub lost the reply to ACTION_UP and retries it over ACTIVITY coordinates:
        // must succeed idempotently as AlreadyEnded and deliver 0 events to ACTIVITY.
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_UP,
                    t0,
                    t0 + 2_000,
                    &[(0, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("retried up over activity"),
            PanelTouchOutcome::AlreadyEnded
        );
        // Same if retried at off-window coordinates (must not fail with NoTouchTarget).
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_CANCEL,
                    t0,
                    t0 + 3_000,
                    &[(0, -500.0, -500.0)],
                    Duration::ZERO,
                )
                .expect("retried cancel off-window"),
            PanelTouchOutcome::AlreadyEnded
        );
        assert!(
            dialog_guest.recv().expect("dialog still empty").is_none(),
            "retried release must not duplicate events on DIALOG"
        );
        assert!(
            activity_guest.recv().expect("activity still empty").is_none(),
            "retried release must never deliver an unpaired UP/CANCEL to ACTIVITY"
        );
    }

    #[test]
    fn retried_pointer_up_after_already_released_is_noop_without_retargeting() {
        let (host, _stack, mut dialog_guest, mut activity_guest, dialog_pt, activity_pt) =
            host_with_dialog_over_activity();
        let mut state = PanelTouchState::default();
        let t0 = monotonic_nanos();

        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_DOWN,
                    t0,
                    t0,
                    &[(0, dialog_pt.0, dialog_pt.1)],
                    Duration::ZERO,
                )
                .expect("down"),
            PanelTouchOutcome::Dispatched
        );
        let ptr_down_1 = ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT);
        let ptr_up_1 = ACTION_POINTER_UP | (1 << ACTION_POINTER_INDEX_SHIFT);
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ptr_down_1,
                    t0,
                    t0 + 1_000,
                    &[(0, dialog_pt.0, dialog_pt.1), (1, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("pointer down"),
            PanelTouchOutcome::Dispatched
        );
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ptr_up_1,
                    t0,
                    t0 + 2_000,
                    &[(0, dialog_pt.0, dialog_pt.1), (1, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("pointer up"),
            PanelTouchOutcome::Dispatched
        );
        // Drain DOWN, POINTER_DOWN, POINTER_UP on DIALOG.
        for _ in 0..3 {
            assert!(dialog_guest.recv().expect("dialog msg").is_some());
        }
        assert!(dialog_guest.recv().expect("dialog empty").is_none());

        // Retried POINTER_UP for wire_id 1 (already removed) must return AlreadyEnded
        // without duplicating an event or disturbing pointer 0's pin on DIALOG.
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ptr_up_1,
                    t0,
                    t0 + 3_000,
                    &[(0, dialog_pt.0, dialog_pt.1), (1, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("retried pointer up"),
            PanelTouchOutcome::AlreadyEnded
        );
        assert!(dialog_guest.recv().expect("no duplicate pointer up").is_none());
        assert!(activity_guest.recv().expect("activity untouched").is_none());

        // Pointer 0's final ACTION_UP still dispatches to pinned DIALOG.
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_UP,
                    t0,
                    t0 + 4_000,
                    &[(0, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("final up"),
            PanelTouchOutcome::Dispatched
        );
        assert!(dialog_guest.recv().expect("dialog final up").is_some());
        assert!(activity_guest.recv().expect("activity untouched").is_none());
    }

    #[test]
    fn release_after_pinned_target_closes_reports_target_closed_without_retargeting() {
        let (host, _stack, dialog_guest, mut activity_guest, dialog_pt, activity_pt) =
            host_with_dialog_over_activity();
        let mut state = PanelTouchState::default();
        let t0 = monotonic_nanos();

        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_DOWN,
                    t0,
                    t0,
                    &[(0, dialog_pt.0, dialog_pt.1)],
                    Duration::ZERO,
                )
                .expect("down"),
            PanelTouchOutcome::Dispatched
        );
        // Close DIALOG's input channel mid-gesture.
        drop(dialog_guest);
        host.state()
            .lock()
            .expect("input dispatch")
            .remove(raydo_parcel::BinderId(DIALOG));

        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_UP,
                    t0,
                    t0 + 1_000,
                    &[(0, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("release on closed dialog"),
            PanelTouchOutcome::TargetClosed
        );
        assert!(
            activity_guest.recv().expect("activity untouched").is_none(),
            "release after pinned target closed must never fall back to ACTIVITY"
        );
    }

    #[test]
    fn post_publish_pointer_down_ack_failure_reports_published_and_allows_compensating_release() {
        let (host, _stack, mut dialog_guest, mut activity_guest, dialog_pt, activity_pt) =
            host_with_dialog_over_activity();
        let mut state = PanelTouchState::default();
        let t0 = monotonic_nanos();

        // Pre-publish failure (off-window ACTION_DOWN) reports published: false.
        let pre_err = state
            .dispatch(
                &host,
                ACTION_DOWN,
                t0,
                t0,
                &[(0, -500.0, -500.0)],
                Duration::ZERO,
            )
            .expect_err("off-window down must fail");
        assert!(!pre_err.published, "pre-publish rejection must have published=false");
        assert!(state.active_pointers.is_empty());

        // Valid ACTION_DOWN on DIALOG.
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ACTION_DOWN,
                    t0,
                    t0 + 1_000,
                    &[(0, dialog_pt.0, dialog_pt.1)],
                    Duration::ZERO,
                )
                .expect("down"),
            PanelTouchOutcome::Dispatched
        );
        assert!(dialog_guest.recv().expect("dialog down").is_some());

        // Inject a malformed reply byte on DIALOG's channel so `collect` fails
        // AFTER ACTION_POINTER_DOWN for pointer 1 is already published to DIALOG.
        let malformed_fd = host
            .state()
            .lock()
            .expect("input dispatch")
            .duplicate_client_fd(raydo_parcel::BinderId(DIALOG))
            .expect("dialog raw fd");
        {
            use std::io::Write;
            let mut raw = std::fs::File::from(malformed_fd);
            raw.write_all(&[0xffu8; 4]).expect("inject malformed reply");
        }
        let ptr_down_1 = ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT);
        let ptr_up_1 = ACTION_POINTER_UP | (1 << ACTION_POINTER_INDEX_SHIFT);
        let post_err = state
            .dispatch(
                &host,
                ptr_down_1,
                t0,
                t0 + 2_000,
                &[(0, dialog_pt.0, dialog_pt.1), (1, activity_pt.0, activity_pt.1)],
                Duration::from_millis(50),
            )
            .expect_err("malformed ack must fail after publish");
        assert!(
            post_err.published,
            "post-publish ack failure must report published=true so hub compensates"
        );
        assert!(
            state.active_pointers.contains(&1),
            "published pointer 1 must stay tracked for compensating POINTER_UP"
        );
        // Verify DIALOG actually received ACTION_POINTER_DOWN.
        assert!(dialog_guest.recv().expect("dialog pointer down").is_some());

        // Hub's compensating ACTION_POINTER_UP dispatches to pinned DIALOG and clears pointer 1.
        assert_eq!(
            state
                .dispatch(
                    &host,
                    ptr_up_1,
                    t0,
                    t0 + 3_000,
                    &[(0, dialog_pt.0, dialog_pt.1), (1, activity_pt.0, activity_pt.1)],
                    Duration::ZERO,
                )
                .expect("compensating pointer up"),
            PanelTouchOutcome::Dispatched
        );
        assert!(!state.active_pointers.contains(&1));
        assert!(dialog_guest.recv().expect("dialog pointer up").is_some());
        assert!(activity_guest.recv().expect("activity untouched").is_none());
    }

    #[test]
    fn hit_point_pins_window_under_cursor_even_when_pointer_zero_starts_outside() {
        let (host, _stack, mut dialog_guest, mut activity_guest, dialog_pt, activity_pt) =
            host_with_dialog_over_activity();
        let mut state = PanelTouchState::default();
        let t0 = monotonic_nanos();

        // Pointer 0 starts over ACTIVITY (as in a wide zoom-out pinch whose cursor
        // is inside DIALOG), while `hit_point` is inside DIALOG.
        assert_eq!(
            state
                .dispatch_with_hit_point(
                    &host,
                    ACTION_DOWN,
                    t0,
                    t0,
                    &[(0, activity_pt.0, activity_pt.1)],
                    Some(dialog_pt),
                    Duration::ZERO,
                )
                .expect("down"),
            PanelTouchOutcome::Dispatched
        );
        let ptr_down_1 = ACTION_POINTER_DOWN | (1 << ACTION_POINTER_INDEX_SHIFT);
        assert_eq!(
            state
                .dispatch_with_hit_point(
                    &host,
                    ptr_down_1,
                    t0,
                    t0 + 1_000,
                    &[(0, activity_pt.0, activity_pt.1), (1, dialog_pt.0, dialog_pt.1)],
                    None,
                    Duration::ZERO,
                )
                .expect("pointer down"),
            PanelTouchOutcome::Dispatched
        );
        assert!(dialog_guest.recv().expect("dialog down").is_some());
        assert!(dialog_guest.recv().expect("dialog pointer down").is_some());
        assert!(
            activity_guest.recv().expect("activity untouched").is_none(),
            "gesture with cursor hit_point inside DIALOG must not hit ACTIVITY"
        );
    }

    #[test]
    fn resolve_keystore_env_handles_real_explicit_off_and_inherited() {
        use raydo_services::module::{ModuleConfig, ModuleSpec, Profile};
        use raydo_services::modules::keystore::MODULE_ID;

        let real = vec![ModuleSpec {
            id: MODULE_ID.to_string(),
            profile: Profile::Real,
            config: ModuleConfig::default(),
            auto: None,
        }];
        assert_eq!(resolve_keystore_env(&real, None).as_deref(), Some("on"));
        assert_eq!(
            resolve_keystore_env(&real, Some("off")).as_deref(),
            Some("on")
        );

        let off = vec![ModuleSpec {
            id: MODULE_ID.to_string(),
            profile: Profile::Off,
            config: ModuleConfig::default(),
            auto: None,
        }];
        assert_eq!(
            resolve_keystore_env(&off, Some("on")).as_deref(),
            Some("off")
        );
        assert_eq!(resolve_keystore_env(&off, None).as_deref(), Some("off"));

        // Omitting the module falls back to legacy RAYDO_ART_KEYSTORE if non-empty.
        assert_eq!(resolve_keystore_env(&[], None), None);
        assert_eq!(resolve_keystore_env(&[], Some("   ")), None);
        assert_eq!(
            resolve_keystore_env(&[], Some("on")).as_deref(),
            Some("on")
        );

        // Inherited enabling values reconcile into effective `security.keystore` = Real
        // before module attachment/reporting, while preserving explicit `off`.
        for val in ["on", "ON", "1", "software", " Software "] {
            let mut specs = Vec::new();
            reconcile_inherited_keystore_module(&mut specs, Some(val));
            assert_eq!(
                raydo_services::modules::keystore::requested_profile(&specs),
                Some(Profile::Real),
                "inherited={val:?} should reconcile to Profile::Real"
            );
        }
        // An inherited non-empty value that does not enable real (off, 0,
        // false or unknown) reconciles to explicit Profile::Off so the host
        // installs no lightweight first-use node, while blank/absent stays the
        // omitted default (normalized to `auto` in the zygote contract).
        for val in ["off", "0", "false", "garbage"] {
            let mut specs = Vec::new();
            reconcile_inherited_keystore_module(&mut specs, Some(val));
            assert_eq!(
                raydo_services::modules::keystore::requested_profile(&specs),
                Some(Profile::Off),
                "inherited={val:?} should reconcile to explicit off"
            );
        }
        for val in ["", "   "] {
            let mut specs = Vec::new();
            reconcile_inherited_keystore_module(&mut specs, Some(val));
            assert_eq!(
                raydo_services::modules::keystore::requested_profile(&specs),
                None,
                "inherited={val:?} should stay omitted default"
            );
        }
        let mut explicit_off = off.clone();
        reconcile_inherited_keystore_module(&mut explicit_off, Some("on"));
        assert_eq!(
            raydo_services::modules::keystore::requested_profile(&explicit_off),
            Some(Profile::Off),
            "explicit off override must survive inherited RAYDO_ART_KEYSTORE=on"
        );
    }

    #[test]
    fn base64_encode_handles_unicode_and_padding() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"a"), "YQ==");
        assert_eq!(base64_encode(b"ab"), "YWI=");
        assert_eq!(base64_encode(b"abc"), "YWJj");
        assert_eq!(base64_encode("腹立つ".as_bytes()), "6IW556uL44Gk");
        assert_eq!(base64_encode("café 🎉".as_bytes()), "Y2Fmw6kg8J+OiQ==");
    }

    #[test]
    fn masked_evidence_redacts_focused_and_password_field_text() {
        let mut doc = serde_json::json!({
            "steps": [
                {"cmd": "masked-input", "input_masked": true, "ok": true},
                {"cmd": "type_text", "tree": {"nodes": [
                    {"class": "android.widget.EditText", "bounds": "[0,0][100,100]",
                     "text": "PLAIN-SECRET", "hint": "", "content_desc": "",
                     "focused": true, "password": false},
                    {"class": "android.widget.EditText", "bounds": "[0,100][100,200]",
                     "text": "PASSWORD-SECRET", "hint": "", "content_desc": "",
                     "focused": false, "password": true},
                    {"class": "android.widget.TextView", "bounds": "[0,200][100,300]",
                     "text": "visible", "focused": false, "password": false}
                ]}}
            ]
        });
        redact_masked_fields(&mut doc);
        let text = serde_json::to_string(&doc).unwrap();
        assert!(!text.contains("PLAIN-SECRET"), "{text}");
        assert!(!text.contains("PASSWORD-SECRET"), "{text}");
        assert!(text.contains("[masked]"), "{text}");
        assert!(text.contains("visible"), "{text}");
    }

    #[test]
    fn parse_clear_text_line_reads_selected_and_empty() {
        let line = r#"RAYDOCLEARTEXT {"seq":3,"ok":false,"handled":false,"no_focused_editor":false,"selected":false,"empty":false,"error":"clear did not empty the field"}"#;
        let (seq, outcome) = parse_clear_text_line(line).expect("clear line");
        assert_eq!(seq, 3);
        assert!(!outcome.ok);
        assert!(!outcome.handled);
        assert!(!outcome.selected);
        assert!(!outcome.empty);
        assert_eq!(outcome.error.as_deref(), Some("clear did not empty the field"));
    }

    #[test]
    fn parse_commit_text_line_extracts_ok_and_failure_shapes() {
        assert_eq!(parse_commit_text_line("RAYDOPROBE {}"), None);
        let ok_line = r#"RAYDOCOMMITTEXT {"seq":7,"ok":true,"handled":true,"method":"input_connection","focus_class":"android.widget.EditText"}"#;
        assert_eq!(
            parse_commit_text_line(ok_line),
            Some((
                7,
                CommitTextOutcome {
                    ok: true,
                    handled: true,
                    no_focused_editor: false,
                    commit_attempted: false,
                    focus_class: Some("android.widget.EditText".to_string()),
                    error: None,
                }
            ))
        );
        let missing_line = r#"RAYDOCOMMITTEXT {"seq":8,"ok":false,"handled":false,"no_focused_editor":true,"error":"no focused view in active window"}"#;
        assert_eq!(
            parse_commit_text_line(missing_line),
            Some((
                8,
                CommitTextOutcome {
                    ok: false,
                    handled: false,
                    no_focused_editor: true,
                    commit_attempted: false,
                    focus_class: None,
                    error: Some("no focused view in active window".to_string()),
                }
            ))
        );
        let post_entry_throw = r#"RAYDOCOMMITTEXT {"seq":9,"ok":false,"handled":false,"no_focused_editor":false,"commit_attempted":true,"focus_class":"android.widget.EditText","error":"RuntimeException: boom"}"#;
        let (_, outcome) = parse_commit_text_line(post_entry_throw).expect("parse post-entry throw");
        assert!(outcome.commit_attempted);
        assert_eq!(
            classify_commit_text_outcome(9, outcome, 42),
            GuestCommitResult::Uncertain {
                code: "INPUT_UNAVAILABLE",
                reason: "RuntimeException: boom".to_string(),
            }
        );

        let pre_entry_throw = r#"RAYDOCOMMITTEXT {"seq":10,"ok":false,"handled":false,"no_focused_editor":false,"commit_attempted":false,"error":"windowViews failed"}"#;
        let (_, pre_outcome) =
            parse_commit_text_line(pre_entry_throw).expect("parse pre-entry throw");
        assert!(!pre_outcome.commit_attempted);
        assert_eq!(
            classify_commit_text_outcome(10, pre_outcome, 12),
            GuestCommitResult::Rejected {
                focus_class: None,
                error: "windowViews failed".to_string(),
            }
        );
    }

    #[test]
    fn write_fd_all_until_bounds_stalled_pipe_and_restores_flags() {
        let mut fds = [-1i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let (rfd, wfd) = (fds[0], fds[1]);
        let before_flags = unsafe { libc::fcntl(wfd, libc::F_GETFL) };
        assert_eq!(before_flags & libc::O_NONBLOCK, 0);

        // Already-expired deadline must fail before calling write(2) even on an empty pipe.
        let expired = write_fd_all_until(
            wfd,
            b"PROBE\n",
            Instant::now() - Duration::from_millis(1),
        )
        .expect_err("expired deadline must time out without writing");
        assert_eq!(expired.0, 0);
        assert_eq!(expired.1.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(unsafe { libc::fcntl(wfd, libc::F_GETFL) }, before_flags);

        // Normal small write succeeds immediately and leaves blocking flag intact.
        let small = format_commit_text_frame(1, "abc");
        write_fd_all_until(wfd, small.as_bytes(), Instant::now() + Duration::from_secs(1))
            .expect("small write fits in empty pipe");
        let after_small_flags = unsafe { libc::fcntl(wfd, libc::F_GETFL) };
        assert_eq!(after_small_flags, before_flags);

        // Oversized payload into a stalled pipe with no reader must time out near
        // the deadline instead of blocking indefinitely.
        let huge = vec![b'A'; 512 * 1024];
        let started = Instant::now();
        let err = write_fd_all_until(wfd, &huge, started + Duration::from_millis(80))
            .expect_err("stalled oversized write must time out");
        let elapsed = started.elapsed();
        assert!(err.0 > 0, "expected partial write before pipe filled");
        assert_eq!(err.1.kind(), std::io::ErrorKind::TimedOut);
        assert!(
            elapsed < Duration::from_secs(2),
            "bounded write exceeded deadline wildly: {elapsed:?}"
        );
        let after_timeout_flags = unsafe { libc::fcntl(wfd, libc::F_GETFL) };
        assert_eq!(after_timeout_flags, before_flags);

        unsafe {
            libc::close(rfd);
            libc::close(wfd);
        }
    }

    /// Mirrors `LaunchMain.java`'s `COMMIT_TEXT <seq> <b64_len> <b64> END` parser.
    fn parse_guest_commit_frame_line(line: &str) -> Option<(u64, String)> {
        let word = line.trim();
        if !word.to_ascii_uppercase().starts_with("COMMIT_TEXT") {
            return None;
        }
        let parts: Vec<&str> = word.split(' ').collect();
        if parts.len() != 5 || !parts[0].eq_ignore_ascii_case("COMMIT_TEXT") || parts[4] != "END" {
            return None;
        }
        let seq: u64 = parts[1].parse().ok()?;
        let expected_len: usize = parts[2].parse().ok()?;
        let b64 = parts[3];
        if b64.len() != expected_len {
            return None;
        }
        Some((seq, b64.to_string()))
    }

    #[test]
    fn partial_commit_text_timeout_discards_truncated_frame_and_preserves_next_commands() {
        use std::io::BufRead;
        use std::os::unix::io::FromRawFd;

        let mut fds = [-1i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let reader_file = unsafe { std::fs::File::from_raw_fd(fds[0]) };
        let writer_file = unsafe { std::fs::File::from_raw_fd(fds[1]) };
        let mut channel = GuestProbeChannel::fifo(writer_file);

        // 1. Write an oversized COMMIT_TEXT into a stalled pipe -> partial write + timeout.
        let oversized_text = "x".repeat(512 * 1024);
        let frame1 = format_commit_text_frame(1, &oversized_text);
        let err1 = channel
            .write_line_until(frame1.as_bytes(), Instant::now() + Duration::from_millis(80))
            .expect_err("stalled oversized COMMIT_TEXT must time out");
        assert!(err1.0, "partial write must report payload wrote_any=true");
        assert_eq!(err1.1.kind(), std::io::ErrorKind::TimedOut);
        assert!(channel.needs_resync, "partial write must arm resync marker");

        // 2. While the pipe is still full, a second attempt writes 0 bytes of payload
        //    (safe to classify as Unavailable) and keeps needs_resync armed.
        let frame2 = format_commit_text_frame(2, "never-sent");
        let err2 = channel
            .write_line_until(frame2.as_bytes(), Instant::now() + Duration::from_millis(40))
            .expect_err("still-full pipe must time out");
        assert!(!err2.0, "zero-byte payload failure must report wrote_any=false");
        assert_eq!(err2.1.kind(), std::io::ErrorKind::TimedOut);
        assert!(channel.needs_resync);

        // 3. Resume the reader (simulating a stalled guest control thread waking up).
        let reader_thread = std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(reader_file);
            let mut probes = 0usize;
            let mut commits: Vec<(u64, String)> = Vec::new();
            let mut discarded_commit_lines = 0usize;
            let mut line = String::new();
            loop {
                line.clear();
                let n = reader.read_line(&mut line).expect("read pipe");
                if n == 0 {
                    break;
                }
                let word = line.trim();
                if word.eq_ignore_ascii_case("PROBE") {
                    probes += 1;
                } else if word.to_ascii_uppercase().starts_with("COMMIT_TEXT") {
                    match parse_guest_commit_frame_line(word) {
                        Some(parsed) => commits.push(parsed),
                        None => discarded_commit_lines += 1,
                    }
                }
            }
            (probes, commits, discarded_commit_lines)
        });

        // 4. Send PROBE, then a real Unicode COMMIT_TEXT, then simulate a worst-case
        //    partial frame missing only '\n' followed by one more COMMIT_TEXT.
        channel
            .write_line_until(b"PROBE\n", Instant::now() + Duration::from_secs(2))
            .expect("PROBE after resync must succeed");
        assert!(!channel.needs_resync);

        let follow_up_text = "日本語 café 🎉";
        let frame3 = format_commit_text_frame(3, follow_up_text);
        channel
            .write_line_until(frame3.as_bytes(), Instant::now() + Duration::from_secs(2))
            .expect("follow-up COMMIT_TEXT must succeed");

        // Boundary case: partial frame stopped right before '\n' (has full "END").
        let almost_complete = format_commit_text_frame(4, "must-not-commit");
        let without_nl = almost_complete.strip_suffix('\n').unwrap();
        write_fd_all_until(
            channel.as_raw_fd(),
            without_nl.as_bytes(),
            Instant::now() + Duration::from_secs(1),
        )
        .expect("write boundary partial frame");
        channel.needs_resync = true;

        let frame5 = format_commit_text_frame(5, "after-boundary");
        channel
            .write_line_until(frame5.as_bytes(), Instant::now() + Duration::from_secs(2))
            .expect("COMMIT_TEXT after boundary partial frame must succeed");
        assert!(!channel.needs_resync);

        drop(channel);
        let (probes, commits, discarded) = reader_thread.join().expect("reader thread");
        assert_eq!(probes, 1, "PROBE must arrive intact after partial frame resync");
        assert_eq!(
            discarded, 2,
            "both truncated COMMIT_TEXT frames (seq 1 and boundary seq 4) must be discarded"
        );
        assert_eq!(
            commits,
            vec![
                (3, base64_encode(follow_up_text.as_bytes())),
                (5, base64_encode(b"after-boundary")),
            ],
            "only intact subsequent COMMIT_TEXT frames may reach the editor"
        );
    }
