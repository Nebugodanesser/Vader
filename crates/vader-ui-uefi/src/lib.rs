//! UEFI backend for the Vader UI toolkit.
//!
//! Provides a Graphics Output Protocol framebuffer renderer, keyboard, mouse
//! and touch/tablet input polling, and a timer for the application event loop.
//! Everything above this crate is plain software rendering from `vader-ui`.

#![no_std]

extern crate alloc;

pub mod gop;
pub mod input;

pub use gop::{GopRenderer, RenderError};
pub use input::{InputDevices, InputError, PointerState};
