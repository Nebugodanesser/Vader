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
  support, scrolling, and flavor badges.
- **Linux boot** by loading the kernel from the ISO, exposing the ISO's NTFS
  extents through device-mapper, and appending distro-specific setup files to
  the initrd.
- **Windows boot** by exposing the ISO as a virtual read-only El Torito
  CD-ROM, plus a pure-Rust WinPE helper that mounts the original ISO inside
  Windows Setup so `install.wim` / `install.esd` is visible to the installer.

A booted example:

![Fedora Workstation Live booted from an ISO on NTFS](docs/screenshots/fedora-live.png)

## Supported media

| Family | Images exercised during development |
| --- | --- |
| Ubuntu / elementary OS (casper) | Ubuntu 22.04.5, 24.04.4, 26.04.1; elementary OS 8.1 |
| Fedora live (dracut) | Fedora Workstation Live 45-1.4 |
| CentOS Stream installer (anaconda) | CentOS Stream 9, CentOS Stream 10 |
| Debian installer | Debian 12.0.0 netinst, 13.8.0 netinst |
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
│   └── EFI/BOOT/BOOTX64.EFI, EFI/VADER/winpe.cfg,
│       EFI/VADER/vader-winpe.exe
└── p2  NTFS   VADER     (data partition)
    ├── *.iso            (ISO files in the root)
    └── Autounattend.xml
```

The ISO files are never rewritten. `Autounattend.xml` stays on the NTFS
partition because Windows Setup only auto-discovers it at the root of the boot
media. It locates the ESP by volume GUID with `mountvol` and runs the helper
from `EFI/VADER/vader-winpe.exe`.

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
  injected `newc` cpio archive. Profiles cover casper live images, Fedora
  dracut live images, Anaconda installer media, and the Debian installer.
- **Windows boot** (`crates/vader/src/win.rs`, `vader-winpe`): Vader exposes
  the ISO as a virtual SATA CD-ROM (`BlockIO` + `DiskIO`), lets the firmware
  create the El Torito filesystem, substitutes the ISO's
  `efisys_noprompt.bin` so Windows does not wait for a hidden keypress, and
  starts the boot image with `LoadImage` / `StartImage`. Inside WinPE,
  `Autounattend.xml` locates the ESP and runs the pure-Rust helper from
  `EFI/VADER/vader-winpe.exe`; the helper attaches the original ISO with
  `OpenVirtualDisk` / `AttachVirtualDisk` and locates the Windows media.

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
- Linux support is profile-based; an ISO without a supported kernel/initrd
  layout is reported as unsupported rather than booted generically.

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
| `vader` | UEFI boot manager application and Windows virtual CD-ROM |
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
```

`cargo test` runs the host-testable workspace crates; the `vader` UEFI binary
and `vader-winpe` helper are built by the commands above for their respective
targets. GitHub Actions runs formatting, host tests, and both target builds.

## License

Vader is licensed under the [MIT License](LICENSE).
JetBrains Mono is licensed under the SIL Open Font License 1.1; see
`assets/fonts/OFL.txt`.
