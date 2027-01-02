    use super::*;

    /// The default stays the default: unset means no image flag, no bind, no
    /// behaviour change.
    #[test]
    fn unset_means_the_default_lz4_path() {
        assert!(resolve_shared_boot_image(None).unwrap().is_none());
    }

    /// A directory with `<dir>/x86_64/boot.art` is accepted verbatim (it is what
    /// `with_image` ro-binds to `/data/img`).
    #[test]
    fn a_directory_with_the_main_image_is_accepted() {
        let dir = std::env::temp_dir().join(format!("raydo-b3-shared-image-{}", std::process::id()));
        let isa = dir.join("x86_64");
        std::fs::create_dir_all(&isa).unwrap();
        std::fs::write(isa.join("boot.art"), b"art").unwrap();
        let got = resolve_shared_boot_image(Some(dir.clone().into_os_string())).unwrap();
        assert_eq!(got.as_deref(), Some(dir.as_path()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A typo must fail the launch, not silently measure the compressed image.
    #[test]
    fn a_directory_without_the_main_image_is_an_error() {
        let dir =
            std::env::temp_dir().join(format!("raydo-b3-no-shared-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let err = resolve_shared_boot_image(Some(dir.clone().into_os_string()))
            .expect_err("a missing x86_64/boot.art must be refused");
        let text = err.to_string();
        assert!(matches!(err, Error::Layout(_)), "got {text}");
        assert!(text.contains("no x86_64/boot.art"), "got {text}");
        assert!(text.contains(ENV_SHARED_BOOT_IMAGE), "got {text}");
        std::fs::remove_dir_all(&dir).ok();
    }
