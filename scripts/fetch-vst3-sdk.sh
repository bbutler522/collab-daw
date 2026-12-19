#!/usr/bin/env bash
# Fetches Steinberg's VST3 SDK (MIT licensed since 3.8) into
# third_party/vst3sdk, where crates/daw-plugin-host/build.rs looks for it.
# Without it the plugin host builds with CLAP only.
#
# Works in Git Bash on Windows too. Set VST3_SDK_DIR instead to use an SDK
# you already have.
set -euo pipefail

TAG="${VST3_SDK_TAG:-v3.8.1_build_84}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="$ROOT/third_party/vst3sdk"

if [ -d "$DEST/pluginterfaces" ]; then
  echo "VST3 SDK already at $DEST"
  exit 0
fi
mkdir -p "$ROOT/third_party"
git clone --depth 1 --branch "$TAG" https://github.com/steinbergmedia/vst3sdk.git "$DEST"
# Only the interfaces and the hosting helpers are needed.
git -C "$DEST" submodule update --init --depth 1 pluginterfaces public.sdk
echo "VST3 SDK $TAG is in $DEST"
