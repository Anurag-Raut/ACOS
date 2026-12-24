#[path = "support/c1_rig.rs"]
mod c1_rig;

use acos_parcel::{BinderId, Parcel};
use acos_services::compositor_client::codes::GET_DISPLAY_STATE;
use acos_services::window_bind::{window_frame, WindowContent, WindowDraw, WindowFrame};
use acos_services::wms::WmsState;
use acos_wm::codec::LayoutParams;
use c1_rig::{buffered, rig, transaction, Buf};

const RED: [u8; 4] = [255, 0, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

fn pixel(frame: &acos_services::surface_client::FrameCapture, x: u32, y: u32) -> [u8; 4] {
    let off = y as usize * frame.row_bytes + x as usize * 4;
    [
        frame.rgba[off],
        frame.rgba[off + 1],
        frame.rgba[off + 2],
        frame.rgba[off + 3],
    ]
}

fn window_layer(rig: &mut c1_rig::Rig) -> (BinderId, i32) {
    let mut wms = WmsState::new();
    let params = LayoutParams::application("dev.acos.fixtures.counter", "MainActivity");
    let add = wms
        .add_to_display_as_user(BinderId(0x8801), params.clone(), 0)
        .expect("addToDisplay");
    let relayout = wms.relayout(add.window, params, -1).expect("relayout");
    let mut surface = relayout.surface;
    let binding = wms
        .bind_surface_layer(&mut surface, &rig.state)
        .expect("bound layer");
    wms.publish_layer_placement(binding, add.window, &rig.state);
    (binding.handle, binding.layer_id as i32)
}

#[test]
fn a_hundred_relayouts_with_a_draw_each_leave_bounded_child_layers() {
    let mut rig = rig();
    let (root, _) = window_layer(&mut rig);
    let mut previous: Option<BinderId> = None;
    for i in 0..100u64 {
        let (child, child_id) = rig.create_surface("bbq-wrapper", Some(root));
        if let Some(old) = previous {
            rig.host.guest_released_node(old);
        }
        let buf = Buf::solid(8, 8, 8, 0x43_0000_0100 + i, BLUE);
        rig.apply(&mut transaction(&[buffered(child, child_id, i as i32, &buf)]));
        previous = Some(child);
    }
    let state = rig.state.lock().expect("state");
    let children = state
        .layers()
        .filter(|layer| layer.parent == Some(root))
        .count();
    assert!(
        children <= 2,
        "child layers must stay bounded after 100 relayouts, got {children}"
    );
    assert!(
        state.destroyed_layers() >= 99,
        "superseded released child layers must be retired, dropped {}",
        state.destroyed_layers()
    );
    assert_eq!(state.retained_buffers(), 1);
    assert!(
        state.open_buffer_fds() <= 4,
        "retired child buffers must release their descriptors, {} open",
        state.open_buffer_fds()
    );
    drop(state);
    let frame = rig.capture().expect("current child");
    assert_eq!(pixel(&frame, 4, 4), BLUE);
}

#[test]
fn relayout_without_redraw_keeps_the_last_buffer_and_window_frame_stored() {
    let mut rig = rig();
    let (root, layer_id) = window_layer(&mut rig);
    let (first, first_id) = rig.create_surface("bbq-wrapper", Some(root));
    let red = Buf::solid(8, 8, 8, 0x43_0000_0201, RED);
    rig.apply(&mut transaction(&[buffered(first, first_id, 1, &red)]));
    let drawn = rig.capture().expect("first child");
    assert_eq!(pixel(&drawn, 4, 4), RED);

    let (second, _) = rig.create_surface("bbq-wrapper", Some(root));
    assert_ne!(second, first);
    rig.host.guest_released_node(first);

    let frame = rig.capture().expect("last buffer stays composited");
    assert_eq!(pixel(&frame, 4, 4), RED);
    let state = rig.state.lock().expect("state");
    assert!(
        state.layer(first).is_some(),
        "the released layer still carrying the last shown frame stays"
    );
    let window = WindowDraw {
        layer: layer_id,
        content: WindowContent::Visible,
        queued: 1,
        replaced: 1,
        pending: false,
        surface_ns: 0,
    };
    assert!(
        matches!(
            window_frame(&window, &state),
            WindowFrame::Stored { frame: 1, .. }
        ),
        "window_frame must report the last drawn buffer as Stored, got {:?}",
        window_frame(&window, &state)
    );
    drop(state);
}

#[test]
fn newer_blast_child_retires_the_older_sibling_frame() {
    let mut rig = rig();
    let (root, _) = window_layer(&mut rig);
    let (old, old_id) = rig.create_surface("bbq-wrapper", Some(root));
    let red = Buf::solid(8, 8, 8, 0x43_0000_0401, RED);
    rig.apply(&mut transaction(&[buffered(old, old_id, 1, &red)]));
    let (new, new_id) = rig.create_surface("bbq-wrapper", Some(root));
    let blue = Buf::solid(8, 8, 8, 0x43_0000_0402, BLUE);
    rig.apply(&mut transaction(&[buffered(new, new_id, 1, &blue)]));
    let frame = rig.capture().expect("new child");
    assert_eq!(frame.layers, 1, "only the newest BLAST child is composited");
    assert_eq!(pixel(&frame, 4, 4), BLUE);
    let state = rig.state.lock().expect("state");
    assert!(
        state.layer(old).is_none(),
        "the superseded BLAST child is retired without a release callback"
    );
    assert!(state.layer(new).is_some());
    assert_eq!(state.retained_buffers(), 1);
}

#[test]
fn retired_blast_sibling_reparents_its_children_to_the_new_carrier() {
    let mut rig = rig();
    let (root, _) = window_layer(&mut rig);
    let (old, old_id) = rig.create_surface("bbq-wrapper", Some(root));
    let (bounds, _) = rig.create_surface("Bounds for - test", Some(old));
    let (surface_view, _) = rig.create_surface("SurfaceView[test](BLAST)", Some(bounds));
    let red = Buf::solid(8, 8, 8, 0x43_0000_0601, RED);
    rig.apply(&mut transaction(&[buffered(old, old_id, 1, &red)]));
    let (new, new_id) = rig.create_surface("bbq-wrapper", Some(root));
    let blue = Buf::solid(8, 8, 8, 0x43_0000_0602, BLUE);
    rig.apply(&mut transaction(&[buffered(new, new_id, 1, &blue)]));
    let frame = rig.capture().expect("new carrier");
    assert_eq!(frame.layers, 1);
    assert_eq!(pixel(&frame, 4, 4), BLUE);
    let state = rig.state.lock().expect("state");
    assert!(state.layer(old).is_none());
    assert_eq!(state.layer(new).and_then(|layer| layer.parent), Some(root));
    assert_eq!(
        state.layer(bounds).and_then(|layer| layer.parent),
        Some(new)
    );
    assert_eq!(
        state.layer(surface_view).and_then(|layer| layer.parent),
        Some(bounds)
    );
    assert_eq!(state.retained_buffers(), 1);
}

fn display_state(rig: &mut c1_rig::Rig) -> (i32, i32, i32) {
    let mut data = Parcel::new();
    data.write_interface_token(acos_services::compositor_client::DESCRIPTOR)
        .expect("token");
    data.write_strong_binder_opt(None);
    data.set_data_position(0);
    let mut reply = Parcel::new();
    rig.host
        .transact(rig.sf, GET_DISPLAY_STATE, &mut data, &mut reply, 0)
        .expect("getDisplayState");
    reply.set_data_position(0);
    assert_eq!(reply.read_int32().expect("exception"), 0);
    assert_eq!(reply.read_int32().expect("present"), 1);
    assert_eq!(reply.read_int32().expect("body size"), 28);
    let _layer_stack = reply.read_int32().expect("layerStack");
    let orientation = reply.read_int32().expect("orientation");
    assert_eq!(reply.read_int32().expect("size present"), 1);
    assert_eq!(reply.read_int32().expect("size body"), 12);
    let width = reply.read_int32().expect("width");
    let height = reply.read_int32().expect("height");
    (orientation, width, height)
}

#[test]
fn rotated_display_geometry_expands_the_composite_viewport() {
    let mut rig = rig();
    let (backdrop, backdrop_id) = rig.create_surface("backdrop", None);
    let (child, child_id) = rig.create_surface("bbq-wrapper", None);
    let red = Buf::solid(1, 1, 1, 0x43_0000_0500, RED);
    let blue = Buf::solid(1200, 100, 1200, 0x43_0000_0501, BLUE);
    rig.apply(&mut transaction(&[
        buffered(backdrop, backdrop_id, 0, &red),
        buffered(child, child_id, 1, &blue),
    ]));
    let portrait = rig.capture().expect("portrait viewport");
    assert_eq!((portrait.width, portrait.height), (1080, 100));
    assert_eq!(display_state(&mut rig), (0, 1080, 2400));
    rig.state
        .lock()
        .expect("state")
        .set_display_geometry(1200, 100, 1);
    let rotated = rig.capture().expect("rotated viewport");
    assert_eq!((rotated.width, rotated.height), (1200, 100));
    assert_eq!(pixel(&rotated, 1199, 50), BLUE);
    assert_eq!(display_state(&mut rig), (1, 1200, 100));
}

#[test]
fn a_layer_still_shown_is_never_removed_by_release() {
    let mut rig = rig();
    let (root, _) = window_layer(&mut rig);
    let (child, child_id) = rig.create_surface("bbq-wrapper", Some(root));
    let blue = Buf::solid(8, 8, 8, 0x43_0000_0301, BLUE);
    rig.apply(&mut transaction(&[buffered(child, child_id, 1, &blue)]));

    let dropped = rig.host.guest_released_node(child);
    assert_eq!(dropped, 0, "a still-shown layer must not be removed");
    let state = rig.state.lock().expect("state");
    assert!(state.layer(child).is_some());
    assert_eq!(state.retained_buffers(), 1);
    drop(state);
    let frame = rig.capture().expect("shown layer");
    assert_eq!(pixel(&frame, 4, 4), BLUE);
}
