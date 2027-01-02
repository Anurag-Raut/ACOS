use super::*;

#[test]
fn top_edge_pull_down_opens_the_shade() {
    let display = raydo_wm::DisplaySpec::reference_1080x2400();
    assert!(is_shade_pull_down(&display, (540.0, 40.0), (540.0, 700.0)));
    assert!(is_shade_pull_down(&display, (540.0, 160.0), (540.0, 400.0)));
}

#[test]
fn pull_down_below_the_top_edge_does_not_open_the_shade() {
    let display = raydo_wm::DisplaySpec::reference_1080x2400();
    assert!(!is_shade_pull_down(&display, (540.0, 200.0), (540.0, 900.0)));
    assert!(!is_shade_pull_down(&display, (540.0, 40.0), (540.0, 120.0)));
    assert!(!is_shade_pull_down(&display, (540.0, 40.0), (900.0, 300.0)));
    assert!(!is_shade_pull_down(&display, (540.0, 700.0), (540.0, 40.0)));
    assert!(!is_shade_pull_down(&display, (-10.0, 40.0), (-10.0, 700.0)));
}
