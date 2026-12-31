//! A small bitmap mouse pointer drawn in software.

use vader_ui_core::geometry::Rect;
use vader_ui_core::{Color, Point};

use crate::canvas::Canvas;

/// Classic arrow pointer, hotspot at the top-left corner.
///
/// `#` is the cursor fill, `.` is the contrasting outline and spaces are
/// transparent. The stem descends diagonally to the right so the shape reads
/// as an arrow rather than a triangle.
const ARROW: &[&str] = &[
    "...         ",
    ".#..        ",
    ".##..       ",
    ".###..      ",
    ".####..     ",
    ".#####..    ",
    ".######..   ",
    ".#######..  ",
    ".########.. ",
    ".#########..",
    ".##########.",
    ".#####......",
    ".######.    ",
    ".##.###.    ",
    ".#...##..   ",
    "... .###.   ",
    "    ..##..  ",
    "     .###.  ",
    "     ..#..  ",
    "      ...   ",
];

/// Draw the pointer with its top-left at `hotspot`.
///
/// `scale` is the integer pixel scale (2 at 1080p, 3 on 4K screens).
pub fn draw_cursor(canvas: &mut Canvas, hotspot: Point, scale: i32, fill: Color, outline: Color) {
    let s = scale.max(1);
    for (row, line) in ARROW.iter().enumerate() {
        for (col, cell) in line.bytes().enumerate() {
            let color = match cell {
                b'#' => fill,
                b'.' => outline,
                _ => continue,
            };
            let rect = Rect::new(hotspot.x + col as i32 * s, hotspot.y + row as i32 * s, s, s);
            canvas.fill_rect(rect, color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vader_ui_core::Size;

    #[test]
    fn cursor_bitmap_rows_are_uniform() {
        let width = ARROW[0].len();
        assert!(ARROW.iter().all(|row| row.len() == width));
    }

    #[test]
    fn cursor_draws_fill_outline_and_transparent_notch() {
        let mut canvas = Canvas::new(Size::new(64, 64));
        let background = Color::hex(0xFFFFFF);
        canvas.fill(background);
        let fill = Color::hex(0x000000);
        let outline = Color::hex(0xFF0000);
        draw_cursor(&mut canvas, Point::new(10, 10), 1, fill, outline);
        // Top-left tip cell is outline, inner pixels of the arrow are fill.
        assert_eq!(canvas.pixel(10, 10), outline);
        assert_eq!(canvas.pixel(11, 10), outline);
        assert_eq!(canvas.pixel(15, 20), fill);
        // The notch between the arrow head and the diagonal stem stays clear.
        assert_eq!(canvas.pixel(13, 25), background);
    }

    #[test]
    fn cursor_scales_with_screen() {
        let mut canvas = Canvas::new(Size::new(96, 96));
        let background = Color::hex(0xFFFFFF);
        canvas.fill(background);
        let fill = Color::hex(0xFFFFFF);
        let outline = Color::hex(0x000000);
        draw_cursor(&mut canvas, Point::new(20, 20), 2, fill, outline);
        assert_eq!(canvas.pixel(20, 20), outline);
        assert_eq!(canvas.pixel(21, 21), outline);
        // Fill cell at bitmap (1, 1) becomes a 2x2 block at (22, 22).
        for y in 22..24 {
            for x in 22..24 {
                assert_eq!(canvas.pixel(x, y), fill);
            }
        }
        assert_eq!(canvas.pixel(24, 22), outline);
    }
}
