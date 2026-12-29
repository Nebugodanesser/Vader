#!/usr/bin/env bash
# Build Vader and install it plus ISO images on a formatted Vader USB drive.
#
# Usage: scripts/deploy-usb.sh /dev/sdX [--iso FILE]... [--from-dir DIR]
#
# The device must already contain a FAT32 partition labelled VADERESP and an
# NTFS partition labelled VADER (see scripts/format-usb.sh). Existing files are
# kept; ISOs are copied into the root of the NTFS partition.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dev="${1:-}"
shift || true
if [ -z "$dev" ]; then
  echo "usage: $0 /dev/sdX [--iso FILE]... [--from-dir DIR]" >&2
  exit 2
fi
if [ ! -b "$dev" ]; then
  echo "error: $dev is not a block device" >&2
  exit 1
fi
dev="$(readlink -f "$dev")"

isos=()
while [ $# -gt 0 ]; do
  case "$1" in
    --iso)
      shift
      [ $# -gt 0 ] || { echo "error: --iso needs a file" >&2; exit 2; }
      isos+=("$1")
      ;;
    --from-dir)
      shift
      [ $# -gt 0 ] || { echo "error: --from-dir needs a directory" >&2; exit 2; }
      if [ ! -d "$1" ]; then
        echo "error: not a directory: $1" >&2
        exit 1
      fi
      shopt -s nullglob nocaseglob
      for iso in "$1"/*.iso; do
        [ -f "$iso" ] && isos+=("$iso")
      done
      shopt -u nullglob nocaseglob
      ;;
    *)
      echo "unknown argument: $1" >&2
      exit 2
      ;;
  esac
  shift
done

SUDO=""
if [ "$(id -u)" -ne 0 ]; then
  SUDO="sudo"
fi

part_by_label() {
  local label="$1"
  lsblk -nr -o PATH,FSTYPE,LABEL "$dev" | awk -v l="$label" '$3==l {print $1; exit}'
}

esp="$(part_by_label VADERESP)"
data="$(part_by_label VADER)"
if [ -z "$esp" ] || [ -z "$data" ]; then
  echo "error: $dev has no VADERESP/vfat and VADER/ntfs partitions; run scripts/format-usb.sh first" >&2
  lsblk -o NAME,FSTYPE,LABEL,SIZE "$dev" >&2
  exit 1
fi

for part in "$esp" "$data"; do
  if lsblk -nr -o MOUNTPOINT "$part" | sed '/^$/d' | grep -q .; then
    echo "error: $part is mounted; unmount it first" >&2
    exit 1
  fi
done

"$root/scripts/build-uefi.sh"
"$root/scripts/build-winpe.sh"

mnt_esp="$(mktemp -d)"
mnt_data="$(mktemp -d)"
cleanup() {
  if mountpoint -q "$mnt_esp"; then $SUDO umount "$mnt_esp" || true; fi
  if mountpoint -q "$mnt_data"; then $SUDO umount "$mnt_data" || true; fi
  rmdir "$mnt_esp" "$mnt_data" 2>/dev/null || true
}
trap cleanup EXIT

$SUDO mount -t vfat "$esp" "$mnt_esp"
$SUDO install -D -m 0644 "$root/esp/EFI/BOOT/BOOTX64.EFI" "$mnt_esp/EFI/BOOT/BOOTX64.EFI"
$SUDO install -D -m 0644 "$root/assets/winpe/winpe.cfg" "$mnt_esp/EFI/VADER/winpe.cfg"
$SUDO install -D -m 0644 "$root/target/winpe/vader-winpe.exe" "$mnt_esp/EFI/VADER/vader-winpe.exe"
$SUDO rm -f "$mnt_esp/vader-winpe.exe" "$mnt_esp/Autounattend.xml"

$SUDO mount -t ntfs-3g "$data" "$mnt_data"
$SUDO cp "$root/assets/winpe/Autounattend.xml" "$mnt_data/Autounattend.xml"
$SUDO rm -f "$mnt_data/vader-winpe.exe"
if [ "${#isos[@]}" -gt 0 ]; then
  # Older Vader media used an ISO/ directory; keep the new layout clean.
  if [ -d "$mnt_data/ISO" ]; then
    $SUDO rm -rf "$mnt_data/ISO"
  fi
  for iso in "${isos[@]}"; do
    if [ ! -f "$iso" ]; then
      echo "error: ISO not found: $iso" >&2
      exit 1
    fi
    name="$(basename "$iso")"
    if [ -f "$mnt_data/$name" ] &&
       [ "$(stat -c %s "$iso")" = "$(stat -c %s "$mnt_data/$name")" ]; then
      echo "already present: $name"
      continue
    fi
    echo "copying $name ($(du -h "$iso" | cut -f1))..."
    $SUDO cp --reflink=auto "$iso" "$mnt_data/$name"
  done
fi
$SUDO sync
$SUDO umount "$mnt_data"

$SUDO sync
$SUDO umount "$mnt_esp"
echo "deployed Vader to $esp"
