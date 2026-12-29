#!/usr/bin/env bash
# Build the Vader WinPE helper (a small Windows x64 UEFI-independent program).
#
# The helper is copied to the NTFS root of Vader USB drives by the preparation
# scripts. Building it needs the Rust GNU Windows target and the mingw-w64
# linker:
#   rustup target add x86_64-pc-windows-gnu
#   apt install gcc-mingw-w64-x86-64
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
target="${VADER_WINPE_TARGET:-x86_64-pc-windows-gnu}"
exe="$root/target/$target/release/vader-winpe.exe"
out_dir="$root/target/winpe"

if command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed 2>/dev/null | grep -qx "$target"; then
    echo "error: Rust target $target is not installed" >&2
    echo "run: rustup target add $target" >&2
    exit 1
  fi
fi

cd "$root"
cargo build --release -p vader-winpe --target "$target"
mkdir -p "$out_dir"
cp "$exe" "$out_dir/vader-winpe.exe"
echo "staged $out_dir/vader-winpe.exe"
