#!/usr/bin/env bash
# Builds the plugin host and puts it where Tauri's bundler expects a
# sidecar: apps/desktop/src-tauri/binaries/collab-daw-plugin-host-<target>.
# Then bundle with the sidecar config:
#   cd apps/desktop && npx tauri build --config src-tauri/tauri.plugins.conf.json
# The app finds the host next to its own executable, where the bundler
# puts it (without the target suffix).
#
# TARGET=universal-apple-darwin builds both Mac architectures and joins
# them with lipo, which is what `tauri build --target universal-apple-darwin`
# expects. Build with the VST3 SDK present (scripts/fetch-vst3-sdk.sh) or
# the host is CLAP only.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET="${TARGET:-$(rustc -vV | sed -n 's/^host: //p')}"
BIN=collab-daw-plugin-host
DEST="$ROOT/apps/desktop/src-tauri/binaries"
mkdir -p "$DEST"

build() {
  cargo build --release --locked -p daw-plugin-host --target "$1" --manifest-path "$ROOT/Cargo.toml"
}

if [ "$TARGET" = universal-apple-darwin ]; then
  # tauri-build checks for the per-architecture sidecars while it compiles
  # each half of the app, then the bundler takes the universal one.
  for t in aarch64-apple-darwin x86_64-apple-darwin; do
    build "$t"
    cp "$ROOT/target/$t/release/$BIN" "$DEST/$BIN-$t"
  done
  lipo -create -output "$DEST/$BIN-$TARGET" \
    "$ROOT/target/aarch64-apple-darwin/release/$BIN" \
    "$ROOT/target/x86_64-apple-darwin/release/$BIN"
  lipo -info "$DEST/$BIN-$TARGET"
else
  build "$TARGET"
  EXT=""
  case "$TARGET" in *windows*) EXT=".exe" ;; esac
  cp "$ROOT/target/$TARGET/release/$BIN$EXT" "$DEST/$BIN-$TARGET$EXT"
fi
echo "Staged $BIN for $TARGET"
