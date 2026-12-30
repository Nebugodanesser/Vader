//! Core, backend-independent types for the Vader UI toolkit.
//!
//! This crate has no UEFI or host dependencies. It can be reused by any
//! application that wants to render the Vader look with `vader-ui`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod color;
pub mod config;
pub mod geometry;
pub mod input;
pub mod theme;

pub use color::Color;
pub use config::{parse_theme_config, ThemeConfigResult};
pub use geometry::{Point, Rect, Size};
pub use input::{Key, PointerButton, UiEvent};
pub use theme::{Theme, UiMetrics};
