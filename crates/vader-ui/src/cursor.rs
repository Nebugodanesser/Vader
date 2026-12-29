//! A small bitmap mouse pointer drawn in software.

use vader_ui_core::geometry::Rect;
use vader_ui_core::{Color, Point};

use crate::canvas::Canvas;

/// Classic arrow pointer, `(dx, dy)` from the hotspot.
const ARROW: &[(i32, i32)] = &[
    (0, 0),
    (1, 0),
    (0, 1),
    (2, 0),
    (1, 1),
    (0, 2),
    (3, 0),
    (2, 1),
    (1, 2),
    (0, 3),
    (4, 0),
    (3, 1),
    (2, 2),
    (1, 3),
    (0, 4),
    (5, 0),
    (4, 1),
    (3, 2),
    (2, 3),
    (1, 4),
    (0, 5),
    (6, 0),
    (5, 1),
    (4, 2),
    (3, 3),
    (2, 4),
    (1, 5),
    (0, 6),
    (7, 0),
    (6, 1),
    (5, 2),
    (4, 3),
    (3, 4),
    (2, 5),
    (1, 6),
    (0, 7),
    (8, 0),
    (7, 1),
    (6, 2),
    (5, 3),
    (4, 4),
    (3, 5),
    (2, 6),
    (1, 7),
    (0, 8),
    (9, 0),
    (8, 1),
    (7, 2),
    (6, 3),
    (5, 4),
    (4, 5),
    (3, 6),
    (2, 7),
    (1, 8),
    (0, 9),
    (10, 0),
    (9, 1),
    (8, 2),
    (7, 3),
    (6, 4),
    (5, 5),
    (4, 6),
    (3, 7),
    (2, 8),
    (1, 9),
    (0, 10),
    // Tail / base of the arrow.
    (0, 11),
    (1, 11),
    (2, 11),
    (3, 11),
    (4, 11),
    (0, 12),
    (1, 12),
    (2, 12),
    (3, 12),
    (0, 13),
    (1, 13),
    (2, 13),
    (3, 13),
    (0, 14),
    (1, 14),
    (2, 14),
    (0, 15),
    (1, 15),
    (0, 16),
    (1, 16),
];

/// Draw the pointer with the top-left of the arrow at `hotspot`.
///
/// `scale` is the integer pixel scale (1 at 1080p, 2 on 4K screens).
pub fn draw_cursor(canvas: &mut Canvas, hotspot: Point, scale: i32, fill: Color, outline: Color) {
    let s = scale.max(1);
    let thickness = if s >= 2 { 2 } else { 1 };
    let outline_rects: [(i32, i32); 9] = [
        (-1, -1),
        (0, -1),
        (1, -1),
        (-1, 0),
        (1, 0),
        (-1, 1),
        (0, 1),
        (1, 1),
        (0, 0),
    ];

    // Outline first, then the bright fill so adjacent cells merge cleanly.
    for &(dx, dy) in ARROW {
        for &(ox, oy) in &outline_rects {
            let rect = Rect::new(
                hotspot.x + dx * s + ox * thickness,
                hotspot.y + dy * s + oy * thickness,
                s,
                s,
            );
            canvas.fill_rect(rect, outline);
        }
    }
    for &(dx, dy) in ARROW {
        let rect = Rect::new(hotspot.x + dx * s, hotspot.y + dy * s, s, s);
        canvas.fill_rect(rect, fill);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vader_ui_core::Size;

    #[test]
    fn cursor_draws_fill_and_outline() {
        let mut canvas = Canvas::new(Size::new(64, 64));
        let fill = Color::hex(0x00D5FF);
        let outline = Color::hex(0x000000);
        draw_cursor(&mut canvas, Point::new(10, 10), 1, fill, outline);
        assert_eq!(canvas.pixel(10, 10), fill);
        assert_eq!(canvas.pixel(9, 9), outline);
        assert_eq!(canvas.pixel(11, 10), fill);
        assert_eq!(canvas.pixel(12, 10), fill);
    }

    #[test]
    fn cursor_scales_with_screen() {
        let mut canvas = Canvas::new(Size::new(96, 96));
        let fill = Color::hex(0xFFFFFF);
        draw_cursor(&mut canvas, Point::new(20, 20), 2, fill, Color::BLACK);
        for y in 20..22 {
            for x in 20..22 {
                assert_eq!(canvas.pixel(x, y), fill);
            }
        }
        assert_eq!(canvas.pixel(22, 20), fill);
        assert_eq!(canvas.pixel(20, 22), fill);
    }
}
