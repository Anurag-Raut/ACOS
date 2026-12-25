use super::*;

fn launcher(
    component: &str,
    alias: bool,
    theme: u32,
    activity_themes: Vec<(String, u32)>,
) -> acos_services::manifest_resolve::LauncherActivity {
    acos_services::manifest_resolve::LauncherActivity {
        component: component.to_string(),
        target: alias.then(|| "dev.acos.themes.First".to_string()),
        label: acos_services::pms::LabelSpec {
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
        "dev.acos.themes.Alias",
        true,
        FIRST,
        vec![
            ("dev.acos.themes.First".to_string(), FIRST),
            ("dev.acos.themes.Second".to_string(), SECOND),
            ("dev.acos.themes.Fallback".to_string(), 0),
        ],
    );
    assert_eq!(
        activity_theme_table(&got),
        format!(
            "dev.acos.themes.First={FIRST},dev.acos.themes.Second={SECOND},dev.acos.themes.Fallback=0,dev.acos.themes.Alias={FIRST}"
        )
    );
}

#[test]
fn activity_theme_table_keeps_plain_launcher_without_duplicate() {
    const ONLY: u32 = 0x7f14_0200;
    let got = launcher(
        "dev.acos.themes.Main",
        false,
        ONLY,
        vec![
            ("dev.acos.themes.Main".to_string(), ONLY),
            ("dev.acos.themes.Second".to_string(), 0),
        ],
    );
    assert_eq!(
        activity_theme_table(&got),
        format!("dev.acos.themes.Main={ONLY},dev.acos.themes.Second=0")
    );
}
