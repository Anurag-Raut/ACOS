use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use raydo_wm::display::STATUS_BAR_TOP;

/// Window flags the status bar strip reads from the top application window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowChrome {
    /// `WindowRecord.requested_visible_types`.
    pub requested_visible_types: i32,
    /// `LayoutParams.systemUiVisibility` (legacy fullscreen and light status flag).
    pub system_ui_visibility: i32,
    /// `LayoutParams.insetsAppearance` (`APPEARANCE_LIGHT_STATUS_BARS = 8`).
    pub insets_appearance: i32,
    /// True for an application window that belongs to the session app.
    pub is_app: bool,
}

impl WindowChrome {
    /// The status bar strip is hidden by `SYSTEM_UI_FLAG_FULLSCREEN` or by a
    /// cleared `WindowInsets.Type.statusBars()` requested-visible bit.
    #[must_use]
    pub const fn visible(self) -> bool {
        self.system_ui_visibility & 0x4 == 0 && self.requested_visible_types & 1 != 0
    }

    /// Light status bar icons come from the modern appearance flag or the
    /// legacy `SYSTEM_UI_FLAG_LIGHT_STATUS_BAR` bit.
    #[must_use]
    pub const fn light_icons(self) -> bool {
        self.insets_appearance & 8 != 0 || self.system_ui_visibility & 0x2000 != 0
    }
}

/// Session scripted state the optional status bar strip renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusStripState {
    /// The strip opt-in switch.
    pub enabled: bool,
    /// `system.time` offset from the Host clock in milliseconds.
    pub offset_ms: i64,
    /// `persist.sys.timezone` value, or `None` for UTC.
    pub timezone: Option<String>,
    /// Posted notification count.
    pub notifications: usize,
    /// Battery percentage (`0..=100`).
    pub battery_level: i32,
    /// Battery charging state.
    pub battery_charging: bool,
    /// Wi-Fi radio enabled.
    pub wifi_enabled: bool,
    /// Wi-Fi associated.
    pub wifi_connected: bool,
}

impl Default for StatusStripState {
    fn default() -> Self {
        Self {
            enabled: false,
            offset_ms: 0,
            timezone: None,
            notifications: 0,
            battery_level: 100,
            battery_charging: false,
            wifi_enabled: false,
            wifi_connected: false,
        }
    }
}

impl StatusStripState {
    /// The control-op snapshot for this state and the top application window.
    #[must_use]
    pub fn snapshot(&self, now_ms: i64, chrome: Option<WindowChrome>) -> Value {
        let light_icons = self.enabled && chrome.is_some_and(WindowChrome::light_icons);
        json!({
            "enabled": self.enabled,
            "visible": self.enabled && chrome.is_some_and(WindowChrome::visible),
            "light_icons": light_icons,
            "icon_color": if light_icons { "#000000" } else { "#FFFFFF" },
            "clock": clock_text(self.timezone.as_deref(), now_ms, self.offset_ms),
            "timezone": self.timezone.as_deref().unwrap_or("UTC"),
            "offset_ms": self.offset_ms,
            "notifications": self.notifications,
            "battery_level": self.battery_level,
            "battery_charging": self.battery_charging,
            "wifi_enabled": self.wifi_enabled,
            "wifi_connected": self.wifi_connected,
        })
    }
}

/// Host wall clock in Unix epoch milliseconds.
#[must_use]
pub fn host_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// The session local time as `HH:MM`.
#[must_use]
pub fn clock_text(timezone: Option<&str>, now_ms: i64, offset_ms: i64) -> String {
    let utc_secs = now_ms.saturating_add(offset_ms).div_euclid(1000);
    let local_secs = utc_secs.saturating_add(zone_offset_seconds(timezone, utc_secs));
    let minutes = local_secs.div_euclid(60).rem_euclid(1440);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn safe_timezone_path(tz: &str) -> Option<std::path::PathBuf> {
    if tz.is_empty() || tz.len() > 64 {
        return None;
    }
    if !tz
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'+'))
    {
        return None;
    }
    if tz.split('/').any(|part| part.is_empty() || part == "." || part == "..") {
        return None;
    }
    let path = std::path::Path::new("/usr/share/zoneinfo").join(tz);
    path.is_file().then_some(path)
}

/// UTC offset in seconds for `utc_secs` in an IANA zone; UTC when unreadable.
#[must_use]
pub fn zone_offset_seconds(timezone: Option<&str>, utc_secs: i64) -> i64 {
    let Some(tz) = timezone else {
        return 0;
    };
    if matches!(tz, "UTC" | "Etc/UTC" | "GMT" | "Z") {
        return 0;
    }
    let Some(path) = safe_timezone_path(tz) else {
        return 0;
    };
    let Ok(data) = std::fs::read(path) else {
        return 0;
    };
    tzif_offset(&data, utc_secs).unwrap_or(0)
}

fn read_u32_be(data: &[u8], at: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_i32_be(data: &[u8], at: usize) -> Option<i32> {
    let bytes: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
    Some(i32::from_be_bytes(bytes))
}

fn read_i64_be(data: &[u8], at: usize) -> Option<i64> {
    let bytes: [u8; 8] = data.get(at..at + 8)?.try_into().ok()?;
    Some(i64::from_be_bytes(bytes))
}

fn header_counts(data: &[u8], at: usize) -> Option<[usize; 6]> {
    if data.get(at..at + 4)? != b"TZif" {
        return None;
    }
    let mut counts = [0usize; 6];
    for (index, count) in counts.iter_mut().enumerate() {
        *count = usize::try_from(read_u32_be(data, at + 20 + index * 4)?).ok()?;
    }
    Some(counts)
}

fn tzif_block_len(counts: [usize; 6], time_size: usize) -> Option<usize> {
    let [isutcnt, isstdcnt, leapcnt, timecnt, typecnt, charcnt] = counts;
    Some(
        timecnt
            .checked_mul(time_size)?
            .checked_add(timecnt)?
            .checked_add(typecnt.checked_mul(6)?)?
            .checked_add(charcnt)?
            .checked_add(leapcnt.checked_mul(time_size + 4)?)?
            .checked_add(isstdcnt)?
            .checked_add(isutcnt)?,
    )
}

fn tzif_offset(data: &[u8], utc_secs: i64) -> Option<i64> {
    let version = *data.get(4)?;
    let mut counts = header_counts(data, 0)?;
    let mut header_at = 0usize;
    let mut time_size = 4usize;
    if matches!(version, b'2' | b'3' | b'4') {
        let first_len = 44usize.checked_add(tzif_block_len(counts, 4)?)?;
        counts = header_counts(data, first_len)?;
        header_at = first_len;
        time_size = 8;
    }
    let [_, _, _, timecnt, typecnt, _] = counts;
    if typecnt == 0 {
        return None;
    }
    let times_at = header_at + 44;
    let indices_at = times_at.checked_add(timecnt.checked_mul(time_size)?)?;
    let ttinfo_at = indices_at.checked_add(timecnt)?;
    let mut transitions = Vec::with_capacity(timecnt);
    for index in 0..timecnt {
        let value = if time_size == 8 {
            read_i64_be(data, times_at + index * 8)?
        } else {
            i64::from(read_i32_be(data, times_at + index * 4)?)
        };
        transitions.push(value);
    }
    let mut ttinfos = Vec::with_capacity(typecnt);
    for index in 0..typecnt {
        let offset = read_i32_be(data, ttinfo_at + index * 6)?;
        let is_dst = *data.get(ttinfo_at + index * 6 + 4)?;
        ttinfos.push((i64::from(offset), is_dst != 0));
    }
    let transition_index = match transitions.binary_search(&utc_secs) {
        Ok(index) => index,
        Err(0) => {
            return Some(
                ttinfos
                    .iter()
                    .find(|(_, dst)| !*dst)
                    .copied()
                    .unwrap_or(ttinfos[0])
                    .0,
            );
        }
        Err(index) => index - 1,
    };
    let type_index = *data.get(indices_at + transition_index)? as usize;
    ttinfos.get(type_index).map(|(offset, _)| *offset)
}

const GLYPH_0: [&str; 7] = [
    "01110", "10001", "10011", "10101", "11001", "10001", "01110",
];
const GLYPH_1: [&str; 7] = [
    "00100", "01100", "00100", "00100", "00100", "00100", "01110",
];
const GLYPH_2: [&str; 7] = [
    "01110", "10001", "00001", "00010", "00100", "01000", "11111",
];
const GLYPH_3: [&str; 7] = [
    "11110", "00001", "00001", "01110", "00001", "00001", "11110",
];
const GLYPH_4: [&str; 7] = [
    "00010", "00110", "01010", "10010", "11111", "00010", "00010",
];
const GLYPH_5: [&str; 7] = [
    "11111", "10000", "10000", "11110", "00001", "00001", "11110",
];
const GLYPH_6: [&str; 7] = [
    "01110", "10000", "10000", "11110", "10001", "10001", "01110",
];
const GLYPH_7: [&str; 7] = [
    "11111", "00001", "00010", "00100", "01000", "01000", "01000",
];
const GLYPH_8: [&str; 7] = [
    "01110", "10001", "10001", "01110", "10001", "10001", "01110",
];
const GLYPH_9: [&str; 7] = [
    "01110", "10001", "10001", "01111", "00001", "00001", "01110",
];
const GLYPH_COLON: [&str; 7] = [
    "00000", "00100", "00100", "00000", "00100", "00100", "00000",
];
const BELL: [&str; 9] = [
    "....#....",
    "...###...",
    "..#####..",
    "..#####..",
    ".#######.",
    "#########",
    ".........",
    "....#....",
    ".........",
];

fn font_glyph(c: char) -> Option<&'static [&'static str; 7]> {
    Some(match c {
        '0' => &GLYPH_0,
        '1' => &GLYPH_1,
        '2' => &GLYPH_2,
        '3' => &GLYPH_3,
        '4' => &GLYPH_4,
        '5' => &GLYPH_5,
        '6' => &GLYPH_6,
        '7' => &GLYPH_7,
        '8' => &GLYPH_8,
        '9' => &GLYPH_9,
        ':' => &GLYPH_COLON,
        _ => return None,
    })
}

struct StripCanvas<'a> {
    rgba: &'a mut [u8],
    row_bytes: usize,
    width: u32,
    height: u32,
    origin_x: i64,
    origin_y: i64,
    display_width: i32,
    color: [u8; 3],
}

impl StripCanvas<'_> {
    fn put(&mut self, x: i64, y: i64) {
        if x < 0
            || y < 0
            || x >= i64::from(self.display_width)
            || y >= i64::from(STATUS_BAR_TOP)
        {
            return;
        }
        let px = x - self.origin_x;
        let py = y - self.origin_y;
        if px < 0 || py < 0 || px >= i64::from(self.width) || py >= i64::from(self.height) {
            return;
        }
        let index = py as usize * self.row_bytes + px as usize * 4;
        if index + 3 < self.rgba.len() {
            self.rgba[index] = self.color[0];
            self.rgba[index + 1] = self.color[1];
            self.rgba[index + 2] = self.color[2];
        }
    }

    fn rect(&mut self, x: i64, y: i64, w: i64, h: i64) {
        for row in y..y + h {
            for col in x..x + w {
                self.put(col, row);
            }
        }
    }

    fn bitmap(&mut self, x: i64, y: i64, rows: &[&str], scale: i64) {
        for (row, line) in rows.iter().enumerate() {
            for (col, byte) in line.bytes().enumerate() {
                if byte == b'1' || byte == b'#' {
                    self.rect(
                        x + col as i64 * scale,
                        y + row as i64 * scale,
                        scale,
                        scale,
                    );
                }
            }
        }
    }

    fn text(&mut self, mut x: i64, y: i64, text: &str, scale: i64) {
        let advance = 6 * scale;
        for c in text.chars() {
            if let Some(rows) = font_glyph(c) {
                self.bitmap(x, y, rows, scale);
            }
            x += advance;
        }
    }
}

/// Draw the strip glyphs over the composed pixels without filling background.
#[allow(clippy::too_many_arguments)]
pub fn draw_status_strip(
    rgba: &mut [u8],
    row_bytes: usize,
    width: u32,
    height: u32,
    origin_x: i64,
    origin_y: i64,
    display_width: i32,
    state: &StatusStripState,
    chrome: WindowChrome,
    now_ms: i64,
) {
    if !state.enabled || !chrome.visible() || display_width <= 0 {
        return;
    }
    let channel = if chrome.light_icons() { 0 } else { 255 };
    let mut canvas = StripCanvas {
        rgba,
        row_bytes,
        width,
        height,
        origin_x,
        origin_y,
        display_width,
        color: [channel, channel, channel],
    };
    canvas.text(
        28,
        50,
        &clock_text(state.timezone.as_deref(), now_ms, state.offset_ms),
        4,
    );
    for index in 0..state.notifications.min(6) {
        canvas.bitmap(180 + index as i64 * 28, 55, &BELL, 2);
    }
    let battery_x = i64::from(display_width) - 104;
    let battery_y = 44;
    let battery_w = 64;
    let battery_h = 40;
    canvas.rect(battery_x, battery_y, battery_w, 3);
    canvas.rect(battery_x, battery_y + battery_h - 3, battery_w, 3);
    canvas.rect(battery_x, battery_y, 3, battery_h);
    canvas.rect(battery_x + battery_w - 3, battery_y, 3, battery_h);
    canvas.rect(battery_x + battery_w, battery_y + 12, 6, 16);
    let level = state.battery_level.clamp(0, 100);
    let fill_w = (battery_w - 8) * i64::from(level) / 100;
    if fill_w > 0 {
        canvas.rect(battery_x + 4, battery_y + 4, fill_w, battery_h - 8);
    }
    if state.battery_charging {
        let cx = battery_x - 20;
        let cy = battery_y + battery_h / 2;
        canvas.rect(cx - 12, cy - 3, 24, 6);
        canvas.rect(cx - 3, cy - 12, 6, 24);
    }
    let wifi_x = i64::from(display_width) - 210;
    let wifi_y = 86;
    if state.wifi_enabled && state.wifi_connected {
        for radius in [18.0_f64, 34.0, 50.0] {
            for dy in -54..=0_i64 {
                let limit = (-dy) + 3;
                for dx in -limit..=limit {
                    let dist = ((dx * dx + dy * dy) as f64).sqrt();
                    if (dist - radius).abs() <= 2.5 && dx.abs() <= -dy + 1 {
                        canvas.put(wifi_x + dx, wifi_y + dy);
                    }
                }
            }
        }
    }
    if state.wifi_enabled {
        for dy in -5..=5_i64 {
            for dx in -5..=5_i64 {
                if dx * dx + dy * dy <= 25 {
                    canvas.put(wifi_x + dx, wifi_y + dy);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tzif_reads_standard_and_dst_offsets() {
        assert_eq!(zone_offset_seconds(Some("UTC"), 1_700_000_000), 0);
        assert_eq!(zone_offset_seconds(Some("America/New_York"), 1_700_000_000), -18_000);
        assert_eq!(zone_offset_seconds(Some("America/New_York"), 1_690_000_000), -14_400);
        assert_eq!(zone_offset_seconds(Some("../etc/passwd"), 1_700_000_000), 0);
    }

    #[test]
    fn clock_text_applies_session_offset_and_zone() {
        let now = 1_700_000_000_000;
        assert_eq!(clock_text(None, now, 0), "22:13");
        assert_eq!(clock_text(Some("Asia/Tokyo"), now, 0), "07:13");
        assert_eq!(clock_text(Some("UTC"), now, 3_600_000), "23:13");
    }

    #[test]
    fn chrome_visibility_and_light_flags_follow_appearance() {
        let base = WindowChrome {
            requested_visible_types: 1,
            system_ui_visibility: 0,
            insets_appearance: 0,
            is_app: true,
        };
        assert!(base.visible());
        assert!(!base.light_icons());
        assert!(!WindowChrome {
            requested_visible_types: 0,
            ..base
        }
        .visible());
        assert!(!WindowChrome {
            system_ui_visibility: 4,
            ..base
        }
        .visible());
        assert!(WindowChrome {
            insets_appearance: 8,
            ..base
        }
        .light_icons());
        assert!(WindowChrome {
            system_ui_visibility: 0x2000,
            ..base
        }
        .light_icons());
    }

    #[test]
    fn strip_only_paints_glyph_pixels() {
        let mut pixels = vec![(25u8, 28u8, 30u8, 255u8); 1080 * 128]
            .into_iter()
            .flat_map(|p| [p.0, p.1, p.2, p.3])
            .collect::<Vec<u8>>();
        let before = pixels.clone();
        let state = StatusStripState {
            enabled: true,
            timezone: Some("UTC".into()),
            notifications: 2,
            battery_level: 80,
            battery_charging: true,
            wifi_enabled: true,
            wifi_connected: true,
            ..StatusStripState::default()
        };
        let chrome = WindowChrome {
            requested_visible_types: 1,
            system_ui_visibility: 0,
            insets_appearance: 0,
            is_app: true,
        };
        draw_status_strip(
            &mut pixels,
            1080 * 4,
            1080,
            128,
            0,
            0,
            1080,
            &state,
            chrome,
            1_700_000_000_000,
        );
        assert!(pixels.chunks_exact(4).any(|p| p[..3] == [255, 255, 255]));
        assert!(pixels
            .chunks_exact(4)
            .any(|p| p[..3] == [25, 28, 30]));
        let mut hidden = before.clone();
        draw_status_strip(
            &mut hidden,
            1080 * 4,
            1080,
            128,
            0,
            0,
            1080,
            &state,
            WindowChrome {
                requested_visible_types: 0,
                ..chrome
            },
            1_700_000_000_000,
        );
        assert_eq!(hidden, before);
    }

    #[test]
    fn keyboard_overlay_uses_the_plain_four_colour_palette() {
        for (width, height) in [(1080, 883), (2272, 686), (1080, 126)] {
            let pixels = render_keyboard_overlay(width, height);
            assert_eq!(pixels.len(), width as usize * height as usize * 4);
            let mut colours = std::collections::BTreeSet::new();
            for rgba in pixels.chunks_exact(4) {
                colours.insert([rgba[0], rgba[1], rgba[2], rgba[3]]);
            }
            assert_eq!(
                colours.into_iter().collect::<Vec<_>>(),
                vec![
                    [33, 36, 43, 255],
                    [52, 56, 66, 255],
                    [66, 71, 83, 255],
                    [92, 98, 112, 255],
                ],
                "{width}x{height}"
            );
            assert_eq!(&pixels[0..4], &[92, 98, 112, 255]);
        }
        assert!(render_keyboard_overlay(0, 10).is_empty());
    }
}

/// Render the plain keyboard overlay for the visible IME rectangle.
pub fn render_keyboard_overlay(width: u32, height: u32) -> Vec<u8> {
    let mut buf = vec![0u8; width as usize * height as usize * 4];
    if width == 0 || height == 0 {
        return buf;
    }
    let mut put = |x: i32, y: i32, rgba: [u8; 4]| {
        if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
            return;
        }
        let at = (y as usize * width as usize + x as usize) * 4;
        buf[at..at + 4].copy_from_slice(&rgba);
    };
    for y in 0..height as i32 {
        for x in 0..width as i32 {
            put(x, y, [33, 36, 43, 255]);
        }
    }
    for x in 0..width as i32 {
        for y in 0..3 {
            put(x, y, [92, 98, 112, 255]);
        }
    }
    let margin = ((width as i32) / 36).clamp(8, 28);
    let gap = (margin / 2).max(4);
    let top = margin + 8;
    let bottom = (height as i32) - margin;
    let rows = 4;
    let row_gap = gap;
    let row_h = ((bottom - top) - row_gap * (rows - 1)) / rows;
    if row_h <= 0 {
        return buf;
    }
    let counts = [10usize, 9, 9, 3];
    for (row, count) in counts.iter().enumerate() {
        let y0 = top + row as i32 * (row_h + row_gap);
        let y1 = y0 + row_h;
        let side = if row == 3 { margin * 4 } else { margin };
        let usable = (width as i32) - side * 2;
        let key_w = if *count > 1 {
            (usable - gap * (*count as i32 - 1)) / *count as i32
        } else {
            usable
        };
        for key in 0..*count {
            let x0 = side + key as i32 * (key_w + gap);
            let x1 = if key + 1 == *count && row != 3 {
                (width as i32) - side
            } else {
                x0 + key_w
            };
            let color = if row == 3 && count == &3 {
                [52, 56, 66, 255]
            } else {
                [66, 71, 83, 255]
            };
            for y in y0..y1 {
                for x in x0..x1 {
                    put(x, y, color);
                }
            }
        }
    }
    buf
}
