#!/usr/bin/env bash
# Builds MeshDrop's Rust engine (packages/core-rs) as a Node-API addon: build/core/meshdrop_core.node.
# Not packed in the .deb yet: the desktop app switches to it in Phase 6 of CORE_RUST_PLAN.md.
set -euo pipefail
cd "$(dirname "$0")/.."
crate=../../packages/core-rs
target=${CARGO_TARGET_DIR:-"$PWD/$crate/target"}
if [[ $target != /* ]]; then target="$PWD/$target"; fi
cargo build --release --manifest-path "$crate/Cargo.toml" --target-dir "$target"
install -Dm755 "$target/release/libmeshdrop_core.so" build/core/meshdrop_core.node
