    use super::*;

    /// REL3H2: the guest and the verifier must name the same settle reason. The
    /// verifier reads it to refuse an end-of-list inference from a gesture the
    /// app never consumed; `acos-art` cannot depend on `acos-protocol` (it is the
    /// guest side of the wire), so the two literals are pinned equal here - in
    /// the one crate that sees both.
    #[test]
    fn metro5_dev_menu_needs_a_route_that_confirms_it() {
        let unconfirmed = |handled, metro| {
            react_native_dev_menu_result(handled, metro)
                .expect_err("no route confirmed the menu")
                .to_protocol_error()
        };
        let unknown = || Some(Ok(RnApps::Unknown("1 older client ids were not probed".into())));
        for metro in [None, Some(Ok(RnApps::Counted(0))), unknown(), Some(Err("refused".to_string()))] {
            let error = unconfirmed(Some(false), metro.clone());
            assert_eq!(error.code, acos_protocol::ErrorCode::UnsupportedRn);
            assert!(error.message.contains("not confirmed"), "{}", error.message);
            assert_eq!(unconfirmed(None, metro).code, acos_protocol::ErrorCode::Timeout);
        }
        let key = react_native_dev_menu_result(Some(true), Some(Err("refused".into()))).unwrap();
        assert_eq!(key["handled"], true);
        assert_eq!(key["metro_dev_menu"]["error"], "refused");
        let error = unconfirmed(Some(false), unknown());
        assert!(error.message.contains("not probed"), "{}", error.message);
        assert!(!error.message.contains("\"apps_connected\":0"), "{}", error.message);
        let key = react_native_dev_menu_result(Some(true), unknown()).unwrap();
        assert!(key["metro_dev_menu"]["apps_connected"].is_null());
        assert_eq!(key["metro_dev_menu"]["probe_incomplete"], "1 older client ids were not probed");
        let metro = react_native_dev_menu_result(Some(false), Some(Ok(RnApps::Counted(1)))).unwrap();
        assert_eq!(metro["handled"], false);
        assert_eq!(metro["metro_dev_menu"]["apps_connected"], 1);
    }

    #[test]
    fn metro5_react_native_reload_never_passes_without_a_receiver() {
        let ok = react_native_reload_result(
            "p",
            &serde_json::json!({"ok": true, "action": "p.RELOAD_APP_ACTION", "receivers": 1}),
        )
        .unwrap();
        assert_eq!(ok["receivers"], 1);
        assert_eq!(ok["broadcast"], "p.RELOAD_APP_ACTION");
        let none = react_native_reload_result("p", &serde_json::json!({"ok": true, "receivers": 0}))
            .unwrap_err();
        assert_eq!(none.to_protocol_error().code, ErrorCode::UnsupportedRn);
        let refused = react_native_reload_result(
            "p",
            &serde_json::json!({"ok": false, "error": "rn_reload needs a string `package`"}),
        )
        .unwrap_err();
        assert!(refused.to_protocol_error().message.contains("needs a string"));
    }

    #[test]
    fn the_unhandled_input_settle_reason_is_one_string() {
        assert_eq!(
            acos_art::launch::SETTLE_UNHANDLED_INPUT,
            acos_protocol::SETTLE_UNHANDLED_INPUT_REASON,
            "a renamed settle reason would silently stop the end-of-list refusal"
        );
    }

    /// REL3A: a capture is pixel evidence and may never be bound by a content
    /// settle record. The refusal is the same fail-closed reason the pixel
    /// assertions use (`content_settle_pixel`), with no frame handed back.
    #[test]
    fn a_content_settled_frame_is_refused_as_capture_evidence() {
        let content = serde_json::json!({
            "mode": "content",
            "settled": true,
            "window_ms": 300,
            "traversals": 3,
            "pixel_evidence": false,
        });
        let error = content_capture_refusal(Some(&content)).expect("content is refused");
        let protocol = error.to_protocol_error();
        assert_eq!(protocol.code, ErrorCode::UnsupportedAssertion);
        let details = protocol.details.expect("details");
        assert_eq!(details["reason"], "content_settle_pixel");
        assert_eq!(details["pixel_evidence"], false);
        assert_eq!(details["settle"]["mode"], "content");

        // Strict and absent records are not refused.
        let strict = serde_json::json!({"mode": "strict", "settled": true});
        assert!(content_capture_refusal(Some(&strict)).is_none());
        assert!(content_capture_refusal(None).is_none());
    }

    /// A window record for the settle rule: `(id, label, z, bounds, touchable)`.
    fn window(
        id: &str,
        label: &str,
        z: i64,
        bounds: (i32, i32, i32, i32),
        touchable: bool,
    ) -> acos_protocol::ui::WindowInfo {
        let mut window = acos_protocol::ui::WindowInfo::new(z);
        window.id = id.to_string();
        window.label = label.to_string();
        window.bounds = Some(acos_protocol::ui::Bounds::new(
            bounds.0, bounds.1, bounds.2, bounds.3,
        ));
        window.touchable = touchable;
        window
    }

    fn tap_at(x: i32, y: i32) -> serde_json::Value {
        serde_json::json!({"cmd": "tap", "x": x, "y": y})
    }

    fn detached_timeout() -> serde_json::Value {
        serde_json::json!({
            "mode": "strict",
            "settled": false,
            "bound": "timeout",
            "reason": "detached",
            "ack_ms": 5,
        })
    }

    fn delivered(handled: bool) -> InputDelivery {
        // MERGE040A: REL3E/REL3I3 widened `InputDelivery` (the app window's own
        // answer, its published/acked counts and the host's window-removal
        // record). SYSUI3A's settle-rule tests only care about the ack and the
        // settle block, so the added facts are spelled out here rather than
        // defaulted: one ack, published, and no window removal unless a test
        // sets it.
        InputDelivery {
            delivered: true,
            visual_change: false,
            handled: Some(handled),
            published: 1,
            acks: vec![InputAck {
                seq: 1,
                handled,
                latency_us: Some(3000),
            }],
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: Some(detached_timeout()),
        }
    }

    /// SYSUI3A: the shade's row tap. The tapped window (the shade, top-most and
    /// touchable at the point) is gone from the observation the tap completed,
    /// the gesture was delivered and handled: the settle becomes the handled
    /// `window-removed` record instead of a timeout.
    #[test]
    fn a_tap_that_closed_the_window_it_landed_on_is_handled() {
        let before = vec![
            window("w-app", "app", 0, (0, 0, 1080, 2400), true),
            window("w-shade", "shade", 1, (0, 0, 1080, 2400), true),
        ];
        let after = vec![window("w-app", "app", 0, (0, 0, 1080, 2400), true)];
        let handled = removed_window_handled(
            &tap_at(500, 700),
            Some(&detached_timeout()),
            &before,
            Some(&delivered(true)),
            Some(&after),
        )
        .expect("a delivered tap that removed the window it landed on is handled");
        assert_eq!(handled["bound"], "window-removed");
        assert_eq!(handled["handled"], "window-removed");
        assert_eq!(handled["handled_window"], "w-shade");
        assert_eq!(handled["handled_window_label"], "shade");
        // The step is not a settle timeout any more: the executor's gate reads
        // exactly this predicate.
        assert!(timed_out_settle(Some(&handled)).is_none());
    }

    /// The negative the orchestrator asked for: **a window that vanishes without
    /// any input delivered is still not a pass**. No acks, a refused gesture, and
    /// the host's own `delivered: false` all keep the guest's timeout.
    #[test]
    fn a_window_that_vanishes_without_a_delivered_gesture_stays_a_timeout() {
        let before = vec![window("w-shade", "shade", 1, (0, 0, 1080, 2400), true)];
        let after = vec![window("w-app", "app", 0, (0, 0, 1080, 2400), true)];
        // Nothing was delivered at all.
        let mut undelivered = delivered(true);
        undelivered.delivered = false;
        assert!(
            removed_window_handled(
                &tap_at(500, 700),
                Some(&detached_timeout()),
                &before,
                Some(&undelivered),
                Some(&after)
            )
            .is_none(),
            "a window removal nobody interacted with is not evidence"
        );
        // Delivered, but the guest never handled it.
        assert!(
            removed_window_handled(
                &tap_at(500, 700),
                Some(&detached_timeout()),
                &before,
                Some(&delivered(false)),
                Some(&after)
            )
            .is_none(),
            "an unhandled gesture is not a handled window removal"
        );
        // No input record at all (the window vanished between two observations).
        assert!(
            removed_window_handled(
                &tap_at(500, 700),
                Some(&detached_timeout()),
                &before,
                None,
                Some(&after)
            )
            .is_none()
        );
        // And an untouched settle stays untouched.
        assert!(timed_out_settle(Some(&detached_timeout())).is_some());
    }

    /// The removal must be *the tapped* window: a tap beside an overlay does not
    /// let an unrelated window's disappearance pass as its effect, and a timeout
    /// with any other reason is none of this rule's business.
    #[test]
    fn only_the_tapped_window_going_away_counts() {
        let before = vec![
            window("w-app", "app", 0, (0, 0, 1080, 2400), true),
            window("w-dialog", "dialog", 1, (100, 100, 500, 500), true),
        ];
        // The point is outside the dialog: the app window is the target and it is
        // still there (only the dialog closed) - not this tap's removal.
        let after = vec![window("w-app", "app", 0, (0, 0, 1080, 2400), true)];
        assert!(
            removed_window_handled(
                &tap_at(900, 2000),
                Some(&detached_timeout()),
                &before,
                Some(&delivered(true)),
                Some(&after)
            )
            .is_none(),
            "the tapped window (the app) did not go away"
        );
        // A non-touchable window is never the input target.
        let before = vec![window("w-top", "overlay", 2, (0, 0, 1080, 2400), false)];
        assert!(
            removed_window_handled(
                &tap_at(500, 700),
                Some(&detached_timeout()),
                &before,
                Some(&delivered(true)),
                Some(&after)
            )
            .is_none()
        );
        // A settle timeout whose reason is not `detached` is still handled when
        // the tapped window really went away (the shade reports
        // `no-draw-after-action` once the closed window leaves nothing newer to
        // draw); the reason is copied, not rewritten.
        let mut other = detached_timeout();
        other["reason"] = serde_json::json!("no-draw-after-action");
        let handled = removed_window_handled(
            &tap_at(500, 700),
            Some(&other),
            &[window("w-shade", "shade", 1, (0, 0, 1080, 2400), true)],
            Some(&delivered(true)),
            Some(&after),
        )
        .expect("a removed tapped window is handled whatever the settle reason");
        assert_eq!(handled["reason"], "no-draw-after-action");
        // ... but an untouched window with any reason is still a timeout.
        assert!(
            removed_window_handled(
                &tap_at(500, 700),
                Some(&other),
                &[window("w-app", "app", 0, (0, 0, 1080, 2400), true)],
                Some(&delivered(true)),
                Some(&after)
            )
            .is_none()
        );
        // "Everything vanished" is never a handled tap.
        assert!(
            removed_window_handled(
                &tap_at(500, 700),
                Some(&detached_timeout()),
                &[window("w-shade", "shade", 1, (0, 0, 1080, 2400), true)],
                Some(&delivered(true)),
                Some(&Vec::new())
            )
            .is_none()
        );
        // A non-tap command is not affected by this rule.
        assert!(
            removed_window_handled(
                &serde_json::json!({"cmd": "type_text", "text": "hi"}),
                Some(&detached_timeout()),
                &[window("w-shade", "shade", 1, (0, 0, 1080, 2400), true)],
                Some(&delivered(true)),
                Some(&Vec::new())
            )
            .is_none()
        );
    }

    /// G3c: the launch first-frame predicate must reject the *window skeleton*
    /// (decor + `action_bar_root` + `content` + an empty app root, no text) and
    /// must never touch a mounted screen — including a small, text-free one.
    #[test]
    fn the_launch_first_frame_predicate_only_rejects_an_unmounted_skeleton() {
        use acos_protocol::ui::Bounds;
        let node = |class: &str, children: Vec<UiNode>| {
            let mut node = UiNode::new("n", class, Bounds::new(0, 0, 1080, 2209));
            node.children = children;
            node
        };
        let tree = |nodes: Vec<UiNode>| {
            UiTree::new(
                FrameMeta::new(1, "t", "c", 1080, 2400, 420, "h", true),
                "com.refapp",
                nodes,
            )
        };
        // RefApp's measured unmounted skeleton: 10 nodes, no text anywhere.
        let app_root = node("android.widget.FrameLayout", vec![]);
        let content = node("android.widget.FrameLayout", vec![app_root.clone()]);
        let action_bar_root = node(
            "android.widget.LinearLayout",
            vec![content, node("android.view.ViewStub", vec![])],
        );
        let mut skeleton = vec![node(
            "com.android.internal.policy.DecorView",
            vec![action_bar_root],
        )];
        for _ in 0..5 {
            skeleton.push(node("android.view.ViewStub", vec![]));
        }
        assert!(
            first_frame_is_unmounted(&tree(skeleton.clone())),
            "a 10-node, text-free window skeleton is not app content"
        );
        assert!(
            first_frame_is_bare_skeleton(&tree(skeleton.clone())),
            "and a frame that never grows past it is a placeholder"
        );

        // The same skeleton with one app text (the painted welcome screen) is
        // content: it must never be delayed or labelled as a placeholder.
        let mut painted = skeleton.clone();
        painted[0].children[0].children[0].children[0].text = "Set up RefApp".to_string();
        assert!(!first_frame_is_unmounted(&tree(painted)));

        // A content description or an editor hint counts too.
        let mut described = skeleton.clone();
        described[0].children[0].children[0].children[0].content_desc = "Skip".to_string();
        assert!(!first_frame_is_unmounted(&tree(described)));
        let mut hinted = skeleton.clone();
        hinted[0].children[0].children[0].children[0].hint = "Search".to_string();
        assert!(!first_frame_is_unmounted(&tree(hinted)));

        // A big, text-free tree is a mounted screen (canvas/custom views): the
        // node budget alone must not make it a placeholder.
        let wide = vec![node(
            "android.widget.FrameLayout",
            (0..FIRST_FRAME_SKELETON_MAX_NODES)
                .map(|_| node("android.view.View", vec![]))
                .collect(),
        )];
        assert!(!first_frame_is_unmounted(&tree(wide.clone())));
        // ... and it is never labelled a placeholder either (it is bigger than
        // the bare skeleton), so a text-free canvas screen keeps its meaning.
        assert!(!first_frame_is_bare_skeleton(&tree(wide)));
        // An empty tree (no windows yet) is a skeleton, not content.
        assert!(first_frame_is_unmounted(&tree(vec![])));
    }

    /// SE2c: a content-settled launch publishes the **content-settled** tree, so
    /// its `first_frame` evidence must describe that tree, not the fast
    /// pre-settle probe it was built from.
    ///
    /// Before the fix `ensure_launch_tree` handed the pre-settle skeleton tree
    /// back in the launch reply (and the report stayed a skeleton report), so the
    /// reply's tree and its `first_frame.nodes`/`placeholder` described two
    /// different traversals.
    #[test]
    fn a_content_launch_report_describes_the_tree_the_reply_publishes() {
        use acos_protocol::ui::Bounds;
        let node = |class: &str, children: Vec<UiNode>| {
            let mut node = UiNode::new("n", class, Bounds::new(0, 0, 1080, 2209));
            node.children = children;
            node
        };
        let tree = |nodes: Vec<UiNode>| {
            UiTree::new(
                FrameMeta::new(1, "t", "c", 1080, 2400, 420, "h", true),
                "com.refapp",
                nodes,
            )
        };
        // The window skeleton the fast launch bind sees before the app mounts.
        let skeleton = tree(vec![node("com.android.internal.policy.DecorView", vec![])]);
        let report = FirstFrameReport {
            traversals: 1,
            settled: true,
            bound: Some("probe-fresh".into()),
            frame_block: None,
            nodes: ui_tree_node_count(&skeleton.nodes),
            placeholder: first_frame_is_bare_skeleton(&skeleton),
            ..FirstFrameReport::default()
        };
        assert!(report.placeholder, "the pre-settle probe is a placeholder");
        assert_eq!(report.nodes, 1);

        // The content-settled tree the reply actually carries.
        let mut painted = node("com.android.internal.policy.DecorView", vec![]);
        painted.text = "Set up RefApp".to_string();
        painted.children = vec![node("android.widget.FrameLayout", vec![])];
        let settled = tree(vec![painted]);
        let report = report.describes_tree(&settled);
        assert!(
            !report.placeholder,
            "the published content tree is not a placeholder"
        );
        assert_eq!(report.nodes, ui_tree_node_count(&settled.nodes));
        assert_eq!(report.nodes, 2);
    }

    /// FB2c item 1: the placeholder verdict is frame evidence, not a node count.
    ///
    /// A synthetic window skeleton whose pixels **change** (a text-free mounted
    /// screen) is a pass with a `placeholder_suspect` warning; the same tree whose
    /// frame never moves is the placeholder. A content tree is neither.
    #[test]
    fn the_placeholder_verdict_needs_frame_evidence_not_a_node_count() {
        use acos_protocol::ui::Bounds;
        let node = |class: &str, children: Vec<UiNode>| {
            let mut node = UiNode::new("n", class, Bounds::new(0, 0, 1080, 2209));
            node.children = children;
            node
        };
        let tree = |nodes: Vec<UiNode>| {
            UiTree::new(
                FrameMeta::new(1, "t", "c", 1080, 2400, 420, "h", true),
                "com.refapp",
                nodes,
            )
        };
        let app_root = node("android.widget.FrameLayout", vec![]);
        let content = node("android.widget.FrameLayout", vec![app_root]);
        let skeleton = vec![node(
            "com.android.internal.policy.DecorView",
            vec![node(
                "android.widget.LinearLayout",
                vec![content, node("android.view.ViewStub", vec![])],
            )],
        )];
        let identity = |seq: u64, md5: &str| FrameIdentity {
            seq: Some(seq),
            frame_number: Some(seq),
            app_pixels: Some(md5.to_string()),
        };
        // GATEFIX (F1): a placeholder verdict also needs the wait to have
        // observed the skeleton for the whole content window, so the evidence of
        // a wait that actually ran carries `window_spent: true`.
        let evidence = |before: &FrameIdentity, after: &FrameIdentity| {
            frame_evidence(before, after, 2, true)
        };

        // Skeleton, same pixels, no newer frame: the placeholder.
        let still = evidence(&identity(1, "aa"), &identity(1, "aa"));
        assert_eq!(
            first_frame_placeholder_verdict(&tree(skeleton.clone()), &still),
            (true, false),
            "a skeleton that nothing moved is the placeholder"
        );
        // Skeleton, same pixels but a republished frame: the pixels decide, so it
        // is still the placeholder (the launcher re-published the window).
        let republished = evidence(&identity(1, "aa"), &identity(2, "aa"));
        assert_eq!(
            first_frame_placeholder_verdict(&tree(skeleton.clone()), &republished),
            (true, false)
        );
        // Skeleton, changed pixels: a text-free mounted screen — pass + suspect.
        let animating = evidence(&identity(1, "aa"), &identity(2, "bb"));
        assert_eq!(
            first_frame_placeholder_verdict(&tree(skeleton.clone()), &animating),
            (false, true),
            "changing pixels are the app's frame, never a blocked verdict"
        );
        // No comparable digest: the frame identity decides.
        let no_digest_moved = evidence(
            &FrameIdentity {
                seq: Some(1),
                frame_number: Some(1),
                app_pixels: None,
            },
            &FrameIdentity {
                seq: Some(2),
                frame_number: Some(2),
                app_pixels: None,
            },
        );
        assert_eq!(
            first_frame_placeholder_verdict(&tree(skeleton.clone()), &no_digest_moved),
            (false, true)
        );
        let no_digest_still = evidence(
            &FrameIdentity {
                seq: Some(1),
                frame_number: Some(1),
                app_pixels: None,
            },
            &FrameIdentity {
                seq: Some(1),
                frame_number: Some(1),
                app_pixels: None,
            },
        );
        assert_eq!(
            first_frame_placeholder_verdict(&tree(skeleton.clone()), &no_digest_still),
            (true, false)
        );
        // Content is never a placeholder, whatever the pixels did.
        let mut painted = skeleton.clone();
        painted[0].children[0].children[0].text = "Set up RefApp".to_string();
        assert_eq!(
            first_frame_placeholder_verdict(&tree(painted), &still),
            (false, false)
        );
        // GATEFIX (F1): the same unchanged skeleton observed for less than the
        // window is NOT a placeholder. A launch may only claim that the app never
        // mounted after the app had the whole `ACOS_ART_FIRST_FRAME_MS` window to
        // mount; eight cached samples in ~0 ms are not that evidence.
        let premature = frame_evidence(&identity(1, "aa"), &identity(1, "aa"), 8, false);
        assert_eq!(
            first_frame_placeholder_verdict(&tree(skeleton.clone()), &premature),
            (false, false),
            "an unproven skeleton is neither a placeholder nor a pass"
        );
        // …and moving pixels are still the app's frame, window or not.
        let animating_early = frame_evidence(&identity(1, "aa"), &identity(2, "bb"), 2, false);
        assert_eq!(
            first_frame_placeholder_verdict(&tree(skeleton.clone()), &animating_early),
            (false, true)
        );
    }

    #[test]
    fn art_capabilities_name_the_protocol_gaps() {
        let caps = SessionCapabilities {
            launch: true,
            tree: true,
            screenshot: true,
            tap: true,
            tap_text: true,
            swipe: true,
            type_text: true,
            key: true,
            rotate: true,
            reset: true,
            close: true,
            logs: true,
            environment: true,
            // Fatal guest log entries (ART LOG(FATAL)/CHECK/abort_message and
            // the JVM's `FATAL EXCEPTION` line) are a real crash signature.
            crash_reports: true,
            // ADR-0029 item 4: the launcher's peer thread owns the module
            // registry, so `service_ctl` is a command.
            services: true,
        };
        assert!(caps.missing().is_empty());
        let protocol = caps.to_protocol();
        assert!(protocol.logs && protocol.reset);
        assert!(protocol.environment && protocol.crash_reports);
    }

    #[test]
    fn log_snapshot_maps_absolute_ordinals_not_array_indices() {
        // The sink drops oldest first, so `total` (5) is larger than `kept` (2).
        let reply = serde_json::json!({
            "ok": true, "cmd": "logs", "total": 5, "kept": 2, "dropped": 3,
            "entries": [
                {"prio": 4, "tag": "AcosForm", "message": "onCreate"},
                {"prio": 5, "tag": "AcosForm", "message": "onResume"}
            ]
        });
        let all = log_records_from_reply(&reply, 0, 7, 0);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].seq, 4, "first retained entry keeps its ordinal");
        assert_eq!(all[1].seq, 5);
        assert_eq!(all[0].level, LogLevel::Info);
        assert_eq!(all[1].level, LogLevel::Warn);
        assert_eq!(all[0].tag, "AcosForm");
        assert_eq!(all[0].timestamp_ms, 7);
        // A cursor inside the retained window returns only the newer records.
        let newer = log_records_from_reply(&reply, 4, 7, 0);
        assert_eq!(newer.len(), 1);
        assert_eq!(newer[0].message, "onResume");
        // Nothing new is an empty list, never a re-delivery.
        assert!(log_records_from_reply(&reply, 5, 7, 0).is_empty());
        // An empty snapshot is valid (no logs yet).
        let empty = serde_json::json!({"total": 0, "entries": []});
        assert!(log_records_from_reply(&empty, 0, 7, 0).is_empty());
    }

    #[test]
    fn log_snapshot_keeps_each_entrys_own_capture_time() {
        // FLAKEFIX2: the column was the host read time of the whole snapshot, so
        // one flush gave every line of a session step the same timestamp.
        let reply = serde_json::json!({
            "ok": true, "cmd": "logs", "total": 3, "kept": 3, "dropped": 0,
            "entries": [
                {"prio": 4, "tag": "a", "message": "one", "ts_ms": 1000},
                {"prio": 4, "tag": "a", "message": "two", "ts_ms": 1042},
                {"prio": 4, "tag": "a", "message": "old sink, no stamp"}
            ]
        });
        let all = log_records_from_reply(&reply, 0, 7, 0);
        assert_eq!(all[0].timestamp_ms, 1000);
        assert_eq!(all[1].timestamp_ms, 1042);
        assert_eq!(all[2].timestamp_ms, 7, "an unstamped entry falls back to the read time");
    }

    #[test]
    fn probe_input_offset_reads_the_window_origin_from_the_tree_envelope() {
        // The probe wraps nodes in `{"nodes": [...]}`; the value is
        // window-local and `bounds_on_screen` adds the status-bar inset.
        let tree = serde_json::json!({
            "nodes": [{
                "class": "android.widget.FrameLayout",
                "id": "",
                "bounds": "[0,0][1080,2209]",
                "bounds_on_screen": "[0,128][1080,2337]",
                "children": [{
                    "class": "android.widget.TextView",
                    "id": "count",
                    "bounds": "[42,189][63,240]",
                    "bounds_on_screen": "[42,317][63,368]"
                }]
            }]
        });
        assert_eq!(probe_input_offset(&tree), Some((0, 128)));
        // A probe without `bounds_on_screen` has no measured offset.
        let legacy = serde_json::json!({
            "nodes": [{"class": "android.view.View", "bounds": "[0,0][10,10]"}]
        });
        assert_eq!(probe_input_offset(&legacy), None);
    }

    #[test]
    fn per_window_offsets_map_a_dialog_tap_into_the_dialog_window() {
        // The W36 measurement: Activity window at screen offset `[0,128]`, the
        // AlertDialog's frame at `[152,976]`. Each node carries its `window`
        // label; `bounds` is local to that window.
        let tree = serde_json::json!({
            "nodes": [{
                "class": "android.widget.FrameLayout",
                "window": "main",
                "bounds": "[0,0][1080,2209]",
                "bounds_on_screen": "[0,128][1080,2337]",
                "children": [{
                    "class": "android.widget.TextView",
                    "id": "count",
                    "window": "main",
                    "bounds": "[42,189][63,240]",
                    "bounds_on_screen": "[42,317][63,368]"
                }]
            }, {
                "class": "android.widget.FrameLayout",
                "window": "window-2#1",
                "bounds": "[0,0][720,480]",
                "bounds_on_screen": "[152,976][872,1456]",
                "children": [{
                    "class": "android.widget.Button",
                    "id": "button1",
                    "window": "window-2#1",
                    "bounds": "[534,318][702,460]",
                    "bounds_on_screen": "[686,1294][854,1436]"
                }]
            }]
        });
        let offsets = probe_window_offsets(&tree);
        assert_eq!(offsets.get("main"), Some(&(0, 128)));
        assert_eq!(offsets.get("window-2#1"), Some(&(152, 976)));
        assert_eq!(probe_input_offset(&tree), Some((0, 128)));

        // Screen point of the dialog's OK button -> dialog-local point that the
        // dialog's own InputChannel receives, not a point offset by `[0,128]`.
        let ok_center_screen = (770, 1365);
        let (dx, dy) = offset_for_window(&offsets, (0, 128), "window-2#1");
        assert_eq!(
            (ok_center_screen.0 - dx, ok_center_screen.1 - dy),
            (618, 389)
        );
        // The Activity's button keeps the Activity origin.
        let (dx, dy) = offset_for_window(&offsets, (0, 128), "main");
        assert_eq!((540 - dx, 1290 - dy), (540, 1162));
        // An explicit screen point (no label) and an unknown label fall back to
        // the first window, never to a guessed dialog origin.
        assert_eq!(offset_for_window(&offsets, (0, 128), ""), (0, 128));
        assert_eq!(offset_for_window(&offsets, (0, 128), "gone"), (0, 128));
    }

    /// A fake `acos-art` that speaks just enough of the interactive protocol to
    /// prove `reset` really starts a new guest. Each process restarts its own
    /// frame sequence at 1 and reports one log line, so a reset that reused the
    /// old guest would be visible as a non-advancing engine sequence.
    pub(crate) fn fake_art_binary(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art.sh");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("seq=0\n");
        // P9: every command the engine sends is appended here, so a test can
        // assert the *request* shape (`settle`, `pixels`), not just the reply.
        body.push_str(&format!("requests='{}/requests.log'\n", dir.display()));
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  printf '%s\\n' \"$line\" >> \"$requests\"\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        body.push_str(&format!(
            "      echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Counter\",\"children\":[]}}]}}}}'\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"logs\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"logs\",\"total\":1,\"kept\":1,\"dropped\":0,\"entries\":[{\"prio\":4,\"tag\":\"AcosTest\",\"message\":\"onCreate\"}]}'\n");
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"ctl\"'*)\n");
        body.push_str("      case \"$line\" in\n");
        body.push_str("        *'\"module\":\"intents\"'*'\"op\":\"list\"'*|*'\"op\":\"list\"'*'\"module\":\"intents\"'*)\n");
        body.push_str("          echo '{\"ok\":true,\"cmd\":\"ctl\",\"module\":\"intents\",\"op\":\"list\",\"captures\":[]}'\n");
        body.push_str("          ;;\n");
        body.push_str("        *)\n");
        body.push_str("          echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n");
        body.push_str("          ;;\n");
        body.push_str("      esac\n");
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str("      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n");
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acos-art-reset-{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// P9: `settle:"fast"` on launch/reset must reach acos-art as a **tree-only
    /// fast request** (`settle:fast`, `pixels:false`) and `strict` must keep the
    /// unchanged request shape (strict, capture by launcher default).
    #[test]
    fn launch_and_reset_bind_forward_the_settle_mode_and_pixel_choice() {
        let dir = scratch_dir("launch-bind");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let requests = dir.join("requests.log");

        // A fresh session has no bound tree: fast binds one from the probe.
        session
            .ensure_launch_tree("fast", false)
            .expect("fast bind");
        let first = std::fs::read_to_string(&requests).unwrap();
        assert!(
            first.contains("\"settle\":\"fast\""),
            "fast launch must ask for the fast tree: {first}"
        );
        assert!(
            first.contains("\"pixels\":false"),
            "fast launch must be pixel-free: {first}"
        );
        let _ = std::fs::remove_file(&requests);

        session.set_reset_bind("strict", true, None);
        session.reset(ResetScope::Task).expect("strict reset");
        let strict = std::fs::read_to_string(&requests).unwrap();
        assert!(
            strict.contains("\"settle\":\"strict\""),
            "the default reset bind stays strict: {strict}"
        );
        assert!(
            !strict.contains("\"pixels\":false"),
            "the strict default still captures pixels (launcher default): {strict}"
        );
        let _ = std::fs::remove_file(&requests);

        session.set_reset_bind("fast", false, None);
        session.reset(ResetScope::Task).expect("fast reset");
        let fast = std::fs::read_to_string(&requests).unwrap();
        assert!(
            fast.contains("\"settle\":\"fast\"") && fast.contains("\"pixels\":false"),
            "a fast reset binds a tree-only fast tree: {fast}"
        );
        let _ = session.close();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_relaunches_a_fresh_guest_and_keeps_frames_and_logs_monotonic() {
        let dir = scratch_dir("reset");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        // `resolve_binary` is the only reader of this variable in this crate, and
        // only this test starts a session.
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        assert!(session.capabilities().reset);
        assert!(session.capabilities().logs);

        // Bind a first frame (seq 1 in the first guest) and read its log.
        let first = session.frame().expect("first frame");
        let first_seq = first.frame_seq();
        assert_eq!(first_seq, 1);
        let logs = session.logs_since(0).expect("first guest log");
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].seq, 1);
        assert_eq!(logs[0].tag, "AcosTest");

        // Reset: a new guest process, whose own frame/log sequences restart.
        session.reset(ResetScope::Task).expect("reset relaunches");
        let after = session
            .last_frame()
            .expect("reset leaves a bound live frame");
        assert!(
            after.frame_seq() > first_seq,
            "engine frame sequence must advance across reset: {} -> {}",
            first_seq,
            after.frame_seq()
        );
        assert!(after.frame.is_fresh(), "{}", after.frame.label());

        // A log written by the new guest gets an ordinal after the old guest's,
        // so a cursor from before the reset cannot swallow it.
        let new_logs = session.logs_since(1).expect("new guest log");
        assert_eq!(
            new_logs.len(),
            1,
            "the post-reset line must not collide with the pre-reset seq"
        );
        assert_eq!(new_logs[0].seq, 2);
        assert!(session.logs_since(2).unwrap().is_empty());

        session.close().expect("clean close");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_scope_task_preserves_app_data_and_clearing_scopes_remove_it() {
        let dir = scratch_dir("reset-scope");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let app_data = session
            .app_data_dir()
            .expect("session owns app-data")
            .to_path_buf();
        assert!(!app_data.starts_with(&dir), "app-data must not be inside artifacts");
        let state = app_data.join("dev.test/files/state.txt");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(&state, b"kept").unwrap();
        let permission_state = app_data.join(acos_services::permissions::STATE_FILE_NAME);
        let persisted = serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "package": "dev.test",
            "entries": {
                "android.permission.CAMERA": {
                    "granted": true, "user_set": true, "user_fixed": false, "requested": true
                },
                "android.permission.MANAGE_EXTERNAL_STORAGE": {
                    "granted": true, "user_set": true, "user_fixed": false, "requested": true
                }
            },
            "all_files": ["com.acos.second"],
        }))
        .unwrap();
        std::fs::write(&permission_state, &persisted).unwrap();
        session.reset(ResetScope::Task).expect("task reset");
        assert_eq!(session.app_data_dir(), Some(app_data.as_path()));
        assert_eq!(std::fs::read(&state).unwrap(), b"kept");
        assert_eq!(
            std::fs::read(&permission_state).unwrap(),
            persisted,
            "task reset keeps the permission and app-op state"
        );
        for scope in [ResetScope::App, ResetScope::Data, ResetScope::All] {
            std::fs::create_dir_all(state.parent().unwrap()).unwrap();
            std::fs::write(&state, b"clear").unwrap();
            std::fs::write(&permission_state, &persisted).unwrap();
            session.reset(scope).expect("clearing reset");
            assert!(!state.exists(), "{scope:?} must clear app data");
            let kept: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&permission_state).unwrap()).unwrap();
            let entries = kept["entries"].as_object().unwrap();
            assert!(
                !entries.contains_key("android.permission.CAMERA"),
                "{scope:?} must reset runtime permissions like pm clear"
            );
            assert!(
                entries.contains_key("android.permission.MANAGE_EXTERNAL_STORAGE"),
                "{scope:?} keeps the special app-op mode like pm clear"
            );
            assert_eq!(kept["all_files"], serde_json::json!(["com.acos.second"]));
        }
        session.close().expect("clean close");
        assert!(!app_data.exists(), "close removes session app-data");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_refuses_to_launch_when_clearing_app_data_fails() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir("reset-clear-fail");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let app_data = session
            .app_data_dir()
            .expect("session owns app-data")
            .to_path_buf();
        let state = app_data.join("dev.test/files/state.txt");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        std::fs::write(&state, b"kept").unwrap();
        std::fs::set_permissions(&app_data, std::fs::Permissions::from_mode(0o555)).unwrap();
        let error = session
            .reset(ResetScope::App)
            .expect_err("failed app-data removal must fail the reset");
        assert_eq!(error.code(), ErrorCode::Internal);
        assert!(
            error.to_string().contains("clear session app-data"),
            "{error}"
        );
        std::fs::set_permissions(&app_data, std::fs::Permissions::from_mode(0o700)).unwrap();
        session.close().expect("clean close");
        assert!(!app_data.exists());
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_startup_removes_session_data() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch_dir("startup-cleanup");
        let data = dir.join("art-data");
        std::fs::create_dir_all(&data).unwrap();
        let script = dir.join("fail-art.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho '{\"ok\":false,\"code\":\"ART_CRASH\",\"error\":\"startup failed\"}'\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        let previous_data = std::env::var_os("ACOS_ART_DATA");
        std::env::set_var("ACOS_ART_BIN", &script);
        std::env::set_var("ACOS_ART_DATA", &data);
        let error = ArtSession::start(&apk, &dir).err().expect("startup fails");
        assert!(error.to_string().contains("APP_CRASHED"), "{error}");
        let details = error.to_protocol_error().details.expect("details");
        assert_eq!(details["art_code"], serde_json::json!("ART_CRASH"));
        let sessions = data.join("session-data");
        let leftovers: Vec<_> = std::fs::read_dir(&sessions)
            .map(|rd| rd.flatten().map(|e| e.file_name()).collect())
            .unwrap_or_default();
        assert!(leftovers.is_empty(), "failed startup left {leftovers:?}");
        match previous_data {
            Some(value) => std::env::set_var("ACOS_ART_DATA", value),
            None => std::env::remove_var("ACOS_ART_DATA"),
        }
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake `acos-art` whose inputs are always refused on the guest side
    /// (the shape of a focus-only tap: generation and probe advance, the guest
    /// cannot settle a changed frame) and whose tree content changes only after
    /// `change_after` traversals. Records how many `tree` commands it served.
    fn refusing_art_binary(dir: &Path, change_after: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art-refusing.sh");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str(
            "echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\
             \"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\
             \"density\":420}'\n",
        );
        body.push_str("trees=0\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str("      trees=$((trees+1))\n");
        for (condition, text) in [("le", "before"), ("gt", "after")] {
            body.push_str(&format!(
                "      if [ \"$trees\" -{condition} {change_after} ]; then\n"
            ));
            body.push_str(&format!(
                "      echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":'\"$trees\"',\"probe_seq\":'\"$trees\"',\"md5\":\"m-{text}\",\"png\":\"{}\",\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"{text}\",\"bounds\":\"[0,0][10,10]\"}}]}}}}'\n",
                png.display()
            ));
            body.push_str("      fi\n");
        }
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"tap\"'*)\n");
        body.push_str(
            "      echo '{\"ok\":false,\"cmd\":\"tap\",\"code\":\"NO_FRESH_FRAME\",\
             \"error\":\"no settled observation\",\"gesture\":{\"seqs\":[9],\
             \"acks\":[{\"seq\":9,\"handled\":true,\"latency_us\":1200}]}}'\n",
        );
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"logs\"'*)\n");
        body.push_str(
            "      echo '{\"ok\":true,\"cmd\":\"logs\",\"total\":0,\"kept\":0,\
             \"dropped\":0,\"entries\":[]}'\n",
        );
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str(
            "      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n",
        );
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    /// A fake `acos-art` for an input that may finish the app's last window: the
    /// `key` reply records (or not) the delivered window's removal, fast
    /// traversals answer `fast_tree` with a rising `probe_seq`, and the
    /// pixel-binding traversal has no buffer to capture (`NO_FRESH_FRAME`).
    /// With `stale` only the first fast traversal (the one before the input)
    /// answers; every later one is `NO_FRESH_FRAME` too.
    fn task_finished_art_binary(
        dir: &Path,
        window_removed: bool,
        fast_tree: &str,
        stale: bool,
    ) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("fake-acos-art-task-finished.sh");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str(
            "echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\
             \"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\
             \"density\":420}'\n",
        );
        body.push_str("probe=0\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"key\"'*)\n");
        body.push_str(&format!(
            "      echo '{{\"ok\":true,\"cmd\":\"key\",\"gesture\":{{\"seqs\":[1,2],\
             \"acks\":[],\"window_removed\":{window_removed}}}}}'\n"
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"tree\"'*'\"pixels\":false'*)\n");
        body.push_str("      probe=$((probe+1))\n");
        if stale {
            body.push_str("      if [ \"$probe\" -gt 1 ]; then\n");
            body.push_str(
                "        echo '{\"ok\":false,\"cmd\":\"tree\",\"code\":\"NO_FRESH_FRAME\",\
                 \"error\":\"C1 has stored no buffer yet\"}'\n",
            );
            body.push_str("        continue\n");
            body.push_str("      fi\n");
        }
        body.push_str(&format!(
            "      echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"probe_seq\":'\"$probe\"',\
             \"tree\":{fast_tree}}}'\n"
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str(
            "      echo '{\"ok\":false,\"cmd\":\"tree\",\"code\":\"NO_FRESH_FRAME\",\
             \"error\":\"C1 has stored no buffer yet\"}'\n",
        );
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str(
            "      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n",
        );
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    const EMPTY_FOREST: &str = "{\"nodes\":[],\"windows\":[]}";
    const NO_WINDOWS_BLOCK_EMPTY: &str = "{\"nodes\":[]}";
    const ONE_NODE_NO_WINDOWS_BLOCK: &str = "{\"nodes\":[{\"class\":\"android.widget.TextView\",\
         \"text\":\"still here\",\"bounds\":\"[0,0][10,10]\"}]}";

    /// What a content-settled key press reports with this fake guest, as the
    /// verdict's protocol error plus the engine's failure.
    fn key_after_fake_guest(
        apk_dir: &Path,
        window_removed: bool,
        fast_tree: &str,
        stale: bool,
    ) -> acos_protocol::ProtocolError {
        let apk = apk_dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        std::env::set_var(
            "ACOS_ART_BIN",
            &task_finished_art_binary(apk_dir, window_removed, fast_tree, stale),
        );
        let mut session = ArtSession::start(&apk, apk_dir).expect("fake session starts");
        if stale {
            session
                .request_tree_with("fast", false)
                .expect("a pre-input tree is cached");
        }
        session.set_settle_mode("content");
        let error = session
            .key_code_i32(4)
            .expect_err("no frame can be bound after the key press");
        let _ = session.close();
        error.to_protocol_error()
    }

    fn assert_marked(protocol: &acos_protocol::ProtocolError) {
        assert_eq!(protocol.code, ErrorCode::NoFreshFrame);
        assert!(!protocol.retryable, "{protocol:?}");
        assert_eq!(protocol.class, acos_protocol::error::ErrorClass::Assertion);
        assert_eq!(protocol.hint, acos_protocol::NO_FRAME_TASK_FINISHED_HINT);
        let details = protocol.details.as_ref().expect("details");
        assert_eq!(details["task_finished"], true);
        assert_eq!(details["handled_source"], "host_window_removed");
    }

    fn assert_plain(protocol: &acos_protocol::ProtocolError) {
        assert_eq!(protocol.code, ErrorCode::NoFreshFrame);
        assert!(protocol.retryable, "{protocol:?}");
        assert_eq!(
            protocol.class,
            acos_protocol::error::ErrorClass::InfraTimeout
        );
        assert!(protocol
            .details
            .as_ref()
            .is_none_or(|details| details.get("task_finished").is_none()));
    }

    /// A content-settled input that removed the app's last window has no frame
    /// to bind, and says so: `NO_FRESH_FRAME` marked `task_finished`, which the
    /// verdict reports as a non-retryable assertion failure. Every other missing
    /// frame stays the retryable infra timeout.
    #[test]
    fn a_missing_frame_after_the_last_window_closed_is_marked_task_finished() {
        let dir = scratch_dir("task-finished");
        let _art_bin_guard = art_bin_env_lock();

        // The window forest is provably empty (`windows: []`, no nodes).
        assert_marked(&key_after_fake_guest(&dir, true, EMPTY_FOREST, false));
        // A probe tree that carries no `windows` block at all reads as an empty
        // window list, but with no nodes either nothing is left on screen.
        assert_marked(&key_after_fake_guest(
            &dir,
            true,
            NO_WINDOWS_BLOCK_EMPTY,
            false,
        ));

        // No window removal: the same missing frame is the plain timeout.
        assert_plain(&key_after_fake_guest(&dir, false, EMPTY_FOREST, false));
        // A window was removed, but the app still shows nodes (a dismissed
        // dialog over a live activity, in a tree without a `windows` block).
        assert_plain(&key_after_fake_guest(
            &dir,
            true,
            ONE_NODE_NO_WINDOWS_BLOCK,
            false,
        ));
        // The only cached tree is from before the input (every post-input
        // traversal failed), so it proves nothing about the state after it.
        assert_plain(&key_after_fake_guest(&dir, true, EMPTY_FOREST, true));

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A refused input must be settled from the engine's own bound captures:
    /// the tap succeeds, the frame sequence advances, and `visual_change` is
    /// the *measured* comparison of the post-action tree with the pre-action
    /// tree — never the blind `false` the recovery used to record.
    #[test]
    fn refused_input_is_settled_from_bound_captures() {
        let dir = scratch_dir("settle");
        // The first traversal is `before`; the recovery traversal is `after`,
        // so the tap must be reported as a visual change.
        let script = refusing_art_binary(&dir, 1);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        std::env::set_var("ACOS_ART_SETTLE_MS", "3000");
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let before = session.frame().expect("pre-action frame");
        let before_hash = before.tree.frame.content_hash.clone();
        session
            .tap(1, 1)
            .expect("a refused input is settled, not failed");
        let after = session.last_frame().expect("post-action frame");
        assert!(after.frame_seq() > before.frame_seq());
        assert_ne!(
            after.tree.frame.content_hash, before_hash,
            "the recovery must hand back the post-action traversal"
        );
        let delivery = session.last_input_delivery().expect("delivery record");
        assert!(delivery.delivered);
        assert!(
            delivery.visual_change,
            "the tree changed, so the change is claimed"
        );
        assert_eq!(delivery.acks.len(), 1, "guest acks survive the recovery");
        session.close().expect("clean close");
        // Cost accounting really is written (it is what the W34 table reads).
        let timing: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.join("art-frames/session-timing.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(timing["input_settles"]["recovered"], 1);
        assert_eq!(timing["input_settles"]["recovered_changed"], 1);
        assert_eq!(timing["guest_frame_wait_secs"], 3);

        // Negative case: an unchanged tree must NOT claim a visual change, and
        // the recovery must stop after two identical traversals.
        std::env::set_var("ACOS_ART_BIN", &refusing_art_binary(&dir, u32::MAX));
        let mut session = ArtSession::start(&apk, &dir).expect("second fake session starts");
        let _ = session.frame().expect("pre-action frame");
        session
            .tap(1, 1)
            .expect("a no-change delivery still settles");
        let delivery = session.last_input_delivery().expect("delivery record");
        assert!(delivery.delivered);
        assert!(
            !delivery.visual_change,
            "no tree change means no claimed change"
        );
        assert_eq!(session.settle.recovered_no_change, 1);
        assert_eq!(session.settle.recovered_changed, 0);
        assert_eq!(
            session.settle.recovery_polls, 2,
            "two identical polls stop it"
        );
        session.close().expect("clean close");
        std::env::remove_var("ACOS_ART_BIN");
        std::env::remove_var("ACOS_ART_SETTLE_MS");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn noop_content_swipe_compares_before_and_after_frames() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("noop-swipe");
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art-swipe.sh");
        let tree = r#"{"nodes":[{"class":"android.widget.TextView","text":"Counter","bounds":"[0,0][100,100]","visible":true,"window":"main"}]}"#;
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("seq=0\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        body.push_str(&format!(
            "      printf '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":%s,\"probe_seq\":%s,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"fast\",\"settled\":true,\"bound\":\"content\"}},\"tree\":{tree}}}\\n' \"$seq\" \"$seq\"\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"swipe\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        body.push_str(&format!(
            "      printf '{{\"ok\":true,\"cmd\":\"swipe\",\"frame_seq\":%s,\"probe_seq\":%s,\"md5\":\"m1\",\"png\":\"{}\",\"gesture\":{{\"seqs\":[1],\"acks\":[{{\"seq\":1,\"handled\":true,\"latency_us\":100}}]}},\"settle\":{{\"mode\":\"fast\",\"settled\":true,\"bound\":\"fast\",\"state_changed\":true}},\"tree\":{tree}}}\\n' \"$seq\" \"$seq\"\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str("      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n");
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let _ = session.frame().expect("baseline frame");
        session.set_settle_mode("content");
        session.begin_input();
        session
            .swipe((100.0, 100.0), (100.0, 200.0), 100, false)
            .expect("no-op swipe settles");
        let delivery = session.last_input_delivery().expect("delivery");
        assert!(delivery.delivered);
        assert!(
            !delivery.visual_change,
            "an unchanged frame and tree is not a state change: {delivery:?}"
        );
        assert_eq!(
            session
                .last_input_settle()
                .and_then(|settle| settle.get("mode"))
                .and_then(serde_json::Value::as_str),
            Some("content")
        );
        let _ = session.close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn animating_noop_content_swipe_is_not_a_state_change() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("animating-noop-swipe");
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art-animating.sh");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("seq=0\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        body.push_str(&format!(
            "      printf '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":%s,\"probe_seq\":%s,\"md5\":\"m%s\",\"png\":\"{}\",\"settle\":{{\"mode\":\"fast\",\"settled\":true,\"bound\":\"content\"}},\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Counter\",\"bounds\":\"[%s,0][%s,100]\",\"visible\":true,\"window\":\"main\"}}]}}}}\\n' \"$seq\" \"$seq\" \"$seq\" \"$seq\" \"$((100+seq))\"\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"swipe\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        body.push_str(&format!(
            "      printf '{{\"ok\":true,\"cmd\":\"swipe\",\"frame_seq\":%s,\"probe_seq\":%s,\"md5\":\"m%s\",\"png\":\"{}\",\"gesture\":{{\"seqs\":[1],\"acks\":[{{\"seq\":1,\"handled\":true,\"latency_us\":100}}]}},\"settle\":{{\"mode\":\"fast\",\"settled\":true,\"bound\":\"fast\",\"state_changed\":true}},\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Counter\",\"bounds\":\"[%s,0][%s,100]\",\"visible\":true,\"window\":\"main\"}}]}}}}\\n' \"$seq\" \"$seq\" \"$seq\" \"$seq\" \"$((100+seq))\"\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str("      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n");
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let _ = session.frame().expect("baseline frame");
        session.set_settle_mode("content");
        session.begin_input();
        session
            .swipe((100.0, 100.0), (100.0, 200.0), 100, false)
            .expect("animating no-op swipe settles");
        let delivery = session.last_input_delivery().expect("delivery");
        assert!(delivery.delivered);
        assert!(
            !delivery.visual_change,
            "content-mode change compares content only; animated bounds and pixels are not a state change: {delivery:?}"
        );
        assert_eq!(
            session
                .last_input_settle()
                .and_then(|settle| settle.get("mode"))
                .and_then(serde_json::Value::as_str),
            Some("content")
        );
        let _ = session.close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_settle_removal_evidence_survives_recomputation() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("content-removal");
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art-removal.sh");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("seq=0\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        body.push_str(&format!(
            "      printf '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":%s,\"probe_seq\":%s,\"md5\":\"m1\",\"png\":\"{}\",\"settle\":{{\"mode\":\"fast\",\"settled\":true,\"bound\":\"content\"}},\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"id\":\"x\",\"text\":\"Counter\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"window\":\"main\"}}],\"windows\":[{{\"id\":\"w-app\",\"window\":\"main\",\"type\":1,\"z\":0,\"bounds\":\"[0,0][1080,2400]\",\"focus\":true,\"touch\":true}}]}}}}\\n' \"$seq\" \"$seq\"\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"tap\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        body.push_str(&format!(
            "      printf '{{\"ok\":true,\"cmd\":\"tap\",\"frame_seq\":%s,\"probe_seq\":%s,\"md5\":\"m1\",\"png\":\"{}\",\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"id\":\"x\",\"text\":\"Counter\",\"bounds\":\"[0,0][100,100]\",\"visible\":true,\"window\":\"main\"}}],\"windows\":[{{\"id\":\"w-other\",\"window\":\"other\",\"type\":1,\"z\":0,\"bounds\":\"[0,0][1080,2400]\",\"focus\":true,\"touch\":true}}]}},\"gesture\":{{\"seqs\":[1],\"acks\":[{{\"seq\":1,\"handled\":true,\"latency_us\":10}}]}},\"settle\":{{\"mode\":\"strict\",\"settled\":false,\"bound\":\"timeout\",\"reason\":\"detached\",\"pixels_changed\":true}}}}\\n' \"$seq\" \"$seq\"\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str("      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n");
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let _ = session.frame().expect("baseline frame");
        session.set_settle_mode("content");
        session.begin_input();
        session.tap(10, 10).expect("tap completes");
        let delivery = session.last_input_delivery().expect("delivery");
        assert!(
            delivery.visual_change,
            "the removed window is the interaction evidence and survives content recomputation: {delivery:?}"
        );
        assert_eq!(
            delivery
                .settle
                .as_ref()
                .and_then(|settle| settle.get("mode"))
                .and_then(serde_json::Value::as_str),
            Some("content")
        );
        let _ = session.close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A stable tree is not content-settled while the display holds no frame of
    /// one of its windows. An older frame of the same window is normal on an
    /// animating screen and does not hold the reply.
    #[test]
    fn content_settle_refuses_a_window_that_is_not_in_the_frame() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = art_bin_env_lock();
        for (block, settles) in [("window-undrawn", false), ("window-frame-behind", true)] {
            let dir = scratch_dir(&format!("content-{block}"));
            let png = dir.join("tiny.png");
            std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
            let script = dir.join("fake-acos-art-block.sh");
            let body = r#"#!/bin/sh
echo '{"ok":true,"cmd":"ready","package":"dev.test","activity":"dev.test/.Main","width":1080,"height":2400,"density":420}'
seq=0
while IFS= read -r line; do
  case "$line" in
    *'"cmd":"tree"'*)
      seq=$((seq+1))
      printf '{"ok":true,"cmd":"tree","frame_seq":%s,"probe_seq":%s,"md5":"m1","png":"PNG","settle":{"mode":"strict","settled":false,"frame_bound":false,"frame_block":"BLOCK"},"tree":{"nodes":[{"class":"android.widget.TextView","text":"B","bounds":"[0,0][9,9]"}]}}\n' "$seq" "$seq" ;;
    *'"cmd":"close"'*) echo '{"ok":true,"cmd":"close"}'; exit 0 ;;
    *) echo '{"ok":false,"code":"UNSUPPORTED_ANDROID_API","error":"unsupported"}' ;;
  esac
done
"#;
            let body = body
                .replace("PNG", &png.display().to_string())
                .replace("BLOCK", block);
            std::fs::write(&script, body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let apk = dir.join("fake.apk");
            std::fs::write(&apk, b"not-a-real-apk").unwrap();
            std::env::set_var("ACOS_ART_BIN", &script);
            let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
            session.settle_timeout_ms = Some(1000);
            match session.content_settle() {
                Ok(_) => assert!(settles, "{block} must not settle"),
                Err(BackendError::Protocol { details, .. }) => {
                    assert!(!settles, "{block} must settle");
                    assert_eq!(details.unwrap()["reason"], CONTENT_WINDOW_NOT_IN_FRAME);
                }
                Err(error) => panic!("unexpected error: {error:?}"),
            }
            let _ = session.close();
            std::env::remove_var("ACOS_ART_BIN");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn content_recovery_recomputes_visual_change_after_content_settle() {
        let dir = scratch_dir("content-recovery-change");
        let script = refusing_art_binary(&dir, 3);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        std::env::set_var("ACOS_ART_SETTLE_NOCHANGE_POLLS", "2");
        std::env::set_var("ACOS_ART_SETTLE_MS", "3000");
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let _ = session.frame().expect("baseline frame");
        session.set_settle_mode("content");
        session.begin_input();
        session.tap(1, 1).expect("recovery completes");
        let delivery = session.last_input_delivery().expect("delivery");
        assert!(
            delivery.visual_change,
            "content changed during the content window after recovery and must be reported: {delivery:?}"
        );
        let _ = session.close();
        std::env::remove_var("ACOS_ART_BIN");
        std::env::remove_var("ACOS_ART_SETTLE_NOCHANGE_POLLS");
        std::env::remove_var("ACOS_ART_SETTLE_MS");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_changed_semantics_by_mode_and_missing_baseline() {
        use acos_protocol::ui::Bounds;
        let frame_meta = FrameMeta::new(1, "t", "req", 1080, 2400, 420, "m1", true);
        let tree = |bounds: Bounds, text: &str| {
            let mut tree = UiTree::new(
                frame_meta.clone(),
                "dev.test",
                vec![UiNode::new("n1", "android.widget.TextView", bounds).with_text(text)],
            );
            tree.windows = Vec::new();
            tree
        };
        let cached = |md5: &str, tree: UiTree| {
            let signature = tree_signature(&tree);
            let content_signature = acos_verify::settle::content_signature(&tree);
            CachedFrame {
                seq: 2,
                buffer_generation: None,
                frame_number: None,
                md5: md5.to_string(),
                app_pixels: md5.to_string(),
                png: None,
                tree,
                signature,
                content_signature,
                captured_at_ms: 0,
                captured_at: String::new(),
                gone: false,
            }
        };
        let before_tree = tree(Bounds::new(0, 0, 100, 100), "Counter");
        let baseline = InputBaseline {
            app_pixels: "m1".to_string(),
            tree_signature: tree_signature(&before_tree),
            content_signature: acos_verify::settle::content_signature(&before_tree),
        };
        let animating = cached("m2", tree(Bounds::new(5, 0, 105, 100), "Counter"));
        assert!(
            !state_changed("content", Some(&baseline), Some(&animating)),
            "content mode ignores animated bounds and pixels"
        );
        assert!(
            state_changed("strict", Some(&baseline), Some(&animating)),
            "strict mode compares both pixels and the full tree"
        );
        let resized = cached("m2", tree(Bounds::new(0, 0, 100, 100), "Counter"));
        assert!(!state_changed("content", Some(&baseline), Some(&resized)));
        let changed = cached("m2", tree(Bounds::new(5, 0, 105, 100), "Changed"));
        assert!(state_changed("content", Some(&baseline), Some(&changed)));
        assert!(!state_changed("content", None, Some(&changed)));
        assert!(!state_changed("strict", None, Some(&changed)));
    }

    #[test]
    fn input_timing_reports_resolve_kind_ms_and_age() {
        let timing = InputTiming {
            resolve_kind: Some("fresh-fast"),
            resolve_ms: Some(7),
            resolve_age_ms: Some(133),
            ..InputTiming::default()
        };
        let json = timing.to_json();
        assert_eq!(json["resolve_kind"], "fresh-fast");
        assert_eq!(json["resolve_ms"], 7);
        assert_eq!(json["resolve_age_ms"], 133);
    }

    #[test]
    fn strict_tree_request_clears_a_previous_content_bound_settle() {
        let dir = scratch_dir("strict-clears-bound-settle");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        session.bound_settle = Some(serde_json::json!({
            "mode": "content", "settled": true, "bound": "content-stable"
        }));
        let _ = session.frame().expect("strict frame");
        assert!(
            session.bound_settle().is_none(),
            "a strict traversal with no settle block must not keep the prior content record: {:?}",
            session.bound_settle()
        );
        let _ = session.close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fatal_log_entries_are_crashes_and_ordinary_errors_are_not() {
        let benign = serde_json::json!({"total": 2, "entries": [
            {"prio": 6, "tag": "RippleDrawable", "message": "STYLE_PATTERNED not supported"},
            {"prio": 6, "tag": "OpenGLRenderer", "message": "Failed to initialize"}
        ]});
        assert!(fatal_log(&benign, &["dev.acos.app".to_string()], 0, 0).is_none());
        assert!(fatal_log(&serde_json::json!({"entries": []}), &["dev.acos.app".to_string()], 0, 0).is_none());

        let check = serde_json::json!({"total": 1, "entries": [
            {"prio": 4, "tag": "art", "message": "Check failed: not fatal text"}
        ]});
        assert!(
            fatal_log(&check, &["dev.acos.app".to_string()], 0, 0).is_none(),
            "low-priority Check failed text must not be a crash"
        );

        let art = serde_json::json!({"total": 2, "entries": [
            {"prio": 3, "tag": "art", "message": "start"},
            {"prio": 7, "tag": "art_aborter", "message": "Check failed: x"}
        ]});
        let (seq, crash) = fatal_log(&art, &["dev.acos.app".to_string()], 0, 0).expect("an ART abort entry is fatal");
        assert_eq!(seq, 2);
        assert_eq!(crash.exception, "art_aborter");
        assert!(crash.fatal);

        let arbitrary_priority = serde_json::json!({"total": 1, "entries": [
            {"prio": 7, "tag": "SomeAppTag", "message": "Check failed: not Art or AndroidRuntime"}
        ]});
        assert!(
            fatal_log(&arbitrary_priority, &["dev.acos.app".to_string()], 0, 0).is_none(),
            "arbitrary priority-7 entries must not be a crash"
        );

        let no_process = serde_json::json!({"total": 1, "entries": [
            {"prio": 6, "tag": "AndroidRuntime",
             "message": "FATAL EXCEPTION: main\njava.lang.IllegalStateException: boom"}
        ]});
        assert!(
            fatal_log(&no_process, &["dev.acos.app".to_string()], 0, 0).is_none(),
            "AndroidRuntime FATAL EXCEPTION without Process is not this app's crash"
        );

        let jvm = serde_json::json!({"total": 1, "entries": [
            {"prio": 6, "tag": "AndroidRuntime",
             "message": "FATAL EXCEPTION: main\nProcess: dev.acos.app, PID: 7\njava.lang.IllegalStateException: boom\n\tat dev.acos.app.Main.run(Main.java:10)\n\tat android.os.Handler.handleCallback(Handler.java:958)"}
        ]});
        let (seq, crash) = fatal_log(&jvm, &["dev.acos.app".to_string()], 0, 0).expect("FATAL EXCEPTION is a crash");
        assert_eq!(seq, 1);
        assert_eq!(crash.exception, "java.lang.IllegalStateException");
        assert_eq!(crash.message, "boom");
        assert_eq!(crash.stack.len(), 2);
        assert_eq!(crash.stack[0], "dev.acos.app.Main.run(Main.java:10)");
        assert!(
            fatal_log(&jvm, &["other.pkg".to_string()], 0, 0).is_none(),
            "another process's crash is not this process's crash"
        );
        let secondary = serde_json::json!({"total": 1, "entries": [
            {"prio": 6, "tag": "AndroidRuntime",
             "message": "FATAL EXCEPTION: main\nProcess: dev.acos.secondary, PID: 8\njava.lang.IllegalStateException: secondary boom"}
        ]});
        assert!(
            fatal_log(
                &secondary,
                &["dev.acos.app".to_string(), "dev.acos.secondary".to_string()],
                0,
                0
            )
            .is_some(),
            "the secondary process's package is a session process"
        );
        assert!(
            fatal_log(&jvm, &["dev.acos.app".to_string()], 1, 0).is_none(),
            "an already consumed fatal entry is outside this observation window"
        );
        let guest = serde_json::json!({"total": 1, "entries": [
            {"prio": 6, "tag": "System.out",
             "message": "ACOSLAUNCH {\"outcome\":\"crash\",\"code\":\"LOOPER_THREW\",\"exception\":\"java.lang.RuntimeException\",\"message\":\"boom\",\"stack\":[\"a.B.c(B.java:1)\"]}"}
        ]});
        let (_, crash) = fatal_log(&guest, &["dev.acos.app".to_string()], 0, 0).expect("LOOPER_THREW is a crash");
        assert_eq!(crash.exception, "java.lang.RuntimeException");
        assert_eq!(crash.stack, vec!["a.B.c(B.java:1)".to_string()]);
    }

    #[test]
    fn keycodes_cover_the_art_protocol() {
        assert_eq!(key_code("back"), 4);
        assert_eq!(key_code("enter"), 66);
    }

    /// GL1: a guest must not die when the *thread that asked for it* exits.
    ///
    /// `PR_SET_PDEATHSIG` is delivered on the death of the parent **thread**.
    /// The daemon creates sessions on the per-connection thread, so spawning
    /// there made a kept guest SIGKILL itself as soon as the launching client
    /// disconnected. This reproduces the daemon's shape without any guest: a
    /// throwaway thread asks for a child with the same `pre_exec`, then exits;
    /// the child must still be running afterwards (and it must be gone when the
    /// process dies, which is what the real daemon-SIGKILL test asserts).
    #[test]
    fn a_child_spawned_through_the_spawner_survives_the_asking_thread() {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut command = Command::new("/bin/sleep");
            command
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0);
            unsafe {
                command.pre_exec(|| {
                    libc::prctl(
                        libc::PR_SET_PDEATHSIG,
                        libc::SIGKILL as libc::c_ulong,
                        0,
                        0,
                        0,
                    );
                    Ok(())
                });
            }
            let _ = tx.send(spawner::spawn(command).map(|child| child.id()));
        });
        let pid = rx
            .recv()
            .expect("the asking thread answers")
            .expect("the spawner starts the child") as i32;
        // The asking thread is long gone now; the child must still be alive.
        std::thread::sleep(Duration::from_millis(400));
        // SAFETY: signal 0 only performs the existence/permission check.
        let alive = unsafe { libc::kill(pid, 0) == 0 };
        // SAFETY: the child leads its own group (`process_group(0)`).
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        assert!(
            alive,
            "the child was killed with the thread that asked for it (GL1 regression)"
        );
    }

    /// The teardown guarantee is a real scan of the whole process group: a
    /// direct child plus a grandchild, both killed, and no survivor left. This
    /// is the same check `close` performs on an ART session.
    #[test]
    fn teardown_scan_sees_the_whole_process_group_and_ends_clean() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 30 & sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn a process group");
        let group = child.id() as i32;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && processes_in_group(group).len() < 2 {
            std::thread::sleep(Duration::from_millis(20));
        }
        let seen = processes_in_group(group);
        assert!(
            seen.contains(&(group as u32)) && seen.len() >= 2,
            "the scan must see the group leader and its child: {seen:?}"
        );
        // SAFETY: the child leads this group; `-group` names it and nothing else.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !processes_in_group(group).is_empty() {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            processes_in_group(group),
            Vec::<u32>::new(),
            "a killed process group must leave no survivors"
        );
    }

    /// P4: the kernel's own group check must say "live" for a live group and
    /// "empty" once the group is gone, without reading `/proc`. This is the
    /// proof `shutdown` now uses on the clean path; the `/proc` scan remains
    /// only for naming survivors when the check says a member exists.
    #[test]
    fn kernel_group_check_agrees_with_the_scan() {
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("sleep 30 & sleep 30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .expect("spawn a process group");
        let group = child.id() as i32;
        assert!(
            !group_is_empty(group),
            "a live process group must not read as empty"
        );
        assert!(
            !processes_in_group(group).is_empty(),
            "the scan agrees the group is live"
        );
        // SAFETY: the child leads this group; `-group` names it and nothing else.
        unsafe {
            libc::kill(-group, libc::SIGKILL);
        }
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && !group_is_empty(group) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            group_is_empty(group),
            "a killed and reaped process group must read as empty"
        );
        assert_eq!(
            processes_in_group(group),
            Vec::<u32>::new(),
            "the scan agrees the group is gone"
        );
    }

    /// A launcher that dies without writing `session-exit.json` (SIGKILL, no
    /// record) must be classified from its own exit status: `GUEST_EXITED`,
    /// never `INTERNAL` (W53 hunk, applied in W55).
    #[test]
    fn a_killed_launcher_is_classified_from_its_exit_status() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("killed-launcher");
        let script = dir.join("fake-acos-art-dies.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"width\":1080,\"height\":2400,\"density\":420}'\n\
             kill -9 $$\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("ready line arrives first");
        // The child is already gone: the write fails with EPIPE or the read sees
        // EOF. Either way the error is the classified guest exit.
        let error = session.tree().expect_err("a dead launcher cannot answer");
        assert_eq!(
            error.code(),
            ErrorCode::GuestExited,
            "a killed launcher is never INTERNAL: {error}"
        );
        let details = error
            .to_protocol_error()
            .details
            .unwrap_or(serde_json::Value::Null);
        assert_eq!(
            details["session_exit"]["source"],
            serde_json::json!("acos-art child exit status (no session-exit.json)"),
            "{details}"
        );
        assert_eq!(
            details["session_exit"]["guest_signal"],
            serde_json::json!(9)
        );
        assert!(session.liveness().is_some(), "liveness agrees");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reset whose replacement guest fails must NOT leave a closed-but-held
    /// session with a cached frame: that is the W50 stale-frame bug. The
    /// session is dead, has no bound frame, and says why.
    #[test]
    fn a_failed_reset_leaves_a_provably_dead_session() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("failed-reset");
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let marker = dir.join("first-guest-ran");
        let script = dir.join("fake-acos-art-reset-fails.sh");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str(&format!(
            "if [ -f '{m}' ]; then echo 'acos-art: replacement guest failed' >&2; exit 1; fi\n",
            m = marker.display()
        ));
        body.push_str(&format!(": > '{}'\n", marker.display()));
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str(&format!(
            "    *'\"cmd\":\"tree\"'*) echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Counter\",\"children\":[]}}]}}}}' ;;\n",
            png.display()
        ));
        body.push_str("    *'\"cmd\":\"logs\"'*) echo '{\"ok\":true,\"cmd\":\"logs\",\"total\":0,\"kept\":0,\"dropped\":0,\"entries\":[]}' ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*) exit 0 ;;\n");
        body.push_str(
            "    *) echo '{\"ok\":false,\"code\":\"BAD_REQUEST\",\"error\":\"no\"}' ;;\n",
        );
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        // A stale record from an earlier guest in the same directory must not
        // survive into this session.
        let stale = dir.join("art-frames/session-exit.json");
        let stale_dump = dir.join("art-frames/logd-final.jsonl");
        let stale_logcat = dir.join("logs/logcat.txt");
        std::fs::create_dir_all(dir.join("art-frames")).unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(
            &stale,
            br#"{"outcome":"crash","code":"GUEST_EXITED","stage":"stale"}"#,
        )
        .unwrap();
        std::fs::write(
            &stale_dump,
            b"{\"seq\":1,\"prio\":4,\"tag\":\"old\",\"message\":\"previous guest\"}\n",
        )
        .unwrap();
        std::fs::write(&stale_logcat, b"--------- beginning of main\n").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        assert!(
            !stale.exists(),
            "a stale session-exit.json must be removed at start"
        );
        assert!(
            !stale_dump.exists(),
            "a stale logd-final.jsonl must be removed at start"
        );
        assert!(
            !stale_logcat.exists(),
            "a stale persisted logcat must be removed at start"
        );
        let before = session.frame().expect("first frame");
        assert!(before.frame_seq() >= 1);
        let error = session
            .reset(ResetScope::Task)
            .expect_err("the replacement guest dies");
        assert_ne!(error.code(), ErrorCode::Internal, "{error}");
        assert!(
            session.liveness().is_some(),
            "a failed reset leaves a provably dead session"
        );
        assert!(
            session.frame_info().is_none(),
            "the dead session's cached frame is discarded, never served"
        );
        assert!(session.bound_tree().is_none());
        assert!(
            session.bound_frame().expect("no artifact error").is_none(),
            "a failed reset must leave no loadable frame artifact"
        );
        // Closing it is still clean (idempotent), so the daemon can drop it.
        let _ = session.close();
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_cleanup_failure_is_refused() {
        let dir = scratch_dir("stale-cleanup-fails");
        std::fs::create_dir_all(dir.join("art-frames/logd-final.jsonl")).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", "/bin/true");
        let error = ArtSession::start(&apk, &dir)
            .expect_err("a stale dump that cannot be cleared must refuse the session")
            .to_protocol_error();
        assert_eq!(error.code, ErrorCode::ArtifactsInvalid);
        let details = error.details.expect("details");
        assert_eq!(details["reason"], serde_json::json!("stale_cleanup_failed"));
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Scratch under the worktree `.cache/` (never `/tmp`), per O2.
    /// Serialises tests that point `ACOS_ART_BIN` at a fake launcher: the
    /// variable is process-global, so parallel tests would race on it.
    /// SERVELEAK: a fake `acos-art` whose guest runs in its **own** process group
    /// (exactly like the real launcher, `crates/acos-art/src/launcher.rs` uses
    /// `process_group(0)`), reports it in the ready line, and — this is the bug —
    /// leaves it running when `close` arrives.
    ///
    /// `ignore_close` makes the launcher ignore `close` entirely, which forces
    /// `shutdown`'s bounded grace to expire and take the killed path.
    fn fake_art_with_own_guest_group(dir: &Path, ignore_close: bool) -> PathBuf {
        fake_art_with_own_guest_group_env(dir, ignore_close, false)
    }

    /// SERVELEAK: the same fake launcher, optionally starting a guest whose
    /// environment is cleared (`env -i`, the shape of `bwrap --clearenv`). A
    /// cleared-env guest carries no session token, so once the launcher exits
    /// only its recorded process group proves ownership.
    fn fake_art_with_own_guest_group_env(
        dir: &Path,
        ignore_close: bool,
        clear_guest_env: bool,
    ) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join(if ignore_close {
            "fake-acos-art-guest-ignores-close.sh"
        } else {
            "fake-acos-art-guest-outlives-close.sh"
        });
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        // The guest pid goes under the `--out` directory this launcher was given
        // (the session's own artifacts), so two sessions in one test file cannot
        // share a pid file.
        body.push_str("out=''\nprev=''\nfor a in \"$@\"; do\n");
        body.push_str("  [ \"$prev\" = \"--out\" ] && out=\"$a\"\n  prev=\"$a\"\ndone\n");
        body.push_str("mkdir -p \"$out\" 2>/dev/null || true\n");
        body.push_str("guest_pid_file=\"${out:-.}/guest.pid\"\n");
        // The guest: its own session (hence its own process group), the way the
        // real launcher spawns bwrap.
        if clear_guest_env {
            body.push_str("setsid env -i sleep 600 &\n");
        } else {
            body.push_str("setsid sleep 600 &\n");
        }
        body.push_str("guest=$!\n");
        body.push_str("echo \"$guest\" > \"$guest_pid_file\"\n");
        body.push_str(&format!(
            "echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420,\"guest_process_group\":'\"$guest\"'}}'\n"
        ));
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        if ignore_close {
            // Keep running (and past the EOF `shutdown` causes by closing the
            // pipe): the caller's grace must expire and kill the tree.
            body.push_str("      sleep 600\n");
            body.push_str("      ;;\n");
        } else {
            // The graceful path replies and exits, and the guest it started is
            // left behind — the leaked-guest shape SERVELEAK reported.
            body.push_str("      exit 0\n");
            body.push_str("      ;;\n");
        }
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"md5\":\"m1\",\"tree\":{\"nodes\":[]}}'\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str("      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n");
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    /// Is `pid` still a live (non-zombie) process?
    fn process_is_alive(pid: u32) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/status")) {
            Ok(status) => !status
                .lines()
                .find(|line| line.starts_with("State:"))
                .map(|line| line.split_whitespace().nth(1) == Some("Z"))
                .unwrap_or(false),
            Err(_) => false,
        }
    }

    fn wait_until_gone(pid: u32, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if !process_is_alive(pid) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        !process_is_alive(pid)
    }

    /// SERVELEAK regression 1 — the bench's shape: the graceful `close` path
    /// succeeds (the launcher exits by itself, `lifecycle`), but the guest it
    /// started is in its own process group and is still running. Before the fix
    /// the destroy's proof only covered the launcher's group, so it either
    /// reported a clean tree over a live guest or failed with `INTERNAL` and
    /// killed nothing. A destroy must leave no guest process behind.
    #[test]
    fn destroy_kills_the_guest_group_the_launcher_reports() {
        let dir = scratch_dir("guest-group-lifecycle");
        let script = fake_art_with_own_guest_group(&dir, false);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let guest_pid_file = dir.join("art-frames").join("guest.pid");
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let guest: u32 = std::fs::read_to_string(&guest_pid_file)
            .expect("the fake launcher wrote its guest pid")
            .trim()
            .parse()
            .expect("guest pid");
        assert!(
            process_is_alive(guest),
            "the fake guest must be running before the destroy"
        );
        assert_eq!(
            session.last_teardown(),
            None,
            "no teardown has happened yet"
        );
        let report = session.teardown().expect("teardown reports no survivors");
        assert!(
            report.is_clean(),
            "the destroy proof must be clean once the guest group is killed: {report:?}"
        );
        assert_eq!(
            session.last_teardown().map(|(path, _)| path),
            Some(TeardownPath::Lifecycle),
            "the launcher itself ended by lifecycle"
        );
        assert!(
            wait_until_gone(guest, Duration::from_secs(3)),
            "the guest process {guest} must not survive its session's destroy"
        );
        assert!(
            session.session_leftovers().is_empty(),
            "no launcher leftover may remain: {:?}",
            session.session_leftovers()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SERVELEAK regression 1b — the real `bwrap --clearenv` shape: the guest
    /// carries no session token, and the launcher exits cleanly on `close`
    /// before the teardown kills the tree. Only the recorded guest group still
    /// names the live guest; it must be killed, not reported as a permanent
    /// `PROCESS_TREE_DIRTY` survivor.
    #[test]
    fn destroy_kills_cleared_env_guest_after_launcher_exits() {
        let dir = scratch_dir("guest-group-cleared-env");
        let script = fake_art_with_own_guest_group_env(&dir, false, true);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let guest_pid_file = dir.join("art-frames").join("guest.pid");
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let guest: u32 = std::fs::read_to_string(&guest_pid_file)
            .expect("the fake launcher wrote its guest pid")
            .trim()
            .parse()
            .expect("guest pid");
        assert!(
            process_is_alive(guest),
            "the fake guest must be running before the destroy"
        );
        let report = session.teardown().expect("teardown reports no survivors");
        assert!(
            report.is_clean(),
            "the cleared-env guest group must be killed and proved empty: {report:?}"
        );
        assert!(
            wait_until_gone(guest, Duration::from_secs(3)),
            "the cleared-env guest process {guest} must not survive its session's destroy"
        );
        assert!(
            session.session_leftovers().is_empty(),
            "no guest leftover may remain: {:?}",
            session.session_leftovers()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SERVELEAK regression 2 — the graceful path fails outright: the launcher
    /// ignores `close`, so the bounded grace expires and the killed path runs.
    /// Both groups (launcher and guest) must die, and the reply must still say
    /// which path was taken.
    #[test]
    fn destroy_kills_the_whole_tree_when_close_is_ignored() {
        let dir = scratch_dir("guest-group-killed");
        let script = fake_art_with_own_guest_group(&dir, true);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let guest_pid_file = dir.join("art-frames").join("guest.pid");
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        std::env::set_var("ACOS_ART_TEARDOWN_GRACE_MS", "150");
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let guest: u32 = std::fs::read_to_string(&guest_pid_file)
            .expect("the fake launcher wrote its guest pid")
            .trim()
            .parse()
            .expect("guest pid");
        let report = session.teardown().expect("teardown reports no survivors");
        std::env::remove_var("ACOS_ART_TEARDOWN_GRACE_MS");
        assert!(
            report.is_clean(),
            "a killed tree is still a clean teardown: {report:?}"
        );
        assert_eq!(
            session.last_teardown().map(|(path, _)| path),
            Some(TeardownPath::Killed),
            "an ignored close takes the bounded-kill path"
        );
        assert!(
            wait_until_gone(guest, Duration::from_secs(3)),
            "the guest process {guest} must not survive the killed path"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SERVELEAK2/F1 regression — two sessions whose artifacts directories are
    /// prefixes/substrings of each other.
    ///
    /// Agent A runs `acos verify counter.yaml` (artifacts `out/counter`), agent B
    /// runs the same scenario from another directory (artifacts
    /// `<dir>/x/out/counter`). Both launchers therefore name `out/counter` on
    /// their command line. The old teardown SIGKILLed every `acos-art` whose
    /// command line *contained* the session's artifacts path, so destroying A
    /// killed B's live guest (and, inside one daemon, `s1` matched
    /// `…/art-sessions/s10`). This asserts the opposite: destroying one session
    /// leaves the other session's guest running, and both teardowns are clean.
    #[test]
    fn destroy_kills_only_its_own_guest_when_artifact_paths_share_a_prefix() {
        let dir = o2_scratch_dir("f1-prefix");
        let script = fake_art_with_own_guest_group(&dir, false);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        // `out/counter` (agent A) and `<dir>/x/out/counter` (agent B): one path
        // is a suffix of the other, so a substring match cannot tell them apart.
        let artifacts_a = dir.join("out").join("counter");
        let artifacts_b = dir.join("x").join("out").join("counter");
        std::fs::create_dir_all(&artifacts_a).unwrap();
        std::fs::create_dir_all(&artifacts_b).unwrap();
        let mut session_a = ArtSession::start(&apk, &artifacts_a).expect("session A starts");
        let mut session_b = ArtSession::start(&apk, &artifacts_b).expect("session B starts");
        let guest = |artifacts: &Path| -> u32 {
            std::fs::read_to_string(artifacts.join("art-frames").join("guest.pid"))
                .expect("the fake launcher wrote its guest pid")
                .trim()
                .parse()
                .expect("guest pid")
        };
        let guest_a = guest(&artifacts_a);
        let guest_b = guest(&artifacts_b);
        assert!(process_is_alive(guest_a) && process_is_alive(guest_b));

        // A's teardown must not touch B's guest.
        let report_a = session_a.teardown().expect("A tears down cleanly");
        assert!(
            report_a.is_clean(),
            "A's own tree is proved gone: {report_a:?}"
        );
        assert!(
            wait_until_gone(guest_a, Duration::from_secs(3)),
            "A's guest must be gone"
        );
        assert!(
            process_is_alive(guest_b),
            "destroying session A killed session B's live guest (F1 regression)"
        );
        // And B's own teardown still works afterwards.
        let report_b = session_b.teardown().expect("B tears down cleanly");
        assert!(report_b.is_clean(), "{report_b:?}");
        assert!(wait_until_gone(guest_b, Duration::from_secs(3)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same shape one level down: `art-sessions/s1` and
    /// `art-sessions/s10` share a directory, and `s1` is a *prefix* of `s10`.
    #[test]
    fn destroy_kills_only_its_own_guest_when_session_dirs_are_prefixes() {
        let dir = o2_scratch_dir("f1-s1-s10");
        let script = fake_art_with_own_guest_group(&dir, false);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let root = dir.join("art-sessions");
        let artifacts_1 = root.join("s1");
        let artifacts_10 = root.join("s10");
        std::fs::create_dir_all(&artifacts_1).unwrap();
        std::fs::create_dir_all(&artifacts_10).unwrap();
        let mut session_1 = ArtSession::start(&apk, &artifacts_1).expect("s1 starts");
        let mut session_10 = ArtSession::start(&apk, &artifacts_10).expect("s10 starts");
        let guest = |artifacts: &Path| -> u32 {
            std::fs::read_to_string(artifacts.join("art-frames").join("guest.pid"))
                .expect("guest pid")
                .trim()
                .parse()
                .expect("guest pid")
        };
        let guest_1 = guest(&artifacts_1);
        let guest_10 = guest(&artifacts_10);
        assert!(session_1.teardown().expect("s1 tears down").is_clean());
        assert!(wait_until_gone(guest_1, Duration::from_secs(3)));
        assert!(
            process_is_alive(guest_10),
            "destroying s1 killed s10's guest (prefix-match regression)"
        );
        assert!(session_10.teardown().expect("s10 tears down").is_clean());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SERVELEAK2/F4 regression — once a teardown has proved the tree empty the
    /// session holds **no** group id, so no later `kill(-group)` is issued and a
    /// recycled group id (another agent's `setsid`/`bwrap`) can never be hit.
    ///
    /// The seam is the process-wide count of group signals: a proven-empty
    /// session's second `teardown` and its `Drop` must both leave it unchanged.
    #[test]
    fn a_proven_empty_session_issues_no_further_group_signal() {
        let dir = o2_scratch_dir("f4-no-resignal");
        let script = fake_art_with_own_guest_group(&dir, false);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let guest: u32 = std::fs::read_to_string(dir.join("art-frames").join("guest.pid"))
            .expect("guest pid")
            .trim()
            .parse()
            .expect("guest pid");
        assert!(session.teardown().expect("teardown is clean").is_clean());
        assert!(wait_until_gone(guest, Duration::from_secs(3)));
        let settled = kill_group_signals();
        // A repeat teardown of the same session is still a clean proof...
        let again = session
            .teardown()
            .expect("a repeat teardown is still clean");
        assert!(again.is_clean(), "{again:?}");
        assert_eq!(
            kill_group_signals(),
            settled,
            "a proven-empty session must not signal a process group again (F4)"
        );
        // ...and so is dropping it.
        drop(session);
        assert_eq!(
            kill_group_signals(),
            settled,
            "Drop of a proven-empty session must not signal a process group (F4)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    pub(crate) fn art_bin_env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn o2_scratch_dir(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/o2-tests");
        let dir = root.join(format!(
            "{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The retained descriptor is a reference (path/hash/size/seq/geometry), and
    /// loading verifies the hash before handing any pixels back.
    #[test]
    fn frame_artifact_loads_lazily_and_verifies_its_hash() {
        let dir = o2_scratch_dir("artifact-hash");
        let png = dir.join("frame.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let artifact = FrameArtifact::bind(&png, 7, 1080, 2400, 420).expect("bind");
        // What is retained: identity, not pixels.
        assert_eq!(artifact.size, super::super::fake::TINY_PNG.len() as u64);
        assert_eq!(
            artifact.content_md5,
            acos_render::md5::md5_hex(super::super::fake::TINY_PNG)
        );
        assert_eq!(artifact.frame_seq, 7);
        assert_eq!(
            (
                artifact.display_width,
                artifact.display_height,
                artifact.density
            ),
            (1080, 2400, 420)
        );
        assert_eq!(
            artifact.load().expect("verified load"),
            super::super::fake::TINY_PNG
        );

        // Same size, different bytes: the recorded hash catches it.
        let mut altered = super::super::fake::TINY_PNG.to_vec();
        altered[20] ^= 0xff;
        std::fs::write(&png, &altered).unwrap();
        let error = artifact.load().expect_err("altered pixels must not load");
        assert_eq!(error.code(), ErrorCode::RenderIo, "{error}");
        assert!(
            format!("{error}").contains("FRAME_ARTIFACT_UNAVAILABLE"),
            "{error}"
        );
        assert!(format!("{error}").contains("hashes to"), "{error}");

        // A truncated file is caught by the recorded size.
        std::fs::write(&png, &super::super::fake::TINY_PNG[..20]).unwrap();
        let error = artifact.load().expect_err("truncated pixels must not load");
        assert_eq!(error.code(), ErrorCode::RenderIo, "{error}");
        assert!(
            format!("{error}").contains("bytes but was bound at"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// P2: the launcher's own digest over a trusted channel is what gets bound,
    /// and it is still proved against the bytes before any pixel is served.
    #[test]
    fn a_launcher_claimed_digest_is_bound_and_still_proved_on_load() {
        let dir = o2_scratch_dir("artifact-claimed");
        let png = dir.join("frame.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let claimed = FrameDigest {
            md5: acos_render::md5::md5_hex(super::super::fake::TINY_PNG),
            size: super::super::fake::TINY_PNG.len() as u64,
        };
        let artifact = FrameArtifact::bind_claimed(&png, 9, 1080, 2400, 420, &claimed)
            .expect("a matching claim binds");
        // The bound descriptor carries the launcher's hash, and the bytes load.
        assert_eq!(artifact.content_md5, claimed.md5);
        assert_eq!(artifact.size, claimed.size);
        assert_eq!(
            artifact.load().expect("verified load"),
            super::super::fake::TINY_PNG
        );

        // Same size, different bytes: the claim does not excuse altered pixels.
        let mut altered = super::super::fake::TINY_PNG.to_vec();
        altered[20] ^= 0xff;
        std::fs::write(&png, &altered).unwrap();
        let error = artifact.load().expect_err("altered pixels must not load");
        assert_eq!(error.code(), ErrorCode::RenderIo, "{error}");
        assert!(
            format!("{error}").contains("FRAME_ARTIFACT_UNAVAILABLE"),
            "{error}"
        );

        // A file whose size contradicts the reply is not trusted: the engine
        // hashes it itself and binds what it can prove.
        let short = &super::super::fake::TINY_PNG[..20];
        std::fs::write(&png, short).unwrap();
        let rebound = FrameArtifact::bind_claimed(&png, 9, 1080, 2400, 420, &claimed)
            .expect("the engine re-binds what it can prove");
        assert_eq!(rebound.size, short.len() as u64);
        assert_eq!(rebound.content_md5, acos_render::md5::md5_hex(short));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A missing artifact is a structured error, never an empty/stale frame.
    #[test]
    fn frame_artifact_missing_file_is_a_structured_error() {
        let dir = o2_scratch_dir("artifact-missing");
        let png = dir.join("frame.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let artifact = FrameArtifact::bind(&png, 3, 1080, 2400, 420).expect("bind");
        std::fs::remove_file(&png).unwrap();
        let error = artifact.load().expect_err("a missing artifact cannot load");
        assert_eq!(error.code(), ErrorCode::RenderIo, "{error}");
        assert!(
            format!("{error}").contains("FRAME_ARTIFACT_UNAVAILABLE"),
            "{error}"
        );
        assert!(format!("{error}").contains("is gone"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A held session keeps only the descriptor: the bytes are read from the
    /// artifact on demand, so removing the file after the bind makes the bound
    /// frame unavailable (not silently reused) and restoring it works again.
    #[test]
    fn a_held_session_loads_its_bound_frame_from_the_artifact_on_demand() {
        let dir = o2_scratch_dir("artifact-lazy");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        session.tree().expect("bind a tree");
        // Binding recorded the artifact but did not keep its bytes: the file is
        // the only home of the pixels.
        let png = dir.join("tiny.png");
        std::fs::remove_file(&png).unwrap();
        let error = session
            .bound_frame()
            .expect_err("the artifact is gone, so the frame cannot be served");
        assert!(
            format!("{error}").contains("FRAME_ARTIFACT_UNAVAILABLE"),
            "{error}"
        );
        assert!(
            session.last_frame().is_none(),
            "the infallible accessor must answer no frame, never stale pixels"
        );
        // The metadata is still retained (cheap identity) while the pixels are not.
        assert!(session.frame_info().is_some());
        // Restoring the exact bytes makes the same bound frame load again.
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let frame = session
            .bound_frame()
            .expect("the restored artifact loads")
            .expect("a frame is bound");
        assert_eq!(frame.png(), super::super::fake::TINY_PNG);
        session.close().expect("clean close");
        // W55: a closed session never serves its bound frame.
        assert!(session.last_frame().is_none());
        assert!(session.bound_frame().expect("no artifact error").is_none());
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reset rebuilds the bound frame from the replacement guest's artifact:
    /// the old cache (including its hash) is gone, and the new frame loads.
    #[test]
    fn reset_replaces_the_bound_frame_artifact() {
        let dir = o2_scratch_dir("artifact-reset");
        let script = fake_art_binary(&dir);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let first = session.frame().expect("first frame");
        let first_seq = first.frame_seq();
        assert_eq!(first.png(), super::super::fake::TINY_PNG);

        // A different artifact for the replacement guest (same path, new bytes).
        let png = dir.join("tiny.png");
        let replacement = [super::super::fake::TINY_PNG, b"-replacement"].concat();
        std::fs::write(&png, &replacement).unwrap();
        session.reset(ResetScope::Task).expect("reset relaunches");
        let after = session
            .bound_frame()
            .expect("the new artifact loads")
            .expect("reset leaves a bound frame");
        assert!(after.frame_seq() > first_seq, "{}", after.frame.label());
        assert_eq!(
            after.png(),
            replacement.as_slice(),
            "the reset must re-bind the replacement guest's artifact, not keep the old bytes"
        );
        session.close().expect("clean close");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ZPROD6: the lifecycle grace each arm gets. A zygote session has no
    /// lifecycle to wait for (its app child is the keeper's, and the shim that
    /// *is* the engine's child never exits on `close`), so its stop must not
    /// spend GL1's 300 ms bound; the exec path keeps it. The operator knob still
    /// wins for both arms, so an experiment can restore the old bound.
    #[test]
    fn only_the_exec_path_pays_the_lifecycle_grace() {
        let guard = art_bin_env_lock();
        std::env::remove_var("ACOS_ART_TEARDOWN_GRACE_MS");
        assert_eq!(teardown_grace_ms_for(false), DEFAULT_TEARDOWN_GRACE_MS);
        assert_eq!(
            teardown_grace_ms_for(true),
            DEFAULT_ZYGOTE_TEARDOWN_GRACE_MS
        );
        assert_eq!(teardown_grace_ms_for(true), 0, "no wait is the whole point");
        std::env::set_var("ACOS_ART_TEARDOWN_GRACE_MS", "120");
        assert_eq!(
            teardown_grace_ms_for(true),
            120,
            "the knob wins on both arms"
        );
        assert_eq!(teardown_grace_ms_for(false), 120);
        std::env::remove_var("ACOS_ART_TEARDOWN_GRACE_MS");
        drop(guard);
    }

    /// ZPROD6, the measured regression: the ON arm's `acos_destroy` cost 307 ms
    /// (OFF: 13 ms) and every ON reset paid the same 307 ms inside its stop
    /// phase, because the engine waited GL1's 300 ms lifecycle grace for a
    /// *shim* that never exits on `close` (`reaped_before_deadline=false`,
    /// `exit_ms=300`). With a zygote binding the stop must signal and prove
    /// instead — and still leave the whole process group gone.
    #[test]
    fn a_zygote_session_signals_and_proves_instead_of_waiting_the_grace() {
        use std::os::unix::fs::PermissionsExt;
        let dir = o2_scratch_dir("zygote-stop");
        // A session launcher in foreign-guest mode: it serves the protocol line
        // for line and **ignores** `close` — the app child lives inside the
        // keeper, and this process is only the sockets/ServiceHost shim. This is
        // the shape measured on the serve path, not a synthetic never-exiter.
        let script = dir.join("fake-acos-art-shim.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"width\":1080,\"height\":2400,\"density\":420}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"close\"'*) : ;;\n\
                 *) echo '{\"ok\":false,\"code\":\"BAD_REQUEST\",\"error\":\"no\"}' ;;\n\
               esac\n\
             done\n\
             sleep 300\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        std::env::remove_var("ACOS_ART_TEARDOWN_GRACE_MS");

        // The exec path keeps GL1's bound: the same shim costs the full grace.
        let mut exec = ArtSession::start(&apk, &dir.join("exec")).expect("exec session starts");
        assert!(exec.zygote.is_none());
        let started = Instant::now();
        let report = exec.teardown().expect("clean stop");
        let exec_ms = started.elapsed();
        assert!(
            exec_ms >= Duration::from_millis(250),
            "the exec arm still bounds the lifecycle at {} ms (waited {exec_ms:?})",
            DEFAULT_TEARDOWN_GRACE_MS
        );
        assert!(report.is_clean(), "{report:?}");
        assert_eq!(
            exec.last_teardown().map(|(path, _)| path),
            Some(TeardownPath::Killed),
            "a guest that never exits is killed, and the reply says so"
        );

        // A zygote session: the same shim, but the app child is the keeper's.
        let mut zg =
            ArtSession::start(&apk, &dir.join("zg")).expect("zygote-shaped session starts");
        zg.zygote = Some(ZygoteBinding {
            host: Arc::new(ZygoteHost::disabled()),
            key: zygote_key_of(&apk, &[], "report", "on", &[], "light", None),
            facts: ZygoteFacts {
                tag: 0,
                child_pid: 0,
                run_root: dir.join("zg/run"),
                boot_epoch: "test-epoch".into(),
            },
        });
        let started = Instant::now();
        let report = zg.teardown().expect("clean zygote stop");
        let zg_ms = started.elapsed();
        // SCENHYG: the claim is *relative* — a zygote stop signals and proves,
        // it does not wait the lifecycle grace the exec arm must wait (the
        // arm above measured >= 250 ms). An absolute 100 ms bound made this a
        // host-load flake (122 ms on a loaded host); comparing with the exec
        // arm measured in the same run keeps the teeth (a wait would be within
        // a few ms of it) without measuring the scheduler.
        assert!(
            zg_ms + Duration::from_millis(50) < exec_ms,
            "a zygote stop must not wait a lifecycle its shim cannot deliver: \
             zygote {zg_ms:?} vs exec {exec_ms:?}"
        );
        assert!(report.is_clean(), "{report:?}");
        assert!(report.survivors.is_empty(), "{report:?}");
        assert!(report.verified, "the group is still proven, never assumed");
        assert_eq!(
            zg.last_teardown().map(|(path, _)| path),
            Some(TeardownPath::Killed)
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The stop must return when the guest exits, not on the next tick of a
    /// 50 ms poll (D-M6: 105 ms p50 for a ~5 ms exit), and still prove the
    /// whole process group empty.
    #[test]
    fn stop_returns_promptly_and_leaves_no_survivor() {
        use std::os::unix::fs::PermissionsExt;
        let dir = o2_scratch_dir("stop-wait");
        let script = dir.join("fake-acos-art-slow-close.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"width\":1080,\"height\":2400,\"density\":420}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"close\"'*) sleep 0.010; exit 0 ;;\n\
                 *) echo '{\"ok\":false,\"code\":\"BAD_REQUEST\",\"error\":\"no\"}' ;;\n\
               esac\n\
             done\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let started = Instant::now();
        let report = session.teardown().expect("clean stop");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(45),
            "stop quantised to the old 50 ms poll: {elapsed:?}"
        );
        assert!(report.is_clean(), "{report:?}");
        assert!(report.survivors.is_empty(), "{report:?}");
        assert!(report.verified, "the group must be proven, not assumed");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// S3b: a fake `acos-art` that fails its **second** start (the first reset
    /// attempt) exactly like the N=20 class-B incident: it writes the session's
    /// own `session-exit.json` (guest exit 1 after resume, malformed
    /// `addToDisplayAsUser` reply) and exits 1 before its ready line. Every
    /// other start serves the ordinary interactive protocol, so the third
    /// spawn is the retry and is observable through `<dir>/starts.log`.
    fn transport_failing_art_binary(dir: &Path, attempt_exit_json: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let starts = dir.join("starts.log");
        let script = dir.join("fake-acos-art-s3b.sh");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str(&format!("starts='{}'\n", starts.display()));
        body.push_str("out=''\n");
        body.push_str("while [ $# -gt 0 ]; do\n");
        body.push_str("  case \"$1\" in\n");
        body.push_str("    --out) out=$2; shift 2 ;;\n");
        body.push_str("    *) shift ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        body.push_str("n=0\n");
        body.push_str("[ -f \"$starts\" ] && n=$(cat \"$starts\")\n");
        body.push_str("n=$((n+1))\n");
        body.push_str("printf '%s\\n' \"$n\" > \"$starts\"\n");
        body.push_str("if [ \"$n\" = 2 ]; then\n");
        body.push_str(&format!(
            "  cp '{}' \"$out/session-exit.json\"\n",
            attempt_exit_json.display()
        ));
        body.push_str(&format!(
            "  cp '{}' \"$out/live-session.json\"\n",
            attempt_exit_json.display()
        ));
        body.push_str("  exit 1\n");
        body.push_str("fi\n");
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str(&format!(
            "      echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"tree\":{{\"nodes\":[{{\"class\":\"android.widget.TextView\",\"text\":\"Counter\",\"children\":[]}}]}}}}'\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str("      echo '{\"ok\":false,\"code\":\"UNSUPPORTED_ANDROID_API\",\"error\":\"unsupported\"}'\n");
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    /// S3b: the bounded relaunch retry must **actually fire**. The classifier
    /// test above only proves the string match; this proves the whole path:
    /// a host-transport relaunch failure (the N=20 class-B shape) is retried
    /// exactly once, the first attempt's own evidence is preserved verbatim,
    /// the reset succeeds on the retry and the retry is stated, never silent.
    #[test]
    fn reset_retries_a_host_transport_relaunch_once_and_preserves_the_first_failure() {
        let dir = o2_scratch_dir("relaunch-retry-fires");
        // The N=20 evidence verbatim (see results/bench/S3ab-evidence/
        // repro-n20-binder-parcel/session-exit.json): the guest could not parse
        // the addToDisplayAsUser reply and exited 1 after the Activity resumed.
        let injected = concat!(
            "{\"code\":\"GUEST_EXIT_AFTER_RESUME\",\"guest_exit\":1,\"guest_signal\":null,",
            "\"stdout_tail\":[\"E/Parcel: ipcSetDataReference: unsupported type object ",
            "(7209057) at offset 16\",\"Adding window failed\"]}\n"
        );
        let exit_json = dir.join("first-attempt-session-exit.json");
        std::fs::write(&exit_json, injected).unwrap();
        let script = transport_failing_art_binary(&dir, &exit_json);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let starts = dir.join("starts.log");
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        assert_eq!(std::fs::read_to_string(&starts).unwrap().trim(), "1");
        assert!(
            session.relaunch_retry().is_none(),
            "a first start never retries"
        );
        let before = session.frame().expect("first frame").frame_seq();

        session
            .reset(ResetScope::Task)
            .expect("the host-transport relaunch failure is retried and succeeds");
        // Three spawns: the original guest, the injected failure, the retry.
        assert_eq!(
            std::fs::read_to_string(&starts).unwrap().trim(),
            "3",
            "the retry must be a real new acos-art process"
        );
        let retry = session
            .relaunch_retry()
            .expect("the reset must state that it retried");
        assert_eq!(retry.get("attempts").and_then(|v| v.as_u64()), Some(2));
        let reason = retry
            .get("reason")
            .and_then(|v| v.as_str())
            .expect("the retry names its reason");
        assert!(
            reason.contains("binder") || reason.contains("window add"),
            "unexpected retry reason: {reason}"
        );
        assert!(
            retry
                .get("first_failure")
                .and_then(|v| v.as_str())
                .is_some_and(|text| text.contains("LIVE_FRAME_UNAVAILABLE")),
            "the first failure must be carried, not replaced: {retry}"
        );
        // The first attempt's own evidence is byte-identical, and the retry
        // record exists both beside it and at the artifacts root.
        let preserved = dir.join("relaunch-retry-1/session-exit.json");
        assert_eq!(
            std::fs::read(&preserved).expect("preserved session-exit.json"),
            injected.as_bytes(),
            "the first failure's session-exit.json must be preserved verbatim"
        );
        assert!(dir.join("relaunch-retry-1/relaunch-retry.json").is_file());
        assert!(dir.join("relaunch-retry.json").is_file());

        // The relaunched guest is live: the retry is a real recovery, not a pass.
        let after = session.frame().expect("the retried guest serves a frame");
        assert!(
            after.frame_seq() > before,
            "{} -> {}",
            before,
            after.frame_seq()
        );
        session.close().expect("clean close");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// S3b: the retry is bounded to **host transport**. An ordinary app startup
    /// wall must fail the reset on the first attempt, with no second spawn and
    /// no retry record — a bounded retry must never hide an app failure.
    #[test]
    fn reset_does_not_retry_an_app_startup_wall() {
        let dir = o2_scratch_dir("relaunch-retry-app-wall");
        let injected = concat!(
            "{\"code\":\"GUEST_EXIT_AFTER_RESUME\",\"guest_exit\":1,\"guest_signal\":null,",
            "\"stdout_tail\":[\"java.lang.RuntimeException: Application onCreate threw\"]}\n"
        );
        let exit_json = dir.join("first-attempt-session-exit.json");
        std::fs::write(&exit_json, injected).unwrap();
        let script = transport_failing_art_binary(&dir, &exit_json);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let starts = dir.join("starts.log");
        let _art_bin_guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let error = session
            .reset(ResetScope::Task)
            .expect_err("an app wall must fail the reset");
        assert!(
            error.to_string().contains("LIVE_FRAME_UNAVAILABLE"),
            "the failure must stay visible: {error}"
        );
        assert_eq!(
            std::fs::read_to_string(&starts).unwrap().trim(),
            "2",
            "an app wall must not be retried: only the original start and one relaunch"
        );
        assert!(session.relaunch_retry().is_none());
        assert!(!dir.join("relaunch-retry-1").exists());
        assert!(!dir.join("relaunch-retry.json").exists());
        // A failed relaunch is a provably dead session (W55), never a stale frame.
        assert!(session.last_frame().is_none());
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_host_transport_startup_failures_are_retryable() {
        let dir = scratch_dir("relaunch-retry-classify");
        std::fs::create_dir_all(dir.join("art-frames")).unwrap();
        let write = |body: &str| {
            std::fs::write(dir.join("art-frames/session-exit.json"), body).unwrap();
        };
        let error = |text: &str| BackendError::Protocol {
            code: acos_protocol::ErrorCode::GuestExited,
            detail: text.to_string(),
            hint: None,
            details: None,
        };
        // A real app wall is never retried.
        write(
            r#"{"code":"GUEST_EXITED","guest_exit":1,"stdout_tail":["Application onCreate threw"]}"#,
        );
        assert!(relaunch_transport_reason(&error("GUEST_EXITED"), &dir).is_none());
        // The S3b host classes are.
        write(
            r#"{"code":"GUEST_EXIT_AFTER_RESUME","guest_exit":1,"logd_tail":["vsync thread: Resource temporarily unavailable (os error 11)"]}"#,
        );
        assert!(relaunch_transport_reason(&error("GUEST_EXITED"), &dir)
            .unwrap()
            .contains("vsync thread"));
        write(
            r#"{"code":"GUEST_EXIT_AFTER_RESUME","guest_exit":1,"stdout_tail":["E/Parcel: ipcSetDataReference: unsupported type object (7209057) at offset 16","Adding window failed"]}"#,
        );
        assert!(relaunch_transport_reason(&error("GUEST_EXITED"), &dir).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- G3f1: the launch's content wait ---------------------------------- //
    //
    // A fake `acos-art` that answers the interactive protocol with the *launch
    // skeleton* first and, for a request that carries `baseline_tree`, with the
    // app's content — or with nothing at all. It records every request so a test
    // can prove how many traversals a launch actually paid for.

    const FAKE_SKELETON: &str = concat!(
        r#"{"nodes":[{"class":"com.android.internal.policy.DecorView","children":[{"class":"android.widget.FrameLayout","children":[{"class":"android.widget.LinearLayout","children":[{"class":"android.widget.FrameLayout","children":[{"class":"com.facebook.react.ReactRootView"}]}]}]}]}]}"#
    );
    const FAKE_CONTENT: &str = concat!(
        r#"{"nodes":[{"class":"com.android.internal.policy.DecorView","children":[{"class":"android.widget.FrameLayout","children":[{"class":"android.widget.TextView","text":"Set up RefApp","children":[]}]}]}]}"#
    );

    fn g3f1_scratch(name: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.cache/g3f1-tests");
        let dir = root.join(format!(
            "{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `mode`: `content-first` | `late` | `never` | `unsettled-change` |
    /// `skeleton-animating` | `unsettled-first`.
    ///
    /// FB2c: the frame identity (`frame_seq`/`md5`) is what the placeholder
    /// verdict measures, so the fake is explicit about it: `never` re-publishes
    /// one stored frame (constant identity, like an app whose SoLoader loop never
    /// mounts), every other mode publishes a new one.
    fn fake_first_frame_art(dir: &Path, mode: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let png = dir.join("tiny.png");
        std::fs::write(&png, super::super::fake::TINY_PNG).unwrap();
        let script = dir.join("fake-acos-art.sh");
        let requests = dir.join("requests.log");
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("seq=0\ngated=0\nstartns=$(date +%s%N)\n");
        body.push_str(&format!("requests='{}'\n", requests.display()));
        body.push_str(&format!("png='{}'\n", png.display()));
        // The mode lives in a file so a test can change the app's behaviour
        // mid-session (FB2c: a placeholder that later mounts).
        let mode_file = dir.join("mode.txt");
        std::fs::write(&mode_file, mode).unwrap();
        body.push_str(&format!("mode='{mode}'\n"));
        body.push_str(&format!("mode_file='{}'\n", mode_file.display()));
        body.push_str(&format!("skeleton='{FAKE_SKELETON}'\n"));
        body.push_str(&format!("content='{FAKE_CONTENT}'\n"));
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  printf '%s\\n' \"$line\" >> \"$requests\"\n");
        body.push_str("  mode=$(cat \"$mode_file\")\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str("      seq=$((seq+1))\n");
        // A `pixels:false` request gets no PNG (like the real launcher).
        body.push_str("      case \"$line\" in *'\"pixels\":false'*) pngf= ;; *) pngf=\"\\\"png\\\":\\\"$png\\\",\" ;; esac\n");
        body.push_str("      fseq=$seq\n");
        body.push_str("      fmd5=m$seq\n");
        body.push_str("      if [ \"$mode\" = never ]; then fseq=1; fmd5=m1; fi\n");
        // GATEFIX (F1): the real launcher answers with its *cached* frame while
        // the app is still booting, so the frame identity does not move until the
        // app draws. `slow-mount` reproduces that: a constant skeleton identity
        // for the first 400 ms, then the app's content.
        body.push_str("      elapsed=0\n");
        body.push_str("      if [ \"$mode\" = slow-mount ]; then now=$(date +%s%N); elapsed=$(( (now - startns) / 1000000 )); fi\n");
        body.push_str("      if [ \"$mode\" = slow-mount ] && [ \"$elapsed\" -lt 400 ]; then fseq=1; fmd5=m1; fi\n");
        body.push_str("      case \"$line\" in\n");
        body.push_str("        *'baseline_tree'*)\n");
        body.push_str("          gated=$((gated+1))\n");
        body.push_str("          case \"$mode\" in\n");
        body.push_str("            late)\n");
        body.push_str("              echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$content,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":true,\\\"bound\\\":\\\"strict-event\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("              ;;\n");
        body.push_str("            never)\n");
        body.push_str("              echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$skeleton,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":false,\\\"bound\\\":\\\"timeout\\\",\\\"reason\\\":\\\"tree-unchanged\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("              ;;\n");
        body.push_str("            skeleton-animating)\n");
        body.push_str("              echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$skeleton,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":false,\\\"bound\\\":\\\"timeout\\\",\\\"reason\\\":\\\"animating\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("              ;;\n");
        body.push_str("            late-change-draw)\n");
        body.push_str("              echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$content,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":false,\\\"bound\\\":\\\"change-draw\\\",\\\"awaited\\\":\\\"tree-change\\\",\\\"changed_since_baseline\\\":true}}\"\n");
        body.push_str("              ;;\n");
        body.push_str("            unsettled-first)\n");
        body.push_str("              echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$content,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":true,\\\"bound\\\":\\\"strict-event\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("              ;;\n");
        body.push_str("            slow-mount)\n");
        body.push_str("              if [ \"$elapsed\" -ge 400 ]; then\n");
        body.push_str("                echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$content,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":true,\\\"bound\\\":\\\"strict-event\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("              else\n");
        body.push_str("                echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$skeleton,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":false,\\\"bound\\\":\\\"timeout\\\",\\\"reason\\\":\\\"tree-unchanged\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("              fi\n");
        body.push_str("              ;;\n");
        body.push_str("            wait-dies)\n");
        body.push_str("              echo '{\"ok\":false,\"cmd\":\"tree\",\"code\":\"INTERNAL\",\"error\":\"the guest stopped answering\"}'\n");
        body.push_str("              ;;\n");
        body.push_str("            unsettled-change)\n");
        body.push_str("              echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$content,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":false,\\\"bound\\\":\\\"timeout\\\",\\\"reason\\\":\\\"animating\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("              ;;\n");
        body.push_str("          esac\n");
        body.push_str("          ;;\n");
        body.push_str("        *)\n");
        body.push_str("          tree=$skeleton\n");
        body.push_str("          [ \"$mode\" = content-first ] && tree=$content\n");
        body.push_str("          if [ \"$mode\" = slow-mount ] && [ \"$elapsed\" -ge 400 ]; then tree=$content; fi\n");
        body.push_str("          if [ \"$mode\" = wait-dies ]; then\n");
        body.push_str("            echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$skeleton,\\\"settle\\\":{\\\"mode\\\":\\\"fast\\\",\\\"settled\\\":true,\\\"bound\\\":\\\"probe-fresh\\\"}}\"\n");
        body.push_str("            continue\n");
        body.push_str("          fi\n");
        body.push_str("          if [ \"$mode\" = unsettled-first ]; then\n");
        body.push_str("            echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$tree,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":false,\\\"bound\\\":\\\"timeout\\\",\\\"reason\\\":\\\"animating\\\",\\\"awaited\\\":\\\"tree-change\\\"}}\"\n");
        body.push_str("          else\n");
        body.push_str("            echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"tree\\\",\\\"frame_seq\\\":$fseq,\\\"md5\\\":\\\"$fmd5\\\",$pngf\\\"tree\\\":$tree,\\\"settle\\\":{\\\"mode\\\":\\\"strict\\\",\\\"settled\\\":true,\\\"bound\\\":\\\"strict-event\\\"}}\"\n");
        body.push_str("          fi\n");
        body.push_str("          ;;\n");
        body.push_str("      esac\n");
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str("    *)\n");
        body.push_str("      echo '{\"ok\":false,\"code\":\"BAD_REQUEST\",\"error\":\"no\"}'\n");
        body.push_str("      ;;\n");
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    fn start_fake_first_frame(dir: &Path, mode: &str) -> ArtSession {
        let script = fake_first_frame_art(dir, mode);
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        std::env::set_var("ACOS_ART_BIN", &script);
        ArtSession::start(&apk, dir).expect("fake session starts")
    }

    /// Late content: the launch's own traversal binds the skeleton, the event
    /// wait returns the app's content frame, and the launch reports one wait.
    #[test]
    fn g3f1_late_content_binds_the_content_frame() {
        let dir = g3f1_scratch("late");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "late");
        let tree = session
            .ensure_launch_tree("strict", true)
            .expect("launch binds");
        let report = session.first_frame_report().expect("report");
        assert_eq!(report.traversals, 2, "{report:?}");
        assert_eq!(report.event_waits, 1, "{report:?}");
        assert!(
            !report.placeholder,
            "content must not be a placeholder: {report:?}"
        );
        assert!(report.settled, "a settled content bind says so: {report:?}");
        assert_eq!(report.bound.as_deref(), Some("strict-event"), "{report:?}");
        assert_eq!(report.nodes, ui_tree_node_count(&tree.nodes));
        assert!(
            ui_tree_has_app_text(&tree.nodes),
            "the bound tree is the content frame"
        );
        assert!(
            !first_frame_is_unmounted(&tree),
            "content must not be treated as unmounted"
        );
        // The wait is a *change* request: it carried the skeleton as its
        // baseline and the remaining wall-clock budget.
        let requests = std::fs::read_to_string(dir.join("requests.log")).unwrap();
        assert_eq!(
            requests.matches("\"cmd\":\"tree\"").count(),
            2,
            "exactly one launch traversal + one event wait: {requests}"
        );
        assert!(
            requests.contains("\"baseline_tree\""),
            "the wait must hand the skeleton back as the baseline: {requests}"
        );
        assert!(
            requests.contains("\"settle_timeout_ms\""),
            "the wait must be bounded by the wall clock: {requests}"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Content never arrives: the label is a placeholder, the frame is the
    /// skeleton and the settle verdict is rolled back to the last settled
    /// traversal (never the timed-out one).
    #[test]
    fn g3f1_missing_content_stays_a_labelled_placeholder() {
        let dir = g3f1_scratch("never");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "never");
        std::env::set_var("ACOS_ART_FIRST_FRAME_MS", "60");
        let tree = session
            .ensure_launch_tree("strict", true)
            .expect("launch binds a placeholder");
        std::env::remove_var("ACOS_ART_FIRST_FRAME_MS");
        let report = session.first_frame_report().expect("report");
        assert!(report.placeholder, "an unmounted frame is a placeholder: {report:?}");
        // GATEFIX (F1): the wait is bounded by the content *window*, so a fake
        // that answers instantly is observed again (paced) until the window has
        // run out. Every observation after the launch's own traversal is a gated
        // change request, and the verdict rests on the whole window.
        assert!(report.traversals >= 2, "{report:?}");
        assert_eq!(report.event_waits, report.traversals - 1, "{report:?}");
        assert!(report.window_spent, "{report:?}");
        assert_eq!(report.window_ms, 60, "{report:?}");
        assert!(
            report.settled,
            "the rolled-back frame is the settled skeleton: {report:?}"
        );
        assert_eq!(report.bound.as_deref(), Some("strict-event"), "{report:?}");
        assert!(
            first_frame_is_bare_skeleton(&tree),
            "the placeholder is the skeleton itself, not invented content"
        );
        let settle = session.last_tree_settle().expect("settle block");
        assert_eq!(
            settle.get("settled").and_then(|v| v.as_bool()),
            Some(true),
            "a timed-out retry must roll the settle verdict back to the settled one: {settle}"
        );
        assert_eq!(
            settle.get("bound").and_then(|v| v.as_str()),
            Some("strict-event"),
            "{settle}"
        );
        // FB2c: the placeholder needed evidence beyond the tree — the frame
        // never moved (constant identity, identical pixels) — and the label is
        // what refuses a screenshot.
        assert!(!report.frames_advanced, "{report:?}");
        assert!(report.pixels_compared, "{report:?}");
        assert!(!report.pixels_changed, "{report:?}");
        assert!(session.placeholder_frame());
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB2c item 1: a text-free skeleton whose pixels **change** is a mounted,
    /// image-only screen (a custom `View`, a SurfaceView/GL surface, an
    /// image-only activity, Flutter without semantics). The node count alone used
    /// to call it a placeholder — a blocked verdict on both routes. It is a pass
    /// with a `placeholder_suspect` warning now.
    #[test]
    fn fb2c_a_skeleton_with_changing_pixels_passes_with_a_suspect_warning() {
        let dir = g3f1_scratch("skeleton-animating");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "skeleton-animating");
        let apk = dir.join("fake.apk");
        let outcome = session
            .launch(&apk)
            .expect("a text-free mounted screen must not be a blocked launch");
        let report = session.first_frame_report().expect("report");
        assert!(
            !report.placeholder,
            "changing pixels are app frame: {report:?}"
        );
        assert!(
            report.suspect,
            "…but the skeleton is still a suspicion: {report:?}"
        );
        assert!(
            report.pixels_compared && report.pixels_changed,
            "{report:?}"
        );
        assert!(
            !session.placeholder_frame(),
            "a suspect frame is not a placeholder: no screenshot may be refused"
        );
        assert_eq!(
            outcome.detail["first_frame"]["placeholder_suspect"],
            serde_json::json!(true),
            "the launch reply carries the warning: {}",
            outcome.detail
        );
        assert_eq!(
            outcome.detail["first_frame"]["placeholder"],
            serde_json::json!(false),
            "{}",
            outcome.detail
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB2c item 2: a first traversal that does not settle (an animating splash)
    /// used to answer `placeholder` with `waited_ms: 0` — the content budget never
    /// ran. The wait now runs first and the launch binds the content frame.
    #[test]
    fn fb2c_an_unsettled_first_traversal_still_spends_the_content_budget() {
        let dir = g3f1_scratch("unsettled-first");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "unsettled-first");
        let tree = session
            .ensure_launch_tree("strict", true)
            .expect("the wait binds the content frame");
        let report = session.first_frame_report().expect("report");
        assert_eq!(report.traversals, 2, "the content wait ran: {report:?}");
        assert_eq!(report.event_waits, 1, "{report:?}");
        assert!(!report.placeholder && !report.suspect, "{report:?}");
        assert!(
            ui_tree_has_app_text(&tree.nodes),
            "the bound tree is the app's content, not the splash skeleton"
        );
        assert_eq!(report.budget_ms, first_frame_budget_ms(), "{report:?}");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// GATEFIX (F1, the v0.3.0 release-blocker): on a quiet host a `launch` step
    /// that carried `settle: content` answered `PLACEHOLDER_CONTENT` (2 of 32
    /// matrix negatives passed on a busy host and failed here). The launch's own
    /// traversal is `fast`, and the mount wait inherited the fast rule's missing
    /// gate: eight samples of the guest's stale skeleton cost ~0 ms, so the
    /// window was declared a placeholder before the app ever ran.
    ///
    /// The rule (ADR-0032 amendment): a placeholder needs the skeleton to be
    /// stable over the whole content **window**, confirmed by the guest's change
    /// signal — not N traversals. This test mounts the app 400 ms after the
    /// launch frame: before the fix the launch bound the skeleton in <1 ms and
    /// reported `placeholder`; now the wait asks the guest for its next committed
    /// tree state, keeps observing until content arrives, and binds it.
    #[test]
    fn gatefix_a_slow_mount_is_never_called_a_placeholder() {
        let dir = g3f1_scratch("slow-mount");
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_FIRST_FRAME_MS", "3000");
        let mut session = start_fake_first_frame(&dir, "slow-mount");
        let started = Instant::now();
        let tree = session
            .ensure_launch_tree("fast", false)
            .expect("a slow mount binds the app's frame");
        let elapsed = started.elapsed();
        std::env::remove_var("ACOS_ART_FIRST_FRAME_MS");
        let report = session.first_frame_report().expect("report");
        assert!(
            ui_tree_has_app_text(&tree.nodes),
            "the app's content is the frame, not the skeleton: {report:?}"
        );
        assert!(
            !report.placeholder && !report.suspect,
            "content that mounted inside the window is never a placeholder: {report:?}"
        );
        assert!(report.event_waits >= 1, "the wait is a change request: {report:?}");
        assert!(
            elapsed >= Duration::from_millis(300),
            "the wait has to give the app time to draw (was {elapsed:?}): {report:?}"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The other half of the same rule: a launch that really never mounts is
    /// still a placeholder, but only after the whole window was observed — never
    /// from a burst of samples taken within a millisecond of the window mount.
    #[test]
    fn gatefix_a_real_placeholder_still_blocks_after_the_window() {
        let dir = g3f1_scratch("never-window");
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_FIRST_FRAME_MS", "150");
        let mut session = start_fake_first_frame(&dir, "never");
        let started = Instant::now();
        let tree = session
            .ensure_launch_tree("fast", false)
            .expect("the launch binds the window it observed");
        let elapsed = started.elapsed();
        std::env::remove_var("ACOS_ART_FIRST_FRAME_MS");
        let report = session.first_frame_report().expect("report");
        assert!(!ui_tree_has_app_text(&tree.nodes));
        assert!(report.placeholder, "a skeleton that never mounted is a placeholder: {report:?}");
        assert!(!report.suspect, "{report:?}");
        assert!(
            report.window_spent && report.window_ms >= 150,
            "the verdict rests on the whole window: {report:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(100),
            "the verdict cannot come from a burst (was {elapsed:?}): {report:?}"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A wait whose guest stops answering cannot prove either outcome. It is the
    /// guest's error, never a `placeholder` claim about an app that had no
    /// window — the fail-closed half of the F1 rule.
    #[test]
    fn gatefix_a_wait_that_cannot_observe_the_window_is_not_a_placeholder() {
        let dir = g3f1_scratch("wait-dies");
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_FIRST_FRAME_MS", "3000");
        let mut session = start_fake_first_frame(&dir, "wait-dies");
        let error = session
            .ensure_launch_tree("fast", false)
            .expect_err("a guest that stops answering must not become a placeholder");
        std::env::remove_var("ACOS_ART_FIRST_FRAME_MS");
        let text = error.to_string();
        assert!(
            text.contains("INTERNAL") || text.contains("guest stopped answering"),
            "the guest's own failure is reported: {error}"
        );
        assert!(
            session.first_frame_report().is_none(),
            "no verdict may be published from a wait that could not observe"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB2c item 4: the placeholder label is not sticky. Once a later frame
    /// carries content the session answers from that frame, so a second launch or
    /// a screenshot is not refused forever.
    #[test]
    fn fb2c_a_placeholder_is_cleared_once_a_later_frame_has_content() {
        let dir = g3f1_scratch("sticky");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "never");
        std::env::set_var("ACOS_ART_FIRST_FRAME_MS", "60");
        session
            .ensure_launch_tree("strict", true)
            .expect("the launch binds");
        std::env::remove_var("ACOS_ART_FIRST_FRAME_MS");
        assert!(session.placeholder_frame(), "the launch is a placeholder");
        // The app mounts after all (the fake reads its mode each request).
        std::fs::write(dir.join("mode.txt"), "content-first").unwrap();
        let tree = session
            .tree_with_settle("strict")
            .expect("a later traversal");
        assert!(
            ui_tree_has_app_text(&tree.nodes),
            "the frame has content now"
        );
        assert!(
            !session.placeholder_frame(),
            "the placeholder label must clear when content arrives"
        );
        assert!(
            session.first_frame_report().is_none(),
            "a cleared report is cleared, not silently rewritten"
        );
        // …and the screenshot path works again (no `NO_FRESH_FRAME` forever).
        // …a second launch is judged on the current frame, not refused, and its
        // own PNG is what a screenshot serves.
        session
            .ensure_launch_tree("strict", true)
            .expect("a relaunch after the app mounted is not blocked");
        session
            .request_tree_with("strict", true)
            .expect("a traversal with pixels");
        let tree = session.require_cached_tree().expect("bound tree");
        assert!(!session.placeholder_frame());
        let (path, seq, _md5, bytes) = session
            .screenshot_source()
            .expect("pixels of the content frame");
        assert!(path.is_file() && bytes > 0);
        assert_eq!(seq, tree.frame.frame_seq);
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB2c item 3: `reset` binds the relaunched guest's first frame through the
    /// same content wait and placeholder verdict a launch uses. A relaunch that
    /// never mounts is `PLACEHOLDER_CONTENT`, not a `first_frame` pass.
    #[test]
    fn fb2c_a_reset_that_never_mounts_is_blocked() {
        let dir = g3f1_scratch("reset-never");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "never");
        std::env::set_var("ACOS_ART_FIRST_FRAME_MS", "60");
        let error = session
            .reset(ResetScope::Task)
            .expect_err("a relaunch that never mounts is not a pass");
        std::env::remove_var("ACOS_ART_FIRST_FRAME_MS");
        match &error {
            BackendError::Error { code, detail } => {
                assert_eq!(*code, crate::engine::ErrorCode::PlaceholderContent);
                assert!(detail.contains("placeholder-content"), "{detail}");
                assert!(detail.contains("ACOS_ART_FIRST_FRAME_MS"), "{detail}");
            }
            other => panic!("expected PLACEHOLDER_CONTENT, got {other:?}"),
        }
        assert!(session.last_frame().is_none(), "no stale frame survives");
        assert!(!session.placeholder_frame());
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FB2c item 5/6: the screenshot source is the frame the tree is bound to.
    /// A tree bound without pixels is refused instead of being paired with a
    /// newer capture.
    #[test]
    fn fb2c_a_screenshot_never_comes_from_a_newer_frame_than_the_tree() {
        let dir = g3f1_scratch("shot-frame");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "late");
        session
            .ensure_launch_tree("strict", true)
            .expect("the launch binds");
        let (path, seq, _md5, bytes) = session.screenshot_source().expect("the bound PNG");
        assert!(path.is_file() && bytes > 0);
        assert_eq!(Some(seq), session.frame_info().map(|info| info.0));
        // A tree traversal without pixels has no artifact of its own.
        session
            .tree_with_settle("strict")
            .expect("a pixels:false traversal");
        let error = session
            .screenshot_source()
            .expect_err("a tree without its own pixels must not borrow a newer frame");
        assert!(
            error.to_string().contains("NO_FRESH_FRAME") || error.to_string().contains("frame"),
            "{error}"
        );
        // The screenshot path asks the *same traversal* for pixels, so the tree
        // and the PNG of one reply are one frame.
        let tree = session
            .tree_with_settle_pixels("strict", true)
            .expect("a traversal that captures");
        let (path, seq, _md5, bytes) = session.screenshot_source().expect("the same frame's PNG");
        assert!(path.is_file() && bytes > 0);
        assert_eq!(
            seq, tree.frame.frame_seq,
            "screenshot.frame_seq == tree.frame_seq"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A screen that never goes quiet (RefApp's welcome timeline) still commits
    /// draws: the wait ends on the app's next draw commit, the frame is the
    /// content frame, and the reply says `settled:false` instead of pretending a
    /// quiet screen.
    #[test]
    fn g3f1_draw_commit_binds_content_and_says_it_is_not_settled() {
        let dir = g3f1_scratch("change-draw");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "late-change-draw");
        let tree = session
            .ensure_launch_tree("strict", true)
            .expect("launch binds");
        let report = session.first_frame_report().expect("report");
        assert_eq!(report.traversals, 2, "{report:?}");
        assert_eq!(report.event_waits, 1, "{report:?}");
        assert!(!report.placeholder, "content is content: {report:?}");
        assert!(
            !report.settled,
            "a draw-commit bind is fresh, not settled, and must say so: {report:?}"
        );
        assert_eq!(report.bound.as_deref(), Some("change-draw"), "{report:?}");
        assert!(ui_tree_has_app_text(&tree.nodes));
        // The frame is not assertion evidence: the settle block keeps
        // `settled:false`, so an assertion can never rest on it.
        let settle = session.last_tree_settle().expect("settle block");
        assert_eq!(
            settle.get("settled").and_then(|v| v.as_bool()),
            Some(false),
            "{settle}"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A changed but unsettled retry also rolls back: the wait can never turn a
    /// passing launch into a TIMEOUT, and never binds a frame it cannot prove.
    #[test]
    fn g3f1_unsettled_retry_rolls_back_to_the_settled_traversal() {
        let dir = g3f1_scratch("unsettled");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "unsettled-change");
        let tree = session
            .ensure_launch_tree("strict", true)
            .expect("launch binds");
        let report = session.first_frame_report().expect("report");
        // FB2c: the retry *saw* app content (a newer frame with different
        // pixels), it just never settled. The launch is not a blocked
        // placeholder any more (the frame moved) — it keeps the settled skeleton
        // as its bound frame and carries the `placeholder_suspect` warning, so no
        // assertion can rest on a frame the launch could not prove.
        assert!(!report.placeholder, "{report:?}");
        assert!(report.suspect, "{report:?}");
        assert_eq!(report.traversals, 2, "{report:?}");
        assert!(
            first_frame_is_bare_skeleton(&tree),
            "an unsettled retry rolls the frame back to the settled skeleton"
        );
        let settle = session.last_tree_settle().expect("settle block");
        assert_eq!(
            settle.get("settled").and_then(|v| v.as_bool()),
            Some(true),
            "the rolled-back verdict is the settled one: {settle}"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An app whose first frame already carries content pays ZERO extra
    /// traversals: no baseline request is ever sent.
    #[test]
    fn g3f1_content_first_pays_no_extra_traversal() {
        let dir = g3f1_scratch("content-first");
        let _guard = art_bin_env_lock();
        let mut session = start_fake_first_frame(&dir, "content-first");
        let tree = session
            .ensure_launch_tree("strict", true)
            .expect("launch binds");
        let report = session.first_frame_report().expect("report");
        assert_eq!(report.traversals, 1, "{report:?}");
        assert_eq!(report.event_waits, 0, "{report:?}");
        // The single traversal's own wall time (a forked shell answers in ~1 ms);
        // no content wait ran, which `event_waits == 0` and the request count prove.
        assert!(report.waited_ms < 250, "{report:?}");
        assert!(!report.placeholder, "{report:?}");
        assert!(report.settled, "{report:?}");
        assert!(ui_tree_has_app_text(&tree.nodes));
        let requests = std::fs::read_to_string(dir.join("requests.log")).unwrap();
        assert_eq!(
            requests.matches("\"cmd\":\"tree\"").count(),
            1,
            "a content-first launch must not re-traverse: {requests}"
        );
        assert!(!requests.contains("\"baseline_tree\""), "{requests}");
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A guest that dies before its first frame keeps its evidence under the
    /// session's artifacts and is classified (G3f1/b).
    #[test]
    fn g3f1_prelaunch_guest_exit_keeps_evidence_and_is_classified() {
        use std::os::unix::fs::PermissionsExt;
        let dir = g3f1_scratch("prelaunch-exit");
        let script = dir.join("fake-acos-art.sh");
        let out = dir.join("art-frames");
        std::fs::create_dir_all(&out).unwrap();
        let mut body = String::new();
        body.push_str("#!/bin/sh\n");
        body.push_str("echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.test\",\"activity\":\"dev.test/.Main\",\"width\":1080,\"height\":2400,\"density\":420}'\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        // The reply comes first and the exit record only as the launcher tears
        // down: exactly the pre-fix race that lost the evidence.
        body.push_str("      echo '{\"ok\":false,\"cmd\":\"tree\",\"code\":\"GUEST_EXITED\",\"error\":\"the guest ended while binding the tree (status exit status: 1)\"}'\n");
        body.push_str("      sleep 0.2\n");
        body.push_str(&format!(
            "      printf '%s' '{{\"route\":\"launch\",\"outcome\":\"crash\",\"code\":\"GUEST_EXITED\",\"stage\":\"teardown-evidence\",\"guest_exit\":1,\"guest_signal\":null,\"native_crash\":null,\"native_crash_path\":null,\"logd_tail\":[\"I/ActivityManager: start\",\"E/AndroidRuntime: FATAL EXCEPTION: main\"],\"stdout_tail\":[\"ACOSLAUNCH TRACE\"],\"stderr_tail\":[\"boom\"]}}' > '{}'\n",
            out.join("session-exit.json").display()
        ));
        body.push_str("      exit 1\n");
        body.push_str("      ;;\n");
        body.push_str(
            "    *) echo '{\"ok\":false,\"code\":\"BAD_REQUEST\",\"error\":\"no\"}'; ;;\n",
        );
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);
        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let error = session
            .ensure_launch_tree("strict", false)
            .expect_err("a dead guest cannot bind a first frame");
        let evidence = session.keep_launch_failure_evidence(&error);
        let class = evidence["classification"]["class"]
            .as_str()
            .unwrap_or_default();
        assert_eq!(class, "guest-exited-before-first-frame", "{evidence}");
        assert_eq!(
            evidence["classification"]["guest_exit"].as_i64(),
            Some(1),
            "{evidence}"
        );
        assert_eq!(
            evidence["classification"]["crash_record"].as_bool(),
            Some(false),
            "{evidence}"
        );
        let logd = evidence["logd_tail"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert!(
            logd.iter().any(|line| line
                .as_str()
                .unwrap_or_default()
                .contains("FATAL EXCEPTION")),
            "the guest's last logd lines must be kept: {evidence}"
        );
        let kept = evidence["kept_path"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        assert!(evidence["kept"].as_bool().unwrap_or(false), "{evidence}");
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&kept).unwrap()).unwrap();
        assert_eq!(
            doc["classification"]["class"].as_str(),
            Some("guest-exited-before-first-frame")
        );
        assert!(
            doc["evidence_files"]["session-exit.json"].is_string(),
            "the evidence file list names what was kept: {doc}"
        );
        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screenshot_png_bytes_propagates_errors_and_only_falls_back_on_live_stale_frame() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("cr2-screenshot");
        let out = dir.join("art-frames");
        std::fs::create_dir_all(&out).unwrap();
        let png = out.join("frame-001.png");
        let png_bytes = super::super::fake::TINY_PNG;
        std::fs::write(&png, png_bytes).unwrap();

        let script = dir.join("fake-art-cr2");
        let mut body = String::new();
        body.push_str("#!/usr/bin/env bash\nset -e\n");
        body.push_str(
            "echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.cr2\",\
             \"activity\":\"dev.cr2/.Main\",\"width\":100,\"height\":200,\"density\":160}'\n",
        );
        body.push_str("shots=0\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"tree\"'*)\n");
        body.push_str(&format!(
            "      echo '{{\"ok\":true,\"cmd\":\"tree\",\"frame_seq\":1,\"md5\":\"m1\",\"png\":\"{}\",\"tree\":{{\"nodes\":[]}}}}'\n",
            png.display()
        ));
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"screenshot\"'*)\n");
        body.push_str("      shots=$((shots+1))\n");
        body.push_str("      if [ \"$shots\" -eq 1 ]; then\n");
        // Call 1: same frame_seq=1 -> triggers STALE_FRAME while guest is still alive.
        body.push_str(&format!(
            "        echo '{{\"ok\":true,\"cmd\":\"screenshot\",\"frame_seq\":1,\"md5\":\"m1\",\"png\":\"{}\"}}'\n",
            png.display()
        ));
        body.push_str("      elif [ \"$shots\" -eq 2 ]; then\n");
        // Call 2: compositor error (INTERNAL).
        body.push_str(
            "        echo '{\"ok\":false,\"cmd\":\"screenshot\",\"code\":\"INTERNAL\",\"error\":\"compositor crashed\"}'\n",
        );
        body.push_str("      else\n");
        // Call 3: child dies unexpectedly before replying (closed pipe, session.closed == false).
        body.push_str("        exit 1\n");
        body.push_str("      fi\n");
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str(
            "    *) echo '{\"ok\":false,\"code\":\"BAD_REQUEST\",\"error\":\"bad\"}'; ;;\n",
        );
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        // Bind initial frame_seq=1 so last_pixel holds valid cached PNG bytes.
        let _ = session.frame().expect("initial frame bound");

        // 1. Live STALE_FRAME must fall back to the bound frame PNG.
        let stale_ok = session
            .screenshot_png_bytes()
            .expect("live STALE_FRAME falls back to cached PNG");
        assert_eq!(stale_ok, png_bytes);

        // 2. INTERNAL capture failure must propagate as Err, NOT return cached PNG.
        let internal_err = session
            .screenshot_png_bytes()
            .expect_err("INTERNAL error must not be swallowed");
        assert!(
            internal_err.to_string().contains("compositor crashed"),
            "unexpected internal error: {internal_err}"
        );

        // 3. Dead guest / EOF (without host close) must return Err, NOT cached PNG.
        let dead_err = session
            .screenshot_png_bytes()
            .expect_err("dead guest must not serve cached PNG");
        assert!(
            matches!(
                dead_err,
                BackendError::Protocol { .. } | BackendError::Error { .. }
            ),
            "unexpected dead error: {dead_err}"
        );

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_touch_rejects_out_of_order_event_time_without_forwarding() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("cr4-panel-touch-order");
        let log_path = dir.join("panel_touch.log");
        let script = dir.join("fake-art-cr4");
        let mut body = String::new();
        body.push_str("#!/usr/bin/env bash\nset -e\n");
        body.push_str(
            "echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.cr4\",\
             \"activity\":\"dev.cr4/.Main\",\"width\":100,\"height\":200,\"density\":160}'\n",
        );
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"panel_touch\"'*)\n");
        body.push_str(&format!(
            "      printf '%s\\n' \"$line\" >> '{}'\n",
            log_path.display()
        ));
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"panel_touch\",\"action\":0}'\n");
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo '{\"ok\":true,\"cmd\":\"close\"}'\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str(
            "    *) echo '{\"ok\":false,\"code\":\"BAD_REQUEST\",\"error\":\"bad\"}'; ;;\n",
        );
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");

        // Compensating ACTION_CANCEL(event_time=200) arrives before abandoned ACTION_DOWN(100).
        session
            .panel_touch(3, 100, 200, &[(0, 10.0, 20.0)])
            .expect("compensating cancel succeeds");

        // Abandoned older ACTION_DOWN(event_time=100 < 200) must be rejected without reaching guest.
        let err = session
            .panel_touch(0, 100, 100, &[(0, 10.0, 20.0)])
            .expect_err("stale down after newer cancel must be rejected");
        assert!(
            err.to_string().contains("STALE_EVENT"),
            "expected STALE_EVENT rejection, got: {err}"
        );

        // A newer ACTION_DOWN(event_time=300) still succeeds normally.
        session
            .panel_touch(0, 300, 300, &[(0, 30.0, 40.0)])
            .expect("newer down succeeds");

        let logged = std::fs::read_to_string(&log_path).expect("log written");
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "stale abandoned down must never reach guest launcher: {lines:?}"
        );
        assert!(lines[0].contains("\"event_time\":200"));
        assert!(lines[1].contains("\"event_time\":300"));

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_touch_discards_late_reply_from_timed_out_down_before_confirming_cancel() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("cr6-req-id-corr");
        let script = dir.join("fake-art-cr6");
        let mut body = String::new();
        body.push_str("#!/usr/bin/env bash\nset -e\n");
        body.push_str(
            "echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.cr6\",\
             \"activity\":\"dev.cr6/.Main\",\"width\":100,\"height\":200,\"density\":160}'\n",
        );
        body.push_str("count=0\n");
        body.push_str("while IFS= read -r line; do\n");
        body.push_str("  req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"req_id\":\\([0-9][0-9]*\\).*/\\1/p')\n");
        body.push_str("  case \"$line\" in\n");
        body.push_str("    *'\"cmd\":\"panel_touch\"'*)\n");
        body.push_str("      count=$((count + 1))\n");
        body.push_str("      if [ \"$count\" -eq 1 ]; then\n");
        // Slow ACTION_DOWN: arrives after ArtSession's 100ms timeout, then writes late ok:true.
        body.push_str("        sleep 0.25\n");
        body.push_str("        echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"panel_touch\\\",\\\"action\\\":0,\\\"req_id\\\":$req_id}\"\n");
        body.push_str("      elif [ \"$count\" -eq 2 ]; then\n");
        // First ACTION_CANCEL actually fails; must NOT be masked by request 1's late ok:true!
        body.push_str("        echo \"{\\\"ok\\\":false,\\\"cmd\\\":\\\"panel_touch\\\",\\\"code\\\":\\\"INPUT_UNAVAILABLE\\\",\\\"error\\\":\\\"cancel_failed_on_req2\\\",\\\"req_id\\\":$req_id}\"\n");
        body.push_str("      else\n");
        // Retry ACTION_CANCEL succeeds.
        body.push_str("        echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"panel_touch\\\",\\\"action\\\":3,\\\"req_id\\\":$req_id}\"\n");
        body.push_str("      fi\n");
        body.push_str("      ;;\n");
        body.push_str("    *'\"cmd\":\"close\"'*)\n");
        body.push_str("      echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"close\\\",\\\"req_id\\\":$req_id}\"\n");
        body.push_str("      exit 0\n");
        body.push_str("      ;;\n");
        body.push_str(
            "    *) echo \"{\\\"ok\\\":false,\\\"code\\\":\\\"BAD_REQUEST\\\",\\\"error\\\":\\\"bad\\\",\\\"req_id\\\":$req_id}\"; ;;\n",
        );
        body.push_str("  esac\n");
        body.push_str("done\n");
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        // Short timeout so req 1 (ACTION_DOWN) times out while the fake launcher is still busy.
        session.timeout = Duration::from_millis(100);
        let err1 = session
            .panel_touch(0, 100, 100, &[(0, 10.0, 20.0)])
            .expect_err("slow ACTION_DOWN must time out");
        assert!(
            matches!(
                err1,
                BackendError::Timeout { .. }
                    | BackendError::Protocol {
                        code: ErrorCode::Timeout,
                        ..
                    }
            ),
            "expected Timeout, got {err1:?}"
        );

        // Give the subsequent compensating ACTION_CANCEL enough budget to drain the late
        // req 1 reply AND receive req 2's actual failure reply.
        session.timeout = Duration::from_secs(2);
        let err2 = session
            .panel_touch(3, 100, 200, &[(0, 10.0, 20.0)])
            .expect_err("late ok:true from req 1 must not mask req 2 cancel failure");
        assert!(
            err2.to_string().contains("cancel_failed_on_req2"),
            "expected req 2's actual cancel failure, got: {err2}"
        );

        // Retry ACTION_CANCEL (req 3) succeeds cleanly.
        session
            .panel_touch(3, 100, 300, &[(0, 10.0, 20.0)])
            .expect("retry cancel succeeds on matching req_id");

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A verifier's deadline cuts a log read short through the engine, and the
    /// late reply never answers a later command.
    #[test]
    fn a_read_timeout_bounds_a_log_read_without_desyncing_the_session() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("read-timeout");
        let script = dir.join("fake-acos-art-slow-logs.sh");
        let body = "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.rt\",\"activity\":\"dev.rt/.Main\",\"width\":100,\"height\":200,\"density\":160}'\n\
             while IFS= read -r line; do\n\
               req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"req_id\":\\([0-9][0-9]*\\).*/\\1/p')\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"logs\"'*)\n\
                   if [ \"$req_id\" = \"1\" ]; then sleep 1; fi\n\
                   echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"logs\\\",\\\"total\\\":0,\\\"entries\\\":[],\\\"req_id\\\":$req_id}\"\n\
                   ;;\n\
                 *)\n\
                   echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"noop\\\",\\\"req_id\\\":$req_id}\"\n\
                   ;;\n\
               esac\n\
             done\n";
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        session.timeout = Duration::from_secs(10);
        SessionBackend::set_read_timeout(&mut session, Some(Duration::from_millis(100)));
        let started = Instant::now();
        let error = SessionBackend::logs_since(&mut session, 0).expect_err("slow logs time out");
        assert_eq!(error.code(), ErrorCode::Timeout, "{error:?}");
        assert!(started.elapsed() < Duration::from_millis(800), "{:?}", started.elapsed());

        // restored: the session's own timeout waits out the late reply, drops
        // it and answers the new request
        SessionBackend::set_read_timeout(&mut session, None);
        SessionBackend::logs_since(&mut session, 0).expect("the next read answers");
        assert_eq!(session.unmatched_timeouts, 0);

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_touch_maps_post_publish_ack_failure_to_ambiguous_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("cr8-panel-touch-pub");
        let script = dir.join("fake-acos-art-pub.sh");
        let body = "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.cr8\",\"activity\":\"dev.cr8/.Main\",\"width\":100,\"height\":200,\"density\":160}'\n\
             while IFS= read -r line; do\n\
               req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"req_id\":\\([0-9][0-9]*\\).*/\\1/p')\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"panel_touch\"'*)\n\
                   if [ \"$req_id\" = \"1\" ]; then\n\
                     echo \"{\\\"ok\\\":false,\\\"cmd\\\":\\\"panel_touch\\\",\\\"code\\\":\\\"INPUT_PUBLISHED_ACK_FAILED\\\",\\\"published\\\":true,\\\"error\\\":\\\"ack failed after publish\\\",\\\"req_id\\\":$req_id}\"\n\
                   else\n\
                     echo \"{\\\"ok\\\":false,\\\"cmd\\\":\\\"panel_touch\\\",\\\"code\\\":\\\"INPUT_UNAVAILABLE\\\",\\\"published\\\":false,\\\"error\\\":\\\"no touch target\\\",\\\"req_id\\\":$req_id}\"\n\
                   fi\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"close\\\",\\\"req_id\\\":$req_id}\"\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"noop\\\",\\\"req_id\\\":$req_id}\"\n\
                   ;;\n\
               esac\n\
             done\n";
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let err_pub = session
            .panel_touch(5 | (1 << 8), 100, 100, &[(0, 10.0, 20.0), (1, 30.0, 40.0)])
            .expect_err("post-publish ack failure must error");
        assert!(
            matches!(
                err_pub,
                BackendError::Protocol {
                    code: ErrorCode::Timeout,
                    ..
                }
            ),
            "post-publish ack failure must map to Protocol(ErrorCode::Timeout), got {err_pub:?}"
        );

        let err_pre = session
            .panel_touch(0, 200, 200, &[(0, -50.0, -50.0)])
            .expect_err("pre-publish rejection must error");
        assert!(
            matches!(
                err_pre,
                BackendError::Protocol {
                    code: ErrorCode::UnsupportedBackend,
                    ..
                }
            ),
            "pre-publish rejection must map to Protocol(ErrorCode::UnsupportedBackend), got {err_pre:?}"
        );

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_key_maps_post_publish_ack_failure_to_ambiguous_timeout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("cr8-panel-key-pub");
        let script = dir.join("fake-acos-art-key-pub.sh");
        let body = "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             echo '{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.cr8\",\"activity\":\"dev.cr8/.Main\",\"width\":100,\"height\":200,\"density\":160}'\n\
             while IFS= read -r line; do\n\
               req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"req_id\":\\([0-9][0-9]*\\).*/\\1/p')\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"panel_key\"'*)\n\
                   if [ \"$req_id\" = \"1\" ]; then\n\
                     echo \"{\\\"ok\\\":false,\\\"cmd\\\":\\\"panel_key\\\",\\\"code\\\":\\\"INPUT_PUBLISHED_ACK_FAILED\\\",\\\"published\\\":true,\\\"error\\\":\\\"key ack failed after publish\\\",\\\"req_id\\\":$req_id}\"\n\
                   else\n\
                     echo \"{\\\"ok\\\":false,\\\"cmd\\\":\\\"panel_key\\\",\\\"code\\\":\\\"INPUT_UNAVAILABLE\\\",\\\"published\\\":false,\\\"error\\\":\\\"no key target\\\",\\\"req_id\\\":$req_id}\"\n\
                   fi\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"close\\\",\\\"req_id\\\":$req_id}\"\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo \"{\\\"ok\\\":true,\\\"cmd\\\":\\\"noop\\\",\\\"req_id\\\":$req_id}\"\n\
                   ;;\n\
               esac\n\
             done\n";
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        let err_pub = session
            .panel_key(29, "down", 0, -1, Some(100))
            .expect_err("post-publish key ack failure must error");
        assert!(
            matches!(
                err_pub,
                BackendError::Protocol {
                    code: ErrorCode::Timeout,
                    ..
                }
            ),
            "post-publish key ack failure must map to Protocol(ErrorCode::Timeout), got {err_pub:?}"
        );

        let err_pre = session
            .panel_key(29, "down", 0, -1, Some(200))
            .expect_err("pre-publish key rejection must error");
        assert!(
            matches!(
                err_pre,
                BackendError::Protocol {
                    code: ErrorCode::UnsupportedBackend,
                    ..
                }
            ),
            "pre-publish key rejection must map to Protocol(ErrorCode::UnsupportedBackend), got {err_pre:?}"
        );

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn panel_key_rejects_out_of_order_event_time_without_forwarding() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("cr8-panel-key-order");
        let log_path = dir.join("forwarded.log");
        let script = dir.join("fake-acos-art-key-order.sh");
        let body = format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             echo '{{\"ok\":true,\"cmd\":\"ready\",\"package\":\"dev.cr8\",\"activity\":\"dev.cr8/.Main\",\"width\":100,\"height\":200,\"density\":160}}'\n\
             while IFS= read -r line; do\n\
               req_id=$(printf '%s' \"$line\" | sed -n 's/.*\"req_id\":\\([0-9][0-9]*\\).*/\\1/p')\n\
               case \"$line\" in\n\
                 *'\"cmd\":\"panel_key\"'*)\n\
                   printf '%s\\n' \"$line\" >> \"{}\"\n\
                   echo \"{{\\\"ok\\\":true,\\\"cmd\\\":\\\"panel_key\\\",\\\"req_id\\\":$req_id}}\"\n\
                   ;;\n\
                 *'\"cmd\":\"close\"'*)\n\
                   echo \"{{\\\"ok\\\":true,\\\"cmd\\\":\\\"close\\\",\\\"req_id\\\":$req_id}}\"\n\
                   exit 0\n\
                   ;;\n\
                 *)\n\
                   echo \"{{\\\"ok\\\":true,\\\"cmd\\\":\\\"noop\\\",\\\"req_id\\\":$req_id}}\"\n\
                   ;;\n\
               esac\n\
             done\n",
            log_path.display()
        );
        std::fs::write(&script, body).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let apk = dir.join("fake.apk");
        std::fs::write(&apk, b"not-a-real-apk").unwrap();
        let _guard = art_bin_env_lock();
        std::env::set_var("ACOS_ART_BIN", &script);

        let mut session = ArtSession::start(&apk, &dir).expect("fake session starts");
        // Compensating UP (event_time=200) arrives before an abandoned timed-out PRESS (100).
        session
            .panel_key(29, "up", 0, -1, Some(200))
            .expect("compensating up succeeds");
        // Newer client DOWN (event_time=300) succeeds.
        session
            .panel_key(29, "down", 0, -1, Some(300))
            .expect("subsequent down succeeds");
        // Abandoned older PRESS (event_time=100 <= 300) must be rejected without reaching guest.
        let err_old = session
            .panel_key(29, "press", 0, -1, Some(100))
            .expect_err("abandoned older press must be rejected");
        assert!(
            matches!(
                err_old,
                BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    ref detail,
                } if detail.contains("STALE_EVENT")
            ),
            "expected STALE_EVENT, got {err_old:?}"
        );
        // Duplicate event_time (300 <= 300) is also rejected without forwarding.
        let err_dup = session
            .panel_key(29, "press", 0, -1, Some(300))
            .expect_err("duplicate event_time must be rejected");
        assert!(
            matches!(
                err_dup,
                BackendError::Failed {
                    code: ErrorCode::InvalidArgument,
                    ref detail,
                } if detail.contains("STALE_EVENT")
            ),
            "expected STALE_EVENT on duplicate ts, got {err_dup:?}"
        );

        let forwarded = std::fs::read_to_string(&log_path).expect("forwarded log");
        let lines: Vec<&str> = forwarded.lines().collect();
        assert_eq!(lines.len(), 2, "only up(200) and down(300) must reach guest: {lines:?}");
        assert!(lines[0].contains("\"event_type\":\"up\""));
        assert!(lines[1].contains("\"event_type\":\"down\""));

        std::env::remove_var("ACOS_ART_BIN");
        let _ = std::fs::remove_dir_all(&dir);
    }

/// The relay supervisor and the WebView broker serve every session, so the
/// teardown of the session that started one must not find it.
#[test]
fn a_host_daemon_is_not_a_descendant_that_a_teardown_kills() {
    let sleep = |host: bool| {
        let mut command = std::process::Command::new("sleep");
        if host {
            command.env("ACOS_HOST_DAEMON", "1");
        }
        command.arg("60").spawn().expect("sleep")
    };
    let (mut own, mut daemon) = (sleep(false), sleep(true));
    let found = descendants_of(std::process::id());
    for child in [&mut own, &mut daemon] {
        let _ = child.kill();
        let _ = child.wait();
    }
    assert!(found.contains(&own.id()));
    assert!(!found.contains(&daemon.id()));
}
