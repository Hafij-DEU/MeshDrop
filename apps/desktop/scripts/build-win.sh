#!/usr/bin/env bash
# Builds dist-win/MeshDrop-Setup-<version>.exe, the Windows 11 installer (x64), on Linux. On Windows:
# scripts/build-win.ps1. electron-builder fetches the Windows Electron and NSIS, checked against checksums it
# carries. Needs what build-core-win.sh needs, and Wine: NSIS writes the uninstaller by
# running the installer once. The Wine electron-builder can fetch itself does not start on Linux.
set -euo pipefail
cd "$(dirname "$0")/.."
command -v wine > /dev/null || { echo "This needs Wine. Without it, build the installer on Windows: docs/windows.md" >&2; exit 1; }
bash scripts/build-core-win.sh
pnpm build
# on the disk: /tmp is memory on some computers, and this needs about 1.5 GB
out=$(mktemp -d "${TMPDIR:-/var/tmp}/meshdrop-win.XXXXXX")
trap 'rm -rf "$out"' EXIT
pnpm exec electron-builder --win nsis --x64 --config electron-builder.yml --publish never \
  -c.directories.output="$out"
# never an installer without the engine
for f in meshdrop_core.node meshdrop.exe; do
  cmp "build/core-win/$f" "$out/win-unpacked/resources/core/$f"
done
mkdir -p dist-win
cp "$out"/*.exe dist-win/
ls -l dist-win/*.exe
SOFTWARE_SELF_WIN="/mnt/BA8EBF6B8EBF1EB7/Software (self)/Windows EXE"
if [ -d "$SOFTWARE_SELF_WIN" ]; then
  cp -f "$out"/*.exe "$SOFTWARE_SELF_WIN/"
  echo "Copied .exe to $SOFTWARE_SELF_WIN/"
fi
