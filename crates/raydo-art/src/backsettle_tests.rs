    use super::*;

    const CONFIRM_MS: u64 = 24;

    /// The forest at the ack: two windows, the upper one (0x20) on top with
    /// frame 7 stored, C1 at generation 5.
    fn baseline_two_windows() -> WindowForest {
        WindowForest {
            order: vec![0x10, 0x20],
            top_frame: Some(7),
            generation: 5,
        }
    }

    fn gate() -> WindowReshownGate {
        WindowReshownGate::new(baseline_two_windows(), Duration::from_millis(CONFIRM_MS))
    }

    /// The upper window went away; the existing one below is the top window now
    /// and its last drawn frame (3) is what the host composites.
    fn after_removal_top_is_below() -> WindowForest {
        WindowForest {
            order: vec![0x10],
            top_frame: Some(3),
            generation: 5,
        }
    }

    #[test]
    fn a_host_window_change_binds_the_existing_top_window_and_its_frame() {
        let mut gate = gate();
        let now = Instant::now();
        assert_eq!(
            gate.observe(&after_removal_top_is_below(), now, 1_000),
            ReshownOutcome::Wait(WINDOW_CONFIRM_REASON),
            "the change must be the newest fact for one confirmation window"
        );
        assert_eq!(
            gate.observe(
                &after_removal_top_is_below(),
                now + Duration::from_millis(CONFIRM_MS),
                1_000 + CONFIRM_MS
            ),
            ReshownOutcome::Bind(0x10, 3),
            "the token and the frame the host composites are the bind"
        );
        // The bound frame/token are reported as settle evidence, not inferred by
        // the reader.
        let timing = SettleTiming {
            mode: SettleMode::Strict,
            first_change_ms: Some(250),
            frame_ms: None,
            state_changed: None,
            bound: "window-reshown",
            rule: Some("event"),
            reason: None,
            pixels_changed: Some(false),
            task_finished: false,
            window_reshown: Some((0x10, 3)),
        };
        let json = timing.to_json(true, 9);
        assert_eq!(json["bound"], serde_json::json!("window-reshown"));
        assert_eq!(json["window_reshown"], serde_json::json!("0x10"));
        assert_eq!(json["window_reshown_frame"], serde_json::json!(3));
        assert_eq!(json["pixels_changed"], serde_json::json!(false));
        assert!(
            json.get("task_finished").is_none(),
            "a re-show is not a finished task"
        );
    }

    /// Guard: the baseline is the forest at the **ack**. A top window that is
    /// already the top window then is not a change of this action, however the
    /// forest changes elsewhere.
    #[test]
    fn a_top_window_that_was_already_top_at_the_ack_never_binds() {
        let mut gate = gate();
        let now = Instant::now();
        // The same top window, a different window below it: the forest differs,
        // but the top window did not change.
        let below_changed = WindowForest {
            order: vec![0x11, 0x20],
            top_frame: Some(7),
            generation: 5,
        };
        for step in 0..40u64 {
            assert_eq!(
                gate.observe(
                    &below_changed,
                    now + Duration::from_millis(step * 10),
                    1_000 + step * 10
                ),
                ReshownOutcome::Wait(WINDOW_SAME_TOP_REASON)
            );
        }
    }

    /// Guard: the re-shown window's frame must be the one the host composites.
    /// A window with no complete stored buffer (never drew, or the layer is
    /// hidden) is a placeholder, never a bind - the ADR-0032 amendment 1 rule.
    #[test]
    fn a_re_shown_window_without_a_complete_frame_never_binds() {
        let mut gate = gate();
        let now = Instant::now();
        let no_frame = WindowForest {
            order: vec![0x10],
            top_frame: None,
            generation: 5,
        };
        for step in 0..40u64 {
            assert_eq!(
                gate.observe(
                    &no_frame,
                    now + Duration::from_millis(step * 10),
                    1_000 + step * 10
                ),
                ReshownOutcome::Wait(WINDOW_NO_FRAME_REASON)
            );
        }
    }

    /// Guard: a window this action created is not a re-show. It was not in the
    /// forest at the ack, and its first draw is what the normal rule waits for.
    #[test]
    fn a_window_created_by_the_action_never_binds_as_reshown() {
        let mut gate = gate();
        let now = Instant::now();
        let new_top = WindowForest {
            order: vec![0x10, 0x99],
            top_frame: Some(1),
            generation: 6,
        };
        for step in 0..40u64 {
            assert_eq!(
                gate.observe(
                    &new_top,
                    now + Duration::from_millis(step * 10),
                    1_000 + step * 10
                ),
                ReshownOutcome::Wait(WINDOW_NEW_TOP_REASON)
            );
        }
    }

    /// Guard: if the app draws afterwards within the settle window, the newer
    /// frame wins. A C1 store after the ack supersedes the re-show for good.
    #[test]
    fn a_draw_after_the_action_supersedes_the_re_shown_frame() {
        let mut gate = gate();
        let now = Instant::now();
        assert_eq!(
            gate.observe(&after_removal_top_is_below(), now, 1_000),
            ReshownOutcome::Wait(WINDOW_CONFIRM_REASON)
        );
        let drawn = WindowForest {
            order: vec![0x10],
            top_frame: Some(9),
            generation: 6,
        };
        assert_eq!(
            gate.observe(
                &drawn,
                now + Duration::from_millis(CONFIRM_MS),
                1_000 + CONFIRM_MS
            ),
            ReshownOutcome::Wait(WINDOW_SUPERSEDED_REASON),
            "the re-shown frame is not the newest state once the app drew"
        );
        // Even after the newer store is no longer the newest one (a later store
        // on the same draw keeps the generation above the baseline), the re-show
        // never comes back.
        for step in 1..10u64 {
            assert_eq!(
                gate.observe(
                    &drawn,
                    now + Duration::from_millis(CONFIRM_MS * 2 + step * 10),
                    2_000 + step * 10
                ),
                ReshownOutcome::Wait(WINDOW_SUPERSEDED_REASON)
            );
        }
    }

    /// Negative: no window change at all keeps today's semantics - the rule
    /// never binds, so Back's `INPUT_UNHANDLED` / `no-draw-after-action`
    /// outcomes are unchanged.
    #[test]
    fn an_unchanged_window_forest_keeps_the_shipped_semantics() {
        let mut gate = gate();
        let now = Instant::now();
        for step in 0..40u64 {
            assert_eq!(
                gate.observe(
                    &baseline_two_windows(),
                    now + Duration::from_millis(step * 10),
                    1_000 + step * 10
                ),
                ReshownOutcome::Wait(WINDOW_UNCHANGED_REASON)
            );
        }
    }

    /// Negative: an empty forest is the `window-gone` shape, never a re-show.
    #[test]
    fn an_empty_forest_is_not_a_re_show() {
        let mut gate = gate();
        let now = Instant::now();
        for step in 0..10u64 {
            assert_eq!(
                gate.observe(
                    &WindowForest::default(),
                    now + Duration::from_millis(step * 10),
                    1_000 + step * 10
                ),
                ReshownOutcome::Wait(WINDOW_GONE_REASON)
            );
        }
    }

    /// A second change restarts the confirmation window: the rule binds the
    /// state that is still there after the window, not the first one it saw.
    #[test]
    fn a_second_window_change_restarts_the_confirmation_window() {
        // Three windows at the ack: 0x10 (bottom), 0x11, 0x20 (top). Both lower
        // windows therefore already existed when the action's acks arrived.
        let mut gate = WindowReshownGate::new(
            WindowForest {
                order: vec![0x10, 0x11, 0x20],
                top_frame: Some(7),
                generation: 5,
            },
            Duration::from_millis(CONFIRM_MS),
        );
        let now = Instant::now();
        assert_eq!(
            gate.observe(&after_removal_top_is_below(), now, 1_000),
            ReshownOutcome::Wait(WINDOW_CONFIRM_REASON)
        );
        // 0x10 went away too; 0x11 (also present at the ack) is top now with a
        // different frame.
        let next = WindowForest {
            order: vec![0x11],
            top_frame: Some(2),
            generation: 5,
        };
        assert_eq!(
            gate.observe(&next, now + Duration::from_millis(10), 1_010),
            ReshownOutcome::Wait(WINDOW_CONFIRM_REASON)
        );
        assert_eq!(
            gate.observe(
                &next,
                now + Duration::from_millis(10 + CONFIRM_MS),
                1_010 + CONFIRM_MS
            ),
            ReshownOutcome::Bind(0x11, 2)
        );
    }

    /// The tree half of the contract: a re-show binds the tree of the now-top
    /// window, so an empty forest or a sample taken before the change cannot
    /// satisfy it.
    #[test]
    fn an_empty_tree_is_not_a_bindable_observation() {
        assert!(tree_is_empty(&serde_json::json!({"nodes": []})));
        assert!(tree_is_empty(&serde_json::json!({})));
        assert!(!tree_is_empty(&serde_json::json!({"nodes": [{"id": "title"}]})));
    }

    /// The observation half, on a real sample: only a **settled** sample taken
    /// after the change, with the now-top window's non-empty tree, converts the
    /// gate's bind into a settle. An unsettled sample is a screen in motion and
    /// must fall through to the shipped rule (which keeps waiting for it).
    #[test]
    fn only_a_settled_post_change_sample_binds_the_re_shown_window() {
        fn probe(settled: bool, at_ms: u64, nodes: serde_json::Value) -> ProbeSample {
            ProbeSample {
                activity: None,
                seq: 9,
                tree: serde_json::json!({"nodes": nodes}),
                text_layouts: false,
                at_ms,
                generation: 5,
                session: None,
                process_tag: None,
                process_generation: None,
                draw_ms: 0,
                draw_seq: 0,
                settled,
                pending: if settled { Vec::new() } else { vec!["traversal".into()] },
                infinite_animators: Vec::new(),
                active_view_animations: Vec::new(),
                changing_regions: Vec::new(),
                window_gone: false,
                windows: None,
                animations_on: None,
                window_cmd: None,
                time_cmd: None,
                locale_cmd: None,
                density_cmd: None,
                reload_cmd: None,
                reload: serde_json::Value::Null,
                theme_cmd: None,
                rotation: None,
                rotation_cmd: None,
            }
        }
        let bind = Some(ReshownOutcome::Bind(0x10, 3));
        let node = serde_json::json!([{"id": "title"}]);
        assert_eq!(
            reshown_bind(bind, &probe(true, 1_000, node.clone()), 1_000),
            Some((0x10, 3)),
            "a settled post-change sample with the now-top tree is the bind"
        );
        assert_eq!(
            reshown_bind(bind, &probe(false, 1_000, node.clone()), 1_000),
            None,
            "an unsettled sample is a screen in motion, never a settle"
        );
        assert_eq!(
            reshown_bind(bind, &probe(true, 999, node.clone()), 1_000),
            None,
            "a sample taken before the change cannot describe it"
        );
        assert_eq!(
            reshown_bind(bind, &probe(true, 1_000, serde_json::json!([])), 1_000),
            None,
            "an empty forest is the window-gone shape, not a re-show"
        );
        assert_eq!(reshown_bind(None, &probe(true, 1_000, node), 1_000), None);
    }
