//! Parser for the optional `EFI/VADER/vader.cfg` theme file.
//!
//! The format is intentionally small and line-oriented: an optional
//! `[theme]` section, `key = value` assignments, and full-line comments
//! starting with `#` or `;`. Unknown keys and invalid values are reported as
//! warnings while the remaining valid settings still apply.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::color::Color;
use crate::theme::Theme;

/// Result of applying a theme configuration file.
#[derive(Clone, Debug)]
pub struct ThemeConfigResult {
    /// Effective theme: the base theme with valid settings applied.
    pub theme: Theme,
    /// Number of valid settings that were applied.
    pub applied: usize,
    /// Human-readable warnings for ignored lines or invalid values.
    pub warnings: Vec<String>,
}

/// Parse `text` and apply its settings on top of `base`.
pub fn parse_theme_config(text: &str, base: Theme) -> ThemeConfigResult {
    let mut theme = base;
    let mut applied = 0usize;
    let mut warnings = Vec::new();
    let mut selection_text_set = false;
    let mut selection_secondary_set = false;
    let mut accent_bright_set = false;
    let mut on_accent_set = false;
    let mut selection_badge_bg_set = false;
    let mut selection_badge_text_set = false;

    // Keys before the first section header belong to the theme as well, so a
    // minimal file does not strictly need `[theme]`.
    let mut in_theme = true;

    for (line_index, raw) in text.lines().enumerate() {
        let line_no = line_index + 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            if let Some(end) = line.find(']') {
                let name = line[1..end].trim();
                in_theme = name.eq_ignore_ascii_case("theme");
                if !in_theme {
                    warnings.push(format!("line {line_no}: ignoring unknown section [{name}]"));
                }
                let rest = line[end + 1..].trim();
                if !rest.is_empty() {
                    warnings.push(format!(
                        "line {line_no}: unexpected text after section header"
                    ));
                }
            } else {
                warnings.push(format!("line {line_no}: unterminated section header"));
            }
            continue;
        }
        if !in_theme {
            continue;
        }

        let Some((raw_key, raw_value)) = line.split_once('=') else {
            warnings.push(format!("line {line_no}: expected key = value"));
            continue;
        };
        let key: String = raw_key
            .trim()
            .chars()
            .map(|c| {
                if c == '-' {
                    '_'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        if key.is_empty() {
            warnings.push(format!("line {line_no}: missing key"));
            continue;
        }
        let value = unquote(raw_value.trim());

        if key == "font_scale" {
            match value.parse::<f32>() {
                Ok(scale) if scale.is_finite() && (0.5..=2.0).contains(&scale) => {
                    theme.font_scale = scale;
                    applied += 1;
                }
                Ok(scale) if scale.is_finite() => {
                    warnings.push(format!(
                        "line {line_no}: font_scale {scale} is outside 0.5..=2.0"
                    ));
                }
                _ => warnings.push(format!("line {line_no}: invalid font_scale '{value}'")),
            }
            continue;
        }

        let color_slot = match key.as_str() {
            "background" => Some(&mut theme.background),
            "panel" => Some(&mut theme.panel),
            "panel_border" => Some(&mut theme.panel_border),
            "text" => Some(&mut theme.text),
            "text_muted" => Some(&mut theme.text_muted),
            "text_dim" => Some(&mut theme.text_dim),
            "accent" => Some(&mut theme.accent),
            "accent_bright" => Some(&mut theme.accent_bright),
            "accent_pressed" => Some(&mut theme.accent_pressed),
            "selection_bg" => Some(&mut theme.selection_bg),
            "selection_text" => Some(&mut theme.selection_text),
            "selection_secondary" => Some(&mut theme.selection_secondary),
            "selection_badge_bg" => Some(&mut theme.selection_badge_bg),
            "selection_badge_text" => Some(&mut theme.selection_badge_text),
            "hover_bg" => Some(&mut theme.hover_bg),
            "divider" => Some(&mut theme.divider),
            "on_accent" => Some(&mut theme.on_accent),
            "badge_border" => Some(&mut theme.badge_border),
            "badge_text" => Some(&mut theme.badge_text),
            "scroll_track" => Some(&mut theme.scroll_track),
            "scroll_thumb" => Some(&mut theme.scroll_thumb),
            _ => None,
        };
        let Some(slot) = color_slot else {
            warnings.push(format!("line {line_no}: unknown key '{key}'"));
            continue;
        };
        match parse_color(value) {
            Some(color) => {
                *slot = color;
                applied += 1;
                match key.as_str() {
                    "selection_text" => selection_text_set = true,
                    "selection_secondary" => selection_secondary_set = true,
                    "accent_bright" => accent_bright_set = true,
                    "on_accent" => on_accent_set = true,
                    "selection_badge_bg" => selection_badge_bg_set = true,
                    "selection_badge_text" => selection_badge_text_set = true,
                    _ => {}
                }
            }
            None => warnings.push(format!(
                "line {line_no}: invalid color '{value}' for '{key}'"
            )),
        }
    }

    // A single `selection_text` setting should recolor every piece of text on
    // a selected row unless the caller explicitly overrides the secondary
    // color. This keeps the sample monochrome theme concise.
    if selection_text_set && !selection_secondary_set {
        theme.selection_secondary = theme.selection_text;
    }

    // Legacy themes only customize accent_bright and on_accent. Keep the
    // selected-row badge deriving from those values unless the dedicated
    // selection badge keys are present.
    if accent_bright_set && !selection_badge_bg_set {
        theme.selection_badge_bg = theme.accent_bright;
    }
    if on_accent_set && !selection_badge_text_set {
        theme.selection_badge_text = theme.on_accent;
    }

    ThemeConfigResult {
        theme,
        applied,
        warnings,
    }
}

fn unquote(value: &str) -> &str {
    if value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')))
    {
        &value[1..value.len() - 1]
    } else {
        value
    }
}

fn parse_color(value: &str) -> Option<Color> {
    let value = value.trim();
    let hex = value
        .strip_prefix('#')
        .or_else(|| value.strip_prefix("0x"))
        .or_else(|| value.strip_prefix("0X"))
        .unwrap_or(value);
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    let rgb = u32::from_str_radix(&hex[..6], 16).ok()?;
    let a = if hex.len() == 8 {
        u8::from_str_radix(&hex[6..8], 16).ok()?
    } else {
        255
    };
    Some(Color::rgba(
        ((rgb >> 16) & 0xff) as u8,
        ((rgb >> 8) & 0xff) as u8,
        (rgb & 0xff) as u8,
        a,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colors_and_font_scale() {
        let text = r#"
            # Monochrome example
            [theme]
            background = #FFFFFF
            panel = #ffffff
            text = 000000
            accent = 0x00d5ff
            selection_bg = #000000
            selection_text = #FFFFFF
            on_accent = #ffffff80
            font_scale = 1.25
        "#;
        let parsed = parse_theme_config(text, Theme::vader());
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        assert_eq!(parsed.applied, 8);
        assert_eq!(parsed.theme.background, Color::WHITE);
        assert_eq!(parsed.theme.panel, Color::WHITE);
        assert_eq!(parsed.theme.text, Color::BLACK);
        assert_eq!(parsed.theme.accent, Color::hex(0x00D5FF));
        assert_eq!(parsed.theme.selection_bg, Color::BLACK);
        assert_eq!(parsed.theme.selection_text, Color::WHITE);
        assert_eq!(parsed.theme.selection_secondary, Color::WHITE);
        assert_eq!(parsed.theme.on_accent, Color::rgba(255, 255, 255, 128));
        assert_eq!(parsed.theme.font_scale, 1.25);
    }

    #[test]
    fn unknown_and_invalid_values_warn_but_valid_keys_apply() {
        let text = "\
[theme]
background = not-a-color
font_scale = 9
mystery = #ffffff
text = #101010
[other]
accent = #ffffff
";
        let parsed = parse_theme_config(text, Theme::vader());
        assert_eq!(parsed.applied, 1);
        assert_eq!(parsed.theme.text, Color::hex(0x101010));
        assert_eq!(parsed.theme.accent, Theme::vader().accent);
        assert_eq!(parsed.theme.font_scale, 1.0);
        assert_eq!(parsed.warnings.len(), 4, "{:?}", parsed.warnings);
        assert!(parsed
            .warnings
            .iter()
            .any(|w| w.contains("unknown section")));
        assert!(parsed.warnings.iter().any(|w| w.contains("invalid color")));
        assert!(parsed.warnings.iter().any(|w| w.contains("outside")));
        assert!(parsed.warnings.iter().any(|w| w.contains("unknown key")));
    }

    #[test]
    fn secondary_selection_text_can_be_overridden_explicitly() {
        let text = "\
selection_text = #ffffff
selection_secondary = #cccccc
";
        let parsed = parse_theme_config(text, Theme::vader());
        assert!(parsed.warnings.is_empty());
        assert_eq!(parsed.theme.selection_text, Color::WHITE);
        assert_eq!(parsed.theme.selection_secondary, Color::hex(0xCCCCCC));
    }

    #[test]
    fn selection_badge_colors_are_independent_and_legacy_fallback_works() {
        let legacy = "\
accent_bright = #000000
on_accent = #FFFFFF
";
        let parsed = parse_theme_config(legacy, Theme::vader());
        assert!(parsed.warnings.is_empty());
        assert_eq!(parsed.theme.selection_badge_bg, Color::BLACK);
        assert_eq!(parsed.theme.selection_badge_text, Color::WHITE);

        let custom = "\
selection_badge_bg = #FFFFFF
selection_badge_text = #000000
accent_bright = #123456
on_accent = #ABCDEF
";
        let parsed = parse_theme_config(custom, Theme::vader());
        assert!(parsed.warnings.is_empty());
        assert_eq!(parsed.applied, 4);
        assert_eq!(parsed.theme.selection_badge_bg, Color::WHITE);
        assert_eq!(parsed.theme.selection_badge_text, Color::BLACK);
        assert_eq!(parsed.theme.accent_bright, Color::hex(0x123456));
        assert_eq!(parsed.theme.on_accent, Color::hex(0xABCDEF));
    }

    #[test]
    fn keys_before_section_and_quoted_values_work() {
        let parsed = parse_theme_config("accent = \"#123456\"\n", Theme::vader());
        assert!(parsed.warnings.is_empty());
        assert_eq!(parsed.theme.accent, Color::hex(0x123456));
    }
}
