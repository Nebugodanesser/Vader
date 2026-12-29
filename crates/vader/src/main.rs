//! Vader UEFI application entry point.
//!
//! Draws the ISO picker using the reusable `vader-ui` toolkit through the
//! `vader-ui-uefi` Graphics Output / input backend.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use uefi::boot::{self, EventType, TimerTrigger, Tpl};
use uefi::prelude::*;
use uefi::runtime::{self, ResetType};
use vader_ui::{
    detect_flavor, render_notice, Canvas, IsoEntry, IsoFlavor, Notice, Picker, PickerAction,
};
use vader_ui_core::{Key, Size, Theme, UiEvent};
use vader_ui_text::TextEngine;
use vader_ui_uefi::{GopRenderer, InputDevices};

mod loader;
mod volume;
mod win;

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");

/// Owned strings for a full-screen notice panel.
struct NoticeData {
    title: String,
    body: String,
    detail: String,
    hint: String,
}

fn paint_notice(
    canvas: &mut Canvas,
    size: Size,
    theme: &Theme,
    text: &mut TextEngine,
    data: &NoticeData,
) {
    render_notice(
        canvas,
        size,
        theme,
        text,
        &Notice {
            title: &data.title,
            body: &data.body,
            detail: &data.detail,
            hint: &data.hint,
        },
    );
}

#[entry]
fn main() -> Status {
    if let Err(err) = uefi::helpers::init() {
        return err.status();
    }

    match run() {
        Ok(()) => Status::SUCCESS,
        Err(err) => err.status(),
    }
}

fn run() -> uefi::Result<()> {
    let mut renderer = match GopRenderer::new() {
        Ok(r) => r,
        Err(err) => {
            uefi::println!("Vader: no usable graphics output: {err:?}");
            return Err(uefi::Status::UNSUPPORTED.into());
        }
    };
    let size: Size = renderer.size();
    let theme = Theme::vader();

    let mut text = match TextEngine::new(JETBRAINS_MONO) {
        Ok(t) => t,
        Err(_) => {
            uefi::println!("Vader: embedded JetBrains Mono font failed to parse");
            return Err(uefi::Status::LOAD_ERROR.into());
        }
    };

    let mut input = match InputDevices::new(size) {
        Ok(i) => i,
        Err(_) => {
            uefi::println!("Vader: keyboard input protocol is unavailable");
            return Err(uefi::Status::DEVICE_ERROR.into());
        }
    };

    // Keep the catalog so the boot engine can map a picker index back to the
    // NTFS volume and MFT record of the selected ISO.
    let catalog = volume::discover_isos();
    let entries = catalog
        .iter()
        .map(|iso| IsoEntry::new(iso.name.clone(), iso.size))
        .collect::<Vec<_>>();
    let mut picker = Picker::new(entries);
    let mut canvas = Canvas::new(size);

    let (relative_pointers, absolute_pointers) = input.pointer_counts();
    win::debug_line(&format!(
        "vader: pointer devices: {relative_pointers} relative, {absolute_pointers} absolute"
    ));
    // Make the software cursor visible from the start when firmware exposes
    // at least one pointer protocol. Without this the picker only receives
    // its first PointerMove after the mouse is moved.
    if relative_pointers + absolute_pointers > 0 {
        let cursor = input.cursor();
        picker.handle_event(
            UiEvent::PointerMove {
                x: cursor.x,
                y: cursor.y,
            },
            0,
            size,
            &theme,
            &mut text,
        );
    }

    // SAFETY: the timer event has no notify callback and never outlives boot
    // services; it is only waited on in the application loop.
    let timer = unsafe { boot::create_event(EventType::TIMER, Tpl::APPLICATION, None, None)? };
    boot::set_timer(&timer, TimerTrigger::Periodic(Duration::from_millis(16)))?;

    let mut notice: Option<NoticeData> = None;
    let mut now_ms: u64 = 0;
    let mut dirty = true;

    loop {
        let mut events = Vec::new();
        input.poll(&mut events);
        for e in &events {
            if let UiEvent::PointerMove { x, y } = e {
                win::debug_line(&format!("vader: pointer move {x},{y}"));
            }
            if let UiEvent::PointerButton { pressed, x, y, .. } = e {
                win::debug_line(&format!("vader: pointer button {pressed} {x},{y}"));
            }
        }
        if !events.is_empty() {
            dirty = true;
        }

        for event in events {
            if notice.is_some() {
                if let UiEvent::Key(Key::Enter) | UiEvent::Key(Key::Escape) = event {
                    notice = None;
                }
                continue;
            }
            if let UiEvent::Key(Key::Character(ch)) = event {
                if matches!(ch, 'i' | 'I' | 'ш' | 'Ш') {
                    let (relative, absolute) = input.pointer_counts();
                    let cursor = input.cursor();
                    let detail = if relative + absolute == 0 {
                        String::from("Firmware exposes no UEFI pointer protocol")
                    } else {
                        format!("Cursor: {}, {}", cursor.x, cursor.y)
                    };
                    notice = Some(NoticeData {
                        title: String::from("Input diagnostics"),
                        body: format!("Pointers: {relative} relative, {absolute} absolute"),
                        detail,
                        hint: String::from("Enter  Back"),
                    });
                    dirty = true;
                    continue;
                }
            }
            match picker.handle_event(event, now_ms, size, &theme, &mut text) {
                PickerAction::None => {}
                PickerAction::Boot(index) => {
                    if let Some(iso) = catalog.get(index) {
                        let detail = match detect_flavor(&iso.name) {
                            IsoFlavor::Windows => {
                                String::from("Loading the Windows boot loader...")
                            }
                            IsoFlavor::Linux => String::from("Loading the kernel and initrd..."),
                            IsoFlavor::Other => String::from("Loading the boot loader..."),
                        };
                        let loading = NoticeData {
                            title: String::from("Starting boot"),
                            body: iso.name.clone(),
                            detail,
                            hint: String::new(),
                        };
                        paint_notice(&mut canvas, size, &theme, &mut text, &loading);
                        let _ = renderer.present(&canvas);
                        if let Err(message) = loader::boot_iso(iso) {
                            notice = Some(NoticeData {
                                title: String::from("Boot failed"),
                                body: iso.name.clone(),
                                detail: message,
                                hint: String::from("Enter  Back"),
                            });
                            dirty = true;
                        }
                    }
                }
                PickerAction::Reboot => {
                    runtime::reset(ResetType::COLD, Status::SUCCESS, None);
                }
            }
        }

        if dirty {
            if let Some(data) = &notice {
                paint_notice(&mut canvas, size, &theme, &mut text, data);
            } else {
                picker.render(&mut canvas, size, &theme, &mut text);
            }
            if renderer.present(&canvas).is_err() {
                return Err(uefi::Status::DEVICE_ERROR.into());
            }
            dirty = false;
        }

        now_ms = now_ms.saturating_add(16);
        let _ = boot::wait_for_event(core::slice::from_ref(&timer));
    }
}
