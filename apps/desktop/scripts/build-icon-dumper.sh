#!/usr/bin/env bash
# Android Desk's app icon dumper (native/icon-dumper/IconDumper.java) -> build/engines/android-desk/icon_dumper.dex.
# With an Android SDK it is compiled afresh; without one the committed icon_dumper.dex is used.
set -euo pipefail
cd "$(dirname "$0")/.."
src=native/icon-dumper
out=build/engines/android-desk/icon_dumper.dex
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
jar=$(ls -d "$sdk"/platforms/android-*/android.jar 2>/dev/null | sort -V | tail -1 || true)
d8=$(ls -d "$sdk"/build-tools/*/d8 2>/dev/null | sort -V | tail -1 || true)
if [ -n "$jar" ] && [ -n "$d8" ] && command -v javac >/dev/null; then
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  javac --release 11 -nowarn -cp "$jar" -d "$work" "$src/IconDumper.java"
  "$d8" --min-api 24 --output "$work" "$work/IconDumper.class"
  install -Dm644 "$work/classes.dex" "$src/icon_dumper.dex"
fi
install -Dm644 "$src/icon_dumper.dex" "$out"
echo "icon dumper -> $out"
