# Vader

**Vader** is a free, open-source Ventoy alternative written in Rust. It shows a
full-screen UEFI picker for ISO files stored on a USB drive and boots the
selected image as-is: no extraction, no renaming, no reformatting, and no GRUB
or external bootloader.

![Vader picker showing all test ISOs](docs/screenshots/picker.png)

*The picker discovering 12 Linux and Windows ISO files from NTFS volumes.*

## Features

- **Pure Rust** UEFI application (`no_std` + `alloc`) with no external
  bootloader binaries and no C helpers on the UEFI side.
- **Read-only NTFS** ISO discovery on every attached `BlockIO` volume. ISO
  files stay untouched in the root of the `VADER` partition, including files
  larger than 4 GiB.
- **Full-screen graphical picker** at the highest GOP resolution: JetBrains
  Mono, black background, white text, cyan hover/selection, keyboard and mouse
  support, scrolling, and flavor badges. Colors and font scale can be changed
  with an optional `vader.cfg` on the ESP (see [Theming](#theming)).
- **Diagnostics and boot log** (`D`): firmware, display, pointer, storage and
  configuration status plus the current session log, with every line also
  appended to `EFI/VADER/vader.log` on the ESP (see
  [Diagnostics and boot log](#diagnostics-and-boot-log)).
- **Linux boot** by loading the kernel from the ISO, exposing the ISO's NTFS
  extents through device-mapper, and appending distro-specific setup files to
  the initrd. Proxmox VE and Alpine Linux images use an injected `rdinit`
  wrapper that attaches the ISO to a loop device; Alpine's `ntfs3` module is
  extracted from the ISO's SquashFS modloop. Debian live-boot images (such as
  GParted Live) get the mapping from a hook and boot with
  `live-media=/dev/mapper/vader`. When no specific profile matches, a generic
  guess profile reads GRUB/syslinux/extlinux configuration or common
  kernel/initrd names and boots with an injected `rdinit` and udev helpers.
- **Windows boot** by exposing the ISO as a virtual read-only El Torito
  CD-ROM, plus a pure-Rust WinPE helper that mounts the original ISO inside
  Windows Setup so `install.wim` / `install.esd` is visible to the installer.
- **FreeBSD boot** by exposing the ISO as a virtual read-only El Torito
  CD-ROM and adding a synthetic root file that points at the whole ISO, so
  FreeBSD's loader preloads it as an `md(4)` root disk without changing the
  ISO on NTFS.

A booted example:

![Fedora Workstation Live booted from an ISO on NTFS](docs/screenshots/fedora-live.png)

## Supported media

| Family | Images exercised during development |
| --- | --- |
| Ubuntu / elementary OS (casper) | Ubuntu 22.04.5, 24.04.4, 26.04.1; elementary OS 8.1; Rescuezilla 2.6.2 |
| Arch Linux (archiso) | Arch Linux 2026.12.01 |
| SystemRescue (archiso) | SystemRescue 13.04 amd64 |
| Alpine Linux standard install (mkinitfs) | Alpine Linux 3.25.1 standard x86_64 |
| Fedora / openSUSE live (dracut) | Fedora Workstation Live 45-1.4; openSUSE Tumbleweed GNOME Live Snapshot20261229 |
| CentOS Stream installer (anaconda) | CentOS Stream 9, CentOS Stream 10 |
| Debian installer | Debian 12.0.0 netinst, 13.8.0 netinst |
| Kali Linux installer (simple-cdd) | Kali Linux 2026.4 installer amd64 |
| Debian live (live-boot) | GParted Live 1.8.1-6 amd64; Clonezilla Live 3.3.5-12 amd64 |
| Proxmox VE installer | Proxmox VE 9.3-1 |
| FreeBSD install (virtual CD-ROM + `md(4)` root) | FreeBSD 15.2-RELEASE amd64 bootonly |
| Generic guess fallback | NixOS 26.11.3996 graphical amd64; Void Linux 20250202 base x86_64; Slax 2026.13 64bit; Pop!_OS 26.04 amd64; MX Linux 25.4 Fluxbox x64; repacked GParted Live 1.8.1-6 |
| Windows (virtual CD-ROM + WinPE helper) | Windows 8.1, Windows 10 22H2, Windows 11 |

## Requirements

- An x86_64 UEFI machine (or QEMU/OVMF) and a USB drive.
- **Secure Boot disabled** (or the Vader image enrolled as trusted): Vader is
  an unsigned UEFI application.
- For building on Linux:
  - Rust 1.85 or newer, with targets `x86_64-unknown-uefi` and
    `x86_64-pc-windows-gnu`.
  - `gcc-mingw-w64-x86-64` to link the WinPE helper.
- For USB preparation: `parted`, `dosfstools`, `ntfs-3g`, `util-linux`.
- For QEMU testing: `qemu-system-x86`, `ovmf`, Python 3.

On Debian/Ubuntu:

```bash
rustup target add x86_64-unknown-uefi x86_64-pc-windows-gnu
sudo apt install gcc-mingw-w64-x86-64 parted dosfstools ntfs-3g \
  qemu-system-x86 ovmf python3
```

## Quick start: bootable USB drive

> **Warning:** `format-usb.sh` erases the entire target device. Double-check
> the device path before running it.

1. Prepare the drive (GPT: 1 GiB FAT32 ESP `VADERESP` + remainder NTFS
   `VADER`):

   ```bash
   sudo ./scripts/format-usb.sh /dev/sdX
   ```

2. Copy Vader and ISO files onto the drive. The script builds both the UEFI
   application and the WinPE helper, keeps existing files, and copies ISOs
   into the root of the NTFS partition:

   ```bash
   ./scripts/deploy-usb.sh /dev/sdX --from-dir ~/Downloads
   # or pick individual files:
   ./scripts/deploy-usb.sh /dev/sdX \
     --iso ~/Downloads/ubuntu-24.04.4-desktop-amd64.iso \
     --iso ~/Downloads/Win10_22H2_Russian_x64v1.iso
   ```

   To refresh an already prepared drive without copying ISOs:

   ```bash
   ./scripts/deploy-usb.sh /dev/sdX
   ```

3. Boot the target machine from the USB drive in **UEFI mode** with Secure
   Boot disabled. Use Up/Down and Enter, or the mouse, to boot an ISO; Esc
   reboots the machine.

### USB layout

```text
/dev/sdX
├── p1  FAT32  VADERESP  (ESP)
│   └── EFI/BOOT/BOOTX64.EFI
│       EFI/VADER/vader-winpe.exe, EFI/VADER/winpe.cfg
│       EFI/VADER/vader.cfg     (optional theme configuration)
│       EFI/VADER/vader.log     (created by Vader: persistent boot log)
└── p2  NTFS   VADER     (data partition)
    ├── *.iso            (ISO files in the root)
    └── Autounattend.xml
```

The ISO files are never rewritten. `Autounattend.xml` stays on the NTFS
partition because Windows Setup only auto-discovers it at the root of the boot
media. It locates the ESP by volume GUID with `mountvol` and runs the helper
from `EFI/VADER/vader-winpe.exe`.

## Theming

Vader reads its colors and font scale from `EFI/VADER/vader.cfg` on the ESP.
The file is optional; without it the default black/white/cyan theme is used.
The format is INI-like: an optional `[theme]` section, one `key = value`
assignment per line, and full-line comments starting with `#` or `;`. Colors
are written as `#RRGGBB` or `#RRGGBBAA` (alpha `00`–`FF`; `0x` is also
accepted). `font_scale` multiplies every font size and accepts values from
`0.5` to `2.0` (default `1.0`); margins, padding and corner radii still follow
the screen resolution.

Invalid values and unknown keys are ignored with a warning while the
remaining valid settings still apply. Warnings are written to `vader.log` and
listed on the diagnostics screen.

Monochrome example — white background and panel, black text, black selection
with white text, and a black Boot button with white text:

```ini
# Monochrome Vader theme
[theme]
background = #FFFFFF
panel = #FFFFFF
panel_border = #000000
text = #000000
text_muted = #444444
text_dim = #666666
accent = #000000
accent_bright = #000000
accent_pressed = #333333
selection_bg = #000000
selection_text = #FFFFFF
selection_badge_bg = #FFFFFF
selection_badge_text = #000000
hover_bg = #E6E6E6
on_accent = #FFFFFF
badge_border = #00000066
badge_text = #000000
scroll_track = #00000022
scroll_thumb = #000000
font_scale = 1.0
```

![Vader picker with the monochrome theme at 1024x768](docs/screenshots/picker-monochrome.png)

*The monochrome configuration above rendered at 1024x768.*

Dark gray and orange example — dark slate background and panel, warm light
text, orange accents, and an amber selection highlight:

```ini
# Dark gray and orange Vader theme
[theme]
background = #17191D
panel = #202329
panel_border = #3A3F49
text = #F0F2F5
text_muted = #B3BAC4
text_dim = #7A838F
accent = #FF7A1A
accent_bright = #FFA44D
accent_pressed = #CC5D0A
selection_bg = #FF7A1A26
selection_text = #FFA44D
selection_secondary = #F2F4F7
selection_badge_bg = #FFA44D
selection_badge_text = #1A1410
hover_bg = #FF7A1A14
divider = #FFFFFF1F
on_accent = #1A1410
badge_border = #FFA44D66
badge_text = #FFA44D
scroll_track = #FFFFFF1A
scroll_thumb = #FF7A1A
font_scale = 1.0
```

![Vader picker with the dark gray and orange theme at 1024x768](docs/screenshots/picker-dark-orange.png)

*The dark gray and orange configuration above rendered at 1024x768.*

| Key | Effect |
| --- | --- |
| `background` | Full-screen backdrop. |
| `panel`, `panel_border` | Panel fill and rounded outline. |
| `text`, `text_muted`, `text_dim` | Primary, secondary and low-emphasis text. |
| `accent`, `accent_bright`, `accent_pressed` | Hover text/outline, brand accent, active scrollbar thumb, pressed button and flavor badge fill. |
| `selection_bg` | Selected row fill. |
| `selection_text`, `selection_secondary` | Selected row file name/index and size text. When `selection_text` is set without `selection_secondary`, both use the same color. |
| `selection_badge_bg`, `selection_badge_text` | Flavor badge fill and label on the selected row. When omitted, they follow `accent_bright` and `on_accent`. |
| `hover_bg` | Hovered row fill. |
| `on_accent` | Text on unselected/hovered flavor badges and the Boot button. |
| `scroll_track`, `scroll_thumb` | Scrollbar track and inactive thumb. |
| `divider`, `badge_border`, `badge_text` | Accepted for completeness; the current UI has no divider lines or neutral badges. |
| `font_scale` | Global font-size multiplier (`0.5`–`2.0`). |

`selection_badge_bg` and `selection_badge_text` affect only the flavor badge
on the selected row, so its pill stays readable when `selection_bg` matches
the normal badge fill. Existing themes that set only `accent_bright` and
`on_accent` keep their previous appearance.

If `vader.cfg` is absent, Vader logs that it is using the default theme. The
optional settings are parsed at startup on every boot.

## Diagnostics and boot log

Press `D` (or `д` on a Russian keyboard layout) at the picker or on a
boot-failure notice to open the diagnostics screen. It shows the firmware
vendor and revision, display resolution, pointer counts, storage discovery
totals, `Autounattend.xml` status, loaded theme status, ESP file presence and
the current session's boot log. Scroll with Up/Down, PageUp/PageDown or
Home/End; Enter, Esc or `D` returns to the picker. Press `I` (`ш`) to open the
small input diagnostics notice with pointer counts and cursor position.

![Vader diagnostics screen showing status and boot log at 1024x768](docs/screenshots/diagnostics.png)

*Diagnostics screen (`D`) with the current session boot log at 1024x768.*

Each log line is timestamped with the firmware clock and appended to
`EFI/VADER/vader.log` on the ESP, and is also mirrored to QEMU's debug console
(port `0xe9`, captured in `debugcon.log` by `tools/qemu.py`). The persistent
file is capped at 32 KiB: when it overflows, the oldest complete lines are
discarded first. Startup logs firmware, display, input, storage discovery,
theme configuration and configuration warnings. A boot logs the selected ISO,
NTFS volume and extents, ISO filesystem features, detected boot profile or
Windows path, virtual-CD and WinPE stages, kernel/initrd loading, and the
final firmware load/start steps or the failure message shown in the UI.

## QEMU/OVMF testing

Build the UEFI application and prepare a raw USB image with a test ISO:

```bash
./scripts/build-uefi.sh
./scripts/make-usb-image.sh --image target/usb-test.img --size 8G \
  --iso ~/Downloads/ubuntu-24.04.4-desktop-amd64.iso
./scripts/update-usb-image.sh target/usb-test.img
```

Start headless QEMU, capture a screenshot, send keys, and stop it:

```bash
python3 tools/qemu.py start --usb-image target/usb-test.img \
  --mem 4096 --resolution 1024x768
python3 tools/qemu.py shot /tmp/picker.png
python3 tools/qemu.py key Down Enter
python3 tools/qemu.py stop
```

- Add `--display gtk` to watch the VM in a window.
- `--resolution 1024x768` selects OVMF's cirrus adapter; without it OVMF's
  stdvga adapter exposes its largest VBE mode.
- Windows images need `--mem 4096` (or more) and must be started with
  `--usb-image` so the drive is attached as removable USB storage.
- Windows 7 needs a pre-2025 OVMF build. OVMF 2025.11 fails before Windows
  starts (`BlInitializeLibrary failed 0xc0000225`), including when the ISO is
  attached directly to QEMU as a CD-ROM, so this is an upstream firmware
  regression rather than a Vader issue. Windows 7 Setup reaches the language
  screen through Vader with OVMF 2024.02:

  ```bash
  python3 tools/qemu.py start --usb-image target/usb-win7.img --mem 2048 \
    --vga std \
    --ovmf-code /path/to/OVMF_CODE_4M.fd \
    --ovmf-vars /path/to/OVMF_VARS_4M.fd
  ```
- `--data IMAGE` or `--extra ...` attaches additional disk images. The
  all-distros picker screenshot above was captured by booting from one test
  image and attaching the other prepared test images as extra `virtio-blk-pci`
  drives.
- QEMU state, including `debugcon.log` and `ovmf-debug.log`, lives in
  `/tmp/vader-qemu` (override with `--state` or `VADER_QEMU_STATE`).

## How it works

- **Discovery** (`vader-ntfs`, `vader-iso`, `crates/vader/src/volume.rs`):
  Vader reads NTFS directly through UEFI `BlockIO`—it does not depend on a
  firmware NTFS driver—and lists `*.iso` entries in the root directory.
- **Linux boot** (`vader-boot`, `crates/vader/src/loader.rs`): Vader builds a
  device-mapper linear table from the ISO file's NTFS extents, exposes the
  initrd through `EFI_LOAD_FILE2_PROTOCOL`, and starts the kernel with an
  injected `newc` cpio archive. Profiles cover casper live images, Arch Linux
  and SystemRescue archiso media, Alpine Linux standard install media, Fedora
  and openSUSE dracut live images, Anaconda installer media, the Debian installer, Kali's
  simple-cdd installer, Debian live-boot images, and Proxmox VE. For Debian
  live-boot images (for example GParted Live), the
  initrd already contains `dmsetup` and `dm-mod`; a hook
  sourced by `live-boot` creates the `vader` mapping, and the command line
  names it explicitly with `live-media=/dev/mapper/vader` because live-boot's
  automatic scan skips `dm-*` devices.
  Proxmox VE's initrd has no `dmsetup`, so Vader instead boots it with
  `rdinit=/vader-init`: the wrapper mounts the NTFS volume read-only using the
  initrd's `ntfs3` (or `ntfs`) module, attaches the selected ISO to
  `/dev/loop0`, adds loop devices to Proxmox's own ISO scan, and executes the
  original `/init`. Alpine Linux's initrd ships no `ntfs3` module, so Vader
  reads the minimal read-only SquashFS implementation in `vader-boot` to
  extract `ntfs3.ko` from the ISO's `modloop-lts`, injects it with an
  `rdinit=/vader-init` wrapper, loads the storage drivers, attaches the ISO to
  `/dev/loop0`, and then runs Alpine's original `/init`.
  When no explicit profile matches, the generic guess profile looks for GRUB,
  syslinux/isolinux, or extlinux configuration (following syslinux `include`
  files) to recover kernel/initrd paths and the ISO's own kernel command line,
  falling back to common `vmlinuz`/`initrd`/`initramfs` naming conventions. It
  injects `rdinit=/vader-init` together with udev/device-mapper helpers. The
  wrapper tries the initrd's `ntfs3`/`ntfs` driver and `losetup` to attach the
  ISO as `/dev/loop0`; if those are unavailable it executes the original
  `/init`, leaving the udev helper to create `/dev/mapper/vader`.
- **Windows boot** (`crates/vader/src/win.rs`, `vader-winpe`): Vader exposes
  the ISO as a virtual SATA CD-ROM (`BlockIO` + `DiskIO`), lets the firmware
  create the El Torito filesystem, substitutes the ISO's
  `efisys_noprompt.bin` so Windows does not wait for a hidden keypress, and
  starts the boot image with `LoadImage` / `StartImage`. Inside WinPE,
  `Autounattend.xml` locates the ESP and runs the pure-Rust helper from
  `EFI/VADER/vader-winpe.exe`; the helper attaches the original ISO with
  `OpenVirtualDisk` / `AttachVirtualDisk` and locates the Windows media.
- **FreeBSD boot** (`crates/vader/src/win.rs`, `crates/vader-iso`): FreeBSD's
  El Torito boot loader reads the virtual CD through the firmware, but the
  FreeBSD kernel cannot see that synthetic drive. Vader therefore adds a
  synthetic `/v` file entry to the ISO's root directory in the virtual
  overlay; that entry points at the whole ISO image. The overlay also rewrites
  `/boot/loader.conf` so `loader.efi` preloads `/v` as an `md_image` and the
  kernel mounts `cd9660:/dev/md0` as root. The ISO on NTFS is never modified.

## Limitations

- x86_64 UEFI only; legacy BIOS/CSM boot is not supported.
- Vader is unsigned; Secure Boot must be disabled or configured to trust it.
  Hardware checks such as Windows 11's TPM 2.0 / Secure Boot requirements are
  not bypassed.
- Only ISO files stored in the root of NTFS volumes are discovered. Compressed
  or encrypted NTFS files are not supported.
- On a standard removable USB stick, Windows 8.1 WinPE exposes only the first
  partition, so the NTFS partition holding the ISO is not visible for a full
  Windows 8.1 installation. Windows 10 1703+ and Windows 11 do not have this
  limitation.
- Windows 7 Setup does not boot with OVMF 2025.11 (`BlInitializeLibrary
  failed 0xc0000225`) because of an upstream OVMF regression that also occurs
  with a direct QEMU CD-ROM. Use an older OVMF (verified with 2024.02) for
  Windows 7.
- Windows 7 is not a supported real-hardware installation target. On physical
  Insyde firmware it can hang at the `Starting Windows` screen, and its WinPE
  3.0 cannot attach ISO files with `OpenVirtualDisk` / `AttachVirtualDisk`
  (ISO mounting through these APIs requires Windows 8 or newer).
- Generic Linux fallback support is best-effort. It relies on the ISO's own
  bootloader command line to locate the root filesystem. For Slax and MX
  Linux/antiX it adds `from=<iso>` or `fromiso=<iso>` so their initramfs can
  mount the selected image from the NTFS partition. Other images require either
  an initrd with `ntfs3`/`ntfs` and `losetup`, or a udev-based initrd with
  `dmsetup` and `dm-mod`. It is verified with NixOS 26.11.3996 graphical amd64
  (systemd/udev initrd; reaches the GNOME installer), Void Linux 20250202 base
  (dracut initrd; reaches the login prompt), Slax 2026.13 64bit (Linux Live Kit
  initrd; reaches the language selection screen), Pop!_OS 26.04 amd64 (dracut
  live initrd; reaches the installer language selection screen), MX Linux 25.4
  Fluxbox x64 (antiX initrd with `ntfs-3g`; reaches the Fluxbox live desktop),
  and a GParted Live 1.8.1-6 image repacked with its kernel/initrd under
  `/custom` and a GRUB configuration (reaching the live system's package
  configuration screen). An ISO with neither a recognised profile, usable
  bootloader configuration/common paths, nor one of those mechanisms is
  reported as unsupported.
- The Debian live-boot profile requires an initrd that ships `dmsetup` and the
  `dm-mod` module (verified with GParted Live 1.8.1-6 amd64 and Clonezilla Live
  3.3.5-12 amd64). GParted Live and Clonezilla Live use their own interactive
  keymap, language, and start-mode screens before their main interface; answer
  them just as when booting from CD/USB.
- The Proxmox VE profile requires an initrd that ships the `ntfs3` or `ntfs`
  kernel module (verified with Proxmox VE 9.3-1). With QEMU's `cirrus` VGA,
  Proxmox's graphical installer can fail in Xorg (`ScreenInit failed`); use
  QEMU's default `std` VGA for Proxmox testing.
- The Alpine Linux standard profile is verified with Alpine 3.25.1 and requires
  the ISO layout with `/boot/modloop-lts` (XZ-compressed SquashFS) containing
  `ntfs3.ko` for the matching `lts` kernel.
- The SystemRescue profile is verified with SystemRescue 13.04 amd64. It loads
  the main `sysresccd.img` initrd; the separate Intel/AMD CPU microcode initrds
  are not loaded.
- The FreeBSD profile is verified with FreeBSD 15.2-RELEASE amd64 bootonly.
  The whole ISO is preloaded into RAM as the `md(4)` root disk, so booting
  requires at least the ISO size in free RAM and an additional copying delay
  proportional to the ISO size. It relies on Rock Ridge and `/boot/loader.conf`
  and currently supports ISO images up to 4 GiB.

## Workspace

| Crate | Purpose |
| --- | --- |
| `vader-ui-core` | Geometry, colors, input events, theme metrics |
| `vader-ui-text` | JetBrains Mono loading, glyph rasterization, text cache |
| `vader-ui` | Software canvas, rounded shapes, notice view, ISO picker |
| `vader-ui-sim` | Host renderer and PNG preview generator |
| `vader-ui-uefi` | GOP framebuffer, keyboard/mouse polling, timer backend |
| `vader-ntfs` | Read-only NTFS reader (MFT, attributes, indexes, data runs) |
| `vader-iso` | ISO 9660 / Rock Ridge / Joliet / UDF reader |
| `vader-boot` | Host-testable boot planning, device-mapper tables, cpio, Debian setup |
| `vader` | UEFI boot manager application and Windows/FreeBSD virtual CD-ROM |
| `vader-winpe` | Pure-Rust Windows helper that mounts the ISO inside WinPE |

Other directories:

- `scripts/` — build, format, deploy, and raw USB image helpers.
- `tools/qemu.py` — QEMU/OVMF test driver with QMP screenshots and input.
- `assets/fonts/` — JetBrains Mono Regular (SIL OFL 1.1).
- `assets/winpe/` — Windows unattended setup and config templates.

## Development

```bash
cargo fmt --check
cargo test
./scripts/build-uefi.sh
./scripts/build-winpe.sh
```

Render a host preview of the picker without booting a VM:

```bash
cargo run -p vader-ui-sim -- \
  --iso-dir ~/Downloads --width 1920 --height 1080 --out preview.png
cargo run -p vader-ui-sim -- \
  --config esp/EFI/VADER/vader.cfg --width 1024 --height 768 --out preview.png
```

`cargo test` runs the host-testable workspace crates; the `vader` UEFI binary
and `vader-winpe` helper are built by the commands above for their respective
targets. GitHub Actions runs formatting, host tests, and both target builds.

## License

Vader is licensed under the [MIT License](LICENSE).
JetBrains Mono is licensed under the SIL Open Font License 1.1; see
`assets/fonts/OFL.txt`.
