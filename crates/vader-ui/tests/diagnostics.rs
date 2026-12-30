use vader_ui::{Canvas, DiagnosticsAction, DiagnosticsView};
use vader_ui_core::{Key, Size, Theme, UiEvent};
use vader_ui_text::TextEngine;

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");
const SIZE: Size = Size::new(1024, 768);

fn view() -> DiagnosticsView {
    let summary = (0..8)
        .map(|i| {
            format!("Summary line {i}: a value that is long enough to truncate on small screens")
        })
        .collect();
    let log = (0..40)
        .map(|i| format!("[2026-12-30 12:00:{i:02}] boot: log line number {i} with extra detail"))
        .collect();
    DiagnosticsView::new(summary, log)
}

fn open_fixture() -> (DiagnosticsView, TextEngine, Theme) {
    (
        view(),
        TextEngine::new(JETBRAINS_MONO).unwrap(),
        Theme::vader(),
    )
}

#[test]
fn diagnostics_scrolls_and_clamps() {
    let (mut view, text, theme) = open_fixture();
    assert_eq!(view.row_count(), 8 + 1 + 40);

    let action = view.handle_event(UiEvent::Key(Key::End), SIZE, &theme, &text);
    assert_eq!(action, DiagnosticsAction::None);
    assert!(view.scroll() > 0);
    let end = view.scroll();

    view.handle_event(UiEvent::Key(Key::Down), SIZE, &theme, &text);
    assert_eq!(view.scroll(), end);

    view.handle_event(UiEvent::Key(Key::PageUp), SIZE, &theme, &text);
    assert!(view.scroll() < end);

    view.handle_event(UiEvent::Key(Key::Home), SIZE, &theme, &text);
    assert_eq!(view.scroll(), 0);
    view.handle_event(UiEvent::Key(Key::Up), SIZE, &theme, &text);
    assert_eq!(view.scroll(), 0);

    assert_eq!(
        view.handle_event(UiEvent::Key(Key::Enter), SIZE, &theme, &text),
        DiagnosticsAction::Close
    );
    assert_eq!(
        view.handle_event(UiEvent::Key(Key::Escape), SIZE, &theme, &text),
        DiagnosticsAction::Close
    );
    assert_eq!(
        view.handle_event(UiEvent::Key(Key::Character('d')), SIZE, &theme, &text),
        DiagnosticsAction::Close
    );
}

#[test]
fn diagnostics_renders_at_supported_sizes() {
    let (mut view, mut text, theme) = open_fixture();
    for (w, h) in [(640, 480), (1024, 768), (1920, 1080), (3840, 2160)] {
        let size = Size::new(w, h);
        let mut canvas = Canvas::new(size);
        view.render(&mut canvas, size, &theme, &mut text);
        assert_eq!(canvas.pixel(0, 0), vader_ui_core::Color::BLACK);
        view.handle_event(UiEvent::Key(Key::End), size, &theme, &text);
        view.render(&mut canvas, size, &theme, &mut text);
    }
}
