//! The Vader ISO picker widget.
//!
//! The picker is a centered, rounded panel with a black backdrop, white type
//! and cyan accents for hover and active elements. It is input-backend
//! agnostic: the caller forwards [`UiEvent`]s and paints the result onto a
//! [`Canvas`].

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use vader_ui_core::{
    Color, Key, Point, PointerButton, Rect, Size, Theme, UiEvent, UiMetrics,
};
use vader_ui_text::TextEngine;

use crate::canvas::Canvas;
use crate::cursor::draw_cursor;
use crate::format::{detect_flavor, format_size, truncate_text, IsoFlavor};

const DOUBLE_CLICK_MS: u64 = 500;

/// One ISO image shown in the picker.
#[derive(Clone, Debug)]
pub struct IsoEntry {
    pub name: String,
    pub size: u64,
    pub flavor: IsoFlavor,
}

impl IsoEntry {
    pub fn new(name: impl Into<String>, size: u64) -> Self {
        let name = name.into();
        let flavor = detect_flavor(&name);
        Self { name, size, flavor }
    }
}

/// What the picker wants the application to do after an event.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PickerAction {
    None,
    /// Boot the entry at this index.
    Boot(usize),
    /// Leave the picker and reboot the machine.
    Reboot,
}

/// Computed geometry for a given screen size and entry count.
#[derive(Clone, Debug)]
pub struct PickerLayout {
    pub screen: Size,
    pub metrics: UiMetrics,
    pub panel: Rect,
    pub content: Rect,
    pub header: Rect,
    pub list: Rect,
    pub footer: Rect,
    pub boot_button: Rect,
    pub scroll_track: Rect,
    pub scroll_thumb: Option<Rect>,
    pub rows_visible: usize,
    pub row_height: i32,
    pub row_stride: i32,
    pub row_width: i32,
    pub hint: &'static str,
    pub hint_baseline: i32,
    pub title_baseline: i32,
    pub subtitle_baseline: i32,
    pub count_baseline: i32,
}

impl PickerLayout {
    /// Bounding box of the row at `slot` (0 is the first visible row).
    pub fn row_rect(&self, slot: usize) -> Rect {
        Rect::new(
            self.list.x,
            self.list.y + slot as i32 * self.row_stride,
            self.row_width,
            self.row_height,
        )
    }
}

/// Interactive ISO picker state.
pub struct Picker {
    entries: Vec<IsoEntry>,
    selected: usize,
    hovered: Option<usize>,
    scroll: usize,
    pointer: Option<Point>,
    pointer_down: bool,
    boot_armed: bool,
    scroll_drag: Option<i32>,
    last_click: Option<(usize, u64)>,
}

impl Picker {
    pub fn new(entries: Vec<IsoEntry>) -> Self {
        Self {
            entries,
            selected: 0,
            hovered: None,
            scroll: 0,
            pointer: None,
            pointer_down: false,
            boot_armed: false,
            scroll_drag: None,
            last_click: None,
        }
    }

    pub fn entries(&self) -> &[IsoEntry] {
        &self.entries
    }

    pub fn selected_index(&self) -> Option<usize> {
        if self.entries.is_empty() {
            None
        } else {
            Some(self.selected.min(self.entries.len() - 1))
        }
    }

    pub fn selected_entry(&self) -> Option<&IsoEntry> {
        self.selected_index().map(|i| &self.entries[i])
    }

    pub fn pointer(&self) -> Option<Point> {
        self.pointer
    }

    /// Replace the entry list and reset navigation state.
    pub fn set_entries(&mut self, entries: Vec<IsoEntry>) {
        self.entries = entries;
        self.selected = 0;
        self.scroll = 0;
        self.hovered = None;
        self.last_click = None;
        self.boot_armed = false;
        self.scroll_drag = None;
    }

    /// Compute the widget geometry for the current screen size.
    pub fn layout(&self, screen: Size, _theme: &Theme, text: &TextEngine) -> PickerLayout {
        let m = UiMetrics::for_screen(screen);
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

        let title_m = text.measure("Vader", m.title_px);
        let small_m = text.measure("Ag", m.small_px);
        let title_line_h = title_m.line_height.max(m.title_px as i32);
        let sub_gap = m.scaled(4.0);
        let header_h = title_line_h + sub_gap + small_m.line_height;
        let header = Rect::new(content.x, content.y, content.width, header_h);
        let title_baseline = content.y + title_m.ascent;
        let subtitle_baseline = content.y + title_line_h + sub_gap + small_m.ascent;

        let boot_m = text.measure("Boot", m.body_px);
        let button_h = (boot_m.line_height + m.scaled(22.0)).max(m.scaled(46.0));
        let button_w = (boot_m.width + m.scaled(54.0)).max(m.scaled(126.0));
        let footer_y = content.bottom() - button_h;
        let footer = Rect::new(content.x, footer_y, content.width, button_h);
        let boot_button = Rect::new(content.right() - button_w, footer_y, button_w, button_h);

        let header_gap = m.scaled(18.0).max(8);
        let footer_gap = m.scaled(14.0).max(8);
        let list_top = content.y + header_h + header_gap;
        let list_bottom = footer_y - footer_gap;
        let list_h = (list_bottom - list_top).max(0);
        let list = Rect::new(content.x, list_top, content.width, list_h);

        let row_height = (m.body_px as i32 + m.scaled(26.0)).max(m.scaled(56.0));
        let row_gap = m.scaled(6.0).max(2);
        let row_stride = row_height + row_gap;
        let rows_visible = if list_h <= 0 {
            1
        } else {
            (((list_h + row_gap) / row_stride).max(1)) as usize
        };

        let scroll_w = m.scaled(10.0).max(6);
        let scroll_gap = m.scaled(10.0).max(4);
        let row_width = (list.width - scroll_w - scroll_gap).max(1);
        let track_h = (list.height - m.scaled(4.0)).max(0);
        let scroll_track = Rect::new(
            list.right() - scroll_w,
            list.y + m.scaled(2.0),
            scroll_w,
            track_h,
        );

        let n = self.entries.len();
        let scroll_thumb = if n > rows_visible && track_h > 0 {
            let max_scroll = n - rows_visible;
            let scroll = self.scroll.min(max_scroll);
            let min_thumb = m.scaled(34.0).max(16).min(track_h);
            let thumb_h = (((track_h as i64 * rows_visible as i64 + n as i64 / 2) / n as i64) as i32)
                .clamp(min_thumb, track_h);
            let usable = track_h - thumb_h;
            let thumb_y = scroll_track.y
                + ((usable as i64 * scroll as i64 + max_scroll as i64 / 2) / max_scroll as i64) as i32;
            Some(Rect::new(scroll_track.x, thumb_y, scroll_w, thumb_h))
        } else {
            None
        };

        let hints_right = boot_button.x - m.scaled(18.0).max(8);
        let hints_available = (hints_right - content.x).max(0);
        const HINTS: [&str; 4] = [
            "↑ ↓  Navigate    Enter  Boot    Esc  Reboot",
            "↑ ↓  Enter  Boot    Esc  Reboot",
            "Enter  Boot    Esc  Reboot",
            "Esc  Reboot",
        ];
        let mut hint = "Esc  Reboot";
        for candidate in HINTS {
            if text.width(candidate, m.small_px) <= hints_available {
                hint = candidate;
                break;
            }
        }
        let hint_baseline = footer_y + (button_h + small_m.ascent + small_m.descent) / 2;
        let count_baseline = subtitle_baseline;

        PickerLayout {
            screen,
            metrics: m,
            panel,
            content,
            header,
            list,
            footer,
            boot_button,
            scroll_track,
            scroll_thumb,
            rows_visible,
            row_height,
            row_stride,
            row_width,
            hint,
            hint_baseline,
            title_baseline,
            subtitle_baseline,
            count_baseline,
        }
    }

    /// Visible entry index under a screen point, if any.
    pub fn hit_row(&self, layout: &PickerLayout, p: Point) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        if p.x < layout.list.x || p.x >= layout.list.x + layout.row_width {
            return None;
        }
        if p.y < layout.list.y {
            return None;
        }
        let rows_bottom = layout.list.y + layout.rows_visible as i32 * layout.row_stride;
        if p.y >= rows_bottom {
            return None;
        }
        let slot = ((p.y - layout.list.y) / layout.row_stride) as usize;
        if slot >= layout.rows_visible {
            return None;
        }
        let idx = self.scroll + slot;
        if idx < self.entries.len() {
            Some(idx)
        } else {
            None
        }
    }

    fn clamp_scroll(&mut self, rows_visible: usize) {
        let n = self.entries.len();
        if n == 0 {
            self.selected = 0;
            self.scroll = 0;
            return;
        }
        if self.selected >= n {
            self.selected = n - 1;
        }
        let max_scroll = n.saturating_sub(rows_visible.max(1));
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
        if self.selected < self.scroll {
            self.scroll = self.selected;
        } else if self.selected >= self.scroll + rows_visible.max(1) {
            self.scroll = self.selected + 1 - rows_visible.max(1);
        }
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    fn refresh_hovered(&mut self, layout: &PickerLayout) {
        self.hovered = match self.pointer {
            Some(p) => self.hit_row(layout, p),
            None => None,
        };
    }

    fn page_by(&mut self, delta: i32, rows_visible: usize) {
        let n = self.entries.len();
        if n == 0 {
            return;
        }
        let last = n - 1;
        self.selected = (self.selected as i32 + delta).clamp(0, last as i32) as usize;
        self.clamp_scroll(rows_visible);
    }

    fn scroll_from_drag(&mut self, p: Point, grab_offset: i32, layout: &PickerLayout) {
        let Some(thumb) = layout.scroll_thumb else {
            return;
        };
        let track = layout.scroll_track;
        let usable = track.height - thumb.height;
        let max_scroll = self.entries.len().saturating_sub(layout.rows_visible);
        if usable <= 0 || max_scroll == 0 {
            return;
        }
        let rel = (p.y - grab_offset - track.y).clamp(0, usable);
        let scroll = ((rel as i64 * max_scroll as i64 + usable as i64 / 2) / usable as i64) as usize;
        self.scroll = scroll.min(max_scroll);
    }

    /// Handle one input event; returns the requested action.
    pub fn handle_event(
        &mut self,
        event: UiEvent,
        now_ms: u64,
        screen: Size,
        theme: &Theme,
        text: &mut TextEngine,
    ) -> PickerAction {
        let layout = self.layout(screen, theme, text);
        let rows_visible = layout.rows_visible.max(1);
        let enabled = !self.entries.is_empty();

        match event {
            UiEvent::Key(key) => {
                if key == Key::Escape {
                    return PickerAction::Reboot;
                }
                if !enabled {
                    return PickerAction::None;
                }
                match key {
                    Key::Up => {
                        if self.selected > 0 {
                            self.selected -= 1;
                        }
                    }
                    Key::Down => {
                        if self.selected + 1 < self.entries.len() {
                            self.selected += 1;
                        }
                    }
                    Key::PageUp => {
                        self.selected = self.selected.saturating_sub(rows_visible);
                    }
                    Key::PageDown => {
                        self.selected = (self.selected + rows_visible).min(self.entries.len() - 1);
                    }
                    Key::Home => self.selected = 0,
                    Key::End => self.selected = self.entries.len() - 1,
                    Key::Enter => return PickerAction::Boot(self.selected),
                    _ => {}
                }
                self.clamp_scroll(rows_visible);
                self.refresh_hovered(&layout);
            }
            UiEvent::PointerMove { x, y } => {
                let p = Point::new(x, y);
                self.pointer = Some(p);
                if self.pointer_down {
                    if let Some(offset) = self.scroll_drag {
                        self.scroll_from_drag(p, offset, &layout);
                    }
                }
                self.refresh_hovered(&layout);
            }
            UiEvent::PointerButton {
                button,
                pressed,
                x,
                y,
            } => {
                let p = Point::new(x, y);
                self.pointer = Some(p);
                if button != PointerButton::Left {
                    self.refresh_hovered(&layout);
                    return PickerAction::None;
                }
                if pressed {
                    self.pointer_down = true;
                    self.hovered = self.hit_row(&layout, p);
                    if enabled && layout.boot_button.contains(p) {
                        self.boot_armed = true;
                    } else if let Some(idx) = self.hovered {
                        let was_double = matches!(
                            self.last_click,
                            Some((last_idx, last_ms))
                                if last_idx == idx && now_ms.saturating_sub(last_ms) <= DOUBLE_CLICK_MS
                        );
                        self.selected = idx;
                        self.clamp_scroll(rows_visible);
                        self.refresh_hovered(&layout);
                        if was_double {
                            self.last_click = None;
                            return PickerAction::Boot(idx);
                        }
                        self.last_click = Some((idx, now_ms));
                    } else if let Some(thumb) = layout.scroll_thumb {
                        if thumb.contains(p) {
                            self.scroll_drag = Some(p.y - thumb.y);
                        } else if layout.scroll_track.contains(p) {
                            if p.y < thumb.y {
                                self.page_by(-(rows_visible as i32), rows_visible);
                            } else {
                                self.page_by(rows_visible as i32, rows_visible);
                            }
                            self.refresh_hovered(&layout);
                        }
                    }
                } else {
                    self.pointer_down = false;
                    self.scroll_drag = None;
                    let was_armed = self.boot_armed;
                    self.boot_armed = false;
                    self.refresh_hovered(&layout);
                    if was_armed && enabled && layout.boot_button.contains(p) {
                        return PickerAction::Boot(self.selected.min(self.entries.len() - 1));
                    }
                }
            }
            UiEvent::PointerLeave => {
                self.pointer = None;
                self.hovered = None;
                self.pointer_down = false;
                self.boot_armed = false;
                self.scroll_drag = None;
            }
        }
        PickerAction::None
    }

    /// Paint the whole screen.
    pub fn render(
        &self,
        canvas: &mut Canvas,
        screen: Size,
        theme: &Theme,
        text: &mut TextEngine,
    ) {
        let layout = self.layout(screen, theme, text);
        let m = layout.metrics;

        canvas.reset_clip();
        canvas.fill(theme.background);

        // Centered rounded panel: draw the border, then the inset body.
        let border_w = m.scaled(1.4).max(1);
        canvas.fill_rounded_rect(layout.panel, m.radius, theme.panel_border);
        canvas.fill_rounded_rect(
            layout.panel.inset(border_w),
            (m.radius - border_w).max(0),
            theme.panel,
        );

        let small_m = text.measure("Ag", m.small_px);

        // Header.
        let content = layout.content;
        let title_w = canvas.draw_text(
            text,
            content.x,
            layout.title_baseline,
            "Vader",
            m.title_px,
            theme.text,
        );
        let dot = (m.title_px as i32 / 7).max(6);
        canvas.fill_rounded_rect(
            Rect::new(
                content.x + title_w + m.scaled(8.0),
                layout.title_baseline - dot,
                dot,
                dot,
            ),
            dot / 2,
            theme.accent,
        );
        canvas.draw_text(
            text,
            content.x,
            layout.subtitle_baseline,
            "ISO Boot Manager",
            m.small_px,
            theme.accent,
        );
        let count_text = match self.entries.len() {
            0 => String::from("No images"),
            1 => String::from("1 ISO image"),
            n => format!("{n} ISO images"),
        };
        let count_w = text.width(&count_text, m.small_px);
        canvas.draw_text(
            text,
            content.right() - count_w,
            layout.count_baseline,
            &count_text,
            m.small_px,
            theme.text_muted,
        );

        let line_h = m.scaled(1.0).max(1);
        let header_gap = m.scaled(18.0).max(8);
        canvas.fill_rect(
            Rect::new(
                content.x,
                layout.list.y - header_gap / 2 - line_h / 2,
                content.width,
                line_h,
            ),
            theme.divider,
        );

        // List.
        if self.entries.is_empty() {
            canvas.set_clip(layout.list);
            let title = "No ISO images found";
            let title_w = text.width(title, m.body_px);
            let center_y = layout.list.y + layout.list.height / 2;
            canvas.draw_text_centered_y(
                text,
                layout.list.x + (layout.list.width - title_w) / 2,
                center_y - m.scaled(18.0),
                title,
                m.body_px,
                theme.text,
            );
            let sub = truncate_text(
                text,
                "Copy .iso files to the ISO folder on the Vader NTFS volume.",
                m.small_px,
                layout.list.width - m.scaled(32.0),
            );
            let sub_w = text.width(&sub, m.small_px);
            canvas.draw_text_centered_y(
                text,
                layout.list.x + (layout.list.width - sub_w) / 2,
                center_y + m.scaled(18.0),
                &sub,
                m.small_px,
                theme.text_muted,
            );
            canvas.reset_clip();
        } else {
            canvas.set_clip(layout.list);
            let selected_fill = theme.selection_bg.over(theme.panel);
            let hover_fill = theme.hover_bg.over(theme.panel);
            let row_border_w = m.scaled(1.5).max(1);

            for slot in 0..layout.rows_visible {
                let idx = self.scroll + slot;
                let Some(entry) = self.entries.get(idx) else {
                    break;
                };
                let row = layout.row_rect(slot);
                let selected = idx == self.selected;
                let hovered = self.hovered == Some(idx);
                let row_center_y = row.y + row.height / 2;

                let row_bg = if selected {
                    let border = theme.accent.with_alpha(155);
                    canvas.fill_rounded_rect(row, m.row_radius, border);
                    canvas.fill_rounded_rect(
                        row.inset(row_border_w),
                        (m.row_radius - row_border_w).max(0),
                        selected_fill,
                    );
                    selected_fill
                } else if hovered {
                    let border = theme.accent.with_alpha(95);
                    canvas.fill_rounded_rect(row, m.row_radius, border);
                    canvas.fill_rounded_rect(
                        row.inset(row_border_w),
                        (m.row_radius - row_border_w).max(0),
                        hover_fill,
                    );
                    hover_fill
                } else {
                    theme.panel
                };

                if selected || hovered {
                    let bar_w = m.scaled(4.0).max(3);
                    let bar = Rect::new(
                        row.x + m.scaled(6.0),
                        row.y + m.scaled(12.0),
                        bar_w,
                        (row.height - m.scaled(24.0)).max(2),
                    );
                    canvas.fill_rounded_rect(
                        bar,
                        bar_w / 2,
                        if selected {
                            theme.accent
                        } else {
                            theme.accent.with_alpha(185)
                        },
                    );
                }

                let primary = if selected || hovered {
                    theme.accent
                } else {
                    theme.text
                };
                let index_color = if selected || hovered {
                    theme.accent
                } else {
                    theme.text_dim
                };
                let content_left = row.x + m.scaled(22.0);
                let index_text = format!("{:02}", idx + 1);
                canvas.draw_text_centered_y(
                    text,
                    content_left,
                    row_center_y,
                    &index_text,
                    m.small_px,
                    index_color,
                );
                let index_w = text.width("00", m.small_px);
                let name_x = content_left + index_w + m.scaled(14.0);

                let size_text = format_size(entry.size);
                let size_w = text.width(&size_text, m.small_px);
                let size_x = row.right() - m.scaled(18.0) - size_w;
                let size_color = if selected {
                    theme.text
                } else {
                    theme.text_muted
                };
                canvas.draw_text_centered_y(
                    text,
                    size_x,
                    row_center_y,
                    &size_text,
                    m.small_px,
                    size_color,
                );

                // Flavor badge.
                let label = entry.flavor.label();
                let label_w = text.width(label, m.small_px);
                let badge_pad = m.scaled(9.0).max(6);
                let badge_w = label_w + 2 * badge_pad;
                let badge_h = small_m.line_height + m.scaled(6.0);
                let badge_x = size_x - m.scaled(14.0) - badge_w;
                let badge_y = row.y + (row.height - badge_h) / 2;
                let badge = Rect::new(badge_x, badge_y, badge_w, badge_h);
                let badge_radius = m.scaled(6.0).max(4);
                let (badge_border, badge_text) = if selected || hovered {
                    (theme.accent.with_alpha(170), theme.accent)
                } else {
                    (theme.badge_border, theme.badge_text)
                };
                canvas.fill_rounded_rect(badge, badge_radius, badge_border);
                canvas.fill_rounded_rect(
                    badge.inset(1),
                    (badge_radius - 1).max(0),
                    row_bg,
                );
                canvas.draw_text_centered_y(
                    text,
                    badge_x + (badge_w - label_w) / 2,
                    badge_y + badge_h / 2,
                    label,
                    m.small_px,
                    badge_text,
                );

                // File name, truncated with an ellipsis if needed.
                let name_max = badge_x - m.scaled(14.0) - name_x;
                if name_max > 0 {
                    let name = truncate_text(text, &entry.name, m.body_px, name_max);
                    canvas.draw_text_centered_y(
                        text,
                        name_x,
                        row_center_y,
                        &name,
                        m.body_px,
                        primary,
                    );
                }
            }
            canvas.reset_clip();

            if let Some(thumb) = layout.scroll_thumb {
                let track_radius = (layout.scroll_track.width / 2).max(1);
                canvas.fill_rounded_rect(layout.scroll_track, track_radius, theme.scroll_track);
                let thumb_hover = self
                    .pointer
                    .map_or(false, |p| thumb.contains(p));
                let active = self.scroll_drag.is_some() || thumb_hover;
                canvas.fill_rounded_rect(
                    thumb,
                    (thumb.width / 2).max(1),
                    if active {
                        theme.accent_bright
                    } else {
                        theme.accent
                    },
                );
            }
        }

        // Footer divider, hints and the Boot button.
        let footer_gap = m.scaled(14.0).max(8);
        canvas.fill_rect(
            Rect::new(
                content.x,
                layout.footer.y - footer_gap / 2 - line_h / 2,
                content.width,
                line_h,
            ),
            theme.divider,
        );
        canvas.draw_text(
            text,
            content.x,
            layout.hint_baseline,
            layout.hint,
            m.small_px,
            theme.text_muted,
        );

        let enabled = !self.entries.is_empty();
        let button_hover = enabled
            && self
                .pointer
                .map_or(false, |p| layout.boot_button.contains(p));
        let button_fill = if !enabled {
            theme.panel_border
        } else if self.boot_armed && button_hover {
            theme.accent_pressed
        } else if button_hover {
            theme.accent_bright
        } else {
            theme.accent
        };
        let button_radius = m.scaled(14.0).max(8);
        canvas.fill_rounded_rect(layout.boot_button, button_radius, button_fill);
        let boot_w = text.width("Boot", m.body_px);
        let boot_x = layout.boot_button.x + (layout.boot_button.width - boot_w) / 2;
        let boot_center_y = layout.boot_button.y + layout.boot_button.height / 2;
        let boot_color = if enabled {
            theme.on_accent
        } else {
            Color::rgba(255, 255, 255, 110)
        };
        canvas.draw_text_centered_y(
            text,
            boot_x,
            boot_center_y,
            "Boot",
            m.body_px,
            boot_color,
        );

        // Pointer, drawn last so it is always on top.
        canvas.reset_clip();
        if let Some(p) = self.pointer {
            // Keep the pointer comfortably visible on high-resolution screens.
            let scale = if screen.height >= 1800 {
                3
            } else if screen.height >= 900 {
                2
            } else {
                1
            };
            let fill = if self.pointer_down {
                theme.accent
            } else {
                theme.text
            };
            draw_cursor(canvas, p, scale, fill, theme.background);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_picker_has_no_selection() {
        let p = Picker::new(Vec::new());
        assert_eq!(p.selected_index(), None);
        assert!(p.selected_entry().is_none());
    }

    #[test]
    fn flavor_is_derived_from_name() {
        let e = IsoEntry::new("ubuntu-24.04.4-desktop-amd64.iso", 6_655_619_072);
        assert_eq!(e.flavor, IsoFlavor::Linux);
        let w = IsoEntry::new("Win10_22H2_Russian_x64v1.iso", 5_835_063_296);
        assert_eq!(w.flavor, IsoFlavor::Windows);
    }
}
