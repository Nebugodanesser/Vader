//! The Vader visual theme: black backdrop, white type and cyan accents.

use crate::color::Color;
use crate::geometry::Size;

/// Colors used by the Vader UI.
#[derive(Copy, Clone, Debug)]
pub struct Theme {
    /// Full-screen backdrop.
    pub background: Color,
    /// Filled file-picker panel.
    pub panel: Color,
    /// Rounded outline around the panel.
    pub panel_border: Color,
    /// Primary text.
    pub text: Color,
    /// Secondary text (sizes, hints, secondary labels).
    pub text_muted: Color,
    /// Low-emphasis text (indices, separators).
    pub text_dim: Color,
    /// Links, hover, selection and active controls.
    pub accent: Color,
    /// Brighter accent for hovered controls.
    pub accent_bright: Color,
    /// Pressed/darker accent.
    pub accent_pressed: Color,
    /// Fill of a selected row.
    pub selection_bg: Color,
    /// Primary text (file name and index) on a selected row.
    pub selection_text: Color,
    /// Secondary text (file size) on a selected row.
    pub selection_secondary: Color,
    /// Flavor badge fill on a selected row.
    pub selection_badge_bg: Color,
    /// Flavor badge text on a selected row.
    pub selection_badge_text: Color,
    /// Fill of a hovered row.
    pub hover_bg: Color,
    /// Subtle divider lines.
    pub divider: Color,
    /// Text drawn on top of an accent-filled button.
    pub on_accent: Color,
    /// Outline for neutral badges.
    pub badge_border: Color,
    /// Text of neutral badges.
    pub badge_text: Color,
    /// Scrollbar track.
    pub scroll_track: Color,
    /// Scrollbar thumb.
    pub scroll_thumb: Color,
    /// Multiplier applied to all font sizes (default `1.0`).
    pub font_scale: f32,
}

impl Theme {
    /// The default Vader theme.
    pub const fn vader() -> Self {
        Self {
            background: Color::hex(0x000000),
            panel: Color::hex(0x070B0F),
            panel_border: Color::hex(0x1A2A36),
            text: Color::hex(0xFFFFFF),
            text_muted: Color::rgba(255, 255, 255, 178),
            text_dim: Color::rgba(255, 255, 255, 96),
            accent: Color::hex(0x00D5FF),
            accent_bright: Color::hex(0x6BE7FF),
            accent_pressed: Color::hex(0x00A6C8),
            selection_bg: Color::rgba(0, 213, 255, 30),
            selection_text: Color::hex(0x00D5FF),
            selection_secondary: Color::hex(0xFFFFFF),
            selection_badge_bg: Color::hex(0x6BE7FF),
            selection_badge_text: Color::hex(0x031015),
            hover_bg: Color::rgba(0, 213, 255, 16),
            divider: Color::rgba(255, 255, 255, 22),
            on_accent: Color::hex(0x031015),
            badge_border: Color::rgba(255, 255, 255, 54),
            badge_text: Color::rgba(255, 255, 255, 170),
            scroll_track: Color::rgba(255, 255, 255, 20),
            scroll_thumb: Color::hex(0x00D5FF),
            font_scale: 1.0,
        }
    }
}

/// Resolution-dependent sizes derived from the screen height.
///
/// At 1920x1080 the body font is 22 px, secondary text 18 px and the title
/// 56 px. Smaller screens clamp to 18 px minimum for readability, larger
/// screens scale up smoothly.
#[derive(Copy, Clone, Debug)]
pub struct UiMetrics {
    pub scale: f32,
    /// Primary list font, at least 18 px.
    pub body_px: u32,
    /// Secondary and badge font, at least 18 px.
    pub small_px: u32,
    /// Application title font.
    pub title_px: u32,
    /// Distance from screen edges to the centered panel.
    pub margin: i32,
    /// Padding inside the panel.
    pub pad: i32,
    /// Panel corner radius.
    pub radius: i32,
    /// List row corner radius.
    pub row_radius: i32,
}

fn round_i32(value: f32) -> i32 {
    if value >= 0.0 {
        (value + 0.5) as i32
    } else {
        (value - 0.5) as i32
    }
}

fn clamp_f32(value: f32, lo: f32, hi: f32) -> f32 {
    if value < lo {
        lo
    } else if value > hi {
        hi
    } else {
        value
    }
}

impl UiMetrics {
    pub fn for_screen(size: Size) -> Self {
        Self::for_screen_scaled(size, 1.0)
    }

    /// Metrics using the font scale configured on `theme`.
    pub fn for_theme(size: Size, theme: &Theme) -> Self {
        Self::for_screen_scaled(size, theme.font_scale)
    }

    /// Metrics for `size` with all typography multiplied by `font_scale`.
    ///
    /// Layout margins, padding and corner radii still follow the screen size;
    /// only font sizes are scaled. A scale of `1.0` produces the default
    /// metrics.
    pub fn for_screen_scaled(size: Size, font_scale: f32) -> Self {
        let scale = clamp_f32(size.height as f32 / 1080.0, 0.66, 2.5);
        let font = clamp_f32(font_scale, 0.5, 2.0);
        let base_body = round_i32(22.0 * scale).max(18) as f32;
        let base_small = round_i32(clamp_f32(18.0 * scale, 18.0, 40.0)) as f32;
        let base_title = round_i32(clamp_f32(56.0 * scale, 36.0, 130.0)) as f32;
        let body_px = round_i32(base_body * font).max(12) as u32;
        let small_px = round_i32(base_small * font).max(11) as u32;
        let title_px = round_i32(base_title * font).max(24) as u32;
        let margin = round_i32(clamp_f32(42.0 * scale, 20.0, 120.0));
        let pad = round_i32(clamp_f32(34.0 * scale, 18.0, 96.0));
        let radius = round_i32(clamp_f32(26.0 * scale, 14.0, 64.0));
        let row_radius = round_i32(clamp_f32(12.0 * scale, 8.0, 32.0));
        Self {
            scale,
            body_px,
            small_px,
            title_px,
            margin,
            pad,
            radius,
            row_radius,
        }
    }

    pub fn scaled(&self, value: f32) -> i32 {
        round_i32(value * self.scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrics_respect_minimum_font_size() {
        for (w, h) in [
            (640, 480),
            (800, 600),
            (1366, 768),
            (1920, 1080),
            (3840, 2160),
        ] {
            let m = UiMetrics::for_screen(Size::new(w, h));
            assert!(m.body_px >= 18, "{w}x{h}: body {}", m.body_px);
            assert!(m.small_px >= 18, "{w}x{h}: small {}", m.small_px);
            assert!(m.title_px >= 36, "{w}x{h}: title {}", m.title_px);
            assert!(m.margin * 2 < h as i32);
        }
    }

    #[test]
    fn metrics_scale_at_1080p() {
        let m = UiMetrics::for_screen(Size::new(1920, 1080));
        assert_eq!(m.body_px, 22);
        assert_eq!(m.small_px, 18);
        assert_eq!(m.title_px, 56);
        assert_eq!(m.margin, 42);
    }

    #[test]
    fn theme_font_scale_changes_typography_only() {
        let size = Size::new(1920, 1080);
        let base = UiMetrics::for_screen(size);
        let mut theme = Theme::vader();
        theme.font_scale = 1.5;
        let larger = UiMetrics::for_theme(size, &theme);
        assert_eq!(larger.body_px, 33);
        assert_eq!(larger.small_px, 27);
        assert_eq!(larger.title_px, 84);
        assert_eq!(larger.margin, base.margin);
        assert_eq!(larger.pad, base.pad);

        theme.font_scale = 0.5;
        let smaller = UiMetrics::for_theme(size, &theme);
        assert_eq!(smaller.body_px, 12);
        assert_eq!(smaller.small_px, 11);
        assert_eq!(smaller.title_px, 28);
    }
}
