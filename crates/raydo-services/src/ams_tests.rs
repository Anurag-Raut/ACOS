    use super::*;

    #[test]
    fn wildcard_authority_handles_non_ascii_hosts_without_panicking() {
        let authority = DataAuthority {
            host: Some("*.a".into()),
            port: -1,
            wild: true,
        };
        // `.a` starts inside `é`: byte 1 is not a character boundary.
        assert!(!authority.matches("\u{e9}a", -1));
        assert!(authority.matches("\u{e9}.A", -1));
    }

    #[test]
    fn suffix_and_advanced_path_filters_do_not_accept_every_path() {
        let data = |suffix: Option<&str>, advanced: Option<&str>| raydo_apk::manifest::IntentData {
            path_suffix: suffix.map(str::to_string),
            path_advanced_pattern: advanced.map(str::to_string),
            ..Default::default()
        };
        let component = raydo_apk::manifest::Component {
            kind: raydo_apk::manifest::ComponentKind::Activity,
            name: ".Main".into(),
            authorities: Vec::new(),
            exported: Some(true),
            launch_mode: None,
            process: None,
            isolated_process: None,
            permission: None,
            read_permission: None,
            write_permission: None,
            foreground_service_type: None,
            grant_uri_permissions: None,
            init_order: None,
            label: None,
            label_ref: None,
            theme: None,
            intent_filters: vec![
                raydo_apk::manifest::IntentFilter {
                    data: vec![data(Some(".pdf"), None)],
                    ..Default::default()
                },
                raydo_apk::manifest::IntentFilter {
                    data: vec![data(None, Some("/item/[0-9]+"))],
                    ..Default::default()
                },
            ],
            target_activity: None,
            enabled: None,
            meta_data: Vec::new(),
            resizeable_activity: None,
            no_history: None,
            exclude_from_recents: None,
            document_launch_mode: None,
            lock_task_mode: None,
            max_recents: None,
            auto_remove_from_recents: None,
            supports_picture_in_picture: None,
            config_changes: None,
            soft_input_mode: None,
            screen_orientation: None,
            task_affinity: None,
            parent_activity_name: None,
            split_name: None,
            attribution_tags: None,
        };
        let declared = DeclaredComponent::from_apk("pkg", &component);
        let suffix = &declared.filters[0].paths;
        assert_eq!(suffix.len(), 1);
        assert!(suffix[0].matches("/docs/a.pdf"));
        assert!(!suffix[0].matches("/admin"));
        let advanced = &declared.filters[1].paths;
        assert_eq!(advanced.len(), 1, "an empty list would match any path");
        assert!(!advanced[0].matches("/admin"));
    }

    #[test]
    fn an_omitted_exported_attribute_follows_the_presence_of_intent_filters() {
        let component = |exported: Option<bool>, filters: usize| raydo_apk::manifest::Component {
            kind: raydo_apk::manifest::ComponentKind::Activity,
            name: ".Main".into(),
            authorities: Vec::new(),
            exported,
            launch_mode: None,
            process: None,
            isolated_process: None,
            permission: None,
            read_permission: None,
            write_permission: None,
            foreground_service_type: None,
            grant_uri_permissions: None,
            init_order: None,
            label: None,
            label_ref: None,
            theme: None,
            intent_filters: vec![raydo_apk::manifest::IntentFilter::default(); filters],
            target_activity: None,
            enabled: None,
            meta_data: Vec::new(),
            resizeable_activity: None,
            no_history: None,
            exclude_from_recents: None,
            document_launch_mode: None,
            lock_task_mode: None,
            max_recents: None,
            auto_remove_from_recents: None,
            supports_picture_in_picture: None,
            config_changes: None,
            soft_input_mode: None,
            screen_orientation: None,
            task_affinity: None,
            parent_activity_name: None,
            split_name: None,
            attribution_tags: None,
        };
        let exported =
            |e, n| DeclaredComponent::from_apk("pkg", &component(e, n)).exported;
        assert!(exported(None, 1));
        assert!(!exported(None, 0));
        assert!(!exported(Some(false), 1));
        assert!(exported(Some(true), 0));
    }

    #[test]
    fn resizeability_of_an_activity_alias_follows_its_target_activity() {
        let mut db = ManifestDb::new();
        db.activity_aliases
            .insert(("pkg".into(), "pkg.PinnedAlias".into()), "pkg.Pinned".into());
        db.activity_aliases
            .insert(("pkg".into(), "pkg.OpenAlias".into()), "pkg.Open".into());
        db.non_resizeable_activities
            .insert(("pkg".into(), "pkg.Pinned".into()));
        db.non_resizeable_activities
            .insert(("pkg".into(), "pkg.OpenAlias".into()));
        assert!(!db.is_resizeable_activity("pkg", "pkg.PinnedAlias"));
        assert!(!db.is_resizeable_activity("pkg", "pkg.Pinned"));
        assert!(db.is_resizeable_activity("pkg", "pkg.OpenAlias"));
        assert!(db.is_resizeable_activity("pkg", "pkg.Open"));
        assert!(db.is_resizeable_activity("other", "pkg.PinnedAlias"));
    }

    fn db_with_fixture() -> ManifestDb {
        let path = crate::workspace_path("fixtures/apps/service-provider/AndroidManifest.xml");
        // Build from the bundled manifest via a minimal APK is not possible for
        // a bare XML file; use a hand-built record matching the fixture instead.
        let _ = path;
        let mut db = ManifestDb::new();
        db.packages.push(PackageRecord {
            package: "dev.acos.fixtures.svcprovider".into(),
            uid: crate::pms::FIXTURE_UID,
            activities: vec![DeclaredComponent {
                package: "dev.acos.fixtures.svcprovider".into(),
                class: "dev.acos.fixtures.svcprovider.MainActivity".into(),
                exported: true,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["android.intent.action.MAIN".into()],
                    categories: vec!["android.intent.category.LAUNCHER".into()],
                    ..Filter::default()
                }],
                permission: None,
            }],
            services: vec![DeclaredComponent {
                package: "dev.acos.fixtures.svcprovider".into(),
                class: "dev.acos.fixtures.svcprovider.EchoService".into(),
                exported: false,
                launch_mode: 0,
                filters: vec![],
                permission: None,
            }],
            receivers: vec![DeclaredComponent {
                package: "dev.acos.fixtures.svcprovider".into(),
                class: "dev.acos.fixtures.svcprovider.EchoReceiver".into(),
                exported: false,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["dev.acos.fixtures.svcprovider.ECHO".into()],
                    ..Filter::default()
                }],
                permission: None,
            }],
            providers: vec![DeclaredProvider {
                package: "dev.acos.fixtures.svcprovider".into(),
                class: "dev.acos.fixtures.svcprovider.EchoProvider".into(),
                authority: "dev.acos.fixtures.svcprovider".into(),
                exported: false,
                process_name: "dev.acos.fixtures.svcprovider".into(),
                read_permission: String::new(),
                write_permission: String::new(),
                grant_uri_permissions: false,
                init_order: 0,
            }],
            target_sdk: None,
            disabled: Default::default(),
            component_splits: Default::default(),
            component_attribution_tags: Default::default(),
        });
        db
    }

    #[test]
    fn explicit_intent_resolves_to_the_declared_component() {
        let db = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.MainActivity",
        );
        let resolved = db.resolve_activity(&intent).expect("resolves");
        assert_eq!(resolved.class, "dev.acos.fixtures.svcprovider.MainActivity");
    }

    #[test]
    fn implicit_intent_resolves_by_action_and_category() {
        let db = db_with_fixture();
        let intent = IntentFacts {
            action: Some("android.intent.action.MAIN".into()),
            categories: vec!["android.intent.category.LAUNCHER".into()],
            ..IntentFacts::default()
        };
        assert!(db.resolve_activity(&intent).is_ok());
    }

    #[test]
    fn implicit_intent_with_no_match_is_a_structured_error() {
        let db = db_with_fixture();
        let intent = IntentFacts::action("com.example.NOPE");
        let err = db.resolve_activity(&intent).expect_err("must fail");
        assert!(matches!(
            err,
            ServiceError::IllegalState {
                component: "ams",
                ..
            }
        ));
        assert_eq!(err.code(), crate::codes::SERVICE_ILLEGAL_STATE);
    }

    #[test]
    fn start_activity_queues_a_launch_and_creates_a_task() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.MainActivity",
        );
        assert_eq!(
            state.start_activity(&intent, 0, 0, 0).expect("launch"),
            START_SUCCESS
        );
        let launches = state.take_pending_launches();
        assert_eq!(launches.len(), 1);
        assert_eq!(
            launches[0].class,
            "dev.acos.fixtures.svcprovider.MainActivity"
        );
        assert_eq!(state.tasks.len(), 1);
        assert_eq!(state.tasks[0].activities.len(), 1);
    }

    #[test]
    fn single_task_reuses_the_existing_instance() {
        let mut state = AmsState::new();
        // A launcher plus a singleTask detail.
        let mut db = db_with_fixture();
        db.packages[0].activities.push(DeclaredComponent {
            package: "dev.acos.fixtures.svcprovider".into(),
            class: "dev.acos.fixtures.svcprovider.DetailActivity".into(),
            exported: false,
            launch_mode: 2,
            filters: vec![],
            permission: None,
        });
        state.manifests = db;
        let detail = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.DetailActivity",
        );
        state.start_activity(&detail, 0, 0, 0).unwrap();
        // The second singleTask launch reuses the top instance: no new launch.
        state.start_activity(&detail, 0, 0, 0).unwrap();
        assert_eq!(state.take_pending_launches().len(), 1);
        assert_eq!(state.new_intents.len(), 1);
    }

    #[test]
    fn single_task_reuse_brings_its_task_to_front_and_delivers_on_new_intent() {
        let mut state = AmsState::new();
        let mut db = db_with_fixture();
        db.packages[0].activities.push(DeclaredComponent {
            package: "dev.acos.fixtures.svcprovider".into(),
            class: "dev.acos.fixtures.svcprovider.DetailActivity".into(),
            exported: false,
            launch_mode: 2,
            filters: vec![],
            permission: None,
        });
        state.manifests = db;
        let detail = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.DetailActivity",
        );
        state.start_activity(&detail, 0, 0, 0).unwrap();
        let detail_token = state.activities[0].token;
        assert!(
            state.take_pending_resumes().is_empty(),
            "a fresh singleTask launch needs no resume"
        );
        let mut main = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.MainActivity",
        );
        main.flags = NEW_TASK | MULTIPLE_TASK;
        state.start_activity(&main, 0, 0, 0).unwrap();
        assert_eq!(state.tasks.len(), 2);
        let detail_task = state.tasks[0].id;
        assert_eq!(state.start_activity(&detail, 0, 0, 0).unwrap(), START_TASK_TO_FRONT);
        assert!(state.take_pending_resumes().is_empty(), "the NewIntentItem resumes it");
        assert_eq!(state.tasks.last().map(|t| t.id), Some(detail_task));
        assert_eq!(state.new_intents.len(), 1);
        assert_eq!(state.new_intents[0].0, detail_token);
    }

    #[test]
    fn service_start_stop_and_bind_round_trip() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.EchoService",
        );
        let (package, class) = state
            .start_service(&intent)
            .expect("start")
            .expect("the declared service resolves");
        assert_eq!(class, "dev.acos.fixtures.svcprovider.EchoService");
        let key = format!("{package}/{class}");
        assert!(state.services[&key].started);

        let binder = state
            .bind_service(0xabc, &intent, 0, None)
            .expect("bind")
            .expect("the declared service resolves");
        assert_eq!(state.pending_binds.len(), 1);
        assert_ne!(binder, 0);
        assert!(state.unbind_service(0xabc));
        assert_eq!(state.services[&key].bind_count, 0);

        assert!(state.stop_service(&intent).expect("stop"));
        assert!(!state.services.contains_key(&key));
        assert!(!state.stop_service(&intent).expect("second stop"));
    }

    #[test]
    fn start_service_records_into_the_host_table_only_when_enabled() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.EchoService",
        );
        state.start_service(&intent).expect("start").expect("resolves");
        assert!(state.host_services.starts.is_idle(), "the in-process runtime owns its starts");

        state.host_services.enabled = true;
        state
            .start_service_as(&intent, true, Some(0))
            .expect("start")
            .expect("resolves");
        let record = state
            .host_services
            .starts
            .record(
                "dev.acos.fixtures.svcprovider",
                "dev.acos.fixtures.svcprovider.EchoService",
            )
            .expect("recorded");
        assert!(record.start_requested && record.foreground.required);
        assert_eq!(record.last_start_id, 1);

        let missing = IntentFacts::explicit("com.google.android.gms", "com.google.android.gms.Nope");
        assert_eq!(state.start_service_as(&missing, false, Some(0)).unwrap(), None);
        assert!(state.stop_service(&missing).map(|stopped| !stopped).unwrap());
    }

    #[test]
    fn stop_service_on_a_bound_service_answers_true_and_keeps_it() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.EchoService",
        );
        let key = "dev.acos.fixtures.svcprovider/dev.acos.fixtures.svcprovider.EchoService";
        state.start_service(&intent).unwrap();
        state.bind_service(0xabc, &intent, 1, None).unwrap();
        assert!(state.stop_service(&intent).unwrap());
        assert!(state.services.contains_key(key), "still bound");
        assert!(state.unbind_service(0xabc));
        assert!(!state.services.contains_key(key));
    }

    /// Only a `BIND_AUTO_CREATE` bind is live work for the idle cleanup
    /// (`process_has_work` reads `bind_count`): a plain bind neither spawns a
    /// process nor counts, and unbinding it leaves the count alone.
    #[test]
    fn only_auto_create_binds_count_as_bound_services() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.EchoService",
        );
        let key = "dev.acos.fixtures.svcprovider/dev.acos.fixtures.svcprovider.EchoService";

        state.bind_service(0x1, &intent, 0, None).unwrap().expect("plain");
        assert!(!state.services.contains_key(key), "a plain bind is no live work");
        assert!(state.take_spawn_requests().is_empty());

        state.bind_service(0x2, &intent, 1, None).unwrap().expect("auto");
        assert_eq!(state.services[key].bind_count, 1);
        assert!(state.unbind_service(0x1));
        assert_eq!(state.services[key].bind_count, 1, "a plain unbind leaves the count");
        assert!(state.unbind_service(0x2));
        assert!(!state.services.contains_key(key));
    }

    /// AOSP `ActiveServices.retrieveServiceLocked` returns `null` for a service that
    /// does not resolve: `startService` answers a `null` `ComponentName`,
    /// `bindService` answers `0` (`false` to the app) and `stopService` `0`. None
    /// of them is an exception.
    #[test]
    fn unresolved_services_are_not_found_not_exceptions() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let gms_action = IntentFacts {
            action: Some("com.google.android.c2dm.intent.REGISTER".into()),
            package: Some("com.google.android.gms".into()),
            ..IntentFacts::default()
        };
        assert_eq!(state.start_service(&gms_action).expect("no error"), None);
        assert_eq!(
            state.bind_service(0x1, &gms_action, 1, None).expect("no error"),
            None
        );
        assert!(!state.stop_service(&gms_action).expect("no error"));
        // An explicit component the manifest does not declare is the same answer.
        let missing = IntentFacts::explicit(
            "com.google.android.gms",
            "com.google.android.gms.chimera.GmsIntentOperationService",
        );
        assert_eq!(state.start_service(&missing).expect("no error"), None);
        assert_eq!(state.bind_service(0x2, &missing, 1, None).expect("no error"), None);
        // Nothing was recorded as running or bound, and no process was requested.
        assert!(state.services.is_empty());
        assert!(state.pending_binds.is_empty());
        assert!(state.take_spawn_requests().is_empty());
    }

    /// A service whose filter has no `CATEGORY_DEFAULT` still resolves for an
    /// implicit intent (`CATEGORY_DEFAULT` is only required of activity
    /// queries), and an intent with no action/data/type matches nothing.
    #[test]
    fn declared_service_filters_resolve_without_the_default_category() {
        let mut state = AmsState::new();
        let mut db = db_with_fixture();
        db.packages[0].services[0].filters = vec![Filter {
            actions: vec!["dev.acos.fixtures.svcprovider.ECHO".into()],
            ..Filter::default()
        }];
        state.manifests = db;
        let implicit = IntentFacts {
            action: Some("dev.acos.fixtures.svcprovider.ECHO".into()),
            package: Some("dev.acos.fixtures.svcprovider".into()),
            ..IntentFacts::default()
        };
        let (package, class) = state
            .start_service(&implicit)
            .expect("start")
            .expect("the declared service resolves");
        assert_eq!(package, "dev.acos.fixtures.svcprovider");
        assert_eq!(class, "dev.acos.fixtures.svcprovider.EchoService");
        assert!(state
            .bind_service(0x3, &implicit, 1, None)
            .expect("bind")
            .is_some());
        // A different action under the same package does not match.
        let other = IntentFacts {
            action: Some("dev.acos.fixtures.svcprovider.OTHER".into()),
            package: Some("dev.acos.fixtures.svcprovider".into()),
            ..IntentFacts::default()
        };
        assert!(state.manifests.find_service(&other).is_none());
        assert!(state
            .manifests
            .find_service(&IntentFacts {
                package: Some("dev.acos.fixtures.svcprovider".into()),
                ..IntentFacts::default()
            })
            .is_none());
        // The receiver query answers from the same table.
        assert_eq!(
            state
                .manifests
                .matching_receivers(&IntentFacts {
                    action: Some("dev.acos.fixtures.svcprovider.ECHO".into()),
                    package: Some("com.google.android.gms".into()),
                    ..IntentFacts::default()
                })
                .len(),
            0
        );
    }

    /// S3: a missed bind/start aimed at Google Play services is counted and raises
    /// exactly one info-only prompt; a miss that names neither a GMS package nor
    /// a GMS action is not a GMS probe.
    #[test]
    fn gms_probes_are_counted_and_prompt_once() {
        use crate::capability_prompts::{CapabilityPromptState, PromptOptionKind, PromptTrigger};
        use std::sync::{Arc, Mutex};
        let prompts = Arc::new(Mutex::new(CapabilityPromptState::new()));
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        state.prompts = Some(Arc::clone(&prompts));

        let unrelated = IntentFacts {
            action: Some("com.example.NOT_GMS".into()),
            package: Some("com.example".into()),
            ..IntentFacts::default()
        };
        assert_eq!(state.bind_service(1, &unrelated, 0, None).unwrap(), None);
        assert_eq!(prompts.lock().unwrap().gms_probes().total, 0);

        let gms = IntentFacts {
            action: Some("com.google.android.gms.common.internal.service.START".into()),
            package: Some("com.google.android.gms".into()),
            ..IntentFacts::default()
        };
        assert_eq!(state.bind_service(2, &gms, 1, None).unwrap(), None);
        assert_eq!(state.start_service(&gms).unwrap(), None);
        let register = IntentFacts {
            action: Some("com.google.android.c2dm.intent.REGISTER".into()),
            ..IntentFacts::default()
        };
        assert_eq!(state.start_service(&register).unwrap(), None);

        let guard = prompts.lock().unwrap();
        let log = guard.gms_probes();
        assert_eq!(log.total, 3);
        assert_eq!(log.packages.get("com.google.android.gms"), Some(&2));
        assert_eq!(
            log.actions
                .get("com.google.android.gms.common.internal.service.START"),
            Some(&2)
        );
        assert_eq!(
            log.actions.get("com.google.android.c2dm.intent.REGISTER"),
            Some(&1)
        );
        let recent = guard.recent(8);
        assert_eq!(recent.len(), 1, "one prompt for the whole session");
        assert_eq!(recent[0].trigger, PromptTrigger::GmsProbed);
        assert_eq!(recent[0].options[0].kind, PromptOptionKind::InfoOnly);
        assert!(recent[0].message.contains("answered absent"));
        assert!(log.verdict_note().unwrap().starts_with("gms_probed:"));
    }

    #[test]
    fn manifest_and_dynamic_receivers_both_get_the_broadcast() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        state.register_receiver(
            0x77,
            "dev.acos.fixtures.svcprovider",
            vec!["dev.acos.fixtures.svcprovider.ECHO".into()],
            vec![],
            0x2,
        );
        let intent = IntentFacts::action("dev.acos.fixtures.svcprovider.ECHO")
            .with_string_extra("payload", "hi");
        let count = state
            .broadcast(&intent, 0, 0, None, &BroadcastSender::system())
            .expect("broadcast");
        assert_eq!(count, 2, "one manifest + one dynamic receiver");
        let deliveries = state.take_pending_receivers();
        assert_eq!(deliveries.len(), 1, "the dynamic receiver's performReceive");
        assert!(matches!(
            deliveries[0].intent.extras.get("payload"),
            Some(Extra::String(s)) if s == "hi"
        ));
        // The manifest receiver is instantiated by its own process
        // (`scheduleReceiver`), so it is queued separately, never dropped.
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(manifest.len(), 1);
        assert_eq!(
            (manifest[0].package.as_str(), manifest[0].class.as_str()),
            (
                "dev.acos.fixtures.svcprovider",
                "dev.acos.fixtures.svcprovider.EchoReceiver"
            )
        );
    }

    #[test]
    fn an_ordered_broadcast_delivers_first_then_finishes_after_receiver() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::action("dev.acos.fixtures.svcprovider.ECHO");
        let matched = state
            .broadcast(
                &intent,
                0x99,
                7,
                Some("done".into()),
                &BroadcastSender::system(),
            )
            .expect("ordered delivery is modelled");
        assert_eq!(matched, 1);
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(manifest.len(), 1);
        assert!(manifest[0].ordered);
        assert_eq!(manifest[0].result_code, 7);
        assert_eq!(manifest[0].result_data.as_deref(), Some("done"));
        assert!(
            state.take_pending_receivers().is_empty(),
            "the final result waits for the receiver to finish"
        );
        assert!(state.finish_receiver(0, 8, Some("updated".into()), None, false));
        let finished = state.take_pending_receivers();
        assert_eq!(finished.len(), 1);
        assert_eq!(
            (finished[0].receiver, finished[0].result_code, finished[0].result_data.as_deref()),
            (0x99, 8, Some("updated"))
        );
        assert!(!finished[0].ordered);
    }

    #[test]
    fn unknown_authority_returns_null_and_publish_registers_it() {
        let mut state = AmsState::new();
        let mut db = db_with_fixture();
        state.manifests = db.clone();
        assert!(state.get_content_provider("no.such.authority").is_none());
        let declared = db.packages[0].providers.remove(0);
        state.publish_content_providers(vec![ProviderRecord {
            authority: declared.authority.clone(),
            package: declared.package.clone(),
            class: declared.class.clone(),
            binder: 0x1234,
            init_order: 100,
        }]);
        let provider = state
            .get_content_provider(&declared.authority)
            .expect("published");
        assert_eq!(provider.binder, 0x1234);
        assert_eq!(provider.init_order, 100);
        let round_trip = provider_from_holder(&provider_holder_parcelable(&provider))
            .expect("holder round-trip");
        assert_eq!(round_trip.init_order, 100);
    }

    #[test]
    fn unsupported_launch_flags_are_a_structured_error() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.MainActivity",
        );
        let err = state
            .start_activity(&intent, 0x20, 0, 0)
            .expect_err("unknown start flag");
        assert!(matches!(err, ServiceError::UnsupportedAndroidApi { .. }));
        // AOSP stores unknown Intent flags in the Intent word; they are not
        // Binder start flags and must not be refused.
        let mut intent = intent;
        intent.flags = 0x20;
        assert_eq!(
            state.start_activity(&intent, 0, 0, 0).expect("plain intent flag"),
            START_SUCCESS
        );
    }

    fn dynamic_filter(actions: &[&str], categories: &[&str]) -> ReceiverFilter {
        ReceiverFilter {
            actions: actions.iter().map(|a| (*a).to_string()).collect(),
            categories: categories.iter().map(|c| (*c).to_string()).collect(),
            ..ReceiverFilter::default()
        }
    }

    /// `IntentFilter.match`: an intent with **no** action matches any filter
    /// (only an intent that names an action the filter does not declare is a
    /// mismatch), and categories are a pure subset rule — a filter declares
    /// what it accepts, never a default.
    #[test]
    fn the_action_and_category_rules_are_aosp_intent_filter_match() {
        let filter = dynamic_filter(&["a.ACTION"], &["c.ONE"]);
        let matches = |intent: &IntentFacts| filter.matches(intent);
        assert!(matches(&IntentFacts::action("a.ACTION")));
        assert!(!matches(&IntentFacts::action("a.OTHER")));
        // An intent with no action matches every filter.
        assert!(matches(&IntentFacts::default()));
        // Categories: every intent category must be declared by the filter.
        let mut intent = IntentFacts::action("a.ACTION");
        intent.categories = vec!["c.ONE".into()];
        assert!(matches(&intent));
        intent.categories.push("c.TWO".into());
        assert!(!matches(&intent), "an undeclared category never matches");
        // ... and a filter that declares a category does not require an intent
        // to carry it (there is no DEFAULT rule for receivers).
        assert!(matches(&IntentFacts::action("a.ACTION")));
        // A filter with no actions does not match an intent that names one.
        assert!(!dynamic_filter(&[], &[]).matches(&IntentFacts::action("a.ACTION")));
    }

    /// `IntentFilter.matchData`: a filter with no data constraint matches only
    /// an intent with neither a type nor a URI; a scheme filter requires the
    /// scheme; a type filter requires a matching MIME type (with `*` wildcards)
    /// and never matches an intent that carries none.
    #[test]
    fn the_data_and_type_rules_follow_intent_filter_match_data() {
        let mut filter = dynamic_filter(&["a.ACTION"], &[]);
        let mut intent = IntentFacts::action("a.ACTION");
        assert!(filter.matches(&intent), "no data constraint, no data");
        intent.data = Some("https://example.com/path".into());
        assert!(!filter.matches(&intent), "a data URI needs a scheme entry");
        intent.data = None;
        intent.mime_type = Some("text/plain".into());
        assert!(!filter.matches(&intent), "a type needs a type entry");

        filter.schemes = vec!["https".into()];
        intent.mime_type = None;
        intent.data = Some("https://example.com/path".into());
        assert!(filter.matches(&intent));
        intent.data = Some("http://example.com/path".into());
        assert!(!filter.matches(&intent), "another scheme does not match");
        // A scheme filter still matches when the intent also carries a type only
        // if the filter declares that type: `matchData` returns NO_MATCH_DATA
        // for a type with no type entries.
        intent.data = Some("https://example.com/path".into());
        intent.mime_type = Some("text/plain".into());
        assert!(!filter.matches(&intent));

        let mut typed = dynamic_filter(&["a.ACTION"], &[]);
        typed.schemes = vec!["https".into()];
        typed.data_types = vec!["text/*".into()];
        let mut with_type = IntentFacts::action("a.ACTION");
        with_type.data = Some("https://example.com/path".into());
        with_type.mime_type = Some("text/plain".into());
        assert!(typed.matches(&with_type));
        with_type.mime_type = Some("image/png".into());
        assert!(!typed.matches(&with_type));
        // `*/*` is the universal type.
        let mut any = typed.clone();
        any.data_types = vec!["*/*".into()];
        with_type.mime_type = Some("image/png".into());
        assert!(any.matches(&with_type));
    }

    /// Authorities, ports and paths are `IntentFilter.AuthorityEntry` /
    /// `PatternMatcher` matching, in the two pattern kinds Android itself uses
    /// for `<data android:path>` (`literal`/`prefix`).
    #[test]
    fn authorities_ports_and_paths_match_like_intent_filter() {
        let mut filter = dynamic_filter(&["a.ACTION"], &[]);
        filter.schemes = vec!["https".into()];
        filter.authorities = vec![
            DataAuthority {
                host: Some("api.example.com".into()),
                port: 8443,
                wild: false,
            },
            DataAuthority {
                host: Some("*.example.org".into()),
                port: -1,
                wild: true,
            },
        ];
        filter.paths = vec![DataPattern {
            pattern: Some("/v1/".into()),
            kind: 1, // PATTERN_PREFIX
        }];
        let mut intent = IntentFacts::action("a.ACTION");
        intent.data = Some("https://api.example.com:8443/v1/items".into());
        assert!(filter.matches(&intent));
        intent.data = Some("https://api.example.com:9443/v1/items".into());
        assert!(!filter.matches(&intent), "the declared port is required");
        intent.data = Some("https://api.example.com:8443/v2/items".into());
        assert!(!filter.matches(&intent), "the path prefix must match");
        intent.data = Some("https://cdn.example.org/anything".into());
        assert!(!filter.matches(&intent), "the path prefix still applies");
        filter.paths.clear();
        assert!(filter.matches(&intent), "`*.example.org` matches a sub-domain");
        intent.data = Some("https://example.org/anything".into());
        assert!(!filter.matches(&intent), "the bare domain is not a sub-domain");
        // `PATTERN_SIMPLE_GLOB`: `X*` repeats the previous character.
        filter.authorities = vec![DataAuthority {
            host: Some("api.example.com".into()),
            port: -1,
            wild: false,
        }];
        filter.paths = vec![DataPattern {
            pattern: Some("/items/1*".into()),
            kind: 2,
        }];
        intent.data = Some("https://api.example.com/items/111".into());
        assert!(filter.matches(&intent));
        intent.data = Some("https://api.example.com/items/121".into());
        assert!(!filter.matches(&intent));
    }

    /// A package-targeted broadcast reaches only that package's receivers
    /// (`BroadcastQueue` skips every other package), and
    /// `FLAG_RECEIVER_REGISTERED_ONLY` reaches no manifest receiver.
    #[test]
    fn package_targeting_and_registered_only_follow_the_broadcast_queue() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        state.register_receiver_with_filter(
            0x11,
            "com.example.one",
            dynamic_filter(&["a.ACTION"], &[]),
            0x2,
        );
        state.register_receiver_with_filter(
            0x22,
            "com.example.two",
            dynamic_filter(&["a.ACTION"], &[]),
            0x2,
        );
        state.register_receiver_with_filter(
            0x33,
            // A mirrored registration whose caller named no package (the
            // runtime-side registerReceiver) cannot be excluded by a target.
            "",
            dynamic_filter(&["a.ACTION"], &[]),
            0x0,
        );

        let mut targeted = IntentFacts::action("a.ACTION");
        targeted.package = Some("com.example.one".into());
        let count = state
            .broadcast(&targeted, 0, 0, None, &BroadcastSender::system())
            .unwrap();
        let delivered: Vec<u64> = state
            .take_pending_receivers()
            .iter()
            .map(|r| r.receiver)
            .collect();
        assert_eq!(count, 2, "the target package's receiver + the unnamed one");
        assert_eq!(delivered, vec![0x11, 0x33]);
        assert!(
            state.take_pending_manifest_receivers().is_empty(),
            "the fixture's manifest receiver is another package"
        );

        let mut registered_only = IntentFacts::action("dev.acos.fixtures.svcprovider.ECHO");
        registered_only.flags = FLAG_RECEIVER_REGISTERED_ONLY;
        state
            .broadcast(&registered_only, 0, 0, None, &BroadcastSender::system())
            .unwrap();
        assert!(
            state.take_pending_manifest_receivers().is_empty(),
            "REGISTERED_ONLY never instantiates a manifest receiver"
        );
        let plain = IntentFacts::action("dev.acos.fixtures.svcprovider.ECHO");
        state
            .broadcast(&plain, 0, 0, None, &BroadcastSender::system())
            .unwrap();
        assert_eq!(state.take_pending_manifest_receivers().len(), 1);
    }

    /// `FLAG_ACTIVITY_RESET_TASK_IF_NEEDED` (`0x00200000`) is what RefApp's
    /// `LauncherActivity` sets on the `startActivity` that opens `MainActivity`
    /// (`0x10200000` with `NEW_TASK`). AOSP resets the task to its root only
    /// when an existing task is reused for a new root; Raydo's launch is always
    /// that task's root, so the flag has nothing to reset and the launch must
    /// not be refused (measured: the strict set turned RefApp's own onboarding
    /// launch into `UnsupportedOperationException` in `LauncherActivity`).
    #[test]
    fn reset_task_if_needed_is_accepted_and_launches() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let mut intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.MainActivity",
        );
        intent.flags = 0x1020_0000;
        assert_eq!(
            state
                .start_activity(&intent, 0, 0, -1)
                .expect("RESET_TASK_IF_NEEDED launches"),
            START_SUCCESS
        );
        assert_eq!(state.take_pending_launches().len(), 1);
    }

    /// W74-A: the `startActivity*` argument index map, pinned against the
    /// Android 14 `IActivityManager`/`IActivityTaskManager` proxy bytecode
    /// (`.cache/boot/android-34/dex/framework/classes.dex`). The proxy writes
    /// `requestCode` immediately before `startFlags`; the table below is the
    /// reference, and the `raydo_aidl` layout is checked alongside it.
    #[test]
    fn start_activity_argument_indices_match_android_14_aidl() {
        use raydo_aidl::WireOp;
        // (interface, method, intent, resultTo, requestCode, startFlags)
        let expected = [
            ("android.app.IActivityManager", "startActivity", 2, 4, 6, 7),
            (
                "android.app.IActivityManager",
                "startActivityWithFeature",
                3,
                5,
                7,
                8,
            ),
            (
                "android.app.IActivityManager",
                "startActivityAsUser",
                2,
                4,
                6,
                7,
            ),
            (
                "android.app.IActivityTaskManager",
                "startActivity",
                3,
                5,
                7,
                8,
            ),
            (
                "android.app.IActivityTaskManager",
                "startActivityWithFeature",
                4,
                6,
                8,
                9,
            ),
            (
                "android.app.IActivityTaskManager",
                "startActivityAsUser",
                3,
                5,
                7,
                8,
            ),
        ];
        for (interface, method, intent, result_to, request_code, flags) in expected {
            let got = start_activity_args(interface, method).expect("layout");
            assert_eq!(
                (got.intent, got.result_to, got.request_code, got.flags),
                (intent, result_to, request_code, flags),
                "{interface}.{method}"
            );
            // `IActivityTaskManager.startActivityWithFeature` has no proxy in
            // the API-34 framework DEX (only `IActivityManager` has the
            // `*WithFeature` variant), so the table cannot cross-check that one
            // row; its indices still follow the same insertion rule.
            let Some(layout) = raydo_aidl::lookup_by_name(interface, method) else {
                continue;
            };
            assert!(
                matches!(
                    &layout.args[got.intent],
                    WireOp::TypedObject { class, .. } if class == "android.content.Intent"
                ),
                "{interface}.{method}: arg {} is not the Intent",
                got.intent
            );
            assert!(
                matches!(&layout.args[got.result_to], WireOp::Binder { .. }),
                "{interface}.{method}: arg {} is not resultTo",
                got.result_to
            );
            assert_eq!(layout.args[got.request_code], WireOp::I32);
            assert_eq!(layout.args[got.flags], WireOp::I32);
            assert_eq!(
                got.flags,
                got.request_code + 1,
                "requestCode then startFlags"
            );
        }
        assert!(start_activity_args("android.app.IActivityManager", "startService").is_none());
    }

    /// Behavioural pin: `IActivityTaskManager.startActivity` (feature-id layout)
    /// must read requestCode from arg 7, not startFlags/resultWho. A wrong map
    /// would either reject `flags=0x20` (a non-zero startFlags) or record the
    /// wrong request code on the pending launch.
    #[test]
    fn dispatch_start_activity_reads_request_code_and_flags_at_the_atms_indices() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let method = raydo_aidl::lookup_by_name("android.app.IActivityTaskManager", "startActivity")
            .expect("decoded");
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.MainActivity",
        );
        let args = vec![
            Value::Binder(None),                        // 0 caller
            Value::Str(None),                           // 1 callingPackage
            Value::Str(None),                           // 2 callingFeatureId
            Value::TypedObject(intent.to_parcelable()), // 3 Intent
            Value::Str(None),                           // 4 resolvedType
            Value::Binder(None),                        // 5 resultTo
            Value::Str(Some("who".into())),             // 6 resultWho
            Value::Int(42),                             // 7 requestCode
            Value::Int(0),                              // 8 startFlags
            Value::TypedObject(Parcelable::Null),       // 9 profilerInfo
            Value::TypedObject(Parcelable::Null),       // 10 bOptions
        ];
        let result = dispatch(
            &mut state,
            "android.app.IActivityTaskManager",
            method,
            &args,
        )
        .expect("dispatch")
        .expect("handled");
        assert_eq!(result.reply, vec![Value::Int(START_SUCCESS)]);
        let launches = state.take_pending_launches();
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0].request_code, 42);
        assert_eq!(
            launches[0].class,
            "dev.acos.fixtures.svcprovider.MainActivity"
        );
    }

    #[test]
    fn dispatch_resolves_start_service_through_the_decoded_table() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", "startService")
            .expect("decoded");
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.EchoService",
        );
        // startService(IApplicationThread, Intent, resolvedType, fg, callerPkg, callerFeature, userId)
        let args = vec![
            Value::Binder(None),
            Value::TypedObject(intent.to_parcelable()),
            Value::Str(None),
            Value::Bool(false),
            Value::Str(None),
            Value::Str(None),
            Value::Int(0),
        ];
        let result = dispatch(&mut state, "android.app.IActivityManager", method, &args)
            .expect("dispatch")
            .expect("handled");
        assert_eq!(result.reply.len(), 1);
        let component = result.reply[0].as_parcelable().expect("ComponentName");
        assert_eq!(
            component.field(1).and_then(Value::as_str),
            Some("dev.acos.fixtures.svcprovider.EchoService")
        );
    }

    /// METRO5: React Native's dev menu asks this before it opens; an
    /// unsupported answer crashed the app.
    #[test]
    fn no_monkey_drives_a_session() {
        let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", "isUserAMonkey")
            .expect("decoded");
        let mut state = AmsState::new();
        let result = dispatch(&mut state, "android.app.IActivityManager", method, &[])
            .expect("dispatch")
            .expect("handled");
        assert_eq!(result.reply, vec![Value::Bool(false)]);
    }

    /// Wall 5 of the WebView provider load (WV3):
    /// `IActivityManager.addPackageDependency(String)` is AMS surface, not a
    /// WebView hook, so it is pinned twice — against the image's own AIDL
    /// (transaction 96, one `String`, a void reply) and behaviourally through
    /// `dispatch` (the dependency is recorded, the reply carries no exception
    /// word, and the same package recorded twice is still one dependency).
    ///
    /// Fails before the dispatch arm existed: `dispatch` returned `Ok(None)`,
    /// which the service layer turns into
    /// `unsupported Android API: android.app.IActivityManager code 96` — the
    /// exact exception `WebViewFactory.getWebViewContextAndSetProvider` threw.
    #[test]
    fn add_package_dependency_is_recorded_and_replies_void() {
        use raydo_aidl::WireOp;
        let method =
            raydo_aidl::lookup_by_name("android.app.IActivityManager", "addPackageDependency")
                .expect("the table decodes addPackageDependency from the image");
        assert_eq!(
            method.code, 96,
            "IActivityManager.addPackageDependency code"
        );
        assert!(
            !method.oneway,
            "the framework's proxy calls readException() on the reply"
        );
        assert_eq!(
            method.args,
            vec![WireOp::Str16],
            "Android 14 writes one String (the (String, int) overload is newer)"
        );
        assert!(
            method.reply.is_empty(),
            "the reply is writeNoException() and nothing else"
        );

        let mut state = AmsState::new();
        let args = vec![Value::Str(Some("com.android.webview".into()))];
        let result = dispatch(&mut state, "android.app.IActivityManager", &method, &args)
            .expect("dispatch")
            .expect("addPackageDependency is handled, not UNSUPPORTED");
        assert!(
            result.reply.is_empty(),
            "a void method replies with the exception word only, got {:?}",
            result.reply
        );
        assert!(result.deliveries.is_empty());
        assert!(state.package_dependencies.contains("com.android.webview"));

        // Recording twice is the same dependency, not a second entry.
        let again = dispatch(&mut state, "android.app.IActivityManager", &method, &args)
            .expect("dispatch")
            .expect("handled");
        assert!(again.reply.is_empty());
        assert_eq!(state.package_dependencies.len(), 1);

        // An empty name is refused, not recorded: it could never be a package.
        let empty = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &method,
            &[Value::Str(Some(String::new()))],
        );
        assert!(matches!(empty, Err(ServiceError::BadRequest { .. })));
        assert_eq!(state.package_dependencies.len(), 1);
    }

    #[test]
    fn filter_with_scheme_rejects_missing_or_wrong_scheme() {
        let filter = Filter {
            actions: vec!["android.settings.APPLICATION_DETAILS_SETTINGS".into()],
            categories: vec!["android.intent.category.DEFAULT".into()],
            schemes: vec!["package".into()],
            ..Filter::default()
        };
        let missing_data = IntentFacts {
            action: Some("android.settings.APPLICATION_DETAILS_SETTINGS".into()),
            ..Default::default()
        };
        assert!(!filter.matches(&missing_data), "filter with package scheme must reject intent without data URI");

        let wrong_scheme = IntentFacts {
            action: Some("android.settings.APPLICATION_DETAILS_SETTINGS".into()),
            data: Some("https://example.com".into()),
            ..Default::default()
        };
        assert!(!filter.matches(&wrong_scheme));

        let matching = IntentFacts {
            action: Some("android.settings.APPLICATION_DETAILS_SETTINGS".into()),
            data: Some("package:dev.acos.fixtures.settingsprobe".into()),
            ..Default::default()
        };
        assert!(filter.matches(&matching));
    }

    #[test]
    fn bluetooth_request_enable_declines_without_an_activity() {
        let mut ams = AmsState::new();
        let intent = IntentFacts::action(crate::modules::bluetooth::ACTION_REQUEST_ENABLE);
        assert_eq!(
            ams.start_activity(&intent, 0, 0x2001, 7)
                .expect("request enable is answered"),
            crate::ams::START_DECLINED_WITH_RESULT
        );
        assert_eq!(ams.pending_activity_results.len(), 1);
        let pending = &ams.pending_activity_results[0];
        assert_eq!(
            (pending.target, pending.request_code, pending.result_code),
            (0x2001, 7, 0)
        );
        assert!(pending.data.is_none());
        assert!(ams.pending_launches.is_empty());

        let mut no_requester = AmsState::new();
        assert!(matches!(
            no_requester.start_activity(&intent, 0, 0, -1),
            Err(ServiceError::IllegalState { .. })
        ));
        assert!(no_requester.pending_activity_results.is_empty());

        let mut explicit = IntentFacts::explicit("com.example.app", ".Enable");
        explicit.action = Some(crate::modules::bluetooth::ACTION_REQUEST_ENABLE.into());
        assert!(matches!(
            ams.start_activity(&explicit, 0, 0x2002, 8),
            Err(ServiceError::IllegalState { .. })
        ));
    }

    #[test]
    fn start_not_found_is_negative_intent_not_resolved_and_home_resumes_tasks() {
        assert_eq!(START_NOT_FOUND, -91, "ActivityManager.START_INTENT_NOT_RESOLVED");

        let mut ams = AmsState::new();
        ams.manifests.packages.push(PackageRecord {
            package: "dev.raydo.app".into(),
            uid: 10000,
            activities: vec![DeclaredComponent {
                package: "dev.raydo.app".into(),
                class: "dev.raydo.app.MainActivity".into(),
                exported: true,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["android.intent.action.MAIN".into()],
                    categories: vec!["android.intent.category.LAUNCHER".into()],
                    ..Filter::default()
                }],
                permission: None,
            }],
            ..Default::default()
        });
        ams.manifests.packages.push(PackageRecord {
            package: "com.raydo.launcher".into(),
            uid: 10001,
            activities: vec![DeclaredComponent {
                package: "com.raydo.launcher".into(),
                class: "com.raydo.launcher.LauncherActivity".into(),
                exported: true,
                launch_mode: 2, // singleTask
                filters: vec![Filter {
                    actions: vec!["android.intent.action.MAIN".into()],
                    categories: vec![
                        "android.intent.category.HOME".into(),
                        "android.intent.category.DEFAULT".into(),
                    ],
                    ..Filter::default()
                }],
                permission: None,
            }],
            ..Default::default()
        });

        // Register adopted primary activity on tag 0.
        let primary_token = 0x1001u64;
        ams.register_adopted_activity(primary_token, "dev.raydo.app", "dev.raydo.app.MainActivity");

        // Unhandled settings action stays an honest IllegalState -> START_NOT_FOUND.
        let missing_settings = IntentFacts {
            action: Some("android.settings.LOCATION_SOURCE_SETTINGS".into()),
            ..Default::default()
        };
        assert!(matches!(
            ams.start_activity(&missing_settings, 0, 0, 0),
            Err(ServiceError::IllegalState { .. })
        ));

        // First host HOME start creates Launcher in its own task.
        let home_intent = IntentFacts {
            action: Some("android.intent.action.MAIN".into()),
            categories: vec!["android.intent.category.HOME".into()],
            ..Default::default()
        };
        assert_eq!(
            ams.start_activity_from_host(&home_intent, 0x1020_0000, 0, 0)
                .expect("home start"),
            START_SUCCESS
        );
        assert_eq!(ams.tasks.len(), 2);

        // Launcher tapping the already-running primary app with NEW_TASK brings
        // the primary task back to top and queues ResumeActivity instead of
        // spawning a duplicate activity.
        let launch_app = IntentFacts {
            action: Some("android.intent.action.MAIN".into()),
            categories: vec!["android.intent.category.LAUNCHER".into()],
            component: Some(("dev.raydo.app".into(), "dev.raydo.app.MainActivity".into())),
            flags: 0x1000_0000,
            ..Default::default()
        };
        assert_eq!(
            ams.start_activity_with_caller(&launch_app, 0, 0, 0, None, Some(1))
                .expect("bring app to front"),
            START_TASK_TO_FRONT
        );
        assert_eq!(ams.take_pending_resumes(), vec![primary_token]);
        assert_eq!(
            ams.tasks.last().and_then(|t| t.activities.last().copied()),
            Some(primary_token)
        );
    }

    fn ams_method(name: &str) -> MethodInfo {
        MethodInfo {
            code: 0,
            name: name.to_string(),
            signature: String::new(),
            return_type: "V".to_string(),
            oneway: false,
            args: Vec::new(),
            reply: Vec::new(),
            incomplete: None,
        }
    }

    #[test]
    fn partial_parcelled_mime_types_match_like_intent_filter() {
        assert!(mime_matches("image", "image/png"));
        assert!(!mime_matches("image", "video/mp4"));
        assert!(mime_matches("*", "video/mp4"));
        assert!(mime_matches("image/*", "image/png"));
        assert!(mime_matches("image/png", "image/png"));
        assert!(!mime_matches("image/png", "image/jpeg"));
        assert!(mime_matches("image", "*/*"));
        assert!(mime_matches("image/png", "*/*"));
        assert!(mime_matches("image", "image/*"));
        assert!(mime_matches("image/png", "image/*"));
        assert!(!mime_matches("video/mp4", "image/*"));
        assert!(!mime_matches("image", "video/*"));
        assert!(!mime_matches("image", "video/mp4"));
        let filter = ReceiverFilter {
            actions: vec!["dev.raydo.SHARE".into()],
            data_types: vec!["image".into()],
            ..ReceiverFilter::default()
        };
        let png = IntentFacts {
            action: Some("dev.raydo.SHARE".into()),
            mime_type: Some("image/png".into()),
            ..IntentFacts::default()
        };
        let mp4 = IntentFacts {
            mime_type: Some("video/mp4".into()),
            ..png.clone()
        };
        assert!(filter.matches(&png));
        assert!(!filter.matches(&mp4));
        let mut state = AmsState::new();
        state.set_sticky_broadcast(png.clone());
        assert_eq!(state.matching_sticky_broadcasts(&filter), vec![png]);
    }

    #[test]
    fn filter_paths_are_ignored_without_an_authority() {
        let wanted = DataPattern {
            pattern: Some("/wanted".into()),
            kind: 0,
        };
        let no_authority = ReceiverFilter {
            actions: vec!["dev.raydo.VIEW".into()],
            schemes: vec!["https".into()],
            paths: vec![wanted.clone()],
            ..ReceiverFilter::default()
        };
        let other_path = IntentFacts {
            action: Some("dev.raydo.VIEW".into()),
            data: Some("https://example.com/other".into()),
            ..IntentFacts::default()
        };
        assert!(no_authority.matches(&other_path));
        let with_authority = ReceiverFilter {
            authorities: vec![DataAuthority {
                host: Some("example.com".into()),
                port: -1,
                wild: false,
            }],
            ..no_authority
        };
        assert!(!with_authority.matches(&other_path));
        let wanted_path = IntentFacts {
            data: Some("https://example.com/wanted".into()),
            ..other_path
        };
        assert!(with_authority.matches(&wanted_path));
    }

    #[test]
    fn performreceive_sticky_argument_follows_initial_sticky() {
        let mut receiver = PendingReceiver {
            receiver: 7,
            owner_package: "android".into(),
            owner_uid: 1000,
            intent: IntentFacts::action("android.intent.action.BATTERY_CHANGED"),
            sender: BroadcastSender::system(),
            result_code: 0,
            result_data: None,
            result_extras: None,
            ordered: false,
            initial_sticky: true,
        };
        let sticky_word = |receiver: &PendingReceiver| {
            let mut p = receiver.receiver_delivery().expect("delivery").data;
            p.set_data_position(0);
            p.enforce_interface("android.content.IIntentReceiver").expect("token");
            assert_eq!(p.read_int32().expect("intent marker"), 1);
            crate::parcelable::read_payload("android.content.Intent", &mut p).expect("intent");
            assert_eq!(p.read_int32().expect("resultCode"), 0);
            assert_eq!(p.read_string16().expect("data"), None);
            assert_eq!(p.read_int32().expect("extras"), 0);
            assert_eq!(p.read_int32().expect("ordered"), 0);
            let sticky = p.read_int32().expect("sticky");
            assert_eq!(p.read_int32().expect("sendingUser"), 0);
            sticky
        };
        assert_eq!(sticky_word(&receiver), 1);
        receiver.initial_sticky = false;
        assert_eq!(sticky_word(&receiver), 0);
    }

    #[test]
    fn ordered_sticky_broadcast_is_refused_without_touching_sticky_store() {
        let mut state = AmsState::new();
        let mut stored = IntentFacts::action("dev.raydo.STICKY");
        stored.extras.insert("v".into(), Extra::Int(1));
        state.set_sticky_broadcast(stored.clone());
        let mut ordered = IntentFacts::action("dev.raydo.STICKY");
        ordered.extras.insert("v".into(), Extra::Int(2));
        let mut args = vec![Value::Int(0); 13];
        args[1] = Value::TypedObject(ordered.to_parcelable());
        args[3] = Value::Binder(Some(raydo_parcel::BinderId(77)));
        args[11] = Value::Bool(true);
        let err = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("broadcastIntent"),
            &args,
        )
        .expect_err("ordered sticky broadcast must be refused");
        assert!(matches!(err, ServiceError::UnsupportedAndroidApi { .. }));
        let filter = ReceiverFilter {
            actions: vec!["dev.raydo.STICKY".into()],
            ..ReceiverFilter::default()
        };
        assert_eq!(state.matching_sticky_broadcasts(&filter), vec![stored]);
        let mut unordered = IntentFacts::action("dev.raydo.STICKY");
        unordered.extras.insert("v".into(), Extra::Int(3));
        args[1] = Value::TypedObject(unordered.to_parcelable());
        args[3] = Value::Int(0);
        dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("broadcastIntent"),
            &args,
        )
        .expect("unordered sticky broadcast is stored");
        assert_eq!(state.matching_sticky_broadcasts(&filter), vec![unordered]);
    }

    #[test]
    fn guest_cannot_send_or_remove_protected_sticky_broadcasts() {
        let mut state = AmsState::new();
        let mut battery = IntentFacts::action("android.intent.action.BATTERY_CHANGED");
        battery.extras.insert("level".into(), Extra::Int(80));
        state.set_sticky_broadcast(battery.clone());
        let mut forged = IntentFacts::action("android.intent.action.BATTERY_CHANGED");
        forged.extras.insert("level".into(), Extra::Int(1));
        let mut broadcast_args = vec![Value::Int(0); 13];
        broadcast_args[1] = Value::TypedObject(forged.to_parcelable());
        broadcast_args[11] = Value::Bool(true);
        let unbroadcast_args = vec![
            Value::Int(0),
            Value::TypedObject(battery.to_parcelable()),
            Value::Int(0),
        ];
        raydo_parcel::registry::push_calling_identity(10_123, 4242);
        let sent = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("broadcastIntent"),
            &broadcast_args,
        );
        let removed = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("unbroadcastIntent"),
            &unbroadcast_args,
        );
        let _ = raydo_parcel::registry::pop_calling_identity();
        for result in [sent, removed] {
            let err = result.expect_err("protected broadcast must be refused");
            assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
        }
        let filter = ReceiverFilter {
            actions: vec!["android.intent.action.BATTERY_CHANGED".into()],
            ..ReceiverFilter::default()
        };
        assert_eq!(state.matching_sticky_broadcasts(&filter), vec![battery.clone()]);
        assert!(state.pending_receivers.is_empty());
        raydo_parcel::registry::push_calling_identity(crate::permissions::SYSTEM_UID, 1);
        let system = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("unbroadcastIntent"),
            &unbroadcast_args,
        );
        let _ = raydo_parcel::registry::pop_calling_identity();
        system.expect("system uid may remove the sticky");
        assert!(state.matching_sticky_broadcasts(&filter).is_empty());
    }

    #[test]
    fn get_historical_process_exit_reasons_returns_empty_parceled_list() {
        let mut state = AmsState::new();
        let method = MethodInfo {
            code: 221,
            name: "getHistoricalProcessExitReasons".to_string(),
            signature: "(Ljava/lang/String;III)Landroid/content/pm/ParceledListSlice;".to_string(),
            return_type: "Landroid/content/pm/ParceledListSlice;".to_string(),
            oneway: false,
            args: Vec::new(),
            reply: Vec::new(),
            incomplete: None,
        };
        let reply = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &method,
            &[
                Value::Str(Some("com.example.app".into())),
                Value::Int(0),
                Value::Int(10),
                Value::Int(0),
            ],
        )
        .expect("dispatch ok")
        .expect("getHistoricalProcessExitReasons handled");
        assert_eq!(
            reply.reply,
            vec![Value::TypedObject(crate::parcelable::parceled_list_of(
                Vec::new()
            ))]
        );
    }

    #[test]
    fn shared_service_and_receiver_queries_enforce_mime_and_uri_constraints() {
        let mut state = AmsState::new();
        let mut db = ManifestDb::new();
        db.packages.push(PackageRecord {
            package: "dev.raydo.filtertest".into(),
            uid: 10_250,
            activities: vec![],
            services: vec![
                DeclaredComponent {
                    package: "dev.raydo.filtertest".into(),
                    class: "dev.raydo.filtertest.TextService".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.raydo.filtertest.PROCESS".into()],
                        mime_types: vec!["text/plain".into()],
                        ..Filter::default()
                    }],
                    permission: None,
                },
                DeclaredComponent {
                    package: "dev.raydo.filtertest".into(),
                    class: "dev.raydo.filtertest.PlainService".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.raydo.filtertest.PLAIN".into()],
                        ..Filter::default()
                    }],
                    permission: None,
                },
                DeclaredComponent {
                    package: "dev.raydo.filtertest".into(),
                    class: "dev.raydo.filtertest.PathService".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.raydo.filtertest.OPEN".into()],
                        schemes: vec!["https".into()],
                        authorities: vec![DataAuthority {
                            host: Some("api.example.com".into()),
                            port: -1,
                            wild: false,
                        }],
                        paths: vec![DataPattern {
                            pattern: Some("/v1/".into()),
                            kind: 1,
                        }],
                        ..Filter::default()
                    }],
                    permission: None,
                },
            ],
            receivers: vec![
                DeclaredComponent {
                    package: "dev.raydo.filtertest".into(),
                    class: "dev.raydo.filtertest.TextReceiver".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.raydo.filtertest.PROCESS".into()],
                        mime_types: vec!["text/plain".into()],
                        ..Filter::default()
                    }],
                    permission: None,
                },
                DeclaredComponent {
                    package: "dev.raydo.filtertest".into(),
                    class: "dev.raydo.filtertest.PlainReceiver".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.raydo.filtertest.PLAIN".into()],
                        ..Filter::default()
                    }],
                    permission: None,
                },
            ],
            providers: vec![],
            target_sdk: None,
            disabled: Default::default(),
            component_splits: Default::default(),
            component_attribution_tags: Default::default(),
        });
        state.manifests = db;

        let matching_mime = IntentFacts {
            action: Some("dev.raydo.filtertest.PROCESS".into()),
            mime_type: Some("text/plain".into()),
            ..IntentFacts::default()
        };
        assert_eq!(
            state
                .manifests
                .find_service(&matching_mime)
                .map(|c| c.class),
            Some("dev.raydo.filtertest.TextService".into())
        );
        assert_eq!(state.manifests.matching_services(&matching_mime).len(), 1);
        assert_eq!(
            state
                .manifests
                .matching_receivers(&matching_mime)
                .into_iter()
                .map(|c| c.class)
                .collect::<Vec<_>>(),
            vec!["dev.raydo.filtertest.TextReceiver".to_string()]
        );
        assert_eq!(state.manifests.resolve_receivers(&matching_mime).len(), 1);

        let mismatched_mime = IntentFacts {
            action: Some("dev.raydo.filtertest.PROCESS".into()),
            mime_type: Some("image/png".into()),
            ..IntentFacts::default()
        };
        assert!(state.manifests.find_service(&mismatched_mime).is_none());
        assert!(state
            .manifests
            .matching_services(&mismatched_mime)
            .is_empty());
        assert!(state
            .manifests
            .matching_receivers(&mismatched_mime)
            .is_empty());
        assert!(state
            .manifests
            .resolve_receivers(&mismatched_mime)
            .is_empty());
        assert_eq!(state.start_service(&mismatched_mime).unwrap(), None);
        assert!(state.take_spawn_requests().is_empty());

        let uri_without_scheme_filter = IntentFacts {
            action: Some("dev.raydo.filtertest.PLAIN".into()),
            data: Some("https://example.com/item".into()),
            ..IntentFacts::default()
        };
        assert!(state
            .manifests
            .find_service(&uri_without_scheme_filter)
            .is_none());
        assert!(state
            .manifests
            .matching_services(&uri_without_scheme_filter)
            .is_empty());
        assert!(state
            .manifests
            .matching_receivers(&uri_without_scheme_filter)
            .is_empty());

        let https_against_mime_only = IntentFacts {
            action: Some("dev.raydo.filtertest.PROCESS".into()),
            data: Some("https://example.com/item.txt".into()),
            mime_type: Some("text/plain".into()),
            ..IntentFacts::default()
        };
        assert!(state
            .manifests
            .find_service(&https_against_mime_only)
            .is_none());
        assert!(state
            .manifests
            .matching_receivers(&https_against_mime_only)
            .is_empty());

        let content_against_mime_only = IntentFacts {
            action: Some("dev.raydo.filtertest.PROCESS".into()),
            data: Some("content://dev.raydo.provider/doc/1".into()),
            mime_type: Some("text/plain".into()),
            ..IntentFacts::default()
        };
        assert!(state
            .manifests
            .find_service(&content_against_mime_only)
            .is_some());
        assert_eq!(
            state
                .manifests
                .matching_receivers(&content_against_mime_only)
                .len(),
            1
        );

        let path_ok = IntentFacts {
            action: Some("dev.raydo.filtertest.OPEN".into()),
            data: Some("https://api.example.com/v1/items".into()),
            ..IntentFacts::default()
        };
        assert!(state.manifests.find_service(&path_ok).is_some());
        let path_bad = IntentFacts {
            action: Some("dev.raydo.filtertest.OPEN".into()),
            data: Some("https://api.example.com/v2/items".into()),
            ..IntentFacts::default()
        };
        assert!(state.manifests.find_service(&path_bad).is_none());
    }

    #[test]
    fn service_lifecycle_dispatch_uses_resolved_type_when_intent_type_absent() {
        let mut state = AmsState::new();
        let mut db = ManifestDb::new();
        db.packages.push(PackageRecord {
            package: "dev.raydo.resolved".into(),
            uid: 10_251,
            activities: vec![],
            services: vec![DeclaredComponent {
                package: "dev.raydo.resolved".into(),
                class: "dev.raydo.resolved.DocService".into(),
                exported: true,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["dev.raydo.resolved.PROCESS".into()],
                    categories: vec![],
                    schemes: vec![],
                    authorities: vec![],
                    paths: vec![],
                    mime_types: vec!["text/plain".into()],
                    priority: 0,
                }],
                permission: None,
            }],
            receivers: vec![],
            providers: vec![],
            target_sdk: None,
            disabled: Default::default(),
            component_splits: Default::default(),
            component_attribution_tags: Default::default(),
        });
        state.manifests = db;

        let make_intent = |mime: Option<&str>| IntentFacts {
            action: Some("dev.raydo.resolved.PROCESS".into()),
            data: Some("content://dev.raydo.provider/doc/1".into()),
            mime_type: mime.map(str::to_string),
            package: Some("dev.raydo.resolved".into()),
            ..IntentFacts::default()
        };

        let start_method =
            raydo_aidl::lookup_by_name("android.app.IActivityManager", "startService").unwrap();
        let started = dispatch(
            &mut state,
            "android.app.IActivityManager",
            start_method,
            &[
                Value::Binder(None),
                Value::TypedObject(make_intent(None).to_parcelable()),
                Value::Str(Some("text/plain".into())),
                Value::Bool(false),
                Value::Str(Some("dev.raydo.resolved".into())),
                Value::Str(None),
                Value::Int(0),
            ],
        )
        .unwrap()
        .unwrap();
        assert!(!matches!(
            started.reply.first(),
            Some(Value::TypedObject(Parcelable::Null))
        ));

        let explicit_mismatch = dispatch(
            &mut state,
            "android.app.IActivityManager",
            start_method,
            &[
                Value::Binder(None),
                Value::TypedObject(make_intent(Some("image/png")).to_parcelable()),
                Value::Str(Some("text/plain".into())),
                Value::Bool(false),
                Value::Str(Some("dev.raydo.resolved".into())),
                Value::Str(None),
                Value::Int(0),
            ],
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            explicit_mismatch.reply.first(),
            Some(Value::TypedObject(Parcelable::Null))
        ));

        let bind_method =
            raydo_aidl::lookup_by_name("android.app.IActivityManager", "bindService").unwrap();
        let bound = dispatch(
            &mut state,
            "android.app.IActivityManager",
            bind_method,
            &[
                Value::Binder(None),
                Value::Binder(None),
                Value::TypedObject(make_intent(None).to_parcelable()),
                Value::Str(Some("text/plain".into())),
                Value::Binder(Some(raydo_parcel::BinderId(99))),
                Value::Long(1),
                Value::Str(Some("dev.raydo.resolved".into())),
                Value::Int(0),
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(bound.reply, vec![Value::Int(1)]);

        let stop_method =
            raydo_aidl::lookup_by_name("android.app.IActivityManager", "stopService").unwrap();
        let stopped = dispatch(
            &mut state,
            "android.app.IActivityManager",
            stop_method,
            &[
                Value::Binder(None),
                Value::TypedObject(make_intent(None).to_parcelable()),
                Value::Str(Some("text/plain".into())),
                Value::Int(0),
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(stopped.reply, vec![Value::Int(1)]);
    }

    #[test]
    fn scheme_specific_part_is_an_alternative_to_authority() {
        let view = |data: &str| IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some(data.into()),
            ..Default::default()
        };
        let schemes = vec!["https".to_string()];
        let ssp = vec![DataPattern {
            pattern: Some("//example.com/".into()),
            kind: 1,
        }];
        let authorities = vec![DataAuthority {
            host: Some("other.test".into()),
            port: -1,
            wild: false,
        }];
        let check =
            |data: &str| matches_data_parts(&schemes, &[], &ssp, &authorities, &[], &view(data));
        assert!(check("https://example.com/item"));
        assert!(check("https://other.test/foo"));
        assert!(!check("https://nope.test/foo"));

        let package_schemes = vec!["package".to_string()];
        let package_ssp = vec![DataPattern {
            pattern: Some("com.example".into()),
            kind: 0,
        }];
        let check_package = |data: &str| {
            matches_data_parts(&package_schemes, &[], &package_ssp, &[], &[], &view(data))
        };
        assert!(check_package("package:com.example"));
        assert!(!check_package("package:com.other"));
        assert!(check_package("package:com.example#section"));
        assert!(check_package("package:com%2Eexample"));
    }

    #[test]
    fn missing_path_matches_empty_literal_path_only() {
        let view = |data: &str| IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some(data.into()),
            ..Default::default()
        };
        let schemes = vec!["https".to_string()];
        let authorities = vec![DataAuthority {
            host: Some("example.com".into()),
            port: -1,
            wild: false,
        }];
        let literal = |path: &str| {
            vec![DataPattern {
                pattern: Some(path.into()),
                kind: 0,
            }]
        };
        let empty = literal("");
        let slash = literal("/");
        let check = |paths: &[DataPattern], data: &str| {
            matches_data_parts(&schemes, &[], &[], &authorities, paths, &view(data))
        };
        assert!(check(&empty, "https://example.com"));
        assert!(!check(&slash, "https://example.com"));
        assert!(check(&slash, "https://example.com/"));
        assert!(!check(&empty, "https://example.com/"));
    }

    #[test]
    fn parse_intent_data_preserves_host_with_empty_port() {
        let parsed = parse_intent_data("https://shop.example:/promo").expect("parsed");
        assert_eq!(parsed.scheme, "https");
        assert_eq!(parsed.host.as_deref(), Some("shop.example"));
        assert_eq!(parsed.port, -1);
        assert_eq!(parsed.path.as_deref(), Some("/promo"));

        let with_port = parse_intent_data("https://shop.example:8443/promo").expect("with port");
        assert_eq!(with_port.host.as_deref(), Some("shop.example"));
        assert_eq!(with_port.port, 8443);

        let non_numeric = parse_intent_data("https://shop.example:abc/promo").expect("non numeric");
        assert_eq!(non_numeric.host.as_deref(), Some("shop.example:abc"));
        assert_eq!(non_numeric.port, -1);

        let decoded = parse_intent_data("https://shop%2Eexample/promo").expect("decoded host");
        assert_eq!(decoded.host.as_deref(), Some("shop.example"));

        let filter = Filter {
            actions: vec!["android.intent.action.VIEW".into()],
            categories: vec!["android.intent.category.DEFAULT".into()],
            schemes: vec!["https".into()],
            authorities: vec![DataAuthority {
                host: Some("shop.example".into()),
                port: -1,
                wild: false,
            }],
            paths: vec![DataPattern {
                pattern: Some("/promo".into()),
                kind: 0,
            }],
            mime_types: Vec::new(),
            priority: 0,
        };
        let intent = IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some("https://shop.example:/promo".into()),
            ..Default::default()
        };
        assert!(filter.matches(&intent));

        let encoded_intent = IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some("https://shop%2Eexample/promo".into()),
            ..Default::default()
        };
        assert!(filter.matches(&encoded_intent));
        assert_eq!(
            encoded_intent.data.as_deref(),
            Some("https://shop%2Eexample/promo")
        );

        let literal_wild = Filter {
            actions: vec!["android.intent.action.VIEW".into()],
            categories: vec!["android.intent.category.DEFAULT".into()],
            schemes: vec!["https".into()],
            authorities: vec![DataAuthority {
                host: Some("example.com".into()),
                port: -1,
                wild: true,
            }],
            paths: vec![DataPattern {
                pattern: Some("/promo".into()),
                kind: 0,
            }],
            mime_types: Vec::new(),
            priority: 0,
        };
        let prefix_exact_port = Filter {
            actions: vec!["android.intent.action.VIEW".into()],
            categories: vec!["android.intent.category.DEFAULT".into()],
            schemes: vec!["https".into()],
            authorities: vec![DataAuthority {
                host: Some("shop.example.com".into()),
                port: 443,
                wild: false,
            }],
            paths: vec![DataPattern {
                pattern: Some("/".into()),
                kind: 1,
            }],
            mime_types: Vec::new(),
            priority: 0,
        };
        let ranked_intent = IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some("https://shop.example.com:443/promo".into()),
            ..Default::default()
        };
        assert!(literal_wild.specificity(&ranked_intent) > prefix_exact_port.specificity(&ranked_intent));

        let mime_only_with_auth = Filter {
            actions: vec!["android.intent.action.VIEW".into()],
            categories: vec!["android.intent.category.DEFAULT".into()],
            schemes: Vec::new(),
            authorities: vec![DataAuthority {
                host: Some("gallery".into()),
                port: -1,
                wild: false,
            }],
            paths: vec![DataPattern {
                pattern: Some("/photo.png".into()),
                kind: 0,
            }],
            mime_types: vec!["image/png".into()],
            priority: 0,
        };
        let scheme_with_prefix = Filter {
            actions: vec!["android.intent.action.VIEW".into()],
            categories: vec!["android.intent.category.DEFAULT".into()],
            schemes: vec!["content".into()],
            authorities: vec![DataAuthority {
                host: Some("gallery".into()),
                port: -1,
                wild: false,
            }],
            paths: vec![DataPattern {
                pattern: Some("/".into()),
                kind: 1,
            }],
            mime_types: vec!["image/png".into()],
            priority: 0,
        };
        let content_intent = IntentFacts {
            action: Some("android.intent.action.VIEW".into()),
            data: Some("content://gallery/photo.png".into()),
            mime_type: Some("image/png".into()),
            ..Default::default()
        };
        assert_eq!(mime_only_with_auth.specificity(&content_intent), 1);
        assert!(
            scheme_with_prefix.specificity(&content_intent)
                > mime_only_with_auth.specificity(&content_intent)
        );
    }

    #[test]
    fn explicit_component_broadcast_targets_manifest_receiver_only() {
        let mut state = AmsState::new();
        let mut db = ManifestDb::default();
        db.packages.push(PackageRecord {
            package: "dev.raydo.probe".into(),
            uid: 10001,
            activities: vec![],
            services: vec![],
            receivers: vec![DeclaredComponent {
                package: "dev.raydo.probe".into(),
                class: "dev.raydo.probe.AlarmReceiver".into(),
                exported: false,
                launch_mode: 0,
                filters: vec![],
                permission: None,
            }],
            providers: vec![],
            target_sdk: None,
            disabled: Default::default(),
            component_splits: Default::default(),
            component_attribution_tags: Default::default(),
        });
        state.manifests = db;
        state.register_receiver(
            0x77,
            "dev.raydo.probe",
            vec!["android.app.action.NEXT_ALARM_CLOCK_CHANGED".into()],
            vec![],
            0,
        );
        let explicit = IntentFacts::explicit("dev.raydo.probe", "dev.raydo.probe.AlarmReceiver");
        let count = state
            .broadcast(&explicit, 0, 0, None, &BroadcastSender::system())
            .unwrap();
        assert_eq!(count, 1);
        assert!(state.take_pending_receivers().is_empty());
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].class, "dev.raydo.probe.AlarmReceiver");
    }

    fn state_with_uid_grants(grants: &[(i32, &str)]) -> AmsState {
        let mut store = crate::permissions::PermissionStore::default();
        store.set_uid_grants(
            grants
                .iter()
                .map(|(uid, package)| (*uid, (*package).to_string(), Vec::new()))
                .collect(),
        );
        let mut state = AmsState::new();
        state.runtime_permissions = Some(std::sync::Arc::new(std::sync::Mutex::new(store)));
        state
    }

    fn broadcast_args(
        intent: &IntentFacts,
        options: Option<Bundle>,
        sticky: bool,
    ) -> Vec<Value> {
        let mut args = vec![Value::Int(0); 13];
        args[1] = Value::Parcelable(intent.to_parcelable());
        if let Some(options) = options {
            args[9] = Value::Bundle(Some(options));
        }
        args[11] = Value::Bool(sticky);
        args
    }

    fn broadcast_feature_args(
        intent: &IntentFacts,
        options: Option<Bundle>,
        sticky: bool,
    ) -> Vec<Value> {
        let mut args = vec![Value::Int(0); 16];
        args[2] = Value::Parcelable(intent.to_parcelable());
        if let Some(options) = options {
            args[12] = Value::Bundle(Some(options));
        }
        args[14] = Value::Bool(sticky);
        args
    }

    fn intent_sender_args(
        with_feature: bool,
        package: &str,
        request_code: i32,
        flags: i32,
        intent: &IntentFacts,
    ) -> Vec<Value> {
        let base = usize::from(with_feature);
        let mut args = vec![Value::Int(0); 10 + base];
        args[0] = Value::Int(crate::pending_intent::TYPE_BROADCAST);
        args[1] = Value::Str(Some(package.to_string()));
        if with_feature {
            args[2] = Value::Str(None);
        }
        args[2 + base] = Value::Binder(None);
        args[3 + base] = Value::Str(None);
        args[4 + base] = Value::Int(request_code);
        args[5 + base] = Value::List(Some(vec![Value::Parcelable(intent.to_parcelable())]));
        args[6 + base] = Value::StringArray(None);
        args[7 + base] = Value::Int(flags);
        args[8 + base] = Value::Bundle(None);
        args[9 + base] = Value::Int(0);
        args
    }

    fn dispatch_ok(
        state: &mut AmsState,
        method: &str,
        args: &[Value],
    ) -> Vec<Value> {
        dispatch(
            state,
            "android.app.IActivityManager",
            &ams_method(method),
            args,
        )
        .expect("dispatch")
        .expect("handled")
        .reply
    }

    fn reply_binder(reply: &[Value]) -> u64 {
        match reply {
            [Value::Binder(Some(binder))] => binder.0,
            other => panic!("expected one binder, got {other:?}"),
        }
    }

    fn manifest_receiver_state(package: &str, uid: i32, action: &str) -> AmsState {
        let mut state = AmsState::new();
        state.manifests.packages.push(PackageRecord {
            package: package.to_string(),
            uid,
            activities: vec![],
            services: vec![],
            receivers: vec![DeclaredComponent {
                package: package.to_string(),
                class: format!("{package}.Receiver"),
                exported: false,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec![action.to_string()],
                    ..Filter::default()
                }],
                permission: None,
            }],
            providers: vec![],
            target_sdk: None,
            disabled: Default::default(),
            component_splits: Default::default(),
            component_attribution_tags: Default::default(),
        });
        state
    }

    /// Every queued manifest receiver, each one finished so the next one starts.
    fn run_manifest_receivers(state: &mut AmsState) -> Vec<PendingManifestReceiver> {
        let mut all = Vec::new();
        loop {
            let started = state.take_pending_manifest_receivers();
            if started.is_empty() {
                return all;
            }
            for receiver in started {
                raydo_parcel::registry::push_calling_identity(receiver.owner_uid, 1);
                state.finish_receiver(0, 0, None, None, false);
                raydo_parcel::registry::pop_calling_identity();
                all.push(receiver);
            }
        }
    }

    /// `sendBroadcast(intent, receiverPermission)`: only a receiver whose app
    /// holds the permission gets it (`BroadcastSkipPolicy`), for manifest and
    /// dynamic receivers and both `broadcastIntent` argument layouts.
    #[test]
    fn required_receiver_permissions_skip_an_app_without_the_grant() {
        const PERMISSION: &str = "android.permission.INTERNET";
        let mut state = AmsState::new();
        let mut store = crate::permissions::PermissionStore::default();
        store.set_uid_grants(vec![
            (10_300, "app.sender".into(), vec![]),
            (10_301, "app.granted".into(), vec![PERMISSION.into()]),
            (10_302, "app.denied".into(), vec![]),
        ]);
        state.runtime_permissions = Some(std::sync::Arc::new(std::sync::Mutex::new(store)));
        for (package, uid, receiver) in [("app.granted", 10_301, 0x91), ("app.denied", 10_302, 0x92)]
        {
            let mut packages = manifest_receiver_state(package, uid, "perm.ACTION")
                .manifests
                .packages;
            packages[0].receivers[0].exported = true;
            state.manifests.packages.append(&mut packages);
            state.install_accepted_receiver(
                receiver,
                package,
                uid as u32,
                None,
                ReceiverFilter {
                    actions: vec!["perm.ACTION".into()],
                    ..ReceiverFilter::default()
                },
                RECEIVER_EXPORTED,
            );
        }
        let intent = IntentFacts::action("perm.ACTION");
        let mut send = |method: &str, required: Option<Vec<&str>>, sticky: bool| {
            let mut args = if method == "broadcastIntent" {
                broadcast_args(&intent, None, sticky)
            } else {
                broadcast_feature_args(&intent, None, sticky)
            };
            let slot = if method == "broadcastIntent" { 7 } else { 8 };
            args[slot] = Value::StringArray(
                required.map(|names| names.iter().map(|n| Some((*n).to_string())).collect()),
            );
            raydo_parcel::registry::push_calling_identity(10_300, 80);
            let reply = dispatch_ok(&mut state, method, &args);
            raydo_parcel::registry::pop_calling_identity();
            let manifest: Vec<String> = run_manifest_receivers(&mut state)
                .into_iter()
                .map(|r| r.package)
                .collect();
            let dynamic: Vec<u64> = state
                .take_pending_receivers()
                .into_iter()
                .map(|r| r.receiver)
                .collect();
            let missing: Vec<_> = std::mem::take(&mut state.broadcast_skips)
                .into_iter()
                .map(|skip| (skip.receiver_package, skip.permission))
                .collect();
            (reply, manifest, dynamic, missing)
        };
        for method in ["broadcastIntent", "broadcastIntentWithFeature"] {
            for unrestricted in [None, Some(vec![])] {
                let (reply, manifest, dynamic, _) = send(method, unrestricted, false);
                assert_eq!(reply, vec![Value::Int(4)], "{method}");
                assert_eq!(manifest.len() + dynamic.len(), 4, "{method}");
            }
            let (reply, manifest, dynamic, missing) =
                send(method, Some(vec![PERMISSION]), false);
            assert_eq!(reply, vec![Value::Int(2)], "{method}");
            assert_eq!(manifest, ["app.granted"], "{method}");
            assert_eq!(dynamic, [0x91], "{method}");
            let denied = ("app.denied".to_string(), Some(PERMISSION.to_string()));
            assert_eq!(missing, vec![denied.clone(), denied], "{method}");
            // Every permission is required, not any one of them.
            for all in [vec![PERMISSION, "perm.NOBODY_HOLDS"], vec![""]] {
                let (reply, manifest, dynamic, _) = send(method, Some(all), false);
                assert_eq!(reply, vec![Value::Int(0)], "{method}");
                assert!(manifest.is_empty() && dynamic.is_empty(), "{method}");
            }
            // BROADCAST_STICKY_CANT_HAVE_PERMISSION: not stored, not delivered.
            let (reply, manifest, dynamic, _) = send(method, Some(vec![PERMISSION]), true);
            assert_eq!(reply, vec![Value::Int(-1)], "{method}");
            assert!(manifest.is_empty() && dynamic.is_empty(), "{method}");
        }
        assert!(state.sticky_broadcasts.is_empty());
    }

    /// The generated AIDL table puts `requiredPermissions` where the dispatcher
    /// reads it, through the real request encoder and decoder.
    #[test]
    fn required_permissions_argument_slots_match_the_aidl_table() {
        for (method, slot) in [("broadcastIntent", 7), ("broadcastIntentWithFeature", 8)] {
            let info = raydo_aidl::lookup_by_name("android.app.IActivityManager", method)
                .expect("table entry");
            assert!(
                matches!(info.args[slot], raydo_aidl::ir::WireOp::StringArray),
                "{method}: {:?}",
                info.args[slot]
            );
            assert!(
                !matches!(info.args[slot - 1], raydo_aidl::ir::WireOp::StringArray),
                "{method}: requiredPermissions is the first String[]"
            );
        }
    }

    /// Every framework `<protected-broadcast>` is refused for an app sender, for
    /// send, sticky send and sticky removal; the system sender stays allowed.
    #[test]
    fn an_app_cannot_send_framework_protected_broadcasts() {
        let mut actions = vec![
            "android.intent.action.TIMEZONE_CHANGED",
            "android.intent.action.TIME_SET",
            "android.intent.action.LOCALE_CHANGED",
            "android.intent.action.BOOT_COMPLETED",
        ];
        // Only in the image's own list, not in the built-in one.
        if framework_protected_broadcasts().is_ok() {
            actions.extend([
                "android.intent.action.SCREEN_OFF",
                "android.intent.action.PACKAGE_REPLACED",
            ]);
        }
        let mut state = state_with_uid_grants(&[(10_310, "app.sender")]);
        for action in actions {
            let intent = IntentFacts::action(action);
            for (uid, allowed) in [(10_310, false), (crate::permissions::SYSTEM_UID, true)] {
                let calls = [
                    ("broadcastIntent", broadcast_args(&intent, None, false)),
                    ("broadcastIntent", broadcast_args(&intent, None, true)),
                    (
                        "unbroadcastIntent",
                        vec![
                            Value::Int(0),
                            Value::Parcelable(intent.to_parcelable()),
                            Value::Int(0),
                        ],
                    ),
                ];
                for (method, args) in calls {
                    raydo_parcel::registry::push_calling_identity(uid, 81);
                    let result = dispatch(
                        &mut state,
                        "android.app.IActivityManager",
                        &ams_method(method),
                        &args,
                    );
                    raydo_parcel::registry::pop_calling_identity();
                    match result {
                        Ok(_) => assert!(allowed, "{method} {action} from {uid}"),
                        Err(error) => {
                            assert!(!allowed, "{method} {action} from {uid}: {error}");
                            assert_eq!(error.exception_code(), crate::exception::EX_SECURITY);
                        }
                    }
                    if !allowed {
                        assert!(state.sticky_broadcasts.is_empty(), "{method} {action}");
                    }
                }
            }
        }
        // An app's own action is not affected.
        raydo_parcel::registry::push_calling_identity(10_310, 82);
        dispatch_ok(
            &mut state,
            "broadcastIntent",
            &broadcast_args(&IntentFacts::action("app.OWN"), None, false),
        );
        raydo_parcel::registry::pop_calling_identity();
    }

    /// Without the image's list the built-in actions stay refused and the Session
    /// carries one structured warning; with the list there is no warning.
    #[test]
    fn an_unreadable_protected_broadcast_list_is_reported_once_per_session() {
        let missing = std::env::temp_dir().join("raydo-no-such-framework-res.apk");
        let reason = load_protected_broadcasts(Some(missing)).expect_err("no such file");
        assert!(reason.contains("raydo-no-such-framework-res.apk"), "{reason}");
        assert!(load_protected_broadcasts(None).is_err());

        let sender = BroadcastSender {
            uid: 10_310,
            package: "app.sender".into(),
        };
        let state = AmsState::new();
        state.protected_broadcasts.set(Err(reason.clone())).unwrap();
        for action in PROTECTED_BROADCAST_ACTIONS {
            let error = state
                .enforce_protected_broadcast(&IntentFacts::action(*action), &sender)
                .expect_err("a built-in action stays protected");
            assert_eq!(error.exception_code(), crate::exception::EX_SECURITY);
        }
        state
            .enforce_protected_broadcast(&IntentFacts::action("app.OWN"), &sender)
            .unwrap();
        let warning = state.protected_broadcast_warning().expect("a warning");
        assert_eq!(warning["code"], "PROTECTED_BROADCAST_LIST_UNAVAILABLE");
        assert_eq!(warning["reason"], reason);

        static LIST: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
        let list = LIST.get_or_init(|| BTreeSet::from(["image.ONLY".to_string()]));
        let state = AmsState::new();
        assert_eq!(state.protected_broadcast_warning(), None);
        state.protected_broadcasts.set(Ok(list)).unwrap();
        state
            .enforce_protected_broadcast(&IntentFacts::action("image.ONLY"), &sender)
            .expect_err("an action of the image's list is protected");
        assert_eq!(state.protected_broadcast_warning(), None);
    }

    #[test]
    fn broadcast_sender_resolves_from_uid_not_destination_or_ambiguous_package() {
        let mut state = state_with_uid_grants(&[
            (10_110, "real.sender"),
            (10_111, "amb.one"),
            (10_111, "amb.two"),
        ]);
        state.register_receiver_with_filter(
            0x55,
            "dest.pkg",
            ReceiverFilter {
                actions: vec!["a.ACTION".into()],
                ..ReceiverFilter::default()
            },
            0,
        );
        let mut intent = IntentFacts::action("a.ACTION");
        intent.package = Some("dest.pkg".into());
        let args = broadcast_args(&intent, None, false);

        raydo_parcel::registry::push_calling_identity(10_110, 51);
        let reply = dispatch_ok(&mut state, "broadcastIntent", &args);
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(reply, vec![Value::Int(1)]);
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].sender,
            BroadcastSender {
                uid: 10_110,
                package: "real.sender".into(),
            }
        );

        raydo_parcel::registry::push_calling_identity(10_111, 52);
        dispatch_ok(&mut state, "broadcastIntent", &args);
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(
            state.take_pending_receivers()[0].sender,
            BroadcastSender {
                uid: 10_111,
                package: String::new(),
            }
        );

        raydo_parcel::registry::push_calling_identity(10_222, 53);
        dispatch_ok(&mut state, "broadcastIntent", &args);
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(
            state.take_pending_receivers()[0].sender,
            BroadcastSender {
                uid: 10_222,
                package: String::new(),
            }
        );

        raydo_parcel::registry::push_calling_identity(1000, 54);
        dispatch_ok(&mut state, "broadcastIntent", &args);
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(
            state.take_pending_receivers()[0].sender,
            BroadcastSender::system()
        );
    }

    #[test]
    fn a_manifest_receiver_gets_opaque_and_binder_extras_or_a_refusal() {
        let schedule = |extras: &[(&str, Extra)]| {
            let mut state = manifest_receiver_state("dest.pkg", 10_160, "opaque.ACTION");
            let mut intent = IntentFacts::action("opaque.ACTION");
            intent.extras = extras
                .iter()
                .map(|(key, extra)| ((*key).to_string(), extra.clone()))
                .collect();
            state
                .broadcast(&intent, 0, 0, None, &BroadcastSender::system())
                .expect("broadcast");
            let receiver = state.take_pending_manifest_receivers().remove(0);
            let args = crate::host::manifest_schedule_receiver_args(
                &receiver,
                &receiver.intent,
                &Parcelable::Null,
            );
            let thread = "android.app.IApplicationThread";
            let method = raydo_aidl::lookup_by_name(thread, "scheduleReceiver").unwrap();
            crate::codec::build_request(thread, method, &args)
        };
        let mut body = raydo_parcel::Parcel::new();
        body.write_string16("dest.pkg.Choice").unwrap();
        body.write_string16("SECOND").unwrap();
        let body = body.marshall();
        let sent = schedule(&[
            (
                "choice",
                Extra::Parcelable(Parcelable::Opaque {
                    class: "dest.pkg.Choice".into(),
                    body: body.clone(),
                }),
            ),
            (
                "remote",
                Extra::Dynamic(crate::value::DynamicValue::Binder(Some(
                    raydo_parcel::BinderId(31),
                ))),
            ),
        ])
        .expect("scheduleReceiver encodes");
        assert!(sent.marshall().windows(body.len()).any(|w| w == body));
        assert!(sent.binder_ids().contains(&raydo_parcel::BinderId(31)));

        let error = schedule(&[("lost", Extra::Present)]).expect_err("never a null extra");
        assert!(error.to_string().contains("recorded no value"), "{error}");
    }

    #[test]
    fn broadcast_options_share_identity_on_both_wire_layouts() {
        let mut state = manifest_receiver_state("dest.pkg", 10_160, "opt.ACTION");
        let intent = IntentFacts::action("opt.ACTION");
        let mut sharing = Bundle::new();
        sharing.put(
            BROADCAST_OPTION_FLAGS,
            Value::Int(BROADCAST_FLAG_SHARE_IDENTITY),
        );
        let mut other_flags = Bundle::new();
        other_flags.put(BROADCAST_OPTION_FLAGS, Value::Int(1 << 3));

        for with_feature in [false, true] {
            let method = if with_feature {
                "broadcastIntentWithFeature"
            } else {
                "broadcastIntent"
            };
            for (options, expected) in [
                (Some(sharing.clone()), true),
                (Some(other_flags.clone()), false),
                (None, false),
            ] {
                let args = if with_feature {
                    broadcast_feature_args(&intent, options, false)
                } else {
                    broadcast_args(&intent, options, false)
                };
                raydo_parcel::registry::push_calling_identity(1000, 61);
                dispatch_ok(&mut state, method, &args);
                raydo_parcel::registry::pop_calling_identity();
                let manifest = run_manifest_receivers(&mut state);
                assert_eq!(manifest.len(), 1, "{method}");
                assert_eq!(manifest[0].share_identity, expected, "{method}");
                assert_eq!(manifest[0].sender, BroadcastSender::system(), "{method}");
            }
        }

        let sender = BroadcastSender {
            uid: 10_170,
            package: "sender.pkg".into(),
        };
        let mut receiver = PendingManifestReceiver {
            package: "dest.pkg".into(),
            owner_uid: 10_170,
            class: "dest.pkg.Receiver".into(),
            intent: intent.clone(),
            sender: sender.clone(),
            share_identity: true,
            result_code: 0,
            result_data: None,
            result_extras: None,
            ordered: false,
        };
        let args = crate::host::manifest_schedule_receiver_args(
            &receiver,
            &receiver.intent,
            &Parcelable::Null,
        );
        let scheduled =
            IntentFacts::from_parcelable(args[0].as_parcelable().expect("intent arg"));
        assert_eq!(
            scheduled.component,
            Some(("dest.pkg".into(), "dest.pkg.Receiver".into()))
        );
        assert_eq!(args[8], Value::Int(0));
        assert_eq!(args[9], Value::Int(11));
        assert_eq!(args[10], Value::Int(sender.uid as i32));
        assert_eq!(args[11], Value::Str(Some(sender.package.clone())));

        receiver.share_identity = false;
        let hidden = crate::host::manifest_schedule_receiver_args(
            &receiver,
            &receiver.intent,
            &Parcelable::Null,
        );
        assert_eq!(hidden[8], Value::Int(0));
        assert_eq!(hidden[10], Value::Int(-1));
        assert_eq!(hidden[11], Value::Str(None));

        receiver.share_identity = true;
        receiver.sender.package.clear();
        let no_package = crate::host::manifest_schedule_receiver_args(
            &receiver,
            &receiver.intent,
            &Parcelable::Null,
        );
        assert_eq!(no_package[10], Value::Int(sender.uid as i32));
        assert_eq!(no_package[11], Value::Str(None));
    }

    #[test]
    fn pending_intent_creator_validation_uses_uid_grants_or_manifest_fallback() {
        let state = state_with_uid_grants(&[
            (10_120, "app.one"),
            (10_121, "app.two"),
            (10_122, "conflict.pkg"),
            (10_123, "conflict.pkg"),
            (10_124, "shared.one"),
            (10_124, "shared.two"),
            (99_001, "isolated.pkg"),
        ]);
        assert_eq!(
            state
                .sender_for_pending_intent_creator(10_120, "app.one")
                .expect("owner package"),
            BroadcastSender {
                uid: 10_120,
                package: "app.one".into(),
            }
        );
        assert_eq!(
            state
                .sender_for_pending_intent_creator(10_124, "shared.one")
                .expect("shared uid package"),
            BroadcastSender {
                uid: 10_124,
                package: "shared.one".into(),
            }
        );
        assert_eq!(state.sender_for_uid(10_124).package, "");
        for (uid, package) in [
            (10_120, "app.two"),
            (10_122, "conflict.pkg"),
            (99_001, "isolated.pkg"),
            (10_120, ""),
            (10_200, "unknown.pkg"),
        ] {
            let err = state
                .sender_for_pending_intent_creator(uid, package)
                .expect_err("forged or ambiguous creator must fail");
            assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
        }
        for uid in [0, 1000] {
            assert_eq!(
                state
                    .sender_for_pending_intent_creator(uid, "")
                    .expect("system bypass"),
                BroadcastSender::system()
            );
        }

        let mut manifest_state = AmsState::new();
        manifest_state.manifests.packages.push(PackageRecord {
            package: "manifest.pkg".into(),
            uid: 10_130,
            activities: vec![],
            services: vec![],
            receivers: vec![],
            providers: vec![],
            target_sdk: None,
            disabled: Default::default(),
            component_splits: Default::default(),
            component_attribution_tags: Default::default(),
        });
        assert_eq!(
            manifest_state
                .sender_for_pending_intent_creator(10_130, "manifest.pkg")
                .expect("manifest fallback"),
            BroadcastSender {
                uid: 10_130,
                package: "manifest.pkg".into(),
            }
        );
        assert_eq!(
            manifest_state.sender_for_uid(10_130).package,
            "manifest.pkg"
        );
        let err = manifest_state
            .sender_for_pending_intent_creator(10_130, "other.pkg")
            .expect_err("manifest mismatch");
        assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
    }

    #[test]
    fn get_intent_sender_rejects_forged_creator_before_mutating_both_layouts() {
        let mut state = state_with_uid_grants(&[(10_120, "app.one"), (10_121, "app.two")]);
        state.intent_senders.bind_nodes(vec![710, 711]);
        let intent = IntentFacts::action("pi.ACTION");

        raydo_parcel::registry::push_calling_identity(10_120, 71);
        let first = dispatch_ok(
            &mut state,
            "getIntentSender",
            &intent_sender_args(false, "app.one", 9, 0, &intent),
        );
        raydo_parcel::registry::pop_calling_identity();
        let binder = reply_binder(&first);
        assert_eq!(
            state
                .intent_senders
                .record(binder)
                .expect("record")
                .sender,
            BroadcastSender {
                uid: 10_120,
                package: "app.one".into(),
            }
        );

        raydo_parcel::registry::push_calling_identity(10_121, 72);
        let denied = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("getIntentSenderWithFeature"),
            &intent_sender_args(
                true,
                "app.one",
                9,
                crate::pending_intent::FLAG_CANCEL_CURRENT,
                &intent,
            ),
        );
        raydo_parcel::registry::pop_calling_identity();
        let err = denied.expect_err("forged creator");
        assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
        let record = state.intent_senders.record(binder).expect("record kept");
        assert!(!record.cancelled);
        assert_eq!(record.sender.uid, 10_120);
        assert_eq!(state.intent_senders.list().len(), 1);

        raydo_parcel::registry::push_calling_identity(10_121, 73);
        let second = dispatch_ok(
            &mut state,
            "getIntentSenderWithFeature",
            &intent_sender_args(true, "app.two", 9, 0, &intent),
        );
        raydo_parcel::registry::pop_calling_identity();
        let second_binder = reply_binder(&second);
        assert_ne!(second_binder, binder);
        assert_eq!(
            state
                .intent_senders
                .record(second_binder)
                .expect("record")
                .sender,
            BroadcastSender {
                uid: 10_121,
                package: "app.two".into(),
            }
        );
    }

    #[test]
    fn pending_intent_replay_preserves_creator_sender_through_fill_in() {
        let mut state = state_with_uid_grants(&[(10_120, "app.one"), (10_121, "app.two")]);
        state.intent_senders.bind_nodes(vec![720, 721]);
        state.register_receiver_with_filter(
            0x88,
            "dest.pkg",
            ReceiverFilter {
                actions: vec!["pi.ACTION".into()],
                ..ReceiverFilter::default()
            },
            0,
        );
        let intent = IntentFacts::action("pi.ACTION");
        raydo_parcel::registry::push_calling_identity(10_120, 74);
        let binder = reply_binder(&dispatch_ok(
            &mut state,
            "getIntentSender",
            &intent_sender_args(false, "app.one", 3, 0, &intent),
        ));
        raydo_parcel::registry::pop_calling_identity();

        let fill_in = IntentFacts::action("pi.ACTION").with_string_extra("fix", "42");
        raydo_parcel::registry::push_calling_identity(10_121, 75);
        let evidence = state
            .send_pending_intent_with_fill_in(
                binder,
                0,
                crate::pending_intent::FillIn::Intent(&fill_in),
            )
            .expect("send");
        raydo_parcel::registry::pop_calling_identity();
        assert!(evidence.outcome.is_ok(), "{evidence:?}");
        assert_eq!(
            evidence.intent.extras.get("fix"),
            Some(&Extra::String("42".into()))
        );
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].sender,
            BroadcastSender {
                uid: 10_120,
                package: "app.one".into(),
            }
        );
        assert_eq!(
            pending[0].intent.extras.get("fix"),
            Some(&Extra::String("42".into()))
        );
    }

    /// A state with one activity and one service of `app.one`, whose sender
    /// binder for `kind` was created by uid 10120.
    fn send_state(kind: i32, flags: i32, intents: Vec<IntentFacts>) -> (AmsState, u64) {
        let mut state = AmsState::new();
        let component = |class: &str| DeclaredComponent {
            package: "app.one".into(),
            class: class.into(),
            exported: true,
            launch_mode: 0,
            filters: Vec::new(),
            permission: None,
        };
        state.manifests.packages.push(PackageRecord {
            package: "app.one".into(),
            uid: 10_120,
            activities: vec![component("app.one.Main"), component("app.one.Detail")],
            services: vec![component("app.one.Work")],
            receivers: vec![],
            providers: vec![],
            target_sdk: None,
            disabled: Default::default(),
            component_splits: Default::default(),
            component_attribution_tags: Default::default(),
        });
        state.intent_senders.bind_nodes(vec![730]);
        raydo_parcel::registry::push_calling_identity(10_120, 81);
        let binder = state
            .intent_senders
            .get_intent_sender(
                kind,
                "app.one",
                0,
                flags,
                intents,
                Vec::new(),
                None,
                BroadcastSender {
                    uid: 10_120,
                    package: "app.one".into(),
                },
            )
            .expect("getIntentSender")
            .expect("a binder");
        raydo_parcel::registry::pop_calling_identity();
        (state, binder)
    }

    /// `sendIntentSender` arguments, as `PendingIntent.sendAndReturnResult`
    /// writes them.
    fn send_args(
        binder: u64,
        code: i32,
        fill_in: Option<&IntentFacts>,
        finished: u64,
        permission: Option<&str>,
    ) -> Vec<Value> {
        vec![
            Value::Binder(None),
            Value::Binder(Some(raydo_parcel::BinderId(binder))),
            Value::Binder(None),
            Value::Int(code),
            fill_in.map_or(Value::TypedObject(Parcelable::Null), |intent| {
                Value::TypedObject(intent.to_parcelable())
            }),
            Value::Str(None),
            Value::Binder((finished != 0).then_some(raydo_parcel::BinderId(finished))),
            Value::Str(permission.map(str::to_string)),
            Value::Bundle(None),
        ]
    }

    #[test]
    fn send_intent_sender_starts_as_the_creator_and_runs_on_finished() {
        use crate::pending_intent::{FLAG_IMMUTABLE, FLAG_ONE_SHOT, TYPE_ACTIVITY};
        let target = IntentFacts::explicit("app.one", "app.one.Detail");
        let fill_in = IntentFacts::default().with_string_extra("key", "filled");
        for (flags, expected) in [
            (FLAG_ONE_SHOT, Some(Extra::String("filled".into()))),
            (FLAG_ONE_SHOT | FLAG_IMMUTABLE, None),
        ] {
            let (mut state, binder) = send_state(TYPE_ACTIVITY, flags, vec![target.clone()]);
            let args = send_args(binder, 5, Some(&fill_in), 0x99, None);
            raydo_parcel::registry::push_calling_identity(10_121, 82);
            let reply = dispatch_ok(&mut state, "sendIntentSender", &args);
            raydo_parcel::registry::pop_calling_identity();
            assert_eq!(reply, vec![Value::Int(START_SUCCESS)]);
            assert_eq!(state.pending_launches.len(), 1);
            assert_eq!(state.pending_launches[0].launched_from_uid, 10_120);
            assert_eq!(state.pending_launches[0].origin, LaunchOrigin::Host);
            assert_eq!(
                state.pending_launches[0].intent.extras.get("key").cloned(),
                expected
            );
            let finished = state.take_pending_receivers();
            assert_eq!(finished.len(), 1);
            assert_eq!((finished[0].receiver, finished[0].result_code), (0x99, 0));

            let reply = dispatch_ok(&mut state, "sendIntentSender", &args);
            assert_eq!(reply, vec![Value::Int(START_CANCELED)], "one shot");
            assert_eq!(state.pending_launches.len(), 1);
            assert!(state.take_pending_receivers().is_empty());
        }
    }

    #[test]
    fn send_intent_sender_starts_every_activity_and_fills_in_the_last() {
        let (mut state, binder) = send_state(
            crate::pending_intent::TYPE_ACTIVITY,
            0,
            vec![
                IntentFacts::explicit("app.one", "app.one.Main"),
                IntentFacts::explicit("app.one", "app.one.Detail"),
            ],
        );
        let fill_in = IntentFacts::default().with_string_extra("key", "filled");
        let reply = dispatch_ok(
            &mut state,
            "sendIntentSender",
            &send_args(binder, 0, Some(&fill_in), 0, None),
        );
        assert_eq!(reply, vec![Value::Int(START_SUCCESS)]);
        let launches = &state.pending_launches;
        assert_eq!(launches.len(), 2);
        assert_eq!(launches[0].class, "app.one.Main");
        assert!(launches[0].intent.extras.is_empty());
        assert_eq!(launches[1].class, "app.one.Detail");
        assert!(launches[1].intent.extras.contains_key("key"));
        assert_eq!(launches[1].result_to, launches[0].token);
    }

    #[test]
    fn send_intent_sender_delivers_broadcasts_and_services() {
        use crate::pending_intent::{TYPE_BROADCAST, TYPE_SERVICE};
        let action = IntentFacts::action("pi.ACTION");
        let (mut state, binder) = send_state(TYPE_BROADCAST, 0, vec![action.clone()]);
        let reply = dispatch_ok(&mut state, "sendIntentSender", &send_args(binder, 7, None, 0x99, None));
        assert_eq!(reply, vec![Value::Int(START_SUCCESS)]);
        let finished = state.take_pending_receivers();
        assert_eq!(finished.len(), 1, "no receiver: only OnFinished runs");
        assert_eq!((finished[0].receiver, finished[0].result_code), (0x99, 7));

        state.register_receiver_with_filter(0x88, "dest.pkg", actions_filter(&["pi.ACTION"]), 2);
        state.receivers[0].uid = 10_130;
        dispatch_ok(&mut state, "sendIntentSender", &send_args(binder, 7, None, 0, None));
        let delivered = state.take_pending_receivers();
        assert_eq!(delivered.len(), 1);
        assert_eq!((delivered[0].receiver, delivered[0].result_code), (0x88, 7));
        assert_eq!(delivered[0].sender.uid, 10_120);

        let reply = dispatch_ok(
            &mut state,
            "sendIntentSender",
            &send_args(binder, 7, None, 0x99, Some("app.permission.NOT_HELD")),
        );
        assert_eq!(reply, vec![Value::Int(START_SUCCESS)]);
        let finished = state.take_pending_receivers();
        assert_eq!(finished.len(), 1, "only OnFinished runs when the receiver lacks permission");
        assert_eq!((finished[0].receiver, finished[0].result_code), (0x99, 7));

        let work = IntentFacts::explicit("app.one", "app.one.Work");
        let (mut state, binder) = send_state(TYPE_SERVICE, 0, vec![work]);
        let reply = dispatch_ok(&mut state, "sendIntentSender", &send_args(binder, 0, None, 0, None));
        assert_eq!(reply, vec![Value::Int(START_SUCCESS)]);
        assert!(state.services["app.one/app.one.Work"].started);
    }

    #[test]
    fn send_intent_sender_serves_create_pending_result_and_refuses_unknown_sender() {
        let result = crate::pending_intent::TYPE_ACTIVITY_RESULT;
        let (mut state, binder) = send_state(result, 0, vec![IntentFacts::default()]);
        let reply = dispatch_ok(
            &mut state,
            "sendIntentSender",
            &send_args(binder, 0, None, 0, None),
        );
        assert_eq!(reply, vec![Value::Int(START_SUCCESS)]);
        assert_eq!(state.pending_activity_results.len(), 1);
        let refused = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("sendIntentSender"),
            &send_args(0x1234, 0, None, 0, None),
        );
        match refused {
            Err(ServiceError::UnsupportedAndroidApi { method, .. }) => {
                assert!(method.contains("did not create"), "{method}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn protected_broadcast_uses_explicit_sender_for_state_and_host_wrappers() {
        let intent = IntentFacts::action("android.intent.action.BATTERY_CHANGED");
        let forged = BroadcastSender {
            uid: 10_140,
            package: "app.sender".into(),
        };
        let mut state = AmsState::new();
        let err = state
            .broadcast(&intent, 0, 0, None, &forged)
            .expect_err("non-system protected broadcast");
        assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
        assert!(state
            .broadcast(&intent, 0, 0, None, &BroadcastSender::system())
            .is_ok());

        let mut host = crate::ServiceHost::new();
        crate::registry::install(&mut host);
        assert_eq!(host.broadcast_intent(&intent).expect("system wrapper"), 0);
        let err = host
            .broadcast_from(&forged, &intent)
            .expect_err("restricted module sender");
        assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);

        let mut protected_state = state_with_uid_grants(&[(10_140, "app.sender")]);
        protected_state.set_sticky_broadcast(intent.clone());
        let unbroadcast_args = vec![
            Value::Int(0),
            Value::Parcelable(intent.to_parcelable()),
            Value::Int(0),
        ];
        raydo_parcel::registry::push_calling_identity(10_140, 76);
        let err = dispatch(
            &mut protected_state,
            "android.app.IActivityManager",
            &ams_method("unbroadcastIntent"),
            &unbroadcast_args,
        )
        .expect_err("non-system removal");
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
        let mut filter = ReceiverFilter::default();
        filter.actions.push("android.intent.action.BATTERY_CHANGED".into());
        assert_eq!(
            protected_state.matching_sticky_broadcasts(&filter),
            vec![intent.clone()]
        );
    }

    #[test]
    fn sticky_replay_keeps_original_sender_and_dynamic_wire_user_zero() {
        let mut state = state_with_uid_grants(&[(10_150, "sticky.app"), (10_151, "sticky.receiver")]);
        let mut sticky = IntentFacts::action("sticky.ACTION");
        sticky.extras.insert("v".into(), Extra::Int(1));
        raydo_parcel::registry::push_calling_identity(10_150, 81);
        dispatch_ok(
            &mut state,
            "broadcastIntent",
            &broadcast_args(&sticky, None, true),
        );
        raydo_parcel::registry::pop_calling_identity();
        let filter = ReceiverFilter {
            actions: vec!["sticky.ACTION".into()],
            ..ReceiverFilter::default()
        };
        let records = state.matching_sticky_broadcast_records(&filter);
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].sender,
            BroadcastSender {
                uid: 10_150,
                package: "sticky.app".into(),
            }
        );

        let mut register_args = vec![Value::Int(0); 7];
        register_args[1] = Value::Str(Some("sticky.receiver".into()));
        register_args[2] = Value::Binder(Some(raydo_parcel::BinderId(0x999)));
        register_args[3] = Value::Parcelable(Parcelable::ordered(
            "android.content.IntentFilter",
            vec![Value::StringArray(Some(vec![Some("sticky.ACTION".into())]))],
        ));
        register_args[6] = Value::Int(0);
        raydo_parcel::registry::push_calling_identity(10_151, 82);
        dispatch_ok(&mut state, "registerReceiver", &register_args);
        raydo_parcel::registry::pop_calling_identity();
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].initial_sticky);
        assert_eq!(
            pending[0].sender,
            BroadcastSender {
                uid: 10_150,
                package: "sticky.app".into(),
            }
        );

        let mut parcel = pending[0].receiver_delivery().expect("delivery").data;
        parcel.set_data_position(0);
        parcel
            .enforce_interface("android.content.IIntentReceiver")
            .expect("token");
        assert_eq!(parcel.read_int32().expect("intent marker"), 1);
        crate::parcelable::read_payload("android.content.Intent", &mut parcel).expect("intent");
        parcel.read_int32().expect("result code");
        parcel.read_string16().expect("result data");
        parcel.read_int32().expect("extras");
        parcel.read_int32().expect("ordered");
        assert_eq!(parcel.read_int32().expect("sticky"), 1);
        assert_eq!(parcel.read_int32().expect("sendingUser"), 0);
    }

    fn state_with_uid_grant_sets(grants: &[(i32, &str, &[&str])]) -> AmsState {
        let mut store = crate::permissions::PermissionStore::default();
        store.set_uid_grants(
            grants
                .iter()
                .map(|(uid, package, permissions)| {
                    (
                        *uid,
                        (*package).to_string(),
                        permissions.iter().map(|p| (*p).to_string()).collect(),
                    )
                })
                .collect(),
        );
        let mut state = AmsState::new();
        state.runtime_permissions = Some(std::sync::Arc::new(std::sync::Mutex::new(store)));
        state
    }

    fn actions_filter(actions: &[&str]) -> ReceiverFilter {
        ReceiverFilter {
            actions: actions.iter().map(|a| (*a).to_string()).collect(),
            ..ReceiverFilter::default()
        }
    }

    fn parcelable_filter(actions: &[&str]) -> Parcelable {
        Parcelable::ordered(
            "android.content.IntentFilter",
            vec![Value::StringArray(Some(
                actions.iter().map(|a| Some((*a).to_string())).collect(),
            ))],
        )
    }

    fn xml_attr(name: &str, value: raydo_apk::TypedValue) -> raydo_apk::XmlAttribute {
        raydo_apk::XmlAttribute {
            namespace: Some("http://schemas.android.com/apk/res/android".into()),
            name: name.into(),
            raw_value: None,
            value,
            resource_id: None,
            name_index: 0,
        }
    }

    fn xml_node(
        name: &str,
        attributes: Vec<raydo_apk::XmlAttribute>,
        children: Vec<raydo_apk::XmlNode>,
    ) -> raydo_apk::XmlNode {
        raydo_apk::XmlNode {
            namespace: None,
            name: name.into(),
            line: 0,
            attributes,
            children,
        }
    }

    fn manifest_with_receivers(
        package: &str,
        target_sdk: u32,
        app_permission: Option<&str>,
        receivers: Vec<(Vec<raydo_apk::XmlAttribute>, &str)>,
    ) -> raydo_apk::manifest::Manifest {
        let filter = |action: &str| {
            vec![xml_node(
                "intent-filter",
                vec![],
                vec![xml_node(
                    "action",
                    vec![xml_attr("name", raydo_apk::TypedValue::String(action.into()))],
                    vec![],
                )],
            )]
        };
        let receiver_nodes = receivers
            .into_iter()
            .enumerate()
            .map(|(index, (mut attrs, action))| {
                attrs.push(xml_attr(
                    "name",
                    raydo_apk::TypedValue::String(format!(".Receiver{index}")),
                ));
                xml_node("receiver", attrs, filter(action))
            })
            .collect();
        let mut app_attrs = vec![];
        if let Some(permission) = app_permission {
            app_attrs.push(xml_attr(
                "permission",
                raydo_apk::TypedValue::String(permission.into()),
            ));
        }
        let root = xml_node(
            "manifest",
            vec![xml_attr(
                "package",
                raydo_apk::TypedValue::String(package.into()),
            )],
            vec![
                xml_node(
                    "uses-sdk",
                    vec![xml_attr(
                        "targetSdkVersion",
                        raydo_apk::TypedValue::IntDec(target_sdk as i32),
                    )],
                    vec![],
                ),
                xml_node(
                    "application",
                    app_attrs,
                    receiver_nodes,
                ),
            ],
        );
        let document = raydo_apk::XmlDocument {
            strings: Vec::new(),
            resource_ids: Vec::new(),
            root,
        };
        raydo_apk::manifest::Manifest::parse(&document).expect("manifest")
    }

    #[test]
    fn dynamic_registration_validates_package_flags_and_target_sdk() {
        let mut state = state_with_uid_grant_sets(&[
            (10_200, "dev.app.target34", &[]),
            (10_201, "dev.app.target33", &[]),
            (10_202, "dev.app.unknown", &[]),
        ]);
        state.manifests.packages.push(PackageRecord {
            package: "dev.app.target34".into(),
            uid: 10_200,
            target_sdk: Some(34),
            ..PackageRecord::default()
        });
        state.manifests.packages.push(PackageRecord {
            package: "dev.app.target33".into(),
            uid: 10_201,
            target_sdk: Some(33),
            ..PackageRecord::default()
        });

        let register = |state: &mut AmsState,
                        receiver: u64,
                        package: &str,
                        uid: u32,
                        flags: i32,
                        actions: &[&str]| {
            state.install_dynamic_receiver(
                receiver,
                package,
                uid,
                Some("".into()),
                actions_filter(actions),
                flags,
            )
        };

        assert!(register(
            &mut state,
            0x101,
            "dev.app.target34",
            10_200,
            RECEIVER_EXPORTED,
            &["dev.ACTION"],
        )
        .is_ok());
        let stored = state.receivers.last().expect("receiver stored");
        assert_eq!(stored.receiver, 0x101);
        assert_eq!(stored.package, "dev.app.target34");
        assert_eq!(stored.uid, 10_200);
        assert_eq!(stored.required_permission, None);
        assert_eq!(stored.flags, RECEIVER_EXPORTED);

        for (package, uid) in [
            ("dev.other", 10_200),
            ("", 10_200),
            ("dev.app.target34", 90_001),
            ("dev.app.target34", 99_001),
        ] {
            let err = register(
                &mut state,
                0x102,
                package,
                uid,
                RECEIVER_EXPORTED,
                &["dev.ACTION"],
            )
            .expect_err("invalid registration");
            assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
        }

        let err = register(
            &mut state,
            0x102,
            "dev.app.target34",
            10_200,
            RECEIVER_EXPORTED | RECEIVER_NOT_EXPORTED,
            &["dev.ACTION"],
        )
        .expect_err("conflicting export flags");
        assert_eq!(err.exception_code(), crate::exception::EX_ILLEGAL_ARGUMENT);

        let err = register(
            &mut state,
            0x102,
            "dev.app.target34",
            10_200,
            RECEIVER_NOT_EXPORTED | RECEIVER_VISIBLE_TO_INSTANT_APPS,
            &["dev.ACTION"],
        )
        .expect_err("visible private receiver");
        assert_eq!(err.exception_code(), crate::exception::EX_ILLEGAL_ARGUMENT);

        assert!(register(
            &mut state,
            0x103,
            "dev.app.target33",
            10_201,
            RECEIVER_NOT_EXPORTED | RECEIVER_VISIBLE_TO_INSTANT_APPS,
            &["dev.ACTION"],
        )
        .is_ok());

        let protected = framework_protected_broadcasts().expect("framework protected broadcasts");
        assert!(protected.contains("android.intent.action.BATTERY_CHANGED"));
        assert!(!protected.contains("dev.ACTION"));
        for actions in [
            vec!["dev.ACTION"],
            vec!["android.intent.action.BATTERY_CHANGED", "dev.ACTION"],
        ] {
            let err = register(
                &mut state,
                0x104,
                "dev.app.target34",
                10_200,
                0,
                &actions,
            )
            .expect_err("target 34 missing export flag");
            assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
        }
        assert!(register(
            &mut state,
            0x108,
            "dev.app.target34",
            10_200,
            0,
            &[],
        )
        .is_ok());
        assert!(register(
            &mut state,
            0x105,
            "dev.app.target34",
            10_200,
            0,
            &["android.intent.action.BATTERY_CHANGED"],
        )
        .is_ok());
        assert!(receiver_exported(
            state.receivers.last().expect("receiver").flags
        ));
        assert!(register(
            &mut state,
            0x106,
            "dev.app.target33",
            10_201,
            0,
            &["dev.ACTION"],
        )
        .is_ok());
        assert!(receiver_exported(
            state.receivers.last().expect("receiver").flags
        ));
        assert!(register(
            &mut state,
            0x107,
            "dev.app.unknown",
            10_202,
            0,
            &["dev.ACTION"],
        )
        .is_ok());

        state.set_sticky_broadcast(IntentFacts::action("dev.ACTION"));
        let receivers_before = state.receivers.len();
        let pending_before = state.pending_receivers.len();
        let sticky = register(&mut state, 0, "dev.app.target34", 10_200, 0, &["dev.ACTION"])
            .expect("null sticky query without flags");
        assert_eq!(sticky.map(|intent| intent.action), Some(Some("dev.ACTION".into())));
        assert_eq!(state.receivers.len(), receivers_before);
        assert_eq!(state.pending_receivers.len(), pending_before);
    }

    #[test]
    fn manifest_receiver_policy_enforces_inherited_override_export_and_owner() {
        let manifest = manifest_with_receivers(
            "dev.receiver",
            34,
            Some("dev.receiver.permission.APP"),
            vec![
                (
                    vec![xml_attr(
                        "exported",
                        raydo_apk::TypedValue::Boolean(true),
                    )],
                    "test.ACTION",
                ),
                (
                    vec![
                        xml_attr("exported", raydo_apk::TypedValue::Boolean(true)),
                        xml_attr(
                            "permission",
                            raydo_apk::TypedValue::String("dev.receiver.permission.OWN".into()),
                        ),
                    ],
                    "test.ACTION",
                ),
                (
                    vec![
                        xml_attr("exported", raydo_apk::TypedValue::Boolean(true)),
                        xml_attr(
                            "permission",
                            raydo_apk::TypedValue::String(String::new()),
                        ),
                    ],
                    "test.ACTION",
                ),
                (
                    vec![
                        xml_attr(
                            "exported",
                            raydo_apk::TypedValue::Boolean(false),
                        ),
                        xml_attr(
                            "permission",
                            raydo_apk::TypedValue::String(String::new()),
                        ),
                    ],
                    "test.ACTION",
                ),
            ],
        );
        let record = PackageRecord::from_manifest(&manifest, 10_300);
        assert_eq!(
            record.receivers[0].permission.as_deref(),
            Some("dev.receiver.permission.APP")
        );
        assert_eq!(
            record.receivers[1].permission.as_deref(),
            Some("dev.receiver.permission.OWN")
        );
        assert_eq!(record.receivers[2].permission, None);
        assert_eq!(record.receivers[3].permission, None);
        assert_eq!(record.receivers.len(), 4);

        let mut state = state_with_uid_grant_sets(&[
            (10_310, "dev.sender", &["dev.receiver.permission.OWN"]),
            (10_311, "dev.nogrant", &[]),
        ]);
        state.manifests.packages.push(record);
        let intent = IntentFacts {
            action: Some("test.ACTION".into()),
            flags: FLAG_RECEIVER_INCLUDE_BACKGROUND,
            ..IntentFacts::default()
        }
        .with_string_extra("secret", "do-not-log");
        let sender = |uid: u32, package: &str| BroadcastSender {
            uid,
            package: package.into(),
        };

        let count = state
            .broadcast(
                &intent,
                0,
                0,
                None,
                &sender(10_310, "dev.sender"),
            )
            .unwrap();
        assert_eq!(count, 2);
        let pending = run_manifest_receivers(&mut state);
        assert_eq!(pending.len(), 2);
        assert!(state.broadcast_skips.len() == 2);
        let skips = std::mem::take(&mut state.broadcast_skips);
        assert_eq!(skips[0].action.as_deref(), Some("test.ACTION"));
        assert_eq!(skips[0].sender_uid, 10_310);
        assert_eq!(skips[0].receiver_uid, Some(10_300));
        assert_eq!(skips[0].receiver_package, "dev.receiver");
        assert_eq!(
            skips[0].permission.as_deref(),
            Some("dev.receiver.permission.APP")
        );
        assert!(skips[0].reason.contains("dev.receiver.permission.APP"));
        assert_eq!(skips[1].reason, "not exported");
        assert_eq!(skips[1].receiver_class.as_deref(), Some("dev.receiver.Receiver3"));
        assert!(!format!("{skips:?}").contains("do-not-log"));
        assert_eq!(pending[0].class, "dev.receiver.Receiver1");
        assert_eq!(pending[1].class, "dev.receiver.Receiver2");

        run_manifest_receivers(&mut state);
        state.broadcast_skips.clear();
        let count = state
            .broadcast(&intent, 0, 0, None, &sender(10_300, "dev.receiver"))
            .unwrap();
        let pending = run_manifest_receivers(&mut state);
        assert_eq!(count, 3);
        assert_eq!(
            pending.iter().map(|r| r.class.as_str()).collect::<Vec<_>>(),
            vec![
                "dev.receiver.Receiver0",
                "dev.receiver.Receiver1",
                "dev.receiver.Receiver2"
            ]
        );
        assert_eq!(
            state.broadcast_skips.last().map(|skip| skip.reason.as_str()),
            Some("implicit broadcast to non-exported receiver")
        );

        state.broadcast_skips.clear();
        let count = state
            .broadcast(&intent, 0, 0, None, &BroadcastSender::system())
            .unwrap();
        assert_eq!(count, 4);
        run_manifest_receivers(&mut state);
        assert!(state.broadcast_skips.is_empty());

        state.broadcast_skips.clear();
        let count = state
            .broadcast(&intent, 0, 0, None, &sender(0, ""))
            .unwrap();
        assert_eq!(count, 4);
        run_manifest_receivers(&mut state);

        state.broadcast_skips.clear();
        let count = state
            .broadcast(&intent, 0, 0, None, &sender(90_001, ""))
            .unwrap();
        assert_eq!(count, 0);
        assert!(run_manifest_receivers(&mut state).is_empty());
        assert!(state
            .broadcast_skips
            .iter()
            .all(|skip| skip.reason == "isolated sender"));

        state.broadcast_skips.clear();
        let count = state
            .broadcast(&intent, 0, 0, None, &sender(10_311, "dev.nogrant"))
            .unwrap();
        assert_eq!(count, 1);
        let pending = run_manifest_receivers(&mut state);
        assert_eq!(pending[0].class, "dev.receiver.Receiver2");
    }

    #[test]
    fn dynamic_policy_checks_permission_export_sticky_identity_and_revocation() {
        let mut state = state_with_uid_grant_sets(&[
            (10_400, "dev.dyn", &[]),
            (
                10_401,
                "dev.sender",
                &["com.raydo.permission.SEND"],
            ),
            (10_402, "dev.nogrant", &[]),
        ]);
        let install = |state: &mut AmsState,
                       receiver: u64,
                       permission: Option<&str>,
                       flags: i32,
                       actions: &[&str]| {
            state.install_dynamic_receiver(
                receiver,
                "dev.dyn",
                10_400,
                permission.map(str::to_string),
                actions_filter(actions),
                flags,
            )
        };
        install(
            &mut state,
            0x401,
            Some("com.raydo.permission.SEND"),
            RECEIVER_EXPORTED,
            &["dyn.ACTION"],
        )
        .expect("r1");
        install(
            &mut state,
            0x402,
            None,
            RECEIVER_NOT_EXPORTED,
            &["dyn.ACTION"],
        )
        .expect("r2");
        install(&mut state, 0x403, None, 0, &["legacy.ACTION"]).expect("r3");
        let constructor = |uid: u32, package: &str| BroadcastSender {
            uid,
            package: package.into(),
        };
        let dyn_intent = IntentFacts::action("dyn.ACTION");

        let count = state
            .broadcast(
                &dyn_intent,
                0,
                0,
                None,
                &constructor(10_401, "dev.sender"),
            )
            .unwrap();
        assert_eq!(count, 1);
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].receiver, 0x401);
        let skips = std::mem::take(&mut state.broadcast_skips);
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].reason, "not exported");
        assert_eq!(skips[0].sender_uid, 10_401);
        assert_eq!(skips[0].receiver_uid, Some(10_400));
        assert_eq!(skips[0].receiver_package, "dev.dyn");
        assert_eq!(skips[0].permission, None);

        let secret = IntentFacts::action("dyn.ACTION").with_string_extra("secret", "hidden");
        let count = state
            .broadcast(
                &secret,
                0,
                0,
                None,
                &constructor(10_402, "dev.nogrant"),
            )
            .unwrap();
        assert_eq!(count, 0);
        assert!(state.take_pending_receivers().is_empty());
        let skips = std::mem::take(&mut state.broadcast_skips);
        assert_eq!(skips.len(), 2);
        assert_eq!(skips[0].reason, "required sender permission");
        assert_eq!(
            skips[0].permission.as_deref(),
            Some("com.raydo.permission.SEND")
        );
        assert_eq!(skips[1].reason, "not exported");
        assert!(!format!("{skips:?}").contains("hidden"));

        let count = state
            .broadcast(
                &dyn_intent,
                0,
                0,
                None,
                &constructor(10_400, "dev.dyn"),
            )
            .unwrap();
        assert_eq!(count, 1);
        let pending = state.take_pending_receivers();
        assert_eq!(pending[0].receiver, 0x402);
        let skips = std::mem::take(&mut state.broadcast_skips);
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].reason, "required sender permission");
        assert_eq!(skips[0].sender_uid, 10_400);

        for sender in [
            BroadcastSender::system(),
            constructor(0, ""),
        ] {
            let count = state
                .broadcast(&dyn_intent, 0, 0, None, &sender)
                .unwrap();
            assert_eq!(count, 2);
            let pending = state.take_pending_receivers();
            assert_eq!(
                pending.iter().map(|p| p.receiver).collect::<Vec<_>>(),
                vec![0x401, 0x402]
            );
            assert!(state.broadcast_skips.is_empty());
        }

        let count = state
            .broadcast(
                &dyn_intent,
                0,
                0,
                None,
                &constructor(90_001, "isolated"),
            )
            .unwrap();
        assert_eq!(count, 0);
        assert!(state.take_pending_receivers().is_empty());
        let skips = std::mem::take(&mut state.broadcast_skips);
        assert_eq!(skips.len(), 2);
        assert_eq!(skips[0].sender_uid, 90_001);
        assert_eq!(skips[1].reason, "isolated sender");

        let count = state
            .broadcast(
                &IntentFacts::action("legacy.ACTION"),
                0,
                0,
                None,
                &constructor(10_402, "dev.nogrant"),
            )
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x403);

        let sender = constructor(10_401, "dev.sender");
        state.set_sticky_broadcast_with_sender(IntentFacts::action("sticky.SEND"), sender.clone());
        let reply = install(
            &mut state,
            0x404,
            Some("com.raydo.permission.SEND"),
            RECEIVER_EXPORTED,
            &["sticky.SEND"],
        )
        .expect("r4")
        .expect("sticky returned");
        assert_eq!(reply.action.as_deref(), Some("sticky.SEND"));
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].initial_sticky);
        assert_eq!(pending[0].receiver, 0x404);
        assert_eq!(pending[0].sender.uid, 10_401);

        state.set_sticky_broadcast_with_sender(
            IntentFacts::action("sticky.PRIVATE"),
            sender.clone(),
        );
        let reply = install(
            &mut state,
            0x405,
            None,
            RECEIVER_NOT_EXPORTED,
            &["sticky.PRIVATE"],
        )
        .expect("r5");
        assert_eq!(reply, None);
        assert!(state.take_pending_receivers().is_empty());
        let skips = std::mem::take(&mut state.broadcast_skips);
        assert_eq!(skips.len(), 1);
        assert_eq!(skips[0].reason, "not exported");
        assert_eq!(skips[0].sender_uid, 10_401);
        assert!(state.receivers.iter().any(|r| r.receiver == 0x405));

        state.set_sticky_broadcast_with_sender(
            IntentFacts::action("sticky.OWN"),
            constructor(10_400, "dev.dyn"),
        );
        let reply = install(
            &mut state,
            0x406,
            None,
            RECEIVER_NOT_EXPORTED,
            &["sticky.OWN"],
        )
        .expect("r6")
        .expect("same-app sticky returned");
        assert_eq!(reply.action.as_deref(), Some("sticky.OWN"));
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 1);
        assert!(pending[0].initial_sticky);
        assert_eq!(pending[0].sender.uid, 10_400);

        state.set_sticky_broadcast_with_sender(
            IntentFacts::action("sticky.NULL"),
            sender.clone(),
        );
        let receivers_before = state.receivers.len();
        let reply = state
            .install_dynamic_receiver(
                0,
                "dev.dyn",
                10_400,
                None,
                actions_filter(&["sticky.NULL"]),
                0,
            )
            .expect("null sticky query");
        assert_eq!(reply.map(|intent| intent.action), Some(Some("sticky.NULL".into())));
        assert_eq!(state.receivers.len(), receivers_before);
        assert!(state.take_pending_receivers().is_empty());

        let shared = state.runtime_permissions.clone().expect("shared store");
        shared
            .lock()
            .unwrap()
            .set_uid_grants(vec![
                (10_400, "dev.dyn".into(), vec![]),
                (10_401, "dev.sender".into(), vec![]),
                (10_402, "dev.nogrant".into(), vec![]),
            ]);
        state.broadcast_skips.clear();
        let count = state
            .broadcast(&dyn_intent, 0, 0, None, &sender)
            .unwrap();
        assert_eq!(count, 0);
        assert!(state.take_pending_receivers().is_empty());
        assert_eq!(state.broadcast_skips.len(), 2);
    }

    #[test]
    fn both_registration_signatures_store_authenticated_fields() {
        let mut state = state_with_uid_grant_sets(&[(10_500, "dev.reg", &[])]);
        let legacy_args = vec![
            Value::Binder(None),
            Value::Str(Some("dev.reg".into())),
            Value::Binder(Some(raydo_parcel::BinderId(0x501))),
            Value::Parcelable(parcelable_filter(&["reg.ACTION"])),
            Value::Str(Some("com.raydo.permission.SEND".into())),
            Value::Int(0),
            Value::Int(RECEIVER_NOT_EXPORTED),
        ];
        raydo_parcel::registry::push_calling_identity(10_500, 101);
        dispatch_ok(&mut state, "registerReceiver", &legacy_args);
        raydo_parcel::registry::pop_calling_identity();
        let record = state.receivers.last().expect("legacy record");
        assert_eq!(record.receiver, 0x501);
        assert_eq!(record.package, "dev.reg");
        assert_eq!(record.uid, 10_500);
        assert_eq!(
            record.required_permission.as_deref(),
            Some("com.raydo.permission.SEND")
        );
        assert_eq!(record.flags, RECEIVER_NOT_EXPORTED);
        assert_eq!(record.filter.actions, vec!["reg.ACTION".to_string()]);

        let feature_args = vec![
            Value::Binder(None),
            Value::Str(Some("dev.reg".into())),
            Value::Str(None),
            Value::Str(Some("rec-2".into())),
            Value::Binder(Some(raydo_parcel::BinderId(0x502))),
            Value::Parcelable(parcelable_filter(&["reg.ACTION"])),
            Value::Str(Some("".into())),
            Value::Int(0),
            Value::Int(RECEIVER_EXPORTED),
        ];
        raydo_parcel::registry::push_calling_identity(10_500, 102);
        dispatch_ok(&mut state, "registerReceiverWithFeature", &feature_args);
        raydo_parcel::registry::pop_calling_identity();
        let record = state.receivers.last().expect("feature record");
        assert_eq!(record.receiver, 0x502);
        assert_eq!(record.package, "dev.reg");
        assert_eq!(record.uid, 10_500);
        assert_eq!(record.required_permission, None);
        assert_eq!(record.flags, RECEIVER_EXPORTED);

        let mut host = crate::ServiceHost::standard();
        host.permission_store()
            .expect("store")
            .lock()
            .unwrap()
            .set_uid_grants(vec![(10_510, "dev.wire".into(), vec![])]);

        let call_register = |host: &mut crate::ServiceHost,
                             method_name: &str,
                             args: &[Value]|
         -> crate::Result<()> {
            let method = raydo_aidl::lookup_by_name("android.app.IActivityManager", method_name)
                .expect("method");
            let object = host
                .ensure("android.app.IActivityManager")
                .expect("activity manager");
            crate::host::ServiceObject::call(
                object,
                "android.app.IActivityManager",
                &method,
                args,
            )
            .map(|_| ())
        };

        let wire_feature = vec![
            Value::Binder(None),
            Value::Str(Some("dev.wire".into())),
            Value::Str(None),
            Value::Str(Some("rec-3".into())),
            Value::Binder(Some(raydo_parcel::BinderId(0x601))),
            Value::Parcelable(parcelable_filter(&["wire.ACTION"])),
            Value::Str(Some("com.raydo.permission.WIRE".into())),
            Value::Int(0),
            Value::Int(RECEIVER_NOT_EXPORTED),
        ];
        raydo_parcel::registry::push_calling_identity(10_510, 103);
        call_register(&mut host, "registerReceiverWithFeature", &wire_feature)
            .expect("wire feature registration");
        let wire_legacy = vec![
            Value::Binder(None),
            Value::Str(Some("dev.wire".into())),
            Value::Binder(Some(raydo_parcel::BinderId(0x602))),
            Value::Parcelable(parcelable_filter(&["wire.ACTION"])),
            Value::Str(Some("".into())),
            Value::Int(0),
            Value::Int(RECEIVER_EXPORTED),
        ];
        call_register(&mut host, "registerReceiver", &wire_legacy)
            .expect("wire legacy registration");
        raydo_parcel::registry::pop_calling_identity();
        let records = host.receiver_registrations();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].receiver, 0x601);
        assert_eq!(records[0].package, "dev.wire");
        assert_eq!(records[0].uid, 10_510);
        assert_eq!(
            records[0].required_permission.as_deref(),
            Some("com.raydo.permission.WIRE")
        );
        assert_eq!(records[0].flags, RECEIVER_NOT_EXPORTED);
        assert_eq!(records[1].receiver, 0x602);
        assert_eq!(records[1].uid, 10_510);
        assert_eq!(records[1].required_permission, None);
        assert_eq!(records[1].flags, RECEIVER_EXPORTED);

        let atms = host.atms().expect("atms");
        atms.lock().unwrap().ams.manifests.packages.push(PackageRecord {
            package: "dev.wire".into(),
            uid: 10_510,
            target_sdk: Some(34),
            ..PackageRecord::default()
        });
        let missing_flags = vec![
            Value::Binder(None),
            Value::Str(Some("dev.wire".into())),
            Value::Binder(Some(raydo_parcel::BinderId(0x603))),
            Value::Parcelable(parcelable_filter(&["wire.ACTION"])),
            Value::Str(Some("".into())),
            Value::Int(0),
            Value::Int(0),
        ];
        raydo_parcel::registry::push_calling_identity(10_510, 104);
        let err = call_register(&mut host, "registerReceiver", &missing_flags)
            .expect_err("wire missing flags");
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);

        let forged = vec![
            Value::Binder(None),
            Value::Str(Some("dev.other".into())),
            Value::Binder(Some(raydo_parcel::BinderId(0x604))),
            Value::Parcelable(parcelable_filter(&["wire.ACTION"])),
            Value::Str(Some("".into())),
            Value::Int(0),
            Value::Int(RECEIVER_EXPORTED),
        ];
        raydo_parcel::registry::push_calling_identity(10_510, 105);
        let err = call_register(&mut host, "registerReceiver", &forged)
            .expect_err("wire forged package");
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(err.exception_code(), crate::exception::EX_SECURITY);
    }

    #[test]
    fn broadcast_policy_preserves_target_component_routing_and_registered_only() {
        let mut state = state_with_uid_grant_sets(&[
            (10_700, "pkg.one", &[]),
            (10_701, "pkg.two", &[]),
            (10_710, "dev.caller", &[]),
        ]);
        state.manifests.packages.push(PackageRecord {
            package: "pkg.one".into(),
            uid: 10_700,
            receivers: vec![DeclaredComponent {
                package: "pkg.one".into(),
                class: "pkg.one.Receiver".into(),
                exported: true,
                permission: None,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["route.ACTION".into()],
                    ..Filter::default()
                }],
            }],
            ..PackageRecord::default()
        });
        state.manifests.packages.push(PackageRecord {
            package: "pkg.two".into(),
            uid: 10_701,
            receivers: vec![DeclaredComponent {
                package: "pkg.two".into(),
                class: "pkg.two.Receiver".into(),
                exported: true,
                permission: None,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["route.ACTION".into()],
                    ..Filter::default()
                }],
            }],
            ..PackageRecord::default()
        });
        state
            .install_dynamic_receiver(
                0x701,
                "pkg.one",
                10_700,
                None,
                actions_filter(&["route.ACTION"]),
                RECEIVER_EXPORTED,
            )
            .expect("r1");
        state
            .install_dynamic_receiver(
                0x702,
                "pkg.two",
                10_701,
                None,
                actions_filter(&["route.ACTION"]),
                RECEIVER_EXPORTED,
            )
            .expect("r2");
        let sender = BroadcastSender {
            uid: 10_710,
            package: "dev.caller".into(),
        };
        let targeted = IntentFacts {
            action: Some("route.ACTION".into()),
            package: Some("pkg.one".into()),
            ..IntentFacts::default()
        };
        let count = state.broadcast(&targeted, 0, 0, None, &sender).unwrap();
        assert_eq!(count, 2);
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].package, "pkg.one");
        let dynamic = state.take_pending_receivers();
        assert_eq!(dynamic.len(), 1);
        assert_eq!(dynamic[0].receiver, 0x701);

        let explicit = IntentFacts::explicit("pkg.two", "pkg.two.Receiver");
        let count = state.broadcast(&explicit, 0, 0, None, &sender).unwrap();
        assert_eq!(count, 1);
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].package, "pkg.two");
        assert!(state.take_pending_receivers().is_empty());

        let registered_only = IntentFacts {
            action: Some("route.ACTION".into()),
            flags: FLAG_RECEIVER_REGISTERED_ONLY,
            ..IntentFacts::default()
        };
        let count = state
            .broadcast(&registered_only, 0, 0, None, &sender)
            .unwrap();
        assert_eq!(count, 2);
        assert!(state.take_pending_manifest_receivers().is_empty());
        let dynamic = state.take_pending_receivers();
        assert_eq!(
            dynamic.iter().map(|p| p.receiver).collect::<Vec<_>>(),
            vec![0x701, 0x702]
        );

        let registered_targeted = IntentFacts {
            action: Some("route.ACTION".into()),
            package: Some("pkg.one".into()),
            flags: FLAG_RECEIVER_REGISTERED_ONLY,
            ..IntentFacts::default()
        };
        let count = state
            .broadcast(&registered_targeted, 0, 0, None, &sender)
            .unwrap();
        assert_eq!(count, 1);
        assert!(state.take_pending_manifest_receivers().is_empty());
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x701);

        let unmatched = IntentFacts::action("route.NONE");
        assert_eq!(state.broadcast(&unmatched, 0, 0, None, &sender).unwrap(), 0);
        assert!(state.take_pending_receivers().is_empty());
        assert!(state.take_pending_manifest_receivers().is_empty());
    }

    #[test]
    fn host_broadcast_from_reports_actual_queued_deliveries() {
        let mut host = crate::ServiceHost::standard();
        let fallback_pkg = "dev.acos.fixtures.helloviews";
        let fallback_uid = crate::pms::FIXTURE_UID;
        host.permission_store()
            .expect("permission store")
            .lock()
            .unwrap()
            .set_uid_grants(vec![
                (10_500, "dev.sender".into(), vec![]),
                (10_600, "dev.receiver".into(), vec![]),
                (fallback_uid, fallback_pkg.into(), vec![]),
            ]);
        let atms = host.atms().expect("atms");
        {
            let mut state = atms.lock().unwrap();
            state.ams.manifests.packages.push(PackageRecord {
                package: fallback_pkg.into(),
                uid: fallback_uid,
                target_sdk: Some(34),
                receivers: vec![
                    DeclaredComponent {
                        package: fallback_pkg.into(),
                        class: format!("{fallback_pkg}.PushReceiver"),
                        exported: true,
                        permission: None,
                        launch_mode: 0,
                        filters: vec![Filter {
                            actions: vec!["test.PUSH".into()],
                            ..Filter::default()
                        }],
                    },
                    DeclaredComponent {
                        package: fallback_pkg.into(),
                        class: format!("{fallback_pkg}.PrivateReceiver"),
                        exported: false,
                        permission: None,
                        launch_mode: 0,
                        filters: vec![Filter {
                            actions: vec!["test.PRIVATE".into()],
                            ..Filter::default()
                        }],
                    },
                ],
                ..PackageRecord::default()
            });
            state
                .register_receiver(crate::atms::ReceiverRegistration {
                    receiver: 0x710,
                    package: "dev.receiver".into(),
                    uid: 10_600,
                    flags: RECEIVER_EXPORTED,
                    actions: vec!["test.PUSH".into()],
                    ..crate::atms::ReceiverRegistration::default()
                })
                .expect("dynamic registration");
        }
        let sender = BroadcastSender {
            uid: 10_500,
            package: "dev.sender".into(),
        };
        let intent = IntentFacts {
            action: Some("test.PUSH".into()),
            flags: FLAG_RECEIVER_INCLUDE_BACKGROUND,
            ..IntentFacts::default()
        };
        let outcome = host.broadcast_from(&sender, &intent).expect("broadcast");
        assert_eq!(outcome.matched, 2);
        assert_eq!(outcome.queued, 1);
        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].interface, "android.content.IIntentReceiver");
        assert_eq!(deliveries[0].target, raydo_parcel::BinderId(0x710));
        assert!(atms.lock().unwrap().ams.pending_receivers.is_empty());
        assert!(atms.lock().unwrap().ams.pending_manifest_receivers.is_empty());

        {
            let mut state = atms.lock().unwrap();
            state.process_started(0, fallback_pkg, fallback_uid, 4200);
            state.attach_application_for(0, 0xBEEF, 7, fallback_pkg);
            state.finish_attach_application_for(0, 7).expect("finish attach");
        }
        let outcome = host.broadcast_from(&sender, &intent).expect("broadcast attached");
        assert_eq!(outcome.matched, 2);
        assert_eq!(outcome.queued, 2);
        let deliveries = host.take_deliveries();
        let manifest = deliveries
            .iter()
            .filter(|d| {
                d.interface == "android.app.IApplicationThread"
                    && d.target == raydo_parcel::BinderId(0xBEEF)
            })
            .count();
        assert_eq!(manifest, 2, "the first broadcast waited for the process");
        assert_eq!(deliveries.len(), 3);
        assert!(deliveries
            .iter()
            .any(|d| d.interface == "android.content.IIntentReceiver"
                && d.target == raydo_parcel::BinderId(0x710)));

        let private = IntentFacts {
            action: Some("test.PRIVATE".into()),
            flags: FLAG_RECEIVER_INCLUDE_BACKGROUND,
            ..IntentFacts::default()
        };
        let outcome = host.broadcast_from(&sender, &private).expect("private broadcast");
        assert_eq!(outcome.matched, 0);
        assert_eq!(outcome.queued, 0);
        assert!(host.take_deliveries().is_empty());
        let skips = atms.lock().unwrap().ams.broadcast_skips.clone();
        assert_eq!(skips.last().expect("skip").reason, "not exported");
    }

    #[test]
    fn host_broadcast_from_leaves_older_pending_deliveries_untouched() {
        let mut host = crate::ServiceHost::standard();
        host.permission_store()
            .expect("permission store")
            .lock()
            .unwrap()
            .set_uid_grants(vec![
                (10_620, "dev.old".into(), vec![]),
                (10_621, "dev.new".into(), vec![]),
                (10_500, "dev.sender".into(), vec![]),
            ]);
        let atms = host.atms().expect("atms");
        {
            let mut state = atms.lock().unwrap();
            state
                .register_receiver(crate::atms::ReceiverRegistration {
                    receiver: 0x720,
                    package: "dev.old".into(),
                    uid: 10_620,
                    flags: RECEIVER_EXPORTED,
                    actions: vec!["old.ACTION".into()],
                    ..crate::atms::ReceiverRegistration::default()
                })
                .expect("old receiver");
            state
                .register_receiver(crate::atms::ReceiverRegistration {
                    receiver: 0x721,
                    package: "dev.new".into(),
                    uid: 10_621,
                    flags: RECEIVER_EXPORTED,
                    actions: vec!["new.ACTION".into()],
                    ..crate::atms::ReceiverRegistration::default()
                })
                .expect("new receiver");
            state.ams.manifests.packages.push(PackageRecord {
                package: "dev.old.manifest".into(),
                uid: 10_622,
                receivers: vec![DeclaredComponent {
                    package: "dev.old.manifest".into(),
                    class: "dev.old.manifest.Receiver".into(),
                    exported: true,
                    permission: None,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["old.MANIFEST".into()],
                        ..Filter::default()
                    }],
                }],
                ..PackageRecord::default()
            });
            assert_eq!(
                state
                    .ams
                    .broadcast(
                        &IntentFacts::action("old.ACTION"),
                        0,
                        0,
                        None,
                        &BroadcastSender::system(),
                    )
                    .unwrap(),
                1
            );
            assert_eq!(
                state
                    .ams
                    .broadcast(
                        &IntentFacts::action("old.MANIFEST"),
                        0,
                        0,
                        None,
                        &BroadcastSender::system(),
                    )
                    .unwrap(),
                1
            );
            assert_eq!(state.ams.pending_receivers.len(), 1);
            assert_eq!(state.ams.pending_manifest_receivers.len(), 1);
        }
        let sender = BroadcastSender {
            uid: 10_500,
            package: "dev.sender".into(),
        };
        let outcome = host
            .broadcast_from(&sender, &IntentFacts::action("new.ACTION"))
            .expect("new broadcast");
        assert_eq!(outcome.matched, 1);
        assert_eq!(outcome.queued, 1);
        {
            let state = atms.lock().unwrap();
            assert_eq!(state.ams.pending_receivers.len(), 1);
            assert_eq!(state.ams.pending_receivers[0].receiver, 0x720);
            assert_eq!(state.ams.pending_manifest_receivers.len(), 1);
            assert_eq!(
                state.ams.pending_manifest_receivers[0].package,
                "dev.old.manifest"
            );
        }
        let deliveries = host.take_deliveries();
        assert_eq!(deliveries.len(), 2);
        assert!(deliveries
            .iter()
            .any(|d| d.target == raydo_parcel::BinderId(0x720)));
        assert!(deliveries
            .iter()
            .any(|d| d.target == raydo_parcel::BinderId(0x721)));
    }

    fn shell_state() -> AmsState {
        let mut state = AmsState::new();
        let mut db = db_with_fixture();
        let activity = |class: &str, exported: bool| DeclaredComponent {
            package: "dev.acos.fixtures.svcprovider".into(),
            class: format!("dev.acos.fixtures.svcprovider.{class}"),
            exported,
            launch_mode: 0,
            filters: vec![],
            permission: None,
        };
        db.packages[0].activities.extend([
            activity("Detail", true),
            activity("Private", false),
            activity("Off", true),
        ]);
        db.packages[0]
            .disabled
            .insert("dev.acos.fixtures.svcprovider.Off".into());
        state.manifests = db;
        state
    }

    fn shell_start(
        state: &mut AmsState,
        class: &str,
        data: Option<&str>,
    ) -> std::result::Result<ShellStartOutcome, ShellStartError> {
        let mut intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            format!("dev.acos.fixtures.svcprovider.{class}"),
        );
        intent.data = data.map(str::to_string);
        state.start_activity_from_shell(&intent).expect("no service error")
    }

    #[test]
    fn a_shell_start_tells_a_new_activity_from_a_task_brought_to_front() {
        let mut state = shell_state();
        let first = shell_start(&mut state, "MainActivity", None).expect("start");
        assert_eq!(first.start_result, START_SUCCESS);
        let again = shell_start(&mut state, "MainActivity", None).expect("again");
        assert_eq!(again.start_result, START_DELIVERED_TO_TOP);
        assert!(state.pending_resumes.is_empty(), "the front task is already resumed");
        let detail = shell_start(&mut state, "Detail", None).expect("detail");
        assert_eq!(detail.start_result, START_SUCCESS);
        let link = shell_start(&mut state, "MainActivity", Some("raydo://x")).expect("link");
        assert_eq!(link.start_result, START_SUCCESS);
        assert_eq!(state.tasks.len(), 1, "one affinity, one task");
        assert_eq!(state.take_pending_launches().len(), 3);
    }

    #[test]
    fn a_shell_start_refuses_missing_disabled_private_and_unresolved_targets() {
        let mut state = shell_state();
        for class in ["Missing", "Off"] {
            assert!(matches!(
                shell_start(&mut state, class, None),
                Err(ShellStartError::NoSuchClass { .. })
            ));
        }
        assert!(matches!(
            shell_start(&mut state, "Private", None),
            Err(ShellStartError::NotExported { .. })
        ));
        assert_eq!(
            state
                .start_activity_from_shell(&IntentFacts::action("com.example.NOPE"))
                .expect("no service error"),
            Err(ShellStartError::Unresolved)
        );
        assert!(state.take_pending_launches().is_empty());
    }

    fn ordered_receivers_state() -> AmsState {
        let mut state = AmsState::new();
        state.manifests.packages.push(PackageRecord {
            package: "recv.high".into(),
            uid: 10_150,
            receivers: vec![DeclaredComponent {
                package: "recv.high".into(),
                class: "recv.high.Broadcast".into(),
                exported: true,
                permission: None,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["ord.ACTION".into()],
                    priority: 5,
                    ..Filter::default()
                }],
            }],
            ..PackageRecord::default()
        });
        state.install_accepted_receiver(
            0x88,
            "dyn.one",
            10_151,
            None,
            ReceiverFilter {
                actions: vec!["ord.ACTION".into()],
                priority: 9,
                ..ReceiverFilter::default()
            },
            0,
        );
        state.install_accepted_receiver(
            0x77,
            "dyn.two",
            10_152,
            None,
            ReceiverFilter {
                actions: vec!["ord.ACTION".into()],
                priority: 2,
                ..ReceiverFilter::default()
            },
            0,
        );
        state
    }

    fn extra_bundle(key: &str, value: &str) -> Bundle {
        let mut bundle = Bundle::new();
        bundle.put(key, Value::Str(Some(value.into())));
        bundle
    }

    #[test]
    fn ordered_broadcast_runs_receivers_by_priority_with_result_extras_and_on_finished() {
        let mut state = ordered_receivers_state();
        let intent = IntentFacts::action("ord.ACTION");
        let initial = extra_bundle("k", "init");
        let one = extra_bundle("k", "one");
        let two = extra_bundle("k", "two");
        let last = extra_bundle("k", "last");
        let matched = state
            .broadcast_with_options(
                &intent,
                0x99,
                5,
                Some("init".into()),
                &BroadcastSender::system(),
                BroadcastOptions {
                    share_identity: false,
                    required_permissions: &[],
                    excluded_permissions: &[],
                    app_op: None,
                    result_extras: Some(&initial),
                    allowed_uids: None,
                },
            )
            .expect("ordered broadcast");
        assert_eq!(matched, 3, "two dynamic receivers and one manifest receiver");
        let first = state.take_pending_receivers();
        assert_eq!(first.len(), 1);
        assert_eq!(
            (
                first[0].receiver,
                first[0].ordered,
                first[0].result_code,
                first[0].result_data.as_deref()
            ),
            (0x88, true, 5, Some("init"))
        );
        assert_eq!(first[0].result_extras.as_ref(), Some(&initial));
        assert!(!state.finish_receiver(0xDEAD, 99, None, None, false));
        assert!(
            state.take_pending_receivers().is_empty(),
            "an unknown finishReceiver is ignored"
        );

        assert!(state.finish_receiver(0x88, 6, Some("one".into()), Some(one.clone()), false));
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(manifest.len(), 1);
        assert_eq!(
            (
                manifest[0].class.as_str(),
                manifest[0].ordered,
                manifest[0].result_code,
                manifest[0].result_data.as_deref()
            ),
            ("recv.high.Broadcast", true, 6, Some("one"))
        );
        assert_eq!(manifest[0].result_extras.as_ref(), Some(&one));
        let scheduled = crate::host::manifest_schedule_receiver_args(
            &manifest[0],
            &manifest[0].intent,
            &Parcelable::Null,
        );
        assert_eq!(scheduled[3], Value::Int(6));
        assert_eq!(scheduled[4], Value::Str(Some("one".into())));
        assert_eq!(scheduled[5], Value::Bundle(Some(one.clone())));
        assert_eq!(scheduled[6], Value::Bool(true));

        assert!(state.finish_receiver(0, 7, Some("two".into()), Some(two.clone()), false));
        let second = state.take_pending_receivers();
        assert_eq!(second.len(), 1);
        assert_eq!(
            (
                second[0].receiver,
                second[0].ordered,
                second[0].result_code,
                second[0].result_data.as_deref()
            ),
            (0x77, true, 7, Some("two"))
        );
        assert_eq!(second[0].result_extras.as_ref(), Some(&two));

        assert!(state.finish_receiver(0x77, 8, Some("final".into()), Some(last.clone()), false));
        let finished = state.take_pending_receivers();
        assert_eq!(finished.len(), 1);
        assert_eq!(
            (
                finished[0].receiver,
                finished[0].ordered,
                finished[0].result_code,
                finished[0].result_data.as_deref()
            ),
            (0x99, false, 8, Some("final"))
        );
        assert_eq!(finished[0].result_extras.as_ref(), Some(&last));
        assert!(state.ordered_broadcasts.is_empty());
    }

    #[test]
    fn finish_receiver_matches_only_its_binder_not_another_receiver_of_the_same_uid() {
        let mut state = AmsState::new();
        state.install_accepted_receiver(
            0x101,
            "same.one",
            10_200,
            None,
            ReceiverFilter {
                actions: vec!["ord.ONE".into()],
                priority: 9,
                ..ReceiverFilter::default()
            },
            0,
        );
        state.install_accepted_receiver(
            0x102,
            "same.two",
            10_200,
            None,
            ReceiverFilter {
                actions: vec!["ord.TWO".into()],
                priority: 5,
                ..ReceiverFilter::default()
            },
            0,
        );
        state.note_receiver_caller(0x101, 0x501);
        state.note_receiver_caller(0x102, 0x502);
        for (action, expected) in [("ord.ONE", 1), ("ord.TWO", 1)] {
            assert_eq!(
                state
                    .broadcast_with_options(
                        &IntentFacts::action(action),
                        0x99,
                        1,
                        None,
                        &BroadcastSender::system(),
                        BroadcastOptions::default(),
                    )
                    .expect("ordered"),
                expected
            );
        }
        let pending = state.take_pending_receivers();
        assert_eq!(
            pending.iter().map(|p| p.receiver).collect::<Vec<_>>(),
            vec![0x101, 0x102],
            "each broadcast starts at its own receiver"
        );
        assert_eq!(state.ordered_broadcasts.len(), 2);
        assert_eq!(state.ordered_broadcasts[0].current_receiver, 0x101);
        assert_eq!(state.ordered_broadcasts[1].current_receiver, 0x102);
        raydo_parcel::registry::push_calling_identity(10_200, 4200);
        assert!(
            !state.finish_receiver(0xDEAD, 9, None, None, false),
            "an unknown binder does not finish a record of the caller uid"
        );
        assert!(
            !state.finish_receiver(0, 9, None, None, false),
            "a manifest finish does not match a dynamic receiver of the caller uid"
        );
        assert_eq!(state.ordered_broadcasts.len(), 2);
        assert!(state.finish_receiver(0x102, 7, Some("second".into()), None, false));
        let pending = state.take_pending_receivers();
        assert_eq!(
            (
                pending[0].receiver,
                pending[0].result_code,
                pending[0].result_data.as_deref()
            ),
            (0x99, 7, Some("second")),
            "the second broadcast finishes, not the first broadcast of the same uid"
        );
        assert_eq!(state.ordered_broadcasts.len(), 1);
        assert_eq!(
            state.ordered_broadcasts[0].current_receiver, 0x101,
            "the first broadcast still waits for its own receiver"
        );
        assert!(state.finish_receiver(0x101, 6, Some("first".into()), None, false));
        let pending = state.take_pending_receivers();
        assert_eq!(
            (
                pending[0].receiver,
                pending[0].result_code,
                pending[0].result_data.as_deref()
            ),
            (0x99, 6, Some("first"))
        );
        raydo_parcel::registry::pop_calling_identity();
        assert!(state.ordered_broadcasts.is_empty());
    }

    fn unordered_manifest_state() -> AmsState {
        let receiver = |class: &str, action: &str| DeclaredComponent {
            package: "async.app".into(),
            class: format!("async.app.{class}"),
            exported: true,
            permission: None,
            launch_mode: 0,
            filters: vec![Filter {
                actions: vec![action.into()],
                ..Filter::default()
            }],
        };
        let mut state = AmsState::default();
        state.manifests.packages.push(PackageRecord {
            package: "async.app".into(),
            uid: 10_300,
            receivers: vec![
                receiver("First", "async.WORK"),
                receiver("Second", "async.WORK"),
            ],
            ..PackageRecord::default()
        });
        state.install_accepted_receiver(
            0x301,
            "async.app",
            10_300,
            None,
            ReceiverFilter {
                actions: vec!["async.ORDERED".into()],
                ..ReceiverFilter::default()
            },
            0,
        );
        state.note_receiver_caller(0x301, 0x500);
        state
    }

    fn send(state: &mut AmsState, action: &str, result_to: u64) {
        let intent = IntentFacts::action(action);
        state
            .broadcast(&intent, result_to, 1, None, &BroadcastSender::system())
            .expect("broadcast");
    }

    #[test]
    fn the_finish_of_an_unordered_manifest_receiver_does_not_end_an_ordered_broadcast() {
        let mut state = unordered_manifest_state();
        send(&mut state, "async.WORK", 0);
        send(&mut state, "async.ORDERED", 0x99);
        assert!(state.take_pending_receivers().is_empty(), "the process is busy");
        raydo_parcel::registry::push_calling_identity(10_300, 4200);
        for class in ["async.app.First", "async.app.Second"] {
            let manifest = state.take_pending_manifest_receivers();
            assert_eq!(manifest.len(), 1, "one receiver of the process at a time");
            assert_eq!((manifest[0].class.as_str(), manifest[0].ordered), (class, false));
            assert!(state.finish_receiver(0x500, 0, None, None, false));
        }
        let ordered = state.take_pending_receivers();
        assert_eq!((ordered[0].receiver, ordered[0].result_code), (0x301, 1));
        assert!(state.finish_receiver(0x500, 111, Some("own".into()), None, false));
        raydo_parcel::registry::pop_calling_identity();
        let result = state.take_pending_receivers();
        assert_eq!(
            (result[0].receiver, result[0].result_code, result[0].result_data.as_deref()),
            (0x99, 111, Some("own"))
        );
        assert!(state.ordered_broadcasts.is_empty());
    }

    #[test]
    fn an_unordered_manifest_receiver_waits_for_the_ordered_receiver_of_its_process() {
        let mut state = unordered_manifest_state();
        send(&mut state, "async.ORDERED", 0x99);
        send(&mut state, "async.WORK", 0);
        assert!(state.take_pending_manifest_receivers().is_empty());
        assert_eq!(state.waiting_manifest_receivers(0).len(), 2);
        assert!(state.finish_receiver(0x500, 7, None, None, false));
        assert_eq!(state.take_pending_manifest_receivers().len(), 1);
    }

    #[test]
    fn a_broadcast_of_the_host_follows_an_unordered_receiver_at_once() {
        let mut state = unordered_manifest_state();
        send(&mut state, "async.WORK", 0);
        state.start_injected_broadcasts(0);
        assert_eq!(state.take_pending_manifest_receivers().len(), 2);
        send(&mut state, "async.ORDERED", 0x99);
        let first = state.waiting_broadcasts();
        send(&mut state, "async.WORK", 0);
        state.start_injected_broadcasts(first);
        assert!(state.take_pending_manifest_receivers().is_empty(), "the ordered one is first");
        raydo_parcel::registry::push_calling_identity(10_300, 4200);
        assert!(state.finish_receiver(0x500, 0, None, None, false));
        assert!(state.take_pending_receivers().is_empty(), "one receiver still runs");
        assert!(state.finish_receiver(0x500, 0, None, None, false));
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x301);
        let first = state.waiting_broadcasts();
        send(&mut state, "async.WORK", 0);
        state.start_injected_broadcasts(first);
        assert!(state.take_pending_manifest_receivers().is_empty(), "an ordered receiver runs");
    }

    #[test]
    fn an_unordered_manifest_receiver_frees_its_process_without_a_finish() {
        let undelivered = |state: &mut AmsState| {
            let receiver = state.take_pending_manifest_receivers().remove(0);
            state.manifest_receiver_undelivered(&receiver);
        };
        let mut state = unordered_manifest_state();
        send(&mut state, "async.WORK", 0);
        undelivered(&mut state);
        undelivered(&mut state);
        assert!(state.ordered_broadcasts.is_empty());

        send(&mut state, "async.WORK", 0);
        state.process_died(Some(0x500), Some(10_300));
        assert!(state.ordered_broadcasts.is_empty());
        assert!(state.take_pending_manifest_receivers().is_empty());

        send(&mut state, "async.WORK", 0);
        let started = std::time::Instant::now();
        assert!(!state.expire_ordered_broadcasts(started + std::time::Duration::from_secs(59)));
        assert!(state.expire_ordered_broadcasts(started + std::time::Duration::from_secs(61)));
        assert_eq!(state.take_pending_manifest_receivers()[0].class, "async.app.Second");
    }

    #[test]
    fn a_host_broadcast_survives_the_timeout_of_the_receiver_that_others_wait_for() {
        let mut host = crate::ServiceHost::new();
        crate::registry::install(&mut host);
        let atms = host.atms().expect("activity manager state");
        {
            let mut state = atms.lock().unwrap();
            state.ams = unordered_manifest_state();
            send(&mut state.ams, "async.WORK", 0);
            assert_eq!(state.ams.waiting_broadcasts(), 1);
            state.ams.ordered_broadcasts[0].delivery_deadline = Some(std::time::Instant::now());
        }
        assert_eq!(
            host.broadcast_intent(&IntentFacts::action("async.NOBODY")).expect("host broadcast"),
            0
        );
        let mut state = atms.lock().unwrap();
        assert_eq!(state.ams.waiting_broadcasts(), 0);
        let started: Vec<String> = state
            .ams
            .take_pending_manifest_receivers()
            .into_iter()
            .map(|receiver| receiver.class)
            .collect();
        assert_eq!(started, ["async.app.Second"]);
    }

    #[test]
    fn only_a_foreground_broadcast_has_the_short_receiver_timeout() {
        for (flags, seconds) in [(0, 60), (FLAG_RECEIVER_FOREGROUND, 10)] {
            let mut state = unordered_manifest_state();
            let mut intent = IntentFacts::action("async.ORDERED");
            intent.flags = flags;
            let before = std::time::Instant::now();
            state
                .broadcast(&intent, 0x99, 1, None, &BroadcastSender::system())
                .expect("ordered broadcast");
            let left = state.next_ordered_broadcast_deadline().expect("deadline") - before;
            assert_eq!(left.as_secs(), seconds);
        }
    }

    #[test]
    fn schedule_receiver_never_assumes_the_delivery() {
        let mut state = unordered_manifest_state();
        send(&mut state, "async.WORK", 0);
        let receiver = state.take_pending_manifest_receivers().remove(0);
        let info = crate::value::Parcelable::ordered("android.content.pm.ActivityInfo", Vec::new());
        let args = crate::host::manifest_schedule_receiver_args(&receiver, &receiver.intent, &info);
        assert_eq!(args[6], crate::value::Value::Bool(false), "ordered");
        assert_eq!(args[7], crate::value::Value::Bool(false), "assumeDelivered");
    }

    #[test]
    fn finish_receiver_for_a_manifest_receiver_requires_the_owners_uid() {
        let mut state = ordered_receivers_state();
        let intent = IntentFacts::action("ord.ACTION");
        assert_eq!(
            state
                .broadcast_with_options(
                    &intent,
                    0x99,
                    1,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("ordered"),
            3
        );
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x88);
        assert!(state.finish_receiver(0x88, 1, None, None, false));
        assert_eq!(state.take_pending_manifest_receivers().len(), 1);
        raydo_parcel::registry::push_calling_identity(10_151, 4200);
        assert!(
            !state.finish_receiver(0, 2, None, None, false),
            "a different uid cannot finish a manifest receiver"
        );
        assert_eq!(state.ordered_broadcasts.len(), 1);
        raydo_parcel::registry::pop_calling_identity();
        raydo_parcel::registry::push_calling_identity(10_150, 4200);
        assert!(state.finish_receiver(0, 2, None, None, false));
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x77);
        raydo_parcel::registry::pop_calling_identity();
    }

    #[test]
    fn finish_receiver_matches_the_registered_application_thread_binder() {
        let mut state = AmsState::new();
        state.install_accepted_receiver(
            0x101,
            "same.one",
            10_200,
            None,
            ReceiverFilter {
                actions: vec!["ord.ONE".into()],
                priority: 9,
                ..ReceiverFilter::default()
            },
            0,
        );
        state.install_accepted_receiver(
            0x102,
            "same.two",
            10_200,
            None,
            ReceiverFilter {
                actions: vec!["ord.TWO".into()],
                priority: 5,
                ..ReceiverFilter::default()
            },
            0,
        );
        state.note_receiver_caller(0x101, 0x501);
        state.note_receiver_caller(0x102, 0x502);
        for action in ["ord.ONE", "ord.TWO"] {
            assert_eq!(
                state
                    .broadcast_with_options(
                        &IntentFacts::action(action),
                        0x99,
                        1,
                        None,
                        &BroadcastSender::system(),
                        BroadcastOptions::default(),
                    )
                    .expect("ordered"),
                1
            );
        }
        assert_eq!(state.take_pending_receivers().len(), 2);
        raydo_parcel::registry::push_calling_identity(10_200, 4200);
        assert!(
            !state.finish_receiver(0x503, 9, None, None, false),
            "an application thread that did not register a receiver cannot finish it"
        );
        assert!(
            !state.finish_receiver(0, 9, None, None, false),
            "no binder does not finish a dynamic receiver"
        );
        assert_eq!(state.ordered_broadcasts.len(), 2);
        assert!(state.finish_receiver(0x502, 7, Some("second".into()), None, false));
        let pending = state.take_pending_receivers();
        assert_eq!(
            (
                pending[0].receiver,
                pending[0].result_code,
                pending[0].result_data.as_deref()
            ),
            (0x99, 7, Some("second")),
            "the second broadcast finishes through its application thread"
        );
        assert!(state.finish_receiver(0x501, 6, Some("first".into()), None, false));
        let pending = state.take_pending_receivers();
        assert_eq!(
            (
                pending[0].receiver,
                pending[0].result_code,
                pending[0].result_data.as_deref()
            ),
            (0x99, 6, Some("first"))
        );
        raydo_parcel::registry::pop_calling_identity();
        assert!(state.ordered_broadcasts.is_empty());
    }

    #[test]
    fn ordered_broadcast_abort_stops_delivery_unless_no_abort_is_set() {
        let mut state = ordered_receivers_state();
        let intent = IntentFacts::action("ord.ACTION");
        assert_eq!(
            state
                .broadcast_with_options(
                    &intent,
                    0x99,
                    1,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("ordered"),
            3
        );
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x88);
        assert!(state.finish_receiver(0x88, 4, Some("aborted".into()), None, true));
        assert!(state.take_pending_manifest_receivers().is_empty());
        assert!(state.ordered_broadcasts.is_empty());
        let finished = state.take_pending_receivers();
        assert_eq!(finished.len(), 1);
        assert_eq!(
            (
                finished[0].receiver,
                finished[0].result_code,
                finished[0].result_data.as_deref()
            ),
            (0x99, 4, Some("aborted"))
        );

        let mut no_abort = IntentFacts::action("ord.ACTION");
        no_abort.flags = FLAG_RECEIVER_NO_ABORT;
        assert_eq!(
            state
                .broadcast_with_options(
                    &no_abort,
                    0x99,
                    1,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("ordered"),
            3
        );
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x88);
        assert!(state.finish_receiver(0x88, 2, None, None, true));
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(
            (manifest.len(), manifest[0].class.as_str()),
            (1, "recv.high.Broadcast"),
            "FLAG_RECEIVER_NO_ABORT ignores the abort and advances"
        );
        assert!(state.finish_receiver(0, 3, None, None, true));
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x77);
        assert!(state.finish_receiver(0x77, 5, Some("done".into()), None, true));
        let finished = state.take_pending_receivers();
        assert_eq!(
            (
                finished[0].receiver,
                finished[0].result_code,
                finished[0].result_data.as_deref()
            ),
            (0x99, 5, Some("done"))
        );
    }

    #[test]
    fn app_task_clear_top_finishes_cleared_activities_and_cancels_their_results() {
        const PKG: &str = "dev.acos.fixtures.apptask";
        const MAIN: &str = "dev.acos.fixtures.apptask.MainActivity";
        const SECOND: &str = "dev.acos.fixtures.apptask.SecondActivity";
        const THIRD: &str = "dev.acos.fixtures.apptask.ThirdActivity";
        let mut state = AmsState::new();
        state.manifests.packages.push(PackageRecord {
            package: PKG.into(),
            uid: 10_300,
            activities: [MAIN, SECOND, THIRD]
                .into_iter()
                .map(|class| DeclaredComponent {
                    package: PKG.into(),
                    class: class.into(),
                    exported: true,
                    permission: None,
                    launch_mode: 0,
                    filters: Vec::new(),
                })
                .collect(),
            ..PackageRecord::default()
        });
        assert_eq!(
            state
                .start_activity(&IntentFacts::explicit(PKG, MAIN), 0, 0, -1)
                .expect("start main"),
            START_SUCCESS
        );
        let main_token = state.activities[0].token;
        let task_id = state.tasks[0].id;
        assert_eq!(
            state
                .start_activity(&IntentFacts::explicit(PKG, SECOND), 0, main_token, 5)
                .expect("start second"),
            START_SUCCESS
        );
        let second_token = state.activities[1].token;
        assert_eq!(
            state
                .start_activity(&IntentFacts::explicit(PKG, THIRD), 0, second_token, 6)
                .expect("start third"),
            START_SUCCESS
        );
        let third_token = state.activities[2].token;
        let mut clear = IntentFacts::explicit(PKG, MAIN);
        clear.flags = CLEAR_TOP | 0x2000_0000;
        assert_eq!(
            state
                .start_activity_in_task(task_id, &clear, None)
                .expect("app task clear top"),
            START_DELIVERED_TO_TOP
        );
        assert_eq!(
            state.tasks.iter().find(|task| task.id == task_id).unwrap().activities,
            vec![main_token],
            "cleared activities leave the task list"
        );
        assert!(state.activities.iter().filter(|a| a.token == second_token).all(|a| a.finished));
        assert!(state.activities.iter().filter(|a| a.token == third_token).all(|a| a.finished));
        assert_eq!(
            state.pending_finishes,
            vec![third_token, second_token],
            "cleared activities finish top first"
        );
        assert_eq!(
            state
                .cancelled_results
                .iter()
                .map(|route| (route.result_to, route.request_code))
                .collect::<Vec<_>>(),
            vec![(main_token, 5)],
            "the result to a live caller cancels; the result to a cleared caller does not"
        );
        assert!(state.cleared_by_top.contains(&second_token));
        assert!(state.cleared_by_top.contains(&third_token));
    }

    fn install_ordered_test_receiver(
        state: &mut AmsState,
        receiver: u64,
        package: &str,
        uid: u32,
        app_thread: u64,
        actions: &[&str],
        priority: i32,
    ) {
        state.install_accepted_receiver(
            receiver,
            package,
            uid,
            None,
            ReceiverFilter {
                actions: actions.iter().map(|action| (*action).to_string()).collect(),
                priority,
                ..ReceiverFilter::default()
            },
            0,
        );
        if app_thread != 0 {
            state.note_receiver_caller(receiver, app_thread);
        }
    }

    fn ordered_result(state: &mut AmsState, receiver: u64) -> (i32, Option<String>) {
        let pending = state.take_pending_receivers();
        let entry = pending
            .into_iter()
            .find(|pending| pending.receiver == receiver)
            .expect("expected ordered result delivery");
        (entry.result_code, entry.result_data)
    }

    #[test]
    fn ordered_broadcasts_to_one_process_serialize_on_the_application_thread() {
        let mut state = AmsState::new();
        install_ordered_test_receiver(&mut state, 0x101, "same.pkg", 10_200, 0x501, &["ord.ONE"], 9);
        install_ordered_test_receiver(&mut state, 0x102, "same.pkg", 10_200, 0x501, &["ord.TWO"], 5);

        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.ONE"),
                    0x91,
                    10,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("first ordered"),
            1
        );
        let first = state.take_pending_receivers();
        assert_eq!(
            (first.len(), first[0].receiver, first[0].result_code, first[0].ordered),
            (1, 0x101, 10, true)
        );
        assert_eq!(state.ordered_broadcasts[0].current_app_thread, 0x501);

        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.TWO"),
                    0x92,
                    20,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("second ordered"),
            1
        );
        assert!(
            state.take_pending_receivers().is_empty(),
            "the second broadcast waits while the same application thread is active"
        );
        assert_eq!(state.ordered_broadcasts.len(), 1);
        assert_eq!(state.pending_ordered_broadcasts.len(), 1);
        assert!(
            !state.finish_receiver(0x102, 222, Some("fast".into()), None, false),
            "a receiver binder cannot finish a receiver that has not started"
        );

        assert!(state.finish_receiver(0x501, 111, Some("slow".into()), None, false));
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 2);
        let first_result = pending
            .iter()
            .find(|pending| pending.receiver == 0x91)
            .expect("the first sender gets the first receiver's result");
        assert_eq!(
            (first_result.result_code, first_result.result_data.as_deref()),
            (111, Some("slow"))
        );
        let second_delivery = pending
            .iter()
            .find(|pending| pending.receiver == 0x102)
            .expect("the second receiver starts only after the first finishes");
        assert_eq!(
            (second_delivery.result_code, second_delivery.ordered),
            (20, true)
        );
        assert_eq!(state.ordered_broadcasts[0].current_app_thread, 0x501);

        assert!(state.finish_receiver(0x501, 222, Some("fast".into()), None, false));
        assert_eq!(
            ordered_result(&mut state, 0x92),
            (222, Some("fast".into())),
            "the second sender gets its own result"
        );
        assert!(state.ordered_broadcasts.is_empty());
        assert!(state.pending_ordered_broadcasts.is_empty());
    }

    #[test]
    fn ordered_manifest_and_dynamic_receivers_in_one_process_wait_by_uid() {
        let mut state = AmsState::new();
        state.manifests.packages.push(PackageRecord {
            package: "man.pkg".into(),
            uid: 20_000,
            receivers: vec![DeclaredComponent {
                package: "man.pkg".into(),
                class: "man.pkg.Broadcast".into(),
                exported: true,
                permission: None,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["ord.ACTION".into()],
                    priority: 9,
                    ..Filter::default()
                }],
            }],
            ..PackageRecord::default()
        });
        install_ordered_test_receiver(&mut state, 0x101, "man.pkg", 20_000, 0, &["ord.ACTION"], 5);

        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.ACTION"),
                    0x90,
                    1,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("ordered"),
            2
        );
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(
            (manifest.len(), manifest[0].class.as_str(), manifest[0].result_code),
            (1, "man.pkg.Broadcast", 1)
        );
        assert!(
            state.take_pending_receivers().is_empty(),
            "the dynamic receiver in the manifest receiver's uid waits"
        );

        raydo_parcel::registry::push_calling_identity(20_000, 4100);
        assert!(state.finish_receiver(0, 33, Some("manifest".into()), None, false));
        raydo_parcel::registry::pop_calling_identity();
        let dynamic = state.take_pending_receivers();
        assert_eq!(
            (dynamic.len(), dynamic[0].receiver, dynamic[0].result_code),
            (1, 0x101, 33)
        );
        assert!(state.finish_receiver(0x101, 44, Some("dynamic".into()), None, false));
        assert_eq!(ordered_result(&mut state, 0x90), (44, Some("dynamic".into())));

        let mut dynamic_active = AmsState::new();
        dynamic_active.manifests.packages.push(PackageRecord {
            package: "man.pkg".into(),
            uid: 20_001,
            receivers: vec![DeclaredComponent {
                package: "man.pkg".into(),
                class: "man.pkg.Broadcast".into(),
                exported: true,
                permission: None,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["ord.ACTION".into()],
                    priority: 1,
                    ..Filter::default()
                }],
            }],
            ..PackageRecord::default()
        });
        install_ordered_test_receiver(
            &mut dynamic_active,
            0x201,
            "man.pkg",
            20_001,
            0x501,
            &["ord.ACTION"],
            9,
        );
        assert_eq!(
            dynamic_active
                .broadcast_with_options(
                    &IntentFacts::action("ord.ACTION"),
                    0x91,
                    2,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("ordered"),
            2
        );
        assert_eq!(dynamic_active.take_pending_receivers()[0].receiver, 0x201);
        assert!(dynamic_active.take_pending_manifest_receivers().is_empty());
        assert!(dynamic_active.finish_receiver(0x201, 55, Some("dyn".into()), None, false));
        let manifest = dynamic_active.take_pending_manifest_receivers();
        assert_eq!(
            (manifest.len(), manifest[0].result_code, manifest[0].result_data.as_deref()),
            (1, 55, Some("dyn"))
        );
        raydo_parcel::registry::push_calling_identity(20_001, 4101);
        assert!(dynamic_active.finish_receiver(0, 66, Some("done".into()), None, false));
        raydo_parcel::registry::pop_calling_identity();
        assert_eq!(
            ordered_result(&mut dynamic_active, 0x91),
            (66, Some("done".into()))
        );
    }

    #[test]
    fn unregister_during_ordered_broadcasts_advances_and_preserves_results() {
        let mut state = AmsState::new();
        install_ordered_test_receiver(&mut state, 0x101, "u.pkg", 30_001, 0x501, &["ord.A"], 9);
        install_ordered_test_receiver(&mut state, 0x103, "u.pkg", 30_001, 0x501, &["ord.A"], 5);
        install_ordered_test_receiver(&mut state, 0x102, "u.pkg", 30_001, 0x501, &["ord.B"], 9);

        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.A"),
                    0x91,
                    1,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("first ordered"),
            2
        );
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x101);
        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.B"),
                    0x92,
                    2,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("second ordered"),
            1
        );
        assert!(state.take_pending_receivers().is_empty());

        assert!(state.unregister_receiver(0x101));
        let pending = state.take_pending_receivers();
        assert_eq!(
            (pending.len(), pending[0].receiver, pending[0].result_code),
            (1, 0x103, 1),
            "unregistering the active receiver advances to the next one with its result"
        );
        assert!(!state.receiver_callers.contains_key(&0x101));
        assert!(state.receivers.iter().all(|receiver| receiver.receiver != 0x101));

        assert!(state.unregister_receiver(0x102));
        let pending = state.take_pending_receivers();
        assert_eq!(
            (pending.len(), pending[0].receiver, pending[0].result_code),
            (1, 0x92, 2),
            "unregistering a queued receiver completes its resultTo with preserved fields"
        );
        assert!(state.ordered_broadcasts.iter().all(|record| record.current_receiver != 0x102));

        assert!(state.finish_receiver(0x501, 111, Some("done".into()), None, false));
        assert_eq!(ordered_result(&mut state, 0x91), (111, Some("done".into())));
        assert!(state.ordered_broadcasts.is_empty());
        assert!(state.pending_ordered_broadcasts.is_empty());
    }

    #[test]
    fn abort_ordered_broadcast_releases_the_process_for_waiting_records() {
        let mut state = AmsState::new();
        install_ordered_test_receiver(&mut state, 0x101, "a.pkg", 30_002, 0x501, &["ord.A"], 9);
        install_ordered_test_receiver(&mut state, 0x102, "a.pkg", 30_002, 0x501, &["ord.B"], 9);
        for (action, result_to, code) in [("ord.A", 0x91, 1), ("ord.B", 0x92, 2)] {
            assert_eq!(
                state
                    .broadcast_with_options(
                        &IntentFacts::action(action),
                        result_to,
                        code,
                        None,
                        &BroadcastSender::system(),
                        BroadcastOptions::default(),
                    )
                    .expect("ordered"),
                1
            );
        }
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x101);
        assert!(state.finish_receiver(0x501, 77, Some("stop".into()), None, true));
        let pending = state.take_pending_receivers();
        assert_eq!(
            (pending.len(), pending[0].receiver, pending[0].result_code, pending[0].result_data.as_deref()),
            (2, 0x91, 77, Some("stop"))
        );
        assert_eq!(
            (pending[1].receiver, pending[1].result_code, pending[1].ordered),
            (0x102, 2, true)
        );
        assert!(state.finish_receiver(0x501, 88, Some("next".into()), None, false));
        assert_eq!(ordered_result(&mut state, 0x92), (88, Some("next".into())));
        assert!(state.ordered_broadcasts.is_empty());
    }

    #[test]
    fn process_death_skips_dead_ordered_targets_and_cleans_receivers() {
        let mut state = AmsState::new();
        install_ordered_test_receiver(&mut state, 0x101, "dead.pkg", 40_001, 0x501, &["ord.CHAIN"], 9);
        install_ordered_test_receiver(&mut state, 0x102, "dead.pkg", 40_001, 0x501, &["ord.CHAIN"], 8);
        install_ordered_test_receiver(
            &mut state,
            0x103,
            "dead.pkg",
            40_001,
            0x501,
            &["ord.CHAIN", "ord.OTHER"],
            7,
        );
        install_ordered_test_receiver(&mut state, 0x201, "live.pkg", 40_002, 0x502, &["ord.CHAIN"], 5);

        let initial = extra_bundle("k", "init");
        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.CHAIN"),
                    0x90,
                    5,
                    Some("start".into()),
                    &BroadcastSender::system(),
                    BroadcastOptions {
                        share_identity: false,
                        required_permissions: &[],
                        excluded_permissions: &[],
                        app_op: None,
                        result_extras: Some(&initial),
                        allowed_uids: None,
                    },
                )
                .expect("chain ordered"),
            4
        );
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x101);
        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.OTHER"),
                    0x93,
                    6,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("queued ordered"),
            1
        );
        assert!(state.take_pending_receivers().is_empty());

        let dead = state.process_died(Some(0x501), Some(40_001));
        assert_eq!(
            dead,
            vec![0x101, 0x102, 0x103],
            "all dynamic receivers owned by the dead process are removed"
        );
        assert!(state.receivers.iter().all(|receiver| receiver.receiver == 0x201));
        assert_eq!(state.receiver_callers.len(), 1);
        assert_eq!(state.receiver_callers.get(&0x201), Some(&0x502));
        let pending = state.take_pending_receivers();
        let live = pending
            .iter()
            .find(|receiver| receiver.receiver == 0x201)
            .expect("live process receives the chain broadcast");
        assert_eq!(
            (live.ordered, live.result_code, live.result_data.as_deref()),
            (true, 5, Some("start"))
        );
        assert_eq!(live.result_extras.as_ref(), Some(&initial));
        let queued = pending
            .iter()
            .find(|receiver| receiver.receiver == 0x93)
            .expect("queued broadcast completes its resultTo");
        assert_eq!((queued.result_code, queued.result_data.as_deref()), (6, None));
        assert!(state.finish_receiver(0x201, 55, Some("live".into()), None, false));
        assert_eq!(ordered_result(&mut state, 0x90), (55, Some("live".into())));
        assert!(state.ordered_broadcasts.is_empty());
        assert!(state.pending_ordered_broadcasts.is_empty());
    }

    #[test]
    fn manifest_ordered_process_death_completes_preserved_results() {
        let mut state = AmsState::new();
        state.manifests.packages.push(PackageRecord {
            package: "man.dead".into(),
            uid: 40_010,
            receivers: vec![DeclaredComponent {
                package: "man.dead".into(),
                class: "man.dead.Broadcast".into(),
                exported: true,
                permission: None,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["ord.MAN".into()],
                    priority: 9,
                    ..Filter::default()
                }],
            }],
            ..PackageRecord::default()
        });
        install_ordered_test_receiver(&mut state, 0x301, "man.dead", 40_010, 0, &["ord.Q"], 9);

        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.MAN"),
                    0x90,
                    7,
                    Some("init".into()),
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("manifest ordered"),
            1
        );
        assert_eq!(state.take_pending_manifest_receivers().len(), 1);
        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.Q"),
                    0x94,
                    8,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("queued dynamic ordered"),
            1
        );
        assert!(state.take_pending_receivers().is_empty());

        let dead = state.process_died(None, Some(40_010));
        assert_eq!(dead, vec![0x301]);
        assert!(state.pending_manifest_receivers.is_empty());
        assert!(state.receivers.is_empty());
        assert!(state.receiver_callers.is_empty());
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 2);
        let manifest_result = pending
            .iter()
            .find(|pending| pending.receiver == 0x90)
            .expect("dead manifest broadcast completes its resultTo");
        assert_eq!(
            (manifest_result.result_code, manifest_result.result_data.as_deref()),
            (7, Some("init"))
        );
        let queued_result = pending
            .iter()
            .find(|pending| pending.receiver == 0x94)
            .expect("dead queued broadcast completes its resultTo");
        assert_eq!(queued_result.result_code, 8);
        assert!(state.ordered_broadcasts.is_empty());
        assert!(state.pending_ordered_broadcasts.is_empty());
    }

    #[test]
    fn ordered_broadcast_timeout_advances_without_hanging_the_queue() {
        let mut state = AmsState::new();
        install_ordered_test_receiver(
            &mut state,
            0x101,
            "time.pkg",
            50_001,
            0x501,
            &["ord.T", "ord.WAIT"],
            9,
        );
        install_ordered_test_receiver(&mut state, 0x102, "time.pkg", 50_002, 0x502, &["ord.T"], 5);

        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.T"),
                    0x90,
                    1,
                    Some("init".into()),
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("ordered"),
            2
        );
        assert_eq!(state.take_pending_receivers()[0].receiver, 0x101);
        assert_eq!(
            state
                .broadcast_with_options(
                    &IntentFacts::action("ord.WAIT"),
                    0x91,
                    9,
                    None,
                    &BroadcastSender::system(),
                    BroadcastOptions::default(),
                )
                .expect("queued ordered"),
            1
        );
        assert!(state.take_pending_receivers().is_empty());
        let deadline = state
            .next_ordered_broadcast_deadline()
            .expect("active ordered broadcast has a deadline");
        assert!(!state.expire_ordered_broadcasts(deadline - std::time::Duration::from_millis(1)));
        assert_eq!(state.ordered_broadcasts.len(), 1);
        assert_eq!(state.pending_ordered_broadcasts.len(), 1);

        assert!(state.expire_ordered_broadcasts(deadline));
        let pending = state.take_pending_receivers();
        assert_eq!(pending.len(), 2, "timed-out process is released and both broadcasts advance");
        let next = pending
            .iter()
            .find(|receiver| receiver.receiver == 0x102)
            .expect("next receiver of the timed-out broadcast");
        assert_eq!(
            (next.result_code, next.result_data.as_deref()),
            (1, Some("init")),
            "timeout preserves the result fields"
        );
        let waiting = pending
            .iter()
            .find(|receiver| receiver.receiver == 0x101)
            .expect("waiting broadcast starts on the released process");
        assert_eq!(waiting.result_code, 9);

        assert!(state.finish_receiver(0x502, 22, Some("second".into()), None, false));
        assert_eq!(ordered_result(&mut state, 0x90), (22, Some("second".into())));
        assert!(state.finish_receiver(0x501, 33, Some("waiting".into()), None, false));
        assert_eq!(ordered_result(&mut state, 0x91), (33, Some("waiting".into())));
        assert!(state.ordered_broadcasts.is_empty());
        assert!(state.pending_ordered_broadcasts.is_empty());
    }

#[test]
fn service_process_name_keeps_the_declared_secondary_process() {
    let mut db = ManifestDb::new();
    db.service_processes.insert(
        ("pkg".into(), "pkg.Remote".into()),
        ("pkg:remote".into(), false),
    );
    db.service_processes.insert(
        ("pkg".into(), "pkg.Isolated".into()),
        ("pkg:iso".into(), true),
    );
    db.service_processes.insert(
        ("pkg".into(), "pkg.Local".into()),
        ("pkg".into(), false),
    );
    assert_eq!(db.service_process_name("pkg", "pkg.Remote"), "pkg:remote");
    assert_eq!(
        db.service_process_name("pkg", "pkg.Isolated"),
        "pkg:iso:pkg.Isolated"
    );
    assert_eq!(db.service_process_name("pkg", "pkg.Local"), "pkg");
    assert_eq!(db.service_process_name("pkg", "pkg.Unknown"), "pkg");
}

    #[test]
    fn empty_intents_match_no_component() {
        let db = db_with_fixture();
        let empty = IntentFacts::default();
        assert!(db.matching_activities(&empty).is_empty());
        assert!(db.matching_receivers(&empty).is_empty());
        assert!(db.resolve_activity(&empty).is_err());
        assert!(
            db.resolve_activity_start(&empty, false)
                .expect("resolve")
                .is_none()
        );
    }

    fn activity_record(package: &str, uid: i32, sdk: Option<u32>) -> PackageRecord {
        PackageRecord {
            package: package.into(),
            uid,
            target_sdk: sdk,
            ..PackageRecord::default()
        }
    }

    fn activity_component(package: &str, class: &str, action: &str, exported: bool) -> DeclaredComponent {
        DeclaredComponent {
            package: package.into(),
            class: class.into(),
            exported,
            launch_mode: 0,
            filters: vec![Filter {
                actions: vec![action.into()],
                categories: vec!["android.intent.category.DEFAULT".into()],
                ..Filter::default()
            }],
            permission: None,
        }
    }

    #[test]
    fn implicit_intent_filters_non_exported_activities_only_for_modern_callers() {
        let mut db = ManifestDb::new();
        let mut record = activity_record("app.pkg", 10_300, Some(34));
        record
            .activities
            .push(activity_component("app.pkg", "app.pkg.Hidden", "x.HIDDEN", false));
        record
            .activities
            .push(activity_component("app.pkg", "app.pkg.Shown", "x.SHOWN", true));
        db.packages.push(record);
        let hidden = IntentFacts::action("x.HIDDEN");
        assert!(
            db.resolve_activity_start(&hidden, false)
                .expect("resolve")
                .is_some(),
            "legacy callers may still resolve non-exported activities"
        );
        assert!(
            db.resolve_activity_start(&hidden, true).is_err(),
            "API 34 callers filter non-exported activities and reach the unresolved path"
        );
        let shown = IntentFacts::action("x.SHOWN");
        assert!(db
            .resolve_activity_start(&shown, true)
            .expect("resolve")
            .is_some());
        let mut packaged = IntentFacts::action("x.HIDDEN");
        packaged.package = Some("app.pkg".into());
        assert!(
            db.resolve_activity_start(&packaged, true)
                .expect("resolve")
                .is_some(),
            "an explicit package skips non-exported filtering"
        );

        let mut state = AmsState::new();
        state.manifests = db;
        raydo_parcel::registry::push_calling_identity(10_300, 1);
        assert!(state.caller_filters_non_exported_activities());
        raydo_parcel::registry::pop_calling_identity();
        raydo_parcel::registry::push_calling_identity(1000, 1);
        assert!(!state.caller_filters_non_exported_activities());
        raydo_parcel::registry::pop_calling_identity();
    }

    fn exporter(package: &str, uid: i32, action: &str, exported: bool, sdk: Option<u32>) -> PackageRecord {
        let mut record = activity_record(package, uid, sdk);
        record.receivers.push(DeclaredComponent {
            package: package.into(),
            class: format!("{package}.Receiver"),
            exported,
            launch_mode: 0,
            filters: vec![Filter {
                actions: vec![action.into()],
                ..Filter::default()
            }],
            permission: None,
        });
        record
    }

    #[test]
    fn excluded_permissions_and_app_op_skip_receivers() {
        let build = || {
            let mut state = state_with_uid_grant_sets(&[
                (10_300, "app.sender", &["android.permission.VIBRATE"]),
                (10_301, "app.holder", &["perm.EXCLUDED", "android.permission.VIBRATE"]),
                (10_302, "app.other", &["android.permission.VIBRATE"]),
            ]);
            state
                .manifests
                .packages
                .push(activity_record("app.sender", 10_300, Some(25)));
            state.manifests.packages.push(activity_record("app.holder", 10_301, Some(25)));
            state.manifests.packages.push(activity_record("app.other", 10_302, Some(25)));
            state
                .manifests
                .packages
                .push(exporter("app.holder", 10_301, "skip.ACTION", true, Some(25)));
            state
                .manifests
                .packages
                .push(exporter("app.other", 10_302, "skip.ACTION", true, Some(25)));
            state
        };
        let sender = BroadcastSender {
            uid: 10_300,
            package: "app.sender".into(),
        };
        let intent = IntentFacts::action("skip.ACTION");

        let mut state = build();
        let excluded = vec!["perm.EXCLUDED".to_string()];
        let count = state
            .broadcast_with_options(
                &intent,
                0,
                0,
                None,
                &sender,
                BroadcastOptions {
                    excluded_permissions: &excluded,
                    ..BroadcastOptions::default()
                },
            )
            .expect("broadcast");
        assert_eq!(count, 1);
        let manifest = run_manifest_receivers(&mut state);
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].package, "app.other");
        assert!(state
            .broadcast_skips
            .iter()
            .any(|skip| skip.reason == "excluded receiver permission perm.EXCLUDED"
                && skip.receiver_package == "app.holder"));

        // The options bundle `setRequireNoneOfPermissions` reaches the same skip.
        let mut state = build();
        let mut bundle = Bundle::new();
        bundle.put(
            BROADCAST_OPTION_REQUIRE_NONE,
            Value::StringArray(Some(vec![Some("perm.EXCLUDED".into())])),
        );
        let args = broadcast_args(&intent, Some(bundle), false);
        raydo_parcel::registry::push_calling_identity(10_300, 50);
        let _ = dispatch_ok(&mut state, "broadcastIntent", &args);
        raydo_parcel::registry::pop_calling_identity();
        let delivered = run_manifest_receivers(&mut state);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].package, "app.other");

        // WithFeature's excludedPermissions array reaches the same skip.
        let mut state = build();
        let mut args = broadcast_feature_args(&intent, None, false);
        args[9] = Value::StringArray(Some(vec![Some("perm.EXCLUDED".into())]));
        raydo_parcel::registry::push_calling_identity(10_300, 51);
        let _ = dispatch_ok(&mut state, "broadcastIntentWithFeature", &args);
        raydo_parcel::registry::pop_calling_identity();
        let delivered = run_manifest_receivers(&mut state);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].package, "app.other");

        // Broadcast appOp (VIBRATE): a denied package-mode receiver is skipped.
        let mut state = build();
        let mut ops = crate::declared::AppOpsState::new();
        ops.package_modes
            .insert((10_302, "app.other".into(), 3), crate::declared::MODE_IGNORED);
        state.appops = Some(std::sync::Arc::new(std::sync::Mutex::new(ops)));
        let count = state
            .broadcast_with_options(
                &intent,
                0,
                0,
                None,
                &sender,
                BroadcastOptions {
                    app_op: Some(3),
                    ..BroadcastOptions::default()
                },
            )
            .expect("broadcast");
        assert_eq!(count, 1, "app.holder has VIBRATE allowed, app.other denied");
        let manifest = run_manifest_receivers(&mut state);
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].package, "app.holder");
        assert!(state
            .broadcast_skips
            .iter()
            .any(|skip| skip.reason == "receiver app op 3 denied"
                && skip.receiver_package == "app.other"));

        // The raw broadcastIntentWithFeature appOp slot also reaches the check.
        let mut state = build();
        let mut ops = crate::declared::AppOpsState::new();
        ops.package_modes
            .insert((10_302, "app.other".into(), 3), crate::declared::MODE_IGNORED);
        state.appops = Some(std::sync::Arc::new(std::sync::Mutex::new(ops)));
        let mut args = broadcast_feature_args(&intent, None, false);
        args[11] = Value::Int(3);
        raydo_parcel::registry::push_calling_identity(10_300, 52);
        let _ = dispatch_ok(&mut state, "broadcastIntentWithFeature", &args);
        raydo_parcel::registry::pop_calling_identity();
        let delivered = run_manifest_receivers(&mut state);
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].package, "app.holder");
    }

    #[test]
    fn implicit_broadcasts_require_exported_receivers_for_api_34_senders() {
        let mut state = state_with_uid_grant_sets(&[(10_300, "app.sender", &[])]);
        state
            .manifests
            .packages
            .push(activity_record("app.sender", 10_300, Some(34)));
        state
            .manifests
            .packages
            .push(exporter("app.hidden", 10_301, "exp.ACTION", false, Some(25)));
        state
            .manifests
            .packages
            .push(exporter("app.shown", 10_302, "exp.ACTION", true, Some(25)));
        state.install_accepted_receiver(
            0x91,
            "app.dyn.hidden",
            10_303,
            None,
            ReceiverFilter {
                actions: vec!["exp.ACTION".into()],
                ..ReceiverFilter::default()
            },
            RECEIVER_NOT_EXPORTED,
        );
        state.install_accepted_receiver(
            0x92,
            "app.dyn.shown",
            10_304,
            None,
            ReceiverFilter {
                actions: vec!["exp.ACTION".into()],
                ..ReceiverFilter::default()
            },
            RECEIVER_EXPORTED,
        );
        let sender = BroadcastSender {
            uid: 10_300,
            package: "app.sender".into(),
        };
        let intent = IntentFacts::action("exp.ACTION");
        let count = state
            .broadcast_with_options(&intent, 0, 0, None, &sender, BroadcastOptions::default())
            .expect("broadcast");
        assert_eq!(count, 2, "only the exported manifest and dynamic receiver match");
        let manifest = run_manifest_receivers(&mut state);
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].package, "app.shown");
        let dynamic: Vec<u64> = state
            .take_pending_receivers()
            .into_iter()
            .map(|pending| pending.receiver)
            .collect();
        assert_eq!(dynamic, vec![0x92]);
        assert_eq!(
            state
                .broadcast_skips
                .iter()
                .filter(|skip| skip.reason == "implicit broadcast to non-exported receiver")
                .count(),
            2
        );
        state.broadcast_skips.clear();

        // The system sender is not filtered.
        let count = state
            .broadcast_with_options(
                &intent,
                0,
                0,
                None,
                &BroadcastSender::system(),
                BroadcastOptions::default(),
            )
            .expect("system broadcast");
        assert_eq!(count, 4);
    }

    #[test]
    fn implicit_manifest_broadcasts_skip_background_apps_unless_allowed_or_signature() {
        let mut state = state_with_uid_grant_sets(&[
            (10_300, "app.sender", &[]),
            (10_301, "app.target", &["dev.permission.SIG", "android.permission.VIBRATE"]),
        ]);
        {
            let mut store = state.runtime_permissions.as_ref().unwrap().lock().unwrap();
            store.set_declared_permissions(
                "app.target",
                &[raydo_apk::manifest::DeclaredPermission {
                    name: "dev.permission.SIG".into(),
                    label: None,
                    description: None,
                    group: None,
                    protection_level: Some("signature".into()),
                    background_permission: None,
                }],
            );
            store.set_install_time(
                "app.target",
                &[
                    "dev.permission.SIG".to_string(),
                    "android.permission.VIBRATE".to_string(),
                ],
            );
        }
        state
            .manifests
            .packages
            .push(activity_record("app.sender", 10_300, Some(34)));
        state
            .manifests
            .packages
            .push(exporter("app.target", 10_301, "bg.ACTION", true, Some(34)));
        state
            .manifests
            .packages
            .push(exporter("app.legacy", 10_302, "legacy.ACTION", true, Some(25)));
        let sender = BroadcastSender {
            uid: 10_300,
            package: "app.sender".into(),
        };

        let implicit = IntentFacts::action("bg.ACTION");
        let count = state
            .broadcast_with_options(&implicit, 0, 0, None, &sender, BroadcastOptions::default())
            .expect("implicit broadcast");
        assert_eq!(count, 0);
        assert_eq!(
            state.broadcast_skips.last().map(|skip| skip.reason.as_str()),
            Some("implicit broadcast to manifest receiver in background app")
        );
        state.broadcast_skips.clear();

        let explicit = IntentFacts {
            action: Some("bg.ACTION".into()),
            package: Some("app.target".into()),
            ..IntentFacts::default()
        };
        let count = state
            .broadcast_with_options(&explicit, 0, 0, None, &sender, BroadcastOptions::default())
            .expect("explicit package broadcast");
        assert_eq!(count, 1);
        run_manifest_receivers(&mut state);

        let include = IntentFacts {
            action: Some("bg.ACTION".into()),
            flags: FLAG_RECEIVER_INCLUDE_BACKGROUND,
            ..IntentFacts::default()
        };
        let count = state
            .broadcast_with_options(&include, 0, 0, None, &sender, BroadcastOptions::default())
            .expect("include background broadcast");
        assert_eq!(count, 1);
        run_manifest_receivers(&mut state);

        let excluded = IntentFacts {
            action: Some("bg.ACTION".into()),
            package: Some("app.target".into()),
            flags: FLAG_RECEIVER_EXCLUDE_BACKGROUND,
            ..IntentFacts::default()
        };
        let count = state
            .broadcast_with_options(&excluded, 0, 0, None, &sender, BroadcastOptions::default())
            .expect("exclude background broadcast");
        assert_eq!(count, 0);
        assert_eq!(
            state.broadcast_skips.last().map(|skip| skip.reason.as_str()),
            Some("implicit broadcast to manifest receiver in background app")
        );
        state.broadcast_skips.clear();

        let signature = vec!["dev.permission.SIG".to_string()];
        let count = state
            .broadcast_with_options(
                &implicit,
                0,
                0,
                None,
                &sender,
                BroadcastOptions {
                    required_permissions: &signature,
                    ..Default::default()
                },
            )
            .expect("signature required broadcast");
        assert_eq!(count, 1);
        run_manifest_receivers(&mut state);

        let normal = vec!["android.permission.VIBRATE".to_string()];
        let count = state
            .broadcast_with_options(
                &implicit,
                0,
                0,
                None,
                &sender,
                BroadcastOptions {
                    required_permissions: &normal,
                    ..Default::default()
                },
            )
            .expect("normal permission required broadcast");
        assert_eq!(count, 0);
        state.broadcast_skips.clear();

        let legacy = IntentFacts::action("legacy.ACTION");
        let count = state
            .broadcast_with_options(&legacy, 0, 0, None, &sender, BroadcastOptions::default())
            .expect("legacy broadcast");
        assert_eq!(count, 1);
        run_manifest_receivers(&mut state);
    }

    fn instrumentation_component(package: &str, class: &str) -> Value {
        Value::Parcelable(Parcelable::ordered(
            "android.content.ComponentName",
            vec![
                Value::Str(Some(package.into())),
                Value::Str(Some(class.into())),
            ],
        ))
    }

    #[test]
    fn start_instrumentation_answers_false_or_unsupported() {
        let mut state = AmsState::new();
        let args = |class: &str| {
            vec![
                instrumentation_component("dev.acos.fixtures.helloviews", class),
                Value::Str(Some("".into())),
                Value::Int(0),
                Value::Parcelable(Parcelable::Null),
                Value::Binder(None),
                Value::Binder(None),
                Value::Int(0),
                Value::Str(None),
            ]
        };
        assert_eq!(
            dispatch_ok(&mut state, "startInstrumentation", &args("pkg.NoSuchRunner")),
            vec![Value::Bool(false)]
        );
        let pms = crate::pms::PmsState::new();
        let package = pms.packages[0].package.package_name.clone();
        let runner = format!("{package}.Runner");
        let mut pms = pms;
        pms.packages[0]
            .instrumentations
            .push(raydo_apk::manifest::Instrumentation {
                name: runner.clone(),
                target_package: package.clone(),
                target_processes: None,
                handle_profiling: false,
                functional_test: false,
            });
        state.pms = Some(std::sync::Arc::new(std::sync::Mutex::new(pms)));
        let error = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("startInstrumentation"),
            &args(&runner),
        )
        .expect_err("declared instrumentation is not active");
        assert!(matches!(error, ServiceError::UnsupportedAndroidApi { .. }));
    }

    #[test]
    fn register_receiver_cross_user_requires_interact_across_users_full() {
        let mut state = state_with_uid_grant_sets(&[(10_500, "dev.reg", &[])]);
        let legacy = |user_id: i32| {
            vec![
                Value::Binder(None),
                Value::Str(Some("dev.reg".into())),
                Value::Binder(Some(raydo_parcel::BinderId(0x701))),
                Value::Parcelable(parcelable_filter(&["cross.ACTION"])),
                Value::Str(Some("".into())),
                Value::Int(user_id),
                Value::Int(RECEIVER_EXPORTED),
            ]
        };
        let feature = |user_id: i32| {
            vec![
                Value::Binder(None),
                Value::Str(Some("dev.reg".into())),
                Value::Str(None),
                Value::Str(Some("rec".into())),
                Value::Binder(Some(raydo_parcel::BinderId(0x702))),
                Value::Parcelable(parcelable_filter(&["cross.ACTION"])),
                Value::Str(Some("".into())),
                Value::Int(user_id),
                Value::Int(RECEIVER_EXPORTED),
            ]
        };
        raydo_parcel::registry::push_calling_identity(10_500, 200);
        for (method, args) in [
            ("registerReceiver", legacy(1)),
            ("registerReceiverWithFeature", feature(1)),
        ] {
            let error = dispatch(
                &mut state,
                "android.app.IActivityManager",
                &ams_method(method),
                &args,
            )
            .expect_err("cross-user registration needs permission");
            match error {
                ServiceError::Android { code, message } => {
                    assert_eq!(code, crate::exception::EX_SECURITY);
                    assert!(message.contains("INTERACT_ACROSS_USERS_FULL"), "{message}");
                }
                other => panic!("unexpected error {other:?}"),
            }
        }
        // Same user succeeds.
        dispatch_ok(&mut state, "registerReceiver", &legacy(0));
        raydo_parcel::registry::pop_calling_identity();

        // With INTERACT_ACROSS_USERS_FULL granted, user 1 succeeds.
        let mut granted = state_with_uid_grant_sets(&[(
            10_500,
            "dev.reg",
            &["android.permission.INTERACT_ACROSS_USERS_FULL"],
        )]);
        {
            let mut store = granted
                .runtime_permissions
                .as_ref()
                .unwrap()
                .lock()
                .unwrap();
            store.package = "dev.reg".into();
            store.grant_runtime("dev.reg", "android.permission.INTERACT_ACROSS_USERS_FULL");
        }
        raydo_parcel::registry::push_calling_identity(10_500, 201);
        dispatch_ok(&mut granted, "registerReceiverWithFeature", &feature(1));
        raydo_parcel::registry::pop_calling_identity();
    }

    #[test]
    fn new_task_start_flag_is_accepted() {
        assert!(check_start_flags(NEW_TASK, 0).is_ok());
        assert!(check_start_flags(0, 0).is_ok());
        assert!(check_start_flags(0x0000_0040, 0).is_err());
    }

    #[test]
    fn update_service_group_is_accepted_without_evicting_connections() {
        let mut state = AmsState::new();
        let args = [
            Value::Binder(Some(raydo_parcel::BinderId(1))),
            Value::Int(1),
            Value::Int(0),
        ];
        let reply = dispatch_ok(&mut state, "updateServiceGroup", &args);
        assert!(reply.is_empty());
    }

    #[test]
    fn named_isolated_service_instances_are_separate_processes() {
        const PKG: &str = "dev.raydo.browser";
        let mut state = AmsState::default();
        state.manifests.packages.push(PackageRecord {
            package: PKG.into(),
            uid: 10_100,
            services: ["Tab", "Plain"]
                .map(|class| DeclaredComponent {
                    package: PKG.into(),
                    class: format!("{PKG}.{class}"),
                    exported: false,
                    launch_mode: 0,
                    filters: vec![],
                    permission: None,
                })
                .to_vec(),
            ..PackageRecord::default()
        });
        state
            .manifests
            .service_processes
            .insert((PKG.into(), format!("{PKG}.Tab")), (format!("{PKG}:tab"), true));
        let tab = IntentFacts::explicit(PKG, format!("{PKG}.Tab"));
        for (connection, instance) in [(1, None), (2, Some("one")), (3, Some("two"))] {
            assert!(state.bind_service(connection, &tab, 1, instance).unwrap().is_some());
        }
        let processes: Vec<String> = state
            .take_spawn_requests()
            .into_iter()
            .inspect(|request| assert!(request.isolated))
            .map(|request| request.process_name)
            .collect();
        assert_eq!(
            processes,
            [
                "dev.raydo.browser:tab:dev.raydo.browser.Tab",
                "dev.raydo.browser:tab:dev.raydo.browser.Tab:one",
                "dev.raydo.browser:tab:dev.raydo.browser.Tab:two",
            ]
        );
        let plain = IntentFacts::explicit(PKG, format!("{PKG}.Plain"));
        for (intent, instance) in [(&tab, "bad-name"), (&plain, "one")] {
            assert!(matches!(
                state.bind_service(4, intent, 1, Some(instance)),
                Err(ServiceError::Android { code: crate::exception::EX_ILLEGAL_ARGUMENT, .. })
            ));
        }
    }

    #[test]
    fn close_system_dialogs_is_refused_from_target_31_and_dropped_below() {
        let mut state = AmsState::default();
        let sender = |package: &str| BroadcastSender { uid: 10_100, package: package.into() };
        for (package, target_sdk) in [("dev.raydo.old", 30), ("dev.raydo.new", 31)] {
            state.manifests.packages.push(PackageRecord {
                package: package.into(),
                uid: 10_100,
                activities: vec![],
                services: vec![],
                receivers: vec![],
                providers: vec![],
                target_sdk: Some(target_sdk),
                disabled: Default::default(),
                component_splits: Default::default(),
                component_attribution_tags: Default::default(),
            });
        }
        assert!(!state.check_can_close_system_dialogs(&sender("dev.raydo.old")).unwrap());
        assert!(state.check_can_close_system_dialogs(&sender("dev.raydo.new")).is_err());
        assert!(state.check_can_close_system_dialogs(&BroadcastSender::system()).unwrap());
    }
