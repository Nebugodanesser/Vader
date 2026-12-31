//! Keyboard, relative mouse and absolute pointer input for UEFI.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::result::Result;
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol};
use uefi::proto::console::pointer::{AbsolutePointer, AbsolutePointerMode, Pointer};
use uefi::proto::console::text::{Input, Key as UefiKey, ScanCode};
use uefi::proto::device_path::text::{AllowShortcuts, DisplayOnly};
use uefi::proto::device_path::DevicePath;
use uefi::proto::ProtocolPointer;
use uefi::Handle;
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

/// A relative pointer plus the screen-scaled gain for its reported counts.
struct RelativeSlot {
    proto: ScopedProtocol<Pointer>,
    gain_x: f32,
    gain_y: f32,
    touchpad: bool,
    path: String,
}

/// Return the textual device path, or an empty string when it is unavailable.
fn device_path_text(handle: Handle) -> String {
    let Some(path) = open_shared::<DevicePath>(handle) else {
        return String::new();
    };
    match path.to_string16(DisplayOnly(true), AllowShortcuts(true)) {
        Ok(text) => format!("{text}"),
        Err(_) => String::new(),
    }
}

/// Classify a relative pointer. Touchpads often expose no protocol that a
/// mouse does not, so fall back to the device path: built-in touchpads are
/// usually PS/2 or I2C HID devices, while external mice are USB.
fn path_looks_like_touchpad(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.contains("touchpad") || lower.contains("touch pad") {
        return true;
    }
    !lower.is_empty() && !lower.contains("usb")
}

fn pointer_is_touchpad(handle: Handle, path: &str) -> bool {
    supports::<AbsolutePointer>(handle) || path_looks_like_touchpad(path)
}

/// Pointer `ResolutionX`/`ResolutionY` are counts per millimetre. Console
/// splitters (including EDK2's) normalise every physical pointer to a virtual
/// resolution of 65536 counts/mm, so raw deltas arrive scaled to that unit:
/// a small touchpad movement is reported as tens of thousands of counts.
/// Treating those counts as pixels launched the cursor across the whole
/// screen. Convert them back to millimetres and multiply by a comfortable
/// pointer speed instead.
fn relative_axis_gain(resolution: u64, px_per_mm: f32) -> f32 {
    px_per_mm / resolution.max(1) as f32
}

/// Touchpads cover a smaller physical surface than mice, so give them a
/// higher multiplier while keeping the mouse speed at the comfortable 1x.
const TOUCHPAD_SPEED: f32 = 2.5;

/// Target pointer speed: about one screen height per 90 mm of physical
/// movement, scaled down for lower-resolution displays.
fn pointer_px_per_mm(screen_height: u32, touchpad: bool) -> f32 {
    let base = (screen_height as f32 / 90.0).max(4.0);
    if touchpad {
        base * TOUCHPAD_SPEED
    } else {
        base
    }
}

impl RelativeSlot {
    fn new(proto: ScopedProtocol<Pointer>, screen: Size, touchpad: bool, path: String) -> Self {
        let mode = *proto.mode();
        let px_per_mm = pointer_px_per_mm(screen.height, touchpad);
        // Some firmware leaves Resolution zero. Fall back to the classic
        // screen-scaled mouse gain so movement still works.
        let speed = if touchpad { TOUCHPAD_SPEED } else { 1.0 };
        let fallback = (screen.width as f32 / 640.0).max(1.0) * speed;
        let gain_x = if mode.resolution_x > 0 {
            relative_axis_gain(mode.resolution_x, px_per_mm)
        } else {
            fallback
        };
        let gain_y = if mode.resolution_y > 0 {
            relative_axis_gain(mode.resolution_y, px_per_mm)
        } else {
            fallback
        };
        Self {
            proto,
            gain_x,
            gain_y,
            touchpad,
            path,
        }
    }
}

/// An absolute pointer plus the last raw state it reported.
struct AbsoluteSlot {
    proto: ScopedProtocol<AbsolutePointer>,
    last: Option<(u64, u64, bool)>,
    min_x: u64,
    min_y: u64,
    max_x: u64,
    max_y: u64,
    usable: bool,
}

/// Some firmware advertises a degenerate absolute pointer (for example a
/// `0..1` range or an all-zero mode) on the console splitter handle. Mapping
/// that onto the screen only produces the screen edges, so ignore it and let
/// relative pointers move the cursor.
fn absolute_range_usable(mode: &AbsolutePointerMode) -> bool {
    mode.absolute_max_x.saturating_sub(mode.absolute_min_x) > 1
        && mode.absolute_max_y.saturating_sub(mode.absolute_min_y) > 1
}

impl AbsoluteSlot {
    fn new(proto: ScopedProtocol<AbsolutePointer>) -> Self {
        let mode = *proto.mode();
        let usable = absolute_range_usable(&mode);
        Self {
            proto,
            last: None,
            min_x: mode.absolute_min_x,
            min_y: mode.absolute_min_y,
            max_x: mode.absolute_max_x,
            max_y: mode.absolute_max_y,
            usable,
        }
    }
}

/// Polls after the last relative movement during which absolute pointer
/// positions are ignored. Firmware console splitters often expose the same
/// touchpad as both relative and absolute, and applying both jitters the
/// cursor; prefer relative motion, then let absolute devices take over when
/// the relative stream goes idle.
const ABSOLUTE_RELATIVE_GRACE_POLLS: u32 = 60;

/// All discovered human-interface devices plus cursor state.
pub struct InputDevices {
    keyboard: ScopedProtocol<Input>,
    pointers: Vec<RelativeSlot>,
    absolute: Vec<AbsoluteSlot>,
    screen: Size,
    cursor: Point,
    left_down: bool,
    /// Fractional accumulator for relative mouse scaling.
    accum_x: f32,
    accum_y: f32,
    /// Polls remaining during which absolute samples must not move the cursor.
    absolute_grace_polls: u32,
    /// Whether a relative pointer has ever produced non-zero movement.
    relative_seen: bool,
    /// First raw deltas for the persistent boot log.
    relative_samples: Vec<(i32, i32)>,
    /// First raw absolute samples for the persistent boot log.
    absolute_samples: Vec<(u64, u64)>,
    /// One-shot diagnostic messages for the persistent boot log.
    notices: Vec<String>,
    /// True when pointers come from the aggregated console splitter.
    splitter_pointers: bool,
}

impl InputDevices {
    /// Open the keyboard and every available relative/absolute pointer.
    pub fn new(screen: Size) -> Result<Self, InputError> {
        // Console input protocols must be opened shared: firmware often
        // exposes SimpleTextInput, SimplePointer and AbsolutePointer on the
        // same console handle, and an exclusive open of the keyboard can make
        // the pointer protocols unavailable or disconnect their drivers.
        let input_handles = boot::find_handles::<Input>().unwrap_or_default();
        // EDK2's console splitter aggregates every keyboard and pointer behind
        // one virtual handle that carries TextInput together with the pointer
        // protocols. Use it for the keyboard, but poll the physical pointers
        // below the splitter so a mouse and a touchpad can keep separate
        // speeds instead of being merged into one stream.
        let splitter = input_handles
            .iter()
            .copied()
            .find(|&handle| supports::<Pointer>(handle) || supports::<AbsolutePointer>(handle));
        let keyboard_handle = splitter
            .or_else(|| input_handles.first().copied())
            .ok_or(InputError::Keyboard)?;
        let keyboard = open_shared::<Input>(keyboard_handle).ok_or(InputError::Keyboard)?;

        let mut pointers = Vec::new();
        let mut absolute = Vec::new();
        let mut relative_handles = boot::find_handles::<Pointer>().unwrap_or_default();
        let mut absolute_handles = boot::find_handles::<AbsolutePointer>().unwrap_or_default();
        if let Some(handle) = splitter {
            relative_handles.retain(|&h| h != handle);
            absolute_handles.retain(|&h| h != handle);
        }
        let physical_rel = relative_handles.len();
        let physical_abs = absolute_handles.len();
        for handle in relative_handles {
            if let Some(mut p) = open_shared::<Pointer>(handle) {
                // Initialise the device before polling it. Some firmware
                // only starts reporting state after Reset.
                let _ = p.reset(false);
                let path = device_path_text(handle);
                let touchpad = pointer_is_touchpad(handle, &path);
                pointers.push(RelativeSlot::new(p, screen, touchpad, path));
            }
        }
        let relative_opened = pointers.len();
        for handle in absolute_handles {
            if let Some(mut p) = open_shared::<AbsolutePointer>(handle) {
                let _ = p.reset(false);
                absolute.push(AbsoluteSlot::new(p));
            }
        }
        let absolute_opened = absolute.len();
        // Some firmware only exposes pointers through the console splitter.
        let mut splitter_pointers = false;
        if pointers.is_empty() && absolute.is_empty() {
            if let Some(handle) = splitter {
                if let Some(mut p) = open_shared::<Pointer>(handle) {
                    let _ = p.reset(false);
                    pointers.push(RelativeSlot::new(p, screen, false, String::new()));
                    splitter_pointers = true;
                }
                if let Some(mut p) = open_shared::<AbsolutePointer>(handle) {
                    let _ = p.reset(false);
                    absolute.push(AbsoluteSlot::new(p));
                    splitter_pointers = true;
                }
            }
        }
        let discovery = format!(
            "pointer discovery: physical relative {physical_rel} (opened {relative_opened}), absolute {physical_abs} (opened {absolute_opened}); using {}",
            if splitter_pointers {
                "splitter"
            } else {
                "physical pointers"
            }
        );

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
            absolute_grace_polls: 0,
            relative_seen: false,
            relative_samples: Vec::new(),
            absolute_samples: Vec::new(),
            notices: alloc::vec![discovery],
            splitter_pointers,
        })
    }

    /// Take a one-shot input diagnostic message for `vader.log`.
    pub fn take_notice(&mut self) -> Option<String> {
        if self.notices.is_empty() {
            None
        } else {
            Some(self.notices.remove(0))
        }
    }

    pub fn cursor(&self) -> Point {
        self.cursor
    }

    /// Number of opened relative and absolute pointer devices.
    pub fn pointer_counts(&self) -> (usize, usize) {
        (self.pointers.len(), self.absolute.len())
    }

    /// Human-readable pointer modes for the persistent boot log.
    pub fn pointer_summary(&self) -> String {
        let mut summary = format!("relative {}", self.pointers.len());
        for (index, pointer) in self.pointers.iter().enumerate() {
            let mode = pointer.proto.mode();
            summary.push_str(&format!(
                " [{}: {} resolution {}x{}, gain {:.6}/{:.6}, path {}]",
                index,
                if pointer.touchpad {
                    "touchpad"
                } else {
                    "mouse"
                },
                mode.resolution_x,
                mode.resolution_y,
                pointer.gain_x,
                pointer.gain_y,
                if pointer.path.is_empty() {
                    "unknown"
                } else {
                    pointer.path.as_str()
                }
            ));
        }
        summary.push_str(&format!("; absolute {}", self.absolute.len()));
        for (index, slot) in self.absolute.iter().enumerate() {
            summary.push_str(&format!(
                " [{}: {}..{} x {}..{}, {}]",
                index,
                slot.min_x,
                slot.max_x,
                slot.min_y,
                slot.max_y,
                if slot.usable { "used" } else { "ignored" }
            ));
        }
        summary.push_str(if self.splitter_pointers {
            "; source splitter"
        } else {
            "; source physical"
        });
        summary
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
        let mut relative_moved = false;
        let mut first_delta = None;
        for p in self.pointers.iter_mut() {
            let Ok(Some(state)) = p.proto.read_state() else {
                continue;
            };
            let left: bool = state.left_button.into();
            if state.relative_movement_x != 0 || state.relative_movement_y != 0 {
                relative_moved = true;
                if first_delta.is_none() {
                    first_delta = Some((state.relative_movement_x, state.relative_movement_y));
                }
                if self.relative_samples.len() < 12 {
                    self.relative_samples
                        .push((state.relative_movement_x, state.relative_movement_y));
                    if self.relative_samples.len() == 12 {
                        let mut line = String::from("relative raw deltas:");
                        for &(dx, dy) in &self.relative_samples {
                            line.push_str(&format!(" {dx},{dy}"));
                        }
                        self.notices.push(line);
                    }
                }
                // Scale raw counts to the screen so a sweep across the input
                // surface maps comfortably to the display.
                self.accum_x += state.relative_movement_x as f32 * p.gain_x;
                self.accum_y += state.relative_movement_y as f32 * p.gain_y;
                let dx = self.accum_x as i32;
                let dy = self.accum_y as i32;
                self.accum_x -= dx as f32;
                self.accum_y -= dy as f32;
                let new = Point::new(
                    self.cursor
                        .x
                        .saturating_add(dx)
                        .clamp(0, self.screen.width.saturating_sub(1) as i32),
                    self.cursor
                        .y
                        .saturating_add(dy)
                        .clamp(0, self.screen.height.saturating_sub(1) as i32),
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

        if relative_moved {
            self.absolute_grace_polls = ABSOLUTE_RELATIVE_GRACE_POLLS;
            if !self.relative_seen {
                self.relative_seen = true;
                if let Some((dx, dy)) = first_delta {
                    self.notices.push(format!(
                        "relative pointer active (raw delta {dx},{dy}); preferring relative movement"
                    ));
                }
            }
        } else {
            self.absolute_grace_polls = self.absolute_grace_polls.saturating_sub(1);
        }

        // Absolute pointers (tablets, touchscreens, QEMU usb-tablet).
        // Firmware keeps reporting the last absolute state on every poll, so
        // only apply a sample when it actually changed. While a relative
        // pointer is moving, remember the absolute sample but do not let it
        // override the relative cursor position.
        let prefer_relative = self.absolute_grace_polls > 0;
        for slot in self.absolute.iter_mut() {
            if !slot.usable {
                continue;
            }
            let left = slot.proto.read_state().ok().flatten().map(|state| {
                let left = state.active_buttons & 1 != 0;
                (state.current_x, state.current_y, left)
            });
            let Some((raw_x, raw_y, left)) = left else {
                continue;
            };
            let sample = (raw_x, raw_y, left);
            if slot.last == Some(sample) {
                continue;
            }
            slot.last = Some(sample);
            if self.absolute_samples.len() < 8 {
                self.absolute_samples.push((raw_x, raw_y));
                if self.absolute_samples.len() == 8 {
                    let mut line = String::from("absolute raw samples:");
                    for &(x, y) in &self.absolute_samples {
                        line.push_str(&format!(" {x},{y}"));
                    }
                    self.notices.push(line);
                }
            }
            let (x, y) = if prefer_relative {
                (self.cursor.x, self.cursor.y)
            } else {
                let span_x = (slot.max_x - slot.min_x) as u128;
                let span_y = (slot.max_y - slot.min_y) as u128;
                let rel_x = raw_x.clamp(slot.min_x, slot.max_x) - slot.min_x;
                let rel_y = raw_y.clamp(slot.min_y, slot.max_y) - slot.min_y;
                (
                    ((rel_x as u128 * self.screen.width.saturating_sub(1) as u128) / span_x) as i32,
                    ((rel_y as u128 * self.screen.height.saturating_sub(1) as u128) / span_y)
                        as i32,
                )
            };
            if !prefer_relative && Point::new(x, y) != self.cursor {
                self.cursor = Point::new(x, y);
                out.push(UiEvent::PointerMove { x, y });
            }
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

fn supports<P: ProtocolPointer + ?Sized>(handle: Handle) -> bool {
    boot::test_protocol::<P>(OpenProtocolParams {
        handle,
        agent: boot::image_handle(),
        controller: None,
    })
    .unwrap_or(false)
}

fn open_shared<P: ProtocolPointer + ?Sized>(handle: Handle) -> Option<ScopedProtocol<P>> {
    // SAFETY: the protocol interface stays valid while the returned
    // ScopedProtocol is alive, and Vader only polls input state read-only.
    unsafe {
        boot::open_protocol::<P>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()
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
            ScanCode::ESCAPE => Some(Key::Escape),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_escape_special_key() {
        assert_eq!(
            map_key(UefiKey::Special(ScanCode::ESCAPE)),
            Some(Key::Escape)
        );
        assert_eq!(
            map_key(UefiKey::Printable('\u{1b}'.try_into().unwrap())),
            Some(Key::Escape)
        );
        assert_eq!(map_key(UefiKey::Special(ScanCode::UP)), Some(Key::Up));
        assert_eq!(
            map_key(UefiKey::Printable('d'.try_into().unwrap())),
            Some(Key::Character('d'))
        );
    }

    #[test]
    fn rejects_degenerate_absolute_pointer_ranges() {
        let mut mode = AbsolutePointerMode::default();
        assert!(!absolute_range_usable(&mode));
        mode.absolute_max_x = 1;
        mode.absolute_max_y = 1;
        assert!(!absolute_range_usable(&mode));
        mode.absolute_max_x = 0x7FFF;
        mode.absolute_max_y = 0x7FFF;
        assert!(absolute_range_usable(&mode));
    }

    #[test]
    fn scales_relative_counts_from_counts_per_mm() {
        let mouse_px_per_mm = pointer_px_per_mm(1080, false);
        assert!((mouse_px_per_mm - 12.0).abs() < 0.001);
        // ConSplitter virtual resolution: 65536 counts per millimetre.
        let gain = relative_axis_gain(65536, mouse_px_per_mm);
        assert!((gain - 12.0 / 65536.0).abs() < 1e-9);
        // An observed 8192-count touchpad step is 0.125 mm, i.e. 1.5 px.
        assert!((8192.0 * gain - 1.5).abs() < 0.01);
        // A pointer reporting 4 counts per millimetre gets 3 px per count.
        assert!((relative_axis_gain(4, mouse_px_per_mm) - 3.0).abs() < 0.001);
        // Touchpads get the separate 2.5x multiplier.
        let touchpad_px_per_mm = pointer_px_per_mm(1080, true);
        assert!((touchpad_px_per_mm - 30.0).abs() < 0.001);
    }

    #[test]
    fn classifies_touchpad_by_device_path() {
        assert!(!path_looks_like_touchpad(
            "PciRoot(0x0)/Pci(0x14,0x0)/Usb(0x1,0x0)"
        ));
        assert!(path_looks_like_touchpad(
            "PciRoot(0x0)/Pci(0x15,0x0)/Pci(0x0,0x0)"
        ));
        assert!(path_looks_like_touchpad("Acpi(PNP0F13,0)"));
        assert!(path_looks_like_touchpad(
            "PciRoot(0x0)/Pci(0x14,0x0)/USB(0x2,0x0)/TouchPad(0x0)"
        ));
        assert!(!path_looks_like_touchpad(""));
    }
}
