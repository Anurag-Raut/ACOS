    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn stored_zip_single_file(name: &str, data: &[u8]) -> Vec<u8> {
        let crc = crc32(data);
        let len = data.len() as u32;
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;
        let mut out = Vec::new();

        // Local file header (30 bytes + filename).
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression = stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        let cd_offset = out.len() as u32;
        // Central directory header (46 bytes + filename).
        out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression = stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        out.extend_from_slice(name_bytes);
        let cd_size = (out.len() as u32) - cd_offset;

        // End of central directory (22 bytes).
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        out.extend_from_slice(&1u16.to_le_bytes()); // entries on disk
        out.extend_from_slice(&1u16.to_le_bytes()); // total entries
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    fn minimal_axml_manifest(package: &str) -> Vec<u8> {
        let strings = ["manifest", "package", package];
        let mut pool_data = Vec::new();
        let mut offsets = Vec::with_capacity(strings.len());
        for s in &strings {
            offsets.push(pool_data.len() as u32);
            let bytes = s.as_bytes();
            assert!(bytes.len() < 128);
            pool_data.push(bytes.len() as u8); // utf16 len
            pool_data.push(bytes.len() as u8); // utf8 len
            pool_data.extend_from_slice(bytes);
            pool_data.push(0);
        }
        while pool_data.len() % 4 != 0 {
            pool_data.push(0);
        }

        let pool_header_size = 28u16;
        let strings_start = u32::from(pool_header_size) + (strings.len() as u32) * 4;
        let pool_chunk_size = strings_start + pool_data.len() as u32;
        let mut pool = Vec::new();
        pool.extend_from_slice(&0x0001u16.to_le_bytes()); // RES_STRING_POOL_TYPE
        pool.extend_from_slice(&pool_header_size.to_le_bytes());
        pool.extend_from_slice(&pool_chunk_size.to_le_bytes());
        pool.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // styleCount
        pool.extend_from_slice(&0x0100u32.to_le_bytes()); // UTF8_FLAG
        pool.extend_from_slice(&strings_start.to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes()); // stylesStart
        for off in offsets {
            pool.extend_from_slice(&off.to_le_bytes());
        }
        pool.extend_from_slice(&pool_data);

        // Start element <manifest package="...">
        let mut start_el = Vec::new();
        start_el.extend_from_slice(&0x0102u16.to_le_bytes()); // RES_XML_START_ELEMENT_TYPE
        start_el.extend_from_slice(&16u16.to_le_bytes()); // header_size
        start_el.extend_from_slice(&(16u32 + 20 + 20).to_le_bytes()); // chunk_size
        start_el.extend_from_slice(&1u32.to_le_bytes()); // line
        start_el.extend_from_slice(&u32::MAX.to_le_bytes()); // comment
        start_el.extend_from_slice(&u32::MAX.to_le_bytes()); // ns
        start_el.extend_from_slice(&0u32.to_le_bytes()); // name = "manifest"
        start_el.extend_from_slice(&20u16.to_le_bytes()); // attribute_start
        start_el.extend_from_slice(&20u16.to_le_bytes()); // attribute_size
        start_el.extend_from_slice(&1u16.to_le_bytes()); // attribute_count
        start_el.extend_from_slice(&0u16.to_le_bytes()); // id_index
        start_el.extend_from_slice(&0u16.to_le_bytes()); // class_index
        start_el.extend_from_slice(&0u16.to_le_bytes()); // style_index
        // Attr 0: package = <package>
        start_el.extend_from_slice(&u32::MAX.to_le_bytes()); // ns
        start_el.extend_from_slice(&1u32.to_le_bytes()); // name = "package"
        start_el.extend_from_slice(&2u32.to_le_bytes()); // raw_value = package
        start_el.extend_from_slice(&8u16.to_le_bytes()); // value size
        start_el.push(0); // res0
        start_el.push(0x03); // TYPE_STRING
        start_el.extend_from_slice(&2u32.to_le_bytes()); // data = string idx 2

        // End element </manifest>
        let mut end_el = Vec::new();
        end_el.extend_from_slice(&0x0103u16.to_le_bytes()); // RES_XML_END_ELEMENT_TYPE
        end_el.extend_from_slice(&16u16.to_le_bytes()); // header_size
        end_el.extend_from_slice(&24u32.to_le_bytes()); // chunk_size
        end_el.extend_from_slice(&1u32.to_le_bytes()); // line
        end_el.extend_from_slice(&u32::MAX.to_le_bytes()); // comment
        end_el.extend_from_slice(&u32::MAX.to_le_bytes()); // ns
        end_el.extend_from_slice(&0u32.to_le_bytes()); // name = "manifest"

        let total_size = 8u32 + pool.len() as u32 + start_el.len() as u32 + end_el.len() as u32;
        let mut doc = Vec::with_capacity(total_size as usize);
        doc.extend_from_slice(&0x0003u16.to_le_bytes()); // RES_XML_TYPE
        doc.extend_from_slice(&8u16.to_le_bytes());
        doc.extend_from_slice(&total_size.to_le_bytes());
        doc.extend_from_slice(&pool);
        doc.extend_from_slice(&start_el);
        doc.extend_from_slice(&end_el);
        doc
    }

    fn write_synthetic_settings_apk(dir: &Path) -> PathBuf {
        let apk_path = dir.join("settings.apk");
        let manifest = minimal_axml_manifest(raydo_services::modules::settings::SETTINGS_PACKAGE);
        let zip_bytes = stored_zip_single_file("AndroidManifest.xml", &manifest);
        std::fs::write(&apk_path, zip_bytes).expect("write synthetic settings.apk");
        apk_path
    }

    #[test]
    fn service_control_unstarted_timeout_is_removed_from_requests() {
        let control = ServiceControl::default();
        let reply = control.submit(serde_json::json!({"op": "list"}), Duration::from_millis(5));
        assert!(reply.is_none(), "timed-out submit must return None");
        assert!(
            control.take().is_none(),
            "unstarted timed-out request must be removed from requests"
        );
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "raydo-art-{}-{}-{name}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn service_control_started_timeout_returns_false_and_does_not_leak_reply() {
        let control = Arc::new(ServiceControl::default());
        let peer_control = Arc::clone(&control);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (allow_reply_tx, allow_reply_rx) = std::sync::mpsc::channel();

        let peer = std::thread::spawn(move || {
            ready_tx.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            let (id, _) = loop {
                if let Some(item) = peer_control.take() {
                    break item;
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            };
            started_tx.send(id).unwrap();
            if allow_reply_rx.recv_timeout(Duration::from_secs(2)).is_err() {
                return None;
            }
            Some(peer_control.reply(
                id,
                ServiceControlReply {
                    reply: serde_json::json!({"ok": true}),
                    guest_commands: Vec::new(),
                    job_wait: None,
                    alarm_completion: None,
                },
            ))
        });

        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("peer thread must become ready");
        let result = control.submit(serde_json::json!({"op": "list"}), Duration::from_millis(50));
        assert!(result.is_none(), "submit must time out while peer is blocked");
        let _id = started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("peer must take the request before the test deadline");
        allow_reply_tx.send(()).unwrap();
        let accepted = peer
            .join()
            .unwrap()
            .expect("peer must take the request and attempt reply");
        assert!(
            !accepted,
            "late reply after caller timeout must return false"
        );
        assert!(
            control
                .replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty(),
            "late reply must not leak an entry into ServiceControl::replies"
        );
    }

    #[test]
    fn service_control_reply_before_timeout_is_returned() {
        let control = Arc::new(ServiceControl::default());
        let peer_control = Arc::clone(&control);

        let peer = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            let (id, req) = loop {
                if let Some(item) = peer_control.take() {
                    break item;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(1));
            };
            peer_control.reply(
                id,
                ServiceControlReply {
                    reply: serde_json::json!({"ok": true, "echo": req}),
                    guest_commands: Vec::new(),
                    job_wait: None,
                    alarm_completion: None,
                },
            )
        });

        let result = control
            .submit(serde_json::json!({"op": "status"}), Duration::from_secs(2))
            .expect("in-time reply must reach submit()");
        assert_eq!(result.reply.get("ok").and_then(|v| v.as_bool()), Some(true));
        let accepted = peer.join().unwrap();
        assert!(accepted, "in-time reply must return true");
        assert!(
            control
                .replies
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty(),
            "completed submit must not leave an entry in replies"
        );
    }

    fn pms_has_package(host: &mut raydo_services::ServiceHost, package: &str) -> bool {
        let obj = host
            .ensure("android.content.pm.IPackageManager")
            .expect("package service registered");
        let pms = obj
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::pms::PmsService>())
            .expect("PmsService");
        let state = pms.shared_state();
        let guard = state.lock().unwrap();
        guard.lookup(Some(package)).is_some()
    }

    fn atms_has_package(host: &mut raydo_services::ServiceHost, package: &str) -> bool {
        let obj = host
            .ensure("android.app.IActivityTaskManager")
            .expect("atms registered");
        let atms = obj
            .as_any_mut()
            .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
            .expect("AtmsService");
        let state = atms.shared_state();
        let guard = state.lock().unwrap();
        guard.ams.manifests.package(package).is_some()
    }

    #[test]
    fn timed_out_hot_attach_rolls_back_and_allows_retry() {
        use raydo_services::module::SessionModules;
        use raydo_services::modules::settings::{MODULE_ID, SETTINGS_PACKAGE};

        let dir = scratch_dir("hot-attach-rollback-retry");
        let apk_path = write_synthetic_settings_apk(&dir);

        let mut session = SessionModules::new();
        session.attach(&[]).expect("attach core");
        let (host, mut modules) = session.into_parts();
        let mut peer = Peer::with_host(host, None);

        let request = serde_json::json!({
            "op": "attach",
            "id": MODULE_ID,
            "profile": "real",
            "_hot_extra_apk": {
                "staged": apk_path.to_string_lossy(),
                "guest_path": "/data/app/settings.apk",
                "guest_lib_dir": "/data/app-lib-extra/com.android.settings/x86_64",
                "package": SETTINGS_PACKAGE,
            },
        });

        // Simulate the peer completing the hot-attach after ServiceControl::submit timed out.
        let control = ServiceControl::default();
        assert!(
            control
                .submit(request.clone(), Duration::from_millis(1))
                .is_none(),
            "submit must time out first"
        );
        // Suppose the peer already took the request right before timeout: execute
        // service_request and attempt to publish the late reply.
        let reply = service_request(&mut peer, &mut modules, &request);
        assert_eq!(reply.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert!(
            modules.attached().iter().any(|(id, _)| *id == MODULE_ID),
            "system.settings must be attached before rollback"
        );
        assert!(
            pms_has_package(peer.host_mut(), SETTINGS_PACKAGE),
            "com.android.settings must be installed in PMS before rollback"
        );
        assert!(
            atms_has_package(peer.host_mut(), SETTINGS_PACKAGE),
            "com.android.settings must be seeded in ATMS before rollback"
        );

        let published = control.reply(
            1,
            ServiceControlReply {
                reply: reply.clone(),
                guest_commands: Vec::new(),
                job_wait: None,
                alarm_completion: None,
            },
        );
        assert!(!published, "late reply after timeout must return false");

        // Verify non-matching cases are no-ops.
        assert!(!rollback_timed_out_hot_attach(
            &mut peer,
            &mut modules,
            &serde_json::json!({"op": "detach", "id": MODULE_ID}),
            &reply,
        ));
        assert!(!rollback_timed_out_hot_attach(
            &mut peer,
            &mut modules,
            &request,
            &serde_json::json!({"ok": false}),
        ));

        // Roll back the timed-out hot-attach.
        assert!(rollback_timed_out_hot_attach(
            &mut peer,
            &mut modules,
            &request,
            &reply,
        ));
        assert!(
            !modules.attached().iter().any(|(id, _)| *id == MODULE_ID),
            "system.settings must be detached after rollback"
        );
        assert!(
            !pms_has_package(peer.host_mut(), SETTINGS_PACKAGE),
            "com.android.settings must be removed from PMS after rollback"
        );
        assert!(
            !atms_has_package(peer.host_mut(), SETTINGS_PACKAGE),
            "com.android.settings must be removed from ATMS after rollback"
        );

        // Retrying the hot-attach must now succeed cleanly.
        let retry_reply = service_request(&mut peer, &mut modules, &request);
        assert_eq!(
            retry_reply.get("ok").and_then(|v| v.as_bool()),
            Some(true),
            "retried attach must succeed: {retry_reply}"
        );
        assert!(modules.attached().iter().any(|(id, _)| *id == MODULE_ID));
        assert!(pms_has_package(peer.host_mut(), SETTINGS_PACKAGE));
        assert!(atms_has_package(peer.host_mut(), SETTINGS_PACKAGE));

        // Also verify fallback package name when `_hot_extra_apk.package` is omitted.
        let request_no_pkg = serde_json::json!({
            "op": "attach",
            "id": MODULE_ID,
            "profile": "real",
            "_hot_extra_apk": {
                "staged": apk_path.to_string_lossy(),
            },
        });
        assert!(rollback_timed_out_hot_attach(
            &mut peer,
            &mut modules,
            &request_no_pkg,
            &retry_reply,
        ));
        assert!(!modules.attached().iter().any(|(id, _)| *id == MODULE_ID));
        assert!(!pms_has_package(peer.host_mut(), SETTINGS_PACKAGE));
        assert!(!atms_has_package(peer.host_mut(), SETTINGS_PACKAGE));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// METRO5: `rn_reload` is a host-originated `<package>.RELOAD_APP_ACTION`
    /// broadcast; its answer is the receiver count, and zero is reported as
    /// zero (the launcher side turns it into `UNSUPPORTED_RN`), never inflated.
    #[test]
    fn rn_reload_broadcasts_the_reload_action_and_counts_receivers() {
        use raydo_services::module::SessionModules;
        let mut session = SessionModules::new();
        session.attach(&[]).expect("attach core");
        let (host, mut modules) = session.into_parts();
        let mut peer = Peer::with_host(host, None);
        let package = "dev.acos.fixtures.rnhello";
        let request = serde_json::json!({"op": "rn_reload", "package": package});

        let reply = service_request(&mut peer, &mut modules, &request);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["receivers"], 0, "no RN dev support registered yet");
        assert_eq!(reply["action"], format!("{package}.RELOAD_APP_ACTION"));

        {
            let obj = peer
                .host_mut()
                .ensure("android.app.IActivityManager")
                .expect("activity manager");
            let atms = obj
                .as_any_mut()
                .and_then(|any| any.downcast_mut::<raydo_services::atms::AtmsService>())
                .expect("AtmsService");
            // what `DevSupportManagerBase.reenableDevSupport` registers
            atms.register_receiver(
                77,
                package,
                vec![format!("{package}.RELOAD_APP_ACTION")],
                Vec::new(),
                0x2,
            );
        }
        let reply = service_request(&mut peer, &mut modules, &request);
        assert_eq!(reply["ok"], true, "{reply}");
        assert_eq!(reply["receivers"], 1, "{reply}");

        let bad = service_request(&mut peer, &mut modules, &serde_json::json!({"op": "rn_reload"}));
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["code"], "BAD_REQUEST");
    }

    #[test]
    fn timed_out_detach_recovers_via_reattach_or_repeated_detach() {
        use raydo_services::module::SessionModules;
        use raydo_services::modules::settings::{MODULE_ID, SETTINGS_PACKAGE};

        let dir = scratch_dir("hot-detach-recovery");
        let apk_path = write_synthetic_settings_apk(&dir);

        let mut session = SessionModules::new();
        session.attach(&[]).expect("attach core");
        let (host, mut modules) = session.into_parts();
        let mut peer = Peer::with_host(host, None);

        // Initial hot-attach installs com.android.settings on the peer.
        let attach_req = serde_json::json!({
            "op": "attach",
            "id": MODULE_ID,
            "profile": "real",
            "_hot_extra_apk": {
                "staged": apk_path.to_string_lossy(),
                "guest_path": "/data/app/settings.apk",
                "guest_lib_dir": "/data/app-lib-extra/com.android.settings/x86_64",
                "package": SETTINGS_PACKAGE,
            },
        });
        let attach_reply = service_request(&mut peer, &mut modules, &attach_req);
        assert_eq!(attach_reply.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert!(pms_has_package(peer.host_mut(), SETTINGS_PACKAGE));
        assert!(atms_has_package(peer.host_mut(), SETTINGS_PACKAGE));

        // Peer runs detach (simulating a detach whose reply timed out on the
        // launcher, leaving SecondaryPool thinking the package is still there).
        let detach_req = serde_json::json!({ "op": "detach", "id": MODULE_ID });
        let detach_reply = service_request(&mut peer, &mut modules, &detach_req);
        assert_eq!(detach_reply.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert!(!pms_has_package(peer.host_mut(), SETTINGS_PACKAGE));
        assert!(!atms_has_package(peer.host_mut(), SETTINGS_PACKAGE));

        // Recovery path 1: a repeated detach succeeds cleanly so the launcher
        // can confirm and drop its SecondaryPool spec.
        let repeat_detach = service_request(&mut peer, &mut modules, &detach_req);
        assert_eq!(repeat_detach.get("ok").and_then(|v| v.as_bool()), Some(true));

        // Recovery path 2: a fresh attach with `reinstall_if_missing: true`
        // (sent when SecondaryPool still has the spec) reinstalls PMS + ATMS
        // and returns the fresh `_hot_extra_uid`.
        let reinstall_req = serde_json::json!({
            "op": "attach",
            "id": MODULE_ID,
            "profile": "real",
            "_hot_extra_apk": {
                "staged": apk_path.to_string_lossy(),
                "guest_path": "/data/app/settings.apk",
                "guest_lib_dir": "/data/app-lib-extra/com.android.settings/x86_64",
                "package": SETTINGS_PACKAGE,
                "reinstall_if_missing": true,
            },
        });
        let reinstall_reply = service_request(&mut peer, &mut modules, &reinstall_req);
        assert_eq!(
            reinstall_reply.get("ok").and_then(|v| v.as_bool()),
            Some(true),
            "reinstall_if_missing attach must succeed: {reinstall_reply}"
        );
        assert!(
            reinstall_reply.get("_hot_extra_uid").and_then(|v| v.as_i64()).is_some(),
            "reinstalled package must return fresh _hot_extra_uid"
        );
        assert!(pms_has_package(peer.host_mut(), SETTINGS_PACKAGE));
        assert!(atms_has_package(peer.host_mut(), SETTINGS_PACKAGE));

        // Normal re-attach with `reinstall_if_missing: true` while already
        // installed is a clean no-op without `_hot_extra_uid`, and a timeout on
        // it must not roll back the pre-existing package.
        let noop_reply = service_request(&mut peer, &mut modules, &reinstall_req);
        assert_eq!(noop_reply.get("ok").and_then(|v| v.as_bool()), Some(true));
        assert!(noop_reply.get("_hot_extra_uid").is_none());
        assert!(!rollback_timed_out_hot_attach(
            &mut peer,
            &mut modules,
            &reinstall_req,
            &noop_reply,
        ));
        assert!(pms_has_package(peer.host_mut(), SETTINGS_PACKAGE));
        assert!(atms_has_package(peer.host_mut(), SETTINGS_PACKAGE));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn synthetic_settings_apk_opens_and_parses() {
        let dir = scratch_dir("synthetic-settings-apk");
        let apk_path = write_synthetic_settings_apk(&dir);
        let pkg = crate::app::apk_package(&apk_path).expect("parse synthetic settings.apk");
        assert_eq!(pkg, raydo_services::modules::settings::SETTINGS_PACKAGE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_spec_of_sorts_descending_by_init_order_preserving_ties() {
        let mut state = raydo_services::pms::PmsState::new();
        let pkg = state.app().package_name.clone();
        let proc_name = state.app().process_name.clone();
        let mk = |name: &str, authority: &str, init_order: i32| raydo_services::pms::ProviderInfo {
            attribution_tags: Default::default(),
            name: name.to_string(),
            package_name: pkg.clone(),
            process_name: proc_name.clone(),
            authority: authority.to_string(),
            read_permission: String::new(),
            write_permission: String::new(),
            exported: false,
            grant_uri_permissions: false,
            init_order,
            meta_data: Vec::new(),
        };
        state.packages[state.primary].providers = vec![
            mk("com.example.DefaultFirst", "com.example.default1", 0),
            mk("com.example.Crashlytics", "com.example.crashlytics", 99),
            mk("com.example.DefaultSecond", "com.example.default2", 0),
            mk("com.example.FirebaseInit", "com.example.firebase", 100),
            mk("com.example.CrashlyticsTie", "com.example.crashlytics2", 99),
            mk("com.example.LateProvider", "com.example.late", -10),
        ];
        let spec = provider_spec_of(&state, &proc_name);
        let names_and_orders: Vec<(&str, &str)> = spec
            .lines()
            .map(|entry| {
                let f: Vec<&str> = entry.split('|').collect();
                (f[0], f[6])
            })
            .collect();
        assert_eq!(
            names_and_orders,
            vec![
                ("com.example.FirebaseInit", "100"),
                ("com.example.Crashlytics", "99"),
                ("com.example.CrashlyticsTie", "99"),
                ("com.example.DefaultFirst", "0"),
                ("com.example.DefaultSecond", "0"),
                ("com.example.LateProvider", "-10"),
            ]
        );
    }

    #[test]
    fn provider_spec_of_escapes_metadata_values_and_preserves_init_order() {
        use raydo_services::pms::{MetaDataEntry, MetaDataValue};

        fn meta_unescape(text: &str) -> String {
            // Mirrors `LaunchMain.metaUnescape`.
            let mut out = String::with_capacity(text.len());
            let mut chars = text.chars();
            while let Some(c) = chars.next() {
                if c != '\\' {
                    out.push(c);
                    continue;
                }
                match chars.next() {
                    Some('p') => out.push('|'),
                    Some('s') => out.push(';'),
                    Some('e') => out.push('='),
                    Some('n') => out.push('\n'),
                    Some(other) => out.push(other),
                    None => out.push('\\'),
                }
            }
            out
        }

        let mut state = raydo_services::pms::PmsState::new();
        let pkg = state.app().package_name.clone();
        let proc_name = state.app().process_name.clone();
        let spec_proc = proc_name.clone();
        let raw_val = "a|b;c=d\\e\nf";
        state.packages[state.primary].providers = vec![raydo_services::pms::ProviderInfo {
            attribution_tags: Default::default(),
            name: "com.example.MetaProvider".to_string(),
            package_name: pkg,
            process_name: proc_name,
            authority: "com.example.meta".to_string(),
            read_permission: String::new(),
            write_permission: String::new(),
            exported: false,
            grant_uri_permissions: false,
            init_order: 500,
            meta_data: vec![
                MetaDataEntry {
                    name: "k|1;2=3".to_string(),
                    value: MetaDataValue::String(raw_val.to_string()),
                },
                MetaDataEntry {
                    name: "flag".to_string(),
                    value: MetaDataValue::Boolean(true),
                },
            ],
        }];

        let spec = provider_spec_of(&state, &spec_proc);
        assert_eq!(
            spec.lines().count(),
            1,
            "newlines in metadata value must be escaped: {spec:?}"
        );
        let fields: Vec<&str> = spec.split('|').collect();
        assert_eq!(
            fields.len(),
            7,
            "pipes in metadata value must not split provider fields: {fields:?}"
        );
        assert_eq!(fields[0], "com.example.MetaProvider");
        assert_eq!(fields[6], "500");
        assert!(spec.ends_with("|500"));

        let entries: Vec<&str> = fields[5].split(';').collect();
        assert_eq!(
            entries.len(),
            2,
            "semicolons in metadata value must not split entries: {entries:?}"
        );
        let (k0, v0) = entries[0].split_once('=').expect("key=type+value");
        assert_eq!(meta_unescape(k0), "k|1;2=3");
        assert_eq!(v0.as_bytes()[0] as char, 's');
        assert_eq!(meta_unescape(&v0[1..]), raw_val);
        assert_eq!(entries[1], "flag=b1");
    }

    fn parse_lines(lines: &str) -> ProbeState {
        let state = Arc::new(std::sync::Mutex::new(ProbeState::default()));
        drain_stdout_lines(
            std::io::Cursor::new(lines.as_bytes().to_vec()),
            128 * 1024,
            Arc::clone(&state),
            None,
            0,
        );
        Arc::try_unwrap(state)
            .ok()
            .expect("unique Arc")
            .into_inner()
            .unwrap()
    }

    /// Compile the real `LaunchMain` with `driver` (class `dev.acos.art.<class>`)
    /// and run it on the host JVM. The driver gets two file paths and writes the
    /// captured protocol stdout / stderr there. `None` (said on stderr) when the
    /// Android SDK is not installed.
    fn run_launch_main_driver(
        class: &str,
        driver_source: &str,
    ) -> Option<(std::process::Output, String, String)> {
        let sdk = android_sdk().ok();
        let android_jar = sdk.map(|sdk| sdk.join("platforms/android-34/android.jar"));
        let Some(android_jar) = raydo_test_support::require_some(
            android_jar.filter(|jar| jar.is_file()),
            class,
            "no Android SDK platform 34 on this host (install platforms/android-34/android.jar or set ANDROID_SDK_ROOT)",
        ) else {
            return None;
        };
        let javac = PathBuf::from(std::env::var("JAVAC").unwrap_or_else(|_| "javac".into()));
        let java = PathBuf::from(std::env::var("JAVA").unwrap_or_else(|_| "java".into()));
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let tmp_path = std::env::temp_dir().join(format!("raydo-{class}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp_path);
        fs::create_dir_all(&tmp_path).expect("create tempdir");
        let _guard = TempDirGuard(tmp_path.clone());

        let classes = tmp_path.join("classes");
        fs::create_dir_all(&classes).expect("create classes dir");
        let driver = tmp_path.join(format!("{class}.java"));
        fs::write(&driver, driver_source).expect("write driver");

        let src_dir = crate::app::guest_source_dir();
        let compile = Command::new(&javac)
            .args(crate::jvm::dump_args())
            .arg("-source")
            .arg("11")
            .arg("-target")
            .arg("11")
            .arg("-encoding")
            .arg("UTF-8")
            .arg("-Xlint:-options")
            .arg("-cp")
            .arg(&android_jar)
            .arg("-d")
            .arg(&classes)
            .arg(src_dir.join("dev/acos/art/LaunchMain.java"))
            .arg(src_dir.join("dev/acos/art/SoftwareKeyStore.java"))
            .arg(src_dir.join("dev/acos/art/RenderNat.java"))
            .arg(src_dir.join("dev/acos/art/ViewChildren.java"))
            .arg(src_dir.join("dev/acos/art/HotReload.java"))
            .arg(src_dir.join("dev/acos/art/Nat.java"))
            .arg(&driver)
            .output()
            .expect("run javac");
        assert!(
            compile.status.success(),
            "javac failed:\n{}{}",
            String::from_utf8_lossy(&compile.stdout),
            String::from_utf8_lossy(&compile.stderr)
        );

        let out_file = tmp_path.join("stdout.txt");
        let err_file = tmp_path.join("stderr.txt");
        let cp = format!("{}:{}", classes.display(), android_jar.display());
        let run = Command::new(&java)
            .arg(format!(
                "-XX:ErrorFile={}/hs_err_pid%p.log",
                tmp_path.display()
            ))
            .arg(format!(
                "-XX:ReplayDataFile={}/replay_pid%p.log",
                tmp_path.display()
            ))
            .arg("-cp")
            .arg(&cp)
            .arg(format!("dev.acos.art.{class}"))
            .arg(&out_file)
            .arg(&err_file)
            .output()
            .expect("run java");

        let stdout = fs::read_to_string(&out_file).expect("read captured stdout");
        let stderr = fs::read_to_string(&err_file).expect("read captured stderr");
        Some((run, stdout, stderr))
    }

    #[test]
    fn launch_main_preserves_protocol_line_boundaries_after_partial_stdout() {
        let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
        for required in [
            "private static boolean sOrigOutAtLineStart = true;",
            "private static boolean sOrigErrAtLineStart = true;",
            "static void writeRawOrigLocked(",
            "writeRawOrigLocked(ps, bytes, true);",
            "writeRawOrigLocked(sOrigOut, bytes, true);",
            "writeRawOrigLocked(sOrigErr, bytes, true);",
            "writeRawOrigLocked(orig, bytes, ensureLineStart);",
        ] {
            assert!(
                src.contains(required),
                "LaunchMain.java must preserve line-boundary tracking (`{required}`)"
            );
        }

        // Without a leading newline, a flushed partial line before RAYDOPROBE hides the record.
        let merged = parse_lines("helloACOSPROBE {\"seq\":1,\"tree\":{\"nodes\":[]}}\n");
        assert!(
            merged.latest.is_none(),
            "sanity check: host parser requires RAYDOPROBE to start at column 0"
        );
        let separated = parse_lines("hello\nACOSPROBE {\"seq\":1,\"tree\":{\"nodes\":[]}}\n");
        assert_eq!(
            separated.latest.as_ref().map(|s| s.seq),
            Some(1),
            "host parser must capture RAYDOPROBE once separated onto its own line"
        );

        // When the Android SDK + JDK are available, compile and run the real LaunchMain
        // stream framing on the host JVM to verify partial-line behavior end to end.
        let Some((run, stdout, stderr)) = run_launch_main_driver(
            "LineBoundaryDriver",
            r#"package dev.acos.art;
import java.io.ByteArrayOutputStream;
import java.io.FileOutputStream;
import java.io.PrintStream;
public final class LineBoundaryDriver {
    public static void main(String[] args) throws Exception {
        ByteArrayOutputStream capOut = new ByteArrayOutputStream();
        ByteArrayOutputStream capErr = new ByteArrayOutputStream();
        System.setOut(new PrintStream(capOut, true, "UTF-8"));
        System.setErr(new PrintStream(capErr, true, "UTF-8"));

        LaunchMain.installRuntimeDiagnostics();

        // 1. Flushed partial app stdout followed by direct protocol write.
        System.out.print("hello");
        System.out.flush();
        LaunchMain.origLine(
                LaunchMain.sOrigOut,
                "RAYDOPROBE {\"seq\":1,\"tree\":{\"nodes\":[]}}");

        // 2. Normal partial app stdout followed by continuation must stay unbroken.
        System.out.print("foo");
        System.out.flush();
        System.out.println(" bar");

        // 3. Flushed partial app stdout followed by redirected Raydo protocol line.
        System.out.print("partial");
        System.out.flush();
        System.out.println("RAYDOLAUNCH MARK ok");

        // 4. Flushed partial app stderr followed by origLineBoth (stdout already at line start).
        System.err.print("err-part");
        System.err.flush();
        LaunchMain.origLineBoth("RAYDOSTUCK {}");

        try (FileOutputStream fo = new FileOutputStream(args[0]);
             FileOutputStream fe = new FileOutputStream(args[1])) {
            fo.write(capOut.toByteArray());
            fe.write(capErr.toByteArray());
        }
    }
}
"#,
        ) else {
            return;
        };
        assert!(
            run.status.success(),
            "LineBoundaryDriver failed:\n{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );

        assert_eq!(
            stdout,
            "hello\nACOSPROBE {\"seq\":1,\"tree\":{\"nodes\":[]}}\nfoo bar\npartial\nACOSLAUNCH MARK ok\nACOSSTUCK {}\n"
        );
        assert_eq!(stderr, "err-part\nACOSSTUCK {}\n");

        let parsed = parse_lines(&stdout);
        assert_eq!(
            parsed.latest.as_ref().map(|s| s.seq),
            Some(1),
            "host parser must parse RAYDOPROBE emitted after flushed partial stdout"
        );
        assert!(
            parsed.marks.iter().any(|m| m == "RAYDOLAUNCH MARK ok"),
            "host parser must also capture redirected RAYDOLAUNCH MARK after partial stdout: {:?}",
            parsed.marks
        );
    }

    #[test]
    fn launch_main_fatal_trace_survives_an_unknown_host_cause() {
        // The image's `Log` stack formatter returns "" when any link of the cause
        // chain is an UnknownHostException, so no fatal path may go through it.
        let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
        assert!(
            !src.contains("Log.getStackTraceString("),
            "LaunchMain.java fatal paths must use the unfiltered `stackTraceText`"
        );

        let Some((run, stdout, stderr)) = run_launch_main_driver(
            "UnknownHostTraceDriver",
            r#"package dev.acos.art;
import java.io.FileOutputStream;
import java.io.PrintStream;
public final class UnknownHostTraceDriver {
    public static void main(String[] args) throws Exception {
        System.setOut(new PrintStream(new FileOutputStream(args[0]), true, "UTF-8"));
        System.setErr(new PrintStream(new FileOutputStream(args[1]), true, "UTF-8"));
        LaunchMain.installRuntimeDiagnostics();

        // The fallback never throws and is never empty.
        Throwable hostile = new RuntimeException() {
            @Override
            public void printStackTrace(java.io.PrintWriter w) {
                throw new IllegalStateException("no trace");
            }
            @Override
            public String toString() {
                throw new IllegalStateException("no string");
            }
        };
        LaunchMain.origWrite(LaunchMain.sOrigErr, "null=" + LaunchMain.stackTraceText(null));
        LaunchMain.origWrite(
                LaunchMain.sOrigErr,
                "hostile=" + (LaunchMain.stackTraceText(hostile).length() > 1) + "\n");

        // The real default handler; it ends the process with status 1.
        Thread.getDefaultUncaughtExceptionHandler().uncaughtException(
                Thread.currentThread(),
                new IllegalStateException(
                        "sync failed",
                        new RuntimeException(
                                "fetch failed",
                                new java.net.UnknownHostException("api.invalid"))));
    }
}
"#,
        ) else {
            return;
        };
        assert_eq!(
            run.status.code(),
            Some(1),
            "the uncaught handler exits 1:\n{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        for needle in [
            "null=null\nhostile=true\n",
            "java.lang.IllegalStateException: sync failed\n\tat ",
            "Caused by: java.lang.RuntimeException: fetch failed",
            "Caused by: java.net.UnknownHostException: api.invalid",
        ] {
            assert!(
                stderr.contains(needle),
                "fatal trace must contain {needle:?}:\n{stderr}"
            );
        }
        let record = parse_lines(&stdout)
            .guest_launch
            .get(&0)
            .map(|record| record.line.clone())
            .expect("structured crash record");
        let detail = guest_crash_detail(Some(&record)).expect("crash record parses");
        assert_eq!(detail["code"], "GUEST_ERROR");
        assert_eq!(
            detail["causes"][1]["class"],
            "java.net.UnknownHostException"
        );
    }

    #[test]
    fn launch_main_keeps_large_protocol_records_intact_under_concurrent_writes() {
        const ROUNDS: u64 = 150;
        let Some((run, stdout, stderr)) = run_launch_main_driver(
            "ConcurrentRecordDriver",
            r#"package dev.acos.art;
import java.io.ByteArrayOutputStream;
import java.io.FileOutputStream;
import java.io.PrintStream;
public final class ConcurrentRecordDriver {
    static final int ROUNDS = 150;
    // Well past the 8 KiB encoder buffer of a PrintStream.
    static final String PAD = new String(new char[20000]).replace('\0', 'x');

    /** Yields on every flush so other writers get in between two drains. */
    static final class Capture extends ByteArrayOutputStream {
        @Override
        public void flush() {
            Thread.yield();
        }
    }

    interface Round {
        void run(int i);
    }

    static Thread writer(final Round round) {
        return new Thread(new Runnable() {
            @Override
            public void run() {
                for (int i = 1; i <= ROUNDS; i++) {
                    round.run(i);
                }
            }
        });
    }

    public static void main(String[] args) throws Exception {
        Capture capOut = new Capture();
        Capture capErr = new Capture();
        System.setOut(new PrintStream(capOut, true, "UTF-8"));
        System.setErr(new PrintStream(capErr, true, "UTF-8"));
        LaunchMain.installRuntimeDiagnostics();

        // Deterministic: the first chunk of a record is flushed, then a direct write.
        String split = "RAYDOLAUNCH MARK split " + PAD;
        System.out.write(split.getBytes("UTF-8"), 0, 8192);
        System.out.flush();
        LaunchMain.origLine(LaunchMain.sOrigOut, "RAYDOLAUNCH MARK between");
        System.out.println(split.substring(8192));
        // A commit-text acknowledgment after a flushed partial app write.
        System.out.print("hello");
        System.out.flush();
        System.out.println("RAYDOCOMMITTEXT {\"seq\":0,\"ok\":true,\"handled\":true}");

        Thread[] threads = {
            writer(new Round() {
                @Override
                public void run(int i) {
                    System.out.println("RAYDOCOMMITTEXT {\"seq\":" + i
                            + ",\"ok\":true,\"handled\":true,\"pad\":\"" + PAD + "\"}");
                }
            }),
            writer(new Round() {
                @Override
                public void run(int i) {
                    System.out.println("RAYDOLAUNCH MARK redirected-" + i + " " + PAD);
                }
            }),
            writer(new Round() {
                @Override
                public void run(int i) {
                    LaunchMain.origLine(LaunchMain.sOrigOut, "RAYDOPROBE {\"seq\":" + i
                            + ",\"tree\":{\"nodes\":[]},\"pad\":\"" + PAD + "\"}");
                }
            }),
            writer(new Round() {
                @Override
                public void run(int i) {
                    LaunchMain.origLine(LaunchMain.sOrigOut, "RAYDOLAUNCH MARK direct-" + i);
                    LaunchMain.origLineBoth("RAYDOSTUCK {\"i\":" + i + "}");
                    Thread.yield();
                }
            }),
            writer(new Round() {
                @Override
                public void run(int i) {
                    System.out.print("app ");
                    System.out.flush();
                    System.out.println(PAD);
                }
            }),
        };
        for (Thread t : threads) {
            t.start();
        }
        for (Thread t : threads) {
            t.join(60000);
            if (t.isAlive()) {
                Runtime.getRuntime().halt(3); // deadlock
            }
        }

        try (FileOutputStream fo = new FileOutputStream(args[0]);
             FileOutputStream fe = new FileOutputStream(args[1])) {
            fo.write(capOut.toByteArray());
            fe.write(capErr.toByteArray());
        }
    }
}
"#,
        ) else {
            return;
        };
        assert!(
            run.status.success(),
            "ConcurrentRecordDriver failed ({:?}):\n{}{}",
            run.status.code(),
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );

        let pad = "x".repeat(20000);
        let mut expected = vec![
            format!("RAYDOLAUNCH MARK split {pad}"),
            "RAYDOLAUNCH MARK between".to_string(),
            r#"RAYDOCOMMITTEXT {"seq":0,"ok":true,"handled":true}"#.to_string(),
        ];
        for i in 1..=ROUNDS {
            expected.push(format!(
                r#"RAYDOCOMMITTEXT {{"seq":{i},"ok":true,"handled":true,"pad":"{pad}"}}"#
            ));
            expected.push(format!("RAYDOLAUNCH MARK redirected-{i} {pad}"));
            expected.push(format!(
                r#"RAYDOPROBE {{"seq":{i},"tree":{{"nodes":[]}},"pad":"{pad}"}}"#
            ));
            expected.push(format!("RAYDOLAUNCH MARK direct-{i}"));
            expected.push(format!(r#"RAYDOSTUCK {{"i":{i}}}"#));
        }
        expected.sort();

        // Every line is either one whole protocol record or only app output (a
        // large app line may be split by a record; a record may never be).
        let mut records = Vec::new();
        for (n, line) in stdout.lines().enumerate() {
            if line.starts_with("Raydo") {
                records.push(line.to_string());
            } else {
                assert!(
                    line.replace("app ", "")
                        .replace("hello", "")
                        .bytes()
                        .all(|b| b == b'x'),
                    "line {n} is a broken protocol fragment: {:.160}",
                    line
                );
            }
        }
        records.sort();
        assert_eq!(records.len(), expected.len(), "protocol record count");
        for (got, want) in records.iter().zip(&expected) {
            assert!(
                got == want,
                "broken record: got {got:.160} want {want:.160}"
            );
        }
        let split_at = stdout.find("RAYDOLAUNCH MARK split ").expect("split record");
        assert!(
            stdout
                .find("RAYDOLAUNCH MARK between")
                .expect("direct record")
                < split_at,
            "a direct write goes before a record that is still being assembled"
        );
        assert_eq!(stderr.lines().count() as u64, ROUNDS);

        let parsed = parse_lines(&stdout);
        assert_eq!(parsed.bad_probe_lines, 0);
        assert_eq!(parsed.latest.as_ref().map(|s| s.seq), Some(ROUNDS));
        assert!(
            parsed.commit_text_results.contains_key(&0),
            "commit-text acknowledgment after a partial app write must parse"
        );
    }

    #[test]
    fn reused_output_dir_without_probes_clears_stale_gms_probed() {
        let dir = std::env::temp_dir().join(format!(
            "raydo-art-gms-probed-reuse-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp out dir");

        let probed = Arc::new(std::sync::Mutex::new(
            raydo_services::capability_prompts::CapabilityPromptState::new(),
        ));
        probed.lock().unwrap().record_gms_package_probe(
            "getPackageInfo",
            "com.google.android.gms",
            1,
        );
        write_gms_probed(&dir, &probed).expect("write gms-probed");
        assert!(dir.join(GMS_PROBED_FILE).is_file());

        clear_stale_gms_probed(&dir).expect("clear stale gms-probed");
        assert!(!dir.join(GMS_PROBED_FILE).exists());

        write_gms_probed(&dir, &probed).expect("rewrite gms-probed");
        assert!(dir.join(GMS_PROBED_FILE).is_file());
        let empty = Arc::new(std::sync::Mutex::new(
            raydo_services::capability_prompts::CapabilityPromptState::new(),
        ));
        write_gms_probed(&dir, &empty).expect("clear gms-probed");
        assert!(!dir.join(GMS_PROBED_FILE).exists());

        let blocked = dir.join("not-a-dir");
        fs::write(&blocked, b"file").expect("create blocking file");
        assert!(write_gms_probed(&blocked, &probed).is_err());

        let victim = dir.join("victim");
        fs::create_dir_all(&victim).expect("create victim dir");
        let symlink_out = dir.join("symlink-out");
        std::os::unix::fs::symlink(&victim, &symlink_out).expect("create symlink");
        assert!(write_gms_probed(&symlink_out, &probed).is_err());
        assert!(!victim.join(GMS_PROBED_FILE).exists());

        let pinned_path = dir.join("pinned-out");
        let moved_path = dir.join("pinned-moved");
        fs::create_dir_all(&pinned_path).expect("create pinned dir");
        let pinned_fd = open_out_dir_nofollow(&pinned_path).expect("pin out dir");
        fs::rename(&pinned_path, &moved_path).expect("rename out dir");
        std::os::unix::fs::symlink(&victim, &pinned_path).expect("replace with symlink");
        write_gms_probed_at(&pinned_fd, &probed).expect("write through pinned fd");
        assert!(!victim.join(GMS_PROBED_FILE).exists());
        assert!(moved_path.join(GMS_PROBED_FILE).is_file());

        use std::os::unix::fs::PermissionsExt;
        let ro_dir = dir.join("ro-out");
        fs::create_dir_all(&ro_dir).expect("create ro dir");
        write_gms_probed(&ro_dir, &probed).expect("seed ro dir");
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).expect("chmod 500");
        assert!(clear_stale_gms_probed(&ro_dir).is_err());
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700)).expect("chmod 700");

        let _ = fs::remove_dir_all(&dir);
    }

    /// The real launch and finish handoff of `LaunchMain`, with a fake
    /// `ActivityThread` behind `LifecycleStage`.
    #[test]
    fn launch_main_adopts_host_foreground_only_when_chain_starts_at_token() {
        let Some((run, stdout, stderr)) = run_launch_main_driver(
            "HostChainAdoptDriver",
            r#"package dev.acos.art;
import android.os.IBinder;
import java.io.FileOutputStream;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

public final class HostChainAdoptDriver {
    static IBinder binder(final String name) {
        return (IBinder) Proxy.newProxyInstance(IBinder.class.getClassLoader(),
                new Class<?>[]{IBinder.class}, new InvocationHandler() {
                    @Override
                    public Object invoke(Object proxy, Method m, Object[] args) {
                        switch (m.getName()) {
                            case "toString": return name;
                            case "equals": return proxy == args[0];
                            case "hashCode": return System.identityHashCode(proxy);
                            default: return null;
                        }
                    }
                });
    }

    public static void main(String[] args) throws Throwable {
        IBinder main = binder("Main");
        IBinder tutorial = binder("Tutorial");
        List<IBinder> chain = new ArrayList<IBinder>(Arrays.asList(tutorial));
        if (LaunchMain.hostChainStartsAt(main, chain)) {
            throw new AssertionError("finished Main accepted chain of Tutorial");
        }
        if (!LaunchMain.hostChainStartsAt(tutorial, chain)) {
            throw new AssertionError("live Tutorial rejected its own chain");
        }
        if (!LaunchMain.hostChainStartsAt(tutorial,
                Arrays.asList(tutorial, main))) {
            throw new AssertionError("live Tutorial rejected its chain with below");
        }
        if (LaunchMain.hostChainStartsAt(main, new ArrayList<IBinder>())) {
            throw new AssertionError("empty chain accepted");
        }
        try (FileOutputStream fo = new FileOutputStream(args[0]);
             FileOutputStream fe = new FileOutputStream(args[1])) {
            fo.write("ok\n".getBytes("UTF-8"));
        }
    }
}
"#,
        ) else {
            return;
        };
        assert!(
            run.status.success(),
            "HostChainAdoptDriver failed:\nstdout={stdout}\nstderr={stderr}\nproc_err={}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(stdout, "ok\n");
    }

    #[test]
    fn launch_main_finish_handoff_never_overwrites_a_newer_foreground() {
        let Some((run, stdout, stderr)) = run_launch_main_driver(
            "FinishHandoffDriver",
            r#"package dev.acos.art;
import android.os.IBinder;
import java.io.FileOutputStream;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.CyclicBarrier;

public final class FinishHandoffDriver {
    static IBinder binder(final String name) {
        return (IBinder) Proxy.newProxyInstance(IBinder.class.getClassLoader(),
                new Class<?>[]{IBinder.class}, new InvocationHandler() {
                    @Override
                    public Object invoke(Object proxy, Method m, Object[] args) {
                        switch (m.getName()) {
                            case "toString": return name;
                            case "equals": return proxy == args[0];
                            case "hashCode": return System.identityHashCode(proxy);
                            default: return null;
                        }
                    }
                });
    }

    /** Records the queued items; an item takes effect when it is queued. */
    static class Stage implements LaunchMain.LifecycleStage {
        final List<String> items = new ArrayList<String>();
        final Set<IBinder> destroyed = new HashSet<IBinder>();
        final Set<IBinder> finishing = new HashSet<IBinder>();
        IBinder resumed;

        @Override
        public synchronized void schedule(IBinder token, String item) {
            items.add(token + " " + item);
            if ("resume".equals(item)) resumed = token;
            else if (token == resumed) resumed = null;
            if ("destroy".equals(item)) destroyed.add(token);
        }

        @Override
        public synchronized void launch(Object tx) {
            items.add(tx + " launch");
            resumed = (IBinder) tx;
        }

        @Override
        public boolean runOnMain(Runnable read) {
            read.run();
            return true;
        }

        @Override
        public synchronized boolean isDestroyed(IBinder token) {
            return destroyed.contains(token);
        }

        @Override
        public synchronized boolean isFinishing(IBinder token) {
            return finishing.contains(token);
        }

        @Override
        public boolean isResumed(IBinder token) {
            synchronized (this) {
                return resumed == token;
            }
        }
    }

    static final IBinder A = binder("A");
    static final IBinder B = binder("B");
    static final IBinder C = binder("C");

    /** A fresh guest where each of `stack` was launched over the one before it. */
    static Stage start(Stage stage, IBinder... stack) throws Throwable {
        LaunchMain.sLifecycleStage = stage;
        LaunchMain.sFinishPrevious.clear();
        synchronized (LaunchMain.sForegroundLock) {
            LaunchMain.sCurrentToken = null;
            LaunchMain.sRetiredTokens.clear();
        }
        for (IBinder token : stack) LaunchMain.launchOverCurrent(token, token);
        stage.items.clear();
        return stage;
    }

    static void finish(Stage stage, IBinder token) throws Throwable {
        stage.finishing.add(token);
        LaunchMain.runFinishSequence(token);
    }

    static void expect(Stage stage, IBinder foreground, String... items) {
        if (LaunchMain.currentToken() != foreground || !stage.items.equals(Arrays.asList(items))) {
            throw new AssertionError("foreground " + LaunchMain.currentToken() + " items "
                    + stage.items + ", expected " + foreground + " " + Arrays.asList(items));
        }
    }

    public static void main(String[] args) throws Throwable {
        // The ordinary finish: A is redrawn before B stops.
        Stage stage = start(new Stage(), A, B);
        finish(stage, B);
        expect(stage, A, "B pause-finished", "A resume", "B stop", "B destroy");

        // Nothing below B is live.
        stage = start(new Stage(), A, B);
        stage.destroyed.add(A);
        finish(stage, B);
        expect(stage, null, "B pause-finished", "B stop", "B destroy");

        // A is live, B is already destroyed: no item, whoever is the foreground.
        for (IBinder[] stack : new IBinder[][]{{A, B, C}, {A, B}}) {
            stage = start(new Stage(), stack);
            stage.destroyed.add(B);
            finish(stage, B);
            expect(stage, stack[stack.length - 1]);
        }

        // C already replaced B (B may be stopped: no second pause restarts it).
        stage = start(new Stage(), A, B, C);
        finish(stage, B);
        expect(stage, C, "B stop", "B destroy");
        // C finishes later: A is the nearest live Activity below it.
        stage.items.clear();
        finish(stage, C);
        expect(stage, A, "C pause-finished", "A resume", "C stop", "C destroy");

        // B and C finish together, C's handoff first.
        stage = start(new Stage(), A, B, C);
        stage.finishing.add(B);
        finish(stage, C);
        finish(stage, B);
        expect(stage, A, "C pause-finished", "A resume", "C stop", "C destroy",
                "B stop", "B destroy");

        // The same without a live Activity below: C stays.
        stage = start(new Stage(), A, B, C);
        stage.destroyed.add(A);
        finish(stage, B);
        expect(stage, C, "B stop", "B destroy");

        // C arrives while B's pause runs, after the handoff saw B as the owner.
        stage = start(new Stage() {
            boolean launched;

            @Override
            public boolean isResumed(IBinder token) {
                if (token == B && !launched && items.contains("B pause-finished")) {
                    launched = true;
                    try {
                        LaunchMain.launchOverCurrent(C, C);
                    } catch (Throwable t) {
                        throw new AssertionError(t);
                    }
                }
                return super.isResumed(token);
            }
        }, A, B);
        finish(stage, B);
        expect(stage, C, "B pause-finished", "B pause-for-launch", "C launch", "B stop", "B destroy");

        // C races the handoff from another thread, with and without a live A.
        for (int round = 0; round < 400; round++) {
            final Stage race = start(new Stage(), A, B);
            boolean dead = round % 2 == 0;
            if (dead) race.destroyed.add(A);
            final CyclicBarrier go = new CyclicBarrier(2);
            final Throwable[] failed = new Throwable[1];
            Thread launcher = new Thread(new Runnable() {
                @Override
                public void run() {
                    try {
                        go.await();
                        LaunchMain.launchOverCurrent(C, C);
                    } catch (Throwable t) {
                        failed[0] = t;
                    }
                }
            });
            launcher.start();
            go.await();
            finish(race, B);
            launcher.join();
            if (failed[0] != null) throw failed[0];
            List<String> items = race.items;
            int launch = items.indexOf("C launch");
            int resume = items.indexOf("A resume");
            if (LaunchMain.currentToken() != C || race.resumed != C || resume > launch
                    || (dead && resume >= 0)
                    || items.indexOf("B destroy") != items.lastIndexOf("B destroy")
                    || items.indexOf("B stop") < 0
                    || items.indexOf("B destroy") < items.indexOf("B stop")) {
                throw new AssertionError("round " + round + ": foreground "
                        + LaunchMain.currentToken() + " items " + items);
            }
        }

        // B4: B finishes while C is pausing, after C selected B as its resume target.
        // With live A: C skips retired B and resumes A; B is never resumed; one teardown each.
        stage = start(new Stage() {
            boolean finishedB;

            @Override
            public boolean isResumed(IBinder token) {
                if (token == C && !finishedB && items.contains("C pause-finished")) {
                    finishedB = true;
                    try {
                        finish(this, B);
                    } catch (Throwable t) {
                        throw new AssertionError(t);
                    }
                }
                return super.isResumed(token);
            }
        }, A, B, C);
        finish(stage, C);
        expect(stage, A, "C pause-finished", "B stop", "B destroy",
                "A resume", "C stop", "C destroy");

        // B4 without a live A: C clears foreground instead of resuming retired B or dead A.
        stage = start(new Stage() {
            boolean finishedB;

            @Override
            public boolean isResumed(IBinder token) {
                if (token == C && !finishedB && items.contains("C pause-finished")) {
                    finishedB = true;
                    try {
                        finish(this, B);
                    } catch (Throwable t) {
                        throw new AssertionError(t);
                    }
                }
                return super.isResumed(token);
            }
        }, A, B, C);
        stage.destroyed.add(A);
        finish(stage, C);
        expect(stage, null, "C pause-finished", "B stop", "B destroy", "C stop", "C destroy");

        // B4 concurrent race: finish(B) and finish(C) overlap on two threads, with and without live A.
        for (int round = 0; round < 400; round++) {
            final Stage race = start(new Stage(), A, B, C);
            boolean deadA = round % 2 == 0;
            if (deadA) race.destroyed.add(A);
            final CyclicBarrier go = new CyclicBarrier(2);
            final Throwable[] failed = new Throwable[1];
            Thread finishB = new Thread(new Runnable() {
                @Override
                public void run() {
                    try {
                        go.await();
                        finish(race, B);
                    } catch (Throwable t) {
                        failed[0] = t;
                    }
                }
            });
            finishB.start();
            go.await();
            finish(race, C);
            finishB.join();
            if (failed[0] != null) throw failed[0];
            List<String> items = race.items;
            IBinder expectedFg = deadA ? null : A;
            int bResume = items.indexOf("B resume");
            int bDestroy = items.indexOf("B destroy");
            int bStop = items.indexOf("B stop");
            int cDestroy = items.indexOf("C destroy");
            int cStop = items.indexOf("C stop");
            int aResume = items.indexOf("A resume");
            boolean ok = LaunchMain.currentToken() == expectedFg
                    && race.resumed == expectedFg
                    && (deadA ? aResume < 0 : aResume >= 0)
                    && bStop >= 0 && bDestroy > bStop && bDestroy == items.lastIndexOf("B destroy")
                    && cStop >= 0 && cDestroy > cStop && cDestroy == items.lastIndexOf("C destroy")
                    && (bResume < 0 || (bResume < bDestroy && items.indexOf("B pause-finished") > bResume));
            if (!ok) {
                throw new AssertionError("B4 race round " + round + " (deadA=" + deadA + "): fg="
                        + LaunchMain.currentToken() + " items=" + items);
            }
        }

        try (FileOutputStream fo = new FileOutputStream(args[0]);
             FileOutputStream fe = new FileOutputStream(args[1])) {
            fo.write("ok\n".getBytes("UTF-8"));
        }
    }
}
"#,
        ) else {
            return;
        };
        assert!(
            run.status.success(),
            "FinishHandoffDriver failed:\nstdout={stdout}\nstderr={stderr}\nproc_err={}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(stdout, "ok\n");
    }

    #[test]
    fn launch_main_routes_results_only_to_a_captured_requester() {
        let src = include_str!("../guest/java/dev/acos/art/LaunchMain.java");
        assert!(src.contains(&format!(
            "static final int START_CAPTURED_BASE = 0x{:08x};",
            raydo_services::ams::START_CAPTURED_BASE
        )));
        assert!(src.contains(&format!(
            "static final int START_DECLINED_WITH_RESULT = 0x{:08x};",
            raydo_services::ams::START_DECLINED_WITH_RESULT
        )));
        assert!(src.contains(&format!(
            "static final int MAX_CAPTURES = {};",
            raydo_services::intents::MAX_CAPTURES
        )));
        for needle in [
            "captureSeq = capturedSeq(result);",
            "declinedWithResult = isDeclinedWithResult(result);",
            "return unresolvedHostStartResult(false, m.getReturnType());",
            "return unresolvedHostStartResult(true, m.getReturnType());",
            "finishPendingStart(captureSeq, requester, resultWho);",
            "rp.writeString(resultWho);",
            "ResultTarget target = resolveResultTarget(captureSeq, requestCode);",
            "answerResult(seq, attempt, requestCode, resultCode, data);",
            "deliverScriptedResult(captureSeq, requestCode, resultCode, data);",
        ] {
            assert!(src.contains(needle), "missing {needle:?} in LaunchMain.java");
        }
        let Some((run, stdout, stderr)) = run_launch_main_driver(
            "ResultRoutingDriver",
            r#"package dev.acos.art;
import android.os.IBinder;
import java.io.FileOutputStream;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.nio.charset.StandardCharsets;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

public final class ResultRoutingDriver {
    static IBinder fakeBinder(final String tag) {
        return (IBinder) Proxy.newProxyInstance(
                IBinder.class.getClassLoader(),
                new Class<?>[]{IBinder.class},
                new InvocationHandler() {
                    @Override
                    public Object invoke(Object proxy, Method m, Object[] args) {
                        if ("toString".equals(m.getName())) return tag;
                        if ("equals".equals(m.getName())) return args != null && args.length > 0 && proxy == args[0];
                        if ("hashCode".equals(m.getName())) return System.identityHashCode(proxy);
                        return null;
                    }
                });
    }

    interface FakeAtm {
        int startActivity(Object caller, String pkg, android.content.Intent intent,
                String type, IBinder resultTo, String resultWho, int requestCode);
    }

    static void check(boolean ok, String what) {
        if (!ok) throw new AssertionError(what);
    }

    static void expect(LaunchMain.ResultTarget got, IBinder token, String refusal, String what) {
        check(got.token == token, what + ": token " + got.token);
        check(refusal == null ? got.refusal == null : refusal.equals(got.refusal),
                what + ": refusal " + got.refusal);
    }

    static void delivered(LaunchMain.ResultOutcome got, long seq, long attempt, long received,
            String what) {
        String head = "{\"capture_seq\":" + seq + ",\"attempt\":" + attempt;
        String body = attempt == received ? ",\"utc_ms\":"
                : ",\"outcome\":\"already-delivered\",\"delivered_attempt\":" + received
                        + ",\"utc_ms\":";
        check(got.refusal == null && got.deliveredAttempt == received, what + ": " + got.refusal);
        check(got.ack.startsWith(head + body), what + ": ack " + got.ack);
    }

    static String refusalAfter(long seq, long waitMs) throws Exception {
        LaunchMain.sPendingStartWaitMs = waitMs;
        try {
            return LaunchMain.deliverScriptedResult(seq, 7, -1, null);
        } catch (Throwable e) {
            throw new AssertionError("delivery threw " + e);
        }
    }

    public static void main(String[] args) throws Throwable {
        IBinder reqA = fakeBinder("A");
        final IBinder reqB = fakeBinder("B");
        IBinder current = fakeBinder("current");
        LaunchMain.sCurrentToken = current;
        int base = LaunchMain.START_CAPTURED_BASE;
        check(LaunchMain.capturedSeq(Integer.valueOf(base + 41)) == 41, "captured reply");
        for (Object other : new Object[]{0, 99, -91, base, null}) {
            check(LaunchMain.capturedSeq(other) == 0, "not a capture: " + other);
        }
        int declined = LaunchMain.START_DECLINED_WITH_RESULT;
        check(LaunchMain.isDeclinedWithResult(Integer.valueOf(declined)), "declined marker");
        check(!LaunchMain.isDeclinedWithResult(Integer.valueOf(0))
                && !LaunchMain.isDeclinedWithResult(Integer.valueOf(base + 1))
                && !LaunchMain.isDeclinedWithResult(null), "not a declined reply");
        check(Integer.valueOf(0).equals(
                LaunchMain.unresolvedHostStartResult(true, int.class)),
                "declined start must keep START_SUCCESS");
        check(Integer.valueOf(LaunchMain.START_CANCELED).equals(
                LaunchMain.unresolvedHostStartResult(false, int.class)),
                "other unresolved start must be refused");
        check(LaunchMain.unresolvedHostStartResult(false, void.class) == null,
                "void unresolved start returns null");

        // 1. Two pending starts with one request code: each capture keeps its
        // own requester, whatever order the replies come back in.
        LaunchMain.beginPendingStart();
        LaunchMain.beginPendingStart();
        LaunchMain.finishPendingStart(41, reqA, null);
        // A recorded capture does not wait for the other start.
        expect(LaunchMain.resolveResultTarget(41, 7), reqA, null, "first capture");
        LaunchMain.finishPendingStart(42, reqB, null);
        expect(LaunchMain.resolveResultTarget(41, 7), reqA, null, "first after second");
        expect(LaunchMain.resolveResultTarget(42, 7), reqB, null, "second capture");

        // 2. A start the host did not capture records nothing.
        LaunchMain.beginPendingStart();
        LaunchMain.finishPendingStart(0, reqB, null);
        check(LaunchMain.sResultRequesters.size() == 2, "uncaptured start recorded");
        expect(LaunchMain.resolveResultTarget(43, 7), null, "requester-not-recorded",
                "unrecorded for-result capture");
        // A capture nobody awaits goes to the current activity.
        expect(LaunchMain.resolveResultTarget(44, -1), current, null, "no result awaited");

        // 3. Delayed requester commit blocks resolution until committed.
        LaunchMain.beginPendingStart();
        final CountDownLatch entered = new CountDownLatch(1);
        final AtomicReference<LaunchMain.ResultTarget> resolved =
                new AtomicReference<LaunchMain.ResultTarget>();
        Thread watcher = new Thread(new Runnable() {
            @Override
            public void run() {
                entered.countDown();
                resolved.set(LaunchMain.resolveResultTarget(45, 7));
            }
        });
        watcher.start();
        check(entered.await(2, TimeUnit.SECONDS), "watcher did not enter");
        Thread.sleep(80);
        check(resolved.get() == null, "did not wait for the pending capture commit");
        LaunchMain.finishPendingStart(45, reqB, null);
        watcher.join(2000);
        check(!watcher.isAlive(), "watcher remained blocked after commit");
        expect(resolved.get(), reqB, null, "delayed commit");

        // 4. A start still pending at the deadline refuses: no guessed activity.
        LaunchMain.sPendingStartWaitMs = 100L;
        LaunchMain.beginPendingStart();
        expect(LaunchMain.resolveResultTarget(46, 7), null, "pending-start-timeout", "timeout");

        // 5. So does an interrupted wait, which keeps the interrupt flag.
        LaunchMain.sPendingStartWaitMs = 5000L;
        Thread.currentThread().interrupt();
        expect(LaunchMain.resolveResultTarget(46, 7), null, "interrupted", "interrupt");
        check(Thread.interrupted(), "interrupt flag was lost");
        check("pending-start-timeout".equals(refusalAfter(46, 100L)), "refusal reaches delivery");
        LaunchMain.finishPendingStart(0, null, null);

        // 6. The table is bounded like the host's capture list.
        for (long seq = 100; seq < 100 + LaunchMain.MAX_CAPTURES + 1; seq++) {
            LaunchMain.beginPendingStart();
            LaunchMain.finishPendingStart(seq, reqA, null);
        }
        check(LaunchMain.sResultRequesters.size() == LaunchMain.MAX_CAPTURES, "unbounded");
        expect(LaunchMain.resolveResultTarget(41, 7), null, "requester-not-recorded", "evicted");

        // 7. A capture gets one result: after A was delivered and another
        // capture B too, a replacement attempt for A reaches no activity.
        final java.util.ArrayList<IBinder> scheduled = new java.util.ArrayList<IBinder>();
        final java.util.ArrayList<String> whos = new java.util.ArrayList<String>();
        LaunchMain.sResultScheduler = new LaunchMain.ResultScheduler() {
            @Override
            public void schedule(IBinder token, String resultWho, int requestCode,
                    int resultCode, android.content.Intent data) {
                scheduled.add(token);
                whos.add(resultWho);
            }
        };
        LaunchMain.beginPendingStart();
        LaunchMain.finishPendingStart(200, reqA, "android:fragment:0");
        LaunchMain.beginPendingStart();
        LaunchMain.finishPendingStart(201, reqB, null);
        delivered(LaunchMain.answerResult(200, 1, 7, -1, null), 200, 1, 1, "A");
        delivered(LaunchMain.answerResult(201, 2, 7, -1, null), 201, 2, 2, "B");
        delivered(LaunchMain.answerResult(200, 3, 7, -1, null), 200, 3, 1, "A again");
        check(scheduled.size() == 2 && scheduled.get(0) == reqA && scheduled.get(1) == reqB,
                "a second result was scheduled: " + scheduled);
        // A platform Fragment's request keeps its `resultWho`; the activity's
        // own has none.
        check("android:fragment:0".equals(whos.get(0)) && whos.get(1) == null,
                "resultWho: " + whos);
        // It is the argument after `resultTo` in the start call.
        Method start = FakeAtm.class.getDeclaredMethods()[0];
        Object[] call = {null, "p", null, null, reqA, "android:fragment:1", 7};
        check("android:fragment:1".equals(LaunchMain.extractResultWho(start, call)), "who");
        call[5] = null;
        check(LaunchMain.extractResultWho(start, call) == null, "activity request");
        // The delivered attempt itself stays acknowledged as delivered.
        delivered(LaunchMain.answerResult(200, 1, 7, -1, null), 200, 1, 1, "A same attempt");
        // A refused answer is not remembered as delivered.
        LaunchMain.ResultOutcome refused = LaunchMain.answerResult(999, 4, 7, -1, null);
        check("requester-not-recorded".equals(refused.refusal) && refused.ack == null, "refusal");
        check(!LaunchMain.sDeliveredResults.containsKey(999L), "refusal remembered");
        check(scheduled.size() == 2, "scheduled after a repeat or refusal");
        // The memory is bounded, dropping the oldest delivery first.
        for (long seq = 1000; seq < 1000 + LaunchMain.MAX_DELIVERED_RESULTS; seq++) {
            LaunchMain.answerResult(seq, seq, -1, -1, null);
        }
        check(LaunchMain.sDeliveredResults.size() == LaunchMain.MAX_DELIVERED_RESULTS, "unbounded");
        check(!LaunchMain.sDeliveredResults.containsKey(200L), "oldest kept");

        try (FileOutputStream fo = new FileOutputStream(args[0]);
             FileOutputStream fe = new FileOutputStream(args[1])) {
            fo.write("ok\n".getBytes(StandardCharsets.UTF_8));
            fe.write(new byte[0]);
        }
    }
}
"#,
        ) else {
            return;
        };
        assert!(
            run.status.success(),
            "ResultRoutingDriver failed:\nstdout={stdout}\nstderr={stderr}\nproc_out={}\nproc_err={}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(stdout, "ok\n");
    }
