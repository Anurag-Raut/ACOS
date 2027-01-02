    use super::*;

    /// R4: the guest crash line's own JSON is what names the real failing call;
    /// the host must not flatten it to the outer wrapper again.
    #[test]
    fn the_guest_crash_line_is_kept_and_parsed() {
        let line = r#"RAYDOLAUNCH {"outcome":"crash","code":"LOOPER_THREW","message":"RuntimeException: Unable to create application","exception":"java.lang.RuntimeException","stack":["android.app.Instrumentation.callApplicationOnCreate(Instrumentation.java:1287)"],"causes":[{"class":"org.koin.core.error.InstanceCreationException","message":"Could not create instance","stack":["x.y.Z.<init>(Z.java:1)"]}]}"#;
        // The line itself is preserved (the K1 reader still keys on it) ...
        let detail = guest_crash_detail(Some(line)).expect("the crash line parses");
        assert_eq!(detail["code"], "LOOPER_THREW");
        assert_eq!(
            detail["causes"][0]["class"],
            "org.koin.core.error.InstanceCreationException"
        );
        assert_eq!(detail["causes"][0]["stack"][0], "x.y.Z.<init>(Z.java:1)");
        // ... and a line without the new fields, or no line at all, is not an error.
        assert_eq!(
            guest_crash_detail(Some(
                r#"RAYDOLAUNCH {"outcome":"crash","code":"NO_APPLICATION"}"#
            ))
            .expect("old shape")["code"],
            "NO_APPLICATION"
        );
        assert!(guest_crash_detail(None).is_none());
        assert!(guest_crash_detail(Some("not a crash line")).is_none());
    }

    /// R4: a guest that died without a crash line still leaves a bounded trail.
    #[test]
    fn the_guest_stream_tail_is_bounded_and_ordered() {
        let text = "a\n\n b\nc\nd\n";
        assert_eq!(stdout_tail(text, 2), vec!["c".to_string(), "d".to_string()]);
        assert!(stdout_tail("", 4).is_empty());
    }
