//! A simple software RGBA canvas with clipped blending primitives.

use alloc::vec;
use alloc::vec::Vec;
use vader_ui_core::{Color, Point, Rect, Size};
use vader_ui_text::TextEngine;

/// A full-screen, 8-bit-per-channel RGBA framebuffer.
///
/// Alpha in the stored pixels is always 255; incoming translucent colors are
/// blended over the existing content (straight alpha, source-over).
pub struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<Color>,
    clip: Rect,
}

impl Canvas {
    /// Allocate a new canvas filled with opaque black.
    pub fn new(size: Size) -> Self {
        let len = (size.width as usize).saturating_mul(size.height as usize);
        Self {
            width: size.width,
            height: size.height,
            pixels: vec![Color::BLACK; len],
            clip: Rect::from_size(size),
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }

    /// Read-only RGBA pixels, row-major from the top-left corner.
    pub fn pixels(&self) -> &[Color] {
        &self.pixels
    }

    /// Pixel at `(x, y)`, or black when out of bounds.
    pub fn pixel(&self, x: u32, y: u32) -> Color {
        if x < self.width && y < self.height {
            self.pixels[y as usize * self.width as usize + x as usize]
        } else {
            Color::BLACK
        }
    }

    /// Fill the whole canvas with an opaque color.
    pub fn fill(&mut self, color: Color) {
        self.pixels.fill(color.with_alpha(255));
    }

    /// Restrict subsequent drawing to the full screen.
    pub fn reset_clip(&mut self) {
        self.clip = Rect::from_size(self.size());
    }

    /// Restrict subsequent drawing to `rect` (intersected with the screen).
    pub fn set_clip(&mut self, rect: Rect) {
        let screen = Rect::from_size(self.size());
        self.clip = rect.intersect(screen).unwrap_or(Rect::new(0, 0, 0, 0));
    }

    /// The current clipping rectangle.
    pub fn clip(&self) -> Rect {
        self.clip
    }

    #[inline]
    fn blend(&mut self, x: i32, y: i32, color: Color, coverage: u8) {
        if coverage == 0 || color.a == 0 {
            return;
        }
        if x < self.clip.x || y < self.clip.y || x >= self.clip.right() || y >= self.clip.bottom() {
            return;
        }
        let a = (color.a as u32 * coverage as u32 + 127) / 255;
        if a == 0 {
            return;
        }
        let idx = y as usize * self.width as usize + x as usize;
        let dst = self.pixels[idx];
        if a >= 255 {
            self.pixels[idx] = Color::rgb(color.r, color.g, color.b);
            return;
        }
        let inv = 255 - a;
        let mix = |top: u8, bottom: u8| -> u8 {
            ((top as u32 * a + bottom as u32 * inv + 127) / 255) as u8
        };
        self.pixels[idx] = Color::rgb(
            mix(color.r, dst.r),
            mix(color.g, dst.g),
            mix(color.b, dst.b),
        );
    }

    /// Fill an axis-aligned rectangle.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        if rect.width <= 0 || rect.height <= 0 || color.a == 0 {
            return;
        }
        let Some(clipped) = rect.intersect(self.clip) else {
            return;
        };
        if color.a == 255 {
            let w = self.width as usize;
            for y in clipped.y..clipped.bottom() {
                let start = y as usize * w + clipped.x as usize;
                self.pixels[start..start + clipped.width as usize].fill(color);
            }
            return;
        }
        for y in clipped.y..clipped.bottom() {
            for x in clipped.x..clipped.right() {
                self.blend(x, y, color, 255);
            }
        }
    }

    /// Blend one corner box of a rounded rectangle using the signed-distance
    /// field of the full rectangle. The interior is handled by plain fills.
    fn blend_rounded_corner(
        &mut self,
        rect: Rect,
        radius: i32,
        corner: Rect,
        clipped: Rect,
        color: Color,
    ) {
        let Some(part) = corner.intersect(clipped) else {
            return;
        };
        let half_w = rect.width as f32 / 2.0;
        let half_h = rect.height as f32 / 2.0;
        let cx = rect.x as f32 + half_w;
        let cy = rect.y as f32 + half_h;
        let bx = half_w - radius as f32;
        let by = half_h - radius as f32;
        let r = radius as f32;

        for y in part.y..part.bottom() {
            let dy = y as f32 + 0.5 - cy;
            let qy = (if dy < 0.0 { -dy } else { dy }) - by;
            for x in part.x..part.right() {
                let dx = x as f32 + 0.5 - cx;
                let qx = (if dx < 0.0 { -dx } else { dx }) - bx;
                let ox = if qx > 0.0 { qx } else { 0.0 };
                let oy = if qy > 0.0 { qy } else { 0.0 };
                let outer = libm::sqrtf(ox * ox + oy * oy);
                let inner = if qx > qy { qx } else { qy };
                let inner = if inner < 0.0 { inner } else { 0.0 };
                let dist = outer + inner - r;
                let coverage = if 0.5 - dist < 0.0 {
                    0.0
                } else if 0.5 - dist > 1.0 {
                    1.0
                } else {
                    0.5 - dist
                };
                if coverage > 0.0 {
                    let a = (coverage * 255.0 + 0.5) as u8;
                    self.blend(x, y, color, a);
                }
            }
        }
    }

    /// Fill a rectangle with anti-aliased rounded corners.
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: i32, color: Color) {
        if rect.width <= 0 || rect.height <= 0 || color.a == 0 {
            return;
        }
        let radius = radius.max(0).min(rect.width / 2).min(rect.height / 2);
        if radius == 0 {
            self.fill_rect(rect, color);
            return;
        }
        let Some(clipped) = rect.intersect(self.clip) else {
            return;
        };

        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.right();
        let y1 = rect.bottom();

        // The interior of a rounded rectangle is flat. Fill it with plain
        // rectangles and evaluate the signed-distance field only in the four
        // small corner boxes; full-screen panels otherwise spend a sqrtf on
        // every pixel of the screen on every repaint.
        let middle_w = rect.width - 2 * radius;
        if middle_w > 0 {
            self.fill_rect(Rect::new(x0 + radius, y0, middle_w, radius), color);
            self.fill_rect(Rect::new(x0 + radius, y1 - radius, middle_w, radius), color);
        }
        let middle_h = rect.height - 2 * radius;
        if middle_h > 0 {
            self.fill_rect(Rect::new(x0, y0 + radius, rect.width, middle_h), color);
        }

        for corner in [
            Rect::new(x0, y0, radius, radius),
            Rect::new(x1 - radius, y0, radius, radius),
            Rect::new(x0, y1 - radius, radius, radius),
            Rect::new(x1 - radius, y1 - radius, radius, radius),
        ] {
            self.blend_rounded_corner(rect, radius, corner, clipped, color);
        }
    }

    /// Fill a rounded rectangle with an opaque body and a border.
    ///
    /// This produces the same result as filling the outer rounded rectangle
    /// with `border` and then the inset rounded rectangle with `fill`, but
    /// avoids painting the area that the opaque body immediately replaces.
    pub fn fill_rounded_rect_with_border(
        &mut self,
        rect: Rect,
        radius: i32,
        border_width: i32,
        border: Color,
        fill: Color,
    ) {
        if rect.width <= 0 || rect.height <= 0 {
            return;
        }
        let radius = radius.max(0).min(rect.width / 2).min(rect.height / 2);
        let border_width = border_width.max(0);
        if border_width == 0 || border_width > radius || fill.a != 255 || radius == 0 {
            self.fill_rounded_rect(rect, radius, border);
            self.fill_rounded_rect(
                rect.inset(border_width),
                (radius - border_width).max(0),
                fill,
            );
            return;
        }
        let Some(clipped) = rect.intersect(self.clip) else {
            return;
        };
        let x0 = rect.x;
        let y0 = rect.y;
        let x1 = rect.right();
        let y1 = rect.bottom();

        // Outer shape only where the inner opaque fill will not cover it:
        // four corner boxes and thin straight edge strips.
        if border.a != 0 {
            let middle_w = rect.width - 2 * radius;
            if middle_w > 0 {
                self.fill_rect(Rect::new(x0 + radius, y0, middle_w, border_width), border);
                self.fill_rect(
                    Rect::new(x0 + radius, y1 - border_width, middle_w, border_width),
                    border,
                );
            }
            let middle_h = rect.height - 2 * radius;
            if middle_h > 0 {
                self.fill_rect(Rect::new(x0, y0 + radius, border_width, middle_h), border);
                self.fill_rect(
                    Rect::new(x1 - border_width, y0 + radius, border_width, middle_h),
                    border,
                );
            }
            for corner in [
                Rect::new(x0, y0, radius, radius),
                Rect::new(x1 - radius, y0, radius, radius),
                Rect::new(x0, y1 - radius, radius, radius),
                Rect::new(x1 - radius, y1 - radius, radius, radius),
            ] {
                self.blend_rounded_corner(rect, radius, corner, clipped, border);
            }
        }
        self.fill_rounded_rect(
            rect.inset(border_width),
            (radius - border_width).max(0),
            fill,
        );
    }

    /// Blend an 8-bit alpha coverage bitmap using `color`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_alpha_bitmap(
        &mut self,
        x: i32,
        y: i32,
        width: usize,
        height: usize,
        bitmap: &[u8],
        color: Color,
    ) {
        for row in 0..height {
            for col in 0..width {
                let cov = bitmap[row * width + col];
                if cov != 0 {
                    self.blend(x + col as i32, y + row as i32, color, cov);
                }
            }
        }
    }

    /// Draw a single line of text with its baseline at `baseline`.
    ///
    /// Returns the advance width in pixels.
    pub fn draw_text(
        &mut self,
        text_engine: &mut TextEngine,
        x: i32,
        baseline: i32,
        text: &str,
        px: u32,
        color: Color,
    ) -> i32 {
        let mut pen = x as f32;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if let Some(p) = prev {
                pen += text_engine.kerning(p, ch, px);
            }
            let glyph = text_engine.glyph(ch, px);
            let gx = libm::roundf(pen) as i32 + glyph.xmin;
            let gy = baseline - glyph.ymin - glyph.height as i32;
            if glyph.width > 0 && glyph.height > 0 {
                self.draw_alpha_bitmap(gx, gy, glyph.width, glyph.height, &glyph.bitmap, color);
            }
            pen += glyph.advance_width;
            prev = Some(ch);
        }
        libm::roundf(pen) as i32 - x
    }

    /// Draw text whose glyph box is vertically centered on `center_y`.
    pub fn draw_text_centered_y(
        &mut self,
        text_engine: &mut TextEngine,
        x: i32,
        center_y: i32,
        text: &str,
        px: u32,
        color: Color,
    ) -> i32 {
        let m = text_engine.measure("Ag", px);
        let baseline = center_y + (m.ascent + m.descent) / 2;
        self.draw_text(text_engine, x, baseline, text, px, color)
    }
}

/// Convert a point to coordinates relative to the canvas, if inside it.
pub fn clamp_point(p: Point, size: Size) -> Point {
    Point::new(
        p.x.clamp(0, size.width.saturating_sub(1) as i32),
        p.y.clamp(0, size.height.saturating_sub(1) as i32),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_corner_is_black() {
        let mut canvas = Canvas::new(Size::new(100, 100));
        canvas.fill(Color::BLACK);
        canvas.fill_rounded_rect(Rect::new(10, 10, 80, 80), 20, Color::WHITE);
        // Corner pixel of the bounding box is outside the rounded shape.
        assert_eq!(canvas.pixel(10, 10), Color::BLACK);
        // Center is filled.
        assert_eq!(canvas.pixel(50, 50), Color::WHITE);
        // Straight edge midpoint is filled.
        assert_eq!(canvas.pixel(50, 10), Color::WHITE);
    }

    #[test]
    fn alpha_blending_mixes_channels() {
        let mut canvas = Canvas::new(Size::new(4, 4));
        canvas.fill(Color::BLACK);
        canvas.fill_rect(Rect::new(0, 0, 4, 4), Color::rgba(255, 255, 255, 128));
        let p = canvas.pixel(1, 1);
        assert!((p.r as i32 - 128).abs() <= 1);
        assert_eq!(p.r, p.g);
    }

    #[test]
    fn rounded_border_matches_two_pass_drawing() {
        for (radius, border_w) in [(20, 1), (20, 4), (8, 8), (12, 2)] {
            let rect = Rect::new(11, 7, 97, 73);
            let border = Color::rgba(0, 213, 255, 155);
            let fill = Color::rgb(7, 11, 15);
            let mut two_pass = Canvas::new(Size::new(120, 90));
            two_pass.fill(Color::rgb(1, 2, 3));
            two_pass.fill_rounded_rect(rect, radius, border);
            two_pass.fill_rounded_rect(rect.inset(border_w), (radius - border_w).max(0), fill);
            let mut combined = Canvas::new(Size::new(120, 90));
            combined.fill(Color::rgb(1, 2, 3));
            combined.fill_rounded_rect_with_border(rect, radius, border_w, border, fill);
            assert_eq!(
                two_pass.pixels(),
                combined.pixels(),
                "r={radius} b={border_w}"
            );
        }
    }

    #[test]
    fn rounded_rect_respects_clip() {
        let mut canvas = Canvas::new(Size::new(40, 40));
        canvas.fill(Color::BLACK);
        canvas.set_clip(Rect::new(10, 10, 10, 10));
        canvas.fill_rounded_rect(Rect::new(0, 0, 40, 40), 12, Color::WHITE);
        assert_eq!(canvas.pixel(9, 9), Color::BLACK);
        assert_eq!(canvas.pixel(10, 10), Color::WHITE);
        assert_eq!(canvas.pixel(19, 19), Color::WHITE);
        assert_eq!(canvas.pixel(20, 20), Color::BLACK);
    }

    #[test]
    fn clipping_restricts_drawing() {
        let mut canvas = Canvas::new(Size::new(20, 20));
        canvas.fill(Color::BLACK);
        canvas.set_clip(Rect::new(5, 5, 10, 10));
        canvas.fill_rect(Rect::new(0, 0, 20, 20), Color::WHITE);
        assert_eq!(canvas.pixel(4, 4), Color::BLACK);
        assert_eq!(canvas.pixel(5, 5), Color::WHITE);
        assert_eq!(canvas.pixel(14, 14), Color::WHITE);
        assert_eq!(canvas.pixel(15, 15), Color::BLACK);
    }
}
