    use super::*;
    use raydo_protocol::scenario::Scenario;
    use raydo_protocol::ui::{Bounds, UiNode, UiTree};
    use raydo_protocol::{Backend as ProtocolBackend, FrameMeta};

    /// A screen that animates forever in pixels, with a stable tree.
    struct AnimatingBackend {
        /// `true` = the pixels never stop (strict settle can never succeed).
        animating: bool,
        /// Requested observation settle modes, in call order.
        modes: Vec<&'static str>,
        /// The mode requested for the *next* observation.
        next_mode: ObservationSettle,
        /// Refreshes served before the awaited text appears (F-13's race).
        text_missing_polls: usize,
        /// How many refreshes have run.
        polls: usize,
        /// How many content-settled refreshes have run.
        content_polls: usize,
        /// REL3A §2: when set, only the *first* content-settled observation
        /// satisfies the text condition; every later one is content-stable but
        /// no longer holds it. A single-sample content pass returns here.
        flip_after_first_content: bool,
        /// HWFALLBACK: report a window that asked for hardware acceleration and
        /// was painted in software.
        renderer_fallback: bool,
        frame_seq: u64,
        cached: Option<SessionObservation>,
    }

    impl AnimatingBackend {
        fn new(animating: bool) -> Self {
            let mut backend = Self {
                animating,
                modes: Vec::new(),
                next_mode: ObservationSettle::Strict,
                text_missing_polls: 0,
                polls: 0,
                content_polls: 0,
                flip_after_first_content: false,
                renderer_fallback: false,
                frame_seq: 1,
                cached: None,
            };
            backend.cached = Some(backend.observation(false, None));
            backend
        }

        fn tree(&self, text_ready: bool) -> UiTree {
            let mut id = UiNode::new("n1", "android.widget.TextView", Bounds::new(0, 0, 100, 40))
                .with_text("Welcome to RefApp");
            id.resource_id = "dev.acos.fixtures:id/title".to_string();
            let mut children = vec![id];
            if text_ready {
                let mut results =
                    UiNode::new("n2", "android.widget.TextView", Bounds::new(0, 40, 100, 80))
                        .with_text("19 results");
                results.resource_id = "dev.acos.fixtures:id/results".to_string();
                children.push(results);
            }
            let mut tree = UiTree::new(
                FrameMeta::new(
                    self.frame_seq,
                    "2026-01-01T00:00:00Z",
                    "test",
                    100,
                    100,
                    420,
                    "h",
                    true,
                ),
                "dev.acos.fixtures.counter",
                children,
            );
            tree.frame.frame_seq = self.frame_seq;
            if self.renderer_fallback {
                let mut overlay = raydo_protocol::ui::WindowInfo::new(0);
                overlay.label = "Overlay#1".to_string();
                overlay.id = "ab12".to_string();
                overlay.renderer_fallback = true;
                overlay.render_nodes = "lost".to_string();
                let mut main = raydo_protocol::ui::WindowInfo::new(1);
                main.label = "main".to_string();
                tree.windows = vec![overlay, main];
            }
            tree
        }

        fn observation(
            &self,
            text_ready: bool,
            settle: Option<serde_json::Value>,
        ) -> SessionObservation {
            let tree = self.tree(text_ready);
            SessionObservation {
                session_id: "s_rel3a".to_string(),
                package: "dev.acos.fixtures.counter".to_string(),
                frame: tree.frame.clone(),
                tree,
                screenshot_png: None,
                crashed: None,
                input: None,
                settle,
            }
        }

        fn strict_timeout() -> BackendError {
            BackendError::Protocol {
                code: ErrorCode::Timeout,
                detail: "strict settle timed out (animating)".to_string(),
                hint: Some("use settle: content".to_string()),
                details: Some(serde_json::json!({
                    "settle": {
                        "mode": "strict",
                        "settled": false,
                        "bound": "timeout",
                        "reason": "animating",
                    }
                })),
            }
        }
    }

    impl Backend for AnimatingBackend {
        fn id(&self) -> &'static str {
            "rel3a-scripted"
        }

        fn protocol_backend(&self) -> ProtocolBackend {
            ProtocolBackend::RaydoNative
        }

        fn fidelity(&self) -> Fidelity {
            Fidelity::NativeRuntime
        }

        fn capabilities(&self) -> Capabilities {
            Capabilities {
                static_manifest: true,
                launch: true,
                ui_tree: true,
                logs: false,
                screenshot: true,
                input: true,
                reset: false,
                environment: false,
                crash_reports: false,
                services: true,
            }
        }

        fn manifest(&mut self, apk: &Path) -> Result<crate::backend::ManifestInfo, BackendError> {
            Ok(crate::backend::ManifestInfo {
                path: apk.display().to_string(),
                sha256: "0".repeat(64),
                package: "dev.acos.fixtures.counter".to_string(),
                version_code: 1,
                version_name: "1.0".to_string(),
                min_sdk: 26,
                target_sdk: 34,
                label: None,
                launcher_activity: Some("dev.acos.fixtures.counter.MainActivity".to_string()),
                activities: vec!["dev.acos.fixtures.counter.MainActivity".to_string()],
                native_abis: Vec::new(),
                debuggable: true,
            })
        }

        fn launch(
            &mut self,
            _request: &LaunchRequest,
        ) -> Result<crate::backend::LaunchOutcome, BackendError> {
            self.frame_seq += 1;
            let observation = self.observation(false, None);
            Ok(crate::backend::LaunchOutcome {
                session_id: "s_rel3a".to_string(),
                package: "dev.acos.fixtures.counter".to_string(),
                frame: Some(observation.frame.clone()),
                screenshot_png: None,
                crashed: None,
                detail: serde_json::json!({}),
            })
        }

        fn observe(&mut self) -> Result<SessionObservation, BackendError> {
            self.cached.clone().ok_or_else(|| BackendError::Timeout {
                detail: "no observation yet".to_string(),
            })
        }

        fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
            self.polls += 1;
            let mode = self.next_mode;
            self.modes.push(mode.as_str());
            self.frame_seq += 1;
            if mode == ObservationSettle::Content {
                self.content_polls += 1;
            }
            let text_ready = if self.flip_after_first_content && mode == ObservationSettle::Content
            {
                self.content_polls == 1
            } else {
                self.polls > self.text_missing_polls
            };
            let observation = match mode {
                ObservationSettle::Strict => {
                    if self.animating {
                        return Err(Self::strict_timeout());
                    }
                    self.observation(
                        text_ready,
                        Some(serde_json::json!({
                            "mode": "strict",
                            "settled": true,
                            "bound": "strict-event",
                            "tree_age_ms": 7,
                        })),
                    )
                }
                ObservationSettle::Content => self.observation(
                    text_ready,
                    Some(serde_json::json!({
                        "mode": "content",
                        "settled": true,
                        "bound": "content-stable",
                        "window_ms": 300,
                        "traversals": 3,
                        "elapsed_ms": 320,
                        "frame_seq": self.frame_seq,
                        "pixel_evidence": false,
                    })),
                ),
            };
            self.cached = Some(observation.clone());
            Ok(observation)
        }

        fn capture(&mut self) -> Result<SessionObservation, BackendError> {
            self.refresh()
        }

        fn set_observation_settle(&mut self, mode: ObservationSettle) {
            self.next_mode = mode;
        }
    }

    fn scenario(yaml: &str) -> Scenario {
        Scenario::from_yaml_str(yaml).expect("scenario parses")
    }

    fn run(scenario_yaml: &str, backend: AnimatingBackend) -> RunOutcome {
        run_recording(scenario_yaml, backend).0
    }

    /// Like [`run`], but also returns the observation settle modes the backend
    /// was asked for, in order (REL3A: the mode must not leak between steps).
    fn run_recording(
        scenario_yaml: &str,
        mut backend: AnimatingBackend,
    ) -> (RunOutcome, Vec<&'static str>) {
        let temp = std::env::temp_dir().join(format!(
            "raydo-rel3a-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).expect("scratch dir");
        // `run_scenario` hashes the scenario file for the reproducer, so the path
        // must name real bytes (the backend never reads it).
        let scenario_path = temp.join("rel3a.yaml");
        std::fs::write(&scenario_path, scenario_yaml).expect("scenario file");
        let options = RunOptions {
            apk: PathBuf::from("fixtures/build/apps/counter.apk"),
            splits: Vec::new(),
            split_report: None,
            scenario_path,
            artifacts_dir: temp.clone(),
            required_fidelity: None,
            request_id: "req_rel3a".to_string(),
            flags: Vec::new(),
            raydo_version: "0.3.0".to_string(),
            // REL3B: the engine the run was started with and the structured
            // warnings it collected. These unit tests run a scripted backend
            // that emulates the ART content rule, and the scenario declares no
            // `engine:`, so the provenance fields never change a verdict here.
            services: Vec::new(),
            engine: "art".to_string(),
            warnings: Vec::new(),
        };
        let parsed = scenario(scenario_yaml);
        let outcome = run_scenario(
            &parsed,
            &options,
            &mut backend,
            &crate::clock::FixedClock::new(1_794_318_674_000),
        )
        .expect("run_scenario succeeds");
        let modes = backend.modes.clone();
        let _ = std::fs::remove_dir_all(&temp);
        (outcome, modes)
    }

    const HEADER: &str = "version: 1\nname: rel3a\napp: dev.acos.fixtures.counter\nisolation: process\ndisplay: {mode: offscreen, width: 100, height: 100, density_dpi: 420}\n";

    /// HWFALLBACK: a window that asked for `FLAG_HARDWARE_ACCELERATED` and got
    /// software rendering is named in the verdict (note + provenance warning),
    /// once per window however many observations see it; a run whose windows
    /// all rendered as asked has neither.
    #[test]
    fn hardware_renderer_fallback_is_a_visible_verdict_note() {
        let yaml = format!(
            "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n"
        );
        let mut backend = AnimatingBackend::new(true);
        backend.renderer_fallback = true;
        backend.cached = Some(backend.observation(false, None));
        let verdict = run(&yaml, backend).verdict;
        let notes: Vec<&String> = verdict
            .notes
            .iter()
            .filter(|n| n.starts_with("hardware_renderer_fallback:"))
            .collect();
        let lost = verdict.notes.iter().filter(|n| n.starts_with("render_effect_lost:"));
        assert_eq!(lost.count(), 1, "one note per window: {:?}", verdict.notes);
        assert_eq!(notes.len(), 1, "one note per window: {:?}", verdict.notes);
        assert!(
            notes[0].contains("package=dev.acos.fixtures.counter"),
            "{}",
            notes[0]
        );
        assert!(notes[0].contains("window=Overlay#1"), "{}", notes[0]);
        let warnings = verdict.provenance.as_ref().expect("provenance")["warnings"]
            .as_array()
            .expect("warnings")
            .clone();
        assert!(
            warnings
                .iter()
                .any(|w| w["code"] == "hardware_renderer_fallback" && w["window"] == "Overlay#1"),
            "{warnings:?}"
        );

        let clean = run(&yaml, AnimatingBackend::new(true)).verdict;
        assert!(
            !clean
                .notes
                .iter()
                .any(|n| n.contains("hardware_renderer_fallback") || n.contains("render_effect_lost")),
            "{:?}",
            clean.notes
        );
    }

    /// REL3A §1/§2: a `wait_for` on a forever-animating screen passes on the
    /// content-stable rule by default and says so in its step JSON.
    ///
    /// Before REL3A, `wait_for` had no settle option and every poll used the
    /// strict rule, so this step could only time out (the v0.3.0 P1 report: 31 s
    /// TIMEOUT on the RN onboarding screen, `animations: off` did not help).
    #[test]
    fn wait_for_falls_back_to_content_and_reports_it() {
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n"
            ),
            AnimatingBackend::new(true),
        );
        let step = &outcome.verdict.steps[0];
        assert_eq!(
            step.status,
            Status::Pass,
            "content stability backs a text wait"
        );
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["mode"], "content");
        assert_eq!(settle["settled"], true);
        assert_eq!(settle["fallback_from"], "strict");
        assert!(
            settle["waited_ms"].as_u64().is_some(),
            "waited_ms is present"
        );
        assert!(settle["reason"].as_str().is_some(), "reason is present");
    }

    /// REL3A §2: one content-settled observation is not a verdict. A wait whose
    /// condition holds on the first stable sample and then stops holding must
    /// not pass (it did before REL3A: the first sample was returned at once).
    #[test]
    fn a_single_content_observation_does_not_pass_a_wait() {
        let mut backend = AnimatingBackend::new(true);
        backend.flip_after_first_content = true;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: results}}, timeout_ms: 1500}}\n"
            ),
            backend,
        );
        let step = &outcome.verdict.steps[0];
        assert!(
            !step.status.is_pass(),
            "a condition that held on one content sample and then stopped must not pass"
        );
    }

    /// REL3A §1: the observation settle rule is scoped to the observation loop.
    /// A content fallback in a wait must be restored to strict before the next
    /// step's capture; otherwise the capture inherits `settle: content` and
    /// reports pixel evidence from a frame that never stopped animating.
    #[test]
    fn a_content_observation_does_not_leak_into_the_next_capture() {
        let (outcome, modes) = run_recording(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n  - capture: {{name: leak, fresh: true}}\n"
            ),
            AnimatingBackend::new(true),
        );
        assert_eq!(outcome.verdict.steps[0].status, Status::Pass);
        let capture = &outcome.verdict.steps[1];
        assert!(
            !capture.status.is_pass(),
            "a capture after a content wait must use the strict rule, not inherit content"
        );
        assert_eq!(
            modes.last().copied(),
            Some("strict"),
            "the capture must observe under strict, got modes {modes:?}"
        );
    }

    /// REL3A §1/§3: `wait_for {settle: strict}` never silently falls back, and a
    /// strict settle that never succeeds is a TIMEOUT, never a pass.
    #[test]
    fn wait_for_strict_on_an_animating_screen_is_a_timeout() {
        let outcome = run(
            &format!("{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 300, settle: strict}}\n"),
            AnimatingBackend::new(true),
        );
        let step = &outcome.verdict.steps[0];
        assert_eq!(step.status, Status::Timeout);
        assert!(!step.status.is_pass());
        let error = step.error.as_ref().expect("structured error");
        assert_eq!(error.code, ErrorCode::Timeout);
        assert_eq!(error.code.class().as_str(), "infra_timeout");
    }

    /// REL3A §4: `assert_text` honours `timeout_ms`. Before the fix the assertion
    /// read the bound frame once (1 ms after the action) and failed even though
    /// the text arrived moments later (F-13). With `timeout_ms` absent it still
    /// evaluates exactly one observation, so the old cheap path is unchanged.
    #[test]
    fn assert_text_honours_timeout_ms() {
        let mut backend = AnimatingBackend::new(false);
        backend.text_missing_polls = 2;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 2000, settle: strict}}\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}, timeout_ms: 4000}}\n"
            ),
            backend,
        );
        assert_eq!(outcome.verdict.steps[0].status, Status::Pass);
        let step = &outcome.verdict.steps[1];
        assert_eq!(
            step.status,
            Status::Pass,
            "the assertion waited for the async text instead of racing it"
        );
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["settled"], true);
        assert!(settle["waited_ms"].as_u64().is_some());

        // Without `timeout_ms` the assertion is the single-observation check it
        // always was: the same screen fails.
        let mut backend = AnimatingBackend::new(false);
        backend.text_missing_polls = 2;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 2000, settle: strict}}\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}}}\n"
            ),
            backend,
        );
        assert_eq!(outcome.verdict.steps[1].status, Status::Fail);
    }

    /// REL3A §1/§4: assertions use the content-stable fallback too, so a text
    /// assertion on an animating screen does not need `settle: content` spelled
    /// out.
    #[test]
    fn assert_text_waits_under_content_settle_on_an_animating_screen() {
        let mut backend = AnimatingBackend::new(true);
        backend.text_missing_polls = 1;
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}, timeout_ms: 4000}}\n"
            ),
            backend,
        );
        let step = &outcome.verdict.steps[0];
        assert_eq!(step.status, Status::Pass);
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["mode"], "content");
        assert_eq!(settle["settled"], true);
        assert_eq!(settle["fallback_from"], "strict");
    }

    /// REL3A §3: an assertion that never obtains a settled observation fails as
    /// an infra timeout (error class `infra_timeout`), never as a pass and never
    /// as an app assertion failure.
    #[test]
    fn an_assertion_without_a_settled_observation_is_an_infra_timeout() {
        // Content is requested explicitly, and the backend reports a content
        // record for a different frame (so nothing it says can be trusted).
        struct NeverSettles(AnimatingBackend);
        impl Backend for NeverSettles {
            fn id(&self) -> &'static str {
                "rel3a-never"
            }
            fn protocol_backend(&self) -> ProtocolBackend {
                ProtocolBackend::RaydoNative
            }
            fn fidelity(&self) -> Fidelity {
                Fidelity::NativeRuntime
            }
            fn capabilities(&self) -> Capabilities {
                self.0.capabilities()
            }
            fn manifest(
                &mut self,
                apk: &Path,
            ) -> Result<crate::backend::ManifestInfo, BackendError> {
                self.0.manifest(apk)
            }
            fn launch(
                &mut self,
                request: &LaunchRequest,
            ) -> Result<crate::backend::LaunchOutcome, BackendError> {
                self.0.launch(request)
            }
            fn observe(&mut self) -> Result<SessionObservation, BackendError> {
                self.0.observe()
            }
            fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
                Err(AnimatingBackend::strict_timeout())
            }
            fn set_observation_settle(&mut self, mode: ObservationSettle) {
                self.0.set_observation_settle(mode);
            }
        }
        let temp = std::env::temp_dir().join(format!("raydo-rel3a-never-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp);
        std::fs::create_dir_all(&temp).expect("scratch dir");
        // `run_scenario` hashes the scenario file for the reproducer, so the path
        // must name real bytes (the backend never reads it).
        let yaml = format!(
            "{HEADER}steps:\n  - assert_text: {{selector: {{id: results}}, text: {{exact: 19 results}}, timeout_ms: 300}}\n"
        );
        let scenario_path = temp.join("rel3a.yaml");
        std::fs::write(&scenario_path, &yaml).expect("scenario file");
        let options = RunOptions {
            apk: PathBuf::from("fixtures/build/apps/counter.apk"),
            splits: Vec::new(),
            split_report: None,
            scenario_path,
            artifacts_dir: temp.clone(),
            required_fidelity: None,
            request_id: "req_rel3a_never".to_string(),
            flags: Vec::new(),
            raydo_version: "0.3.0".to_string(),
            // REL3B: the engine the run was started with and the structured
            // warnings it collected. These unit tests run a scripted backend
            // that emulates the ART content rule, and the scenario declares no
            // `engine:`, so the provenance fields never change a verdict here.
            services: Vec::new(),
            engine: "art".to_string(),
            warnings: Vec::new(),
        };
        let parsed = scenario(&yaml);
        let mut backend = NeverSettles(AnimatingBackend::new(true));
        let outcome = run_scenario(
            &parsed,
            &options,
            &mut backend,
            &crate::clock::FixedClock::new(1_794_318_674_000),
        )
        .expect("run_scenario succeeds");
        let _ = std::fs::remove_dir_all(&temp);
        let step = &outcome.verdict.steps[0];
        assert_eq!(step.status, Status::Timeout);
        let error = step.error.as_ref().expect("structured error");
        assert_eq!(error.code.class().as_str(), "infra_timeout");
        let settle = step.settle.as_ref().expect("a settle record");
        assert_eq!(settle["settled"], false);
    }

    /// REL3A §1: content stability still never backs a pixel claim. The pixel
    /// assertion that follows a content-settled wait fails closed.
    #[test]
    fn a_pixel_assertion_after_a_content_settled_wait_fails_closed() {
        let outcome = run(
            &format!(
                "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 4000}}\n  - assert_region: {{x: 0, y: 0, w: 10, h: 10, min_distinct_colors: 1}}\n"
            ),
            AnimatingBackend::new(true),
        );
        assert_eq!(outcome.verdict.steps[0].status, Status::Pass);
        let step = &outcome.verdict.steps[1];
        assert!(!step.status.is_pass(), "a pixel claim needs pixel evidence");
        let error = step.error.as_ref().expect("structured error");
        let details = error.details.as_ref().expect("details");
        assert_eq!(details["reason"], "content_settle_pixel");
    }

    /// REL3A §2: an observation may only be labelled `mode: content` on a
    /// backend settle record. With no record the executor names the rule it
    /// asked for and marks it unconfirmed - never a content verdict it did not
    /// measure.
    #[test]
    fn an_unconfirmed_content_observation_is_labelled_strict() {
        let backend = AnimatingBackend::new(false);
        let observation = backend.observation(true, None);
        let record = settle_record_of(&observation, ObservationSettle::Content, 12, Some("strict"))
            .expect("a record");
        assert_eq!(record["mode"], "strict");
        assert_eq!(record["fallback_unconfirmed"], true);
        assert_eq!(record["requested_mode"], "content");
        assert_eq!(record["settled"], true);
        assert_eq!(
            record["reason"],
            crate::settle::SETTLE_REASON_FALLBACK_UNCONFIRMED
        );
    }

    /// REL3A §1: `settle: fast` is rejected on waits and assertions at
    /// validation time, with the options that do work named.
    #[test]
    fn fast_is_rejected_on_observation_steps() {
        for yaml in [
            "  - wait_for: {selector: {id: title}, timeout_ms: 1000, settle: fast}\n",
            "  - assert_text: {selector: {id: title}, text: {contains: Welcome}, settle: fast}\n",
            "  - assert_visible: {selector: {id: title}, settle: fast}\n",
            "  - assert_state: {selector: {id: title}, visible: true, settle: fast}\n",
        ] {
            let error = Scenario::from_yaml_str(&format!("{HEADER}steps:\n{yaml}"))
                .expect_err("settle: fast must be INVALID_SCENARIO");
            assert!(
                error
                    .errors
                    .iter()
                    .any(|error| error.path.ends_with(".settle")),
                "settle: fast must be rejected at the step's `settle` path for {yaml}: {error:?}"
            );
        }
        // And the modes that do work parse cleanly.
        let parsed = scenario(&format!(
            "{HEADER}steps:\n  - wait_for: {{selector: {{id: title}}, timeout_ms: 1000, settle: content}}\n  - assert_text: {{selector: {{id: title}}, text: {{contains: Welcome}}, settle: content, timeout_ms: 2000}}\n"
        ));
        assert_eq!(parsed.validate().errors, Vec::new());
    }
