//! Vader UEFI application entry point.
//!
//! Draws the ISO picker using the reusable `vader-ui` toolkit through the
//! `vader-ui-uefi` Graphics Output / input backend.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::time::Duration;

use uefi::boot::{self, EventType, TimerTrigger, Tpl};
use uefi::prelude::*;
use uefi::runtime::{self, ResetType};
use vader_ui::{
    detect_flavor, render_notice, Canvas, DiagnosticsAction, DiagnosticsView, IsoEntry, IsoFlavor,
    Notice, Picker, PickerAction,
};
use vader_ui_core::{Key, Size, Theme, UiEvent};
use vader_ui_text::TextEngine;
use vader_ui_uefi::{GopRenderer, InputDevices};

mod config;
mod esp;
mod loader;
mod log;
mod volume;
mod win;

const JETBRAINS_MONO: &[u8] = include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf");
const ESP_BOOT_LOADER: &str = "\\EFI\\BOOT\\BOOTX64.EFI";
const ESP_WINPE_HELPER: &str = "\\EFI\\VADER\\vader-winpe.exe";
const ESP_WINPE_CONFIG: &str = "\\EFI\\VADER\\winpe.cfg";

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

fn present_word(present: bool) -> &'static str {
    if present {
        "present"
    } else {
        "missing"
    }
}

fn build_diagnostics(
    size: Size,
    input: &InputDevices,
    discovery: &volume::Discovery,
    theme_status: &config::LoadInfo,
) -> DiagnosticsView {
    let (relative, absolute) = input.pointer_counts();
    let vendor = uefi::system::firmware_vendor();
    let revision = uefi::system::firmware_revision();
    let summary = vec![
        format!("Firmware : {vendor} (rev 0x{revision:08X})"),
        format!("Display  : {}x{}", size.width, size.height),
        format!("Pointers : {relative} relative, {absolute} absolute"),
        format!(
            "Storage  : {} BlockIO, {} NTFS, {} ISO",
            discovery.block_devices,
            discovery.ntfs_volumes,
            discovery.isos.len()
        ),
        format!(
            "Windows  : Autounattend.xml {}",
            present_word(discovery.has_autounattend)
        ),
        format!("Theme    : {}", theme_status.summary()),
        format!(
            "ESP      : {}; BOOTX64.EFI {}, helper {}, winpe.cfg {}",
            esp::source(),
            present_word(esp::exists(ESP_BOOT_LOADER)),
            present_word(esp::exists(ESP_WINPE_HELPER)),
            present_word(esp::exists(ESP_WINPE_CONFIG))
        ),
        format!(
            "Files    : vader.cfg {}, vader.log {}",
            present_word(esp::exists(config::CONFIG_PATH)),
            if log::write_error() {
                String::from("write failed")
            } else {
                String::from(present_word(esp::exists(log::LOG_PATH)))
            }
        ),
    ];
    DiagnosticsView::new(summary, log::session_lines())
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
    log::line("Vader starting");
    let vendor = uefi::system::firmware_vendor();
    let revision = uefi::system::firmware_revision();
    log::line(&format!("firmware: {vendor} (rev 0x{revision:08X})"));
    let (theme, theme_status) = config::load();
    log::line(&format!("theme: font_scale {:.2}", theme.font_scale));

    let mut renderer = match GopRenderer::new() {
        Ok(r) => r,
        Err(err) => {
            log::line(&format!("display: no usable graphics output: {err:?}"));
            uefi::println!("Vader: no usable graphics output: {err:?}");
            return Err(uefi::Status::UNSUPPORTED.into());
        }
    };
    let size: Size = renderer.size();
    log::line(&format!("display: {}x{}", size.width, size.height));

    let mut text = match TextEngine::new(JETBRAINS_MONO) {
        Ok(t) => t,
        Err(_) => {
            log::line("font: embedded JetBrains Mono failed to parse");
            uefi::println!("Vader: embedded JetBrains Mono font failed to parse");
            return Err(uefi::Status::LOAD_ERROR.into());
        }
    };

    let mut input = match InputDevices::new(size) {
        Ok(i) => i,
        Err(_) => {
            log::line("input: keyboard input protocol is unavailable");
            uefi::println!("Vader: keyboard input protocol is unavailable");
            return Err(uefi::Status::DEVICE_ERROR.into());
        }
    };

    let (relative_pointers, absolute_pointers) = input.pointer_counts();
    log::line(&format!(
        "input: {relative_pointers} relative, {absolute_pointers} absolute pointer(s)"
    ));
    log::line(&format!("input: {}", input.pointer_summary()));
    log::debug_line(&format!(
        "vader: pointer devices: {relative_pointers} relative, {absolute_pointers} absolute"
    ));

    // Keep the catalog so the boot engine can map a picker index back to the
    // NTFS volume and MFT record of the selected ISO.
    let discovery = volume::discover();
    log::line(&format!(
        "storage: {} BlockIO handle(s), {} NTFS volume(s), {} ISO image(s)",
        discovery.block_devices,
        discovery.ntfs_volumes,
        discovery.isos.len()
    ));
    log::line(&format!(
        "storage: Autounattend.xml {}",
        present_word(discovery.has_autounattend)
    ));
    let catalog = &discovery.isos;
    let entries = catalog
        .iter()
        .map(|iso| IsoEntry::new(iso.name.clone(), iso.size))
        .collect::<Vec<_>>();
    let mut picker = Picker::new(entries);
    let mut canvas = Canvas::new(size);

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

    // UEFI requires NotifyTpl to be TPL_CALLBACK or TPL_NOTIFY; AMI firmware
    // rejects TPL_APPLICATION with EFI_INVALID_PARAMETER.
    // SAFETY: the timer event has no notify callback and never outlives boot
    // services; it is only waited on in the application loop.
    let timer = unsafe { boot::create_event(EventType::TIMER, Tpl::CALLBACK, None, None)? };
    boot::set_timer(&timer, TimerTrigger::Periodic(Duration::from_millis(16)))?;

    let mut notice: Option<NoticeData> = None;
    let mut diagnostics: Option<DiagnosticsView> = None;
    let mut now_ms: u64 = 0;
    let mut dirty = true;
    log::line("ui: picker ready");

    loop {
        let mut events = Vec::new();
        input.poll(&mut events);
        while let Some(note) = input.take_notice() {
            log::line(&format!("input: {note}"));
        }
        for e in &events {
            if let UiEvent::PointerMove { x, y } = e {
                log::debug_line(&format!("vader: pointer move {x},{y}"));
            }
            if let UiEvent::PointerButton { pressed, x, y, .. } = e {
                log::debug_line(&format!("vader: pointer button {pressed} {x},{y}"));
            }
        }
        if !events.is_empty() {
            dirty = true;
        }

        for event in events {
            if let Some(view) = diagnostics.as_mut() {
                if view.handle_event(event, size, &theme, &text) == DiagnosticsAction::Close {
                    diagnostics = None;
                }
                dirty = true;
                continue;
            }
            if notice.is_some() {
                match event {
                    UiEvent::Key(Key::Enter) | UiEvent::Key(Key::Escape) => {
                        notice = None;
                        dirty = true;
                    }
                    UiEvent::Key(Key::Character(ch)) if matches!(ch, 'd' | 'D' | 'в' | 'В') => {
                        diagnostics =
                            Some(build_diagnostics(size, &input, &discovery, &theme_status));
                        dirty = true;
                    }
                    _ => {}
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
                if matches!(ch, 'd' | 'D' | 'в' | 'В') {
                    diagnostics = Some(build_diagnostics(size, &input, &discovery, &theme_status));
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
                            IsoFlavor::Bsd => String::from("Copying the image to memory..."),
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
                                hint: String::from("Enter  Back    D  Diagnostics"),
                            });
                            dirty = true;
                        }
                    }
                }
                PickerAction::Reboot => {
                    log::line("ui: reboot requested");
                    runtime::reset(ResetType::COLD, Status::SUCCESS, None);
                }
            }
        }

        if dirty {
            if let Some(view) = &diagnostics {
                view.render(&mut canvas, size, &theme, &mut text);
            } else if let Some(data) = &notice {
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
