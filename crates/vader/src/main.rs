//! Vader UEFI application entry point.
//!
//! Draws the ISO picker using the reusable `vader-ui` toolkit through the
//! `vader-ui-uefi` Graphics Output / input backend.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;

use uefi::boot::{self, EventType, TimerTrigger, Tpl};
use uefi::prelude::*;
use uefi::runtime::{self, ResetType};
use vader_ui::{render_notice, Canvas, IsoEntry, Notice, Picker, PickerAction};
use vader_ui_core::{Key, Size, Theme, UiEvent};
use vader_ui_text::TextEngine;
use vader_ui_uefi::{GopRenderer, InputDevices};

const INTER: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.otf");

/// Placeholder catalog until NTFS ISO discovery lands in milestone M3.
const SAMPLE_ISOS: [(&str, u64); 12] = [
    ("CentOS-Stream-10-latest-x86_64-dvd1.iso", 10_988_158_976),
    ("CentOS-Stream-9-latest-x86_64-dvd1.iso", 15_996_157_952),
    ("debian-12.0.0-amd64-netinst.iso", 773_849_088),
    ("debian-13.8.0-amd64-netinst.iso", 794_820_608),
    ("elementaryos-8.1-stable-amd64.20260219.iso", 3_335_405_568),
    (
        "en_windows_8.1_with_update_x64_dvd_6051480.iso",
        4_320_526_336,
    ),
    ("Fedora-Workstation-Live-45-1.4.x86_64.iso", 2_925_092_864),
    ("ubuntu-22.04.5-desktop-amd64.iso", 4_762_707_968),
    ("ubuntu-24.04.4-desktop-amd64.iso", 6_655_619_072),
    ("ubuntu-26.04.1-desktop-amd64.iso", 6_482_409_472),
    ("Win10_22H2_Russian_x64v1.iso", 5_835_063_296),
    ("Windows11_Client_x64_ru-ru_26300_9457.iso", 8_748_939_264),
];

fn load_entries() -> Vec<IsoEntry> {
    SAMPLE_ISOS
        .iter()
        .map(|(name, size)| IsoEntry::new(*name, *size))
        .collect()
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

    let mut text = match TextEngine::new(INTER) {
        Ok(t) => t,
        Err(_) => {
            uefi::println!("Vader: embedded Inter font failed to parse");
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

    let mut picker = Picker::new(load_entries());
    let mut canvas = Canvas::new(size);

    // SAFETY: the timer event has no notify callback and never outlives boot
    // services; it is only waited on in the application loop.
    let timer = unsafe { boot::create_event(EventType::TIMER, Tpl::APPLICATION, None, None)? };
    boot::set_timer(&timer, TimerTrigger::Periodic(Duration::from_millis(16)))?;

    let mut notice: Option<String> = None;
    let mut now_ms: u64 = 0;
    let mut dirty = true;

    loop {
        let mut events = Vec::new();
        input.poll(&mut events);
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
            match picker.handle_event(event, now_ms, size, &theme, &mut text) {
                PickerAction::None => {}
                PickerAction::Boot(index) => {
                    if let Some(entry) = picker.entries().get(index) {
                        notice = Some(entry.name.clone());
                    }
                }
                PickerAction::Reboot => {
                    runtime::reset(ResetType::COLD, Status::SUCCESS, None);
                }
            }
        }

        if dirty {
            if let Some(name) = &notice {
                render_notice(
                    &mut canvas,
                    size,
                    &theme,
                    &mut text,
                    &Notice {
                        title: "Boot requested",
                        body: name,
                        detail: "The pure-Rust boot engine is connected in the boot milestone.",
                        hint: "Enter  Back",
                    },
                );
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
