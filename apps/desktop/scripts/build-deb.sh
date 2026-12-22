#!/usr/bin/env bash
# Builds dist-deb/meshdrop_<version>_amd64.deb. electron-builder works in a scratch directory
# (dpkg-deb rejects files with NTFS-style permissions if the checkout lives on such a drive).
set -euo pipefail
cd "$(dirname "$0")/.."
pnpm build
bash scripts/build-second-screen.sh
bash scripts/build-android-desk-toolbar.sh
bash scripts/build-phone-login.sh
bash scripts/build-helper.sh
bash scripts/build-core.sh
bash scripts/build-icon-dumper.sh
out=$(mktemp -d "${TMPDIR:-/tmp}/meshdrop-deb.XXXXXX")
trap 'rm -rf "$out"' EXIT
pnpm exec electron-builder --linux deb --config electron-builder.yml --publish never -c.directories.output="$out"
mkdir -p dist-deb
cp "$out"/*.deb dist-deb/
ls -l dist-deb/*.deb
SOFTWARE_SELF_DEB="/mnt/BA8EBF6B8EBF1EB7/Software (self)/Ubuntu DEB"
if [ -d "$SOFTWARE_SELF_DEB" ]; then
  cp -f "$out"/*.deb "$SOFTWARE_SELF_DEB/"
  echo "Copied .deb to $SOFTWARE_SELF_DEB/"
fi
