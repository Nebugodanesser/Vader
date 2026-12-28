//! Text layout and glyph rasterization built on [`fontdue`].
//!
//! The engine is `no_std` + `alloc` friendly and keeps a small glyph cache,
//! which is important for UEFI where re-rasterizing every glyph on every
//! pointer move would be wasteful.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use fontdue::{Font, FontSettings};

/// Errors returned when creating a [`TextEngine`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TextError {
    /// The font data could not be parsed.
    InvalidFont,
}

/// Horizontal measurements of a string at a given pixel size.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct TextMetrics {
    /// Total advance width in pixels.
    pub width: i32,
    /// Distance from the baseline to the top of the line (positive).
    pub ascent: i32,
    /// Distance from the baseline to the bottom of the line (negative).
    pub descent: i32,
    /// Recommended line height in pixels.
    pub line_height: i32,
}

/// A rasterized glyph cached by character and pixel size.
#[derive(Clone, Debug)]
pub struct CachedGlyph {
    pub xmin: i32,
    pub ymin: i32,
    pub width: usize,
    pub height: usize,
    pub advance_width: f32,
    /// Alpha coverage bitmap, row-major, `width * height` bytes.
    pub bitmap: Vec<u8>,
}

/// Font parser, glyph cache and measuring engine.
pub struct TextEngine {
    font: Font,
    glyphs: BTreeMap<(u32, char), CachedGlyph>,
}

impl TextEngine {
    /// Parse a TrueType/OpenType font from memory.
    pub fn new(data: &[u8]) -> Result<Self, TextError> {
        let settings = FontSettings {
            collection_index: 0,
            scale: 40.0,
            load_substitutions: false,
        };
        let font = Font::from_bytes(data, settings).map_err(|_| TextError::InvalidFont)?;
        Ok(Self {
            font,
            glyphs: BTreeMap::new(),
        })
    }

    /// Kerning adjustment between two characters in pixels.
    pub fn kerning(&self, left: char, right: char, px: u32) -> f32 {
        self.font
            .horizontal_kern(left, right, px as f32)
            .unwrap_or(0.0)
    }

    /// Measure a single-line string. The result includes kerning.
    pub fn measure(&self, text: &str, px: u32) -> TextMetrics {
        let size = px as f32;
        let mut pen = 0.0f32;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if let Some(p) = prev {
                pen += self.font.horizontal_kern(p, ch, size).unwrap_or(0.0);
            }
            pen += self.font.metrics(ch, size).advance_width;
            prev = Some(ch);
        }
        let (ascent, descent, line_height) = match self.font.horizontal_line_metrics(size) {
            Some(lm) => (
                libm::roundf(lm.ascent) as i32,
                libm::roundf(lm.descent) as i32,
                libm::roundf(lm.new_line_size) as i32,
            ),
            None => (
                (size * 0.8) as i32,
                -(size * 0.2) as i32,
                (size * 1.2) as i32,
            ),
        };
        TextMetrics {
            width: libm::roundf(pen) as i32,
            ascent,
            descent,
            line_height: line_height.max(1),
        }
    }

    /// Width of a string in pixels.
    pub fn width(&self, text: &str, px: u32) -> i32 {
        self.measure(text, px).width
    }

    /// Vertical ink bounds of `text` relative to the baseline. `top` is the
    /// distance from the baseline to the top of the ink and `bottom` is the
    /// baseline-to-bottom distance, both positive upwards (capitals usually
    /// have `bottom` near zero). Returns `(0, 0)` for whitespace.
    pub fn visual_vertical_bounds(&mut self, text: &str, px: u32) -> (i32, i32) {
        let mut top = i32::MIN;
        let mut bottom = i32::MAX;
        let mut found = false;
        for ch in text.chars() {
            let glyph = self.glyph(ch, px);
            if glyph.width == 0 || glyph.height == 0 {
                continue;
            }
            let glyph_bottom = glyph.ymin;
            let glyph_top = glyph.ymin + glyph.height as i32;
            if glyph_top > top {
                top = glyph_top;
            }
            if glyph_bottom < bottom {
                bottom = glyph_bottom;
            }
            found = true;
        }
        if found {
            (top, bottom)
        } else {
            (0, 0)
        }
    }

    /// Return the cached rasterized glyph, rasterizing it on first use.
    pub fn glyph(&mut self, ch: char, px: u32) -> &CachedGlyph {
        let key = (px, ch);
        if !self.glyphs.contains_key(&key) {
            let (metrics, bitmap) = self.font.rasterize(ch, px as f32);
            let glyph = CachedGlyph {
                xmin: metrics.xmin,
                ymin: metrics.ymin,
                width: metrics.width,
                height: metrics.height,
                advance_width: metrics.advance_width,
                bitmap,
            };
            self.glyphs.insert(key, glyph);
        }
        // The key was just inserted if it was missing.
        &self.glyphs[&key]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

    #[test]
    fn parses_jetbrains_mono_and_measures() {
        let engine = TextEngine::new(JETBRAINS_MONO).expect("JetBrains Mono font must parse");
        let m = engine.measure("Vader", 22);
        assert!(m.width > 40 && m.width < 120, "width was {}", m.width);
        assert!(m.ascent >= 18, "ascent was {}", m.ascent);
        assert!(m.descent < 0, "descent was {}", m.descent);
        assert!(m.line_height >= 22);
    }

    #[test]
    fn caches_and_rasterizes_glyphs() {
        let mut engine = TextEngine::new(JETBRAINS_MONO).unwrap();
        let a = engine.glyph('A', 24);
        assert!(a.width > 0 && a.height > 0);
        assert_eq!(a.bitmap.len(), a.width * a.height);
        let width = a.advance_width;
        let again = engine.glyph('A', 24);
        assert_eq!(again.advance_width, width);
    }

    #[test]
    fn supports_cyrillic_names() {
        let engine = TextEngine::new(JETBRAINS_MONO).unwrap();
        let m = engine.measure("Windows11_Client_x64_ru-ru.iso", 22);
        assert!(m.width > 100);
        let cyr = engine.measure("Установка", 22);
        assert!(cyr.width > 40);
    }

    #[test]
    fn visual_bounds_cover_capital_ink() {
        let mut engine = TextEngine::new(JETBRAINS_MONO).unwrap();
        let (top, bottom) = engine.visual_vertical_bounds("LINUX", 14);
        assert!(top >= 8 && top <= 14, "top was {top}");
        assert!(bottom >= -2 && bottom <= 2, "bottom was {bottom}");
        assert!(top - bottom >= 8, "ink height was {}", top - bottom);
        assert!(engine.visual_vertical_bounds("  ", 14) == (0, 0));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(
            TextEngine::new(b"not a font").err(),
            Some(TextError::InvalidFont)
        );
    }
}
