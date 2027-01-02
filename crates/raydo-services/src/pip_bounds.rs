//! Stock API-34 PiP bounds (`PipBoundsAlgorithm`, `PipSizeSpecHandler`,
//! `PipSnapAlgorithm`) on the session's display.
//!
//! The numbers come from the shell resources verified for the API-34 image:
//! `config_defaultPictureInPictureGravity=0x55`, screen edge insets `16x16` dp,
//! `config_pipLargeScreenOptimizedAspectRatio=0.5625`,
//! `config_pictureInPictureDefaultAspectRatio=1.777778`,
//! `default_minimal_size_pip_resizable_task=108dp`, default size percent `0.6`
//! and minimum size percent `0.5` (both SystemUI properties' defaults).

use crate::atms::{PIP_DEFAULT_ASPECT_RATIO, PIP_MAX_ASPECT_RATIO, PIP_MIN_ASPECT_RATIO};
use raydo_wm::{DisplaySpec, RectI};

/// `config_defaultPictureInPictureScreenEdgeInsets` (16 dp on each edge).
pub const PIP_SCREEN_EDGE_INSET_DP: f32 = 16.0;
/// `com.android.wm.shell.pip.phone.def_percentage` default.
pub const PIP_DEFAULT_SIZE_PERCENT: f32 = 0.6;
/// `com.android.wm.shell.pip.phone.min_percentage` default.
pub const PIP_MIN_SIZE_PERCENT: f32 = 0.5;
/// `config_pipLargeScreenOptimizedAspectRatio`.
pub const PIP_OPTIMIZED_ASPECT_RATIO: f32 = 0.5625;
/// `default_minimal_size_pip_resizable_task` (108 dp).
pub const PIP_DEFAULT_MIN_SIZE_DP: f32 = 108.0;
/// `config_defaultPictureInPictureGravity` (BOTTOM | RIGHT).
pub const PIP_DEFAULT_GRAVITY: i32 = 0x55;

/// Java `Math.round(float)`: floor(value + 0.5f) truncated to `int`.
fn java_round(value: f32) -> i32 {
    if value.is_nan() {
        return 0;
    }
    let shifted = value + 0.5f32;
    if shifted >= i32::MAX as f32 {
        i32::MAX
    } else if shifted <= i32::MIN as f32 {
        i32::MIN
    } else {
        shifted.floor() as i32
    }
}

/// Android `TypedValue.applyDimension` + `PipUtils.dpToPx`: `(int)(dp * density + 0.5f)`.
fn dp_to_px(dp: f32, density: f32) -> i32 {
    (dp * density + 0.5f32) as i32
}

/// Stock `PipSizeSpecHandler.getInsetBounds` with the reference display's
/// stable insets (`DisplayLayout.stableInsets`) and the 16 dp screen edge.
#[must_use]
pub fn inset_bounds(display: &DisplaySpec) -> RectI {
    let insets = display.app_insets();
    let edge_x = dp_to_px(PIP_SCREEN_EDGE_INSET_DP, display.density);
    let edge_y = dp_to_px(PIP_SCREEN_EDGE_INSET_DP, display.density);
    let width = display.frame.width();
    let height = display.frame.height();
    RectI::new(
        insets.left + edge_x,
        insets.top + edge_y,
        width - insets.right - edge_x,
        height - insets.bottom - edge_y,
    )
}

/// `config_pictureInPictureMinAspectRatio` .. `config_pictureInPictureMaxAspectRatio`.
#[must_use]
pub fn is_valid_aspect_ratio(aspect_ratio: f32) -> bool {
    aspect_ratio.is_finite()
        && aspect_ratio >= PIP_MIN_ASPECT_RATIO
        && aspect_ratio <= PIP_MAX_ASPECT_RATIO
}

fn default_min_size_px(display: &DisplaySpec) -> i32 {
    dp_to_px(PIP_DEFAULT_MIN_SIZE_DP, display.density)
}

/// Large-screen `SizeSpecLargeScreenOptimizedImpl.getMaxSize`.
#[must_use]
pub fn max_size(display: &DisplaySpec, aspect_ratio: f32) -> (i32, i32) {
    let inset = inset_bounds(display);
    let width = display.frame.width();
    let height = display.frame.height();
    let total_horizontal_padding = inset.left + (width - inset.right);
    let total_vertical_padding = inset.top + (height - inset.bottom);
    let shorter_length = (1.0f32
        * (width - total_horizontal_padding).min(height - total_vertical_padding) as f32)
        as i32;
    let optimized_max = 1.0f32 / PIP_OPTIMIZED_ASPECT_RATIO;
    if aspect_ratio >= PIP_OPTIMIZED_ASPECT_RATIO && aspect_ratio <= optimized_max {
        let max_width = (PIP_OPTIMIZED_ASPECT_RATIO * shorter_length as f32
            + shorter_length as f32 * (aspect_ratio - PIP_OPTIMIZED_ASPECT_RATIO)
                / (1.0f32 + aspect_ratio)) as i32;
        let max_height = java_round(max_width as f32 / aspect_ratio);
        (max_width, max_height)
    } else if aspect_ratio > 1.0f32 {
        let max_width = shorter_length;
        let max_height = java_round(max_width as f32 / aspect_ratio);
        (max_width, max_height)
    } else {
        let max_height = shorter_length;
        let max_width = java_round(max_height as f32 * aspect_ratio);
        (max_width, max_height)
    }
}

/// Large-screen `SizeSpecLargeScreenOptimizedImpl.getMinSize`.
#[must_use]
pub fn min_size(display: &DisplaySpec, aspect_ratio: f32) -> (i32, i32) {
    let max = max_size(display, aspect_ratio);
    let mut min_width = java_round(max.0 as f32 * PIP_MIN_SIZE_PERCENT);
    let mut min_height = java_round(max.1 as f32 * PIP_MIN_SIZE_PERCENT);
    let default_min = default_min_size_px(display);
    if aspect_ratio > 1.0f32 {
        min_height = min_height.max(default_min);
        min_width = java_round(min_height as f32 * aspect_ratio);
    } else {
        min_width = min_width.max(default_min);
        min_height = java_round(min_width as f32 / aspect_ratio);
    }
    (min_width, min_height)
}

/// Large-screen `SizeSpecLargeScreenOptimizedImpl.getDefaultSize`.
#[must_use]
pub fn default_size(display: &DisplaySpec, aspect_ratio: f32) -> (i32, i32) {
    let min = min_size(display, aspect_ratio);
    let max = max_size(display, aspect_ratio);
    let default_width = java_round(max.0 as f32 * PIP_DEFAULT_SIZE_PERCENT).max(min.0);
    let default_height = java_round(default_width as f32 / aspect_ratio);
    (default_width, default_height)
}

/// Large-screen `SizeSpecLargeScreenOptimizedImpl.getSizeForAspectRatio`.
#[must_use]
pub fn size_for_aspect_ratio(
    display: &DisplaySpec,
    current: (i32, i32),
    aspect_ratio: f32,
) -> (i32, i32) {
    let current_aspect = current.0 as f32 / current.1 as f32;
    let current_max = max_size(display, current_aspect);
    let current_percent = current.0 as f32 / current_max.0 as f32;
    let updated_max = max_size(display, aspect_ratio);
    let mut width = java_round(updated_max.0 as f32 * current_percent);
    let mut height = java_round(updated_max.1 as f32 * current_percent);
    let min_edge = default_min_size_px(display);
    if width < min_edge && aspect_ratio <= 1.0f32 {
        width = min_edge;
        height = java_round(width as f32 / aspect_ratio);
    } else if height < min_edge && aspect_ratio > 1.0f32 {
        height = min_edge;
        width = java_round(height as f32 * aspect_ratio);
    }
    (width, height)
}

/// Stock `PipBoundsAlgorithm.getMovementBounds` for a stack size: a rect whose
/// `right`/`bottom` are the maximum allowed left/top offsets (the same
/// representation Android's `Rect` uses for the movement bounds).
fn movement_bounds_for(inset: RectI, bounds: RectI) -> RectI {
    RectI::new(
        inset.left,
        inset.top,
        inset.left.max(inset.right - bounds.width()),
        inset.top.max(inset.bottom - bounds.height()),
    )
}

/// `PipSnapAlgorithm.snapRectToClosestEdge` for `STASH_TYPE_NONE`.
fn snap_to_closest_edge(bounds: RectI, movement: RectI) -> RectI {
    let left_edge = bounds.left;
    let bounded_left = movement.left.max(movement.right.min(left_edge));
    let bounded_top = movement.top.max(movement.bottom.min(bounds.top));
    let from_left = (left_edge - movement.left).abs();
    let from_top = (bounds.top - movement.top).abs();
    let from_right = (movement.right - left_edge).abs();
    let from_bottom = (movement.bottom - bounds.top).abs();
    let shortest = from_left.min(from_right).min(from_top).min(from_bottom);
    if shortest == from_left {
        RectI::new(
            movement.left,
            bounded_top,
            movement.left + bounds.width(),
            bounded_top + bounds.height(),
        )
    } else if shortest == from_top {
        RectI::new(
            bounded_left,
            movement.top,
            bounded_left + bounds.width(),
            movement.top + bounds.height(),
        )
    } else if shortest == from_right {
        RectI::new(
            movement.right,
            bounded_top,
            movement.right + bounds.width(),
            bounded_top + bounds.height(),
        )
    } else {
        RectI::new(
            bounded_left,
            movement.bottom,
            bounded_left + bounds.width(),
            movement.bottom + bounds.height(),
        )
    }
}

fn snap_fraction(bounds: RectI, movement: RectI) -> f32 {
    let tmp = snap_to_closest_edge(bounds, movement);
    let width_fraction = (tmp.left - movement.left) as f32 / movement.width() as f32;
    let height_fraction = (tmp.top - movement.top) as f32 / movement.height() as f32;
    if tmp.top == movement.top {
        width_fraction
    } else if tmp.left == movement.right {
        1.0f32 + height_fraction
    } else if tmp.top == movement.bottom {
        2.0f32 + (1.0f32 - width_fraction)
    } else {
        3.0f32 + (1.0f32 - height_fraction)
    }
}

fn apply_snap_fraction(bounds: RectI, movement: RectI, snap_fraction: f32) -> RectI {
    let width = bounds.width();
    let height = bounds.height();
    if snap_fraction < 1.0f32 {
        let offset = movement.left + (snap_fraction * movement.width() as f32) as i32;
        RectI::new(offset, movement.top, offset + width, movement.top + height)
    } else if snap_fraction < 2.0f32 {
        let fraction = snap_fraction - 1.0f32;
        let offset = movement.top + (fraction * movement.height() as f32) as i32;
        RectI::new(movement.right, offset, movement.right + width, offset + height)
    } else if snap_fraction < 3.0f32 {
        let fraction = snap_fraction - 2.0f32;
        let offset =
            movement.left + ((1.0f32 - fraction) * movement.width() as f32) as i32;
        RectI::new(offset, movement.bottom, offset + width, movement.bottom + height)
    } else {
        let fraction = snap_fraction - 3.0f32;
        let offset =
            movement.top + ((1.0f32 - fraction) * movement.height() as f32) as i32;
        RectI::new(movement.left, offset, movement.left + width, offset + height)
    }
}

/// Stock `PipBoundsAlgorithm.transformBoundsToAspectRatio`.
#[must_use]
pub fn transform_bounds_to_aspect_ratio(
    display: &DisplaySpec,
    bounds: RectI,
    aspect_ratio: f32,
    use_current_min_edge_size: bool,
    use_current_size: bool,
) -> RectI {
    let inset = inset_bounds(display);
    let movement_before = movement_bounds_for(inset, bounds);
    let fraction = snap_fraction(bounds, movement_before);
    let size = if use_current_min_edge_size || use_current_size {
        size_for_aspect_ratio(display, (bounds.width(), bounds.height()), aspect_ratio)
    } else {
        default_size(display, aspect_ratio)
    };
    let center_x = (bounds.left + bounds.right) >> 1;
    let center_y = (bounds.top + bounds.bottom) >> 1;
    let left = (center_x as f32 - size.0 as f32 / 2.0f32) as i32;
    let top = (center_y as f32 - size.1 as f32 / 2.0f32) as i32;
    let resized = RectI::new(left, top, left + size.0, top + size.1);
    let movement_after = movement_bounds_for(inset, resized);
    apply_snap_fraction(resized, movement_after, fraction)
}

fn transform_bounds_to_aspect_ratio_if_valid(
    display: &DisplaySpec,
    bounds: RectI,
    aspect_ratio: f32,
    use_current_min_edge_size: bool,
    use_current_size: bool,
) -> RectI {
    if !is_valid_aspect_ratio(aspect_ratio) {
        return bounds;
    }
    transform_bounds_to_aspect_ratio(
        display,
        bounds,
        aspect_ratio,
        use_current_min_edge_size,
        use_current_size,
    )
}

/// `PipBoundsAlgorithm.getDefaultBounds`: the default size at the default
/// aspect ratio, positioned with the stock gravity (`0x55`, bottom-right).
#[must_use]
pub fn default_bounds(display: &DisplaySpec) -> RectI {
    let inset = inset_bounds(display);
    let (width, height) = default_size(display, PIP_DEFAULT_ASPECT_RATIO);
    // Gravity.apply(0x55, width, height, inset, 0, 0): BOTTOM | RIGHT.
    debug_assert_eq!(PIP_DEFAULT_GRAVITY, 0x55);
    RectI::new(inset.right - width, inset.bottom - height, inset.right, inset.bottom)
}

/// `PipBoundsAlgorithm.getEntryDestinationBounds` (the keep-clear list is empty
/// in Raydo): default bounds transformed to the requested aspect ratio.
#[must_use]
pub fn entry_bounds(display: &DisplaySpec, aspect_ratio: f32) -> RectI {
    let base = default_bounds(display);
    transform_bounds_to_aspect_ratio_if_valid(display, base, aspect_ratio, false, false)
}

/// `PipBoundsAlgorithm.getAdjustedDestinationBounds`: resize the current PiP
/// bounds to a new aspect ratio, preserving the current size percentage and
/// snap edge.
#[must_use]
pub fn adjusted_bounds(display: &DisplaySpec, current: RectI, aspect_ratio: f32) -> RectI {
    transform_bounds_to_aspect_ratio_if_valid(display, current, aspect_ratio, true, false)
}

/// `PipBoundsAlgorithm.getValidSourceHintRect(params, sourceBounds,
/// destinationBounds)`: the hint must be contained by the task bounds and be
/// strictly larger than the destination on both axes.
#[must_use]
pub fn valid_source_hint(
    hint: Option<RectI>,
    task_bounds: RectI,
    destination_bounds: RectI,
) -> Option<RectI> {
    let hint = hint?;
    let contained = task_bounds.left <= hint.left
        && task_bounds.top <= hint.top
        && task_bounds.right >= hint.right
        && task_bounds.bottom >= hint.bottom;
    if !contained {
        return None;
    }
    if hint.width() > destination_bounds.width()
        && hint.height() > destination_bounds.height()
    {
        Some(hint)
    } else {
        None
    }
}

/// `config_defaultPictureInPictureMenuHeight`-like control strip height: one
/// 48 dp row inside the pinned window, clamped to the window height.
pub const PIP_MENU_STRIP_DP: f32 = 48.0;

/// One clickable slot of the pinned window's menu (SystemUI's PiP menu).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipMenuKind {
    /// Close button (left edge); runs a custom close action first when set.
    Close,
    /// A remote action from `PictureInPictureParams.getActions()`.
    Action(usize),
    /// Expand button (right edge).
    Expand,
}

/// One PiP menu slot with its display-space hit rectangle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipMenuItem {
    /// Button kind and action index.
    pub kind: PipMenuKind,
    /// Clickable rectangle in display pixels.
    pub bounds: RectI,
}

/// Lay out the stock-style PiP menu over the bottom strip of `bounds`: close at
/// the left edge, remote actions in the middle, expand at the right edge.
#[must_use]
pub fn menu_items(bounds: RectI, action_count: usize, density: f32) -> Vec<PipMenuItem> {
    let slots = action_count.saturating_add(2).max(2);
    let width = bounds.width().max(1);
    let strip_height = dp_to_px(PIP_MENU_STRIP_DP, density)
        .max(1)
        .min(bounds.height().max(1));
    let strip_top = bounds.bottom - strip_height;
    let mut items = Vec::with_capacity(slots);
    for index in 0..slots {
        let left = bounds.left + width * index as i32 / slots as i32;
        let right = if index + 1 == slots {
            bounds.right
        } else {
            bounds.left + width * (index + 1) as i32 / slots as i32
        };
        let kind = if index == 0 {
            PipMenuKind::Close
        } else if index + 1 == slots {
            PipMenuKind::Expand
        } else {
            PipMenuKind::Action(index - 1)
        };
        items.push(PipMenuItem {
            kind,
            bounds: RectI::new(left, strip_top, right.max(left + 1), bounds.bottom),
        });
    }
    items
}

/// Stock drag result (`PipBoundsAlgorithm.getMovementBounds` +
/// `PipSnapAlgorithm.snapRectToClosestEdge`): move `current` by `(dx, dy)`
/// inside the PiP inset bounds, then snap to the closest edge.
#[must_use]
pub fn drag_bounds(display: &DisplaySpec, current: RectI, dx: i32, dy: i32) -> RectI {
    let inset = inset_bounds(display);
    let movement = movement_bounds_for(inset, current);
    let max_left = movement.right.max(movement.left);
    let max_top = movement.bottom.max(movement.top);
    let left = current.left.saturating_add(dx).clamp(movement.left, max_left);
    let top = current.top.saturating_add(dy).clamp(movement.top, max_top);
    let moved = RectI::new(
        left,
        top,
        left + current.width(),
        top + current.height(),
    );
    snap_to_closest_edge(moved, movement)
}
