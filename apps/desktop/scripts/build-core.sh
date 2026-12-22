#!/usr/bin/env bash
# Builds MeshDrop's Rust engine (packages/core-rs): the Node-API addon build/core/meshdrop_core.node and
# the meshdrop command line build/core/meshdrop. Packed into the Linux packages as resources/core/: the
# default engine and the command build/meshdrop runs.
set -euo pipefail
cd "$(dirname "$0")/.."
crate=../../packages/core-rs
target=${CARGO_TARGET_DIR:-"$PWD/$crate/target"}
if [[ $target != /* ]]; then target="$PWD/$target"; fi
cargo build --release --manifest-path "$crate/Cargo.toml" --target-dir "$target"
install -Dm755 "$target/release/libmeshdrop_core.so" build/core/meshdrop_core.node
install -Dm755 "$target/release/meshdrop" build/core/meshdrop
