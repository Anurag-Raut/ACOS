    use super::*;
    use raydo_protocol::scenario::Scenario;

    fn scenario(yaml: &str) -> Scenario {
        Scenario::from_yaml_str(yaml).expect("scenario parses")
    }

    fn content_record() -> serde_json::Value {
        content_record_for(5)
    }

    /// SE2b: a content record always names the frame it settled.
    fn content_record_for(frame_seq: u64) -> serde_json::Value {
        serde_json::json!({
            "mode": "content",
            "settled": true,
            "window_ms": 300,
            "traversals": 3,
            "signature": "0f0f0f0f0f0f0f0f",
            "frame_seq": frame_seq,
            "pixel_evidence": false,
        })
    }

    fn content_observation(frame_seq: u64, settle: serde_json::Value) -> SessionObservation {
        use raydo_protocol::ui::UiTree;
        let mut tree = UiTree::new(
            raydo_protocol::FrameMeta::new(
                frame_seq,
                "2026-01-01T00:00:00Z",
                "test",
                100,
                100,
                420,
                "h",
                true,
            ),
            "dev.acos.fixtures.counter",
            Vec::new(),
        );
        tree.frame.frame_seq = frame_seq;
        SessionObservation {
            session_id: "s_test".to_string(),
            package: "dev.acos.fixtures.counter".to_string(),
            frame: tree.frame.clone(),
            tree,
            screenshot_png: None,
            crashed: None,
            input: None,
            settle: Some(settle),
        }
    }

    fn strict_record() -> serde_json::Value {
        serde_json::json!({"mode": "strict", "settled": true})
    }

    const HEADER: &str = "version: 1\nname: se2\napp: dev.acos.fixtures.counter\nisolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, density_dpi: 420}\nsteps:\n  - launch: {activity: .MainActivity}\n";

    /// SE2: a pixel/frame assertion bound to a content-settled frame must fail
    /// closed with the structured reason, never compare pixels.
    #[test]
    fn pixel_assertion_backed_by_content_settle_fails_closed() {
        let parsed = scenario(&format!(
            "{HEADER}  - assert_region: {{x: 0, y: 0, w: 10, h: 10, min_distinct_colors: 1}}\n"
        ));
        let step = &parsed.steps[1];
        let failure = content_settle_pixel_failure(step, Some(&content_record()))
            .expect("a content-bound pixel assertion is a failed binding");
        assert_eq!(failure.status, Status::Fail);
        let error = failure.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "content_settle_pixel");
        assert_eq!(details["pixel_evidence"], false);
        assert_eq!(failure.assertions[0].kind, "frame_binding");
        assert!(!failure.assertions[0].passed);

        // A screenshot comparison is the same pixel claim.
        let parsed = scenario(&format!(
            "{HEADER}  - assert_screenshot: {{baseline: baseline.png, tolerance: 0.0}}\n"
        ));
        let failure = content_settle_pixel_failure(&parsed.steps[1], Some(&content_record()))
            .expect("a content-bound screenshot comparison is a failed binding");
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::AssertionFailed
        );
    }

    /// SE2b: a bounds claim on a content-settled frame fails closed, exactly
    /// like a pixel claim. Before the fix the signature omitted every geometry
    /// field an assertion could read, so `assert_text {bounds: ...}` passed on a
    /// frame whose views were still being translated.
    #[test]
    fn geometry_claims_are_refused_on_content_settle() {
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}, bounds: [0, 0, 10, 10]}}\n"
        ));
        let step = &parsed.steps[1];
        let failure = content_settle_geometry_failure(step, Some(&content_record()))
            .expect("a content-bound bounds claim is a failed binding");
        assert_eq!(failure.status, Status::Fail);
        let error = failure.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::AssertionFailed);
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "content_settle_geometry");
        assert_eq!(details["geometry_evidence"], false);
        assert_eq!(failure.assertions[0].kind, "frame_binding");
        // Without a bounds claim the same assertion is fine, and a strict frame
        // may back the bounds claim.
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}}}\n"
        ));
        assert!(
            content_settle_geometry_failure(&parsed.steps[1], Some(&content_record())).is_none()
        );
        let parsed = scenario(&format!(
            "{HEADER}  - assert_visible: {{selector: {{id: title}}, bounds: [0, 0, 10, 10]}}\n"
        ));
        assert!(
            content_settle_geometry_failure(&parsed.steps[1], Some(&strict_record())).is_none(),
            "a strict settle may back a bounds claim"
        );
        assert!(
            content_settle_geometry_failure(&parsed.steps[1], Some(&content_record())).is_some()
        );
    }

    /// SE2c: `selector.bounds` is a geometry claim on every assertion kind.
    ///
    /// `Selector::matches_node` compares `selector.bounds` exactly, so a
    /// selector carrying a rectangle reads the same un-hashed geometry an
    /// assertion's own `bounds` does. The false-pass this closes: on a
    /// still-drifting node the reported rect is `0,101,...` instead of
    /// `0,100,...`, so
    /// `assert_not_visible {selector: {text: "Error", bounds: [...]}}` sees "no
    /// match" and passes while the banner is on screen.
    #[test]
    fn selector_bounds_is_a_geometry_claim_on_every_assertion_kind() {
        // One case per assertion kind that takes a selector.
        for yaml in [
            "  - assert_text: {selector: {text: {contains: Welcome}, bounds: [0, 100, 200, 140]}, \
             text: {contains: Welcome}}\n",
            "  - assert_visible: {selector: {text: {contains: Welcome}, bounds: [0, 100, 200, 140]}}\n",
            "  - assert_not_visible: {selector: {text: {contains: Error}, bounds: [0, 100, 200, 140]}}\n",
            "  - assert_state: {selector: {id: title, bounds: [0, 100, 200, 140]}, visible: true}\n",
        ] {
            let parsed = scenario(&format!("{HEADER}{yaml}"));
            let step = &parsed.steps[1];
            let failure = content_settle_geometry_failure(step, Some(&content_record()))
                .unwrap_or_else(|| {
                    panic!("selector.bounds must be refused on {}: {yaml}", step.kind())
                });
            assert_eq!(failure.status, Status::Fail);
            let error = failure.error.as_ref().expect("structured error");
            assert_eq!(error.code, ErrorCode::AssertionFailed);
            let details = error.details.as_ref().expect("details");
            assert_eq!(details["reason"], "content_settle_geometry");
            assert_eq!(details["geometry_evidence"], false);
            assert_eq!(details["bounds_claim"]["assertion"], false);
            assert_eq!(details["bounds_claim"]["selector"], true);
            // A strict-settled frame may back the same claim.
            assert!(
                content_settle_geometry_failure(step, Some(&strict_record())).is_none(),
                "a strict settle may back a selector bounds claim on {}",
                step.kind()
            );
            // No settle record at all changes nothing.
            assert!(content_settle_geometry_failure(step, None).is_none());
        }
        // The *absence* of a rectangle in either position is still allowed: the
        // guard must not refuse ordinary content-settled assertions.
        for yaml in [
            "  - assert_text: {selector: {text: {contains: Welcome}}, text: {contains: Welcome}}\n",
            "  - assert_visible: {selector: {text: {contains: Welcome}}}\n",
            "  - assert_not_visible: {selector: {text: {contains: Error}}}\n",
            "  - assert_state: {selector: {id: title}, visible: true}\n",
        ] {
            let parsed = scenario(&format!("{HEADER}{yaml}"));
            assert!(
                content_settle_geometry_failure(&parsed.steps[1], Some(&content_record()))
                    .is_none(),
                "an assertion without a rectangle must stay evaluable: {yaml}"
            );
        }
        // The assertion's own `bounds` still reports itself as the claim.
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title, bounds: [0, 0, 10, 10]}}, text: {{contains: Welcome}}, bounds: [0, 0, 10, 10]}}\n"
        ));
        let failure = content_settle_geometry_failure(&parsed.steps[1], Some(&content_record()))
            .expect("both rectangle positions are refused");
        let details = failure
            .error
            .as_ref()
            .and_then(|error| error.details.as_ref())
            .expect("details");
        assert_eq!(details["bounds_claim"]["assertion"], true);
        assert_eq!(details["bounds_claim"]["selector"], true);
    }

    /// SE2: a UI/text assertion may be backed by content settle.
    #[test]
    fn text_assertions_are_allowed_on_content_settle() {
        let parsed = scenario(&format!(
            "{HEADER}  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}}}\n"
        ));
        assert!(
            content_settle_pixel_failure(&parsed.steps[1], Some(&content_record())).is_none(),
            "a text assertion must be evaluable on a content-stable tree"
        );
        // A strict-settled bound frame is unaffected as well.
        assert!(content_settle_pixel_failure(&parsed.steps[1], Some(&strict_record())).is_none());
        // No settle record: unchanged behaviour (nothing new is refused).
        assert!(content_settle_pixel_failure(&parsed.steps[1], None).is_none());
    }

    /// SE2: `fast` still never backs a pass. The fast guard is unchanged and
    /// independent of the content guard.
    #[test]
    fn fast_still_never_backs_a_pass() {
        let failure = fast_bound_failure("assert_text");
        assert_eq!(failure.status, Status::Fail);
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::AssertionFailed
        );
        // And a pixel assertion on a fast-bound frame is still refused by the
        // existing fast guard (`fast` never backs a pass).
        let parsed = scenario(&format!(
            "{HEADER}  - assert_region: {{x: 0, y: 0, w: 10, h: 10, min_distinct_colors: 1}}\n"
        ));
        let fast = fast_bound_failure(parsed.steps[1].kind());
        assert_eq!(
            fast.error.as_ref().unwrap().code,
            ErrorCode::AssertionFailed
        );
    }

    /// SE2: a step that asks for content settle and gets no content record
    /// fails closed (no backend can silently downgrade the rule).
    #[test]
    fn a_content_step_without_a_content_record_fails_closed() {
        let parsed = scenario(&format!(
            "{HEADER}  - tap: {{x: 1, y: 2, settle: content}}\n"
        ));
        let step = &parsed.steps[1];
        let mut exec = StepExec::pass();
        exec.settle = Some(serde_json::json!({"mode": "strict", "settled": true}));
        let failure = content_settle_unhonored(step, &exec).expect("downgrade is refused");
        assert_eq!(failure.status, Status::Unsupported);
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::UnsupportedAssertion
        );
        // SE2b: a mode string is not enough - the record must be a *settled*
        // one that names the very frame the step observed.
        exec.settle = Some(content_record());
        assert!(
            content_settle_unhonored(step, &exec).is_some(),
            "a record with no observation frame identity never honours the step"
        );
        exec.settle = None;
        exec.observation = Some(content_observation(5, content_record_for(5)));
        assert!(content_settle_unhonored(step, &exec).is_none());
    }

    /// SE2b finding 4: the content record must be settled AND bound to the
    /// observation's own frame. A mode string from a stale record (or an
    /// unsettled one) is a downgrade, not a pass.
    #[test]
    fn content_settle_requires_the_settled_frame_identity() {
        let parsed = scenario(&format!(
            "{HEADER}  - tap: {{x: 1, y: 2, settle: content}}\n"
        ));
        let step = &parsed.steps[1];
        let mut exec = StepExec::pass();
        // Record for another traversal: refused.
        exec.observation = Some(content_observation(6, content_record_for(5)));
        let failure = content_settle_unhonored(step, &exec).expect("another frame is not evidence");
        assert_eq!(
            failure.error.as_ref().unwrap().code,
            ErrorCode::UnsupportedAssertion
        );
        let details = failure.error.as_ref().unwrap().details.clone().unwrap();
        assert_eq!(details["reason"], "content_settle_unhonored");
        assert_eq!(details["observation_frame_seq"], 6);
        // An unsettled content record: refused.
        let mut unsettled = content_record_for(6);
        unsettled["settled"] = serde_json::json!(false);
        exec.observation = Some(content_observation(6, unsettled));
        assert!(content_settle_unhonored(step, &exec).is_some());
        // No record at all: refused.
        exec.observation = Some(content_observation(6, strict_record()));
        assert!(content_settle_unhonored(step, &exec).is_some());
        // The settled record for exactly this frame: honoured.
        exec.observation = Some(content_observation(6, content_record_for(6)));
        assert!(content_settle_unhonored(step, &exec).is_none());
    }

    /// SE2b finding 8: step evidence publishes the *action's* settle record, not
    /// the session's sticky bound record from an earlier traversal/action.
    #[test]
    fn step_evidence_prefers_the_per_action_settle() {
        use crate::backend::InputDelivery;
        let mut observation = content_observation(6, strict_record());
        observation.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: None,
            published: 0,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: Some(content_record_for(6)),
        });
        let settle = step_settle(Some(&observation), None, 1).expect("a record");
        assert_eq!(settle["mode"], "content");
        // Only the sticky record: it is used, but it is the sticky one.
        observation.input = None;
        let settle = step_settle(Some(&observation), None, 1).expect("a record");
        assert_eq!(settle["mode"], "strict");
        // No observation at all: the step's own record still travels.
        let settle = step_settle(None, Some(&content_record_for(6)), 1).expect("a record");
        assert_eq!(settle["mode"], "content");
    }

    /// SE2b finding 9: a pinned negative expectation is enforced. A negative
    /// that fails with another code/reason is a harness error, never green.
    #[test]
    fn a_negative_failure_must_match_its_pinned_error() {
        let expected = ExpectedError {
            code: "ASSERTION_FAILED".to_string(),
            reason: Some("content_settle_pixel".to_string()),
        };
        let failure = |code: ErrorCode, reason: Option<&str>| {
            let error = ProtocolError::new(code, "boom".to_string())
                .with_details(serde_json::json!({"reason": reason.unwrap_or("other")}));
            FailureClassification {
                code,
                step_index: Some(2),
                summary: "boom".to_string(),
                error,
            }
        };
        // Matching code + reason: the control is accepted (status untouched).
        let mut status = Status::Fail;
        let mut actual = Some(failure(
            ErrorCode::AssertionFailed,
            Some("content_settle_pixel"),
        ));
        let mut notes = Vec::new();
        apply_expectation(
            Expectation::Fail,
            Some(&expected),
            &mut status,
            &mut actual,
            &mut notes,
        );
        assert_eq!(status, Status::Fail);
        assert!(
            notes
                .iter()
                .any(|note| note.contains("exactly as declared")),
            "{notes:?}"
        );
        // Right code, wrong reason: harness error.
        let mut status = Status::Fail;
        let mut actual = Some(failure(ErrorCode::AssertionFailed, Some("something_else")));
        let mut notes = Vec::new();
        apply_expectation(
            Expectation::Fail,
            Some(&expected),
            &mut status,
            &mut actual,
            &mut notes,
        );
        assert_eq!(status, Status::Error);
        let actual = actual.expect("failure");
        assert_eq!(actual.code, ErrorCode::Internal);
        assert_eq!(
            actual.error.details.as_ref().unwrap()["reason"],
            "negative_expectation_mismatch"
        );
        // A TIMEOUT control pins the timeout code and its reason.
        let expected = ExpectedError {
            code: "TIMEOUT".to_string(),
            reason: Some("content-not-stable".to_string()),
        };
        let mut status = Status::Timeout;
        let mut actual = Some(failure(ErrorCode::Timeout, Some("content-not-stable")));
        let mut notes = Vec::new();
        apply_expectation(
            Expectation::NonPass,
            Some(&expected),
            &mut status,
            &mut actual,
            &mut notes,
        );
        assert_eq!(status, Status::Timeout);
        // A scenario that declares both `pass` and a pinned error is invalid.
        let parsed = Scenario::from_yaml_str_unvalidated(&format!(
            "{HEADER}expect_error: {{code: ASSERTION_FAILED}}\n"
        ))
        .expect("parses");
        let report = parsed.validate();
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.path.contains("expect_error")),
            "expect_error on a pass scenario must be INVALID_SCENARIO: {report:?}"
        );
    }

    /// SE2: `expect_change` (a pixel claim) cannot combine with content settle.
    #[test]
    fn expect_change_with_content_settle_is_invalid() {
        let yaml =
            format!("{HEADER}  - tap: {{x: 1, y: 2, settle: content, expect_change: true}}\n");
        let parsed = Scenario::from_yaml_str_unvalidated(&yaml).expect("parses");
        let report = parsed.validate();
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.path.contains("expect_change")),
            "content settle + expect_change must be INVALID_SCENARIO: {report:?}"
        );
    }

    #[test]
    fn content_settle_parses_on_inputs_and_launch() {
        let yaml = "version: 1\nname: se2\napp: dev.acos.fixtures.counter\nisolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, density_dpi: 420}\nsteps:\n  - launch: {activity: .MainActivity, settle: content}\n  - tap: {x: 1, y: 2, settle: content}\n  - type: {text: hi, settle: content}\n  - key: {key: enter, settle: content}\n";
        let parsed = scenario(yaml);
        assert_eq!(parsed.validate().errors, Vec::new());
        assert!(matches!(
            parsed.steps[0].launch.as_ref().unwrap().settle,
            Some(StepSettle::Content)
        ));
        assert!(matches!(
            parsed.steps[1].tap.as_ref().unwrap().settle,
            Some(StepSettle::Content)
        ));
    }
