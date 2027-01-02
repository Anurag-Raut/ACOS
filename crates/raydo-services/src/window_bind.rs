//! May a reply bind this guest tree to the pixels C1 holds now?
//!
//! A tree sample describes the windows of one Guest App Process. The guest
//! reports, for each window, how many buffers the window's own `Surface` has
//! queued, plus whether an invalidated draw is still pending. C1 knows which of
//! those buffers it stored. The two numbers come from the same buffer queue, so
//! they link a tree to its pixels per window. A store of another window, and any
//! counter that covers all layers, proves nothing here.

use crate::surface_client::SurfaceState;
use crate::wms::WmsState;

/// What the guest knows about one window's content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowContent {
    /// Not on screen by its own state: a `GONE` root, a stopped or removed window.
    Hidden,
    /// Laid out with no area, so the framework never posts a buffer.
    Empty,
    /// On screen, or due to be after its next traversal.
    Visible,
}

/// One window of a guest tree sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowDraw {
    /// The window surface's layer id (`SurfaceControl.getLayerId()`), or `-1`.
    pub layer: i32,
    pub content: WindowContent,
    /// The frame number of the newest buffer the window drew.
    pub queued: u64,
    /// `Surface` replacements since that buffer. A relayout can replace the
    /// `Surface` after the last draw and redraw nothing, so the screen keeps the
    /// buffer of an earlier one.
    pub replaced: usize,
    /// The tree is ahead of the last queued buffer: a draw is still due.
    pub pending: bool,
    /// Monotonic time before which no buffer of the drawn `Surface` existed.
    /// A new `Surface` restarts the frame numbers on the same layer.
    pub surface_ns: i64,
}

/// The state of one sampled window against C1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowFrame {
    Hidden,
    Empty,
    /// C1 composites no buffer of the `Surface` the window drew to.
    Undrawn,
    /// C1 composites an older buffer of this window: the tree is ahead of it.
    Behind,
    /// C1 composites this UI buffer, from a draw at or after the sample.
    Stored { generation: u64, frame: u64 },
}

/// The windows a guest tree sample describes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SampledWindows {
    /// The process the sample came from.
    pub process: u32,
    /// Monotonic time at the start of the tree walk.
    pub walk_ns: i64,
    pub windows: Vec<WindowDraw>,
}

/// A visible window of the sample has no frame at all.
pub const WINDOW_UNDRAWN: &str = "window-undrawn";
/// A visible window of the sample has only a frame from before the tree.
pub const WINDOW_FRAME_BEHIND: &str = "window-frame-behind";
/// The sample's process drew a window that the sample does not contain.
pub const WINDOW_OPENED_SINCE: &str = "window-opened-since-sample";
/// Another process took the foreground and has drawn.
pub const FOREGROUND_CHANGED: &str = "foreground-process-changed";

/// Classify one sampled window against the buffers C1 stores.
///
/// A replaced `Surface` can draw to a new layer or keep the old one. When the
/// expected layer does not exist, the newest drawn layer of the window counts,
/// with the same frame number and time checks.
#[must_use]
pub fn window_frame(window: &WindowDraw, state: &SurfaceState) -> WindowFrame {
    match window.content {
        WindowContent::Hidden => return WindowFrame::Hidden,
        WindowContent::Empty => return WindowFrame::Empty,
        WindowContent::Visible => {}
    }
    let needed = (window.queued + u64::from(window.pending)).max(1);
    let undrawn_surface = window.queued == 0 && !window.pending && window.surface_ns == 0;
    state
        .layers()
        .find(|layer| layer.layer_id == window.layer && !layer.hidden)
        .and_then(|root| {
            state
                .window_surface_layer(root.handle, window.replaced)
                .filter(|layer| layer.latest.is_some())
                .or_else(|| {
                    (undrawn_surface || window.replaced > 0)
                        .then(|| state.window_surface_drawn_layer(root.handle))
                        .flatten()
                })
        })
        .filter(|layer| !layer.hidden)
        .filter(|layer| layer.latest_stored_ns >= window.surface_ns)
        .and_then(|layer| Some((layer, layer.latest.as_ref()?)))
        .map_or(WindowFrame::Undrawn, |(layer, buffer)| {
            if buffer.frame_number < needed {
                return WindowFrame::Behind;
            }
            WindowFrame::Stored {
                generation: layer.latest_generation,
                frame: buffer.frame_number,
            }
        })
}

/// Why `sample` may not be bound to C1's current pixels, or `None` when it may.
///
/// Three facts are needed: each visible window of the sample has its own frame
/// from a draw at or after the tree, the process has not drawn a newer window,
/// and the foreground has not moved to another process that has drawn.
#[must_use]
pub fn tree_bind_block(
    sample: &SampledWindows,
    foreground: u32,
    wms: &WmsState,
    state: &SurfaceState,
) -> Option<&'static str> {
    let frames: Vec<_> = sample
        .windows
        .iter()
        .map(|window| window_frame(window, state))
        .collect();
    if frames.contains(&WindowFrame::Undrawn) {
        return Some(WINDOW_UNDRAWN);
    }
    if frames.contains(&WindowFrame::Behind) {
        return Some(WINDOW_FRAME_BEHIND);
    }
    let drawn = |window: &u64| wms.window_stored_frame(*window, state).is_some();
    if wms
        .process_windows(sample.process)
        .iter()
        .any(|window| wms.window_added_ns(*window) > sample.walk_ns && drawn(window))
    {
        return Some(WINDOW_OPENED_SINCE);
    }
    (foreground != sample.process && wms.process_windows(foreground).iter().any(drawn))
        .then_some(FOREGROUND_CHANGED)
}
