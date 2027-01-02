//! End-to-end tests for Tier 1 Slice B: Deep Links (`open_url`) and
//! File & Photo Picker (`content://com.raydo.picker/...`).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;

use raydo_parcel::{BinderId, Parcel};
use raydo_services::ams::{
    captured_start_code, AmsState, DataAuthority, DataPattern, DeclaredComponent, Extra, Filter,
    IntentFacts, LaunchOrigin, OpenUrlDelivery, PackageRecord, START_CAPTURED_BASE,
};
use raydo_services::capability_prompts::{CapabilityPromptState, PromptOptionKind, PromptTrigger};
use raydo_services::cursor::read_query_reply;
use raydo_services::error::{codes, ServiceError};
use raydo_services::host::ServiceHost;
use raydo_services::intents::{
    capture_eligible, IntentState, ACTION_CHOOSER, ACTION_CREATE_DOCUMENT, ACTION_GET_CONTENT,
    ACTION_OPEN_DOCUMENT, ACTION_PICK, EXTRA_INTENT, EXTRA_TITLE, FLAG_GRANT_READ_URI_PERMISSION,
    ReplyRefusal,
};
use raydo_services::picker_provider::{CONTENT_PROVIDER_DESCRIPTOR, PICKER_AUTHORITY};
use raydo_services::registry::install_with_handles;
use raydo_services::value::{Parcelable, Value};

fn deep_link_ams() -> AmsState {
    let mut ams = AmsState::new();
    ams.manifests.packages.push(PackageRecord {
        package: "dev.raydo.shop".into(),
        uid: 10042,
        activities: vec![
            DeclaredComponent {
                package: "dev.raydo.shop".into(),
                class: "dev.raydo.shop.MainActivity".into(),
                exported: true,
                launch_mode: 1, // singleTop
                filters: vec![
                    Filter {
                        actions: vec!["android.intent.action.VIEW".into()],
                        categories: vec![
                            "android.intent.category.DEFAULT".into(),
                            "android.intent.category.BROWSABLE".into(),
                        ],
                        schemes: vec!["myapp".into()],
                        authorities: vec![DataAuthority {
                            host: Some("product".into()),
                            port: -1,
                            wild: false,
                        }],
                        paths: vec![DataPattern {
                            pattern: Some("/item/".into()),
                            kind: 1, // PATTERN_PREFIX
                        }],
                        mime_types: Vec::new(),
                        priority: 0,
                    },
                    Filter {
                        actions: vec!["android.intent.action.VIEW".into()],
                        categories: vec![
                            "android.intent.category.DEFAULT".into(),
                            "android.intent.category.BROWSABLE".into(),
                        ],
                        schemes: vec!["https".into()],
                        authorities: vec![DataAuthority {
                            host: Some("*.shop.example".into()),
                            port: 8443,
                            wild: true,
                        }],
                        paths: vec![DataPattern {
                            pattern: Some("/p/.*".into()),
                            kind: 2, // PATTERN_SIMPLE_GLOB
                        }],
                        mime_types: Vec::new(),
                        priority: 0,
                    },
                ],
                permission: None,
            },
            DeclaredComponent {
                package: "dev.raydo.shop".into(),
                class: "dev.raydo.shop.DetailActivity".into(),
                exported: true,
                launch_mode: 0, // standard
                filters: vec![Filter {
                    actions: vec!["android.intent.action.VIEW".into()],
                    categories: vec![
                        "android.intent.category.DEFAULT".into(),
                        "android.intent.category.BROWSABLE".into(),
                    ],
                    schemes: vec!["https".into()],
                    authorities: vec![DataAuthority {
                        host: Some("shop.example".into()),
                        port: -1,
                        wild: false,
                    }],
                    paths: vec![DataPattern {
                        pattern: Some("/promo".into()),
                        kind: 0, // PATTERN_LITERAL
                    }],
                    mime_types: Vec::new(),
                    priority: 0,
                }],
                permission: None,
            },
        ],
        ..Default::default()
    });
    ams
}

#[test]
fn open_url_matches_custom_scheme_and_delivers_on_new_intent_when_single_top() {
    let mut ams = deep_link_ams();
    let token = 0x1001u64;
    ams.register_adopted_activity(token, "dev.raydo.shop", "dev.raydo.shop.MainActivity");

    // Matching custom scheme + host + pathPrefix with query string stripped for path matching.
    let outcome = ams
        .open_url("myapp://product/item/42?ref=banner#top", None, None, 0)
        .expect("custom scheme matches singleTop MainActivity");
    assert_eq!(outcome.delivery, OpenUrlDelivery::NewIntent);
    assert_eq!(outcome.package, "dev.raydo.shop");
    assert_eq!(outcome.class, "dev.raydo.shop.MainActivity");
    assert_eq!(outcome.token, token);

    let (ni_token, ni_intent) = ams
        .take_pending_new_intent(0)
        .expect("onNewIntent must be queued for primary process");
    assert_eq!(ni_token, token);
    assert_eq!(ni_intent.action.as_deref(), Some("android.intent.action.VIEW"));
    assert_eq!(
        ni_intent.data.as_deref(),
        Some("myapp://product/item/42?ref=banner#top")
    );
    assert!(ni_intent
        .categories
        .iter()
        .any(|c| c == "android.intent.category.BROWSABLE"));
    assert!(ams.pending_launches.is_empty());
}

#[test]
fn open_url_matches_https_wildcard_port_glob_and_launches_standard_activity() {
    let mut ams = deep_link_ams();

    // Wildcard subdomain + explicit port + pathPattern glob launches MainActivity when not running.
    let first = ams
        .open_url("https://EU.SHOP.EXAMPLE:8443/p/sku-9?utm=1", None, None, 0)
        .expect("wildcard https host+port+glob matches");
    assert_eq!(first.delivery, OpenUrlDelivery::Launch);
    assert_eq!(first.class, "dev.raydo.shop.MainActivity");
    assert_eq!(ams.pending_launches.len(), 1);
    assert_eq!(ams.pending_launches[0].origin, LaunchOrigin::Host);

    // Literal path on standard activity launches a fresh instance.
    let second = ams
        .open_url("https://shop.example/promo?code=SAVE", None, None, 0)
        .expect("literal path matches DetailActivity");
    assert_eq!(second.delivery, OpenUrlDelivery::Launch);
    assert_eq!(second.class, "dev.raydo.shop.DetailActivity");

    // Calling open_url again with FLAG_ACTIVITY_SINGLE_TOP reuses the top standard activity.
    const FLAG_ACTIVITY_SINGLE_TOP: i32 = 0x2000_0000;
    let third = ams
        .open_url(
            "https://shop.example/promo?code=AGAIN",
            None,
            None,
            FLAG_ACTIVITY_SINGLE_TOP,
        )
        .expect("singleTop flag reuses top DetailActivity");
    assert_eq!(third.delivery, OpenUrlDelivery::NewIntent);
    assert_eq!(third.token, second.token);
}

#[test]
fn open_url_fails_honestly_with_start_not_found_and_never_captures() {
    let mut ams = deep_link_ams();
    let intents = std::sync::Arc::new(std::sync::Mutex::new(IntentState::new()));
    ams.intents = Some(std::sync::Arc::clone(&intents));

    for unmatched in [
        "myapp://wronghost/item/42",
        "myapp://product/other/42",
        "https://eu.shop.example:9999/p/sku-9",
        "https://unmatched.example/foo",
        "unknownscheme://hello",
    ] {
        let err = ams
            .open_url(unmatched, None, None, 0)
            .expect_err(&format!("{unmatched} must fail with START_NOT_FOUND"));
        assert_eq!(err.code(), codes::START_NOT_FOUND);
        assert!(matches!(err, ServiceError::StartNotFound { .. }));
    }
    assert!(
        intents.lock().unwrap().list().is_empty(),
        "unmatched open_url must never silently fall back to external capture"
    );
}

#[test]
fn picker_actions_and_chooser_wrapper_are_captured_and_emit_prompts() {
    let mut intents = IntentState::new();
    let mut prompts = CapabilityPromptState::new();

    // 1. OPEN_DOCUMENT
    let open_doc = IntentFacts {
        action: Some(ACTION_OPEN_DOCUMENT.into()),
        mime_type: Some("image/*".into()),
        categories: vec!["android.intent.category.OPENABLE".into()],
        ..Default::default()
    };
    assert!(capture_eligible(&open_doc));
    let cap1 = intents.capture(&open_doc, 0, 101, true, 1_000).expect("captured");
    assert!(cap1.is_picker());
    assert!(!cap1.is_create_document());
    let prompt1 = prompts.record_captured_intent(&cap1);
    assert_eq!(prompt1.trigger, PromptTrigger::IntentCaptured);
    assert_eq!(prompt1.options[0].kind, PromptOptionKind::FilePicker);
    assert_eq!(prompt1.options[0].capture_seq, Some(cap1.seq));
    assert_eq!(prompt1.options[0].accept.as_deref(), Some("image/*"));
    assert_eq!(prompt1.options[1].kind, PromptOptionKind::CancelPicker);

    // 2. CREATE_DOCUMENT with EXTRA_TITLE
    let mut extras = BTreeMap::new();
    extras.insert(EXTRA_TITLE.into(), Extra::String("report.csv".into()));
    let create_doc = IntentFacts {
        action: Some(ACTION_CREATE_DOCUMENT.into()),
        mime_type: Some("text/csv".into()),
        extras,
        ..Default::default()
    };
    let cap2 = intents.capture(&create_doc, 0, 102, true, 2_000).expect("captured");
    assert!(cap2.is_picker());
    assert!(cap2.is_create_document());
    assert_eq!(cap2.suggested_filename(), Some("report.csv"));

    // 3. ACTION_CHOOSER wrapping ACTION_GET_CONTENT
    let inner = IntentFacts {
        action: Some(ACTION_GET_CONTENT.into()),
        mime_type: Some("application/pdf".into()),
        ..Default::default()
    };
    let mut chooser_extras = BTreeMap::new();
    chooser_extras.insert(EXTRA_INTENT.into(), Extra::Parcelable(inner.to_parcelable()));
    let chooser = IntentFacts {
        action: Some(ACTION_CHOOSER.into()),
        extras: chooser_extras,
        ..Default::default()
    };
    assert!(capture_eligible(&chooser));
    let cap3 = intents.capture(&chooser, 0, 103, true, 3_000).expect("captured");
    assert!(cap3.is_picker());
    assert_eq!(cap3.wrapped_action.as_deref(), Some(ACTION_GET_CONTENT));
    assert_eq!(cap3.effective_mime_type(), Some("application/pdf"));

    // A chooser's own EXTRA_TITLE is the dialog title; the wrapped picker's
    // EXTRA_TITLE is the suggested file name and wins.
    let mut inner_extras = BTreeMap::new();
    inner_extras.insert(EXTRA_TITLE.into(), Extra::String("report.csv".into()));
    let titled_inner = IntentFacts {
        action: Some(ACTION_CREATE_DOCUMENT.into()),
        mime_type: Some("text/csv".into()),
        extras: inner_extras,
        ..Default::default()
    };
    let mut outer_extras = BTreeMap::new();
    outer_extras.insert(
        EXTRA_INTENT.into(),
        Extra::Parcelable(titled_inner.to_parcelable()),
    );
    outer_extras.insert(EXTRA_TITLE.into(), Extra::String("Save as".into()));
    let titled_chooser = IntentFacts {
        action: Some(ACTION_CHOOSER.into()),
        extras: outer_extras,
        ..Default::default()
    };
    let titled = intents
        .capture(&titled_chooser, 0, 105, true, 3_500)
        .expect("captured");
    assert_eq!(titled.suggested_filename(), Some("report.csv"));

    // 4. ACTION_PICK with data URI (e.g. MediaStore Images URI) and no MIME type
    let pick_uri = IntentFacts {
        action: Some(ACTION_PICK.into()),
        data: Some("content://media/external/images/media".into()),
        ..Default::default()
    };
    assert!(capture_eligible(&pick_uri));
    let cap4 = intents.capture(&pick_uri, 0, 104, true, 4_000).expect("captured");
    assert!(cap4.is_picker());

    // Scripted result preserves URI permission grant flags.
    let scripted = intents
        .script_result_with_flags(
            Some(cap1.seq),
            Some(-1),
            Some("content://com.raydo.picker/1/photo.png".into()),
            Some("image/png".into()),
            None,
            FLAG_GRANT_READ_URI_PERMISSION,
            BTreeMap::new(),
        )
        .expect("script result");
    assert_eq!(scripted.flags, FLAG_GRANT_READ_URI_PERMISSION);
}

fn write_attribution_source(parcel: &mut Parcel) {
    let attr = Parcelable::ordered(
        "android.content.AttributionSource",
        vec![
            Value::Int(0),
            Value::Int(1000),
            Value::Int(10000),
            Value::Str(Some("dev.raydo.test".into())),
            Value::Str(None),
            Value::Binder(None),
            Value::StringArray(None),
            Value::List(None),
        ],
    );
    raydo_services::parcelable::write_payload(parcel, &attr).expect("write AttributionSource");
}

fn write_string_uri(parcel: &mut Parcel, uri: &str) {
    let p = Parcelable::ordered(
        "android.net.Uri",
        vec![Value::Int(1), Value::Str8(Some(uri.to_string()))],
    );
    raydo_services::parcelable::write_payload(parcel, &p).expect("write Uri");
}

#[test]
fn picker_content_provider_serves_fd_cursor_and_mime_over_binder() {
    let dir = std::env::temp_dir().join(format!(
        "raydo-picker-binder-test-{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let sample = dir.join("receipt.pdf");
    let expected_bytes = b"%PDF-1.7\nACOS picker payload\n%%EOF";
    std::fs::write(&sample, expected_bytes).expect("write sample");

    let mut host = ServiceHost::new();
    let live = install_with_handles(&mut host);

    let entry = live
        .picker
        .lock()
        .unwrap()
        .register_file(&sample, None, None, false)
        .expect("register file");
    assert!(entry.uri.starts_with("content://com.raydo.picker/1/"));
    assert_eq!(entry.mime_type, "application/pdf");

    // Look up the com.raydo.picker binder through ATMS's ProviderRegistry (the
    // same table IActivityManager.getContentProvider consults).
    let picker_binder = {
        let mut atms = live.atms.lock().unwrap();
        let provider_entry = atms
            .provider_registry
            .acquire("getContentProvider", PICKER_AUTHORITY, "dev.raydo.test")
            .expect("com.raydo.picker must be registered in ProviderRegistry");
        BinderId(provider_entry.binder)
    };

    // 1. openFile (code 14) -> ParcelFileDescriptor carrying real OS fd.
    let mut req = Parcel::new();
    req.write_interface_token(CONTENT_PROVIDER_DESCRIPTOR).unwrap();
    write_attribution_source(&mut req);
    write_string_uri(&mut req, &entry.uri);
    req.write_string16("r").unwrap();
    req.write_strong_binder_opt(None);
    req.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(picker_binder, 14, &mut req, &mut reply, 0)
        .expect("openFile transact");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "PFD present");
    assert_eq!(reply.read_int32().unwrap(), 0, "no commFd");
    let raw_fd = reply
        .read_file_descriptor()
        .expect("read fd")
        .expect("non-null fd");
    let fd_borrowed = reply
        .borrowed_file_descriptor(raw_fd)
        .expect("parcel owns fd");
    let mut file = File::from(fd_borrowed.try_clone_to_owned().expect("clone fd"));
    let mut got = Vec::new();
    file.read_to_end(&mut got).expect("read from binder fd");
    assert_eq!(got, expected_bytes);

    // 2. openAssetFile (code 15) -> ParcelFileDescriptor + offset=0 +
    //    UNKNOWN_LENGTH (a whole file; a declared length breaks
    //    openFileDescriptor and bounds openOutputStream).
    let mut req = Parcel::new();
    req.write_interface_token(CONTENT_PROVIDER_DESCRIPTOR).unwrap();
    write_attribution_source(&mut req);
    write_string_uri(&mut req, &entry.uri);
    req.write_string16("r").unwrap();
    req.write_strong_binder_opt(None);
    req.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(picker_binder, 15, &mut req, &mut reply, 0)
        .expect("openAssetFile transact");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_int32().unwrap(), 1, "AFD present");
    assert_eq!(reply.read_int32().unwrap(), 0, "no commFd");
    let _afd_fd = reply.read_file_descriptor().expect("read afd fd");
    assert_eq!(reply.read_int64().unwrap(), 0, "mStartOffset");
    assert_eq!(reply.read_int64().unwrap(), -1, "mLength is UNKNOWN_LENGTH");
    assert_eq!(reply.read_int32().unwrap(), 0, "mExtras null");

    // 2b. openTypedAssetFile (code 23): a matching filter and */* open the
    //     file; any other type is a FileNotFoundException (DatabaseUtils code 1).
    for (filter, matches) in [
        ("application/pdf", true),
        ("application/*", true),
        ("*/*", true),
        ("image/png", false),
    ] {
        let mut req = Parcel::new();
        req.write_interface_token(CONTENT_PROVIDER_DESCRIPTOR).unwrap();
        write_attribution_source(&mut req);
        write_string_uri(&mut req, &entry.uri);
        req.write_string16(filter).unwrap();
        raydo_services::parcelable::write_bundle(&mut req, None).unwrap();
        req.write_strong_binder_opt(None);
        req.set_data_position(0);
        let mut reply = Parcel::new();
        host.transact(picker_binder, 23, &mut req, &mut reply, 0)
            .expect("openTypedAssetFile transact");
        reply.set_data_position(0);
        if matches {
            assert_eq!(reply.read_int32().unwrap(), 0, "no exception for {filter}");
            assert_eq!(reply.read_int32().unwrap(), 1, "AFD present");
            assert_eq!(reply.read_int32().unwrap(), 0, "no commFd");
            let _fd = reply.read_file_descriptor().expect("typed fd");
            assert_eq!(reply.read_int64().unwrap(), 0, "mStartOffset");
            assert_eq!(reply.read_int64().unwrap(), -1, "mLength");
        } else {
            assert_eq!(reply.read_int32().unwrap(), 1, "FileNotFoundException");
            let message = reply.read_string16().unwrap().expect("message");
            assert!(message.contains("image/png"), "{message}");
        }
    }

    // 2c. createCancellationSignal (code 24) -> a null ICancellationSignal.
    let mut req = Parcel::new();
    req.write_interface_token(CONTENT_PROVIDER_DESCRIPTOR).unwrap();
    req.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(picker_binder, 24, &mut req, &mut reply, 0)
        .expect("createCancellationSignal transact");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(reply.read_strong_binder().expect("binder"), None);

    // 3. query (code 1) -> BulkCursorDescriptor + inline CursorWindow.
    let mut req = Parcel::new();
    req.write_interface_token(CONTENT_PROVIDER_DESCRIPTOR).unwrap();
    write_attribution_source(&mut req);
    write_string_uri(&mut req, &entry.uri);
    req.write_int32(3); // projection count
    req.write_string16("_display_name").unwrap();
    req.write_string16("_size").unwrap();
    req.write_string16("mime_type").unwrap();
    raydo_services::parcelable::write_bundle(&mut req, None).unwrap();
    req.write_strong_binder_opt(None); // observer
    req.write_strong_binder_opt(None); // cancellation signal
    req.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(picker_binder, 1, &mut req, &mut reply, 0)
        .expect("query transact");
    reply.set_data_position(0);
    let desc = read_query_reply(&mut reply)
        .expect("decode BulkCursorDescriptor")
        .expect("cursor present");
    assert_eq!(desc.count, 1);
    assert_eq!(desc.column_names, vec!["_display_name", "_size", "mime_type"]);
    let win = desc.window.expect("inline CursorWindow");
    assert_eq!(win.string(0, 0).as_deref(), Some("receipt.pdf"));
    assert_eq!(win.long(0, 1), Some(expected_bytes.len() as i64));
    assert_eq!(win.string(0, 2).as_deref(), Some("application/pdf"));

    // 4. getType (code 2) -> "application/pdf".
    let mut req = Parcel::new();
    req.write_interface_token(CONTENT_PROVIDER_DESCRIPTOR).unwrap();
    write_attribution_source(&mut req);
    write_string_uri(&mut req, &entry.uri);
    req.set_data_position(0);
    let mut reply = Parcel::new();
    host.transact(picker_binder, 2, &mut req, &mut reply, 0)
        .expect("getType transact");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().unwrap(), 0, "no exception");
    assert_eq!(
        reply.read_string16().unwrap().as_deref(),
        Some("application/pdf")
    );

    // 5. Path traversal attempt over Binder is refused.
    let mut req = Parcel::new();
    req.write_interface_token(CONTENT_PROVIDER_DESCRIPTOR).unwrap();
    write_attribution_source(&mut req);
    write_string_uri(&mut req, "content://com.raydo.picker/1/../../etc/passwd");
    req.write_string16("r").unwrap();
    req.write_strong_binder_opt(None);
    req.set_data_position(0);
    let mut reply = Parcel::new();
    assert!(
        host.transact(picker_binder, 14, &mut req, &mut reply, 0)
            .is_err(),
        "path traversal URI must be refused over Binder"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// One `ACTION_VIEW` activity of `dev.raydo.rank` over `https://example.com`.
fn view_activity(
    class: &str,
    exported: bool,
    launch_mode: i32,
    paths: &[(&str, i32)],
) -> DeclaredComponent {
    DeclaredComponent {
        package: "dev.raydo.rank".into(),
        class: format!("dev.raydo.rank.{class}"),
        exported,
        launch_mode,
        filters: vec![Filter {
            actions: vec!["android.intent.action.VIEW".into()],
            categories: vec![
                "android.intent.category.DEFAULT".into(),
                "android.intent.category.BROWSABLE".into(),
            ],
            schemes: vec!["https".into()],
            authorities: vec![DataAuthority {
                host: Some("example.com".into()),
                port: -1,
                wild: false,
            }],
            paths: paths
                .iter()
                .map(|(pattern, kind)| DataPattern {
                    pattern: Some((*pattern).into()),
                    kind: *kind,
                })
                .collect(),
            mime_types: Vec::new(),
            priority: 0,
        }],
        permission: None,
    }
}

fn ams_with(activities: Vec<DeclaredComponent>) -> AmsState {
    let mut ams = AmsState::new();
    ams.manifests.packages.push(PackageRecord {
        package: "dev.raydo.rank".into(),
        uid: 10043,
        activities,
        ..Default::default()
    });
    ams
}

#[test]
fn open_url_ranks_only_the_constraints_that_match_the_url() {
    // `/admin` is a literal that does not match; it must not lift prefix `/`
    // above the filter whose prefix `/docs` does match.
    let broad = view_activity("Broad", true, 0, &[("/", 1), ("/admin", 0)]);
    let docs = view_activity("Docs", true, 0, &[("/docs", 1)]);
    let literal = view_activity("Literal", true, 0, &[("/docs/item", 0)]);
    let intent = IntentFacts {
        action: Some("android.intent.action.VIEW".into()),
        data: Some("https://example.com/docs/item".into()),
        ..IntentFacts::default()
    };
    assert_eq!(
        broad.filters[0].specificity(&intent),
        docs.filters[0].specificity(&intent),
        "both are one matching prefix"
    );
    assert!(literal.filters[0].specificity(&intent) > docs.filters[0].specificity(&intent));

    // Install order breaks the tie, so the narrower handler comes first.
    let mut ams = ams_with(vec![docs.clone(), broad.clone()]);
    let outcome = ams
        .open_url("https://example.com/docs/item", None, None, 0)
        .expect("matched");
    assert_eq!(outcome.class, "dev.raydo.rank.Docs");
    let mut ams = ams_with(vec![broad, docs, literal]);
    let outcome = ams
        .open_url("https://example.com/docs/item", None, None, 0)
        .expect("matched");
    assert_eq!(outcome.class, "dev.raydo.rank.Literal");
}

#[test]
fn open_url_matches_filter_paths_against_the_decoded_uri_path() {
    // `IntentFilter.matchData` compares `Uri.getPath()`, which is decoded.
    let mut ams = ams_with(vec![
        view_activity("Host", true, 0, &[]),
        view_activity("Literal", true, 0, &[("/promo", 0)]),
        view_activity("Spaced", true, 0, &[("/a b+é", 0)]),
    ]);
    for (url, class) in [
        ("https://example.com/promo", "Literal"),
        ("https://example.com/%70romo", "Literal"),
        ("https://example.com/%70%72omo?q=%2F#%70", "Literal"),
        ("https://example.com/a%20b+%C3%A9", "Spaced"),
        ("https://example.com/promo%3Fq", "Host"),
        ("https://example.com/%2570romo", "Host"),
        ("https://example.com/%zzpromo%4", "Host"),
    ] {
        let outcome = ams.open_url(url, None, None, 0).expect(url);
        assert_eq!(outcome.class, format!("dev.raydo.rank.{class}"), "{url}");
        assert_eq!(outcome.url, url, "the app receives the URL as given");
    }
}

#[test]
fn open_url_never_launches_a_non_exported_activity() {
    let mut ams = ams_with(vec![view_activity("Private", false, 0, &[])]);
    let err = ams
        .open_url("https://example.com/x", None, None, 0)
        .expect_err("a non-exported activity is not reachable from the host");
    assert_eq!(err.code(), codes::START_NOT_FOUND);
    assert!(ams.pending_launches.is_empty());

    // A more specific private filter does not shadow an exported one.
    let mut ams = ams_with(vec![
        view_activity("Private", false, 0, &[("/x", 0)]),
        view_activity("Public", true, 0, &[]),
    ]);
    let outcome = ams
        .open_url("https://example.com/x", None, None, 0)
        .expect("the exported activity handles it");
    assert_eq!(outcome.class, "dev.raydo.rank.Public");
}

#[test]
fn a_new_intent_queued_before_the_launch_is_bound_follows_the_bound_token() {
    let mut ams = ams_with(vec![view_activity("Single", true, 1, &[])]);
    let first = ams
        .open_url("https://example.com/one", None, None, 0)
        .expect("cold launch");
    let second = ams
        .open_url("https://example.com/two", None, None, 0)
        .expect("same cold singleTop activity");
    assert_eq!(second.delivery, OpenUrlDelivery::NewIntent);
    assert_eq!(second.token, first.token);
    assert!(
        ams.take_pending_new_intent(0).is_none(),
        "a placeholder token names no process: the entry waits for the binding"
    );

    // The host binds the launch to a token of process 2.
    let bound = (1u64 << 32) | (2u64 << 34) | 7;
    ams.take_launch(first.token).expect("pending launch");
    ams.bind_launch_token(first.token, bound);
    assert!(ams.take_pending_new_intent(0).is_none());
    let (token, intent) = ams.take_pending_new_intent(2).expect("delivered to tag 2");
    assert_eq!(token, bound);
    assert_eq!(intent.data.as_deref(), Some("https://example.com/two"));
}

#[test]
fn captures_name_their_requester_and_refuse_answers_that_cannot_reach_it() {
    const SECONDARY: u32 = 2;
    let token = |tag: u32, wire: u64| (1u64 << 32) | (u64::from(tag) << 34) | wire;
    let intents = std::sync::Arc::new(std::sync::Mutex::new(IntentState::new()));
    let mut ams = AmsState::new();
    ams.intents = Some(std::sync::Arc::clone(&intents));
    let pick = IntentFacts {
        action: Some(ACTION_OPEN_DOCUMENT.into()),
        ..IntentFacts::default()
    };
    let mut ask = |tag: u32, requester: u64, request_code: i32| {
        ams.start_activity_with_caller(&pick, 0, requester, request_code, None, Some(tag))
            .expect("captured");
        intents.lock().unwrap().last().expect("capture").seq
    };
    let primary = ask(0, token(0, 1), 7);
    let secondary = ask(SECONDARY, token(SECONDARY, 1), 7);
    {
        let state = intents.lock().unwrap();
        let capture = state.by_seq(secondary).expect("secondary capture");
        assert_eq!(capture.origin.process_tag, SECONDARY);
        assert_eq!(capture.origin.requester, token(SECONDARY, 1));
        assert_eq!(capture.to_json()["process_tag"], SECONDARY);
        // The same request code in another process is not ambiguous.
        assert_eq!(state.reply_refusal(primary), None);
        assert_eq!(state.reply_refusal(secondary), None);
    }
    // Another activity of that process reuses the code: answers are routed by
    // capture, so both stay answerable.
    let newer = ask(SECONDARY, token(SECONDARY, 2), 7);
    {
        let state = intents.lock().unwrap();
        assert_eq!(state.reply_refusal(secondary), None);
        assert_eq!(state.reply_refusal(newer), None);
    }

    intents.lock().unwrap().orphan_process(SECONDARY);
    let state = intents.lock().unwrap();
    assert_eq!(
        state.reply_refusal(newer),
        Some(ReplyRefusal::RequesterGone)
    );
    assert_eq!(state.reply_refusal(primary), None);
}

#[test]
fn filter_paths_apply_only_under_a_declared_authority() {
    // AOSP `IntentFilter.matchData` reads `mDataPaths` inside the authority
    // branch, so a filter without a host ignores them.
    let mut hostless = Filter {
        actions: vec!["android.intent.action.VIEW".into()],
        categories: vec!["android.intent.category.DEFAULT".into()],
        schemes: vec!["myapp".into()],
        paths: vec![DataPattern {
            pattern: Some("/x".into()),
            kind: 1, // PATTERN_PREFIX
        }],
        ..Filter::default()
    };
    let intent = IntentFacts {
        action: Some("android.intent.action.VIEW".into()),
        data: Some("myapp://anything/y".into()),
        ..IntentFacts::default()
    };
    assert!(hostless.matches(&intent));
    assert!(hostless.matches_receiver(&intent));
    let under_prefix = IntentFacts {
        data: Some("myapp://anything/x".into()),
        ..intent.clone()
    };
    assert_eq!(
        hostless.specificity(&under_prefix),
        hostless.specificity(&intent),
        "an ignored path adds no rank"
    );

    hostless.authorities = vec![DataAuthority {
        host: Some("anything".into()),
        port: -1,
        wild: false,
    }];
    assert!(!hostless.matches(&intent), "the path constrains this host");
    assert!(hostless.matches(&under_prefix));
}

#[test]
fn open_url_refuses_flags_it_does_not_honour() {
    const NEW_TASK: i32 = 0x1000_0000;
    const SINGLE_TOP: i32 = 0x2000_0000;
    const CLEAR_TOP: i32 = 0x0400_0000;
    const CLEAR_TASK: i32 = 0x0000_8000;
    let url = "myapp://product/item/42";
    let mut ams = deep_link_ams();
    for flags in [
        NEW_TASK | 0x0020_0000, // FLAG_ACTIVITY_RESET_TASK_IF_NEEDED
        NEW_TASK | CLEAR_TASK | 1,
        i32::MIN,
    ] {
        let err = ams
            .open_url(url, None, None, flags)
            .expect_err("unhonoured flag");
        assert_eq!(err.code(), codes::UNSUPPORTED_ANDROID_API, "{flags:#x}");
        assert!(err.to_string().contains(&format!("{flags:#x}")), "{err}");
        assert!(ams.pending_launches.is_empty(), "{flags:#x} changed state");
        assert!(ams.tasks.is_empty(), "{flags:#x} created a task");
        assert!(ams.activities.is_empty(), "{flags:#x} created an activity");
    }

    // CLEAR_TOP on a fresh state misses and creates the target.
    let mut clear_top_ams = deep_link_ams();
    let clear_top_outcome = clear_top_ams
        .open_url(url, None, None, CLEAR_TOP)
        .expect("CLEAR_TOP miss creates target");
    assert_eq!(clear_top_outcome.delivery, OpenUrlDelivery::Launch);
    assert_eq!(clear_top_ams.pending_launches.len(), 1);
    assert_eq!(clear_top_ams.activities.len(), 1);

    // CLEAR_TASK without NEW_TASK is ignored and follows ordinary launch.
    let mut clear_task_ams = deep_link_ams();
    let clear_task_outcome = clear_task_ams
        .open_url(url, None, None, CLEAR_TASK)
        .expect("CLEAR_TASK alone follows ordinary launch");
    assert_eq!(clear_task_outcome.delivery, OpenUrlDelivery::Launch);
    assert_eq!(clear_task_ams.pending_launches.len(), 1);
    assert_eq!(clear_task_ams.activities.len(), 1);

    // With NEW_TASK it clears the task: a fresh root replaces the old one.
    let _ = clear_task_ams.take_pending_launches();
    let replaced = clear_task_ams
        .open_url(url, None, None, NEW_TASK | CLEAR_TASK)
        .expect("NEW_TASK | CLEAR_TASK clears the task");
    assert_eq!(replaced.delivery, OpenUrlDelivery::Launch);
    assert_eq!(replaced.task_id, clear_task_outcome.task_id);
    assert_ne!(replaced.token, clear_task_outcome.token);
    assert_eq!(clear_task_ams.tasks.len(), 1);
    assert_eq!(clear_task_ams.tasks[0].activities, vec![replaced.token]);
    assert_eq!(
        clear_task_ams.take_pending_finishes(),
        vec![clear_task_outcome.token]
    );

    // NEW_TASK | SINGLE_TOP stays honoured.
    ams.open_url(url, None, None, NEW_TASK | SINGLE_TOP)
        .expect("both honoured flags");
}

#[test]
fn a_captured_start_reply_names_its_own_capture() {
    let intents = std::sync::Arc::new(std::sync::Mutex::new(IntentState::new()));
    let mut ams = AmsState::new();
    ams.intents = Some(std::sync::Arc::clone(&intents));
    let pick = IntentFacts {
        action: Some(ACTION_OPEN_DOCUMENT.into()),
        ..IntentFacts::default()
    };
    // Two starts with one request code get two distinct replies.
    for seq in [1, 2] {
        let code = ams
            .start_activity_with_caller(&pick, 0, 9, 7, None, Some(0))
            .expect("captured");
        assert_eq!(code, captured_start_code(seq));
        assert_eq!(code - START_CAPTURED_BASE, i32::try_from(seq).unwrap());
    }
    assert_eq!(captured_start_code(u64::MAX), START_CAPTURED_BASE);
}
