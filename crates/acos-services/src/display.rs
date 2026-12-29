//! `IDisplayManager` — the single 1080×2400@420dpi default display.
//
// Values are MEASURED from
// `fixtures/reference/hello-views/art-api34-x86_64/display.txt`
// (`init=1080x2400 420dpi app=1080x2209`, `ROTATION_0`,
// `NavigationBar0` present) and `device-config.json`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

/// A display configuration override applied before an app boots.
///
/// `acos launch --density 400` (and `--display 1080x2400`, `--reference`) set
/// this so ACOS is laid out on the phone's display instead of the API-34
/// emulator reference. The phone under test is `1080x2400 @ 400 dpi` with a
/// 108 px status bar and gesture navigation (zero navigation-bar inset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayOverride {
    /// Logical width in pixels.
    pub width: i32,
    /// Logical height in pixels.
    pub height: i32,
    /// Density in dpi (`400` on the moto g35).
    pub density_dpi: i32,
    /// Status-bar top inset in pixels (`108`).
    pub status_bar_top: i32,
    /// Navigation-bar bottom inset in pixels (`0` for gesture navigation).
    pub nav_bar_bottom: i32,
}

impl DisplayOverride {
    /// The moto g35 under test: 1080x2400 @ 400 dpi, 108 px
    /// status bar, gesture navigation.
    #[must_use]
    pub const fn phone() -> Self {
        Self {
            width: 1080,
            height: 2400,
            density_dpi: 400,
            status_bar_top: 108,
            nav_bar_bottom: 0,
        }
    }

    /// Smallest screen width in dp, rounded to nearest.
    #[must_use]
    pub fn screen_width_dp(&self) -> i32 {
        (self.width * 160 + self.density_dpi / 2) / self.density_dpi.max(1)
    }

    /// Screen height in dp, rounded to nearest.
    #[must_use]
    pub fn screen_height_dp(&self) -> i32 {
        (self.height * 160 + self.density_dpi / 2) / self.density_dpi.max(1)
    }

    /// Application height in pixels (`height - status - nav`).
    #[must_use]
    pub fn app_height(&self) -> i32 {
        (self.height - self.status_bar_top - self.nav_bar_bottom).max(0)
    }

    /// `"1080x2400@400/108/0"`: the compact wire/env encoding.
    #[must_use]
    pub fn spec(&self) -> String {
        format!(
            "{}x{}@{}/{}/{}",
            self.width, self.height, self.density_dpi, self.status_bar_top, self.nav_bar_bottom
        )
    }

    /// Parse [`Self::spec`].
    #[must_use]
    pub fn parse(spec: &str) -> Option<Self> {
        Self::parse_result(spec).ok()
    }

    pub fn parse_result(spec: &str) -> std::result::Result<Self, String> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Err("display spec is empty; expected WIDTHxHEIGHT[@DPI[/STATUS[/NAV]]]".into());
        }
        let (size, density) = match spec.split_once('@') {
            Some((size, density)) => (size, Some(density)),
            None => (spec, None),
        };
        let (w, h) = size.split_once('x').ok_or_else(|| {
            format!("invalid display {spec:?}: expected WIDTHxHEIGHT[@DPI[/STATUS[/NAV]]]")
        })?;
        let parse_dim = |name: &str, raw: &str| -> std::result::Result<i32, String> {
            let value: i32 = raw
                .parse()
                .map_err(|_| format!("invalid display {spec:?}: {name} {raw:?} is not an integer"))?;
            if !(1..=8192).contains(&value) {
                return Err(format!("invalid display {spec:?}: {name} must be 1..=8192, got {value}"));
            }
            Ok(value)
        };
        let width = parse_dim("width", w)?;
        let height = parse_dim("height", h)?;
        let (density_dpi, status_bar_top, nav_bar_bottom) = match density {
            None => (420, DEFAULT_STATUS_INSET, DEFAULT_NAV_INSET),
            Some(density) => {
                let parts: Vec<&str> = density.split('/').collect();
                if parts.is_empty() || parts.len() > 3 {
                    return Err(format!(
                        "invalid display {spec:?}: expected DPI[/STATUS[/NAV]]"
                    ));
                }
                let dpi: i32 = parts[0].parse().map_err(|_| {
                    format!("invalid display {spec:?}: density {:?} is not an integer", parts[0])
                })?;
                if !(72..=1000).contains(&dpi) {
                    return Err(format!(
                        "invalid display {spec:?}: density must be 72..=1000, got {dpi}"
                    ));
                }
                let parse_inset =
                    |name: &str, raw: Option<&&str>, default: i32| -> std::result::Result<i32, String> {
                        let Some(raw) = raw else {
                            return Ok(default);
                        };
                        let value: i32 = raw.parse().map_err(|_| {
                            format!("invalid display {spec:?}: {name} {raw:?} is not an integer")
                        })?;
                        if value < 0 {
                            return Err(format!(
                                "invalid display {spec:?}: {name} must be >= 0, got {value}"
                            ));
                        }
                        Ok(value)
                    };
                let status = parse_inset("status inset", parts.get(1), DEFAULT_STATUS_INSET)?;
                let nav = parse_inset("nav inset", parts.get(2), DEFAULT_NAV_INSET)?;
                if i64::from(status) + i64::from(nav) >= i64::from(height) {
                    return Err(format!(
                        "invalid display {spec:?}: status and nav insets must total less than height {height}"
                    ));
                }
                (dpi, status, nav)
            }
        };
        let parsed = Self {
            width,
            height,
            density_dpi,
            status_bar_top,
            nav_bar_bottom,
        };
        parsed.validate()?;
        Ok(parsed)
    }

    pub fn validate(&self) -> std::result::Result<(), String> {
        if !(1..=8192).contains(&self.width) {
            return Err(format!("width must be 1..=8192, got {}", self.width));
        }
        if !(1..=8192).contains(&self.height) {
            return Err(format!("height must be 1..=8192, got {}", self.height));
        }
        if !(72..=1000).contains(&self.density_dpi) {
            return Err(format!(
                "density must be 72..=1000, got {}",
                self.density_dpi
            ));
        }
        if self.status_bar_top < 0 {
            return Err(format!(
                "status inset must be >= 0, got {}",
                self.status_bar_top
            ));
        }
        if self.nav_bar_bottom < 0 {
            return Err(format!(
                "nav inset must be >= 0, got {}",
                self.nav_bar_bottom
            ));
        }
        if i64::from(self.status_bar_top) + i64::from(self.nav_bar_bottom)
            >= i64::from(self.height)
        {
            return Err(format!(
                "status and nav insets must total less than height {}",
                self.height
            ));
        }
        Ok(())
    }
}

const DEFAULT_STATUS_INSET: i32 = 128;
const DEFAULT_NAV_INSET: i32 = 63;

static OVERRIDE: OnceLock<Mutex<Option<DisplayOverride>>> = OnceLock::new();

fn override_slot() -> &'static Mutex<Option<DisplayOverride>> {
    OVERRIDE.get_or_init(|| Mutex::new(None))
}

/// Install (or clear) the process-wide display override.
///
/// The `acos serve` daemon replaces any prior session on launch, so one global
/// override is sufficient and matches the single-live-runtime transport seam.
pub fn set_display_override(override_: Option<DisplayOverride>) {
    *override_slot().lock().unwrap_or_else(|e| e.into_inner()) = override_;
}

/// The active display override: the in-process value, else `ACOS_DISPLAY_OVERRIDE`
/// (`"1080x2400@400/108/0"`), which the daemon inherits from `acos launch`.
#[must_use]
pub fn display_override() -> Option<DisplayOverride> {
    if let Some(o) = *override_slot().lock().unwrap_or_else(|e| e.into_inner()) {
        return Some(o);
    }
    std::env::var("ACOS_DISPLAY_OVERRIDE")
        .ok()
        .and_then(|s| DisplayOverride::parse(&s))
}

use acos_aidl::MethodInfo;
use acos_parcel::{BinderId, Parcel};

use crate::error::{Result, ServiceError};
use crate::host::{CallResult, PendingDelivery, ServiceObject, UnsupportedNote};
use crate::parcelable;
use crate::value::{Parcelable, Value};

// One `android.view.Display$Mode` — `Display.Mode.writeToParcel`
// (`Display.java:2375-2382`):
//
// ```text
// writeInt(mModeId) writeInt(mWidth) writeInt(mHeight)
// writeFloat(mPeakRefreshRate) writeFloat(mVsyncRate)
// writeFloatArray(mAlternativeRefreshRates) writeIntArray(mSupportedHdrTypes)
// ```
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayMode {
    /// `mModeId`.
    pub mode_id: i32,
    /// `mWidth`.
    pub width: i32,
    /// `mHeight`.
    pub height: i32,
    /// `mPeakRefreshRate`.
    pub refresh_rate: f32,
    /// `mAlternativeRefreshRates` (`writeFloatArray`).
    pub alternative_refresh_rates: Vec<f32>,
    /// `mSupportedHdrTypes` (`writeIntArray`).
    pub supported_hdr_types: Vec<i32>,
}

impl DisplayMode {
    /// A mode with no alternative refresh rates and no HDR types (the
    /// `Display.Mode(int, int, int, float)` constructor).
    #[must_use]
    pub fn new(mode_id: i32, width: i32, height: i32, refresh_rate: f32) -> Self {
        Self {
            mode_id,
            width,
            height,
            refresh_rate,
            alternative_refresh_rates: Vec::new(),
            supported_hdr_types: Vec::new(),
        }
    }

    fn to_parcelable(&self) -> Parcelable {
        Parcelable::ordered(
            "android.view.Display$Mode",
            vec![
                Value::Int(self.mode_id),
                Value::Int(self.width),
                Value::Int(self.height),
                Value::Float(self.refresh_rate),
                Value::FloatArray(Some(self.alternative_refresh_rates.clone())),
                Value::IntArray(Some(self.supported_hdr_types.clone())),
            ],
        )
    }

    fn from_parcelable(p: &Parcelable) -> Option<Self> {
        let f = p.fields()?;
        let float_array = |v: &Value| match v {
            Value::FloatArray(a) => Some(a.clone().unwrap_or_default()),
            _ => None,
        };
        let int_array = |v: &Value| match v {
            Value::IntArray(a) => Some(a.clone().unwrap_or_default()),
            _ => None,
        };
        Some(Self {
            mode_id: f.first()?.as_int()?,
            width: f.get(1)?.as_int()?,
            height: f.get(2)?.as_int()?,
            refresh_rate: f.get(3)?.as_float()?,
            alternative_refresh_rates: float_array(f.get(4)?)?,
            supported_hdr_types: int_array(f.get(5)?)?,
        })
    }
}

/// A rectangle as `Rect.writeToParcel` writes it (`left, top, right, bottom`).
pub type RectI = (i32, i32, i32, i32);

/// A real display cutout — the variant-`1` branch of
/// `DisplayCutout$ParcelableWrapper.writeCutoutToParcel`
/// (`DisplayCutout.java:1467-1482`).
#[derive(Debug, Clone, PartialEq)]
pub struct CutoutGeometry {
    /// `mSafeInsets` (`left, top, right, bottom`).
    pub safe_insets: RectI,
    /// `mBounds.getRects()` — exactly four rects
    /// (`LEFT, TOP, RIGHT, BOTTOM`, `BOUNDS_POSITION_LENGTH = 4`).
    pub bounds: [RectI; 4],
    /// `mWaterfallInsets`.
    pub waterfall_insets: RectI,
    /// `mCutoutPathParserInfo.displayWidth`.
    pub display_width: i32,
    /// `mCutoutPathParserInfo.displayHeight`.
    pub display_height: i32,
    /// `mCutoutPathParserInfo.physicalDisplayWidth`.
    pub physical_display_width: i32,
    /// `mCutoutPathParserInfo.physicalDisplayHeight`.
    pub physical_display_height: i32,
    /// `mCutoutPathParserInfo.density`.
    pub density: f32,
    /// `mCutoutPathParserInfo.cutoutSpec` (`writeString`, i.e. UTF-16).
    pub cutout_spec: Option<String>,
    /// `mCutoutPathParserInfo.rotation`.
    pub rotation: i32,
    /// `mCutoutPathParserInfo.scale`.
    pub scale: f32,
    /// `mCutoutPathParserInfo.physicalPixelDisplaySizeRatio`.
    pub physical_pixel_display_size_ratio: f32,
}

/// The three wire variants of `writeCutoutToParcel`.
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayCutout {
    /// `writeToParcel(null)` — variant `-1`.
    Null,
    /// `DisplayCutout.NO_CUTOUT` — variant `0`.
    None,
    /// A real cutout — variant `1`.
    Some(CutoutGeometry),
}

impl DisplayCutout {
    fn to_parcelable(&self) -> Parcelable {
        let mut values = Vec::new();
        match self {
            Self::Null => values.push(Value::Int(-1)),
            Self::None => values.push(Value::Int(0)),
            Self::Some(g) => {
                values.push(Value::Int(1));
                values.push(Value::Parcelable(rect(&g.safe_insets))); // writeTypedObject
                values.push(Value::List(Some(
                    g.bounds
                        .iter()
                        .map(|r| Value::Parcelable(rect(r)))
                        .collect(),
                ))); // writeTypedArray
                values.push(Value::Parcelable(rect(&g.waterfall_insets))); // writeTypedObject
                values.push(Value::Int(g.display_width));
                values.push(Value::Int(g.display_height));
                values.push(Value::Int(g.physical_display_width));
                values.push(Value::Int(g.physical_display_height));
                values.push(Value::Float(g.density));
                values.push(Value::Str(g.cutout_spec.clone())); // writeString
                values.push(Value::Int(g.rotation));
                values.push(Value::Float(g.scale));
                values.push(Value::Float(g.physical_pixel_display_size_ratio));
            }
        }
        Parcelable::ordered(parcelable::DISPLAY_CUTOUT_CLASS, values)
    }

    fn from_parcelable(p: &Parcelable) -> Option<Self> {
        let f = p.fields()?;
        match f.first()?.as_int()? {
            -1 => Some(Self::Null),
            0 => Some(Self::None),
            1 => {
                if f.len() != 13 {
                    return None;
                }
                let safe_insets = rect_fields(f.get(1)?.as_parcelable()?)?;
                let Value::List(Some(items)) = f.get(2)? else {
                    return None;
                };
                let mut bounds = [(0, 0, 0, 0); 4];
                if items.len() != 4 {
                    return None;
                }
                for (slot, item) in bounds.iter_mut().zip(items) {
                    *slot = rect_fields(item.as_parcelable()?)?;
                }
                Some(Self::Some(CutoutGeometry {
                    safe_insets,
                    bounds,
                    waterfall_insets: rect_fields(f.get(3)?.as_parcelable()?)?,
                    display_width: f.get(4)?.as_int()?,
                    display_height: f.get(5)?.as_int()?,
                    physical_display_width: f.get(6)?.as_int()?,
                    physical_display_height: f.get(7)?.as_int()?,
                    density: f.get(8)?.as_float()?,
                    cutout_spec: match f.get(9)? {
                        Value::Str(s) => s.clone(),
                        _ => return None,
                    },
                    rotation: f.get(10)?.as_int()?,
                    scale: f.get(11)?.as_float()?,
                    physical_pixel_display_size_ratio: f.get(12)?.as_float()?,
                }))
            }
            _ => None,
        }
    }
}

/// `android.graphics.Rect` as a typed parcelable (no marker).
fn rect(r: &RectI) -> Parcelable {
    Parcelable::ordered(
        "android.graphics.Rect",
        vec![
            Value::Int(r.0),
            Value::Int(r.1),
            Value::Int(r.2),
            Value::Int(r.3),
        ],
    )
}

/// Decode a `Rect`/`Insets` payload (`left, top, right, bottom`).
fn rect_fields(p: &Parcelable) -> Option<RectI> {
    let f = p.fields()?;
    Some((
        f.first()?.as_int()?,
        f.get(1)?.as_int()?,
        f.get(2)?.as_int()?,
        f.get(3)?.as_int()?,
    ))
}

/// The typed `DisplayInfo` fields ACOS serves, in the API-34
/// `writeToParcel` order.
///
/// The field *order* is the whole point: API 34 rewrote
/// `DisplayInfo.writeToParcel` (`DisplayInfo.java:587-647`, 51 `Parcel.write*`
/// sites) and the pre-API-34 ACOS table desynchronised the framework's own
/// reader (`DisplayCutout.readCutoutFromParcel → bad array lengths`). Every
/// field below is written in the framework's order by
/// [`DisplayInfo::to_parcelable`]; the fields ACOS does not model are written
/// with the values the framework's own `DisplayInfo()` constructor has
/// (`null` object fields, `NaN` `hdrSdrRatio`, an *empty* (not null)
/// `thermalRefreshRateThrottling` `SparseArray`).
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayInfo {
    /// Display id (0).
    pub display_id: i32,
    /// `layerStack` (0 for the default display).
    pub layer_stack: i32,
    /// `displayGroupId` (0: the default display group).
    pub display_group_id: i32,
    /// Logical width in physical pixels.
    pub logical_width: i32,
    /// Logical height in physical pixels.
    pub logical_height: i32,
    /// Application width (excludes system decor).
    pub app_width: i32,
    /// Application height.
    pub app_height: i32,
    /// `smallestNominalAppWidth`.
    pub smallest_nominal_app_width: i32,
    /// `smallestNominalAppHeight`.
    pub smallest_nominal_app_height: i32,
    /// `largestNominalAppWidth`.
    pub largest_nominal_app_width: i32,
    /// `largestNominalAppHeight`.
    pub largest_nominal_app_height: i32,
    /// Display name.
    pub name: String,
    /// Display flags.
    pub flags: i32,
    /// `TYPE_INTERNAL` = 1.
    pub display_type: i32,
    /// Installation orientation.
    pub install_orientation: i32,
    /// Rotation (`ROTATION_0` = 0).
    pub rotation: i32,
    /// Active mode id.
    pub mode_id: i32,
    /// Default mode id.
    pub default_mode_id: i32,
    /// User-preferred mode id (`0` = no preference).
    pub user_preferred_mode_id: i32,
    /// `supportedModes` (`writeInt(length)` + each `Mode.writeToParcel`).
    pub supported_modes: Vec<DisplayMode>,
    /// Logical density DPI (420).
    pub density_dpi: i32,
    /// `physicalXDpi`.
    pub physical_x_dpi: f32,
    /// `physicalYDpi`.
    pub physical_y_dpi: f32,
    /// `appVsyncOffsetNanos`.
    pub app_vsync_offset_nanos: i64,
    /// `presentationDeadlineNanos`.
    pub presentation_deadline_nanos: i64,
    /// Display state (`STATE_ON` = 2).
    pub state: i32,
    /// `committedState`.
    pub committed_state: i32,
    /// `ownerUid` (the fixture app uid, `10192`).
    pub owner_uid: i32,
    /// `removeMode`.
    pub remove_mode: i32,
    /// `refreshRateOverride` (`0` = none).
    pub refresh_rate_override: f32,
    /// `brightnessMinimum`.
    pub brightness_minimum: f32,
    /// `brightnessMaximum`.
    pub brightness_maximum: f32,
    /// `brightnessDefault`.
    pub brightness_default: f32,
    /// `userDisabledHdrTypes` (`writeInt(length)` + ints).
    pub user_disabled_hdr_types: Vec<i32>,
    /// Refresh rate in Hz (60.000004 on the reference).
    pub refresh_rate: f32,
    /// Color mode (`COLOR_MODE_SRGB` = 0).
    pub color_mode: i32,
    /// `supportedColorModes` (`writeInt(length)` + ints).
    pub supported_color_modes: Vec<i32>,
    /// `minimalPostProcessingSupported`.
    pub minimal_post_processing_supported: bool,
    /// The display cutout (`writeCutoutToParcel`).
    pub cutout: DisplayCutout,
}

impl DisplayInfo {
    /// The reference hello-views display, with any active [`DisplayOverride`]
    /// applied so `getDisplayInfo` / `DisplayMetrics` follow `acos launch`.
    ///
    /// W7: under `ACOS_WM_INSETS=report` the app area is the full display, the
    /// same `appWidth`/`appHeight` a device reports for an edge-to-edge app;
    /// `carve` keeps the pre-W7 application area (`height - status - nav`).
    #[must_use]
    pub fn hello_views() -> Self {
        Self::hello_views_with(acos_wm::display::InsetsMode::from_env(
            acos_wm::display::DEFAULT_INSETS_MODE,
        ))
    }

    /// W7b: [`Self::hello_views`] with an explicit app-window inset model.
    ///
    /// The standard service set passes the WMS model here so `getDisplayInfo`
    /// and the window frames can never disagree about the app area.
    #[must_use]
    pub fn hello_views_with(insets_mode: acos_wm::display::InsetsMode) -> Self {
        let mut d = Self {
            display_id: 0,
            layer_stack: 0,
            display_group_id: 0,
            logical_width: 1080,
            logical_height: 2400,
            app_width: 1080,
            app_height: 2209,
            smallest_nominal_app_width: 1080,
            smallest_nominal_app_height: 2209,
            largest_nominal_app_width: 1080,
            largest_nominal_app_height: 2209,
            name: "Built-in Screen".to_string(),
            flags: 0,
            display_type: 1, // TYPE_INTERNAL
            install_orientation: 0,
            rotation: 0,
            mode_id: 1,
            default_mode_id: 1,
            user_preferred_mode_id: 0,
            supported_modes: Vec::new(),
            density_dpi: 420,
            physical_x_dpi: 420.0,
            physical_y_dpi: 420.0,
            app_vsync_offset_nanos: 0,
            presentation_deadline_nanos: 0,
            state: 2, // STATE_ON
            committed_state: 2,
            owner_uid: crate::pms::FIXTURE_UID,
            remove_mode: 0,
            refresh_rate_override: 0.0,
            brightness_minimum: 0.0,
            brightness_maximum: 1.0,
            brightness_default: 0.5,
            user_disabled_hdr_types: Vec::new(),
            refresh_rate: 60.000004_f32,
            color_mode: 0,                  // COLOR_MODE_SRGB
            supported_color_modes: vec![0], // {COLOR_MODE_DEFAULT}
            minimal_post_processing_supported: false,
            // The API-34 emulator has no cutout on this display; ART's own
            // reply (the seam this replaces) served `DisplayCutout.NO_CUTOUT`.
            cutout: DisplayCutout::None,
        };
        if let Some(o) = display_override() {
            d.logical_width = o.width;
            d.logical_height = o.height;
            d.app_width = o.width;
            d.app_height = if insets_mode.is_report() {
                o.height
            } else {
                o.app_height()
            };
            d.density_dpi = o.density_dpi;
            d.physical_x_dpi = o.density_dpi as f32;
            d.physical_y_dpi = o.density_dpi as f32;
        }
        if insets_mode.is_report() {
            d.app_height = d.logical_height;
        }
        d.smallest_nominal_app_width = d.logical_width;
        d.smallest_nominal_app_height = d.app_height;
        d.largest_nominal_app_width = d.logical_width;
        d.largest_nominal_app_height = d.app_height;
        d.supported_modes = vec![DisplayMode::new(
            d.mode_id,
            d.logical_width,
            d.logical_height,
            d.refresh_rate,
        )];
        d
    }

    /// Build the logical display record for a virtual display with no surface.
    #[must_use]
    pub fn virtual_display(
        display_id: i32,
        name: String,
        width: i32,
        height: i32,
        density_dpi: i32,
        flags: i32,
        refresh_rate: f32,
    ) -> Self {
        let refresh_rate = if refresh_rate > 0.0 { refresh_rate } else { 60.0 };
        let density = density_dpi as f32;
        Self {
            display_id,
            layer_stack: display_id,
            display_group_id: 0,
            logical_width: width,
            logical_height: height,
            app_width: width,
            app_height: height,
            smallest_nominal_app_width: width,
            smallest_nominal_app_height: height,
            largest_nominal_app_width: width,
            largest_nominal_app_height: height,
            name,
            flags,
            display_type: 5,
            install_orientation: 0,
            rotation: 0,
            mode_id: 1,
            default_mode_id: 1,
            user_preferred_mode_id: 0,
            supported_modes: vec![DisplayMode::new(1, width, height, refresh_rate)],
            density_dpi,
            physical_x_dpi: density,
            physical_y_dpi: density,
            app_vsync_offset_nanos: 0,
            presentation_deadline_nanos: 0,
            state: 2,
            committed_state: 2,
            owner_uid: crate::pms::FIXTURE_UID,
            remove_mode: 0,
            refresh_rate_override: 0.0,
            brightness_minimum: 0.0,
            brightness_maximum: 1.0,
            brightness_default: 0.5,
            user_disabled_hdr_types: Vec::new(),
            refresh_rate,
            color_mode: 0,
            supported_color_modes: vec![0],
            minimal_post_processing_supported: false,
            cutout: DisplayCutout::None,
        }
    }

    /// The wire value list, in `DisplayInfo.writeToParcel` order.
    ///
    /// The comments are the framework lines: `DisplayInfo.java:587-647`.
    #[must_use]
    pub fn to_parcelable(&self) -> Parcelable {
        Parcelable::ordered(
            parcelable::DISPLAY_INFO_CLASS,
            vec![
                Value::Int(self.layer_stack),      // writeInt(layerStack)
                Value::Int(self.flags),            // writeInt(flags)
                Value::Int(self.display_type),     // writeInt(type)
                Value::Int(self.display_id),       // writeInt(displayId)
                Value::Int(self.display_group_id), // writeInt(displayGroupId)
                // writeParcelable(address) — ACOS has no physical display id.
                Value::NamedParcelable(Parcelable::Null),
                // writeParcelable(deviceProductInfo)
                Value::NamedParcelable(Parcelable::Null),
                Value::Str8(Some(self.name.clone())), // writeString8(name)
                Value::Int(self.app_width),           // writeInt(appWidth)
                Value::Int(self.app_height),          // writeInt(appHeight)
                Value::Int(self.smallest_nominal_app_width),
                Value::Int(self.smallest_nominal_app_height),
                Value::Int(self.largest_nominal_app_width),
                Value::Int(self.largest_nominal_app_height),
                Value::Int(self.logical_width), // writeInt(logicalWidth)
                Value::Int(self.logical_height), // writeInt(logicalHeight)
                // DisplayCutout$ParcelableWrapper.writeCutoutToParcel
                Value::Parcelable(self.cutout.to_parcelable()),
                Value::Int(self.rotation),        // writeInt(rotation)
                Value::Int(self.mode_id),         // writeInt(modeId)
                Value::Float(self.refresh_rate),  // writeFloat(renderFrameRate)
                Value::Int(self.default_mode_id), // writeInt(defaultModeId)
                Value::Int(self.user_preferred_mode_id),
                // writeInt(supportedModes.length) + each Mode.writeToParcel
                Value::List(Some(
                    self.supported_modes
                        .iter()
                        .map(|m| Value::Parcelable(m.to_parcelable()))
                        .collect(),
                )),
                Value::Int(self.color_mode), // writeInt(colorMode)
                // writeInt(supportedColorModes.length) + each int
                Value::IntArray(Some(self.supported_color_modes.clone())),
                // writeParcelable(hdrCapabilities) — ACOS reports no HDR.
                Value::NamedParcelable(Parcelable::Null),
                Value::Bool(self.minimal_post_processing_supported),
                Value::Int(self.density_dpi), // writeInt(logicalDensityDpi)
                Value::Float(self.physical_x_dpi), // writeFloat(physicalXDpi)
                Value::Float(self.physical_y_dpi), // writeFloat(physicalYDpi)
                Value::Long(self.app_vsync_offset_nanos),
                Value::Long(self.presentation_deadline_nanos),
                Value::Int(self.state),           // writeInt(state)
                Value::Int(self.committed_state), // writeInt(committedState)
                Value::Int(self.owner_uid),       // writeInt(ownerUid)
                Value::Str8(None),                // writeString8(ownerPackageName)
                Value::Str8(None),                // writeString8(uniqueId)
                Value::Int(self.remove_mode),     // writeInt(removeMode)
                Value::Float(self.refresh_rate_override),
                Value::Float(self.brightness_minimum),
                Value::Float(self.brightness_maximum),
                Value::Float(self.brightness_default),
                // writeTypedObject(roundedCorners) — no rounded corners served.
                Value::TypedObject(Parcelable::Null),
                // writeInt(userDisabledHdrTypes.length) + each int
                Value::IntArray(Some(self.user_disabled_hdr_types.clone())),
                Value::Int(self.install_orientation), // writeInt(installOrientation)
                // writeTypedObject(displayShape)
                Value::TypedObject(Parcelable::Null),
                // writeTypedObject(layoutLimitedRefreshRate)
                Value::TypedObject(Parcelable::Null),
                // writeFloat(hdrSdrRatio) — `Float.NaN` is the framework default.
                Value::Float(f32::NAN),
                // writeSparseArray(thermalRefreshRateThrottling): the empty
                // array the framework's constructor installs (count 0).
                Value::List(Some(Vec::new())),
                Value::Str8(None), // writeString8(thermalBrightnessThrottlingDataId)
            ],
        )
    }

    /// Decode a typed parcelable produced by [`DisplayInfo::to_parcelable`]
    /// (indices are the `writeToParcel` positions above).
    #[must_use]
    pub fn from_parcelable(p: &Parcelable) -> Option<Self> {
        let f = p.fields()?;
        let int = |i: usize| f.get(i).and_then(Value::as_int);
        let float = |i: usize| f.get(i).and_then(Value::as_float);
        let long = |i: usize| f.get(i).and_then(Value::as_long);
        let modes = match f.get(22)? {
            Value::List(Some(items)) => items
                .iter()
                .map(|v| DisplayMode::from_parcelable(v.as_parcelable()?))
                .collect::<Option<Vec<_>>>()?,
            _ => return None,
        };
        Some(Self {
            layer_stack: int(0)?,
            flags: int(1)?,
            display_type: int(2)?,
            display_id: int(3)?,
            display_group_id: int(4)?,
            name: f.get(7)?.as_str()?.to_string(),
            app_width: int(8)?,
            app_height: int(9)?,
            smallest_nominal_app_width: int(10)?,
            smallest_nominal_app_height: int(11)?,
            largest_nominal_app_width: int(12)?,
            largest_nominal_app_height: int(13)?,
            logical_width: int(14)?,
            logical_height: int(15)?,
            cutout: DisplayCutout::from_parcelable(f.get(16)?.as_parcelable()?)?,
            rotation: int(17)?,
            mode_id: int(18)?,
            refresh_rate: float(19)?,
            default_mode_id: int(20)?,
            user_preferred_mode_id: int(21)?,
            supported_modes: modes,
            color_mode: int(23)?,
            density_dpi: int(27)?,
            physical_x_dpi: float(28)?,
            physical_y_dpi: float(29)?,
            app_vsync_offset_nanos: long(30)?,
            presentation_deadline_nanos: long(31)?,
            state: int(32)?,
            committed_state: int(33)?,
            owner_uid: int(34)?,
            remove_mode: int(37)?,
            refresh_rate_override: float(38)?,
            brightness_minimum: float(39)?,
            brightness_maximum: float(40)?,
            brightness_default: float(41)?,
            user_disabled_hdr_types: match f.get(43)? {
                Value::IntArray(a) => a.clone().unwrap_or_default(),
                _ => return None,
            },
            install_orientation: int(44)?,
            minimal_post_processing_supported: f.get(26)?.as_bool()?,
            supported_color_modes: match f.get(24)? {
                Value::IntArray(a) => a.clone().unwrap_or_default(),
                _ => return None,
            },
        })
    }
}
thread_local! {
    static LAST_DISPLAY_INFO: RefCell<Option<DisplayInfo>> = const { RefCell::new(None) };
}

/// Record the [`DisplayInfo`] a `getDisplayInfo` handler just served (or `None`
/// for an unknown display id).
///
/// The runtime transport re-encodes the reply through the real Java
/// `DisplayInfo.writeToParcel` (see `acos-runtime::display_java`); it cannot see
/// this crate's state, so the handler leaves the served value here the same way
/// the PMS caches its typed description.
pub fn cache_display_info(info: Option<DisplayInfo>) {
    LAST_DISPLAY_INFO.with(|slot| *slot.borrow_mut() = info);
}

/// The [`DisplayInfo`] recorded by the last `getDisplayInfo` handler call.
#[must_use]
pub fn cached_display_info() -> Option<DisplayInfo> {
    LAST_DISPLAY_INFO.with(|slot| slot.borrow().clone())
}

/// Mutable display state.
#[derive(Debug)]
pub struct DisplayState {
    /// The default display.
    pub default_display: DisplayInfo,
    /// Registered `IDisplayManagerCallback` binders.
    pub callbacks: Vec<u64>,
    /// Virtual displays created by applications, keyed by display id.
    pub virtual_displays: BTreeMap<i32, DisplayInfo>,
    /// Callback binder to virtual display id.
    pub virtual_display_callbacks: BTreeMap<u64, i32>,
    /// Next virtual display id.
    pub next_virtual_display_id: i32,
    pending_deliveries: Vec<PendingDelivery>,
    /// `IDisplayManager.setRefreshRateSwitchingType` value.
    pub refresh_rate_switching_type: i32,
    /// User preferred display mode of the default display.
    pub user_preferred_mode: Option<DisplayMode>,
    /// System preferred display mode of the default display.
    pub system_preferred_mode: Option<DisplayMode>,
    /// `setShouldAlwaysRespectAppRequestedMode` value.
    pub always_respect_app_requested_mode: bool,
}

impl DisplayState {
    /// New state with the default display.
    #[must_use]
    pub fn new(default_display: DisplayInfo) -> Self {
        Self {
            default_display,
            callbacks: Vec::new(),
            virtual_displays: BTreeMap::new(),
            virtual_display_callbacks: BTreeMap::new(),
            next_virtual_display_id: 2,
            pending_deliveries: Vec::new(),
            refresh_rate_switching_type: 1,
            user_preferred_mode: None,
            system_preferred_mode: None,
            always_respect_app_requested_mode: false,
        }
    }

    fn queue_virtual_display_callback(&mut self, callback: u64, code: u32, method: &str) {
        if callback == 0 {
            return;
        }
        let mut data = Parcel::new();
        let _ = data.write_interface_token("android.hardware.display.IVirtualDisplayCallback");
        self.pending_deliveries.push(PendingDelivery {
            target: BinderId(callback),
            interface: "android.hardware.display.IVirtualDisplayCallback".to_string(),
            code,
            method: method.to_string(),
            data,
        });
    }

    fn take_pending_deliveries(&mut self) -> Vec<PendingDelivery> {
        std::mem::take(&mut self.pending_deliveries)
    }

    fn display_info(&self, id: i32) -> Option<&DisplayInfo> {
        if id == 0 {
            Some(&self.default_display)
        } else {
            self.virtual_displays.get(&id)
        }
    }

    fn display_ids(&self) -> Vec<i32> {
        std::iter::once(0)
            .chain(self.virtual_displays.keys().copied())
            .collect()
    }
}

const SURFACE_PARCEL_MAGIC_BQUE: u32 = 0x6271_7565;

fn parse_surface(value: Option<&Value>) -> Option<(String, Option<u64>)> {
    let Some(Value::TypedObject(Parcelable::Ordered { values, .. })) = value else {
        return None;
    };
    let name = values.first().and_then(Value::as_str).unwrap_or_default().to_string();
    let magic = values.get(2).and_then(Value::as_int).unwrap_or(0) as u32;
    let igbp = if magic == SURFACE_PARCEL_MAGIC_BQUE {
        values.get(3).and_then(Value::as_binder).map(|binder| binder.0)
    } else {
        None
    };
    Some((name, igbp))
}

/// `IDisplayManager` handler.
pub struct DisplayService {
    state: Arc<Mutex<DisplayState>>,
    projection: Option<Arc<crate::projection::ProjectionState>>,
    unsupported_notes: Vec<UnsupportedNote>,
    permissions: Option<Arc<Mutex<crate::permissions::PermissionStore>>>,
}

impl DisplayService {
    /// Wrap shared display state.
    #[must_use]
    pub fn new(state: Arc<Mutex<DisplayState>>) -> Self {
        Self {
            state,
            projection: None,
            unsupported_notes: Vec::new(),
            permissions: None,
        }
    }

    /// Attach the session permission table for permission checks.
    #[must_use]
    pub fn with_permissions(
        mut self,
        permissions: Arc<Mutex<crate::permissions::PermissionStore>>,
    ) -> Self {
        self.permissions = Some(permissions);
        self
    }

    /// Wrap shared display state with the session's MediaProjection state.
    #[must_use]
    pub fn new_with_projection(
        state: Arc<Mutex<DisplayState>>,
        projection: Arc<crate::projection::ProjectionState>,
    ) -> Self {
        Self {
            state,
            projection: Some(projection),
            unsupported_notes: Vec::new(),
            permissions: None,
        }
    }

    fn enforce_permission(&self, permission: &str, method: &str) -> Result<()> {
        let caller = acos_parcel::calling_uid();
        let allowed = match &self.permissions {
            Some(store) => {
                store
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .check_uid_permission(caller, permission)
                    == crate::permissions::PERMISSION_GRANTED
            }
            None => matches!(caller % 100_000, 0 | 1000 | 2000),
        };
        if allowed {
            Ok(())
        } else {
            Err(ServiceError::android(
                crate::exception::EX_SECURITY,
                format!("{method}: uid {caller} does not have {permission}"),
            ))
        }
    }
}

impl ServiceObject for DisplayService {
    fn call(&mut self, interface: &str, method: &MethodInfo, args: &[Value]) -> Result<CallResult> {
        if interface != "android.hardware.display.IDisplayManager" {
            return Err(ServiceError::UnsupportedAndroidApi {
                interface: interface.to_string(),
                code: method.code,
                method: method.name.clone(),
            });
        }
        let mut state = self.state.lock().unwrap();
        let reply = match method.name.as_str() {
            "getRefreshRateSwitchingType" => vec![Value::Int(state.refresh_rate_switching_type)],
            "setRefreshRateSwitchingType" => {
                self.enforce_permission(
                    "android.permission.MODIFY_REFRESH_RATE_SWITCHING_TYPE",
                    "setRefreshRateSwitchingType",
                )?;
                let value = args.first().and_then(Value::as_int).unwrap_or(-1);
                if !(0..=3).contains(&value) {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Invalid refresh rate switching type {value}"),
                    ));
                }
                state.refresh_rate_switching_type = value;
                Vec::new()
            }
            "setUserPreferredDisplayMode" => {
                self.enforce_permission(
                    "android.permission.MODIFY_USER_PREFERRED_DISPLAY_MODE",
                    "setUserPreferredDisplayMode",
                )?;
                let display_id = args.first().and_then(Value::as_int).unwrap_or(-1);
                if display_id != 0 {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Invalid display id {display_id}"),
                    ));
                }
                let mode = match args.get(1) {
                    Some(Value::TypedObject(Parcelable::Null)) | None => None,
                    Some(Value::TypedObject(p)) => match DisplayMode::from_parcelable(p) {
                        Some(mode) => Some(mode),
                        None => {
                            return Err(ServiceError::android(
                                crate::exception::EX_ILLEGAL_ARGUMENT,
                                "Invalid display mode".to_string(),
                            ))
                        }
                    },
                    _ => {
                        return Err(ServiceError::android(
                            crate::exception::EX_ILLEGAL_ARGUMENT,
                            "Invalid display mode".to_string(),
                        ))
                    }
                };
                match mode {
                    None => {
                        state.user_preferred_mode = None;
                        state.default_display.user_preferred_mode_id = 0;
                    }
                    Some(requested) => {
                        let matched = state
                            .default_display
                            .supported_modes
                            .iter()
                            .find(|mode| {
                                (requested.mode_id != 0 && mode.mode_id == requested.mode_id)
                                    || (mode.width == requested.width
                                        && mode.height == requested.height
                                        && (mode.refresh_rate - requested.refresh_rate).abs()
                                            < 0.01)
                            })
                            .cloned();
                        let Some(matched) = matched else {
                            return Err(ServiceError::android(
                                crate::exception::EX_ILLEGAL_ARGUMENT,
                                "Unsupported display mode".to_string(),
                            ));
                        };
                        state.default_display.user_preferred_mode_id = matched.mode_id;
                        state.user_preferred_mode = Some(matched);
                    }
                }
                Vec::new()
            }
            "getUserPreferredDisplayMode" => {
                let display_id = args.first().and_then(Value::as_int).unwrap_or(-1);
                if display_id != 0 {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Invalid display id {display_id}"),
                    ));
                }
                vec![Value::TypedObject(
                    match &state.user_preferred_mode {
                        Some(mode) => mode.to_parcelable(),
                        None => Parcelable::Null,
                    },
                )]
            }
            "getSystemPreferredDisplayMode" => {
                let display_id = args.first().and_then(Value::as_int).unwrap_or(-1);
                if display_id != 0 {
                    return Err(ServiceError::android(
                        crate::exception::EX_ILLEGAL_ARGUMENT,
                        format!("Invalid display id {display_id}"),
                    ));
                }
                vec![Value::TypedObject(
                    match &state.system_preferred_mode {
                        Some(mode) => mode.to_parcelable(),
                        None => Parcelable::Null,
                    },
                )]
            }
            "setShouldAlwaysRespectAppRequestedMode" => {
                self.enforce_permission(
                    "android.permission.OVERRIDE_DISPLAY_MODE_REQUESTS",
                    "setShouldAlwaysRespectAppRequestedMode",
                )?;
                state.always_respect_app_requested_mode =
                    matches!(args.first(), Some(Value::Bool(true)));
                Vec::new()
            }
            "shouldAlwaysRespectAppRequestedMode" => {
                vec![Value::Bool(state.always_respect_app_requested_mode)]
            }
            "getPreferredWideGamutColorSpaceId" => vec![Value::Int(1)], // ColorSpace SRGB
            // `new WifiDisplayStatus()`: DisplayManagerService's answer without a
            // Wi-Fi display adapter (FEATURE_STATE_UNAVAILABLE).
            "getWifiDisplayStatus" => vec![Value::TypedObject(Parcelable::ordered(
                "android.hardware.display.WifiDisplayStatus",
                [0, 0, 0, 0, 0, 1, 0]
                    .into_iter()
                    .map(Value::Int)
                    .chain((0..3).map(|_| Value::Str(Some(String::new()))))
                    .collect(),
            ))],
            "getOverlaySupport" => vec![Value::TypedObject(Parcelable::ordered(
                "android.hardware.OverlayProperties",
                vec![Value::Bool(false), Value::Bool(false)],
            ))],
            "getDisplayInfo" => {
                let id = args.first().and_then(Value::as_int).unwrap_or(0);
                if id == 0 {
                    cache_display_info(Some(state.default_display.clone()));
                }
                match state.display_info(id) {
                    Some(info) => vec![Value::TypedObject(info.to_parcelable())],
                    None => {
                        if id != 0 {
                            cache_display_info(None);
                        }
                        vec![Value::TypedObject(Parcelable::Null)]
                    }
                }
            }
            "getDisplayIds" => vec![Value::IntArray(Some(state.display_ids()))],
            "createVirtualDisplay" => {
                let Some(Value::TypedObject(Parcelable::Ordered { values: config, .. })) =
                    args.first()
                else {
                    return Ok(CallResult {
                        reply: vec![Value::Int(-1)],
                        deliveries: Vec::new(),
                    });
                };
                let surface = parse_surface(config.get(5));
                let name = config.first().and_then(Value::as_str).unwrap_or_default();
                let width = config.get(1).and_then(Value::as_int).unwrap_or(0);
                let height = config.get(2).and_then(Value::as_int).unwrap_or(0);
                let density = config.get(3).and_then(Value::as_int).unwrap_or(0);
                let flags = config.get(4).and_then(Value::as_int).unwrap_or(0);
                let refresh_rate = config
                    .get(10)
                    .and_then(|v| match v {
                        Value::Float(f) => Some(*f),
                        _ => None,
                    })
                    .unwrap_or(0.0);
                let projection_binder = args.get(2).and_then(Value::as_binder);
                if projection_binder.is_some() {
                    if name.is_empty() || width <= 0 || height <= 0 || density <= 0 {
                        vec![Value::Int(-1)]
                    } else if let (Some(projection), Some(callback)) = (
                        self.projection.as_ref(),
                        args.get(1).and_then(Value::as_binder),
                    ) {
                        let token = projection_binder.expect("checked above");
                        let id = state.next_virtual_display_id;
                        match projection.start_capture(
                            token, callback, id, width, height, surface,
                        ) {
                            Ok(has_sink) => {
                                state.next_virtual_display_id += 1;
                                let info = DisplayInfo::virtual_display(
                                    id,
                                    name.to_string(),
                                    width,
                                    height,
                                    density,
                                    flags,
                                    refresh_rate,
                                );
                                state.virtual_displays.insert(id, info);
                                state.virtual_display_callbacks.insert(callback.0, id);
                                if !has_sink {
                                    self.unsupported_notes.push(UnsupportedNote {
                                        interface: interface.to_string(),
                                        code: method.code,
                                        method: method.name.clone(),
                                        message: "virtual display capture has no frame sink; frames are not delivered to the app Surface".to_string(),
                                    });
                                }
                                vec![Value::Int(id)]
                            }
                            Err(crate::projection::CaptureStartError::Denied) => {
                                vec![Value::Int(-1)]
                            }
                            Err(crate::projection::CaptureStartError::Android(error)) => {
                                return Err(error)
                            }
                        }
                    } else {
                        vec![Value::Int(-1)]
                    }
                } else if surface.is_some()
                    || name.is_empty()
                    || width <= 0
                    || height <= 0
                    || density <= 0
                {
                    vec![Value::Int(-1)]
                } else {
                    let id = state.next_virtual_display_id;
                    state.next_virtual_display_id += 1;
                    let info = DisplayInfo::virtual_display(
                        id,
                        name.to_string(),
                        width,
                        height,
                        density,
                        flags,
                        refresh_rate,
                    );
                    state.virtual_displays.insert(id, info);
                    if let Some(cb) = args.get(1).and_then(Value::as_binder) {
                        state.virtual_display_callbacks.insert(cb.0, id);
                    }
                    vec![Value::Int(id)]
                }
            }
            "resizeVirtualDisplay" => {
                let Some(cb) = args.first().and_then(Value::as_binder) else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "missing virtual display callback".into(),
                    });
                };
                let Some(id) = state.virtual_display_callbacks.get(&cb.0).copied() else {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "unknown virtual display callback".into(),
                    });
                };
                let width = args.get(1).and_then(Value::as_int).unwrap_or(0);
                let height = args.get(2).and_then(Value::as_int).unwrap_or(0);
                let density = args.get(3).and_then(Value::as_int).unwrap_or(0);
                if width <= 0 || height <= 0 || density <= 0 {
                    return Err(ServiceError::BadRequest {
                        interface: interface.to_string(),
                        method: method.name.clone(),
                        detail: "invalid virtual display geometry".into(),
                    });
                }
                if let Some(info) = state.virtual_displays.get_mut(&id) {
                    info.logical_width = width;
                    info.logical_height = height;
                    info.app_width = width;
                    info.app_height = height;
                    info.smallest_nominal_app_width = width;
                    info.smallest_nominal_app_height = height;
                    info.largest_nominal_app_width = width;
                    info.largest_nominal_app_height = height;
                    info.density_dpi = density;
                    info.physical_x_dpi = density as f32;
                    info.physical_y_dpi = density as f32;
                    info.supported_modes = vec![DisplayMode::new(
                        info.mode_id,
                        width,
                        height,
                        info.refresh_rate,
                    )];
                }
                if let Some(projection) = self.projection.as_ref() {
                    projection.resize_capture(id, width, height);
                }
                Vec::new()
            }
            "releaseVirtualDisplay" => {
                if let Some(cb) = args.first().and_then(Value::as_binder) {
                    if let Some(id) = state.virtual_display_callbacks.remove(&cb.0) {
                        state.virtual_displays.remove(&id);
                        if let Some(projection) = self.projection.as_ref() {
                            projection.release_capture(id);
                        }
                        state.queue_virtual_display_callback(cb.0, 3, "onStopped");
                    }
                }
                Vec::new()
            }
            "setVirtualDisplayState" => {
                if let Some(cb) = args.first().and_then(Value::as_binder) {
                    if let Some(id) = state.virtual_display_callbacks.get(&cb.0).copied() {
                        let on = args.get(1).is_some_and(|v| matches!(v, Value::Bool(true)));
                        let new_state = if on { 2 } else { 1 };
                        let old_state = state
                            .virtual_displays
                            .get(&id)
                            .map(|info| info.state)
                            .unwrap_or(0);
                        if let Some(info) = state.virtual_displays.get_mut(&id) {
                            info.state = new_state;
                            info.committed_state = info.state;
                        }
                        if old_state != new_state {
                            if new_state == 1 {
                                state.queue_virtual_display_callback(cb.0, 1, "onPaused");
                            } else {
                                state.queue_virtual_display_callback(cb.0, 2, "onResumed");
                            }
                        }
                        if let Some(projection) = self.projection.as_ref() {
                            projection.set_capture_active(id, on);
                        }
                    }
                }
                Vec::new()
            }
            "setVirtualDisplaySurface" => {
                let surface = parse_surface(args.get(1));
                if let Some(projection) = self.projection.as_ref() {
                    if let Some(cb) = args.first().and_then(Value::as_binder) {
                        if let Some(id) = state.virtual_display_callbacks.get(&cb.0).copied() {
                            if projection.update_capture_surface(id, surface) {
                                self.unsupported_notes.push(UnsupportedNote {
                                    interface: interface.to_string(),
                                    code: method.code,
                                    method: method.name.clone(),
                                    message: "virtual display capture has no frame sink; frames are not delivered to the app Surface".to_string(),
                                });
                            }
                            Vec::new()
                        } else {
                            return Err(ServiceError::UnsupportedAndroidApi {
                                interface: interface.to_string(),
                                code: method.code,
                                method: method.name.clone(),
                            });
                        }
                    } else {
                        Vec::new()
                    }
                } else {
                    match args.get(1) {
                        Some(Value::TypedObject(Parcelable::Null)) => Vec::new(),
                        _ => {
                            return Err(ServiceError::UnsupportedAndroidApi {
                                interface: interface.to_string(),
                                code: method.code,
                                method: method.name.clone(),
                            })
                        }
                    }
                }
            }
            "getStableDisplaySize" => vec![Value::Parcelable(Parcelable::ordered(
                "android.graphics.Point",
                vec![Value::Int(1080), Value::Int(2400)],
            ))],
            "registerCallbackWithEventMask" => {
                if let Some(id) = args.first().and_then(Value::as_binder) {
                    state.callbacks.push(id.0);
                }
                Vec::new()
            }
            "registerCallback" => {
                if let Some(id) = args.first().and_then(Value::as_binder) {
                    state.callbacks.push(id.0);
                }
                Vec::new()
            }
            // Only display 0 exists; an unknown display id must not report
            // every uid as present (HONESTY_AUDIT #22).
            "isUidPresentOnDisplay" => {
                let display = args.get(1).and_then(Value::as_int).unwrap_or(-1);
                vec![Value::Bool(display == 0)]
            }
            _ => {
                return Err(ServiceError::UnsupportedAndroidApi {
                    interface: interface.to_string(),
                    code: method.code,
                    method: method.name.clone(),
                })
            }
        };
        let _ = parcelable::has_codec("android.view.DisplayInfo");
        let mut deliveries = state.take_pending_deliveries();
        if let Some(projection) = self.projection.as_ref() {
            deliveries.extend(projection.take_pending_deliveries());
        }
        Ok(CallResult { reply, deliveries })
    }

    fn drain_events(&mut self) -> Vec<acos_protocol::Event> {
        Vec::new()
    }

    fn drain_unsupported(&mut self) -> Vec<UnsupportedNote> {
        std::mem::take(&mut self.unsupported_notes)
    }

    fn drain_retained(&mut self) -> Vec<BinderId> {
        self.projection
            .as_ref()
            .map(|projection| projection.drain_retained())
            .unwrap_or_default()
    }

    fn drain_released(&mut self) -> Vec<BinderId> {
        self.projection
            .as_ref()
            .map(|projection| projection.drain_released())
            .unwrap_or_default()
    }

    fn release_all_refs(&mut self) -> Vec<BinderId> {
        self.projection
            .as_ref()
            .map(|projection| projection.release_all_refs())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod display_override_parse_tests {
    use super::DisplayOverride;

    #[test]
    fn parse_accepts_plain_and_density_specs() {
        let plain = DisplayOverride::parse("1125x2436").unwrap();
        assert_eq!(
            plain,
            DisplayOverride {
                width: 1125,
                height: 2436,
                density_dpi: 420,
                status_bar_top: 128,
                nav_bar_bottom: 63,
            }
        );
        let density = DisplayOverride::parse("1125x2436@420").unwrap();
        assert_eq!(density, plain);
        let full = DisplayOverride::parse_result("1125x2436@420/100/20").unwrap();
        assert_eq!(
            full,
            DisplayOverride {
                width: 1125,
                height: 2436,
                density_dpi: 420,
                status_bar_top: 100,
                nav_bar_bottom: 20,
            }
        );
        let partial = DisplayOverride::parse_result("1125x2436@420/100").unwrap();
        assert_eq!(
            partial,
            DisplayOverride {
                width: 1125,
                height: 2436,
                density_dpi: 420,
                status_bar_top: 100,
                nav_bar_bottom: 63,
            }
        );
        assert_eq!(DisplayOverride::parse(&full.spec()), Some(full));
        assert_eq!(plain.spec(), "1125x2436@420/128/63");
    }

    #[test]
    fn parse_rejects_invalid_specs() {
        for bad in [
            "",
            "1125",
            "1125x",
            "x2436",
            "0x2436",
            "1125x0",
            "9000x100",
            "1125x9000",
            "1125x2436@",
            "1125x2436@abc",
            "1125x2436@420/",
            "1125x2436@420/1/2/3",
            "1125x2436@71",
            "1125x2436@1001",
            "1125x2436@420/-1",
            "1125x2436@420/2000/1000",
            "1125x2436@420@400",
            "abcxdef",
        ] {
            assert!(
                DisplayOverride::parse(bad).is_none(),
                "{bad:?} must not parse"
            );
            assert!(
                DisplayOverride::parse_result(bad).is_err(),
                "{bad:?} must produce an error"
            );
        }
    }
}
