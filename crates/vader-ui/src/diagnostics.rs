//! Scrollable diagnostics and boot-log screen.
//!
//! The application supplies short summary rows (firmware, display, storage,
//! theme status) and the lines of the current boot log. Long lines are
//! truncated so the layout stays stable at every resolution.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use vader_ui_core::{Key, Rect, Size, Theme, UiEvent, UiMetrics};
use vader_ui_text::TextEngine;

use crate::canvas::Canvas;
use crate::format::truncate_text;

const TITLE: &str = "Diagnostics";
const LOG_HEADING: &str = "Boot log (current session)";

/// What the diagnostics screen asks the application to do after an event.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DiagnosticsAction {
    None,
    Close,
}

/// State of the diagnostics screen: fixed summary rows plus the session log.
pub struct DiagnosticsView {
    summary: Vec<String>,
    log: Vec<String>,
    scroll: usize,
}

struct DiagnosticsLayout {
    metrics: UiMetrics,
    panel: Rect,
    content: Rect,
    title_px: u32,
    title_baseline: i32,
    underline: Rect,
    list: Rect,
    text_width: i32,
    line_height: i32,
    rows: usize,
    scroll_track: Option<Rect>,
    hint_baseline: i32,
}

impl DiagnosticsView {
    pub fn new(summary: Vec<String>, log: Vec<String>) -> Self {
        Self {
            summary,
            log,
            scroll: 0,
        }
    }

    pub fn summary(&self) -> &[String] {
        &self.summary
    }

    pub fn log(&self) -> &[String] {
        &self.log
    }

    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Total number of scrollable rows, including the log section heading.
    pub fn row_count(&self) -> usize {
        self.summary.len() + 1 + self.log.len()
    }

    fn layout(&self, screen: Size, theme: &Theme, text: &TextEngine) -> DiagnosticsLayout {
        let m = UiMetrics::for_theme(screen, theme);
        let panel = Rect::new(
            m.margin,
            m.margin,
            (screen.width as i32 - 2 * m.margin).max(1),
            (screen.height as i32 - 2 * m.margin).max(1),
        );
        let content = Rect::new(
            panel.x + m.pad,
            panel.y + m.pad,
            (panel.width - 2 * m.pad).max(1),
            (panel.height - 2 * m.pad).max(1),
        );

        let title_px = ((m.small_px as f32 * 1.5) as u32).min(m.title_px).max(24);
        let title_m = text.measure("Ag", title_px);
        let small_m = text.measure("Ag", m.small_px);
        let line_height = (small_m.line_height + m.scaled(4.0).max(2)).max(m.small_px as i32 + 2);

        let title_baseline = content.y + title_m.ascent;
        let underline_y = content.y + title_m.line_height + m.scaled(8.0).max(4);
        let underline_h = m.scaled(3.0).max(2);
        let underline = Rect::new(
            content.x,
            underline_y,
            m.scaled(72.0).max(24).min(content.width),
            underline_h,
        );

        let list_top = underline.y + underline.height + m.scaled(14.0).max(6);
        let footer_h = small_m.line_height;
        let list_bottom = content.bottom() - footer_h - m.scaled(8.0).max(4);
        let list_height = (list_bottom - list_top).max(1);
        let rows = ((list_height / line_height).max(1)) as usize;
        let list = Rect::new(content.x, list_top, content.width, list_height);

        let total = self.row_count();
        let scroll_w = m.scaled(8.0).max(5);
        let gap = m.scaled(10.0).max(4);
        let scroll_track = if total > rows && list_height >= line_height {
            let track_h = (rows as i32 * line_height).min(list_height);
            Some(Rect::new(
                content.right() - scroll_w,
                list.y,
                scroll_w,
                track_h,
            ))
        } else {
            None
        };
        let text_width = if scroll_track.is_some() {
            (list.width - scroll_w - gap).max(1)
        } else {
            list.width
        };

        DiagnosticsLayout {
            metrics: m,
            panel,
            content,
            title_px,
            title_baseline,
            underline,
            list,
            text_width,
            line_height,
            rows,
            scroll_track,
            hint_baseline: content.bottom() - small_m.descent,
        }
    }

    fn clamp_scroll(&mut self, rows: usize) {
        let max_scroll = self.row_count().saturating_sub(rows);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    /// Handle one input event. Only navigation and close keys are consumed.
    pub fn handle_event(
        &mut self,
        event: UiEvent,
        screen: Size,
        theme: &Theme,
        text: &TextEngine,
    ) -> DiagnosticsAction {
        let layout = self.layout(screen, theme, text);
        let rows = layout.rows;
        match event {
            UiEvent::Key(Key::Escape) | UiEvent::Key(Key::Enter) => {
                return DiagnosticsAction::Close;
            }
            UiEvent::Key(Key::Character(ch)) if matches!(ch, 'd' | 'D' | 'в' | 'В') => {
                return DiagnosticsAction::Close;
            }
            UiEvent::Key(Key::Up) => self.scroll = self.scroll.saturating_sub(1),
            UiEvent::Key(Key::Down) => self.scroll = self.scroll.saturating_add(1),
            UiEvent::Key(Key::PageUp) => self.scroll = self.scroll.saturating_sub(rows),
            UiEvent::Key(Key::PageDown) => self.scroll = self.scroll.saturating_add(rows),
            UiEvent::Key(Key::Home) => self.scroll = 0,
            UiEvent::Key(Key::End) => self.scroll = self.row_count().saturating_sub(rows),
            _ => {}
        }
        self.clamp_scroll(rows);
        DiagnosticsAction::None
    }

    /// Paint the diagnostics screen.
    pub fn render(&self, canvas: &mut Canvas, screen: Size, theme: &Theme, text: &mut TextEngine) {
        let layout = self.layout(screen, theme, text);
        let m = layout.metrics;
        canvas.reset_clip();
        canvas.fill(theme.background);

        let border_w = m.scaled(1.4).max(1);
        canvas.fill_rounded_rect_with_border(
            layout.panel,
            m.radius,
            border_w,
            theme.panel_border,
            theme.panel,
        );

        canvas.draw_text(
            text,
            layout.content.x,
            layout.title_baseline,
            TITLE,
            layout.title_px,
            theme.text,
        );
        canvas.fill_rounded_rect(layout.underline, layout.underline.height / 2, theme.accent);

        let total = self.row_count();
        let max_scroll = total.saturating_sub(layout.rows);
        let scroll = self.scroll.min(max_scroll);
        canvas.set_clip(layout.list);
        for slot in 0..layout.rows {
            let index = scroll + slot;
            if index >= total {
                break;
            }
            let (line, color) = if index < self.summary.len() {
                (&self.summary[index][..], theme.text)
            } else if index == self.summary.len() {
                (LOG_HEADING, theme.accent)
            } else {
                (
                    &self.log[index - self.summary.len() - 1][..],
                    theme.text_muted,
                )
            };
            let line = truncate_text(text, line, m.small_px, layout.text_width);
            let center_y =
                layout.list.y + slot as i32 * layout.line_height + layout.line_height / 2;
            canvas.draw_text_centered_y(text, layout.list.x, center_y, &line, m.small_px, color);
        }
        canvas.reset_clip();

        if let (Some(track), true) = (layout.scroll_track, max_scroll > 0) {
            let radius = (track.width / 2).max(1);
            canvas.fill_rounded_rect(track, radius, theme.scroll_track);
            let min_thumb = m.scaled(28.0).max(12).min(track.height);
            let thumb_h = (((track.height as i64 * layout.rows as i64 + total as i64 / 2)
                / total as i64) as i32)
                .clamp(min_thumb, track.height);
            let usable = track.height - thumb_h;
            let thumb_y = track.y
                + ((usable as i64 * scroll as i64 + max_scroll as i64 / 2) / max_scroll as i64)
                    as i32;
            let thumb = Rect::new(track.x, thumb_y, track.width, thumb_h);
            canvas.fill_rounded_rect(thumb, radius, theme.scroll_thumb);
        }

        let position = if total > 0 {
            format!(
                "{}-{} / {}",
                scroll + 1,
                (scroll + layout.rows).min(total),
                total
            )
        } else {
            String::new()
        };
        let position_w = if position.is_empty() {
            0
        } else {
            text.width(&position, m.small_px)
        };
        let hint_room = (layout.content.width - position_w - m.scaled(16.0).max(8)).max(1);
        let hint = truncate_text(text, "↑ ↓  Scroll    Enter  Back", m.small_px, hint_room);
        canvas.draw_text(
            text,
            layout.content.x,
            layout.hint_baseline,
            &hint,
            m.small_px,
            theme.text_muted,
        );
        if !position.is_empty() {
            canvas.draw_text(
                text,
                layout.content.right() - position_w,
                layout.hint_baseline,
                &position,
                m.small_px,
                theme.text_dim,
            );
        }
    }
}
