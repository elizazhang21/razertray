//! Draws crisp HiDPI tray icons: anti-aliased digits or a modern rounded battery.

use crate::config::ViewMode;
use crate::model::BatteryState;
use anyhow::{Context, Result};
use tray_icon::Icon;

/// At or below this level the icon is red.
const CRITICAL_PERCENT: u8 = 15;
/// At or below this level the icon is amber.
const LOW_PERCENT: u8 = 35;

/// RGBA color tuple used across the tray icon and flyout card.
pub(super) type Rgba = [u8; 4];

pub(super) const CHARGING_COLOR: Rgba = [56, 189, 248, 255]; // #38BDF8 sky blue
pub(super) const CRITICAL_COLOR: Rgba = [248, 113, 113, 255]; // #F87171 coral red
pub(super) const LOW_COLOR: Rgba = [251, 191, 36, 255]; // #FBBF24 warm amber
pub(super) const OK_COLOR: Rgba = [74, 222, 128, 255]; // #4ADE80 emerald green
pub(super) const MUTED_COLOR: Rgba = [156, 163, 175, 255]; // #9CA3AF cool gray

/// Status color shared by the tray icon, digits, and flyout battery bar.
pub(super) const fn level_color(device: &BatteryState) -> Rgba {
    if device.charging {
        return CHARGING_COLOR;
    }
    match device.percent.get() {
        p if p <= CRITICAL_PERCENT => CRITICAL_COLOR,
        p if p <= LOW_PERCENT => LOW_COLOR,
        _ => OK_COLOR,
    }
}

#[cfg(target_os = "windows")]
fn render_rgba(view: ViewMode, device: Option<&BatteryState>) -> Result<(Vec<u8>, u32)> {
    use super::gdiplus::{OffscreenRgba, argb};
    use windows_sys::Win32::Graphics::GdiPlus::RectF;

    const ICON_SIZE: u32 = 64;

    let offscreen = OffscreenRgba::render(ICON_SIZE, |gfx| match (view, device) {
        (ViewMode::Text, Some(dev)) => {
            let [r, g, b, a] = level_color(dev);
            let pct = dev.percent.get();
            let text = pct.to_string();
            let font_size = if pct >= 100 { 33.0 } else { 45.0 };
            let y_shift = if dev.charging { -3.0 } else { 0.0 };
            let shadow = argb(0, 0, 0, 175);
            let fg = argb(r, g, b, a);

            // Wide symmetric rect centered at x = 32 without ellipsis trimming
            // so 3-digit "100" never truncates to "10...".
            let shadow_rect = RectF {
                X: -14.5,
                Y: y_shift + 1.5,
                Width: 96.0,
                Height: 64.0,
            };
            let main_rect = RectF {
                X: -16.0,
                Y: y_shift,
                Width: 96.0,
                Height: 64.0,
            };
            gfx.draw_badge_text(&text, "Segoe UI", font_size, true, shadow_rect, shadow);
            gfx.draw_badge_text(&text, "Segoe UI", font_size, true, main_rect, fg);

            // Subtle charging indicator pill along the bottom edge.
            if dev.charging {
                gfx.fill_round_rect(18.0, 56.0, 28.0, 5.0, 2.5, argb(56, 189, 248, 255));
            }
        }
        (ViewMode::Text, None) => {
            let [r, g, b, a] = MUTED_COLOR;
            let rect = RectF {
                X: -16.0,
                Y: 0.0,
                Width: 96.0,
                Height: 64.0,
            };
            gfx.draw_badge_text("--", "Segoe UI", 36.0, true, rect, argb(r, g, b, a));
        }
        (ViewMode::Icon, Some(dev)) => {
            let [r, g, b, a] = level_color(dev);
            let border = argb(228, 228, 231, 240);
            let track = argb(24, 24, 28, 170);
            let fill = argb(r, g, b, a);

            // Rounded battery body + right-side terminal cap.
            gfx.fill_round_rect(5.0, 15.0, 48.0, 34.0, 8.0, track);
            gfx.stroke_round_rect(5.0, 15.0, 48.0, 34.0, 8.0, 4.0, border);
            gfx.fill_round_rect(55.0, 24.0, 5.5, 16.0, 2.5, border);

            // Smooth proportional fill inside the body.
            let max_fill_w = 38.0_f32;
            let fill_w = (f32::from(dev.percent.get()) / 100.0 * max_fill_w).max(5.0);
            gfx.fill_round_rect(10.0, 20.0, fill_w, 24.0, 4.0, fill);

            if dev.charging {
                gfx.draw_lightning_icon(29.0, 32.0, 1.85, argb(255, 255, 255, 255));
            }
        }
        (ViewMode::Icon, None) => {
            let [r, g, b, a] = MUTED_COLOR;
            let muted = argb(r, g, b, a);
            gfx.stroke_round_rect(5.0, 15.0, 48.0, 34.0, 8.0, 4.0, muted);
            gfx.fill_round_rect(55.0, 24.0, 5.5, 16.0, 2.5, muted);
            gfx.draw_line(22.0, 25.0, 36.0, 39.0, 3.5, muted);
            gfx.draw_line(36.0, 25.0, 22.0, 39.0, 3.5, muted);
        }
    })?;

    Ok(offscreen.into_parts())
}

/// Renders the tray icon for `device`, or a subtle disconnected icon when none is online.
#[cfg(target_os = "windows")]
pub(super) fn render(view: ViewMode, device: Option<&BatteryState>) -> Result<Icon> {
    let (rgba, size) = render_rgba(view, device)?;
    Icon::from_rgba(rgba, size, size).context("failed building tray icon")
}

/// Non-Windows placeholder so unit tests and cross-compilation keep working.
#[cfg(not(target_os = "windows"))]
pub(super) fn render(_view: ViewMode, device: Option<&BatteryState>) -> Result<Icon> {
    let color = device.map_or(MUTED_COLOR, level_color);
    let mut pixels = vec![0u8; 16 * 16 * 4];
    for px in pixels.chunks_exact_mut(4) {
        px.copy_from_slice(&color);
    }
    Icon::from_rgba(pixels, 16, 16).context("failed building tray icon")
}

#[cfg(test)]
mod tests {
    use super::{CHARGING_COLOR, CRITICAL_COLOR, LOW_COLOR, OK_COLOR, level_color};
    use crate::model::{BatteryState, DeviceKey, DeviceKind, Percent};

    fn device(percent: u8, charging: bool) -> BatteryState {
        BatteryState {
            key: DeviceKey::new(1, None),
            name: "Mouse".to_owned(),
            pid: 1,
            kind: DeviceKind::Mouse,
            percent: Percent::try_from(percent).expect("valid percent"),
            charging,
        }
    }

    #[test]
    fn colors_follow_documented_thresholds() {
        assert_eq!(level_color(&device(15, false)), CRITICAL_COLOR);
        assert_eq!(level_color(&device(16, false)), LOW_COLOR);
        assert_eq!(level_color(&device(35, false)), LOW_COLOR);
        assert_eq!(level_color(&device(36, false)), OK_COLOR);
        assert_eq!(level_color(&device(5, true)), CHARGING_COLOR);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn hundred_percent_renders_full_third_digit_without_ellipsis() {
        use super::render_rgba;
        use crate::config::ViewMode;

        let (rgba, size) =
            render_rgba(ViewMode::Text, Some(&device(100, false))).expect("render 100% badge");
        let edge = usize::try_from(size).expect("small icon");
        let mut min_x = edge;
        let mut max_x = 0usize;
        let mut upper_right_pixels = 0usize;

        for y in 0..edge {
            for x in 0..edge {
                let idx = (y * edge + x) * 4;
                // Count foreground green pixels (high G channel, solid alpha).
                if rgba[idx + 1] > 180 && rgba[idx + 3] > 180 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    if x >= 44 && (18..34).contains(&y) {
                        upper_right_pixels += 1;
                    }
                }
            }
        }

        assert!((1..=14).contains(&min_x), "left edge unexpected: {min_x}");
        assert!((48..=62).contains(&max_x), "right edge unexpected: {max_x}");
        assert!(
            upper_right_pixels > 10,
            "third digit '0' missing in upper-right quadrant (ellipsis?): {upper_right_pixels}"
        );
    }
}
