    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// A Metro that maps generated line 1 to `Other.js` and line 2 to `App.js`.
    fn mock_metro() -> (u16, Arc<Mutex<usize>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(0));
        let count = Arc::clone(&requests);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..split]);
                        let len = head
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        if raw.len() >= split + 4 + len {
                            break;
                        }
                    }
                }
                *count.lock().unwrap() += 1;
                let text = String::from_utf8_lossy(&raw);
                let (head, req_body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
                let mut parts = head.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("");
                let response = if method == "POST" && path == "/symbolicate" {
                    let file = if req_body.contains("\"lineNumber\":1,") {
                        "Other.js"
                    } else {
                        "App.js"
                    };
                    let body = serde_json::json!({
                        "stack": [{"file": file, "lineNumber": 7, "column": 0}]
                    })
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_string()
                };
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (port, requests)
    }

    fn thrown(seq: u64, line: u32) -> LogRecord {
        LogRecord {
            seq,
            timestamp_ms: seq,
            level: raydo_protocol::LogLevel::Error,
            tag: "ReactNative".into(),
            message: format!("TypeError: x, stack:\nonPress@{line}:5"),
        }
    }

    fn wait_for<'a>(
        port: u16,
        current: Option<&str>,
        assertion: &'a raydo_protocol::scenario::JsErrorAssertion,
    ) -> JsWait<'a> {
        JsWait {
            assertion,
            scope_start: 0,
            symbolicator: crate::symbolicate::Symbolicator::new(Some(port), None),
            current_revision: current.map(str::to_string),
            entry: JsEntry::starting_now(assertion.timeout_ms),
        }
    }

    /// One poll over `logs` without a screen: did it settle the assertion?
    fn polled(
        port: u16,
        assertion: &raydo_protocol::scenario::JsErrorAssertion,
        logs: &[LogRecord],
        symbols: &mut RnSymbolication,
    ) -> bool {
        let wait = wait_for(port, None, assertion);
        JsObservation::new(&wait, logs, None, 0, SYMBOLICATE_RETRY, symbols).settled(assertion)
    }

    fn assertion(value: serde_json::Value) -> raydo_protocol::scenario::JsErrorAssertion {
        serde_json::from_value(value).unwrap()
    }

    /// A backend whose screen reads and log lines are scripted: `reads[n]` is
    /// the n-th traversal, as (tree nodes or a failure, the lines the app logs
    /// while it is read).
    #[derive(Default)]
    struct Screens {
        reads: std::collections::VecDeque<(
            Result<Vec<raydo_protocol::ui::UiNode>, ()>,
            Vec<LogRecord>,
        )>,
        pending: Vec<LogRecord>,
        refreshes: usize,
        /// How long the n-th traversal takes (none: instant).
        delays: std::collections::VecDeque<Duration>,
        /// How long the n-th log fetch takes (none: instant).
        log_delays: std::collections::VecDeque<Duration>,
        /// Reads are cut off at the read timeout; otherwise they ignore it and
        /// answer late.
        cuts_reads_off: bool,
        read_timeout: Option<Duration>,
        /// The read timeout in force at each traversal and log fetch.
        screen_timeouts: Vec<Option<Duration>>,
        log_timeouts: Vec<Option<Duration>>,
        /// When each traversal started.
        read_at: Vec<std::time::Instant>,
        /// Every settle budget the executor set.
        budgets: Vec<Option<u64>>,
        log_fetch_fails: bool,
        /// Every tree claims another frame than its observation.
        unbound: bool,
        /// How many of the first traversals return a non-meaningful frame.
        blank_frames: usize,
    }

    impl Screens {
        fn wait(&self, delay: Duration) -> Result<(), BackendError> {
            match self
                .read_timeout
                .filter(|limit| self.cuts_reads_off && *limit < delay)
            {
                Some(limit) => {
                    std::thread::sleep(limit);
                    Err(BackendError::Timeout {
                        detail: "read cut off".into(),
                    })
                }
                None => {
                    std::thread::sleep(delay);
                    Ok(())
                }
            }
        }
    }

    impl Backend for Screens {
        fn id(&self) -> &'static str {
            "screens"
        }
        fn protocol_backend(&self) -> raydo_protocol::Backend {
            raydo_protocol::Backend::RaydoNative
        }
        fn fidelity(&self) -> raydo_protocol::Fidelity {
            raydo_protocol::Fidelity::NativeRuntime
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                logs: true,
                ui_tree: true,
                ..Capabilities::default()
            }
        }
        fn manifest(&mut self, apk: &Path) -> Result<crate::backend::ManifestInfo, BackendError> {
            crate::manifest::load_manifest(apk)
        }
        fn refresh(&mut self) -> Result<SessionObservation, BackendError> {
            self.refreshes += 1;
            self.read_at.push(std::time::Instant::now());
            self.screen_timeouts.push(self.read_timeout);
            let delay = self.delays.pop_front().unwrap_or_default();
            let (nodes, logged) = self
                .reads
                .pop_front()
                .unwrap_or((Ok(Vec::new()), Vec::new()));
            self.pending.extend(logged);
            self.wait(delay)?;
            let nodes = nodes.map_err(|()| BackendError::Timeout {
                detail: "no settle".into(),
            })?;
            let frame = raydo_protocol::frame::FrameMeta::new(
                8,
                "2026-11-28T00:00:00.000Z",
                "t",
                10,
                10,
                420,
                "h",
                self.refreshes > self.blank_frames,
            );
            let mut tree =
                raydo_protocol::ui::UiTree::new(frame.clone(), "dev.acos.fixtures.rnhello", nodes);
            if self.unbound {
                tree.frame.frame_seq = 9;
            }
            Ok(SessionObservation {
                session_id: "s_screens".into(),
                package: "dev.acos.fixtures.rnhello".into(),
                frame,
                tree,
                screenshot_png: None,
                crashed: None,
                input: None,
                settle: None,
            })
        }
        fn set_settle_timeout(&mut self, timeout_ms: Option<u64>) {
            self.budgets.push(timeout_ms);
        }
        fn set_read_timeout(&mut self, timeout: Option<Duration>) {
            self.read_timeout = timeout;
        }
        fn logs_since(&mut self, _since: u64) -> Result<Vec<LogRecord>, BackendError> {
            self.log_timeouts.push(self.read_timeout);
            let delay = self.log_delays.pop_front().unwrap_or_default();
            self.wait(delay)?;
            if self.log_fetch_fails {
                return Err(BackendError::Timeout {
                    detail: "logd is gone".into(),
                });
            }
            Ok(std::mem::take(&mut self.pending))
        }
    }

    fn redbox() -> Vec<raydo_protocol::ui::UiNode> {
        let mut title = raydo_protocol::ui::UiNode::new(
            "t",
            "android.widget.TextView",
            raydo_protocol::ui::Bounds::new(0, 0, 10, 10),
        )
        .with_text("TypeError: still up");
        title.resource_id = "app:id/catalyst_redbox_title".into();
        vec![title]
    }

    fn observed(
        backend: &mut Screens,
        wait: JsWait<'_>,
    ) -> (Option<JsEvidence>, Option<BackendError>) {
        let mut failure = None;
        let observation = observe_js_error(
            backend,
            true,
            wait,
            &mut Vec::new(),
            &mut 0,
            &mut failure,
            &mut RnSymbolication::default(),
        );
        (observation, failure)
    }

    fn judged(
        assertion: &raydo_protocol::scenario::JsErrorAssertion,
        backend: &mut Screens,
    ) -> StepExec {
        let (observation, failure) = observed(backend, wait_for(1, None, assertion));
        assert!(failure.is_none(), "{failure:?}");
        js_error_step("screens", assertion, observation)
    }

    /// `none: true`: the read that ends the wait is the one judged.
    #[test]
    fn none_waits_for_a_clear_screen_and_judges_that_read() {
        let timed = assertion(serde_json::json!({"none": true, "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.extend([
            (Ok(redbox()), vec![]),
            (Ok(redbox()), vec![]),
            (Ok(vec![]), vec![]),
        ]);
        // a dialog that would appear on any later read must not be consulted
        backend.reads.push_back((Ok(redbox()), vec![]));
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 3);
        assert!(step.observation.unwrap().tree.nodes.is_empty());

        // a clear screen and an empty log pass on the first read
        let mut backend = Screens::default();
        assert_eq!(judged(&timed, &mut backend).status, Status::Pass);
        assert_eq!(backend.refreshes, 1);

        // still up at the deadline: a fail, from the last read
        let short = assertion(serde_json::json!({"none": true, "timeout_ms": 40}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend((0..100).map(|_| (Ok(redbox()), vec![])));
        let step = judged(&short, &mut backend);
        assert_eq!(step.status, Status::Fail);
        assert_eq!(backend.refreshes, 100 - backend.reads.len());
    }

    #[test]
    fn none_never_passes_on_a_screen_it_could_not_read() {
        for timeout in [None, Some(30)] {
            let none = assertion(serde_json::json!({"none": true, "timeout_ms": timeout}));
            let mut backend = Screens::default();
            backend.reads.extend((0..100).map(|_| (Err(()), vec![])));
            let step = judged(&none, &mut backend);
            assert_eq!(
                step.status,
                Status::Timeout,
                "{timeout:?}: {:?}",
                step.error
            );
        }
        // the log alone still proves an error that is asked for
        let named = assertion(serde_json::json!({"name": "TypeError"}));
        let mut backend = Screens::default();
        backend.reads.push_back((Err(()), vec![thrown(1, 2)]));
        assert_eq!(judged(&named, &mut backend).status, Status::Pass);
    }

    /// A blank frame is not a clear screen, however clean the log is.
    #[test]
    fn none_never_passes_on_a_non_meaningful_frame() {
        for timeout in [None, Some(40)] {
            let none = assertion(serde_json::json!({"none": true, "timeout_ms": timeout}));
            let mut backend = Screens {
                blank_frames: usize::MAX,
                ..Screens::default()
            };
            let step = judged(&none, &mut backend);
            assert_ne!(step.status, Status::Pass, "{timeout:?}");
            let error = step.error.expect("structured");
            assert_eq!(
                error.code,
                ErrorCode::NoFreshFrame,
                "{timeout:?}: {error:?}"
            );
            assert!(step.observation.is_none() && step.assertions.is_empty());
            assert_eq!(
                backend.refreshes > 1,
                timeout.is_some(),
                "a timed step reads again"
            );
        }

        // a timed wait goes on until a meaningful frame shows the clear screen
        let timed = assertion(serde_json::json!({"none": true, "timeout_ms": 2000}));
        let mut backend = Screens {
            blank_frames: 2,
            ..Screens::default()
        };
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 3);
        assert!(step.observation.unwrap().frame.meaningful);

        // a blank frame read in time stands when the next read ends late
        let short = assertion(serde_json::json!({"none": true, "timeout_ms": 150}));
        let mut backend = Screens {
            blank_frames: 1,
            ..Screens::default()
        };
        backend
            .delays
            .extend([Duration::ZERO, Duration::from_millis(400)]);
        let step = judged(&short, &mut backend);
        assert_eq!(
            step.error.expect("structured").code,
            ErrorCode::NoFreshFrame
        );
        assert_eq!(backend.refreshes, 2);
    }

    /// The log's own evidence is judged as ever beside a blank frame, whose tree
    /// proves nothing.
    #[test]
    fn a_non_meaningful_frame_leaves_the_log_evidence_alone() {
        let blank = || Screens {
            blank_frames: usize::MAX,
            ..Screens::default()
        };
        let named = assertion(serde_json::json!({"name": "TypeError"}));
        let mut backend = blank();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        assert_eq!(judged(&named, &mut backend).status, Status::Pass);

        let none = assertion(serde_json::json!({"none": true}));
        let mut backend = blank();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        let step = judged(&none, &mut backend);
        assert_eq!(step.status, Status::Fail, "{:?}", step.error);
        assert!(step.error.unwrap().message.contains("still reported"));

        // an error only the blank frame's tree names satisfies nothing
        let shown = assertion(serde_json::json!({"message": "still up"}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(redbox()), vec![]));
        assert_eq!(judged(&shown, &mut backend).status, Status::Pass);
        let mut backend = blank();
        backend.reads.push_back((Ok(redbox()), vec![]));
        assert_eq!(judged(&shown, &mut backend).status, Status::Fail);
    }

    /// A line written while the last screen was read is part of the verdict.
    #[test]
    fn logs_written_during_the_screen_read_are_judged() {
        for timeout in [None, Some(40)] {
            let none = assertion(serde_json::json!({"none": true, "timeout_ms": timeout}));
            let mut backend = Screens::default();
            backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
            let step = judged(&none, &mut backend);
            assert_eq!(step.status, Status::Fail, "{timeout:?}");
            assert!(step.error.unwrap().message.contains("still reported"));
        }
        // and a log that cannot be fetched afterwards is not "no error"
        let none = assertion(serde_json::json!({"none": true}));
        let mut backend = Screens {
            log_fetch_fails: true,
            ..Screens::default()
        };
        let (observation, failure) = observed(&mut backend, wait_for(1, None, &none));
        assert!(observation.is_none());
        assert!(
            matches!(failure, Some(BackendError::Timeout { .. })),
            "{failure:?}"
        );
    }

    #[test]
    fn an_unbound_observation_is_never_evidence() {
        for yaml in [
            serde_json::json!({"none": true}),
            serde_json::json!({"name": "TypeError"}),
        ] {
            let asserted = assertion(yaml);
            let mut backend = Screens {
                unbound: true,
                ..Screens::default()
            };
            backend.reads.push_back((Ok(redbox()), vec![]));
            let step = judged(&asserted, &mut backend);
            assert_eq!(step.error.expect("refused").code, ErrorCode::Internal);
            assert!(step.observation.is_none() && step.assertions.is_empty());
        }
    }

    /// A bundle failure logged while an older JS error was being read off the
    /// screen stays the latest event until a later screen read says otherwise.
    #[test]
    fn a_stale_screen_never_hides_a_newer_bundle_failure() {
        let failed = || LogRecord {
            seq: 1,
            timestamp_ms: 1,
            level: raydo_protocol::LogLevel::Error,
            tag: "ReactNative".into(),
            message: "Unable to load script. Make sure Metro is running".into(),
        };
        // one read: the order is unknown, so neither side passes or blocks
        for asserted in [
            serde_json::json!({"name": "TypeError"}),
            serde_json::json!({"bundle_unreachable": true}),
            serde_json::json!({"none": true}),
        ] {
            let mut backend = Screens::default();
            backend.reads.push_back((Ok(redbox()), vec![failed()]));
            assert_order_unknown(
                judged(&assertion(asserted.clone()), &mut backend),
                &asserted,
            );
        }

        // a timed wait reads the screen again: the failure is still the latest
        let timed = assertion(serde_json::json!({"bundle_unreachable": true, "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(redbox()), vec![failed()]));
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2, "not settled on the unordered read");

        // or the later screen still shows JavaScript: it ran after the failure
        let timed = assertion(serde_json::json!({"name": "TypeError", "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend([(Ok(redbox()), vec![failed()]), (Ok(redbox()), vec![])]);
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2);
    }

    fn assert_order_unknown(step: StepExec, case: &serde_json::Value) {
        assert_eq!(step.status, Status::Fail, "{case}: {:?}", step.error);
        let error = step.error.expect("structured");
        assert_eq!(error.code, ErrorCode::AssertionFailed, "{case}");
        assert!(
            error.message.contains("order unknown"),
            "{case}: {}",
            error.message
        );
        assert!(!step.assertions[0].passed, "{case}");
    }

    fn loader_redbox() -> Vec<raydo_protocol::ui::UiNode> {
        let mut nodes = redbox();
        nodes[0].text = "Unable to load script. Make sure Metro is running".into();
        nodes
    }

    /// The app may have recovered and then thrown between the screen read and the
    /// log fetch: a loader redbox does not outrank that line, nor the reverse.
    #[test]
    fn a_loader_redbox_and_a_newer_logged_error_prove_neither() {
        for asserted in [
            serde_json::json!({"bundle_unreachable": true}),
            serde_json::json!({"name": "TypeError"}),
            serde_json::json!({"none": true}),
        ] {
            let mut backend = Screens::default();
            backend
                .reads
                .push_back((Ok(loader_redbox()), vec![thrown(1, 2)]));
            assert_order_unknown(
                judged(&assertion(asserted.clone()), &mut backend),
                &asserted,
            );
            assert_eq!(backend.refreshes, 1);
        }

        // still unordered at the deadline (a new line during every read)
        for mut asserted in [
            serde_json::json!({"bundle_unreachable": true}),
            serde_json::json!({"name": "TypeError"}),
        ] {
            asserted["timeout_ms"] = 60.into();
            let mut backend = Screens::default();
            backend
                .reads
                .extend((1..100).map(|seq| (Ok(loader_redbox()), vec![thrown(seq, 2)])));
            assert_order_unknown(
                judged(&assertion(asserted.clone()), &mut backend),
                &asserted,
            );
            assert!(backend.refreshes > 1, "a timed step reads again");
        }

        // a second read orders them: the redbox is still up after that line
        let timed = assertion(serde_json::json!({"bundle_unreachable": true, "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.extend([
            (Ok(loader_redbox()), vec![thrown(1, 2)]),
            (Ok(loader_redbox()), vec![]),
        ]);
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2);
        // or the redbox is gone: the JavaScript line is the current state
        let timed = assertion(serde_json::json!({"name": "TypeError", "timeout_ms": 2000}));
        let mut backend = Screens::default();
        backend.reads.extend([
            (Ok(loader_redbox()), vec![thrown(1, 2)]),
            (Ok(vec![]), vec![]),
        ]);
        let step = judged(&timed, &mut backend);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);
        assert_eq!(backend.refreshes, 2);
    }

    /// A cached map read has no budget: a mapping that arrives after
    /// `timeout_ms` cannot pass the step.
    #[test]
    fn a_mapping_that_ends_after_the_deadline_never_passes() {
        const INDEX: &str = r#"{"r1":{"/index.map":"app.map"}}"#;
        const MAP: &str = r#"{"version":3,"sources":["App.js"],"names":[],"mappings":";AAMA"}"#;
        let dir = std::env::temp_dir().join(format!("raydo-late-map-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("app.map"), MAP).unwrap();
        let index = dir.join("index.json");
        let judge = |timeout_ms: u64| {
            let mapped = assertion(
                serde_json::json!({"file": "App.js", "line": 7, "timeout_ms": timeout_ms}),
            );
            let mut symbolicator = crate::symbolicate::Symbolicator::new(None, Some(dir.clone()));
            symbolicator.bundle_path = "/index.bundle".into();
            let wait = JsWait {
                assertion: &mapped,
                scope_start: 0,
                symbolicator,
                current_revision: Some("r1".into()),
                entry: JsEntry::starting_now(mapped.timeout_ms),
            };
            let mut symbols = RnSymbolication::default();
            symbols.note_revision(0, Some("r1"));
            let evidence = observe_js_error(
                &mut Screens::default(),
                false,
                wait,
                &mut vec![thrown(1, 2)],
                &mut 1,
                &mut None,
                &mut symbols,
            );
            js_error_step("screens", &mapped, evidence)
        };
        // in time, the cached map satisfies the assertion
        std::fs::write(&index, INDEX).unwrap();
        let step = judge(60_000);
        assert_eq!(step.status, Status::Pass, "{:?}", step.error);

        // the same read, answering late: a FIFO holds it until a writer comes
        std::fs::remove_file(&index).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&index)
            .status()
            .unwrap()
            .success());
        let writer = {
            let index = index.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                std::fs::write(index, INDEX).unwrap();
            })
        };
        let step = judge(100);
        writer.join().unwrap();
        assert_eq!(step.status, Status::Timeout, "{:?}", step.error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A screen read that ends after `timeout_ms` cannot turn into a pass: an
    /// earlier read stands, and a first read that is late times the step out.
    #[test]
    fn late_evidence_never_passes_the_step() {
        let none = assertion(serde_json::json!({"none": true, "timeout_ms": 150}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend([(Ok(redbox()), vec![]), (Ok(vec![]), vec![])]);
        backend
            .delays
            .extend([Duration::ZERO, Duration::from_millis(400)]);
        let step = judged(&none, &mut backend);
        assert_eq!(backend.refreshes, 2);
        assert_eq!(step.status, Status::Fail, "{:?}", step.error);
        assert!(step.error.unwrap().message.contains("still reported"));

        // the only read is late, and clear: not proof within the deadline
        let none = assertion(serde_json::json!({"none": true, "timeout_ms": 20}));
        let mut backend = Screens::default();
        backend.delays.push_back(Duration::from_millis(80));
        let step = judged(&none, &mut backend);
        assert_eq!(step.status, Status::Timeout, "{:?}", step.error);
        assert_eq!(backend.refreshes, 1);

        // the same for an error that a late read is the first to show
        let named = assertion(serde_json::json!({"name": "TypeError", "timeout_ms": 20}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        backend.delays.push_back(Duration::from_millis(80));
        assert_eq!(judged(&named, &mut backend).status, Status::Timeout);

        // without a deadline a slow single read is judged as ever
        let none = assertion(serde_json::json!({"none": true}));
        let mut backend = Screens::default();
        backend.delays.push_back(Duration::from_millis(40));
        assert_eq!(judged(&none, &mut backend).status, Status::Pass);
        assert!(backend.budgets.is_empty());
    }

    #[test]
    fn no_read_starts_after_the_deadline_and_reads_get_what_is_left() {
        let short = assertion(serde_json::json!({"none": true, "timeout_ms": 60}));
        let mut backend = Screens::default();
        backend
            .reads
            .extend((0..100).map(|_| (Ok(redbox()), vec![])));
        let started = std::time::Instant::now();
        assert_eq!(judged(&short, &mut backend).status, Status::Fail);
        for at in &backend.read_at {
            // the deadline is set just after `started`
            assert!(
                at.duration_since(started) < Duration::from_millis(70),
                "{:?}",
                backend.read_at
            );
        }
        let (last, during) = backend.budgets.split_last().expect("budgets");
        assert_eq!(*last, None, "restored after the step");
        assert_eq!(during.len(), backend.refreshes);
        assert!(
            during
                .iter()
                .all(|budget| budget.is_some_and(|ms| (1..=60).contains(&ms))),
            "{during:?}"
        );

        // far from the deadline a read keeps the engine's own budget
        let long = assertion(serde_json::json!({"none": true, "timeout_ms": 60000}));
        let mut backend = Screens::default();
        assert_eq!(judged(&long, &mut backend).status, Status::Pass);
        assert_eq!(backend.budgets, vec![None, None]);
    }

    /// A slow screen read or log fetch never passes the step, is not followed
    /// by another read, and a backend that can cut it off holds the step no
    /// longer than `timeout_ms`.
    #[test]
    fn slow_reads_are_bounded_by_the_step_deadline() {
        const SLOW: Duration = Duration::from_secs(5);
        let run = |assert: serde_json::Value, backend: &mut Screens| {
            let assert = assertion(assert);
            let started = std::time::Instant::now();
            let (observation, failure) = observed(backend, wait_for(1, None, &assert));
            let elapsed = started.elapsed();
            assert!(failure.is_none(), "{failure:?}");
            assert_eq!(backend.read_timeout, None, "restored after the step");
            (js_error_step("screens", &assert, observation), elapsed)
        };
        let none = serde_json::json!({"none": true, "timeout_ms": 100});
        let named = serde_json::json!({"name": "TypeError", "timeout_ms": 100});
        for asserted in [&none, &named] {
            for slow_screen in [true, false] {
                for cuts_reads_off in [true, false] {
                    let delay = if cuts_reads_off {
                        SLOW
                    } else {
                        Duration::from_millis(250)
                    };
                    let mut backend = Screens {
                        cuts_reads_off,
                        ..Screens::default()
                    };
                    // late evidence that would satisfy the assertion
                    if asserted == &named {
                        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
                    }
                    if slow_screen {
                        backend.delays.push_back(delay);
                    } else {
                        backend.log_delays.push_back(delay);
                    }
                    let (step, elapsed) = run(asserted.clone(), &mut backend);
                    let case = format!("{asserted} screen={slow_screen} cut={cuts_reads_off}");
                    assert_eq!(step.status, Status::Timeout, "{case}: {:?}", step.error);
                    assert_eq!(backend.refreshes, 1, "{case}");
                    // no log fetch starts once the screen read used the budget
                    assert_eq!(
                        backend.log_timeouts.len(),
                        usize::from(!slow_screen),
                        "{case}"
                    );
                    for limit in backend.screen_timeouts.iter().chain(&backend.log_timeouts) {
                        assert!(
                            limit.is_some_and(|limit| limit <= Duration::from_millis(100)),
                            "{case}: {limit:?}"
                        );
                    }
                    if cuts_reads_off {
                        assert!(elapsed < Duration::from_secs(1), "{case}: {elapsed:?}");
                    }
                }
            }
        }

        // after a read completed in time, a cut-off one leaves that verdict
        for slow_screen in [true, false] {
            let mut backend = Screens {
                cuts_reads_off: true,
                ..Screens::default()
            };
            backend
                .reads
                .extend([(Ok(redbox()), vec![]), (Ok(vec![]), vec![])]);
            let delays = [Duration::ZERO, SLOW];
            if slow_screen {
                backend.delays.extend(delays);
            } else {
                backend.log_delays.extend(delays);
            }
            let (step, elapsed) = run(none.clone(), &mut backend);
            assert_eq!(step.status, Status::Fail, "{slow_screen}: {:?}", step.error);
            assert!(step.error.unwrap().message.contains("still reported"));
            assert_eq!(backend.refreshes, 2);
            assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
        }

        // an error `none: true` did see stays a failure with the log unread
        let mut backend = Screens {
            cuts_reads_off: true,
            ..Screens::default()
        };
        backend.reads.push_back((Ok(redbox()), vec![]));
        backend.log_delays.push_back(SLOW);
        let (step, _) = run(none, &mut backend);
        assert_eq!(step.status, Status::Fail, "{:?}", step.error);

        // no deadline: no read timeout is imposed
        let mut backend = Screens::default();
        let (step, _) = run(serde_json::json!({"none": true}), &mut backend);
        assert_eq!(step.status, Status::Pass);
        assert_eq!(
            (backend.screen_timeouts, backend.log_timeouts),
            (vec![None], vec![None])
        );
    }

    #[test]
    fn saved_screen_evidence_fills_the_final_read_without_replacing_it() {
        let logged = crate::rn_errors::parse_logs(&[thrown(1, 2)])
            .js_error
            .unwrap();
        let mut stackless = logged.clone();
        stackless.frames.clear();
        stackless.kind = "fatal".into();
        stackless.component_stack = Some("in App".into());

        // frames the final parse recovered stay; the dialog's kind survives
        let mut current = Some(logged.clone());
        merge_saved_screen(&mut current, stackless.clone());
        let merged = current.unwrap();
        assert_eq!(merged.frames, logged.frames);
        assert_eq!(merged.kind, "fatal");
        assert_eq!(merged.component_stack.as_deref(), Some("in App"));

        // frames only the screen had are kept
        let mut current = Some(stackless.clone());
        current.as_mut().unwrap().kind = "soft".into();
        merge_saved_screen(&mut current, logged.clone());
        assert_eq!(current.unwrap().frames, logged.frames);

        // nothing from the log: the screen's error is the error
        let mut current = None;
        merge_saved_screen(&mut current, stackless.clone());
        assert_eq!(current, Some(stackless));
    }

    /// A second step that only the screen informs cannot erase what an earlier
    /// one learned about the logged error.
    #[test]
    fn screen_only_evidence_never_replaces_the_logged_errors() {
        let error = |line| {
            crate::rn_errors::parse_logs(&[thrown(1, line)])
                .js_error
                .unwrap()
        };
        let mut symbols = RnSymbolication::default();
        symbols.keep_screen(Some(10), 0, error(1));
        symbols.keep_screen(None, 0, error(2));
        assert_eq!(symbols.take_screen(Some(10)), Some(error(1)));
        symbols.keep_screen(Some(10), 0, error(1));
        assert_eq!(symbols.take_screen(Some(11)), None, "another occurrence");
        assert_eq!(symbols.take_screen(None), Some(error(2)));
    }

    /// One deadline: a Metro that never answers cannot hold the step past
    /// `timeout_ms`, and nothing asks it again after expiry.
    #[test]
    fn a_stalled_metro_is_bounded_by_the_step_deadline() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(Mutex::new(0));
        let count = Arc::clone(&connections);
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().flatten() {
                *count.lock().unwrap() += 1;
                held.push(stream); // never answers
            }
        });
        let timed = assertion(serde_json::json!({"file": "App.js", "timeout_ms": 250}));
        let mut backend = Screens::default();
        backend.reads.push_back((Ok(vec![]), vec![thrown(1, 2)]));
        let started = std::time::Instant::now();
        let (observation, _) = observed(&mut backend, wait_for(port, None, &timed));
        let step = js_error_step("screens", &timed, observation);
        assert!(
            started.elapsed() < Duration::from_millis(900),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(step.status, Status::Fail);
        assert!(step.error.unwrap().message.contains("not symbolicated"));
        // one `/symbolicate` and, the budget then being spent, no map download
        assert_eq!(*connections.lock().unwrap(), 1);
    }

    /// After `stop` another process may hold the port: it is never asked again,
    /// and the stopped revision's remembered answer still serves.
    #[test]
    fn a_stopped_dev_server_port_is_not_queried() {
        let (port, requests) = mock_metro();
        let scratch = std::env::temp_dir().join(format!("raydo-stopped-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let mut host = crate::dev_server::DevServerHost::default();
        host.fake_running(port, &scratch.join("copy"));
        let mut symbols = RnSymbolication::default();
        symbols.note_revision(0, host.bundle_revision());
        let revision = host.bundle_revision().map(str::to_string);
        let ask =
            |symbols: &mut RnSymbolication, host: &crate::dev_server::DevServerHost, seq: u64| {
                let mut error = crate::rn_errors::parse_logs(&[thrown(seq, 2)])
                    .js_error
                    .unwrap();
                symbols.symbolicate(
                    run_symbolicator(host, &scratch),
                    Some((0, seq)),
                    host.bundle_revision(),
                    &mut error,
                    Duration::ZERO,
                );
                error
            };
        assert!(ask(&mut symbols, &host, 1).symbolicated);
        let asked = *requests.lock().unwrap();
        host.stop().unwrap();
        assert_eq!(host.bundle_revision().map(str::to_string), revision);
        assert_eq!(run_symbolicator(&host, &scratch).port, None);
        assert!(
            ask(&mut symbols, &host, 1).symbolicated,
            "the memo of that revision"
        );
        let unseen = ask(&mut symbols, &host, 7);
        assert!(!unseen.symbolicated);
        assert!(unseen
            .symbolication_reason
            .unwrap()
            .contains("the dev server was stopped"));
        assert_eq!(*requests.lock().unwrap(), asked);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn a_wait_continues_past_an_error_that_maps_to_another_file() {
        let assertion: raydo_protocol::scenario::JsErrorAssertion =
            serde_json::from_value(serde_json::json!({"name": "TypeError", "file": "App.js"}))
                .unwrap();
        let (port, requests) = mock_metro();
        let mut symbols = RnSymbolication::default();
        let mut logs = vec![thrown(1, 1)];
        for _ in 0..3 {
            assert!(!polled(port, &assertion, &logs, &mut symbols));
        }
        assert_eq!(*requests.lock().unwrap(), 1, "one request per occurrence");
        logs.push(thrown(2, 2));
        assert!(polled(port, &assertion, &logs, &mut symbols));
        assert_eq!(*requests.lock().unwrap(), 2);

        // `symbolicated: false` does not end on a raw view of a mappable error
        let raw: raydo_protocol::scenario::JsErrorAssertion =
            serde_json::from_value(serde_json::json!({"symbolicated": false})).unwrap();
        assert!(!polled(port, &raw, &logs, &mut symbols));
    }

    #[test]
    fn an_error_is_mapped_against_the_revision_it_was_logged_under() {
        let mut symbols = RnSymbolication::default();
        assert_eq!(symbols.revision_of(Some(0)), None);
        symbols.note_revision(0, Some("a"));
        assert_eq!(
            symbols.revision_of(None),
            Some("a"),
            "one revision: the screen's too"
        );
        symbols.note_revision(0, Some("a"));
        symbols.note_revision(3, Some("b"));
        assert_eq!(symbols.revision_of(Some(2)), Some("a"));
        assert_eq!(symbols.revision_of(Some(3)), Some("b"));
        assert_eq!(symbols.revision_of(None), None, "two revisions: unknown");

        // an error older than the served bundle is never sent to Metro
        let (port, requests) = mock_metro();
        let mut error = crate::rn_errors::parse_logs(&[thrown(1, 2)])
            .js_error
            .unwrap();
        let symbolicator = crate::symbolicate::Symbolicator::new(Some(port), None);
        symbols.symbolicate(
            symbolicator.clone(),
            Some((1, 1)),
            Some("b"),
            &mut error,
            Duration::ZERO,
        );
        assert!(!error.symbolicated);
        assert!(error
            .symbolication_reason
            .as_deref()
            .unwrap()
            .contains("the bundle changed"));
        assert_eq!(*requests.lock().unwrap(), 0);
        // mapped while its revision was served, it keeps that answer afterwards
        symbols.symbolicate(
            symbolicator.clone(),
            Some((4, 9)),
            Some("b"),
            &mut error,
            Duration::ZERO,
        );
        assert!(error.symbolicated);
        let mut again = crate::rn_errors::parse_logs(&[thrown(9, 2)])
            .js_error
            .unwrap();
        symbols.symbolicate(
            symbolicator,
            Some((4, 9)),
            Some("c"),
            &mut again,
            Duration::ZERO,
        );
        assert_eq!(again.frames, error.frames);
        assert_eq!(*requests.lock().unwrap(), 1);
    }
