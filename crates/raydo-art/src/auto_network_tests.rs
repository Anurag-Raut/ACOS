use super::auto_network_spec;
use raydo_apk::manifest::UsesPermission;
use raydo_services::module::{ModuleSpec, Profile};

fn declares(permission: &str, max_sdk: Option<u32>) -> [UsesPermission; 1] {
    [UsesPermission { name: permission.into(), max_sdk }]
}

#[test]
fn an_app_with_the_internet_permission_gets_a_network() {
    let spec = auto_network_spec(&declares("android.permission.INTERNET", None), &[], || None)
        .expect("spec");
    assert_eq!((spec.id.as_str(), spec.profile), ("network", Profile::Real));
    assert_eq!(spec.auto.as_deref(), Some("manifest declares android.permission.INTERNET"));
}

#[test]
fn an_app_without_the_permission_gets_none() {
    for app in [
        declares("android.permission.VIBRATE", None),
        declares("android.permission.INTERNET", Some(28)),
    ] {
        assert!(auto_network_spec(&app, &[], || None).is_none());
    }
}

#[test]
fn an_explicit_network_choice_wins() {
    for profile in [Profile::Off, Profile::Real] {
        let existing = [ModuleSpec::new("network", profile)];
        let app = declares("android.permission.INTERNET", None);
        assert!(auto_network_spec(&app, &existing, || panic!("not asked")).is_none());
    }
}

#[test]
fn a_host_without_a_network_starts_the_app_offline_and_says_why() {
    let app = declares("android.permission.INTERNET", None);
    let spec = auto_network_spec(&app, &[], || Some("`pasta` is not installed".into())).unwrap();
    assert_eq!(spec.profile, Profile::Off);
    assert!(spec.auto.unwrap().ends_with("auto-attach skipped: `pasta` is not installed"));
    let microg = [ModuleSpec::new("gms", Profile::Microg)];
    let spec = auto_network_spec(&app, &microg, || None).unwrap();
    assert_eq!(spec.profile, Profile::Off);
}
