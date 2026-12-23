#[path = "support/c1_rig.rs"]
mod c1_rig;

use acos_parcel::BinderId;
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
