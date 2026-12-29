#!/usr/bin/env bash
# Refresh Vader's UEFI binary and WinPE assets inside existing raw USB images.
#
# Updates esp/EFI/BOOT/BOOTX64.EFI and EFI/VADER/{winpe.cfg,vader-winpe.exe}
# on the VADERESP partition, and installs Autounattend.xml on the VADER NTFS
# partition so existing QEMU runs pick up the latest build.
#
# Usage: scripts/update-usb-image.sh IMAGE [IMAGE...]
#        scripts/update-usb-image.sh            # defaults to target/usb-*.img
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
efi="$root/esp/EFI/BOOT/BOOTX64.EFI"
winpe_cfg="$root/esp/EFI/VADER/winpe.cfg"

if [ ! -f "$efi" ]; then
  echo "missing $efi; run scripts/build-uefi.sh first" >&2
  exit 1
fi

"$root/scripts/build-winpe.sh"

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
  $SUDO mkdir -p "$mnt/EFI/BOOT" "$mnt/EFI/VADER"
  $SUDO cp "$efi" "$mnt/EFI/BOOT/BOOTX64.EFI"
  $SUDO cp "$winpe_cfg" "$mnt/EFI/VADER/winpe.cfg"
  $SUDO cp "$root/target/winpe/vader-winpe.exe" "$mnt/EFI/VADER/vader-winpe.exe"
  $SUDO rm -f "$mnt/vader-winpe.exe" "$mnt/Autounattend.xml"
  $SUDO sync
  $SUDO umount "$mnt"

  $SUDO mount -t ntfs-3g "${loop}p2" "$mnt"
  $SUDO cp "$root/assets/winpe/Autounattend.xml" "$mnt/Autounattend.xml"
  $SUDO rm -f "$mnt/vader-winpe.exe"
  $SUDO sync
  $SUDO umount "$mnt"

  $SUDO losetup -d "$loop"
  rmdir "$mnt"
  trap - EXIT
  echo "updated $image"
done
