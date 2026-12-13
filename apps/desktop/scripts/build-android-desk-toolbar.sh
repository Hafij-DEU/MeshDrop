#!/usr/bin/env bash
# Builds the MeshDrop Android Desk toolbar inside the bundled scrcpy client.
set -euo pipefail
cd "$(dirname "$0")/.."
root="$PWD"
source_archive="${MESHDROP_SCRCPY_SOURCE:-}"
work=$(mktemp -d "${TMPDIR:-/tmp}/meshdrop-scrcpy.XXXXXX")
trap 'rm -rf "$work"' EXIT
if [ -z "$source_archive" ]; then
  source_archive="$work/source.tar.gz"
  curl --fail --location --retry 2 https://codeload.github.com/Genymobile/scrcpy/tar.gz/refs/tags/v3.3.4 -o "$source_archive"
fi
printf '03b72d1f71ca7783cff2995ca7cd8c67b9b75038a3cc35e443a1913e951b49dd  %s\n' "$source_archive" | sha256sum -c -
mkdir "$work/source"
tar -xzf "$source_archive" --strip-components=1 -C "$work/source"
cp native/android-desk-toolbar/meshdrop_toolbar.{c,h} "$work/source/app/src/"
cp native/android-desk-toolbar/{meshdrop_font.h,desk_layout.h} "$work/source/app/src/"
rustc --edition 2021 --crate-type staticlib -C opt-level=s -C panic=abort \
  native/android-desk-toolbar/desk_layout.rs -o "$work/source/app/libmeshdrop_desk.a"
patch -d "$work/source" -p1 < native/android-desk-toolbar/scrcpy-3.3.4.patch
meson setup "$work/build" "$work/source" --buildtype=release -Dcompile_server=false
meson compile -C "$work/build"
install -Dm755 "$work/build/app/scrcpy" "$root/build/engines/android-desk/meshdrop-scrcpy"
install -Dm644 native/android-desk-toolbar/LICENSE.font "$root/build/engines/android-desk/LICENSE.meshdrop-font"
server="${MESHDROP_SCRCPY_SERVER:-$root/build/engines/android-desk/scrcpy-server}"
target="$root/build/engines/android-desk/scrcpy-server"
if [ ! -f "$server" ]; then
  server="$work/scrcpy-server"
  curl --fail --location --retry 2 https://github.com/Genymobile/scrcpy/releases/download/v3.3.4/scrcpy-server-v3.3.4 -o "$server"
fi
printf '8588238c9a5a00aa542906b6ec7e6d5541d9ffb9b5d0f6e1bc0e365e2303079e  %s\n' "$server" | sha256sum -c -
# the same file by another path (a relative MESHDROP_SCRCPY_SERVER): install would delete it first
if [ "$(realpath -m "$server")" != "$(realpath -m "$target")" ]; then
  install -Dm644 "$server" "$target"
fi
