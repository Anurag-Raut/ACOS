    use super::*;

    fn drain(lines: &str) -> ProbeState {
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        drain_stdout_lines(
            std::io::Cursor::new(lines.as_bytes().to_vec()),
            4096,
            Arc::clone(&state),
            None,
            0,
        );
        let out = state.lock().unwrap().clone_for_test();
        out
    }

    impl ProbeState {
        fn clone_for_test(&self) -> ProbeState {
            ProbeState {
                session_id: self.session_id.clone(),
                identity_rejects: self.identity_rejects,
                latest: self.latest.clone(),
                by_process: self.by_process.clone(),
                seq_offsets: self.seq_offsets.clone(),
                last_raw_seq: self.last_raw_seq.clone(),
                highest_seq: self.highest_seq,
                top_process: Arc::clone(&self.top_process),
                unsupported: self.unsupported.clone(),
                unsupported_seq: self.unsupported_seq,
                probe_error: self.probe_error.clone(),
                probe_errors: self.probe_errors,
                guest_launch: self.guest_launch.clone(),
                process_instances: self.process_instances.clone(),
                stdout_eof: Arc::clone(&self.stdout_eof),
                oversized_lines: self.oversized_lines,
                bad_probe_lines: self.bad_probe_lines,
                trace: None,
                marks: self.marks.clone(),
                wakes_sent: self.wakes_sent,
                wake_failures: self.wake_failures,
                stale_samples: self.stale_samples,
                stall_pending_ms: self.stall_pending_ms,
                wake: Arc::clone(&self.wake),
                anim_traced: self.anim_traced.clone(),
                touch_traced: self.touch_traced,
                commit_text_results: self.commit_text_results.clone(),
                next_commit_text_seq: self.next_commit_text_seq,
                clear_text_results: self.clear_text_results.clone(),
                next_clear_text_seq: self.next_clear_text_seq,
                prompts: self.prompts.clone(),
            }
        }
    }

    #[test]
    fn guest_launch_records_are_scoped_per_process_tag() {
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        let primary = "ACOSLAUNCH {\"outcome\":\"ok\",\"code\":null}\n";
        let secondary =
            "ACOSLAUNCH {\"outcome\":\"crash\",\"code\":\"LOOPER_THREW\",\"message\":\"secondary\"}\n";
        drain_stdout_lines(
            std::io::Cursor::new(primary.as_bytes().to_vec()),
            4096,
            Arc::clone(&state),
            None,
            0,
        );
        drain_stdout_lines(
            std::io::Cursor::new(secondary.as_bytes().to_vec()),
            4096,
            Arc::clone(&state),
            None,
            1,
        );
        let state = state.lock().unwrap();
        assert!(
            state
                .guest_launch
                .get(&0)
                .unwrap()
                .line
                .contains("\"outcome\":\"ok\""),
            "{:?}",
            state.guest_launch.get(&0).map(|record| &record.line)
        );
        assert!(
            state
                .guest_launch
                .get(&1)
                .unwrap()
                .line
                .contains("LOOPER_THREW"),
            "{:?}",
            state.guest_launch.get(&1).map(|record| &record.line)
        );
    }

    #[test]
    fn old_instance_reader_records_are_ignored() {
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        state.lock().unwrap().process_instances.insert(1, 2);
        let line = "ACOSLAUNCH {\"outcome\":\"crash\",\"code\":\"LOOPER_THREW\",\"message\":\"boom\"}\n";
        drain_tee_lines(
            std::io::Cursor::new(line.as_bytes().to_vec()),
            4096,
            &PathBuf::new(),
            Arc::clone(&state),
            None,
            1,
            1,
        );
        assert!(state.lock().unwrap().guest_launch.get(&1).is_none());
        drain_tee_lines(
            std::io::Cursor::new(line.as_bytes().to_vec()),
            4096,
            &PathBuf::new(),
            Arc::clone(&state),
            None,
            1,
            2,
        );
        let state = state.lock().unwrap();
        assert_eq!(state.guest_launch.get(&1).unwrap().instance, 2);
    }

    #[test]
    fn primary_exit_reply_ignores_a_secondary_process_crash() {
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        {
            let mut state = state.lock().unwrap();
            state.process_instances.insert(1, 7);
            state.guest_launch.insert(
                1,
                GuestLaunchRecord {
                    instance: 7,
                    line: "ACOSLAUNCH {\"outcome\":\"crash\",\"code\":\"LOOPER_THREW\",\"message\":\"secondary\"}".to_string(),
                },
            );
            state
                .stdout_eof
                .store(true, std::sync::atomic::Ordering::Release);
        }
        let reply = guest_exit_reply(
            "session",
            "the guest ended".to_string(),
            &state,
            None,
            serde_json::json!({}),
        );
        assert_eq!(reply["code"], serde_json::json!("GUEST_EXITED"));
        assert!(reply["guest_crash"].is_null(), "{reply}");
        assert!(reply["guest_crash_detail"].is_null(), "{reply}");
    }

    /// MERGEFIX (mproc3): the served tree is the **foreground** process's
    /// sample.
    ///
    /// The launcher builds its probe state with `ProbeState::for_session(top)`,
    /// and that `Arc` is the one ATMS writes when the top-of-task moves. The
    /// merge of main into modules kept *two* declarations — the wired one and
    /// `ProbeState::default()` — and the second shadowed the first, so
    /// `top_process` was a private 0 that nothing ever wrote: every tree reply
    /// described the primary process however far the foreground had moved.
    /// `mproc3-two-process` then timed out on `wait_for id=="finish"`, because
    /// proc-b's window was never the served one.
    ///
    /// ATMS publishes through the same `Arc`; no other wiring step may be
    /// needed for the served sample to follow it.
    #[test]
    fn the_served_sample_is_the_foreground_processes() {
        let atms_top = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let state = Arc::new(std::sync::Mutex::new(ProbeState::for_session(Arc::clone(
            &atms_top,
        ))));
        let sample = |window: &str| {
            format!(
                "ACOSPROBE {{\"seq\":1,\"tree\":{{\"nodes\":[],\"window\":\"{window}\"}}}}\n"
            )
        };
        let a = sample("proca");
        let b = sample("procb");
        drain_stdout_lines(
            std::io::Cursor::new(a.into_bytes()),
            4096,
            Arc::clone(&state),
            None,
            0,
        );
        drain_stdout_lines(
            std::io::Cursor::new(b.into_bytes()),
            4096,
            Arc::clone(&state),
            None,
            1,
        );
        let served_window = |state: &Arc<std::sync::Mutex<ProbeState>>| {
            latest_probe(state).expect("a sample").tree["window"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(
            served_window(&state),
            "proca",
            "while the primary is the top, its sample is the served one"
        );
        // ATMS's `publish_top(1)`: one store into the `Arc` the session was
        // built with. Nothing else may be needed — this is the wiring the merge
        // lost.
        atms_top.store(1, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            served_window(&state),
            "procb",
            "a cross-process launch serves the new foreground process's tree"
        );
        assert_eq!(
            state.lock().unwrap().published_top(),
            1,
            "the session's top is ATMS's Arc, not a private copy"
        );
    }

    #[test]
    fn window_command_acks_read_the_recipient_processes_sample() {
        let atms_top = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let state = Arc::new(std::sync::Mutex::new(ProbeState::for_session(Arc::clone(
            &atms_top,
        ))));
        drain_stdout_lines(
            std::io::Cursor::new(
                "ACOSPROBE {\"seq\":1,\"window_cmd\":{\"done\":1,\"failed\":0},\"tree\":{\"nodes\":[],\"window\":\"primary\"}}\n"
                    .as_bytes()
                    .to_vec(),
            ),
            4096,
            Arc::clone(&state),
            None,
            0,
        );
        drain_stdout_lines(
            std::io::Cursor::new(
                "ACOSPROBE {\"seq\":5,\"window_cmd\":{\"done\":0,\"failed\":0},\"tree\":{\"nodes\":[],\"window\":\"secondary\"}}\n"
                    .as_bytes()
                    .to_vec(),
            ),
            4096,
            Arc::clone(&state),
            None,
            3,
        );
        atms_top.store(3, std::sync::atomic::Ordering::Relaxed);
        let foreground = latest_probe(&state).expect("foreground sample");
        assert_eq!(foreground.tree["window"], "secondary");
        assert_eq!(window_ack(&foreground, 1, 0), WindowAck::Pending);
        let ack = command_ack_probe(&state, 0).expect("primary sample");
        assert_eq!(ack.tree["window"], "primary");
        assert!(ack.seq < foreground.seq);
        assert_eq!(window_ack(&ack, 1, 0), WindowAck::Applied);
        assert!(command_ack_probe(&state, 7).is_none());
    }

    /// A WINDOW command acknowledged by the recipient (process 0) while another
    /// process is foreground and has not published since before the command:
    /// the reply must carry the recipient's post-apply tree, never the stale
    /// foreground one, and say which process it describes.
    #[test]
    fn window_reply_tree_is_post_apply_not_the_stale_foreground_sample() {
        let atms_top = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let state = Arc::new(std::sync::Mutex::new(ProbeState::for_session(Arc::clone(
            &atms_top,
        ))));
        let feed = |line: &str, tag: u32| {
            drain_stdout_lines(
                std::io::Cursor::new(line.as_bytes().to_vec()),
                4096,
                Arc::clone(&state),
                None,
                tag,
            );
        };
        // Pre-command: the recipient had not applied anything yet.
        feed(
            "ACOSPROBE {\"seq\":1,\"window_cmd\":{\"done\":0,\"failed\":0},\"tree\":{\"nodes\":[],\"window\":\"primary-before\"}}\n",
            0,
        );
        // The foreground process published before the command and stays silent.
        feed(
            "ACOSPROBE {\"seq\":2,\"tree\":{\"nodes\":[],\"window\":\"secondary-stale\"}}\n",
            3,
        );
        atms_top.store(3, std::sync::atomic::Ordering::Relaxed);
        // Not acknowledged yet: no reply sample.
        assert!(window_reply_sample(&state, 0, 1, 0).is_none());
        // The recipient acknowledges with a post-apply sample.
        feed(
            "ACOSPROBE {\"seq\":3,\"window_cmd\":{\"done\":1,\"failed\":0},\"tree\":{\"nodes\":[],\"window\":\"primary-after\"}}\n",
            0,
        );
        let stale = latest_probe(&state).expect("foreground sample");
        assert_eq!(stale.tree["window"], "secondary-stale", "the old selection");
        let sample = window_reply_sample(&state, 0, 1, 0).expect("post-apply sample");
        assert_eq!(sample.tree["window"], "primary-after");

        let mut reply = serde_json::json!({"ok": true, "cmd": "services"});
        let foreground = state.lock().unwrap().published_top();
        attach_window_reply_tree(&mut reply, sample, 0, foreground);
        assert_eq!(reply["tree"]["window"], "primary-after");
        assert_eq!(reply["tree_process"], 0);
        assert_eq!(reply["foreground_process"], 3);
        let seq = reply["probe_seq"].as_u64().expect("probe_seq");
        assert!(seq > stale.seq, "the bound sample postdates the stale one");
    }

    /// A failed acknowledgement never binds a reply, and when the recipient is
    /// the foreground process the reply names no foreground override.
    #[test]
    fn window_reply_sample_requires_an_applied_ack() {
        let state = Arc::new(std::sync::Mutex::new(ProbeState::for_session(Arc::new(
            std::sync::atomic::AtomicU32::new(0),
        ))));
        drain_stdout_lines(
            std::io::Cursor::new(
                "ACOSPROBE {\"seq\":1,\"window_cmd\":{\"done\":1,\"failed\":1},\"tree\":{\"nodes\":[]}}\n"
                    .as_bytes()
                    .to_vec(),
            ),
            4096,
            Arc::clone(&state),
            None,
            0,
        );
        assert!(window_reply_sample(&state, 0, 1, 0).is_none(), "failed ack");
        assert!(window_reply_sample(&state, 0, 2, 1).is_none(), "pending ack");
        let sample = window_reply_sample(&state, 0, 1, 1).expect("applied, nothing new failed");
        let mut reply = serde_json::json!({"ok": true});
        attach_window_reply_tree(&mut reply, sample, 0, 0);
        assert_eq!(reply["tree_process"], 0);
        assert!(reply.get("foreground_process").is_none());
    }

    /// Teeth for the W32 misinterpretation: a two-window sample is larger than
    /// the old 128 KiB line cap. It must still be parsed (and its `windows`
    /// carried into the tree), or the tree silently freezes at the last
    /// single-window sample exactly when a dialog opens.
    #[test]
    fn a_probe_line_above_the_old_128k_cap_is_parsed() {
        let pad = "a".repeat(200 * 1024);
        let line = format!(
            "ACOSPROBE {{\"seq\":7,\"windows\":[{{\"z\":0,\"window\":\"main\"}},{{\"z\":1,\"window\":\"w2#1\"}}],\"tree\":{{\"nodes\":[],\"window_count\":2,\"node_budget\":2000,\"truncated\":false,\"pad\":\"{pad}\"}}}}\n"
        );
        assert!(line.len() > 128 * 1024);
        let state = drain(&line);
        let sample = state.latest.expect("the large sample must be published");
        assert_eq!(sample.seq, 7);
        assert_eq!(sample.tree["window_count"], 2);
        assert_eq!(sample.tree["windows"][1]["window"], "w2#1");
        assert_eq!(state.bad_probe_lines, 0);
        assert_eq!(state.oversized_lines, 0);
    }

    /// CR1FIX #20: a probe line the guest emitted BEFORE it applied WINDOW can
    /// still be unread when the host writes the command; the drain publishes it
    /// with a host sequence above the pre-command one. Only the guest's own
    /// `window_cmd` counter may acknowledge the command.
    #[test]
    fn a_stale_probe_with_a_higher_seq_does_not_ack_a_window_command() {
        // The host read seq 4 before writing WINDOW (command 1)...
        let before = drain(
            "ACOSPROBE {\"seq\":4,\"window_cmd\":{\"done\":0,\"failed\":0},\"tree\":{\"nodes\":[]}}\n",
        );
        let before_seq = before.latest.expect("baseline sample").seq;
        // ...then the unread pre-command line (seq 5, done=0) is drained.
        let stale = drain(
            "ACOSPROBE {\"seq\":5,\"window_cmd\":{\"done\":0,\"failed\":0},\"tree\":{\"nodes\":[\"old\"]}}\n",
        )
        .latest
        .expect("stale sample");
        assert!(stale.seq > before_seq, "the old sequence rule would accept it");
        assert_eq!(window_ack(&stale, 1, 0), WindowAck::Pending);
        // A sample walked after the guest applied the command acknowledges it.
        let applied = drain(
            "ACOSPROBE {\"seq\":6,\"window_cmd\":{\"done\":1,\"failed\":0},\"tree\":{\"nodes\":[\"new\"]}}\n",
        )
        .latest
        .expect("applied sample");
        assert_eq!(window_ack(&applied, 1, 0), WindowAck::Applied);
        // A guest that predates the counter (no field) can never ack.
        let legacy = drain("ACOSPROBE {\"seq\":9,\"tree\":{\"nodes\":[]}}\n")
            .latest
            .expect("legacy sample");
        assert_eq!(window_ack(&legacy, 1, 0), WindowAck::Pending);
        // The guest's own failure is surfaced, not turned into a tree.
        let failed = drain(
            "ACOSPROBE {\"seq\":7,\"window_cmd\":{\"done\":2,\"failed\":1},\"tree\":{\"nodes\":[]}}\n",
        )
        .latest
        .expect("failed sample");
        assert_eq!(window_ack(&failed, 2, 0), WindowAck::Failed);
        assert_eq!(window_ack(&failed, 2, 1), WindowAck::Applied);
    }

    #[test]
    fn time_command_acks_read_counters_and_error() {
        let applied = drain(
            "ACOSPROBE {\"seq\":2,\"time_cmd\":{\"done\":1,\"failed\":0,\"error\":\"\"},\"tree\":{\"nodes\":[]}}\n",
        )
        .latest
        .expect("applied sample");
        assert_eq!(
            applied.time_cmd,
            Some(GuestCmdCounters {
                done: 1,
                failed: 0,
                error: String::new(),
            })
        );
        assert_eq!(cmd_ack(applied.time_cmd.as_ref(), 1, 0), CmdAck::Applied);
        assert_eq!(cmd_ack(applied.time_cmd.as_ref(), 2, 0), CmdAck::Pending);

        let stale = drain(
            "ACOSPROBE {\"seq\":3,\"time_cmd\":{\"done\":2,\"failed\":1,\"error\":\"bad tz\"},\"tree\":{\"nodes\":[]}}\n",
        )
        .latest
        .expect("failed sample");
        assert_eq!(
            cmd_ack(stale.time_cmd.as_ref(), 2, 0),
            CmdAck::Failed("bad tz".to_string())
        );
        assert_eq!(cmd_ack(stale.time_cmd.as_ref(), 2, 1), CmdAck::Applied);
        assert_eq!(cmd_ack(stale.time_cmd.as_ref(), 3, 1), CmdAck::Pending);

        let legacy = drain("ACOSPROBE {\"seq\":4,\"tree\":{\"nodes\":[]}}\n")
            .latest
            .expect("legacy sample");
        assert_eq!(legacy.time_cmd, None);
        assert_eq!(cmd_ack(legacy.time_cmd.as_ref(), 1, 0), CmdAck::Pending);

        let malformed = drain(
            "ACOSPROBE {\"seq\":5,\"time_cmd\":{\"done\":1},\"tree\":{\"nodes\":[]}}\n",
        )
        .latest
        .expect("malformed counters dropped");
        assert_eq!(malformed.time_cmd, None);
    }

    fn feed(state: &Arc<std::sync::Mutex<ProbeState>>, line: &str) {
        drain_stdout_lines(
            std::io::Cursor::new(line.as_bytes().to_vec()),
            4096,
            Arc::clone(state),
            None,
            0,
        );
    }

    /// The S3 false `ok`: a probe an animation published after the command was
    /// written is newer but carries no acknowledgement, so it must not complete
    /// the command. Only the counter of that same command does.
    #[test]
    fn an_unrelated_newer_probe_does_not_ack_a_locale_or_density_command() {
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        let mut sent = 0;
        let mut wrote = Vec::new();
        feed(&state, "ACOSPROBE {\"seq\":1,\"locale_cmd\":{\"done\":0,\"failed\":0,\"error\":\"\"},\"tree\":{\"nodes\":[]}}\n");
        let mut polls = 0;
        // Newer sample, no ack; density finished, locale did not.
        let refused = send_config_command(
            &mut wrote,
            "LOCALE fr-FR",
            &mut sent,
            &state,
            |sample| sample.locale_cmd.as_ref(),
            || {
                polls += 1;
                if polls == 1 {
                    feed(&state, "ACOSPROBE {\"seq\":2,\"locale_cmd\":{\"done\":0,\"failed\":0,\"error\":\"\"},\"density_cmd\":{\"done\":1,\"failed\":0,\"error\":\"\"},\"tree\":{\"nodes\":[]}}\n");
                }
                None
            },
            Duration::from_millis(60),
        )
        .expect_err("an unrelated probe is not an acknowledgement");
        assert_eq!(refused.0, "NO_FRESH_TREE");
        assert!(polls > 1, "the wait went on after the unrelated probe");
        assert_eq!(wrote, b"LOCALE fr-FR\n");

        // The first command fails late; the second one succeeds and is not
        // charged with that failure.
        let mut polls = 0;
        let sample = send_config_command(
            &mut wrote,
            "LOCALE de-DE",
            &mut sent,
            &state,
            |sample| sample.locale_cmd.as_ref(),
            || {
                polls += 1;
                match polls {
                    1 => feed(&state, "ACOSPROBE {\"seq\":3,\"locale_cmd\":{\"done\":1,\"failed\":1,\"error\":\"late\"},\"tree\":{\"nodes\":[]}}\n"),
                    2 => feed(&state, "ACOSPROBE {\"seq\":4,\"locale_cmd\":{\"done\":2,\"failed\":1,\"error\":\"\"},\"tree\":{\"nodes\":[\"after\"]}}\n"),
                    _ => {}
                }
                None
            },
            Duration::from_secs(5),
        )
        .expect("the second command is acknowledged");
        assert_eq!(sample.tree["nodes"][0], "after");
        assert_eq!(sent, 2);
    }

    /// R7: `set_theme` succeeds only on its own `theme_cmd` acknowledgement; an
    /// unrelated probe or a guest failure refuses and restores the WMS uiMode.
    #[test]
    fn a_theme_command_needs_its_own_acknowledgement() {
        let theme = |state: &Arc<std::sync::Mutex<ProbeState>>, wait: Duration| {
            let wms = std::sync::Mutex::new(acos_services::wms::WmsState::default());
            wms.lock().unwrap().wm.set_ui_mode(0x11);
            let outcome = with_wms_rollback(
                &wms,
                |wms| {
                    let previous = wms.wm.ui_mode;
                    wms.wm.set_ui_mode(0x21);
                    previous
                },
                |wms, previous| wms.wm.set_ui_mode(previous),
                || {
                    send_config_command(
                        &mut Vec::new(),
                        "THEME dark",
                        &mut 0,
                        state,
                        |sample| sample.theme_cmd.as_ref(),
                        || None,
                        wait,
                    )
                },
            );
            let ui_mode = wms.lock().unwrap().wm.ui_mode;
            (outcome.map(|sample| sample.seq).map_err(|(code, _)| code), ui_mode)
        };
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        feed(&state, "ACOSPROBE {\"seq\":2,\"locale_cmd\":{\"done\":1,\"failed\":0,\"error\":\"\"},\"theme_cmd\":{\"done\":0,\"failed\":0,\"error\":\"\"},\"tree\":{\"nodes\":[]}}\n");
        assert_eq!(
            theme(&state, Duration::from_millis(60)),
            (Err("NO_FRESH_TREE"), 0x11)
        );
        feed(&state, "ACOSPROBE {\"seq\":3,\"theme_cmd\":{\"done\":1,\"failed\":1,\"error\":\"boom\"},\"tree\":{\"nodes\":[]}}\n");
        assert_eq!(
            theme(&state, Duration::from_secs(30)),
            (Err("GUEST_CONFIG_FAILED"), 0x11)
        );
        assert_eq!(
            config_refusal("set_theme", "GUEST_CONFIG_FAILED", "boom"),
            serde_json::json!({
                "ok": false, "cmd": "set_theme", "code": "GUEST_CONFIG_FAILED", "error": "boom",
                "rollback": {"session_controller": "restored", "guest": "unknown"},
            }),
            "a refusal never claims that the guest was restored"
        );
        feed(&state, "ACOSPROBE {\"seq\":4,\"theme_cmd\":{\"done\":1,\"failed\":0,\"error\":\"\"},\"tree\":{\"nodes\":[]}}\n");
        assert_eq!(theme(&state, Duration::from_secs(30)), (Ok(4), 0x21));
    }

    /// A guest-side failure is reported at once (not after the frame wait) and
    /// puts the previous locale and density back in the WMS.
    #[test]
    fn a_guest_config_failure_refuses_at_once_and_rolls_the_wms_back() {
        let wms = std::sync::Mutex::new(acos_services::wms::WmsState::default());
        wms.lock().unwrap().set_locale(Some("en-US".to_string()));
        let (display, density) = {
            let state = wms.lock().unwrap();
            (state.wm.display, state.facts.density_dpi)
        };
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        feed(&state, "ACOSPROBE {\"seq\":1,\"locale_cmd\":{\"done\":1,\"failed\":1,\"error\":\"IllegalStateException: no ActivityThread\"},\"density_cmd\":{\"done\":1,\"failed\":1,\"error\":\"boom\"},\"tree\":{\"nodes\":[]}}\n");
        let started = Instant::now();

        let (code, error) = with_wms_rollback(
            &wms,
            |wms| {
                let previous = wms.locale().map(str::to_string);
                wms.set_locale(Some("fr-FR".to_string()));
                previous
            },
            |wms, previous| wms.set_locale(previous),
            || {
                assert_eq!(wms.lock().unwrap().locale(), Some("fr-FR"));
                send_config_command(
                    &mut Vec::new(),
                    "LOCALE fr-FR",
                    &mut 0,
                    &state,
                    |sample| sample.locale_cmd.as_ref(),
                    || None,
                    Duration::from_secs(30),
                )
            },
        )
        .expect_err("the guest failed");
        assert_eq!(code, "GUEST_CONFIG_FAILED");
        assert!(error.contains("no ActivityThread"), "{error}");
        assert_eq!(wms.lock().unwrap().locale(), Some("en-US"));

        let (code, _) = with_wms_rollback(
            &wms,
            |wms| {
                let previous = (wms.wm.display, wms.facts.density_dpi);
                wms.set_density(density as u32 + 100);
                previous
            },
            |wms, (display, density_dpi)| {
                wms.wm.display = display;
                wms.facts.density_dpi = density_dpi;
            },
            || {
                assert_ne!(wms.lock().unwrap().facts.density_dpi, density);
                send_config_command(
                    &mut Vec::new(),
                    "DENSITY 520",
                    &mut 0,
                    &state,
                    |sample| sample.density_cmd.as_ref(),
                    || None,
                    Duration::from_secs(30),
                )
            },
        )
        .expect_err("the guest failed");
        assert_eq!(code, "GUEST_CONFIG_FAILED");
        assert_eq!(wms.lock().unwrap().wm.display, display);
        assert_eq!(wms.lock().unwrap().facts.density_dpi, density);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A guest probe throw must reach the host with its payload, never be
    /// swallowed (W32's only visible symptom was a frozen `seq`).
    #[test]
    fn a_thrown_probe_surfaces_acosprobe_error() {
        let line = "ACOSPROBE-ERROR {\"seq\":12,\"phase\":\"window\",\"window\":\"w2#1\",\"error\":\"java.lang.NullPointerException: boom\",\"stack\":[\"at x.y\"]}\n";
        let state = drain(line);
        assert_eq!(state.probe_errors, 1);
        let error = state.probe_error.expect("the error must be retained");
        assert_eq!(error["phase"], "window");
        assert_eq!(error["window"], "w2#1");
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("NullPointerException"),
            "the exception text must survive"
        );
    }

    /// Invalid JSON (the real W27/W32 two-root separator bug) is counted and
    /// named, not silently dropped.
    #[test]
    fn an_invalid_probe_line_is_counted() {
        let state = drain("ACOSPROBE {\"seq\":1,\"tree\":{\"nodes\":[]}}{\"seq\":2}\n");
        assert!(state.latest.is_none());
        assert_eq!(state.bad_probe_lines, 1);
    }

    fn sample(seq: u64, generation: u64) -> ProbeSample {
        ProbeSample {
            seq,
            tree: serde_json::json!({"nodes": []}),
            at_ms: 1_000,
            generation,
            session: None,
            process_tag: None,
            process_generation: None,
            draw_ms: 0,
            draw_seq: 0,
            settled: false,
            pending: Vec::new(),
            infinite_animators: Vec::new(),
            active_view_animations: Vec::new(),
            changing_regions: Vec::new(),
            window_gone: false,
            animations_on: None,
            window_cmd: None,
            time_cmd: None,
            locale_cmd: None,
            density_cmd: None,
            theme_cmd: None,
            rotation: None,
            rotation_cmd: None,
        }
    }

    /// PERF4: the fast settle binds the sample's *own* draw only when the
    /// guest/C1 counters prove that draw's buffer is in C1; every other shape
    /// keeps the shipped "a store observed after the sample" rule, so this can
    /// only ever move the bind earlier for a sample whose frame is already
    /// there — never bind a sample from before the action.
    #[test]
    fn a_fast_commit_binds_its_own_draw_only_with_proof() {
        let mut commit = sample(7, 3); // generation (C1 stores) = 3
        commit.draw_seq = 2; // the guest's draw counter
        commit.draw_ms = 1_000; // same clock as the host's store stamps
        let mut baseline = sample(3, 1);
        baseline.draw_seq = 1;
        // Every draw stored, the store arrived after this draw, and the draw is
        // newer than the pre-publish one: bind at once.
        assert!(sample_own_draw_is_stored(&commit, Some(&baseline), 1_004));

        // Stores behind draws: the sample's own buffer may not be in C1 yet.
        let mut behind = commit.clone();
        behind.generation = 1;
        assert!(!sample_own_draw_is_stored(&behind, Some(&baseline), 1_004));

        // The newest store predates this draw: a pre-draw buffer.
        assert!(!sample_own_draw_is_stored(&commit, Some(&baseline), 999));

        // The tree was taken at the pre-publish draw.
        let mut same_draw = commit.clone();
        same_draw.draw_seq = 1;
        assert!(!sample_own_draw_is_stored(&same_draw, Some(&baseline), 1_004));

        // No draw counter on the sample (a non-event sample): never a shortcut.
        let mut no_draw = commit.clone();
        no_draw.draw_seq = 0;
        assert!(!sample_own_draw_is_stored(&no_draw, Some(&baseline), 1_004));

        // No pre-publish sample (a first observation): the draw must still be
        // real and stored.
        assert!(sample_own_draw_is_stored(&commit, None, 1_004));
        assert!(!sample_own_draw_is_stored(&no_draw, None, 1_004));
    }

    /// PERF4: the settle wait is woken by a change signal, and a signal that
    /// arrived before the wait is not lost (the tick is compared, not cleared) —
    /// the two properties the loops depend on now that they no longer sleep.
    #[test]
    fn the_change_wake_is_event_driven_and_loses_no_edge() {
        let wake = std::sync::Arc::new(ProbeWake::default());
        let mut seen = 0u64;

        // No event: the wait spends its whole (short) budget.
        let started = Instant::now();
        wake.wait(&mut seen, Duration::from_millis(5));
        assert!(started.elapsed() >= Duration::from_millis(4));

        // An event that landed *before* the wait returns at once.
        wake.notify();
        let started = Instant::now();
        wake.wait(&mut seen, Duration::from_millis(50));
        assert!(
            started.elapsed() < Duration::from_millis(20),
            "a pending signal must not wait for the timeout: {:?}",
            started.elapsed()
        );

        // An event that lands *while* waiting returns promptly, from another
        // thread (the two producers are the guest-line reader and the peer loop).
        let started = Instant::now();
        let producer = {
            let wake = std::sync::Arc::clone(&wake);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(10));
                wake.notify();
            })
        };
        wake.wait(&mut seen, Duration::from_millis(500));
        producer.join().expect("producer");
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "a notify during the wait must end it: {:?}",
            started.elapsed()
        );
    }

    /// ROT8b: `state_changed` is computed from the pre-action tree, never
    /// hard-coded.
    #[test]
    fn window_gone_state_changed_is_computed() {
        let full = serde_json::json!({"nodes": [{"id": "x"}]});
        let empty = serde_json::json!({"nodes": []});
        assert!(window_gone_state_changed(Some(&full), false));
        assert!(!window_gone_state_changed(Some(&empty), true));
        assert!(window_gone_state_changed(None, false));
        assert!(!window_gone_state_changed(None, true), "already empty before the action");
    }

    /// ROT8: a probe line carrying `settle.window_gone` parses into the sample,
    /// and only a settled sample with an EMPTY window forest binds a step as
    /// `window-gone`. A stale-looking `window_gone` over a non-empty tree, or an
    /// unsettled one, never does.
    #[test]
    fn window_gone_sample_is_parsed_and_binds_only_with_state_proof() {
        let line = "ACOSPROBE {\"seq\":9,\"windows\":[],\"tree\":{\"nodes\":[],\"window_count\":0,\"node_budget\":2000,\"truncated\":false},\"settle\":{\"settled\":true,\"pending\":[],\"draw_ms\":5,\"draw_seq\":3,\"window_gone\":true,\"task_finished\":true}}\n";
        let state = drain(line);
        let sample = state.latest.expect("window-gone sample published");
        assert!(sample.window_gone && sample.settled);
        assert!(window_gone_shape(&sample));
        let mut not_empty = sample.clone();
        not_empty.tree = serde_json::json!({"nodes": [{"id": "x"}]});
        assert!(!window_gone_shape(&not_empty), "a window forest that is not empty is not gone");
        let mut unsettled = sample.clone();
        unsettled.settled = false;
        assert!(!window_gone_shape(&unsettled));
        let mut plain = sample;
        plain.window_gone = false;
        assert!(!window_gone_shape(&plain), "an ordinary settled empty tree is not a finished task");
        // The step evidence names the proof.
        let timing = SettleTiming {
            mode: SettleMode::Strict,
            first_change_ms: None,
            frame_ms: None,
            state_changed: Some(true),
            bound: "window-gone",
            rule: Some("event"),
            reason: None,
            pixels_changed: Some(false),
            task_finished: true,
            window_reshown: None,
        };
        let json = timing.to_json(true, 5);
        assert_eq!(json["bound"], "window-gone");
        assert_eq!(json["task_finished"], true);
        assert_eq!(json["pixels_changed"], false);
    }

    /// P3b's invalidation rule: a fast tree may only use a probe parsed at a C1
    /// generation at least as new as the store current at request entry, and
    /// with a sequence past the caller's floor. A probe from before a frame
    /// store or an input settle is never served as current.
    #[test]
    fn fast_tree_rejects_a_probe_from_before_the_entry_generation() {
        // Store advanced to 9 after this sample was parsed at 8.
        assert!(!probe_usable_for_fast_tree(&sample(4, 8), 9, 0));
        // Same generation: the sample is current for that store.
        assert!(probe_usable_for_fast_tree(&sample(4, 9), 9, 0));
        // A newer store than the sample is fine as long as the sample was
        // already at/after the entry generation (stores during the walk do not
        // invalidate a fast observation).
        assert!(probe_usable_for_fast_tree(&sample(5, 9), 9, 0));
        // The guest sequence floor is honoured independently.
        assert!(!probe_usable_for_fast_tree(&sample(5, 9), 9, 5));
        assert!(probe_usable_for_fast_tree(&sample(6, 9), 9, 5));
        // No frame has ever landed: generation 0 is usable when none is needed.
        assert!(probe_usable_for_fast_tree(&sample(1, 0), 0, 0));
    }

    /// Oversized input is drained whole and counted, so a following sample is
    /// still parsed.
    #[test]
    fn an_oversized_line_is_drained_and_counted() {
        let mut cursor = std::io::Cursor::new(b"0123456789ABCDEF\nnext\n".to_vec());
        assert!(read_capped_line(&mut cursor, 8).unwrap().is_none());
        let next = read_capped_line(&mut cursor, 8).unwrap().unwrap();
        assert_eq!(next, b"next\n");
    }

    /// SETTLE5: a settle that times out on `probe-floor` must carry the demand
    /// probe's own health, not just "the newest sample is old". The parser turns
    /// the guest's `probe-stalled` mark and a refused (not-newer) sample into
    /// the exact counters the timeout reports, so the next occurrence names the
    /// side that stalled.
    #[test]
    fn a_starved_probe_and_a_stale_sample_are_counted_for_the_timeout_evidence() {
        let state = drain(concat!(
            "ACOSPROBE {\"seq\":5,\"tree\":{\"nodes\":[]}}\n",
            "ACOSLAUNCH MARK probe-stalled pending_ms=1234 wake=received\n",
            "ACOSPROBE {\"seq\":4,\"tree\":{\"nodes\":[]}}\n",
            "ACOSPROBE {\"seq\":6,\"tree\":{\"nodes\":[]}}\n",
        ));
        assert_eq!(state.latest.as_ref().map(|s| s.seq), Some(6));
        assert_eq!(state.stall_pending_ms, Some(1234));
        // Only seq 4 was refused; 6 advanced the sample.
        assert_eq!(state.stale_samples, 1);

        let health = probe_health_json(&Arc::new(std::sync::Mutex::new(state)));
        assert_eq!(health["stale_samples"], serde_json::json!(1));
        assert_eq!(health["guest_stall_pending_ms"], serde_json::json!(1234));
        assert!(health["newest_sample_age_ms"].as_u64().is_some());
        assert_eq!(health["wake_failures"], serde_json::json!(0));
    }

    /// SETTLE5: a wake the channel refuses is counted, never silently dropped.
    /// Before this, `request_guest_probe` discarded the write error, so a dead
    /// reader degraded the session to the 5 s fallback with no evidence at all
    /// (every strict settle then timed out as a bare `probe-floor`).
    #[test]
    fn a_refused_probe_wake_is_counted_and_a_written_one_is_counted_separately() {
        let dir = std::env::temp_dir().join(format!("acos-settle5-wake-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join("wake-probe");
        std::fs::write(&path, b"").expect("scratch file");

        // A read-only handle is the shape of a channel that cannot accept a
        // wake (a dead reader): the write fails and must be counted.
        let read_only = std::fs::File::open(&path).expect("open read-only");
        let mut dead = Some(GuestProbeChannel::fifo(read_only));
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        assert!(!request_guest_probe(&mut dead, &state));
        {
            let state = state.lock().unwrap();
            assert_eq!(state.wake_failures, 1, "a refused wake is counted");
            assert_eq!(state.wakes_sent, 0);
        }

        // A writable handle is the real channel: the wake is delivered and the
        // sent counter moves.
        let writable = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open writable");
        let mut live = Some(GuestProbeChannel::fifo(writable));
        assert!(request_guest_probe(&mut live, &state));
        {
            let state = state.lock().unwrap();
            assert_eq!(state.wakes_sent, 1);
            assert_eq!(state.wake_failures, 1);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// SETTLE5: when the demand channel's control thread ends, no wake can ever
    /// arrive again. The guest must then poll at a strict-settle useful cadence
    /// instead of the 5 s idle fallback — otherwise every later settle times out
    /// on a healthy, idle screen. The sample is still a real probe sample under
    /// the same settle rule, so this can only remove false timeouts, never
    /// produce a pass.
    #[test]
    fn a_dead_demand_channel_switches_the_guest_fallback_to_a_fast_poll() {
        let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
        assert!(
            src.contains("sProbeControlDead = true;"),
            "the control thread must record that the demand channel ended"
        );
        assert!(
            src.matches("Math.min(fallbackMs, deadChannelMs)").count() >= 2,
            "both the emit decision and the wait must use the fast dead-channel fallback"
        );
        assert!(
            src.contains("probe-control-exit reason="),
            "an ended control thread must be named"
        );
        assert!(
            src.contains("probe-stalled"),
            "a starved probe must be named with its pending age"
        );
    }
