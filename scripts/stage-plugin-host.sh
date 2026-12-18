#!/usr/bin/env bash
# Builds the plugin host and puts it where Tauri's bundler expects a
# sidecar: apps/desktop/src-tauri/binaries/collab-daw-plugin-host-<target>.
# Then bundle with the sidecar config:
#   cd apps/desktop && npx tauri build --config src-tauri/tauri.plugins.conf.json
# The app finds the host next to its own executable, where the bundler
# puts it (without the target suffix).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET="${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
cargo build --release -p daw-plugin-host --target "$TARGET" --manifest-path "$ROOT/Cargo.toml"
EXT=""
case "$TARGET" in *windows*) EXT=".exe" ;; esac
mkdir -p "$ROOT/apps/desktop/src-tauri/binaries"
cp "$ROOT/target/$TARGET/release/collab-daw-plugin-host$EXT" \
  "$ROOT/apps/desktop/src-tauri/binaries/collab-daw-plugin-host-$TARGET$EXT"
echo "Staged collab-daw-plugin-host for $TARGET"
