#!/usr/bin/env bash
# Build Vader for x86_64 UEFI and stage it as EFI/BOOT/BOOTX64.EFI on the ESP.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
esp="${ESP_DIR:-$root/esp}"
target="x86_64-unknown-uefi"

cd "$root"
cargo build --release --target "$target" -p vader
mkdir -p "$esp/EFI/BOOT"
cp "target/$target/release/vader.efi" "$esp/EFI/BOOT/BOOTX64.EFI"
echo "staged $esp/EFI/BOOT/BOOTX64.EFI"
