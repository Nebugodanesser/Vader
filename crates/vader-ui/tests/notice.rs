use vader_ui::{render_notice, Canvas, Notice};
use vader_ui_core::{Color, Size, Theme};
use vader_ui_text::TextEngine;

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

#[test]
fn notice_renders_on_black_with_accent() {
    let size = Size::new(1920, 1080);
    let theme = Theme::vader();
    let mut text = TextEngine::new(JETBRAINS_MONO).unwrap();
    let mut canvas = Canvas::new(size);
    render_notice(
        &mut canvas,
        size,
        &theme,
        &mut text,
        &Notice {
            title: "Boot requested",
            body: "ubuntu-24.04.4-desktop-amd64.iso",
            detail: "The pure-Rust boot engine is connected in the boot milestone.",
            hint: "Enter  Back",
        },
    );
    assert_eq!(canvas.pixel(0, 0), Color::BLACK);
    assert_eq!(canvas.pixel(1919, 1079), Color::BLACK);
    // Somewhere across the screen there must be accent-colored text.
    let accent_pixels = canvas
        .pixels()
        .iter()
        .filter(|c| c.r == 0 && c.g > 150 && c.b > 200)
        .count();
    assert!(accent_pixels > 100, "accent pixels: {accent_pixels}");
}

#[test]
fn notice_handles_tiny_screens_and_long_text() {
    for (w, h) in [(640, 480), (800, 600), (3840, 2160)] {
        let size = Size::new(w, h);
        let theme = Theme::vader();
        let mut text = TextEngine::new(JETBRAINS_MONO).unwrap();
        let mut canvas = Canvas::new(size);
        let long = "x".repeat(500);
        render_notice(
            &mut canvas,
            size,
            &theme,
            &mut text,
            &Notice {
                title: "A very long title that needs truncation",
                body: &long,
                detail: &long,
                hint: "Esc",
            },
        );
        assert_eq!(canvas.pixel(0, 0), Color::BLACK);
    }
}
