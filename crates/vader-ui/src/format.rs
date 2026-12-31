//! Formatting and classification helpers for ISO entries.

use alloc::format;
use alloc::string::{String, ToString};
use vader_ui_text::TextEngine;

/// Broad category shown as a badge in the picker.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum IsoFlavor {
    Windows,
    Linux,
    Bsd,
    Other,
}

impl IsoFlavor {
    /// Short uppercase badge label.
    pub const fn label(self) -> &'static str {
        match self {
            IsoFlavor::Windows => "WINDOWS",
            IsoFlavor::Linux => "LINUX",
            IsoFlavor::Bsd => "BSD",
            IsoFlavor::Other => "ISO",
        }
    }
}

/// Format `label` in uppercase for use as a badge.
pub fn flavor_label(flavor: IsoFlavor) -> &'static str {
    flavor.label()
}

/// Guess the operating-system family from an ISO file name.
pub fn detect_flavor(name: &str) -> IsoFlavor {
    let lower = name.to_lowercase();
    let file = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);

    if file.contains("windows")
        || file.starts_with("win")
        || file.contains("win10")
        || file.contains("win11")
    {
        return IsoFlavor::Windows;
    }

    if [
        "freebsd",
        "openbsd",
        "netbsd",
        "dragonfly",
        "pfSense",
        "opnsense",
    ]
    .iter()
    .any(|hint| file.contains(hint))
    {
        return IsoFlavor::Bsd;
    }

    const LINUX_HINTS: &[&str] = &[
        "ubuntu",
        "debian",
        "fedora",
        "centos",
        "elementary",
        "arch",
        "mint",
        "manjaro",
        "kali",
        "opensuse",
        "suse",
        "rocky",
        "alma",
        "rhel",
        "redhat",
        "linux",
        "gentoo",
        "void",
        "nixos",
        "tails",
        "kubuntu",
        "xubuntu",
        "lubuntu",
        "pop",
        "zorin",
        "slackware",
        "oracle",
        "alpine",
        "systemrescue",
        "endless",
        "mx",
        "antiX",
    ];
    if LINUX_HINTS.iter().any(|hint| file.contains(hint)) {
        return IsoFlavor::Linux;
    }
    IsoFlavor::Other
}

/// Human-readable file size using binary units.
pub fn format_size(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Truncate `text` with an ellipsis so it fits within `max_width` pixels.
pub fn truncate_text(text_engine: &TextEngine, text: &str, px: u32, max_width: i32) -> String {
    if max_width <= 0 {
        return String::new();
    }
    if text_engine.width(text, px) <= max_width {
        return text.to_string();
    }
    let ellipsis_width = text_engine.width("…", px);
    if ellipsis_width > max_width {
        return String::new();
    }
    let mut result = String::new();
    for ch in text.chars() {
        result.push(ch);
        if text_engine.width(&result, px) + ellipsis_width > max_width {
            result.pop();
            break;
        }
    }
    result.push('…');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(1024), "1 KiB");
        assert_eq!(format_size(773_849_088), "738.0 MiB");
        assert_eq!(format_size(5_835_063_296), "5.4 GiB");
        assert_eq!(format_size(15_996_157_952), "14.9 GiB");
    }

    #[test]
    fn detects_flavors() {
        assert_eq!(
            detect_flavor("Win10_22H2_Russian_x64v1.iso"),
            IsoFlavor::Windows
        );
        assert_eq!(
            detect_flavor("Windows11_Client_x64_ru-ru_26300_9457.iso"),
            IsoFlavor::Windows
        );
        assert_eq!(
            detect_flavor("en_windows_8.1_with_update_x64_dvd_6051480.iso"),
            IsoFlavor::Windows
        );
        assert_eq!(
            detect_flavor("ubuntu-24.04.4-desktop-amd64.iso"),
            IsoFlavor::Linux
        );
        assert_eq!(
            detect_flavor("Fedora-Workstation-Live-45-1.4.x86_64.iso"),
            IsoFlavor::Linux
        );
        assert_eq!(
            detect_flavor("elementaryos-8.1-stable-amd64.iso"),
            IsoFlavor::Linux
        );
        assert_eq!(
            detect_flavor("systemrescue-13.04-amd64.iso"),
            IsoFlavor::Linux
        );
        assert_eq!(
            detect_flavor("FreeBSD-15.2-RELEASE-amd64-bootonly.iso"),
            IsoFlavor::Bsd
        );
        assert_eq!(detect_flavor("mystery.iso"), IsoFlavor::Other);
    }
}
