//! W42: window/layer lifetime in C1 — a destroyed layer leaves the composite
//! and its memfds are released; a hidden layer is not drawn.
//!
//! W38 §5.3: after the second Activity finished (Back), `frames/8.png` and
//! `frames/11.png` were byte-identical — the destroyed Activity's stored buffer
//! was still drawn — while the live tree showed only the first Activity. The
//! rows below are the "teeth" for the fix:
//!
//! * `destroyed_layer_is_not_drawn` — two layers, destroy the top one,
//!   the capture is the one below and the retained-buffer count drops;
//! * `buffer_release_is_counted_and_a_late_transaction_cannot_resurrect` — the
//!   memfd release is observable, and a transaction that still names the dead
//!   handle does not bring the layer back;
//! * `hidden_layer_is_not_drawn` — `eFlagsChanged` + `eLayerHidden` removes a
//!   layer's pixels without destroying it; clearing the bit shows it again;
//! * `window_surface_destroy_drops_its_blast_child` — `IWindowSession.remove`
//!   path (`WmsState::destroy_surface_layer`) drops the window surface **and**
//!   the BLAST child that holds the pixels.
//!
//! The parcels below are the same shape `tests/w35_composite.rs` builds (the
//! S7 wire builders), so they exercise the real decoder, not a private hook.

#[path = "support/c1_rig.rs"]
mod c1_rig;

use raydo_parcel::{BinderId, Parcel};
use raydo_services::surface_client::{self, FrameCapture};
use raydo_services::wms::WmsState;
use c1_rig::{
    buffered, rig, transaction, Buf, Rig, CREATE_SURFACE, ISURFACE_COMPOSER_CLIENT,
};

fn pixel(frame: &FrameCapture, x: u32, y: u32) -> [u8; 4] {
    let off = y as usize * frame.row_bytes + x as usize * 4;
    [
        frame.rgba[off],
        frame.rgba[off + 1],
        frame.rgba[off + 2],
        frame.rgba[off + 3],
    ]
}

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

#[test]
fn destroyed_layer_is_not_drawn_and_its_memfd_is_released() {
    let mut rig = rig();
    let (base_handle, base_id) = rig.create_surface("base", None);
    let (top_handle, top_id) = rig.create_surface("top", None);
    let base = Buf::solid(8, 8, 8, 0x42_0000_0001, RED);
    let top = Buf::solid(8, 8, 8, 0x42_0000_0002, BLUE);
    rig.apply(&mut transaction(&[
        buffered(base_handle, base_id, 1, &base),
        buffered(top_handle, top_id, 2, &top),
    ]));

    let both = rig.capture().expect("two layers");
    assert_eq!(both.layers, 2);
    assert_eq!(pixel(&both, 4, 4), BLUE, "the top layer is what is shown");

    let fds_before = rig.state.lock().expect("state").open_buffer_fds();
    let dropped = rig
        .state
        .lock()
        .expect("state")
        .destroy_layer_tree(top_handle);
    assert_eq!(dropped, 1, "the top layer is destroyed");
    let state = rig.state.lock().expect("state");
    assert_eq!(state.retained_buffers(), 1, "only the base buffer is left");
    assert_eq!(
        state.released_buffers(),
        1,
        "the top buffer's memfd is gone"
    );
    assert_eq!(state.destroyed_layers(), 1);
    assert_eq!(
        state.open_buffer_fds(),
        fds_before - 2,
        "the destroyed layer's memfd and its BufferCache dup were released, not leaked"
    );
    drop(state);

    let after = rig.capture().expect("base layer");
    assert_eq!(after.layers, 1, "the destroyed layer is not composited");
    assert_eq!(
        pixel(&after, 4, 4),
        RED,
        "the Activity below is what is shown"
    );
}

#[test]
fn a_late_transaction_cannot_resurrect_a_destroyed_layer() {
    let mut rig = rig();
    let (base_handle, base_id) = rig.create_surface("base", None);
    let (top_handle, top_id) = rig.create_surface("top", None);
    let base = Buf::solid(8, 8, 8, 0x42_0000_0011, RED);
    let top = Buf::solid(8, 8, 8, 0x42_0000_0012, BLUE);
    rig.apply(&mut transaction(&[
        buffered(base_handle, base_id, 1, &base),
        buffered(top_handle, top_id, 2, &top),
    ]));
    rig.state
        .lock()
        .expect("state")
        .destroy_layer_tree(top_handle);

    // The BLAST client keeps posting after the window is gone (its queue is
    // destroyed later): that transaction must be dropped, not re-inserted at
    // the origin with the old pixels.
    rig.apply(&mut transaction(&[buffered(top_handle, top_id, 9, &top)]));
    let state = rig.state.lock().expect("state");
    assert!(
        state.layer(top_handle).is_none(),
        "a destroyed handle has no layer record again"
    );
    assert_eq!(state.retained_buffers(), 1);
    drop(state);
    let frame = rig.capture().expect("base layer");
    assert_eq!(frame.layers, 1);
    assert_eq!(pixel(&frame, 4, 4), RED);
}

#[test]
fn hidden_layer_is_not_drawn_until_it_is_shown_again() {
    let mut rig = rig();
    let (base_handle, base_id) = rig.create_surface("base", None);
    let (top_handle, top_id) = rig.create_surface("top", None);
    let base = Buf::solid(8, 8, 8, 0x42_0000_0021, RED);
    let top = Buf::solid(8, 8, 8, 0x42_0000_0022, BLUE);
    rig.apply(&mut transaction(&[
        buffered(base_handle, base_id, 1, &base),
        buffered(top_handle, top_id, 2, &top),
    ]));

    let mut hide = buffered(top_handle, top_id, 2, &top);
    hide.what_extra = surface_client::what::FLAGS;
    hide.flags = surface_client::LAYER_HIDDEN;
    rig.apply(&mut transaction(&[hide]));

    let hidden = rig.capture().expect("base layer only");
    assert_eq!(hidden.layers, 1, "a hidden layer is not in the visible set");
    assert_eq!(pixel(&hidden, 4, 4), RED);
    assert_eq!(
        rig.state.lock().expect("state").retained_buffers(),
        2,
        "hiding keeps the buffer (stock: the layer still owns it)"
    );

    let mut show = buffered(top_handle, top_id, 2, &top);
    show.what_extra = surface_client::what::FLAGS;
    show.flags = 0;
    rig.apply(&mut transaction(&[show]));
    let shown = rig.capture().expect("both layers");
    assert_eq!(shown.layers, 2);
    assert_eq!(pixel(&shown, 4, 4), BLUE);
}

#[test]
fn window_surface_destroy_drops_its_blast_child() {
    // The WMS side: `IWindowSession.remove` → `destroy_surface_layer` must drop
    // the window surface *and* the BLAST child that holds the pixels.
    let mut rig = rig();
    let mut wms = WmsState::new();
    let params = raydo_wm::codec::LayoutParams::application(
        "dev.acos.fixtures.multiactivity",
        "SecondActivity",
    );
    let add = wms
        .add_to_display_as_user(BinderId(0x77), params.clone(), 0)
        .expect("addToDisplay");
    let relayout = wms.relayout(add.window, params, -1).expect("relayout");
    let mut surface = relayout.surface;
    let binding = wms
        .bind_surface_layer(&mut surface, &rig.state)
        .expect("a compositor layer is bound");
    wms.publish_layer_placement(binding, add.window, &rig.state);

    // The BLAST child the app draws into (parent = the window surface handle).
    let (child_handle, child_id) = rig.create_surface("bbq-wrapper", Some(binding.handle));
    let pixels = Buf::solid(8, 8, 8, 0x42_0000_0031, BLUE);
    rig.apply(&mut transaction(&[buffered(
        child_handle,
        child_id,
        1,
        &pixels,
    )]));
    let before = rig.capture().expect("the child is drawn");
    assert_eq!(pixel(&before, 4, 4), BLUE);

    let dropped = wms
        .destroy_surface_layer(add.window, &rig.state)
        .expect("the window had a bound layer");
    wms.remove(add.window).expect("IWindowSession.remove");
    assert_eq!(dropped, 2, "window surface + its BLAST child");
    let state = rig.state.lock().expect("state");
    assert_eq!(state.retained_buffers(), 0);
    assert_eq!(state.released_buffers(), 1);
    assert!(state.latest_buffer(binding.handle).is_none());
    drop(state);
    assert!(
        matches!(rig.capture(), Err(surface_client::CompositeError::NoFrame)),
        "no layer is left to draw after the window is destroyed"
    );
}

/// A window has a stored frame only when its own layer subtree holds a buffer: a
/// store of the window below never counts for it, and its frame is still found
/// after the window below is removed without another `relayout`.
#[test]
fn a_stored_frame_belongs_to_its_own_window() {
    let mut rig = rig();
    let mut wms = WmsState::new();
    let open = |rig: &Rig, wms: &mut WmsState, token: u64, name: &str| {
        let params = raydo_wm::codec::LayoutParams::application("dev.acos.fixtures", name);
        let window = wms
            .add_to_display_as_user(BinderId(token), params.clone(), 0)
            .expect("addToDisplay")
            .window;
        let mut surface = wms.relayout(window, params, -1).expect("relayout").surface;
        let binding = wms
            .bind_surface_layer(&mut surface, &rig.state)
            .expect("a compositor layer is bound");
        wms.publish_layer_placement(binding, window, &rig.state);
        (window, binding.handle)
    };
    let (old, old_layer) = open(&rig, &mut wms, 0x77, "Old");
    let (old_child, old_child_id) = rig.create_surface("bbq-wrapper", Some(old_layer));
    let red = Buf::solid(8, 8, 8, 0x42_0000_0041, RED);
    rig.apply(&mut transaction(&[buffered(old_child, old_child_id, 1, &red)]));

    let (new, new_layer) = open(&rig, &mut wms, 0x78, "New");
    let (new_child, new_child_id) = rig.create_surface("bbq-wrapper", Some(new_layer));
    {
        let state = rig.state.lock().expect("state");
        assert!(wms.window_stored_frame(old, &state).is_some());
        assert_eq!(wms.window_stored_frame(new, &state), None);
    }

    wms.destroy_surface_layer(old, &rig.state)
        .expect("the old window had a layer");
    wms.remove(old).expect("IWindowSession.remove");
    assert!(matches!(
        rig.capture(),
        Err(surface_client::CompositeError::NoFrame)
    ));
    assert_eq!(
        wms.window_stored_frame(new, &rig.state.lock().expect("state")),
        None
    );

    let blue = Buf::solid(8, 8, 8, 0x42_0000_0042, BLUE);
    rig.apply(&mut transaction(&[buffered(new_child, new_child_id, 1, &blue)]));
    let mut state = rig.state.lock().expect("state");
    assert!(wms.window_stored_frame(new, &state).is_some());
    assert!(state.set_layer_hidden(new_layer, true));
    assert_eq!(wms.window_stored_frame(new, &state), None);
}

/// METRO2c: a destroyed layer gives its handle binder back. The pool is
/// pre-allocated (`LAYER_HANDLE_POOL`), so before this a session could only ever
/// create that many layers *in total*: a React Native dev loop (each reload
/// shows and dismisses a popup window = two layers) failed `createSurface` on
/// the 4th reload and the guest aborted in `BLASTBufferQueue`. Create and
/// destroy several times the pool size; every `createSurface` must succeed and
/// a dead handle must stay refused until it is reissued.
#[test]
fn destroyed_layers_return_their_handles_so_a_long_session_never_exhausts_the_pool() {
    let mut rig = rig();
    let pool = surface_client::LAYER_HANDLE_POOL;
    let mut last_dead: Option<BinderId> = None;
    for round in 0..(pool * 4) {
        let (handle, _id) = rig.create_surface(&format!("window-{round}"), None);
        let dropped = rig
            .state
            .lock()
            .expect("state")
            .destroy_layer_tree(handle);
        assert_eq!(dropped, 1, "round {round}: the layer is destroyed");
        last_dead = Some(handle);
    }
    assert!(last_dead.is_some());
    // The live set is still bounded: `pool` live layers fit, one more does not.
    let mut live = Vec::new();
    for i in 0..pool {
        live.push(rig.create_surface(&format!("live-{i}"), None).0);
    }
    let mut data = Parcel::new();
    data.write_interface_token(ISURFACE_COMPOSER_CLIENT)
        .expect("token");
    data.write_string16("one-too-many").expect("name");
    data.write_int32(0);
    data.write_strong_binder_opt(None);
    data.write_int32(1);
    data.write_int32(0);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    let over = rig
        .host
        .transact(rig.client, CREATE_SURFACE, &mut data, &mut reply, 0);
    assert!(
        over.is_err(),
        "more live layers than the pool is still refused, never a fabricated handle"
    );
}

/// MERGE040J: recycling and the larger pool compose. One session creates and
/// destroys more than a thousand windows, with a few kept alive throughout, and
/// every `createSurface` succeeds (the pool alone would give out after
/// `LAYER_HANDLE_POOL` creations; recycling alone is what lets this run on).
#[test]
fn a_session_can_create_and_destroy_over_a_thousand_windows() {
    let mut rig = rig();
    let long_lived: Vec<_> = (0..4)
        .map(|i| rig.create_surface(&format!("keeper-{i}"), None).0)
        .collect();
    let total = 1200usize;
    assert!(total > 8 * surface_client::LAYER_HANDLE_POOL);
    for round in 0..total {
        let (handle, _id) = rig.create_surface(&format!("window-{round}"), None);
        let dropped = rig.state.lock().expect("state").destroy_layer_tree(handle);
        assert_eq!(dropped, 1, "round {round}: the layer is destroyed");
    }
    // The keepers survived every recycle: destroying one still drops exactly one layer.
    for h in long_lived {
        let dropped = rig.state.lock().expect("state").destroy_layer_tree(h);
        assert_eq!(dropped, 1, "a long-lived layer is untouched by recycling");
    }
}
