    use super::*;
    use std::time::Duration;

    /// The failure fires at the bounded budget, not before, and never for a
    /// launch that produced a live frame.
    #[test]
    fn a_skipped_traversal_with_no_frame_fails_within_the_bounded_budget() {
        let mut gate = SkippedTraversalFrameBudget::new(SKIPPED_TRAVERSAL_NO_FRAME_BUDGET);
        let t0 = Instant::now();
        let skip = Some("traversal:view_not_visible");
        assert!(
            !gate.expired(t0, skip, 0),
            "the first observation starts the clock, it does not fail"
        );
        assert!(
            !gate.expired(t0 + Duration::from_millis(1999), skip, 0),
            "1999 ms is still inside the 2 s budget"
        );
        assert!(
            gate.expired(t0 + SKIPPED_TRAVERSAL_NO_FRAME_BUDGET, skip, 0),
            "at the budget the skipped draw fails"
        );
    }

    /// Normal launch (the skip is the F -> F+1 path): a live frame makes it
    /// ready at any time, and a marker with no skip evidence never takes the
    /// bound at all.
    #[test]
    fn a_live_frame_leaves_the_normal_skipped_traversal_untouched() {
        let mut gate = SkippedTraversalFrameBudget::new(SKIPPED_TRAVERSAL_NO_FRAME_BUDGET);
        let t0 = Instant::now();
        let skip = Some("traversal:view_not_visible");
        assert!(!gate.expired(t0, skip, 1), "generation 1 is a live frame");
        assert!(
            !gate.expired(t0 + Duration::from_secs(10), skip, 1),
            "a live frame can never fail the skipped-draw bound"
        );
        // A marker that drew (or an older guest with no evidence) keeps the
        // unchanged 60 s no-frame budget.
        assert!(!gate.expired(t0, None, 0));
        assert!(!gate.expired(t0 + Duration::from_secs(10), None, 0));
    }

    /// A visible window whose own pre-draw listener postpones the draw (a
    /// splash screen or async startup) is app work, not a visibility failure:
    /// the short budget must not kill it; the normal startup deadline bounds it.
    #[test]
    fn an_app_postponed_predraw_draw_is_not_the_short_visibility_budget() {
        let mut gate = SkippedTraversalFrameBudget::new(SKIPPED_TRAVERSAL_NO_FRAME_BUDGET);
        let t0 = Instant::now();
        for skip in [
            "traversal:predraw_lg5",
            "traversal:cancel_sync",
            "draw:screen_off",
        ] {
            assert!(!gate.expired(t0, Some(skip), 0), "{skip}");
            assert!(
                !gate.expired(t0 + Duration::from_secs(30), Some(skip), 0),
                "{skip} is not bounded by the short visibility budget"
            );
        }
        let t1 = t0 + Duration::from_secs(31);
        let visibility = Some("traversal:view_not_visible");
        assert!(!gate.expired(t1, visibility, 0));
        assert!(
            gate.expired(t1 + SKIPPED_TRAVERSAL_NO_FRAME_BUDGET, visibility, 0),
            "a visibility skip still expires on the short budget"
        );
    }

    /// The bound is at least two 60 Hz frames and never longer than the guest's
    /// own post-resume readiness deadline (`sResumeReadyMs` = 2 s).
    #[test]
    fn the_budget_is_two_frames_and_at_most_the_guest_resume_deadline() {
        assert!(SKIPPED_TRAVERSAL_NO_FRAME_BUDGET >= Duration::from_millis(33));
        assert!(SKIPPED_TRAVERSAL_NO_FRAME_BUDGET <= Duration::from_millis(2000));
    }

    /// The marker fields the loop reads are exactly the ones the guest writes.
    #[test]
    fn the_marker_evidence_fields_are_parsed() {
        let marker = "package=dev.raydo.fixture.counter\n\
                      first_traversal=traversed=true app_visible=false skip=traversal:view_not_visible\n\
                      draw_skip=traversal:view_not_visible\n\
                      timeout_ms=2000\n\
                      resume_ready=first-traversal\n";
        assert_eq!(
            marker_field(marker, "draw_skip"),
            Some("traversal:view_not_visible")
        );
        assert_eq!(
            resumed_marker_draw_skip(marker).as_deref(),
            Some("traversal:view_not_visible")
        );
        assert_eq!(
            marker_field(marker, "first_traversal"),
            Some("traversed=true app_visible=false skip=traversal:view_not_visible")
        );
        // A traversal that drew, and a marker without the field, are both "no skip".
        assert_eq!(
            resumed_marker_draw_skip("draw_skip=none\nfirst_traversal=traversed=true\n"),
            None
        );
        assert_eq!(resumed_marker_draw_skip("package=x\n"), None);
    }

    /// The failure reply carries the code the S3a contract names plus the
    /// guest's own evidence, and never claims success.
    #[test]
    fn the_failure_reply_names_post_resume_not_ready_and_draw_skip() {
        let reply = skipped_traversal_no_frame_reply(
            "traversal:view_not_visible",
            "traversed=true app_visible=false skip=traversal:view_not_visible",
            0,
            "c1_layers=1 c1_transactions=2",
        );
        assert_eq!(reply["ok"], serde_json::json!(false));
        assert_eq!(reply["code"], serde_json::json!("POST_RESUME_NOT_READY"));
        assert_eq!(
            reply["draw_skip"],
            serde_json::json!("traversal:view_not_visible")
        );
        assert_eq!(reply["retryable"], serde_json::json!(false));
        assert!(reply["first_traversal"]
            .as_str()
            .unwrap_or_default()
            .contains("app_visible=false"));
        let error = reply["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("draw_skip=traversal:view_not_visible"),
            "{error}"
        );
        assert!(error.contains("c1_generation=0"), "{error}");
        assert!(error.contains("c1_layers=1"), "{error}");
    }

    /// ADR-0029 item 1: the guest's process initializers come from the attached
    /// modules' manifests, never from a per-module branch.
    ///
    /// Before this, the launcher keyed `RAYDOLAUNCH_TELEPHONY` /
    /// `RAYDOLAUNCH_BLUETOOTH` off two module ids and the guest had one
    /// hand-written installer per id, so a new module could not declare what its
    /// process needs and two of them could not share a manager. The guard keeps a
    /// later edit from reintroducing the switch.
    #[test]
    fn the_process_initializer_install_is_driven_by_the_manifest() {
        let guest = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
        for forbidden in [
            "RAYDOLAUNCH_TELEPHONY",
            "RAYDOLAUNCH_BLUETOOTH",
            "TelephonyFrameworkInitializer\"",
            "BluetoothFrameworkInitializer\"",
        ] {
            assert!(
                !guest.contains(forbidden),
                "the guest must not name a module's initializer (`{forbidden}`); it reads \
                 RAYDOLAUNCH_INITIALIZERS (ModuleManifest::process_initializers)"
            );
        }
        assert!(
            guest.contains("RAYDOLAUNCH_INITIALIZERS"),
            "the guest must read the launcher's initializer list"
        );
        assert!(
            guest.contains("process-initializer installed"),
            "the guest must log what it installed, so a verdict can cite it"
        );
        // REFAPPBOOT: AOSP installs the mainline managers in every app process
        // from `ActivityThread.main` -> `initializeMainlineModules()`; the guest
        // builds the ActivityThread itself and never runs `main`, so it must
        // call the same framework method itself, once, before any app code.
        // Telephony/Bluetooth are covered by that call, which is why the
        // manifests no longer declare them (a second call throws).
        assert!(
            guest.contains("initializeMainlineModules"),
            "the guest must run AOSP's per-process mainline bootstrap; without it every \
             mainline ServiceManager holder is null in every guest process"
        );
        assert!(
            guest.contains("mainline-modules initialized"),
            "the guest must log that it ran the mainline bootstrap, so a verdict can cite it"
        );

        let launcher = include_str!("launch.rs");
        assert!(
            launcher.contains("RAYDOLAUNCH_INITIALIZERS")
                && launcher.contains("session_process_initializers"),
            "the launcher must forward the attached manifests' initializers"
        );
        // The launcher half is checked by what it forwards, not by what it must
        // not contain: this test lives in the same file it would grep, so its
        // own forbidden-word list would match itself.
        assert!(
            !launcher.contains("attached(\"net.telephony\")"),
            "the launcher must not key an initializer off a module id"
        );
    }

    /// The guest's ready path must stay main's: no forced traversal, no
    /// visibility replay, and the evidence the launcher reads must be present.
    /// A source guard is the cheapest way to keep a later edit from silently
    /// reintroducing the measured one-frame regression (E2.16).
    #[test]
    fn the_guest_ready_path_has_no_forced_traversal_and_publishes_the_evidence() {
        let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
        // App-visibility replay is wrong on *every* guest path.
        for forbidden in [
            "redeliverAppVisibility",
            "requesting one redraw",
            ".dispatchAppVisibility(",
            "\"dispatchAppVisibility\"",
        ] {
            assert!(
                !src.contains(forbidden),
                "the guest must not contain `{forbidden}` (S3PERF E2.16)"
            );
        }
        // Forced traversals are the measured one-frame regression *on the ready
        // path*, so the guard is scoped to that path: ROT4's rotation path must
        // force a relayout (`mForceNextWindowRelayout` + `requestLayout()`) to
        // pick up the rotated frame, and that is a different path from the
        // launch/ready one this test protects.
        let ready_start = src
            .find("static boolean awaitFirstTraversal")
            .expect("the ready path function must exist");
        let ready_end = src[ready_start + 1..]
            .find("\n    static ")
            .map(|offset| ready_start + 1 + offset)
            .expect("the ready path function must end before the next static method");
        let ready = &src[ready_start..ready_end];
        for forbidden in ["requestLayout()", "invalidate()"] {
            assert!(
                !ready.contains(forbidden),
                "the guest ready path must not contain `{forbidden}` (S3PERF E2.16)"
            );
        }
        for required in [
            "first-traversal-skipped",
            "draw_skip=",
            "first_traversal=",
            "sFirstTraversalEvidence",
        ] {
            assert!(
                src.contains(required),
                "the guest must publish `{required}` as evidence"
            );
        }
    }
