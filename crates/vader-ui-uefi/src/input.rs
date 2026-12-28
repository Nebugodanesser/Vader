//! Keyboard, relative mouse and absolute pointer input for UEFI.

use alloc::vec::Vec;
use core::result::Result;
use uefi::boot::{self, ScopedProtocol};
use uefi::proto::console::pointer::{AbsolutePointer, Pointer};
use uefi::proto::console::text::{Input, Key as UefiKey, ScanCode};
use vader_ui_core::{Key, Point, PointerButton, Size, UiEvent};

/// Errors produced while setting up input devices.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InputError {
    Keyboard,
    Uefi(uefi::Status),
}

impl From<uefi::Error> for InputError {
    fn from(err: uefi::Error) -> Self {
        InputError::Uefi(err.status())
    }
}

/// Latest mouse state after polling.
#[derive(Copy, Clone, Debug, Default)]
pub struct PointerState {
    pub position: Point,
    pub left_down: bool,
}

/// All discovered human-interface devices plus cursor state.
pub struct InputDevices {
    keyboard: ScopedProtocol<Input>,
    pointers: Vec<ScopedProtocol<Pointer>>,
    absolute: Vec<ScopedProtocol<AbsolutePointer>>,
    screen: Size,
    cursor: Point,
    left_down: bool,
    /// Fractional accumulator for relative mouse scaling.
    accum_x: f32,
    accum_y: f32,
}

impl InputDevices {
    /// Open the keyboard and every available relative/absolute pointer.
    pub fn new(screen: Size) -> Result<Self, InputError> {
        let keyboard_handle =
            boot::get_handle_for_protocol::<Input>().map_err(|_| InputError::Keyboard)?;
        let keyboard = boot::open_protocol_exclusive::<Input>(keyboard_handle)
            .map_err(|_| InputError::Keyboard)?;

        let mut pointers = Vec::new();
        if let Ok(handles) = boot::find_handles::<Pointer>() {
            for handle in handles {
                if let Ok(p) = boot::open_protocol_exclusive::<Pointer>(handle) {
                    pointers.push(p);
                }
            }
        }
        let mut absolute = Vec::new();
        if let Ok(handles) = boot::find_handles::<AbsolutePointer>() {
            for handle in handles {
                if let Ok(p) = boot::open_protocol_exclusive::<AbsolutePointer>(handle) {
                    absolute.push(p);
                }
            }
        }

        let start = Point::new(screen.width as i32 / 2, screen.height as i32 / 2);
        Ok(Self {
            keyboard,
            pointers,
            absolute,
            screen,
            cursor: start,
            left_down: false,
            accum_x: 0.0,
            accum_y: 0.0,
        })
    }

    pub fn cursor(&self) -> Point {
        self.cursor
    }

    /// Number of opened relative and absolute pointer devices.
    pub fn pointer_counts(&self) -> (usize, usize) {
        (self.pointers.len(), self.absolute.len())
    }

    pub fn pointer(&self) -> PointerState {
        PointerState {
            position: self.cursor,
            left_down: self.left_down,
        }
    }

    /// Center the cursor without generating a click.
    pub fn set_cursor(&mut self, p: Point) {
        self.cursor = Point::new(
            p.x.clamp(0, self.screen.width.saturating_sub(1) as i32),
            p.y.clamp(0, self.screen.height.saturating_sub(1) as i32),
        );
    }

    /// Drain all pending keyboard and pointer events into `out`.
    pub fn poll(&mut self, out: &mut Vec<UiEvent>) {
        loop {
            match self.keyboard.read_key() {
                Ok(Some(k)) => {
                    if let Some(key) = map_key(k) {
                        out.push(UiEvent::Key(key));
                    }
                }
                _ => break,
            }
        }

        // Relative pointers.
        for p in self.pointers.iter_mut() {
            let Ok(Some(state)) = p.read_state() else {
                continue;
            };
            let left: bool = state.left_button.into();
            if state.relative_movement_x != 0 || state.relative_movement_y != 0 {
                // Scale raw mouse counts to the screen so the cursor can
                // traverse the full width in a comfortable sweep.
                let gain = (self.screen.width as f32 / 640.0).max(1.0);
                self.accum_x += state.relative_movement_x as f32 * gain;
                self.accum_y += state.relative_movement_y as f32 * gain;
                let dx = self.accum_x as i32;
                let dy = self.accum_y as i32;
                self.accum_x -= dx as f32;
                self.accum_y -= dy as f32;
                let new = Point::new(
                    (self.cursor.x + dx).clamp(0, self.screen.width.saturating_sub(1) as i32),
                    (self.cursor.y + dy).clamp(0, self.screen.height.saturating_sub(1) as i32),
                );
                if new != self.cursor {
                    self.cursor = new;
                    out.push(UiEvent::PointerMove { x: new.x, y: new.y });
                }
            }
            if left != self.left_down {
                self.left_down = left;
                out.push(UiEvent::PointerButton {
                    button: PointerButton::Left,
                    pressed: left,
                    x: self.cursor.x,
                    y: self.cursor.y,
                });
            }
        }

        // Absolute pointers (tablets, touchscreens, QEMU usb-tablet).
        for p in self.absolute.iter_mut() {
            let Ok(Some(state)) = p.read_state() else {
                continue;
            };
            let mode = p.mode();
            let span_x = mode
                .absolute_max_x
                .saturating_sub(mode.absolute_min_x)
                .max(1) as i64;
            let span_y = mode
                .absolute_max_y
                .saturating_sub(mode.absolute_min_y)
                .max(1) as i64;
            let rel_x = (state.current_x as i64 - mode.absolute_min_x as i64).clamp(0, span_x);
            let rel_y = (state.current_y as i64 - mode.absolute_min_y as i64).clamp(0, span_y);
            let x = ((rel_x * (self.screen.width.saturating_sub(1) as i64)) / span_x) as i32;
            let y = ((rel_y * (self.screen.height.saturating_sub(1) as i64)) / span_y) as i32;
            let new = Point::new(x, y);
            if new != self.cursor {
                self.cursor = new;
                out.push(UiEvent::PointerMove { x, y });
            }
            let left = state.active_buttons & 1 != 0;
            if left != self.left_down {
                self.left_down = left;
                out.push(UiEvent::PointerButton {
                    button: PointerButton::Left,
                    pressed: left,
                    x,
                    y,
                });
            }
        }
    }
}

fn map_key(key: UefiKey) -> Option<Key> {
    match key {
        UefiKey::Printable(ch) => {
            let c = char::from_u32(u16::from(ch) as u32)?;
            match c {
                '\r' | '\n' => Some(Key::Enter),
                '\u{1b}' => Some(Key::Escape),
                other => Some(Key::Character(other)),
            }
        }
        UefiKey::Special(scan) => match scan {
            ScanCode::UP => Some(Key::Up),
            ScanCode::DOWN => Some(Key::Down),
            ScanCode::LEFT => Some(Key::Left),
            ScanCode::RIGHT => Some(Key::Right),
            ScanCode::HOME => Some(Key::Home),
            ScanCode::END => Some(Key::End),
            ScanCode::PAGE_UP => Some(Key::PageUp),
            ScanCode::PAGE_DOWN => Some(Key::PageDown),
            _ => None,
        },
    }
}
