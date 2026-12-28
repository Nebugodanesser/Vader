use vader_ui::{Canvas, IsoEntry, Picker, PickerAction};
use vader_ui_core::{Color, Key, Point, Size, Theme, UiEvent};
use vader_ui_text::TextEngine;

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

fn sample_entries() -> Vec<IsoEntry> {
    const NAMES: [(&str, u64); 12] = [
        ("CentOS-Stream-10-latest-x86_64-dvd1.iso", 10_988_158_976),
        ("CentOS-Stream-9-latest-x86_64-dvd1.iso", 15_996_157_952),
        ("debian-12.0.0-amd64-netinst.iso", 773_849_088),
        ("debian-13.8.0-amd64-netinst.iso", 794_820_608),
        ("elementaryos-8.1-stable-amd64.20260219.iso", 3_335_405_568),
        (
            "en_windows_8.1_with_update_x64_dvd_6051480.iso",
            4_320_526_336,
        ),
        ("Fedora-Workstation-Live-45-1.4.x86_64.iso", 2_925_092_864),
        ("ubuntu-22.04.5-desktop-amd64.iso", 4_762_707_968),
        ("ubuntu-24.04.4-desktop-amd64.iso", 6_655_619_072),
        ("ubuntu-26.04.1-desktop-amd64.iso", 6_482_409_472),
        ("Win10_22H2_Russian_x64v1.iso", 5_835_063_296),
        ("Windows11_Client_x64_ru-ru_26300_9457.iso", 8_748_939_264),
    ];
    NAMES
        .iter()
        .map(|(name, size)| IsoEntry::new(*name, *size))
        .collect()
}

fn fixture() -> (Picker, TextEngine, Theme, Size) {
    let picker = Picker::new(sample_entries());
    let text = TextEngine::new(JETBRAINS_MONO).expect("JetBrains Mono font");
    (picker, text, Theme::vader(), Size::new(1920, 1080))
}

fn key(
    picker: &mut Picker,
    text: &mut TextEngine,
    theme: &Theme,
    size: Size,
    k: Key,
) -> PickerAction {
    picker.handle_event(UiEvent::Key(k), 0, size, theme, text)
}

#[test]
fn keyboard_navigation_clamps_and_boots() {
    let (mut picker, mut text, theme, size) = fixture();

    assert_eq!(picker.selected_index(), Some(0));
    assert_eq!(
        key(&mut picker, &mut text, &theme, size, Key::Up),
        PickerAction::None
    );
    assert_eq!(picker.selected_index(), Some(0));

    key(&mut picker, &mut text, &theme, size, Key::Down);
    assert_eq!(picker.selected_index(), Some(1));

    key(&mut picker, &mut text, &theme, size, Key::End);
    assert_eq!(picker.selected_index(), Some(11));

    key(&mut picker, &mut text, &theme, size, Key::Down);
    assert_eq!(picker.selected_index(), Some(11));

    key(&mut picker, &mut text, &theme, size, Key::PageUp);
    assert!(picker.selected_index().unwrap() < 11);
    let after_page_up = picker.selected_index().unwrap();

    key(&mut picker, &mut text, &theme, size, Key::Home);
    assert_eq!(picker.selected_index(), Some(0));

    assert_eq!(
        key(&mut picker, &mut text, &theme, size, Key::Enter),
        PickerAction::Boot(0)
    );
    assert_eq!(
        key(&mut picker, &mut text, &theme, size, Key::Escape),
        PickerAction::Reboot
    );
    let _ = after_page_up;
}

#[test]
fn small_screen_scrolls_to_keep_selection_visible() {
    let (mut picker, mut text, theme, _) = fixture();
    let size = Size::new(800, 600);

    for _ in 0..11 {
        key(&mut picker, &mut text, &theme, size, Key::Down);
    }
    assert_eq!(picker.selected_index(), Some(11));

    let layout = picker.layout(size, &theme, &text);
    assert!(picker.entries().len() > layout.rows_visible);
    assert!(layout.scroll_thumb.is_some());
    assert_eq!(
        picker.hit_row(&layout, layout.row_rect(layout.rows_visible - 1).center()),
        Some(11)
    );

    // First click selects, second click within the double-click window boots.
    let target = layout.row_rect(layout.rows_visible - 1).center();
    let press = UiEvent::PointerButton {
        button: vader_ui_core::PointerButton::Left,
        pressed: true,
        x: target.x,
        y: target.y,
    };
    assert_eq!(
        picker.handle_event(press, 1_000, size, &theme, &mut text),
        PickerAction::None
    );
    let again = UiEvent::PointerButton {
        button: vader_ui_core::PointerButton::Left,
        pressed: true,
        x: target.x,
        y: target.y,
    };
    assert_eq!(
        picker.handle_event(again, 1_200, size, &theme, &mut text),
        PickerAction::Boot(11)
    );
}

#[test]
fn mouse_selects_rows_and_boot_button_releases_to_boot() {
    let (mut picker, mut text, theme, size) = fixture();
    let layout = picker.layout(size, &theme, &text);
    let row = layout.row_rect(3).center();

    // Hover then press selects row 3.
    let _ = picker.handle_event(
        UiEvent::PointerMove { x: row.x, y: row.y },
        0,
        size,
        &theme,
        &mut text,
    );
    let press = |x, y| UiEvent::PointerButton {
        button: vader_ui_core::PointerButton::Left,
        pressed: true,
        x,
        y,
    };
    let release = |x, y| UiEvent::PointerButton {
        button: vader_ui_core::PointerButton::Left,
        pressed: false,
        x,
        y,
    };
    assert_eq!(
        picker.handle_event(press(row.x, row.y), 100, size, &theme, &mut text),
        PickerAction::None
    );
    assert_eq!(picker.selected_index(), Some(3));
    let _ = picker.handle_event(release(row.x, row.y), 150, size, &theme, &mut text);
    assert_eq!(picker.selected_index(), Some(3));

    // Pressing the Boot button arms it; releasing outside cancels.
    let b = layout.boot_button.center();
    assert_eq!(
        picker.handle_event(press(b.x, b.y), 200, size, &theme, &mut text),
        PickerAction::None
    );
    assert_eq!(
        picker.handle_event(release(5, 5), 250, size, &theme, &mut text),
        PickerAction::None
    );

    // Release inside boots the selected entry.
    assert_eq!(
        picker.handle_event(press(b.x, b.y), 300, size, &theme, &mut text),
        PickerAction::None
    );
    assert_eq!(
        picker.handle_event(release(b.x, b.y), 350, size, &theme, &mut text),
        PickerAction::Boot(3)
    );
}

#[test]
fn scrollbar_click_pages_list() {
    let (mut picker, mut text, theme, _) = fixture();
    let size = Size::new(800, 600);
    let layout = picker.layout(size, &theme, &text);
    let thumb = layout.scroll_thumb.expect("scrollable list");
    let p = Point::new(
        layout.scroll_track.center().x,
        layout.scroll_track.bottom() - 2,
    );
    assert!(p.y > thumb.bottom());

    let press = UiEvent::PointerButton {
        button: vader_ui_core::PointerButton::Left,
        pressed: true,
        x: p.x,
        y: p.y,
    };
    let _ = picker.handle_event(press, 0, size, &theme, &mut text);
    assert_eq!(picker.selected_index(), Some(layout.rows_visible));

    // After scrolling, the Boot button still boots the selected row.
    let layout = picker.layout(size, &theme, &text);
    let b = layout.boot_button.center();
    let _ = picker.handle_event(
        UiEvent::PointerButton {
            button: vader_ui_core::PointerButton::Left,
            pressed: true,
            x: b.x,
            y: b.y,
        },
        10,
        size,
        &theme,
        &mut text,
    );
    let action = picker.handle_event(
        UiEvent::PointerButton {
            button: vader_ui_core::PointerButton::Left,
            pressed: false,
            x: b.x,
            y: b.y,
        },
        20,
        size,
        &theme,
        &mut text,
    );
    assert_eq!(action, PickerAction::Boot(layout.rows_visible));
}

#[test]
fn empty_picker_ignores_boot_but_escapes() {
    let mut picker = Picker::new(Vec::new());
    let mut text = TextEngine::new(JETBRAINS_MONO).unwrap();
    let theme = Theme::vader();
    let size = Size::new(1920, 1080);
    assert_eq!(
        key(&mut picker, &mut text, &theme, size, Key::Down),
        PickerAction::None
    );
    assert_eq!(
        key(&mut picker, &mut text, &theme, size, Key::Enter),
        PickerAction::None
    );
    assert_eq!(
        key(&mut picker, &mut text, &theme, size, Key::Escape),
        PickerAction::Reboot
    );

    // Rendering an empty state must not panic and keeps the backdrop black.
    let mut canvas = Canvas::new(size);
    picker.render(&mut canvas, size, &theme, &mut text);
    assert_eq!(canvas.pixel(0, 0), Color::BLACK);
    let layout = picker.layout(size, &theme, &text);
    let border_w = layout.metrics.scaled(1.4).max(1);
    assert_eq!(
        canvas.pixel(
            (layout.panel.x + border_w / 2) as u32,
            layout.panel.center().y as u32
        ),
        theme.panel_border
    );
    assert_eq!(
        canvas.pixel((layout.content.x + 1) as u32, (layout.content.y + 1) as u32),
        theme.panel
    );
}

#[test]
fn renders_all_supported_resolutions() {
    let (picker, mut text, theme, _) = fixture();
    for (w, h) in [
        (640, 480),
        (800, 600),
        (1280, 720),
        (1920, 1080),
        (3840, 2160),
    ] {
        let size = Size::new(w, h);
        let mut canvas = Canvas::new(size);
        picker.render(&mut canvas, size, &theme, &mut text);
        let layout = picker.layout(size, &theme, &text);
        assert!(layout.panel.x >= 0 && layout.panel.y >= 0);
        assert!(layout.panel.right() <= w as i32);
        assert!(layout.panel.bottom() <= h as i32);
        assert!(layout.boot_button.right() <= layout.panel.right());
        // Rows span the full content width and the one-line title never
        // collides with the image counter.
        assert_eq!(layout.row_width, layout.list.width);
        assert_eq!(layout.row_rect(0).right(), layout.content.right());
        assert_eq!(layout.title_px, layout.metrics.small_px);
        let title_w = text.width("Vader · ISO boot manager", layout.title_px);
        let count_w = text.width("12 ISO images", layout.metrics.small_px);
        assert!(title_w + count_w <= layout.content.width);
        // The panel corners are rounded away: the outer corner pixel is backdrop.
        assert_eq!(
            canvas.pixel(layout.panel.x as u32, layout.panel.y as u32),
            Color::BLACK
        );
    }
}
