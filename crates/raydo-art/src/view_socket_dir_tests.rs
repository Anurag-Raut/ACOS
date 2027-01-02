    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn the_view_directory_is_not_the_guest_mounted_socket_directory() {
        let guest = ShortSocketDir::new().expect("guest socket dir");
        let view = ShortSocketDir::new_named("view").expect("view dir");
        // Separate directories: the guest mounts `guest.0` at /dev/socket, so a
        // `view.sock` there would be reachable by the app under test.
        assert_ne!(guest.0, view.0);
        assert!(
            !view.0.starts_with(&guest.0),
            "view dir is inside the guest dir"
        );
        assert!(
            !guest.0.starts_with(&view.0),
            "guest dir is inside the view dir"
        );
        assert!(view.0.to_string_lossy().contains("raydo-view-"));
        assert!(guest.0.to_string_lossy().contains("raydo-art-"));
        for dir in [&guest.0, &view.0] {
            let metadata = fs::symlink_metadata(dir).expect("stat");
            assert!(metadata.is_dir());
            assert_eq!(metadata.uid(), unsafe { libc::getuid() });
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        }
        // The one bind mount of the guest socket dir is the only place a path is
        // exposed to the guest: nothing in the launcher passes the view dir to
        // the sandbox (`sb.rw_bind(&sockets.0, "/dev/socket")` is the only socket
        // dir mount).
        let source = include_str!("launch.rs");
        let source = source
            .split("mod view_socket_dir_tests")
            .next()
            .expect("source");
        assert_eq!(
            source.matches("rw_bind(&sockets.0").count(),
            1,
            "exactly one socket directory is bind-mounted into the guest"
        );
        assert!(
            !source.contains("rw_bind(&view_dir") && !source.contains("ro_bind(&view_dir"),
            "the view directory is never mounted"
        );
    }

    #[test]
    fn private_dir_tightens_ours_and_refuses_a_file_or_a_symlink() {
        use std::os::unix::fs::symlink;
        let base = ShortSocketDir::new_named("view").expect("scratch");
        let loose = base.0.join("loose");
        fs::create_dir_all(&loose).expect("mkdir");
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o777)).expect("chmod");
        private_dir(&loose).expect("an owned loose directory is tightened");
        assert_eq!(
            fs::symlink_metadata(&loose)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let file = base.0.join("file");
        fs::write(&file, b"x").expect("file");
        assert!(private_dir(&file).is_err(), "a file is refused");
        let link = base.0.join("link");
        symlink(&loose, &link).expect("symlink");
        assert!(
            private_dir(&link).is_err(),
            "a symlink is refused, not followed"
        );
    }

    #[test]
    fn select_candidate_skips_overlong_paths_before_creating_them() {
        use std::os::unix::fs::DirBuilderExt;
        let mut candidates = ShortSocketDir::candidate_dirs("view");
        candidates.retain(|dir| socket_dir_fits_sun_path(&dir.join("ok")));
        let base = ShortSocketDir::select_candidate(candidates, true)
            .or_else(|_| -> std::io::Result<ShortSocketDir> {
                let mut last = None;
                let base_nonce = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0);
                for attempt in 0u64..16 {
                    let dir = PathBuf::from(format!(
                        "/tmp/raydo-st-{}-{:08x}",
                        std::process::id(),
                        (base_nonce ^ attempt) as u32
                    ));
                    if !socket_dir_fits_sun_path(&dir.join("ok")) {
                        continue;
                    }
                    match fs::DirBuilder::new().mode(0o700).create(&dir) {
                        Ok(()) => match private_dir(&dir) {
                            Ok(()) => return Ok(ShortSocketDir(dir, true)),
                            Err(e) => {
                                let _ = fs::remove_dir(&dir);
                                return Err(e);
                            }
                        },
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                        Err(e) => return Err(e),
                    }
                }
                Err(last.unwrap_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "failed to allocate unique scratch root under /tmp",
                    )
                }))
            })
            .expect("short scratch root");
        let too_long = base.0.join("x".repeat(95));
        let fallback = base.0.join("ok");
        assert!(!socket_dir_fits_sun_path(&too_long));
        assert!(socket_dir_fits_sun_path(&fallback));
        let selected = ShortSocketDir::select_candidate(
            vec![too_long.clone(), fallback.clone()],
            true,
        )
        .expect("fallback should be selected");
        assert_eq!(selected.0, fallback);
        assert!(
            !too_long.exists(),
            "overlong candidate must be skipped before private_dir creates it"
        );
        // If all candidates are overlong, selection fails cleanly.
        assert!(ShortSocketDir::select_candidate(vec![too_long], true).is_err());
    }
