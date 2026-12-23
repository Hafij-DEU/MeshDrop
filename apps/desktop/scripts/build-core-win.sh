#!/usr/bin/env bash
# Builds MeshDrop's Rust engine for Windows on Linux: build/core-win/meshdrop_core.node (the Node-API addon)
# and build/core-win/meshdrop.exe (the command line). The Windows installer packs both as resources\core\.
# Needs once: rustup target add x86_64-pc-windows-gnu, and the package gcc-mingw-w64-x86-64.
# On Windows itself, build-win.ps1 builds them with that computer's Rust when it has one.
set -euo pipefail
cd "$(dirname "$0")/.."
crate=../../packages/core-rs
target=${CARGO_TARGET_DIR:-"$PWD/$crate/target/win"}
if [[ $target != /* ]]; then target="$PWD/$target"; fi
triple=x86_64-pc-windows-gnu
cargo build --release --manifest-path "$crate/Cargo.toml" --target $triple --target-dir "$target"
out=$target/$triple/release

# Only parts of Windows itself may be needed: a DLL of the compiler would be missing on another computer.
for f in "$out/meshdrop_core.dll" "$out/meshdrop.exe"; do
  while read -r dll; do
    case ${dll,,} in
      libgcc* | libstdc* | libwinpthread* | node.exe)
        echo "$f needs $dll, which Windows does not have" >&2
        exit 1
        ;;
    esac
  done < <(x86_64-w64-mingw32-objdump -p "$f" | awk '/DLL Name:/ { print $3 }')
done
install -Dm644 "$out/meshdrop_core.dll" build/core-win/meshdrop_core.node
install -Dm644 "$out/meshdrop.exe" build/core-win/meshdrop.exe
