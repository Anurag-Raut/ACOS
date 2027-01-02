    use super::*;
    use raydo_services::ams::IntentFacts;
    use raydo_services::intents::{CaptureOrigin, IntentState, ACTION_OPEN_DOCUMENT};

    fn ask(state: &mut IntentState, process_tag: u32, requester: u64) -> u64 {
        let pick = IntentFacts {
            action: Some(ACTION_OPEN_DOCUMENT.into()),
            ..IntentFacts::default()
        };
        let origin = CaptureOrigin {
            process_tag,
            requester,
        };
        state
            .capture_from(origin, &pick, 0, 7, true, 0)
            .expect("captured")
            .seq
    }

    #[test]
    fn an_answer_goes_only_to_the_process_that_asked() {
        let primary = Path::new("/session/out/launch");
        let secondary = secondary_staging(Path::new("/session/secondary/tag-1"));
        let running = |tag: u32| (tag == 1).then(|| secondary.clone());
        let mut state = IntentState::new();
        let from_primary = ask(&mut state, 0, 10);
        let from_secondary = ask(&mut state, 1, 20);

        let route = |state: &IntentState, seq| result_destination(state, seq, primary, running);
        assert_eq!(route(&state, Some(from_primary)).unwrap(), primary);
        assert_eq!(route(&state, Some(from_secondary)).unwrap(), secondary);
        // No selector means the newest capture, and its process.
        assert_eq!(route(&state, None).unwrap(), secondary);
        // An unknown selector is left for scripting to refuse.
        assert_eq!(route(&state, Some(99)).unwrap(), primary);

        let (code, _) = result_destination(&state, Some(from_secondary), primary, |_| None)
            .expect_err("no running process: never the primary's tree");
        assert_eq!(code, "PICKER_REQUESTER_GONE");

        // Another activity reusing the request code leaves the earlier capture
        // answerable.
        let newer = ask(&mut state, 1, 21);
        assert_eq!(route(&state, Some(from_secondary)).unwrap(), secondary);
        assert_eq!(route(&state, Some(newer)).unwrap(), secondary);

        // A respawned process under the same tag is a different instance.
        state.orphan_process(1);
        let (code, _) = route(&state, Some(newer)).expect_err("instance replaced");
        assert_eq!(code, "PICKER_REQUESTER_GONE");
        assert_eq!(route(&state, Some(from_primary)).unwrap(), primary);
    }

    struct ScratchCleanup(PathBuf);
    impl Drop for ScratchCleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn staging_scratch(label: &str) -> (PathBuf, ScratchCleanup) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.cache")
            .join(format!("art-picker-test-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("mkdir scratch");
        (root.clone(), ScratchCleanup(root))
    }

    #[test]
    fn deliver_scripted_result_rejects_symlinks_and_fifos_and_writes_regular_files() {
        let (root, _cleanup) = staging_scratch("deliver-safe");
        let picker = Mutex::default();

        // 1. Symlink at activity-result.json must be refused without touching target.
        let staging1 = root.join("case1/out/launch");
        std::fs::create_dir_all(&staging1).unwrap();
        let victim = root.join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        std::os::unix::fs::symlink(&victim, staging1.join("activity-result.json")).unwrap();
        let mut state = IntentState::new();
        let seq = ask(&mut state, 0, 1);
        let scripted = state
            .script_result_with_flags(Some(seq), None, None, None, None, 0, Default::default())
            .unwrap();
        let (_, delivered, _, err) = deliver_scripted_result(&mut state, scripted.clone(), &staging1, &picker).expect("no refusal");
        assert!(!delivered);
        assert!(err.is_some(), "symlink result path must fail");
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");

        // 2. Symlink at `launch` staging directory itself must be refused.
        let outside = root.join("outside_dir");
        std::fs::create_dir_all(&outside).unwrap();
        let out2 = root.join("case2/out");
        std::fs::create_dir_all(&out2).unwrap();
        let staging2 = out2.join("launch");
        std::os::unix::fs::symlink(&outside, &staging2).unwrap();
        let (_, delivered, _, err) = deliver_scripted_result(&mut state, scripted.clone(), &staging2, &picker).expect("no refusal");
        assert!(!delivered);
        assert!(err.is_some(), "symlink staging dir must fail");
        assert!(!outside.join("activity-result.json").exists());

        // 3. FIFO (no reader) at activity-result.json must fail promptly without blocking.
        let staging3 = root.join("case3/out/launch");
        std::fs::create_dir_all(&staging3).unwrap();
        let fifo = staging3.join("activity-result.json");
        let c_fifo = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        let (_, delivered, _, err) = deliver_scripted_result(&mut state, scripted.clone(), &staging3, &picker).expect("no refusal");
        assert!(started.elapsed() < Duration::from_secs(1), "FIFO blocked");
        assert!(!delivered);
        assert!(err.is_some(), "FIFO result path must fail");

        // 4. Regular file delivery + ack succeeds cleanly.
        let staging4 = root.join("case4/out/launch");
        std::fs::create_dir_all(&staging4).unwrap();
        let ack_dir = staging4.clone();
        let attempt = scripted.attempt;
        let ack_thread = std::thread::spawn(move || {
            let result_file = ack_dir.join("activity-result.json");
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if result_file.is_file() {
                    std::fs::write(
                        ack_dir.join("activity-result.ack"),
                        format!("{{\"capture_seq\":{seq},\"attempt\":{attempt}}}"),
                    )
                    .unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let (res, delivered, _, err) =
            deliver_scripted_result(&mut state, scripted, &staging4, &picker).expect("no refusal");
        ack_thread.join().unwrap();
        assert!(err.is_none(), "unexpected write error: {err:?}");
        assert!(delivered, "regular file delivery should succeed: {res}");
        assert!(!staging4.join("activity-result.json").exists());
    }

    fn answer(state: &mut IntentState, seq: u64, data: &str) -> u64 {
        state
            .script_result_with_flags(
                Some(seq),
                None,
                Some(data.into()),
                None,
                None,
                0,
                Default::default(),
            )
            .unwrap()
            .attempt
    }

    #[test]
    fn an_acknowledged_answer_is_never_replaced() {
        let (root, _cleanup) = staging_scratch("answered");
        let picker = Mutex::default();
        let staging = root.join("out/launch");
        std::fs::create_dir_all(&staging).unwrap();
        let none = |_: u32| None::<PathBuf>;
        let mut state = IntentState::new();
        let seq = ask(&mut state, 0, 1);

        // An unacknowledged attempt can be repeated.
        let earlier = answer(&mut state, seq, "content://zeroth");
        let attempt = answer(&mut state, seq, "content://first");
        let ack_for = |seq: u64, attempt: u64| {
            format!("{{\"capture_seq\":{seq},\"attempt\":{attempt}}}")
        };
        record_late_ack(&mut state, Some(seq), &staging, &picker, none);
        assert!(result_destination(&state, Some(seq), &staging, none).is_ok());

        // An acknowledgement for another capture changes nothing.
        let ack = staging.join("activity-result.ack");
        std::fs::write(&ack, ack_for(seq + 1, attempt)).unwrap();
        record_late_ack(&mut state, Some(seq), &staging, &picker, none);
        assert!(state.undelivered_result(seq).is_some());

        // Nor does one for the answer this one replaced.
        std::fs::write(&ack, ack_for(seq, earlier)).unwrap();
        record_late_ack(&mut state, Some(seq), &staging, &picker, none);
        assert!(state.undelivered_result(seq).is_some());

        // One that arrived after the delivery wait is recorded first.
        std::fs::write(&ack, ack_for(seq, attempt)).unwrap();
        record_late_ack(&mut state, None, &staging, &picker, none);
        assert!(state.undelivered_result(seq).is_none());
        for selector in [Some(seq), None] {
            let (code, _) = result_destination(&state, selector, &staging, none)
                .expect_err("already acknowledged");
            assert_eq!(code, "PICKER_ALREADY_ANSWERED");
        }
        let record = state.by_seq(seq).and_then(|c| c.scripted_result.as_ref());
        assert_eq!(
            record.and_then(|r| r.data.as_deref()),
            Some("content://first")
        );
    }

    /// Plays the guest: once the answer is written, acknowledge it with `ack`.
    fn ack_when_written(staging: &Path, ack: String) -> std::thread::JoinHandle<()> {
        let staging = staging.to_path_buf();
        std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if staging.join("activity-result.json").is_file() {
                    std::fs::write(staging.join("activity-result.ack"), ack).unwrap();
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })
    }

    #[test]
    fn a_replacement_for_a_delivered_answer_is_reported_as_already_answered() {
        let (root, _cleanup) = staging_scratch("already-delivered");
        let picker = Mutex::default();
        let staging = root.join("out/launch");
        std::fs::create_dir_all(&staging).unwrap();
        let none = |_: u32| None::<PathBuf>;
        let already = |seq: u64, attempt: u64, delivered: u64| {
            format!(
                "{{\"capture_seq\":{seq},\"attempt\":{attempt},\
                 \"outcome\":\"already-delivered\",\"delivered_attempt\":{delivered}}}"
            )
        };
        let record = |state: &IntentState, seq| {
            let result = state.by_seq(seq).and_then(|c| c.scripted_result.as_ref())?;
            Some((result.data.clone()?, result.delivered_utc_ms.is_some()))
        };
        let mut state = IntentState::new();

        // The guest answers within the wait: the reply is a refusal and the
        // record is the answer the app received, not the replacement.
        let seq = ask(&mut state, 0, 1);
        let first = answer(&mut state, seq, "content://first");
        answer(&mut state, seq, "content://second");
        let data = Some("content://third".to_string());
        let third = state
            .script_result(Some(seq), None, data, None, None, Default::default())
            .unwrap();
        let guest = ack_when_written(&staging, already(seq, third.attempt, first));
        let (code, _) = deliver_scripted_result(&mut state, third, &staging, &picker)
            .expect_err("never delivered");
        guest.join().unwrap();
        assert_eq!(code, "PICKER_ALREADY_ANSWERED");
        assert_eq!(
            record(&state, seq),
            Some(("content://first".to_string(), true))
        );
        assert!(!staging.join("activity-result.json").exists());
        assert!(result_destination(&state, Some(seq), &staging, none).is_err());

        // The same answer arriving after the wait is recorded the same way.
        let seq = ask(&mut state, 0, 1);
        let first = answer(&mut state, seq, "content://early");
        let second = answer(&mut state, seq, "content://late");
        std::fs::write(
            staging.join("activity-result.ack"),
            already(seq, second, first),
        )
        .unwrap();
        record_late_ack(&mut state, Some(seq), &staging, &picker, none);
        assert_eq!(
            record(&state, seq),
            Some(("content://early".to_string(), true))
        );
        let (code, _) = result_destination(&state, Some(seq), &staging, none)
            .expect_err("already received");
        assert_eq!(code, "PICKER_ALREADY_ANSWERED");

        // A received answer that is no longer kept leaves no claim that the
        // replacement is the capture's answer.
        let seq = ask(&mut state, 0, 1);
        let attempt = answer(&mut state, seq, "content://replacement");
        std::fs::write(staging.join("activity-result.ack"), already(seq, attempt, 0)).unwrap();
        record_late_ack(&mut state, Some(seq), &staging, &picker, none);
        assert_eq!(record(&state, seq), None);
        // The capture stays answered without that payload, so a further answer
        // is refused before anything is registered or published.
        for selector in [Some(seq), None] {
            let (code, _) = result_destination(&state, selector, &staging, none)
                .expect_err("answered, payload not kept");
            assert_eq!(code, "PICKER_ALREADY_ANSWERED");
        }

        // An outcome the host does not know acknowledges nothing.
        let seq = ask(&mut state, 0, 1);
        let attempt = answer(&mut state, seq, "content://unknown");
        std::fs::write(
            staging.join("activity-result.ack"),
            format!("{{\"capture_seq\":{seq},\"attempt\":{attempt},\"outcome\":\"other\"}}"),
        )
        .unwrap();
        record_late_ack(&mut state, Some(seq), &staging, &picker, none);
        assert!(state.undelivered_result(seq).is_some());
    }

    #[test]
    fn a_late_ack_drops_the_refused_replacements_and_keeps_the_received_file() {
        let (root, _cleanup) = staging_scratch("late-refused");
        let staging = root.join("out/launch");
        // Where `raydo view` stages uploads.
        let uploads = root.join("picker");
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::create_dir_all(&uploads).unwrap();
        let none = |_: u32| None::<PathBuf>;
        let picker = Mutex::<raydo_services::picker_provider::PickerRegistry>::default();
        let mut state = IntentState::new();
        let seq = ask(&mut state, 0, 1);
        // One `pick_file` of a staged upload whose ack did not arrive in time.
        let pick = |state: &mut IntentState, name: &str| {
            let path = uploads.join(name);
            std::fs::write(&path, name).unwrap();
            let mut registry = picker.lock().unwrap();
            let entry = registry.register_file(&path, None, None, false).unwrap();
            assert!(registry.mark_staged(entry.id));
            let attempt = answer(state, seq, &entry.uri);
            state.bind_picker_entry(seq, attempt, entry.id);
            (attempt, entry.uri, path)
        };
        let (first, uri_a, file_a) = pick(&mut state, "pick-a");
        let (_, uri_b, file_b) = pick(&mut state, "pick-b");
        let (third, uri_c, file_c) = pick(&mut state, "pick-c");

        std::fs::write(
            staging.join("activity-result.ack"),
            format!(
                "{{\"capture_seq\":{seq},\"attempt\":{third},\
                 \"outcome\":\"already-delivered\",\"delivered_attempt\":{first}}}"
            ),
        )
        .unwrap();
        record_late_ack(&mut state, Some(seq), &staging, &picker, none);

        let registry = picker.lock().unwrap();
        assert!(registry.resolve_uri(&uri_a).is_ok() && file_a.exists());
        for (uri, file) in [(uri_b, file_b), (uri_c, file_c)] {
            assert!(registry.resolve_uri(&uri).is_err(), "{uri} still registered");
            assert!(!file.exists(), "{file:?} still staged");
        }
        let record = state.by_seq(seq).and_then(|c| c.scripted_result.as_ref());
        assert_eq!(record.and_then(|r| r.data.clone()), Some(uri_a));
    }

    #[test]
    fn the_guest_retries_a_transient_refusal_and_echoes_the_answer_attempt() {
        let guest = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
        assert!(
            guest.contains("if (!isTransientRefusal(outcome.refusal)) {"),
            "a transient refusal must not consume the answer"
        );
        assert!(
            guest.contains(
                "return \"pending-start-timeout\".equals(refusal) || \"interrupted\".equals(refusal);"
            ),
            "only refusals a later poll can resolve are transient"
        );
        assert!(
            guest.contains("long attempt = o.optLong(\"attempt\", 0);")
                && guest.contains(r#"+ ",\"attempt\":" + attempt;"#),
            "the acknowledgement must name the answer it confirms"
        );
    }

    #[test]
    fn a_file_answer_goes_only_to_a_picker_capture() {
        let mut state = IntentState::new();
        let share = IntentFacts {
            action: Some("android.intent.action.SEND".into()),
            mime_type: Some("text/plain".into()),
            ..IntentFacts::default()
        };
        let share_seq = state
            .capture(&share, 0, 7, true, 0)
            .expect("captured")
            .seq;
        assert!(state.picker_target(None).is_err(), "no fallback to a share");
        let refusal = state.picker_target(Some(share_seq)).expect_err("a share");
        assert!(refusal.contains("android.intent.action.SEND"), "{refusal}");
        assert!(state.picker_target(Some(99)).is_err());

        let pick = ask(&mut state, 0, 1);
        state.capture(&share, 0, 7, true, 0).expect("captured");
        assert_eq!(state.picker_target(None).map(|c| c.seq), Ok(pick));
        assert_eq!(state.picker_target(Some(pick)).map(|c| c.seq), Ok(pick));
    }

    #[test]
    fn respawn_cleanup_never_follows_a_staging_symlink() {
        let (root, _cleanup) = staging_scratch("respawn");
        let outside = root.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(root.join("run/out")).unwrap();
        let names = ["activity-result.json", "activity-result.ack"];
        for name in names {
            std::fs::write(outside.join(name), b"keep").unwrap();
        }
        let staging = root.join("run/out/launch");
        std::os::unix::fs::symlink(&outside, &staging).unwrap();
        assert!(remove_stale_results(&staging).is_err());
        for name in names {
            assert!(outside.join(name).exists(), "{name} removed through a link");
        }

        // A real directory is cleaned, and a linked entry loses only the link.
        std::fs::remove_file(&staging).unwrap();
        std::fs::create_dir(&staging).unwrap();
        std::os::unix::fs::symlink(outside.join(names[0]), staging.join(names[0])).unwrap();
        std::fs::write(staging.join(names[1]), b"stale").unwrap();
        remove_stale_results(&staging).expect("clean");
        for name in names {
            assert!(staging.join(name).symlink_metadata().is_err(), "{name} left");
        }
        assert!(outside.join(names[0]).exists());
    }

    #[test]
    fn open_url_flags_are_never_silently_dropped() {
        use serde_json::json;
        assert_eq!(open_url_flags(None), Ok(0));
        assert_eq!(open_url_flags(Some(&json!(null))), Ok(0));
        assert_eq!(open_url_flags(Some(&json!(0x2000_0000))), Ok(0x2000_0000));
        for bad in [json!("0x10000000"), json!(1.5), json!(0x1_0000_0000_i64), json!([])] {
            assert!(open_url_flags(Some(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn picker_capture_seq_rejects_invalid_non_null_values() {
        use serde_json::json;
        assert_eq!(parse_capture_seq(None), Ok(None));
        assert_eq!(parse_capture_seq(Some(&json!(null))), Ok(None));
        assert_eq!(parse_capture_seq(Some(&json!(41))), Ok(Some(41)));
        for bad in [json!("41"), json!(-1), json!(41.5), json!(true), json!({})] {
            assert!(parse_capture_seq(Some(&bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn pick_file_host_path_preserves_trailing_whitespace() {
        use serde_json::json;
        let (root, _cleanup) = staging_scratch("trailing-space");
        let regular = root.join("scan.jpg");
        let trailing = root.join("scan.jpg ");
        std::fs::write(&regular, b"trimmed").unwrap();
        std::fs::write(&trailing, b"untrimmed").unwrap();

        assert_eq!(pick_file_host_path(&json!({})), None);
        assert_eq!(pick_file_host_path(&json!({"path": ""})), None);
        assert_eq!(pick_file_host_path(&json!({"path": "   \t\n "})), None);

        let trailing_str = trailing.to_str().unwrap();
        let trailing_args = json!({"path": trailing_str});
        let selected = pick_file_host_path(&trailing_args).expect("selected");
        assert_eq!(selected, trailing_str);

        let mut picker = raydo_services::picker_provider::PickerRegistry::default();
        let entry = picker
            .register_file(Path::new(selected), None, None, false)
            .expect("register trailing-space file");
        assert_eq!(entry.host_path, std::fs::canonicalize(&trailing).unwrap());
        assert_eq!(std::fs::read(&entry.host_path).unwrap(), b"untrimmed");
    }
