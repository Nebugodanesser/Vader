//! Load the optional theme configuration from `EFI/VADER/vader.cfg`.

use alloc::format;
use alloc::string::String;

use vader_ui_core::{parse_theme_config, Theme};

use crate::{esp, log};

/// Theme configuration file on the ESP.
pub const CONFIG_PATH: &str = "\\EFI\\VADER\\vader.cfg";

/// Outcome of loading `vader.cfg`, shown on the diagnostics screen.
#[derive(Clone, Debug)]
pub struct LoadInfo {
    pub found: bool,
    pub applied: usize,
    pub warnings: usize,
    pub read_error: Option<String>,
}

impl LoadInfo {
    pub fn summary(&self) -> String {
        if let Some(err) = &self.read_error {
            return format!("vader.cfg unreadable ({err})");
        }
        if !self.found {
            return String::from("default theme (vader.cfg not found)");
        }
        if self.warnings == 0 {
            format!(
                "vader.cfg applied {} setting{}",
                self.applied,
                if self.applied == 1 { "" } else { "s" }
            )
        } else {
            format!(
                "vader.cfg applied {} setting(s), {} warning(s)",
                self.applied, self.warnings
            )
        }
    }
}

/// Read and apply `vader.cfg`, returning the effective theme and its status.
pub fn load() -> (Theme, LoadInfo) {
    let base = Theme::vader();
    let bytes = match esp::read_file(CONFIG_PATH) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            let info = LoadInfo {
                found: false,
                applied: 0,
                warnings: 0,
                read_error: None,
            };
            log::line("config: vader.cfg not found, using the default theme");
            return (base, info);
        }
        Err(err) => {
            let info = LoadInfo {
                found: false,
                applied: 0,
                warnings: 0,
                read_error: Some(err.clone()),
            };
            log::line(&format!(
                "config: cannot read vader.cfg ({err}); using the default theme"
            ));
            return (base, info);
        }
    };

    let text = match core::str::from_utf8(&bytes) {
        Ok(text) => text,
        Err(_) => {
            log::line("config: vader.cfg is not valid UTF-8; using the default theme");
            return (
                base,
                LoadInfo {
                    found: true,
                    applied: 0,
                    warnings: 1,
                    read_error: None,
                },
            );
        }
    };
    let parsed = parse_theme_config(text, base);
    for warning in &parsed.warnings {
        log::line(&format!("config: {warning}"));
    }
    let info = LoadInfo {
        found: true,
        applied: parsed.applied,
        warnings: parsed.warnings.len(),
        read_error: None,
    };
    log::line(&format!(
        "config: vader.cfg loaded ({} setting(s), {} warning(s), font_scale {:.2})",
        parsed.applied,
        parsed.warnings.len(),
        parsed.theme.font_scale
    ));
    (parsed.theme, info)
}
