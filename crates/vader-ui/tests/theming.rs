use vader_ui::{Canvas, IsoEntry, Picker};
use vader_ui_core::{parse_theme_config, Color, Key, Size, Theme, UiEvent};
use vader_ui_text::TextEngine;

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

const MONOCHROME: &str = r#"
[theme]
background = #FFFFFF
panel = #FFFFFF
panel_border = #000000
text = #000000
text_muted = #444444
text_dim = #666666
accent = #000000
accent_bright = #000000
accent_pressed = #333333
selection_bg = #000000
selection_text = #FFFFFF
selection_badge_bg = #FFFFFF
selection_badge_text = #000000
hover_bg = #E6E6E6
divider = #00000033
on_accent = #FFFFFF
badge_border = #00000066
badge_text = #000000
scroll_track = #00000022
scroll_thumb = #000000
font_scale = 1.0
"#;

fn entries() -> Vec<IsoEntry> {
    vec![
        IsoEntry::new("ubuntu-24.04.4-desktop-amd64.iso", 6_655_619_072),
        IsoEntry::new("Win10_22H2_Russian_x64v1.iso", 5_835_063_296),
        IsoEntry::new("Fedora-Workstation-Live-45-1.4.x86_64.iso", 2_925_092_864),
    ]
}

#[test]
fn monochrome_theme_has_black_selection_and_white_text() {
    let size = Size::new(1024, 768);
    let parsed = parse_theme_config(MONOCHROME, Theme::vader());
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    let theme = parsed.theme;
    assert_eq!(theme.selection_text, Color::WHITE);
    assert_eq!(theme.selection_secondary, Color::WHITE);
    assert_eq!(theme.selection_badge_bg, Color::WHITE);
    assert_eq!(theme.selection_badge_text, Color::BLACK);

    let mut text = TextEngine::new(JETBRAINS_MONO).unwrap();
    let picker = Picker::new(entries());
    let layout = picker.layout(size, &theme, &text);
    let mut canvas = Canvas::new(size);
    picker.render(&mut canvas, size, &theme, &mut text);

    // White backdrop and panel.
    assert_eq!(canvas.pixel(0, 0), Color::WHITE);
    assert_eq!(
        canvas.pixel(
            (layout.panel.x + layout.panel.width / 2) as u32,
            (layout.panel.y + 2) as u32
        ),
        Color::WHITE
    );

    // The selected row has an opaque black fill and white text.
    let row = layout.row_rect(0);
    let mut black = 0usize;
    let mut white = 0usize;
    for y in row.y..row.bottom() {
        for x in row.x..row.right() {
            match canvas.pixel(x as u32, y as u32) {
                Color::BLACK => black += 1,
                Color::WHITE => white += 1,
                _ => {}
            }
        }
    }
    assert!(black > 1000, "black pixels in selected row: {black}");
    assert!(white > 200, "white pixels in selected row: {white}");

    // The Boot button is black with white label text.
    let button = layout.boot_button;
    assert_eq!(
        canvas.pixel((button.x + 4) as u32, button.center().y as u32),
        Color::BLACK
    );
    let white_button = (button.y..button.bottom())
        .flat_map(|y| (button.x..button.right()).map(move |x| (x, y)))
        .filter(|&(x, y)| canvas.pixel(x as u32, y as u32) == Color::WHITE)
        .count();
    assert!(
        white_button > 50,
        "white button text pixels: {white_button}"
    );
}

#[test]
fn selected_row_badge_uses_dedicated_theme_colors() {
    let size = Size::new(1024, 768);
    let parsed = parse_theme_config(MONOCHROME, Theme::vader());
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    let theme = parsed.theme;
    let mut text = TextEngine::new(JETBRAINS_MONO).unwrap();
    let picker = Picker::new(entries());
    let row = picker.layout(size, &theme, &text).row_rect(0);

    let count_white = |canvas: &Canvas| {
        (row.y..row.bottom())
            .flat_map(|y| (row.x..row.right()).map(move |x| (x, y)))
            .filter(|&(x, y)| canvas.pixel(x as u32, y as u32) == Color::WHITE)
            .count()
    };

    let mut canvas = Canvas::new(size);
    picker.render(&mut canvas, size, &theme, &mut text);
    let white_with_white_badge = count_white(&canvas);

    let mut legacy = theme;
    legacy.selection_badge_bg = Color::BLACK;
    legacy.selection_badge_text = Color::WHITE;
    let mut legacy_canvas = Canvas::new(size);
    picker.render(&mut legacy_canvas, size, &legacy, &mut text);
    let white_with_black_badge = count_white(&legacy_canvas);

    assert!(
        white_with_white_badge > white_with_black_badge + 200,
        "white badge pixels: {white_with_white_badge}, black badge pixels: {white_with_black_badge}"
    );
}

#[test]
fn configured_font_scale_changes_picker_metrics_and_renders() {
    let size = Size::new(1024, 768);
    let mut text = TextEngine::new(JETBRAINS_MONO).unwrap();
    let base = Theme::vader();
    let mut picker = Picker::new(entries());
    let default_layout = picker.layout(size, &base, &text);

    let parsed = parse_theme_config("font_scale = 1.4\n", base);
    assert!(parsed.warnings.is_empty());
    let theme = parsed.theme;
    let scaled_layout = picker.layout(size, &theme, &text);
    assert!(scaled_layout.metrics.body_px > default_layout.metrics.body_px);
    assert!(scaled_layout.metrics.small_px > default_layout.metrics.small_px);
    assert_eq!(scaled_layout.metrics.margin, default_layout.metrics.margin);

    let mut canvas = Canvas::new(size);
    picker.render(&mut canvas, size, &theme, &mut text);
    picker.handle_event(UiEvent::Key(Key::Down), 0, size, &theme, &mut text);
    picker.render(&mut canvas, size, &theme, &mut text);
}
