//! Read-only checks against the machine running the tests.

#[cfg(windows)]
mod windows {
    use device_manager::Error;
    use device_manager::volumes::{DriveKind, RawDisk, RawVolume, list_volumes};
    use rescue_core::Source;

    fn system_root() -> String {
        format!("{}\\", std::env::var("SystemDrive").unwrap())
    }

    #[test]
    fn lists_the_system_drive() {
        let all = list_volumes().unwrap();
        let system = all
            .iter()
            .find(|v| v.root.eq_ignore_ascii_case(&system_root()))
            .expect("system drive listed");
        assert_eq!(system.kind, DriveKind::Fixed);
        assert!(system.filesystem.is_some());
        assert!(system.free.unwrap() <= system.total.unwrap());
    }

    /// Unprivileged, opening must say that rights are needed. Elevated, the
    /// open succeeds, and an unaligned read is checked instead.
    fn check<S: Source>(result: device_manager::Result<S>) {
        match result {
            Err(e) => {
                assert!(e.is_permission_error(), "{e}");
                assert!(matches!(e, Error::NeedsAdministrator(_)));
                assert!(e.to_string().contains("administrator"));
            }
            Ok(source) => {
                eprintln!("elevated: skipping the permission check");
                let whole = source.read_vec(0, 512).unwrap();
                assert_eq!(source.read_vec(3, 5).unwrap(), whole[3..8]);
            }
        }
    }

    #[test]
    fn raw_volume_needs_rights() {
        check(RawVolume::open(&system_root()));
    }

    #[test]
    fn raw_disk_needs_rights() {
        check(RawDisk::open(0));
    }

    #[test]
    fn bad_targets_are_not_permission_errors() {
        for e in [
            RawVolume::open(r"C:\Windows").err(),
            RawDisk::open(4000).err(),
        ] {
            assert!(!e.expect("must fail").is_permission_error());
        }
    }
}

#[cfg(not(windows))]
#[test]
fn other_platforms_say_unsupported() {
    assert!(device_manager::volumes::list_volumes().is_err());
}
