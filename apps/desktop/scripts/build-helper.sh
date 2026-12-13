#!/usr/bin/env bash
# The Rust desktop helper (camera sink, phone media player, wireless ADB discovery).
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --locked --release --manifest-path native/helper/Cargo.toml
install -Dm755 native/helper/target/release/meshdrop-helper build/meshdrop-helper
