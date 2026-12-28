#!/usr/bin/env bash
# Partition and format a USB drive for Vader:
#   partition 1: FAT32 EFI System Partition (label VADERESP)
#   partition 2: NTFS data partition for ISO files in its root (label VADER)
#
# Usage: sudo scripts/format-usb.sh /dev/sdX [--yes] [--esp-mib 1024]
#
# WARNING: this erases the entire device. The script refuses to run without an
# explicit whole-disk device argument, and asks for confirmation unless --yes
# is passed.
set -euo pipefail

dev="${1:-}"
shift || true
yes=0
esp_mib=1024
while [ $# -gt 0 ]; do
  case "$1" in
    --yes) yes=1 ;;
    --esp-mib)
      shift
      esp_mib="${1:-}"
      ;;
    *)
      echo "unknown argument: $1" >&2
      exit 2
      ;;
  esac
  shift
done

if [ -z "$dev" ]; then
  echo "usage: $0 /dev/sdX [--yes] [--esp-mib 1024]" >&2
  exit 2
fi
if [ "$(id -u)" -ne 0 ]; then
  echo "error: run as root (sudo $0 ...)" >&2
  exit 1
fi
if [ ! -b "$dev" ]; then
  echo "error: $dev is not a block device" >&2
  exit 1
fi
if ! [[ "$esp_mib" =~ ^[0-9]+$ ]] || [ "$esp_mib" -lt 64 ]; then
  echo "error: --esp-mib must be an integer >= 64" >&2
  exit 1
fi

dev="$(readlink -f "$dev")"
name="$(basename "$dev")"
case "$name" in
  sd*[0-9]|nvme*p[0-9]*|mmcblk*p[0-9]*|loop*p[0-9]*)
    echo "error: $dev looks like a partition; pass the whole disk" >&2
    exit 1
    ;;
esac
if [ "$(lsblk -dno TYPE "$dev" 2>/dev/null || true)" != "disk" ]; then
  echo "error: $dev is not a whole disk" >&2
  exit 1
fi

size_bytes="$(blockdev --getsize64 "$dev")"
min_bytes=$(( (esp_mib + 1024) * 1024 * 1024 ))
if [ "$size_bytes" -lt "$min_bytes" ]; then
  echo "error: $dev is too small for a ${esp_mib} MiB ESP plus data partition" >&2
  exit 1
fi

mounted="$(lsblk -nr -o MOUNTPOINT "$dev" | sed '/^$/d' || true)"
if [ -n "$mounted" ]; then
  echo "error: $dev (or a partition on it) is mounted:" >&2
  echo "$mounted" >&2
  echo "unmount it first" >&2
  exit 1
fi

model="$(lsblk -dno MODEL "$dev" | xargs || true)"
size_h="$(lsblk -dno SIZE "$dev" | xargs || true)"
echo "Target device : $dev"
echo "Model / size  : ${model:-unknown} / $size_h"
echo "New layout    : GPT, ${esp_mib} MiB FAT32 ESP (VADERESP) + NTFS data (VADER)"
echo "This will ERASE ALL DATA on $dev."

if [ "$yes" -ne 1 ]; then
  if [ ! -t 0 ]; then
    echo "error: refusing to erase $dev without --yes on a non-interactive shell" >&2
    exit 1
  fi
  read -r -p "Type the full device path to confirm: " answer
  if [ "$answer" != "$dev" ]; then
    echo "aborted" >&2
    exit 1
  fi
fi

for part in $(lsblk -nr -o PATH "$dev" | tail -n +2); do
  umount "$part" 2>/dev/null || true
done

wipefs -a "$dev" >/dev/null
parted -s "$dev" mklabel gpt \
  mkpart VADERESP fat32 1MiB "$((esp_mib + 1))MiB" \
  set 1 esp on \
  mkpart VADER ntfs "$((esp_mib + 1))MiB" 100%
partprobe "$dev"
udevadm settle

make_part() {
  local number="$1"
  local path=""
  for _ in $(seq 1 50); do
    path="$(lsblk -nr -o PATH "$dev" | tail -n +2 | sed -n "${number}p")"
    if [ -n "$path" ] && [ -b "$path" ]; then
      echo "$path"
      return 0
    fi
    sleep 0.1
  done
  # Fallback for common naming schemes.
  case "$dev" in
    /dev/nvme*|/dev/mmcblk*|/dev/loop*) path="${dev}p${number}" ;;
    *) path="${dev}${number}" ;;
  esac
  echo "$path"
}

esp="$(make_part 1)"
data="$(make_part 2)"
if [ ! -b "$esp" ] || [ ! -b "$data" ]; then
  echo "error: new partitions did not appear (expected $esp and $data)" >&2
  exit 1
fi

mkfs.vfat -F 32 -n VADERESP "$esp" >/dev/null
# NTFS with 4096-byte clusters; quick format is enough for a data volume.
mkntfs -F -Q -L VADER -c 4096 "$data" >/dev/null
sync
partprobe "$dev"
udevadm settle

echo "Formatted:"
echo "  ESP : $esp ($(blkid -s LABEL -o value "$esp" || true))"
echo "  DATA: $data ($(blkid -s LABEL -o value "$data" || true))"
echo "Next: scripts/deploy-usb.sh $dev"
