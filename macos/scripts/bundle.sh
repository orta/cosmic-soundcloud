#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
#
# Build "macos/build/SoundCloud for Mac.app": the Rust core, the SwiftUI app, and the
# bundle around them, ad-hoc signed so it runs on this Mac.
#
# Usage: macos/scripts/bundle.sh [--debug] [--universal] [--skip-core]
#   --debug      debug builds of both Rust and Swift
#   --universal  Apple silicon + Intel
#   --skip-core  reuse the last Rust build (after Swift-only changes)
set -euo pipefail

MACOS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT="$(dirname "$MACOS_DIR")"

CONFIG=release
SKIP_CORE=0
CORE_ARGS=()
SWIFT_ARGS=()
for arg in "$@"; do
  case "$arg" in
    --debug) CONFIG=debug; CORE_ARGS+=(--debug) ;;
    --universal) CORE_ARGS+=(--universal); SWIFT_ARGS+=(--arch arm64 --arch x86_64) ;;
    --skip-core) SKIP_CORE=1 ;;
    *) echo "usage: $0 [--debug] [--universal] [--skip-core]" >&2; exit 64 ;;
  esac
done

if [[ $SKIP_CORE == 0 ]]; then
  # (bash 3.2 treats an empty "${array[@]}" as unbound under set -u, hence the + form)
  "$MACOS_DIR/scripts/build-core.sh" ${CORE_ARGS[@]+"${CORE_ARGS[@]}"}
fi

cd "$MACOS_DIR"
echo "==> Building SwiftUI app ($CONFIG)"
swift build -c "$CONFIG" --product SoundCloudMac ${SWIFT_ARGS[@]+"${SWIFT_ARGS[@]}"}
BIN_DIR="$(swift build -c "$CONFIG" --show-bin-path ${SWIFT_ARGS[@]+"${SWIFT_ARGS[@]}"})"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
APP="$MACOS_DIR/build/SoundCloud for Mac.app"
echo "==> Assembling $APP ($VERSION)"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN_DIR/SoundCloudMac" "$APP/Contents/MacOS/SoundCloudMac"
sed "s/__VERSION__/$VERSION/g" "$MACOS_DIR/Resources/Info.plist" > "$APP/Contents/Info.plist"
cp "$MACOS_DIR/Resources/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"

# Ad-hoc signature: enough to run locally. Distributing to other Macs needs a Developer ID
# signature and notarization.
codesign --force --sign - --timestamp=none "$APP"

echo "==> Built $APP"
echo "    Run it with: open \"$APP\""
