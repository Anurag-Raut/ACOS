//! `SurfaceState::composite_revision` against the picture itself: whenever the
//! captured pixels differ, the revision differs. The buffer counter alone does
//! not have this property, because a layer can go away, hide or move with no
//! new buffer.

#[path = "support/c1_rig.rs"]
#[allow(dead_code)]
mod c1_rig;

use std::sync::{Arc, Mutex};

use raydo_parcel::BinderId;
use raydo_services::status_strip::{StatusStripState, WindowChrome};
use raydo_services::surface_client::{what, LayerPlacement, Rect, SurfaceState};
use c1_rig::{buffered, rig, transaction, Buf, Layer, Rig};

const APP: [u8; 4] = [10, 20, 30, 255];
const TOAST: [u8; 4] = [200, 100, 50, 255];

fn app_and_toast() -> (Rig, BinderId, (BinderId, i32)) {
    let mut rig = rig();
    let app = rig.create_surface("app", None);
    let toast = rig.create_surface("toast", None);
    let app_buffer = Buf::solid(100, 100, 100, 1, APP);
    let toast_buffer = Buf::solid(40, 20, 40, 2, TOAST);
    rig.apply(&mut transaction(&[
        buffered(app.0, app.1, 1, &app_buffer),
        buffered(toast.0, toast.1, 2, &toast_buffer),
    ]));
    (rig, app.0, toast)
}

fn placement() -> LayerPlacement {
    LayerPlacement {
        x: 0,
        y: 0,
        z: 5,
        alpha: 1.0,
        dim_amount: 0.0,
        secure: false,
    }
}

fn bare(toast: (BinderId, i32)) -> Layer<'static> {
    Layer {
        handle: toast.0,
        layer_id: toast.1,
        x: 0.0,
        y: 0.0,
        z: 2,
        what_extra: 0,
        flags: 0,
        reparent: None,
        buffer: None,
    }
}

/// `change` alters the picture and stores no buffer: only the revision may tell.
fn assert_seen(name: &str, change: impl FnOnce(&mut Rig, BinderId, (BinderId, i32))) {
    let (mut rig, app, toast) = app_and_toast();
    let before = rig.capture().expect("first picture");
    let stores = state(&rig).latest_generation();
    change(&mut rig, app, toast);
    let after = rig.capture().expect("second picture");
    assert_ne!(before.pixel_hash, after.pixel_hash, "{name}: the picture changes");
    assert_eq!(before.change_hash, before.pixel_hash);
    assert_eq!(
        state(&rig).latest_generation(),
        stores,
        "{name}: no buffer was stored"
    );
    assert_ne!(before.revision, after.revision, "{name}: the revision tells");
}

fn state(rig: &Rig) -> std::sync::MutexGuard<'_, SurfaceState> {
    rig.state.lock().expect("state")
}

#[test]
fn every_change_of_the_picture_raises_the_revision() {
    assert_seen("destroy", |rig, _, toast| {
        assert_eq!(state(rig).destroy_layer_tree(toast.0), 1);
    });
    assert_seen("hide", |rig, _, toast| {
        assert!(state(rig).set_layer_hidden(toast.0, true));
    });
    assert_seen("hide by transaction", |rig, _, toast| {
        rig.apply(&mut transaction(&[Layer {
            what_extra: what::FLAGS,
            flags: 1,
            ..bare(toast)
        }]));
    });
    assert_seen("detach", |rig, _, toast| {
        rig.apply(&mut transaction(&[Layer {
            reparent: Some(None),
            ..bare(toast)
        }]));
    });
    assert_seen("move by transaction", |rig, _, toast| {
        rig.apply(&mut transaction(&[Layer {
            what_extra: what::POSITION,
            x: 30.0,
            ..bare(toast)
        }]));
    });
    assert_seen("z by transaction", |rig, _, toast| {
        rig.apply(&mut transaction(&[Layer { z: 0, ..bare(toast) }]));
    });
    assert_seen("window move", |rig, _, toast| {
        state(rig).set_layer_placement(toast.0, LayerPlacement { y: 40, ..placement() });
    });
    assert_seen("window alpha", |rig, _, toast| {
        state(rig).set_layer_placement(
            toast.0,
            LayerPlacement {
                alpha: 0.5,
                ..placement()
            },
        );
    });
    assert_seen("window dim", |rig, _, toast| {
        state(rig).set_layer_placement(
            toast.0,
            LayerPlacement {
                dim_amount: 0.5,
                ..placement()
            },
        );
    });
    assert_seen("display size", |rig, _, _| {
        state(rig).set_display_geometry(50, 50, 0);
    });
}

#[test]
fn a_task_crop_raises_the_revision() {
    let (rig, _, toast) = app_and_toast();
    state(&rig).set_layer_placement(toast.0, placement());
    let before = rig.capture().expect("whole window");
    let crop = Rect {
        left: 0,
        top: 0,
        right: 10,
        bottom: 10,
    };
    state(&rig).set_layer_task_crop(toast.0, Some(crop));
    let after = rig.capture().expect("cropped window");
    assert_ne!(before.pixel_hash, after.pixel_hash);
    assert_ne!(before.revision, after.revision);
}

#[test]
fn a_change_that_repeats_the_same_state_keeps_the_revision() {
    let (mut rig, _, toast) = app_and_toast();
    state(&rig).set_layer_placement(toast.0, placement());
    let display = state(&rig).display();
    let before = state(&rig).composite_revision();
    rig.apply(&mut transaction(&[bare(toast)]));
    let mut held = state(&rig);
    held.set_layer_placement(toast.0, placement());
    held.set_layer_hidden(toast.0, false);
    held.set_layer_task_crop(toast.0, None);
    held.set_display_geometry(display.width, display.height, display.orientation);
    assert_eq!(held.composite_revision(), before);
}

#[test]
fn the_clock_of_the_status_strip_is_not_a_change_but_an_app_strip_change_is() {
    let (rig, app, _) = app_and_toast();
    let strip = Arc::new(Mutex::new(StatusStripState {
        enabled: true,
        ..StatusStripState::default()
    }));
    let chrome = WindowChrome {
        requested_visible_types: 1,
        system_ui_visibility: 0,
        insets_appearance: 0,
        is_app: true,
    };
    {
        let mut held = state(&rig);
        held.set_display_geometry(100, 100, 0);
        held.set_status_strip(Some(Arc::clone(&strip)));
        held.set_layer_chrome(app, chrome);
    }
    let before = rig.capture().expect("picture with a strip");
    strip.lock().unwrap().battery_level = 5;
    strip.lock().unwrap().offset_ms = 61 * 60 * 1000;
    let after = rig.capture().expect("picture with another clock");
    assert_eq!(before.revision, after.revision);
    assert_eq!(before.change_hash, after.change_hash);
    assert_ne!(
        before.pixel_hash, after.pixel_hash,
        "the hash of the delivered picture stays exact"
    );

    let light = WindowChrome {
        insets_appearance: 8,
        ..chrome
    };
    state(&rig).set_layer_chrome(app, light);
    let after = rig.capture().expect("picture with dark icons");
    assert_ne!(before.revision, after.revision);
    assert_ne!(before.change_hash, after.change_hash);
}
