#!/usr/bin/env bash
# Refresh Vader's UEFI binary inside existing raw USB images.
#
# Copies esp/EFI/BOOT/BOOTX64.EFI into the VADERESP partition of each image so
# QEMU runs (and real USB sticks) pick up the latest build.
#
# Usage: scripts/update-usb-image.sh IMAGE [IMAGE...]
#        scripts/update-usb-image.sh            # defaults to target/usb-*.img
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
efi="$root/esp/EFI/BOOT/BOOTX64.EFI"

if [ ! -f "$efi" ]; then
  echo "missing $efi; run scripts/build-uefi.sh first" >&2
  exit 1
fi

if [ "$#" -eq 0 ]; then
  shopt -s nullglob
  images=("$root"/target/usb-*.img)
  if [ "${#images[@]}" -eq 0 ]; then
    echo "no target/usb-*.img images found" >&2
    exit 1
  fi
else
  images=("$@")
fi

SUDO=""
if [ "$(id -u)" -ne 0 ]; then
  SUDO="sudo"
fi

for image in "${images[@]}"; do
  [ -f "$image" ] || { echo "error: image not found: $image" >&2; exit 1; }
  image="$(readlink -f "$image")"
  loop="$($SUDO losetup -Pf --show "$image")"
  mnt="$(mktemp -d)"
  cleanup() {
    $SUDO umount "$mnt" 2>/dev/null || true
    $SUDO losetup -d "$loop" 2>/dev/null || true
    rmdir "$mnt" 2>/dev/null || true
  }
  trap cleanup EXIT
  $SUDO mount -t vfat "${loop}p1" "$mnt"
  $SUDO mkdir -p "$mnt/EFI/BOOT"
  $SUDO cp "$efi" "$mnt/EFI/BOOT/BOOTX64.EFI"
  $SUDO sync
  $SUDO umount "$mnt"
  $SUDO losetup -d "$loop"
  rmdir "$mnt"
  trap - EXIT
  echo "updated $image"
done
