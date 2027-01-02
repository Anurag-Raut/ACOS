    use super::*;
    use crate::backend::InputDelivery;
    use raydo_protocol::assertion::RegionAssertion;
    use raydo_protocol::ui::{UiNode, UiTree};
    use raydo_protocol::{Backend as ProtocolBackend, FrameMeta};

    fn png(width: u32, height: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            let flat: Vec<u8> = pixels
                .iter()
                .flat_map(|pixel| pixel.iter().copied())
                .collect();
            writer.write_image_data(&flat).unwrap();
        }
        bytes
    }

    fn observation(pixels: &[[u8; 4]], width: u32, height: u32) -> SessionObservation {
        let frame = FrameMeta::new(
            7,
            "2026-11-11T21:00:00.000Z",
            "req:test",
            width,
            height,
            420,
            "hash",
            true,
        );
        let tree = UiTree::new(frame.clone(), "test.pkg", Vec::new());
        SessionObservation {
            session_id: "s_test".to_string(),
            package: "test.pkg".to_string(),
            frame,
            tree,
            screenshot_png: Some(png(width, height, pixels)),
            crashed: None,
            input: None,
            settle: None,
        }
    }

    fn region(criteria: RegionAssertion) -> RegionAssertion {
        criteria
    }

    #[test]
    fn region_hash_matches_exact_rgba() {
        let observed = observation(&[[10, 20, 30, 255], [40, 50, 60, 255]], 2, 1);
        let expected = hex_sha256(&[10, 20, 30, 255, 40, 50, 60, 255]);
        let assertion = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            equals_png: None,
            hash: Some(expected),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&assertion, &observed, Path::new("unused.yaml"));
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        assert_eq!(evaluated.result.kind, "region");
    }

    #[test]
    fn region_hash_mismatch_fails() {
        let observed = observation(&[[255, 0, 0, 255]], 1, 1);
        let assertion = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 1,
            h: 1,
            equals_png: None,
            hash: Some(hex_sha256(&[0, 255, 0, 255])),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&assertion, &observed, Path::new("unused.yaml"));
        assert!(!evaluated.result.passed);
        assert_eq!(evaluated.error.unwrap().code(), ErrorCode::AssertionFailed);
    }

    #[test]
    fn region_equals_png_is_exact_and_reads_a_region_of_the_frame() {
        let pixels = [
            [0, 0, 0, 255],
            [255, 255, 255, 255],
            [9, 9, 9, 255],
            [1, 2, 3, 255],
        ];
        let observed = observation(&pixels, 2, 2);
        let dir = std::env::temp_dir().join(format!("raydo-region-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let baseline = dir.join("frame.png");
        std::fs::write(&baseline, png(2, 2, &pixels)).unwrap();
        let assertion = region(RegionAssertion {
            x: 1,
            y: 0,
            w: 1,
            h: 2,
            equals_png: Some(baseline.display().to_string()),
            hash: None,
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&assertion, &observed, Path::new("unused.yaml"));
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        let wrong_baseline = dir.join("other.png");
        std::fs::write(
            &wrong_baseline,
            png(1, 2, &[[7, 7, 7, 255], [8, 8, 8, 255]]),
        )
        .unwrap();
        let wrong = region(RegionAssertion {
            x: 1,
            y: 0,
            w: 1,
            h: 2,
            equals_png: Some(wrong_baseline.display().to_string()),
            hash: None,
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&wrong, &observed, Path::new("unused.yaml"));
        assert!(
            !evaluated.result.passed,
            "a different reference must not match"
        );
    }

    struct TypeInputBackend {
        observation: SessionObservation,
    }

    impl Backend for TypeInputBackend {
        fn id(&self) -> &'static str {
            "type-test"
        }
        fn protocol_backend(&self) -> ProtocolBackend {
            ProtocolBackend::RaydoNative
        }
        fn fidelity(&self) -> Fidelity {
            Fidelity::NativeRuntime
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                input: true,
                ui_tree: true,
                ..Capabilities::default()
            }
        }
        fn manifest(&mut self, _apk: &Path) -> Result<crate::backend::ManifestInfo, BackendError> {
            Err(BackendError::unsupported("manifest", "not needed"))
        }
        fn input(&mut self, _action: &InputAction) -> Result<SessionObservation, BackendError> {
            Ok(self.observation.clone())
        }
    }

    #[test]
    fn type_input_fails_input_not_handled_when_every_ack_is_unhandled() {
        let mut observation = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut button = UiNode::new(
            "button",
            "android.widget.Button",
            raydo_protocol::ui::Bounds::new(0, 0, 100, 40),
        );
        button.visible = true;
        button.focused = true;
        observation.tree.nodes = vec![button];
        observation.input = Some(InputDelivery {
            delivered: true,
            visual_change: false,
            handled: Some(false),
            published: 2,
            acks: vec![
                crate::backend::InputAck {
                    seq: 1,
                    handled: false,
                    latency_us: Some(10),
                },
                crate::backend::InputAck {
                    seq: 2,
                    handled: false,
                    latency_us: Some(10),
                },
            ],
            no_focused_editor: true,
            window_removed: false,
            target: None,
            settle: None,
        });
        let mut backend = TypeInputBackend { observation };
        let action = InputAction::Type {
            selector: None,
            text: "abc".to_string(),
            clear: false,
        };
        let caps = backend.capabilities();
        let exec = input_step(&mut backend, &action, caps, None, None, None);
        assert_eq!(exec.status, Status::Fail);
        let error = exec.error.expect("structured error");
        assert_eq!(error.code, ErrorCode::InputNotHandled);
        let details = error.details.expect("details");
        assert_eq!(details["reason"], serde_json::json!("no_focused_field"));
        assert_eq!(details["no_focused_editor"], serde_json::json!(true));
        assert_eq!(details["focused_node"]["id"], serde_json::json!("button"));
        assert!(
            exec.observation.is_some(),
            "the action frame stays as evidence"
        );
    }

    #[test]
    fn region_colour_statistics_and_ocr_unsupported() {
        let observed = observation(&[[255, 0, 0, 255], [255, 0, 0, 255]], 2, 1);
        let one_colour = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            equals_png: None,
            hash: None,
            min_distinct_colors: Some(2),
            max_distinct_colors: None,
            text_ocr: None,
        });
        let evaluated = eval_region(&one_colour, &observed, Path::new("unused.yaml"));
        assert!(!evaluated.result.passed, "solid red has one colour");
        let ocr = region(RegionAssertion {
            x: 0,
            y: 0,
            w: 2,
            h: 1,
            equals_png: None,
            hash: None,
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: Some("HOSTILE PASS".to_string()),
        });
        let evaluated = eval_region(&ocr, &observed, Path::new("unused.yaml"));
        assert!(!evaluated.result.passed);
        assert_eq!(
            evaluated.error.unwrap().code(),
            ErrorCode::UnsupportedAssertion
        );
    }

    /// W58: a frame of the ART application area: the PNG is 8x16 but the
    /// display is 8x20 and the frame starts at display y=4 (a status bar).
    fn app_area_observation(
        pixels: &[[u8; 4]],
        width: u32,
        frame_height: u32,
    ) -> SessionObservation {
        let frame = FrameMeta::new(
            7,
            "2026-11-11T21:00:00.000Z",
            "req:test",
            width,
            frame_height,
            420,
            "hash",
            true,
        )
        .with_display_geometry([0, 4], [width, 20]);
        let tree = UiTree::new(frame.clone(), "test.pkg", Vec::new());
        SessionObservation {
            session_id: "s_test".to_string(),
            package: "test.pkg".to_string(),
            frame,
            tree,
            screenshot_png: Some(png(width, frame_height, pixels)),
            crashed: None,
            input: None,
            settle: None,
        }
    }

    /// A frame whose display crop is a solid block at frame (2,3)..(4,5), i.e.
    /// display (2,7)..(4,9). Everything else is black.
    fn block_frame() -> SessionObservation {
        let mut pixels = vec![[0u8, 0, 0, 255]; 8 * 16];
        for row in 3..5 {
            for col in 2..4 {
                pixels[row * 8 + col] = [255, 0, 0, 255];
            }
        }
        app_area_observation(&pixels, 8, 16)
    }

    /// The contract: `assert_region` takes **display** pixels and the executor
    /// converts them with `display_origin`. The tree bound of a 2x2 node at
    /// display (2,7) must crop the same pixels as frame (2,3).
    #[test]
    fn assert_region_takes_display_coordinates_and_finds_the_tree_crop() {
        let tree_bound = raydo_protocol::ui::Bounds::new(2, 7, 4, 9);
        let expected = hex_sha256(&[
            255, 0, 0, 255, // 2,3
            255, 0, 0, 255, // 3,3
            255, 0, 0, 255, // 2,4
            255, 0, 0, 255, // 3,4
        ]);
        let assertion = RegionAssertion {
            x: tree_bound.left(),
            y: tree_bound.top(),
            w: 2,
            h: 2,
            equals_png: None,
            hash: Some(expected),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        };
        let evaluated = eval_region(&assertion, &block_frame(), Path::new("unused.yaml"));
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        let message = evaluated.result.message.clone().unwrap_or_default();
        assert!(message.contains("display region [2,7,2,2]"), "{message}");
        assert!(message.contains("frame [2,3]"), "{message}");

        // Negative test: the OLD interpretation (y is already a PNG pixel) reads
        // display rows 3..5, i.e. other pixels, so the same hash must fail. This
        // is the bug the contract closes — and it fails loudly, never silently.
        let old_interpretation = RegionAssertion {
            x: 2,
            y: 3,
            w: 2,
            h: 2,
            equals_png: None,
            hash: Some(hex_sha256(&[
                255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255, 255, 0, 0, 255,
            ])),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        };
        let evaluated = eval_region(
            &old_interpretation,
            &block_frame(),
            Path::new("unused.yaml"),
        );
        assert!(
            !evaluated.result.passed,
            "frame-space y must not be accepted as display-space y"
        );
        assert_eq!(evaluated.error.unwrap().code(), ErrorCode::AssertionFailed);
    }

    /// The display area the frame does not contain has no pixels: asking for it
    /// fails with the geometry spelled out, instead of cropping 4 px away.
    #[test]
    fn a_status_bar_region_fails_and_names_the_geometry() {
        let assertion = RegionAssertion {
            x: 0,
            y: 0,
            w: 4,
            h: 4,
            equals_png: None,
            hash: Some(hex_sha256(&[0, 0, 0, 255])),
            min_distinct_colors: None,
            max_distinct_colors: None,
            text_ocr: None,
        };
        let evaluated = eval_region(&assertion, &block_frame(), Path::new("unused.yaml"));
        assert!(!evaluated.result.passed);
        let detail = evaluated
            .result
            .diff
            .and_then(|d| d.detail)
            .unwrap_or_default();
        assert!(detail.contains("display region [0,0][4,4]"), "{detail}");
        assert!(detail.contains("display origin [0,4]"), "{detail}");
        assert_eq!(evaluated.error.unwrap().code(), ErrorCode::AssertionFailed);
    }

    /// REL3E: a tap step's JSON says `expect_change: "auto"` explicitly (the
    /// step's own state-change rule runs whether or not the scenario asked), it
    /// carries the app window's `handled` answer and the target block, and a tap
    /// the app never handled passes with that fact instead of a claim.
    #[test]
    fn rel3e_tap_step_reports_handled_target_and_expect_change_auto() {
        const HEAD: &str = "version: 1\nname: rel3e\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        assert!(matches!(step.as_step(), Some(StepRef::Tap(_))));

        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: false,
            handled: Some(false),
            published: 2,
            acks: vec![
                crate::backend::InputAck {
                    seq: 1,
                    handled: false,
                    latency_us: Some(900),
                },
                crate::backend::InputAck {
                    seq: 2,
                    handled: false,
                    latency_us: Some(950),
                },
            ],
            no_focused_editor: false,
            window_removed: false,
            target: Some(serde_json::json!({
                "selector": {"id": "title"},
                "hit": {"node": {"class": "android.widget.TextView"}, "suggest": {"class": "android.widget.Switch"}},
            })),
            settle: None,
        });
        let input = step_input(step, current.input.as_ref(), None)
            .expect("a tap step always has input evidence");
        assert_eq!(input.handled, Some(false));
        assert_eq!(input.expect_change, serde_json::json!("auto"));
        assert_eq!(
            input.handled_evidence.source,
            raydo_protocol::HandledSource::Guest
        );
        assert_eq!(input.handled_evidence.published, 2);
        assert_eq!(input.handled_evidence.acked, 2);
        assert_eq!(
            input.handled_evidence.unhandled,
            vec![1, 2],
            "the unhandled event seqs are named"
        );
        assert_eq!(input.target["selector"]["id"], serde_json::json!("title"));
        // The serialised shape is the one verdict.json has always carried.
        let input_json = serde_json::to_value(&input).expect("the input block serialises");
        assert_eq!(
            input_json["handled_evidence"]["source"],
            serde_json::json!("guest")
        );

        // The finding must not turn "nothing consumed it" into a failure, and it
        // must not claim a state change either.
        let evaluated = eval_tap_change(Some(&previous), &current, Capabilities::default(), None);
        assert!(evaluated.result.passed, "{:?}", evaluated.result);
        assert_eq!(evaluated.result.kind, "input_delivery");
        let message = evaluated.result.message.unwrap_or_default();
        assert!(message.contains("did not consume"), "{message}");
        let actual = evaluated.result.actual.expect("the measured facts");
        assert_eq!(actual["delivered"], serde_json::json!(true));
        assert_eq!(actual["handled"], serde_json::json!(false));
        assert_eq!(actual["visual_change"], serde_json::json!(false));
        assert_eq!(actual["acks"], serde_json::json!(2));

        // A step that explicitly asked for a change says `true`, not "auto".
        let flagged = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      \
             expect_change: true\n"
        ))
        .expect("a flagged tap scenario");
        let input = step_input(
            flagged.steps.first().expect("the tap step"),
            current.input.as_ref(),
            None,
        )
        .expect("input evidence");
        assert_eq!(input.expect_change, serde_json::json!(true));

        // No delivery at all is "unknown", never "not handled".
        current.input = None;
        let input = step_input(step, current.input.as_ref(), None).expect("input evidence");
        assert_eq!(input.handled, None);
        assert_eq!(
            input.handled_evidence.source,
            raydo_protocol::HandledSource::None
        );
    }

    /// A frame-bound read that finds no frame after an input removed the app's
    /// last window fails the step as before (same code, same status); only the
    /// class, retryability and hint say that retrying cannot help.
    #[test]
    fn a_step_with_no_frame_after_the_task_finished_fails_non_retryably() {
        let finished = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "raydo-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: Some(serde_json::json!({
                "task_finished": true,
                "handled_source": "host_window_removed",
            })),
        };
        let exec = StepExec::backend_error(&finished, "raydo-art-session", "key");
        let error = exec.error.expect("the step still fails");
        assert_eq!(error.code, ErrorCode::NoFreshFrame);
        assert_eq!(exec.status, Status::Error);
        assert_eq!(error.class, raydo_protocol::error::ErrorClass::Assertion);
        assert!(!error.retryable);
        assert!(error.hint.contains("host_window_removed"));
        let details = error.details.expect("details");
        assert_eq!(details["task_finished"], true);
        assert_eq!(details["context"], "key");

        let plain = BackendError::Protocol {
            code: ErrorCode::NoFreshFrame,
            detail: "raydo-art: NO_FRESH_FRAME: C1 has stored no buffer yet".to_string(),
            hint: None,
            details: Some(serde_json::json!({"art_code": "NO_FRESH_FRAME"})),
        };
        let exec = StepExec::backend_error(&plain, "raydo-art-session", "key");
        let error = exec.error.expect("the step fails");
        assert_eq!(exec.status, Status::Error);
        assert_eq!(error.class, raydo_protocol::error::ErrorClass::InfraTimeout);
        assert!(error.retryable);
    }

    /// REL3I3: a press that removes the window it was delivered to cannot be
    /// acked (the dialog's `InputEventReceiver` is disposed first), so the host's
    /// removal is the evidence: `handled: true` from `host_window_removed`, and
    /// never from a different window's removal.
    #[test]
    fn a_removed_delivered_window_is_host_handled_and_not_a_guest_ack() {
        const HEAD: &str = "version: 1\nname: rel3i3\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!("{HEAD}steps:\n  - back: {{}}\n"))
            .expect("a one-back scenario");
        let step = scenario.steps.first().expect("the back step");
        assert!(matches!(step.as_step(), Some(StepRef::Back(_))));

        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: None,
            published: 2,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: true,
            target: None,
            settle: None,
        });
        let input = step_input(step, current.input.as_ref(), None).expect("input evidence");
        assert_eq!(
            input.handled,
            Some(true),
            "the delivered window's removal is the consumer's proof"
        );
        assert_eq!(
            input.handled_evidence.source,
            raydo_protocol::HandledSource::HostWindowRemoved
        );
        assert_eq!(input.handled_evidence.published, 2);
        assert_eq!(input.handled_evidence.acked, 0);
        let json = serde_json::to_value(&input).expect("serialises");
        assert_eq!(
            json["handled_evidence"]["source"],
            serde_json::json!("host_window_removed")
        );

        // A removal of a *different* window leaves the answer unknown, exactly
        // as it was before this change.
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: None,
            published: 2,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: None,
        });
        let input = step_input(step, current.input.as_ref(), None).expect("input evidence");
        assert_eq!(input.handled, None, "no evidence, no claim");
        assert_eq!(
            input.handled_evidence.source,
            raydo_protocol::HandledSource::None
        );
    }

    // ---- REL3H2: an unhandled input is never a silent plain pass -----------

    fn unhandled_delivery(handled: Option<bool>) -> InputDelivery {
        InputDelivery {
            delivered: true,
            visual_change: false,
            handled,
            published: 2,
            acks: vec![
                crate::backend::InputAck {
                    seq: 1,
                    handled: handled.unwrap_or(false),
                    latency_us: Some(900),
                },
                crate::backend::InputAck {
                    seq: 2,
                    handled: handled.unwrap_or(false),
                    latency_us: Some(950),
                },
            ],
            no_focused_editor: false,
            window_removed: false,
            target: Some(serde_json::json!({
                "selector": {"id": "title"},
                "hit": {"node": {"class": "android.widget.TextView"},
                        "suggest": {"class": "android.widget.Switch"}},
            })),
            settle: Some(serde_json::json!({
                "mode": "strict",
                "settled": true,
                "reason": "unhandled_input",
                "bound": "unhandled-input",
                "pixels_changed": false,
            })),
        }
    }

    fn tap_exec(delivery: Option<InputDelivery>) -> StepExec {
        let mut exec = StepExec::pass();
        exec.delivery = delivery;
        exec
    }

    /// The default (no `expect_handled`): the step is still a pass, and it says
    /// so with a structured `INPUT_UNHANDLED` warning that names the step, the
    /// acks and the clickable neighbour - in the step JSON and, via the run
    /// loop, in `provenance.warnings[]`.
    #[test]
    fn rel3h2_an_unhandled_pass_carries_input_unhandled() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        let exec = tap_exec(Some(unhandled_delivery(Some(false))));

        let warning = input_unhandled_warning(step, 0, &exec).expect("an unhandled pass warns");
        assert_eq!(
            warning["code"],
            serde_json::json!(raydo_protocol::provenance::WARN_INPUT_UNHANDLED)
        );
        assert_eq!(warning["step"], serde_json::json!(0));
        assert_eq!(warning["step_kind"], serde_json::json!("tap"));
        assert_eq!(warning["handled"], serde_json::json!(false));
        assert_eq!(warning["published"], serde_json::json!(2));
        assert_eq!(warning["acked"], serde_json::json!(2));
        assert_eq!(warning["unhandled"], serde_json::json!([1, 2]));
        let message = warning["message"].as_str().unwrap_or_default();
        assert!(message.contains("nothing consumed it"), "{message}");
        // REL3E's neighbour hint is reused, not re-invented.
        assert!(
            warning["hint"]
                .as_str()
                .unwrap_or_default()
                .contains("Switch"),
            "the hint names the clickable sibling: {warning:#?}"
        );
        // The step's own status is untouched: a warning is a fact, not a verdict.
        assert_eq!(exec.status, Status::Pass);
    }

    /// MERGE3I3 precedence: a gesture the guest acked `handled: false` whose
    /// delivered window the host recorded as removed is *handled* - `handled:
    /// true`, `source: host_window_removed`, and **no** `INPUT_UNHANDLED`
    /// warning, no `INPUT_NOT_HANDLED` failure. The window the press acted on is
    /// gone, so the unhandled ack (which can only describe a window that no
    /// longer exists) cannot outrank that fact. Without the removal the very same
    /// acks keep REL3H2's honest warning.
    #[test]
    fn merge3i3_a_removed_dialog_outranks_an_unhandled_ack() {
        const HEAD: &str = "version: 1\nname: merge3i3\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!("{HEAD}steps:\n  - back: {{}}\n"))
            .expect("a one-back scenario");
        let step = scenario.steps.first().expect("the back step");
        // The engine's own mapping (`raydo-cli`'s `delivery()`): two events
        // published, both acked `handled: false`, and the host recorded that the
        // window they went to was removed during the step.
        let handled = raydo_protocol::ui::handled_answer(Some(false), 2, false, true);
        assert_eq!(
            handled,
            Some(true),
            "the removal answers the question the disposed receiver could not"
        );
        let mut delivery = unhandled_delivery(Some(false));
        delivery.handled = handled;
        delivery.window_removed = true;
        let exec = tap_exec(Some(delivery.clone()));

        let input = step_input(step, Some(&delivery), None).expect("input evidence");
        assert_eq!(input.handled, Some(true));
        assert_eq!(
            input.handled_evidence.source,
            raydo_protocol::HandledSource::HostWindowRemoved
        );
        assert_eq!(
            input.handled_evidence.unhandled,
            vec![1, 2],
            "the guest acks are still reported, they just do not decide"
        );
        let json = serde_json::to_value(&input).expect("serialises");
        assert_eq!(
            json["handled_evidence"]["source"],
            serde_json::json!("host_window_removed")
        );
        assert!(
            input_unhandled_warning(step, 0, &exec).is_none(),
            "a removed dialog is handled: never INPUT_UNHANDLED"
        );
        let strict = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - back:\n      expect_handled: true\n"
        ))
        .expect("a one-back scenario");
        assert!(
            expect_handled_failure(strict.steps.first().expect("the back step"), &exec).is_none(),
            "and `expect_handled: true` holds"
        );

        // The other half of the merge is untouched: the same acks with no
        // removal are the guest's own unhandled answer.
        let plain = unhandled_delivery(Some(false));
        let plain_exec = tap_exec(Some(plain.clone()));
        assert_eq!(
            step_input(step, Some(&plain), None)
                .expect("input evidence")
                .handled_evidence
                .source,
            raydo_protocol::HandledSource::Guest
        );
        let warning =
            input_unhandled_warning(step, 0, &plain_exec).expect("an unhandled pass still warns");
        assert_eq!(warning["unhandled"], serde_json::json!([1, 2]));
    }

    /// A handled input, an unknown ack and a step with no delivery never warn -
    /// the warning is the app's own answer, never a guess.
    #[test]
    fn rel3h2_only_a_proven_unhandled_pass_warns() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: inc}}\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        assert!(
            input_unhandled_warning(step, 0, &tap_exec(Some(unhandled_delivery(Some(true)))))
                .is_none()
        );
        assert!(
            input_unhandled_warning(step, 0, &tap_exec(Some(unhandled_delivery(None)))).is_none()
        );
        assert!(input_unhandled_warning(step, 0, &tap_exec(None)).is_none());

        // A step that failed for its own reason keeps that error; the warning
        // would only obscure it.
        let mut failed = tap_exec(Some(unhandled_delivery(Some(false))));
        failed.status = Status::Timeout;
        assert!(input_unhandled_warning(step, 0, &failed).is_none());
    }

    /// `expect_handled: false` is the scenario's "this no-op press is intended":
    /// it silences the warning and changes nothing else.
    #[test]
    fn rel3h2_expect_handled_false_silences_the_warning() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      expect_handled: false\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");
        let exec = tap_exec(Some(unhandled_delivery(Some(false))));
        assert!(
            input_unhandled_warning(step, 0, &exec).is_none(),
            "expect_handled: false says the no-op is intended"
        );
        assert!(
            expect_handled_failure(step, &exec).is_none(),
            "and it is not a claim"
        );
    }

    /// `expect_handled: true` makes the app's handling a hard requirement: the
    /// same unhandled delivery is now a step failure with `INPUT_NOT_HANDLED`
    /// (error class `assertion`), naming the injected target and the settle
    /// record. A handled delivery passes the claim.
    #[test]
    fn rel3h2_expect_handled_true_fails_with_input_not_handled() {
        const HEAD: &str = "version: 1\nname: rel3h2\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        let scenario = Scenario::from_yaml_str(&format!(
            "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      expect_handled: true\n"
        ))
        .expect("a one-tap scenario");
        let step = scenario.steps.first().expect("the tap step");

        let failed = expect_handled_failure(step, &tap_exec(Some(unhandled_delivery(Some(false)))))
            .expect("an unhandled gesture fails the claim");
        assert_eq!(failed.status, Status::Fail);
        let error = failed.error.expect("a structured error");
        assert_eq!(error.code, ErrorCode::InputNotHandled);
        assert_eq!(
            error.code.class(),
            raydo_protocol::error::ErrorClass::Assertion
        );
        let details = error.details.expect("details");
        assert_eq!(details["reason"], serde_json::json!("expect_handled"));
        assert_eq!(details["handled"], serde_json::json!(false));
        assert_eq!(details["published"], serde_json::json!(2));
        assert_eq!(details["acked"], serde_json::json!(2));
        assert_eq!(
            details["target"]["selector"]["id"],
            serde_json::json!("title")
        );
        assert_eq!(
            details["settle"]["reason"],
            serde_json::json!("unhandled_input"),
            "the settle record travels with the failure"
        );
        // The failing step's frame is still evidence.
        assert!(failed.delivery.is_some());

        // Handled: the claim holds and nothing is reported.
        assert!(
            expect_handled_failure(step, &tap_exec(Some(unhandled_delivery(Some(true))))).is_none()
        );

        // Unknown (no complete ack): the claim cannot be verified - unsupported,
        // never a silent pass.
        let unverified = expect_handled_failure(step, &tap_exec(Some(unhandled_delivery(None))))
            .expect("an unverifiable claim never passes");
        assert_eq!(
            unverified.error.as_ref().map(|error| error.code),
            Some(ErrorCode::UnsupportedAssertion)
        );
    }

    /// SYSUI3A: a tap that removed the window it landed on is a completed
    /// interaction, and its evidence is the removal — even when the remaining
    /// frame's content hash is what the tap step compares. The backend only
    /// publishes `handled: "window-removed"` for a delivered, guest-handled
    /// gesture whose target window it recorded before and no longer records
    /// after (`raydo-cli`'s `removed_window_handled`), so this is the single place
    /// the tap contract reads it.
    #[test]
    fn a_handled_window_removal_passes_the_tap_contract() {
        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: Some(true),
            published: 1,
            no_focused_editor: false,
            window_removed: true,
            target: None,
            acks: vec![crate::backend::InputAck {
                seq: 1,
                handled: true,
                latency_us: Some(4000),
            }],
            settle: Some(serde_json::json!({
                "mode": "strict",
                "settled": false,
                "bound": "window-removed",
                "handled": "window-removed",
                "handled_window": "w-shade",
                "handled_window_label": "shade",
                "acked": 1,
            })),
        });
        let evaluated = eval_tap_change(Some(&previous), &current, Capabilities::default(), None);
        assert!(evaluated.result.passed, "{:?}", evaluated.error);
        assert_eq!(evaluated.result.kind, "window_removed");
        let message = evaluated.result.message.unwrap_or_default();
        assert!(message.contains("\"shade\""), "{message}");

        // A raw settle timeout is never a pass, handled flag or not: the
        // backend is the only component that may claim the removal. With a tree
        // channel and an unchanged tree, the tap's own change rule has nothing
        // to accept.
        let mut caps = Capabilities::default();
        caps.ui_tree = true;
        let node = raydo_protocol::ui::UiNode::new(
            "n",
            "android.widget.FrameLayout",
            raydo_protocol::ui::Bounds::new(0, 0, 4, 4),
        );
        let mut with_tree = current.clone();
        with_tree.tree.nodes = vec![node.clone()];
        let mut before_tree = with_tree.clone();
        before_tree.input = None;
        let mut timed_out = with_tree.clone();
        if let Some(input) = timed_out.input.as_mut() {
            input.settle = Some(serde_json::json!({
                "mode": "strict",
                "settled": false,
                "bound": "timeout",
                "reason": "detached",
            }));
        }
        let evaluated = eval_tap_change(Some(&before_tree), &timed_out, caps, None);
        assert!(
            !evaluated.result.passed,
            "a bare settle timeout must stay a failure"
        );
    }

    fn delivered_but_visually_unchanged_input_is_not_a_state_change() {
        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: false,
            handled: None,
            published: 0,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: None,
        });
        let evaluated = eval_tap_change(Some(&previous), &current, Capabilities::default(), None);
        assert!(evaluated.result.passed);
        assert_eq!(evaluated.result.kind, "input_delivery");
        let message = evaluated.result.message.unwrap_or_default();
        assert!(message.contains("host-observed input delivery"));
        assert!(message.contains("no visual change"));
    }

    /// A11YPACE: `expect_change: false` is the "my effect is transient" claim.
    ///
    /// The very case the implicit tree rule fails on (the same tree before and
    /// after, an async effect) passes when the scenario says no change is
    /// claimed, and the assertion *still* proves the input was delivered. It is
    /// never a silent pass: the diff records `change_claimed: false` and the
    /// step's `input.expect_change` reads `false` (not `"auto"`).
    #[test]
    fn a11ypace_expect_change_false_passes_on_an_unchanged_tree_with_delivery_evidence() {
        let previous = observation(&[[0, 0, 0, 255]], 1, 1);
        let mut current = observation(&[[0, 0, 0, 255]], 1, 1);
        current.input = Some(InputDelivery {
            delivered: true,
            visual_change: true,
            handled: Some(true),
            published: 2,
            acks: Vec::new(),
            no_focused_editor: false,
            window_removed: false,
            target: None,
            settle: None,
        });

        // The default ("auto") rule fails: the tree is unchanged. The
        // capabilities must carry the two evidence channels, or the rule has
        // nothing to compare and passes by construction.
        let caps = Capabilities {
            ui_tree: true,
            screenshot: true,
            ..Capabilities::default()
        };
        let implicit = eval_tap_change(Some(&previous), &current, caps, None);
        assert!(
            !implicit.result.passed,
            "an unchanged tap fails the auto rule"
        );
        assert_eq!(implicit.result.kind, "state_change");

        // The explicit `false` is a delivery claim, not a change claim.
        let explicit = eval_tap_change(Some(&previous), &current, caps, Some(false));
        assert!(explicit.result.passed);
        assert_eq!(explicit.result.kind, "input_delivery");
        assert_eq!(
            explicit
                .result
                .actual
                .as_ref()
                .and_then(|a| a.get("change_claimed")),
            Some(&serde_json::json!(false))
        );
        assert_eq!(
            explicit
                .result
                .actual
                .as_ref()
                .and_then(|a| a.get("expect_change")),
            Some(&serde_json::json!(false))
        );
        let message = explicit.result.message.unwrap_or_default();
        assert!(message.contains("no change claimed"));
        assert!(message.contains("expect_change: false"));

        // A step that claims no change still claims the input *was* delivered.
        let mut undelivered = current.clone();
        if let Some(delivery) = &mut undelivered.input {
            delivery.delivered = false;
        }
        let failed = eval_tap_change(Some(&previous), &undelivered, caps, Some(false));
        assert!(!failed.result.passed);
        assert_eq!(failed.result.kind, "input_delivery");
    }

    /// A11YPACE: the step JSON spells the claim out — `false` for the explicit
    /// no-change tap, `"auto"` when the scenario did not say anything (the
    /// implicit tree rule), and `true` for a pixel claim.
    #[test]
    fn a11ypace_tap_step_reports_the_explicit_no_change_claim() {
        const HEAD: &str = "version: 1\nname: a11ypace\napp: dev.acos.fixtures.taptargets\n\
             isolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, \
             density_dpi: 420}\n";
        for (yaml, want) in [
            ("expect_change: false", serde_json::json!(false)),
            ("", serde_json::json!("auto")),
            ("expect_change: true", serde_json::json!(true)),
        ] {
            let scenario = Scenario::from_yaml_str(&format!(
                "{HEAD}steps:\n  - tap:\n      selector: {{id: title}}\n      {yaml}\n"
            ))
            .expect("a one-tap scenario");
            let step = scenario.steps.first().expect("the tap step");
            let delivery = unhandled_delivery(Some(true));
            let input = step_input(step, Some(&delivery), None).expect("input evidence");
            assert_eq!(input.expect_change, want, "spelling for {yaml:?}");
        }
    }
