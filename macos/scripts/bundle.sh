#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
#
# Build "macos/build/SoundCloud for Mac.app": the Rust core, the SwiftUI app, and the
# bundle around them, signed so it runs on this Mac.
#
# Usage: macos/scripts/bundle.sh [--debug] [--universal] [--skip-core]
#   --debug      debug builds of both Rust and Swift
#   --universal  Apple silicon + Intel
#   --skip-core  reuse the last Rust build (after Swift-only changes)
#
# Set SIGN_IDENTITY to a code-signing certificate's name or SHA-1 hash (see `security
# find-identity -v -p codesigning`) to stop the keychain asking again after every rebuild,
# or put it in macos/.sign-identity (git-ignored). Without one the app is ad-hoc signed,
# and macOS treats each build as a new app.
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

# The keychain remembers "Always Allow" for an app's signing identity. An ad-hoc signature
# ("-") is different for every build, so the keychain asks again; a certificate keeps the
# identity the same. Distributing to other Macs also needs notarization.
if [[ -z ${SIGN_IDENTITY:-} && -f "$MACOS_DIR/.sign-identity" ]]; then
  SIGN_IDENTITY="$(sed -n '1s/^[[:space:]]*//; 1s/[[:space:]]*$//p' "$MACOS_DIR/.sign-identity")"
fi
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
if [[ $SIGN_IDENTITY == - ]]; then
  echo "==> Signing ad-hoc (set SIGN_IDENTITY to stop keychain prompts after rebuilds)"
else
  echo "==> Signing as $SIGN_IDENTITY"
fi
codesign --force --sign "$SIGN_IDENTITY" --timestamp=none "$APP"

echo "==> Built $APP"
echo "    Run it with: open \"$APP\""
