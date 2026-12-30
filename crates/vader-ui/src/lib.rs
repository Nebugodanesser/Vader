//! Reusable UI layer for Vader: a software RGBA canvas, formatting helpers,
//! the ISO picker widget and a mouse cursor.
//!
//! Rendering is completely backend-independent. The same code drives the
//! host simulator and the UEFI Graphics Output Protocol backend.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod canvas;
pub mod cursor;
pub mod diagnostics;
pub mod format;
pub mod notice;
pub mod picker;

pub use canvas::Canvas;
pub use cursor::draw_cursor;
pub use diagnostics::{DiagnosticsAction, DiagnosticsView};
pub use format::{detect_flavor, flavor_label, format_size, truncate_text, IsoFlavor};
pub use notice::{render_notice, Notice};
pub use picker::{IsoEntry, Picker, PickerAction, PickerLayout};
