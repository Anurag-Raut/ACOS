    use super::*;
    use raydo_services::window_session::input_dispatch::InjectedAck;

    fn ack(seq: u32, handled: bool) -> InjectedAck {
        InjectedAck {
            seq,
            handled,
            latency_us: Some(1_200),
        }
    }

    /// A tap publishes DOWN+UP; both acks must be present and both unhandled.
    #[test]
    fn every_published_event_must_be_acked_unhandled() {
        assert!(every_event_acked_unhandled(
            &[3, 4],
            &[ack(3, false), ack(4, false)]
        ));
        // Any handled event means the app consumed the gesture: normal settle.
        assert!(!every_event_acked_unhandled(
            &[3, 4],
            &[ack(3, false), ack(4, true)]
        ));
        // A short ack list is "unknown", never "not handled" (REL3E): the
        // pre-REL3H settle (and so the timeout) stays.
        assert!(!every_event_acked_unhandled(&[3, 4], &[ack(3, false)]));
        assert!(!every_event_acked_unhandled(&[3, 4], &[]));
        // An empty gesture proves nothing.
        assert!(!every_event_acked_unhandled(&[], &[]));
        // An ack for a sequence this gesture never published cannot stand in for
        // a published one (stale FOCUS/TOUCH_MODE acks are filtered upstream;
        // this is the rule that makes that filtering load-bearing).
        assert!(!every_event_acked_unhandled(
            &[3, 4],
            &[ack(3, false), ack(9, false)]
        ));
    }

    /// REL3H2: the shortcut binds only what the handler provably left behind.
    ///
    /// A sample taken before the gesture's last ack can be the pre-handler state
    /// (the probe is event-driven, so it also samples on the touch feedback's
    /// draw), and binding it reported "nothing happened" for a gesture whose
    /// handler had actually queued a `setText`. It must never bind, however long
    /// the wait runs.
    mod gate {
        use super::super::*;

        /// A sample at or below the ack floor is always `Wait`, never `Bind`.
        #[test]
        fn a_sample_at_or_before_the_last_ack_never_binds() {
            let mut gate = UnhandledSettleGate::new(10, Duration::ZERO);
            assert_eq!(
                gate.observe(10, 4, Instant::now()),
                UnhandledGateOutcome::Wait(UNHANDLED_ACK_FLOOR_REASON),
                "the sample is the one the acks returned with: it may predate the handler"
            );
            let later = Instant::now() + Duration::from_secs(5);
            assert_eq!(
                gate.observe(7, 4, later),
                UnhandledGateOutcome::Wait(UNHANDLED_ACK_FLOOR_REASON),
                "no amount of waiting makes an old sample older than itself"
            );
        }

        /// A sample strictly after the last ack still needs one confirmation
        /// window on an unchanged draw - the same rule as the normal path.
        #[test]
        fn a_sample_after_the_ack_binds_only_after_the_window() {
            let confirm = Duration::from_millis(20);
            let mut gate = UnhandledSettleGate::new(10, confirm);
            let start = Instant::now();
            assert_eq!(
                gate.observe(11, 4, start),
                UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON),
                "the window starts with this sample"
            );
            assert_eq!(
                gate.observe(11, 4, start + Duration::from_millis(19)),
                UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON)
            );
            assert_eq!(
                gate.observe(12, 4, start + Duration::from_millis(21)),
                UnhandledGateOutcome::Bind,
                "the same draw stayed newest for the whole window"
            );
        }

        /// The handler's posted side effect: `finishInputEvent(handled=false)`
        /// with a `post()`ed `setText`. The samples before that draw are
        /// pre-change; the new draw restarts the window, so the shortcut never
        /// binds them and the gesture goes the normal path (which captures it).
        #[test]
        fn a_draw_inside_the_window_restarts_it_instead_of_binding() {
            let confirm = Duration::from_millis(20);
            let mut gate = UnhandledSettleGate::new(10, confirm);
            let start = Instant::now();
            assert_eq!(
                gate.observe(11, 4, start),
                UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON)
            );
            // The posted setText ran and drew: draw 4 -> 5.
            assert_eq!(
                gate.observe(12, 5, start + Duration::from_millis(21)),
                UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON),
                "a new draw restarts the window; it must not settle on the pre-change sample"
            );
            assert_eq!(
                gate.observe(13, 5, start + Duration::from_millis(30)),
                UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON)
            );
            // ... and only the unchanged draw after the *new* window binds.
            assert_eq!(
                gate.observe(14, 5, start + Duration::from_millis(41)),
                UnhandledGateOutcome::Bind
            );
        }

        /// A pending framework signal (the guest reported work it still has to
        /// run) resets the window: no sample it took can be the settled one.
        #[test]
        fn a_reset_forgets_the_window() {
            let mut gate = UnhandledSettleGate::new(10, Duration::from_millis(20));
            let start = Instant::now();
            assert_eq!(
                gate.observe(11, 4, start),
                UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON)
            );
            gate.reset();
            assert_eq!(
                gate.observe(11, 4, start + Duration::from_millis(30)),
                UnhandledGateOutcome::Wait(UNHANDLED_CONFIRM_REASON),
                "the window restarts after pending work was reported"
            );
            assert_eq!(
                gate.observe(11, 4, start + Duration::from_millis(51)),
                UnhandledGateOutcome::Bind
            );
        }
    }

    /// The reply's settle block is the REL3A record shape with this rule's own
    /// bound/reason, and it says the pixels did not change (so `expect_change`
    /// can fail on it instead of reporting "unmeasured").
    #[test]
    fn the_unhandled_input_settle_is_settled_with_its_own_reason() {
        let timing = SettleTiming {
            mode: SettleMode::Strict,
            first_change_ms: None,
            frame_ms: None,
            state_changed: None,
            bound: "unhandled-input",
            rule: Some("event"),
            reason: Some(SETTLE_UNHANDLED_INPUT.to_string()),
            pixels_changed: Some(false),
            task_finished: false,
            window_reshown: None,
        };
        let json = timing.to_json(true, 7);
        assert_eq!(json["mode"], serde_json::json!("strict"));
        assert_eq!(json["settled"], serde_json::json!(true));
        assert_eq!(json["reason"], serde_json::json!("unhandled_input"));
        assert_eq!(json["bound"], serde_json::json!("unhandled-input"));
        assert_eq!(json["strict_rule"], serde_json::json!("event"));
        assert_eq!(json["pixels_changed"], serde_json::json!(false));
        assert_eq!(json["ack_ms"], serde_json::json!(7));
    }
