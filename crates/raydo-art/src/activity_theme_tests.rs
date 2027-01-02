use super::*;

fn launcher(
    component: &str,
    alias: bool,
    theme: u32,
    activity_themes: Vec<(String, u32)>,
) -> raydo_services::manifest_resolve::LauncherActivity {
    raydo_services::manifest_resolve::LauncherActivity {
        component: component.to_string(),
        target: alias.then(|| "dev.raydo.themes.First".to_string()),
        label: raydo_services::pms::LabelSpec {
            res: 0,
            literal: None,
        },
        icon_ref: None,
        alias,
        config_changes: 0,
        activity_config_changes: Vec::new(),
        soft_input_mode: 0,
        activity_soft_input_modes: Vec::new(),
        theme,
        activity_themes,
        candidates: vec![component.to_string()],
    }
}

#[test]
fn activity_theme_table_keeps_absent_zero_and_adds_alias_component() {
    const FIRST: u32 = 0x7f14_02ec;
    const SECOND: u32 = 0x7f14_02e1;
    let got = launcher(
        "dev.raydo.themes.Alias",
        true,
        FIRST,
        vec![
            ("dev.raydo.themes.First".to_string(), FIRST),
            ("dev.raydo.themes.Second".to_string(), SECOND),
            ("dev.raydo.themes.Fallback".to_string(), 0),
        ],
    );
    assert_eq!(
        activity_theme_table(&got),
        format!(
            "dev.raydo.themes.First={FIRST},dev.raydo.themes.Second={SECOND},dev.raydo.themes.Fallback=0,dev.raydo.themes.Alias={FIRST}"
        )
    );
}

#[test]
fn activity_theme_table_keeps_plain_launcher_without_duplicate() {
    const ONLY: u32 = 0x7f14_0200;
    let got = launcher(
        "dev.raydo.themes.Main",
        false,
        ONLY,
        vec![
            ("dev.raydo.themes.Main".to_string(), ONLY),
            ("dev.raydo.themes.Second".to_string(), 0),
        ],
    );
    assert_eq!(
        activity_theme_table(&got),
        format!("dev.raydo.themes.Main={ONLY},dev.raydo.themes.Second=0")
    );
}
