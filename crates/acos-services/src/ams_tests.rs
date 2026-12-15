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
        let data = |suffix: Option<&str>, advanced: Option<&str>| acos_apk::manifest::IntentData {
            path_suffix: suffix.map(str::to_string),
            path_advanced_pattern: advanced.map(str::to_string),
            ..Default::default()
        };
        let component = acos_apk::manifest::Component {
            kind: acos_apk::manifest::ComponentKind::Activity,
            name: ".Main".into(),
            authorities: Vec::new(),
            exported: Some(true),
            launch_mode: None,
            process: None,
            permission: None,
            foreground_service_type: None,
            grant_uri_permissions: None,
            init_order: None,
            label: None,
            label_ref: None,
            intent_filters: vec![
                acos_apk::manifest::IntentFilter {
                    data: vec![data(Some(".pdf"), None)],
                    ..Default::default()
                },
                acos_apk::manifest::IntentFilter {
                    data: vec![data(None, Some("/item/[0-9]+"))],
                    ..Default::default()
                },
            ],
            target_activity: None,
            enabled: None,
            meta_data: Vec::new(),
            resizeable_activity: None,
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
        let component = |exported: Option<bool>, filters: usize| acos_apk::manifest::Component {
            kind: acos_apk::manifest::ComponentKind::Activity,
            name: ".Main".into(),
            authorities: Vec::new(),
            exported,
            launch_mode: None,
            process: None,
            permission: None,
            foreground_service_type: None,
            grant_uri_permissions: None,
            init_order: None,
            label: None,
            label_ref: None,
            intent_filters: vec![acos_apk::manifest::IntentFilter::default(); filters],
            target_activity: None,
            enabled: None,
            meta_data: Vec::new(),
            resizeable_activity: None,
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
            }],
            services: vec![DeclaredComponent {
                package: "dev.acos.fixtures.svcprovider".into(),
                class: "dev.acos.fixtures.svcprovider.EchoService".into(),
                exported: false,
                launch_mode: 0,
                filters: vec![],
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
            }],
            providers: vec![DeclaredProvider {
                package: "dev.acos.fixtures.svcprovider".into(),
                class: "dev.acos.fixtures.svcprovider.EchoProvider".into(),
                authority: "dev.acos.fixtures.svcprovider".into(),
                exported: false,
            }],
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
            .bind_service(0xabc, &intent, 0)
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
        state.bind_service(0xabc, &intent, 1).unwrap();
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

        state.bind_service(0x1, &intent, 0).unwrap().expect("plain");
        assert!(!state.services.contains_key(key), "a plain bind is no live work");
        assert!(state.take_spawn_requests().is_empty());

        state.bind_service(0x2, &intent, 1).unwrap().expect("auto");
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
            state.bind_service(0x1, &gms_action, 1).expect("no error"),
            None
        );
        assert!(!state.stop_service(&gms_action).expect("no error"));
        // An explicit component the manifest does not declare is the same answer.
        let missing = IntentFacts::explicit(
            "com.google.android.gms",
            "com.google.android.gms.chimera.GmsIntentOperationService",
        );
        assert_eq!(state.start_service(&missing).expect("no error"), None);
        assert_eq!(state.bind_service(0x2, &missing, 1).expect("no error"), None);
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
            .bind_service(0x3, &implicit, 1)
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
        assert_eq!(state.bind_service(1, &unrelated, 0).unwrap(), None);
        assert_eq!(prompts.lock().unwrap().gms_probes().total, 0);

        let gms = IntentFacts {
            action: Some("com.google.android.gms.common.internal.service.START".into()),
            package: Some("com.google.android.gms".into()),
            ..IntentFacts::default()
        };
        assert_eq!(state.bind_service(2, &gms, 1).unwrap(), None);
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
        let count = state.broadcast(&intent, 0, 0, None).expect("broadcast");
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
    fn an_ordered_broadcast_is_a_structured_unsupported() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::action("dev.acos.fixtures.svcprovider.ECHO");
        let err = state
            .broadcast(&intent, 0x99, 7, Some("done".into()))
            .expect_err("ordered delivery is not modelled");
        assert!(matches!(err, ServiceError::UnsupportedAndroidApi { .. }));
        assert!(
            state.take_pending_receivers().is_empty()
                && state.take_pending_manifest_receivers().is_empty(),
            "a refused broadcast delivers nothing at all"
        );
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
            .start_activity(&intent, 0x0000_0020, 0, 0)
            .expect_err("flags");
        assert!(matches!(err, ServiceError::UnsupportedAndroidApi { .. }));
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
        let count = state.broadcast(&targeted, 0, 0, None).unwrap();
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
        state.broadcast(&registered_only, 0, 0, None).unwrap();
        assert!(
            state.take_pending_manifest_receivers().is_empty(),
            "REGISTERED_ONLY never instantiates a manifest receiver"
        );
        let plain = IntentFacts::action("dev.acos.fixtures.svcprovider.ECHO");
        state.broadcast(&plain, 0, 0, None).unwrap();
        assert_eq!(state.take_pending_manifest_receivers().len(), 1);
    }

    /// `FLAG_ACTIVITY_RESET_TASK_IF_NEEDED` (`0x00200000`) is what RefApp's
    /// `LauncherActivity` sets on the `startActivity` that opens `MainActivity`
    /// (`0x10200000` with `NEW_TASK`). AOSP resets the task to its root only
    /// when an existing task is reused for a new root; ACOS's launch is always
    /// that task's root, so the flag has nothing to reset and the launch must
    /// not be refused (measured: the strict set turned RefApp's own onboarding
    /// launch into `UnsupportedOperationException` in `LauncherActivity`).
    #[test]
    fn reset_task_if_needed_is_accepted_and_launches() {
        let mut state = AmsState::new();
        state.manifests = db_with_fixture();
        let intent = IntentFacts::explicit(
            "dev.acos.fixtures.svcprovider",
            "dev.acos.fixtures.svcprovider.MainActivity",
        );
        assert_eq!(
            state
                .start_activity(&intent, 0x1020_0000, 0, -1)
                .expect("RESET_TASK_IF_NEEDED launches"),
            START_SUCCESS
        );
        assert_eq!(state.take_pending_launches().len(), 1);
    }

    /// W74-A: the `startActivity*` argument index map, pinned against the
    /// Android 14 `IActivityManager`/`IActivityTaskManager` proxy bytecode
    /// (`.cache/boot/android-34/dex/framework/classes.dex`). The proxy writes
    /// `requestCode` immediately before `startFlags`; the table below is the
    /// reference, and the `acos_aidl` layout is checked alongside it.
    #[test]
    fn start_activity_argument_indices_match_android_14_aidl() {
        use acos_aidl::WireOp;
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
            let Some(layout) = acos_aidl::lookup_by_name(interface, method) else {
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
        let method = acos_aidl::lookup_by_name("android.app.IActivityTaskManager", "startActivity")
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
        let method = acos_aidl::lookup_by_name("android.app.IActivityManager", "startService")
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
        let method = acos_aidl::lookup_by_name("android.app.IActivityManager", "isUserAMonkey")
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
        use acos_aidl::WireOp;
        let method =
            acos_aidl::lookup_by_name("android.app.IActivityManager", "addPackageDependency")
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
    fn start_not_found_is_negative_intent_not_resolved_and_home_resumes_tasks() {
        assert_eq!(START_NOT_FOUND, -91, "ActivityManager.START_INTENT_NOT_RESOLVED");

        let mut ams = AmsState::new();
        ams.manifests.packages.push(PackageRecord {
            package: "dev.acos.app".into(),
            uid: 10000,
            activities: vec![DeclaredComponent {
                package: "dev.acos.app".into(),
                class: "dev.acos.app.MainActivity".into(),
                exported: true,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["android.intent.action.MAIN".into()],
                    categories: vec!["android.intent.category.LAUNCHER".into()],
                    ..Filter::default()
                }],
            }],
            ..Default::default()
        });
        ams.manifests.packages.push(PackageRecord {
            package: "com.acos.launcher".into(),
            uid: 10001,
            activities: vec![DeclaredComponent {
                package: "com.acos.launcher".into(),
                class: "com.acos.launcher.LauncherActivity".into(),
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
            }],
            ..Default::default()
        });

        // Register adopted primary activity on tag 0.
        let primary_token = 0x1001u64;
        ams.register_adopted_activity(primary_token, "dev.acos.app", "dev.acos.app.MainActivity");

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
            component: Some(("dev.acos.app".into(), "dev.acos.app.MainActivity".into())),
            ..Default::default()
        };
        assert_eq!(
            ams.start_activity_with_caller(&launch_app, 0x1000_0000, 0, 0, None, Some(1))
                .expect("bring app to front"),
            START_SUCCESS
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
            actions: vec!["dev.acos.SHARE".into()],
            data_types: vec!["image".into()],
            ..ReceiverFilter::default()
        };
        let png = IntentFacts {
            action: Some("dev.acos.SHARE".into()),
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
            actions: vec!["dev.acos.VIEW".into()],
            schemes: vec!["https".into()],
            paths: vec![wanted.clone()],
            ..ReceiverFilter::default()
        };
        let other_path = IntentFacts {
            action: Some("dev.acos.VIEW".into()),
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
            intent: IntentFacts::action("android.intent.action.BATTERY_CHANGED"),
            result_code: 0,
            result_data: None,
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
        let mut stored = IntentFacts::action("dev.acos.STICKY");
        stored.extras.insert("v".into(), Extra::Int(1));
        state.set_sticky_broadcast(stored.clone());
        let mut ordered = IntentFacts::action("dev.acos.STICKY");
        ordered.extras.insert("v".into(), Extra::Int(2));
        let mut args = vec![Value::Int(0); 13];
        args[1] = Value::TypedObject(ordered.to_parcelable());
        args[3] = Value::Binder(Some(acos_parcel::BinderId(77)));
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
            actions: vec!["dev.acos.STICKY".into()],
            ..ReceiverFilter::default()
        };
        assert_eq!(state.matching_sticky_broadcasts(&filter), vec![stored]);
        let mut unordered = IntentFacts::action("dev.acos.STICKY");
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
        acos_parcel::registry::push_calling_identity(10_123, 4242);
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
        let _ = acos_parcel::registry::pop_calling_identity();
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
        acos_parcel::registry::push_calling_identity(crate::permissions::SYSTEM_UID, 1);
        let system = dispatch(
            &mut state,
            "android.app.IActivityManager",
            &ams_method("unbroadcastIntent"),
            &unbroadcast_args,
        );
        let _ = acos_parcel::registry::pop_calling_identity();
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
            package: "dev.acos.filtertest".into(),
            uid: 10_250,
            activities: vec![],
            services: vec![
                DeclaredComponent {
                    package: "dev.acos.filtertest".into(),
                    class: "dev.acos.filtertest.TextService".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.acos.filtertest.PROCESS".into()],
                        mime_types: vec!["text/plain".into()],
                        ..Filter::default()
                    }],
                },
                DeclaredComponent {
                    package: "dev.acos.filtertest".into(),
                    class: "dev.acos.filtertest.PlainService".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.acos.filtertest.PLAIN".into()],
                        ..Filter::default()
                    }],
                },
                DeclaredComponent {
                    package: "dev.acos.filtertest".into(),
                    class: "dev.acos.filtertest.PathService".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.acos.filtertest.OPEN".into()],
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
                },
            ],
            receivers: vec![
                DeclaredComponent {
                    package: "dev.acos.filtertest".into(),
                    class: "dev.acos.filtertest.TextReceiver".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.acos.filtertest.PROCESS".into()],
                        mime_types: vec!["text/plain".into()],
                        ..Filter::default()
                    }],
                },
                DeclaredComponent {
                    package: "dev.acos.filtertest".into(),
                    class: "dev.acos.filtertest.PlainReceiver".into(),
                    exported: true,
                    launch_mode: 0,
                    filters: vec![Filter {
                        actions: vec!["dev.acos.filtertest.PLAIN".into()],
                        ..Filter::default()
                    }],
                },
            ],
            providers: vec![],
        });
        state.manifests = db;

        let matching_mime = IntentFacts {
            action: Some("dev.acos.filtertest.PROCESS".into()),
            mime_type: Some("text/plain".into()),
            ..IntentFacts::default()
        };
        assert_eq!(
            state
                .manifests
                .find_service(&matching_mime)
                .map(|c| c.class),
            Some("dev.acos.filtertest.TextService".into())
        );
        assert_eq!(state.manifests.matching_services(&matching_mime).len(), 1);
        assert_eq!(
            state
                .manifests
                .matching_receivers(&matching_mime)
                .into_iter()
                .map(|c| c.class)
                .collect::<Vec<_>>(),
            vec!["dev.acos.filtertest.TextReceiver".to_string()]
        );
        assert_eq!(state.manifests.resolve_receivers(&matching_mime).len(), 1);

        let mismatched_mime = IntentFacts {
            action: Some("dev.acos.filtertest.PROCESS".into()),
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
            action: Some("dev.acos.filtertest.PLAIN".into()),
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
            action: Some("dev.acos.filtertest.PROCESS".into()),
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
            action: Some("dev.acos.filtertest.PROCESS".into()),
            data: Some("content://dev.acos.provider/doc/1".into()),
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
            action: Some("dev.acos.filtertest.OPEN".into()),
            data: Some("https://api.example.com/v1/items".into()),
            ..IntentFacts::default()
        };
        assert!(state.manifests.find_service(&path_ok).is_some());
        let path_bad = IntentFacts {
            action: Some("dev.acos.filtertest.OPEN".into()),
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
            package: "dev.acos.resolved".into(),
            uid: 10_251,
            activities: vec![],
            services: vec![DeclaredComponent {
                package: "dev.acos.resolved".into(),
                class: "dev.acos.resolved.DocService".into(),
                exported: true,
                launch_mode: 0,
                filters: vec![Filter {
                    actions: vec!["dev.acos.resolved.PROCESS".into()],
                    categories: vec![],
                    schemes: vec![],
                    authorities: vec![],
                    paths: vec![],
                    mime_types: vec!["text/plain".into()],
                }],
            }],
            receivers: vec![],
            providers: vec![],
        });
        state.manifests = db;

        let make_intent = |mime: Option<&str>| IntentFacts {
            action: Some("dev.acos.resolved.PROCESS".into()),
            data: Some("content://dev.acos.provider/doc/1".into()),
            mime_type: mime.map(str::to_string),
            package: Some("dev.acos.resolved".into()),
            ..IntentFacts::default()
        };

        let start_method =
            acos_aidl::lookup_by_name("android.app.IActivityManager", "startService").unwrap();
        let started = dispatch(
            &mut state,
            "android.app.IActivityManager",
            start_method,
            &[
                Value::Binder(None),
                Value::TypedObject(make_intent(None).to_parcelable()),
                Value::Str(Some("text/plain".into())),
                Value::Bool(false),
                Value::Str(Some("dev.acos.resolved".into())),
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
                Value::Str(Some("dev.acos.resolved".into())),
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
            acos_aidl::lookup_by_name("android.app.IActivityManager", "bindService").unwrap();
        let bound = dispatch(
            &mut state,
            "android.app.IActivityManager",
            bind_method,
            &[
                Value::Binder(None),
                Value::Binder(None),
                Value::TypedObject(make_intent(None).to_parcelable()),
                Value::Str(Some("text/plain".into())),
                Value::Binder(Some(acos_parcel::BinderId(99))),
                Value::Long(1),
                Value::Str(Some("dev.acos.resolved".into())),
                Value::Int(0),
            ],
        )
        .unwrap()
        .unwrap();
        assert_eq!(bound.reply, vec![Value::Int(1)]);

        let stop_method =
            acos_aidl::lookup_by_name("android.app.IActivityManager", "stopService").unwrap();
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
            package: "dev.acos.probe".into(),
            uid: 10001,
            activities: vec![],
            services: vec![],
            receivers: vec![DeclaredComponent {
                package: "dev.acos.probe".into(),
                class: "dev.acos.probe.AlarmReceiver".into(),
                exported: false,
                launch_mode: 0,
                filters: vec![],
            }],
            providers: vec![],
        });
        state.manifests = db;
        state.register_receiver(
            0x77,
            "dev.acos.probe",
            vec!["android.app.action.NEXT_ALARM_CLOCK_CHANGED".into()],
            vec![],
            0,
        );
        let explicit = IntentFacts::explicit("dev.acos.probe", "dev.acos.probe.AlarmReceiver");
        let count = state.broadcast(&explicit, 0, 0, None).unwrap();
        assert_eq!(count, 1);
        assert!(state.take_pending_receivers().is_empty());
        let manifest = state.take_pending_manifest_receivers();
        assert_eq!(manifest.len(), 1);
        assert_eq!(manifest[0].class, "dev.acos.probe.AlarmReceiver");
    }
