//! A centered status notice drawn over the black Vader backdrop.
//!
//! Used for boot requests, errors and any full-screen message that is not the
//! ISO picker. It shares the picker's theme, typography and rounded-panel look.

use vader_ui_core::{Rect, Size, Theme, UiMetrics};
use vader_ui_text::TextEngine;

use crate::canvas::Canvas;
use crate::format::truncate_text;

/// Content of a status notice.
pub struct Notice<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub detail: &'a str,
    pub hint: &'a str,
}

/// Paint a centered notice panel. Long body/detail lines are truncated to fit.
pub fn render_notice(
    canvas: &mut Canvas,
    screen: Size,
    theme: &Theme,
    text: &mut TextEngine,
    notice: &Notice<'_>,
) {
    let m = UiMetrics::for_screen(screen);
    canvas.reset_clip();
    canvas.fill(theme.background);

    let panel_w = (screen.width as i32 - 2 * m.margin).max(1);
    let panel_h = (m.scaled(360.0))
        .min(screen.height as i32 - 2 * m.margin)
        .max(m.scaled(200.0));
    let panel = Rect::new(
        m.margin,
        (screen.height as i32 - panel_h) / 2,
        panel_w,
        panel_h,
    );
    let border_w = m.scaled(1.4).max(1);
    canvas.fill_rounded_rect(panel, m.radius, theme.panel_border);
    canvas.fill_rounded_rect(
        panel.inset(border_w),
        (m.radius - border_w).max(0),
        theme.panel,
    );

    let content = panel.inset(m.pad);
    let max_w = content.width;

    let title_px = m.title_px.min(m.scaled(48.0) as u32).max(28);
    let title_m = text.measure("Ag", title_px);
    let body_m = text.measure("Ag", m.body_px);
    let small_m = text.measure("Ag", m.small_px);
    let total_h = title_m.line_height
        + m.scaled(54.0)
        + body_m.line_height
        + m.scaled(24.0)
        + small_m.line_height;
    let mut y = content.y + ((content.height - total_h) / 2).max(0);

    let title = truncate_text(text, notice.title, title_px, max_w);
    canvas.draw_text(
        text,
        content.x,
        y + title_m.ascent,
        &title,
        title_px,
        theme.text,
    );
    y += title_m.line_height + m.scaled(26.0);

    // Accent underline.
    let line_w = m.scaled(96.0).min(max_w);
    canvas.fill_rounded_rect(
        Rect::new(content.x, y, line_w, m.scaled(4.0).max(2)),
        m.scaled(2.0).max(1),
        theme.accent,
    );
    y += m.scaled(28.0);

    let body = truncate_text(text, notice.body, m.body_px, max_w);
    canvas.draw_text(
        text,
        content.x,
        y + body_m.ascent,
        &body,
        m.body_px,
        theme.accent,
    );
    y += body_m.line_height + m.scaled(14.0);

    let detail = truncate_text(text, notice.detail, m.small_px, max_w);
    canvas.draw_text(
        text,
        content.x,
        y + small_m.ascent,
        &detail,
        m.small_px,
        theme.text_muted,
    );

    let hint_w = text.width(notice.hint, m.small_px);
    canvas.draw_text(
        text,
        content.right() - hint_w,
        content.bottom() - m.scaled(4.0),
        notice.hint,
        m.small_px,
        theme.text_dim,
    );
}
