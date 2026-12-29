#!/usr/bin/env bash
# Create a QEMU-testable raw USB image with the Vader layout:
#   partition 1: FAT32 ESP (VADERESP) populated from --esp-dir
#   partition 2: NTFS data (VADER) with ISO files in the root
#
# Usage: scripts/make-usb-image.sh --image PATH [--size 512M] [--esp-dir DIR]
#                                  [--iso FILE]... [--sparse-iso FILE]...
#
# --iso copies the real file (for boot tests); --sparse-iso creates an empty
# sparse file with the same name and size (for quick UI/discovery tests).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
image=""
size="512M"
esp_dir="$root/esp"
isos=()
sparse_isos=()

while [ $# -gt 0 ]; do
  case "$1" in
    --image) shift; image="${1:-}" ;;
    --size) shift; size="${1:-}" ;;
    --esp-dir) shift; esp_dir="${1:-}" ;;
    --iso) shift; isos+=("${1:-}") ;;
    --sparse-iso) shift; sparse_isos+=("${1:-}") ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

if [ -z "$image" ]; then
  echo "usage: $0 --image PATH [--size 512M] [--esp-dir DIR] [--iso FILE]... [--sparse-iso FILE]..." >&2
  exit 2
fi

SUDO=""
if [ "$(id -u)" -ne 0 ]; then
  SUDO="sudo"
fi

image="$(readlink -f "$image")"
mkdir -p "$(dirname "$image")"
rm -f "$image"
truncate -s "$size" "$image"

"$root/scripts/build-winpe.sh"

esp_mib=64
$SUDO parted -s "$image" mklabel gpt \
  mkpart VADERESP fat32 1MiB "$((esp_mib + 1))MiB" \
  set 1 esp on \
  mkpart VADER ntfs "$((esp_mib + 1))MiB" 100%

loop="$($SUDO losetup -Pf --show "$image")"
$SUDO partprobe "$loop" || true
udevadm settle || true
cleanup() {
  $SUDO umount "$mnt_esp" 2>/dev/null || true
  $SUDO umount "$mnt_data" 2>/dev/null || true
  $SUDO losetup -d "$loop" 2>/dev/null || true
  rmdir "$mnt_esp" "$mnt_data" 2>/dev/null || true
}
mnt_esp="$(mktemp -d)"
mnt_data="$(mktemp -d)"
trap cleanup EXIT

esp_dev="${loop}p1"
data_dev="${loop}p2"
$SUDO mkfs.vfat -F 32 -n VADERESP "$esp_dev" >/dev/null
$SUDO mkntfs -F -Q -L VADER -c 4096 "$data_dev" >/dev/null

$SUDO mount -t vfat "$esp_dev" "$mnt_esp"
$SUDO cp -r --no-preserve=ownership,mode "$esp_dir/." "$mnt_esp/"
$SUDO mkdir -p "$mnt_esp/EFI/VADER"
$SUDO cp "$root/assets/winpe/winpe.cfg" "$mnt_esp/EFI/VADER/winpe.cfg"
$SUDO cp "$root/target/winpe/vader-winpe.exe" "$mnt_esp/EFI/VADER/vader-winpe.exe"
$SUDO sync
$SUDO umount "$mnt_esp"

$SUDO mount -t ntfs-3g "$data_dev" "$mnt_data"
$SUDO cp "$root/assets/winpe/Autounattend.xml" "$mnt_data/Autounattend.xml"
for iso in "${isos[@]}"; do
  [ -f "$iso" ] || { echo "error: ISO not found: $iso" >&2; exit 1; }
  name="$(basename "$iso")"
  echo "copying $name..."
  $SUDO cp "$iso" "$mnt_data/$name"
done
for iso in "${sparse_isos[@]}"; do
  [ -f "$iso" ] || { echo "error: ISO not found: $iso" >&2; exit 1; }
  name="$(basename "$iso")"
  bytes="$(stat -c %s "$iso")"
  $SUDO truncate -s "$bytes" "$mnt_data/$name"
done
$SUDO sync
$SUDO umount "$mnt_data"

$SUDO losetup -d "$loop"
trap - EXIT
rmdir "$mnt_esp" "$mnt_data"
echo "created $image ($(du -h "$image" | cut -f1))"
