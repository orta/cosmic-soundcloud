#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
#
# Regenerate macos/Resources/AppIcon.icns from the shared SVG icon.
# Only needed when resources/icons/.../com.github.orta.cosmic-soundcloud.svg changes.
set -euo pipefail

MACOS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT="$(dirname "$MACOS_DIR")"
SVG="$ROOT/resources/icons/hicolor/scalable/apps/com.github.orta.cosmic-soundcloud.svg"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
ICONSET="$WORK/AppIcon.iconset"
mkdir -p "$ICONSET"

swift "$MACOS_DIR/scripts/make-icon.swift" "$SVG" "$WORK/icon-1024.png" 1024

for size in 16 32 128 256 512; do
  sips -z "$size" "$size" "$WORK/icon-1024.png" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  double=$((size * 2))
  sips -z "$double" "$double" "$WORK/icon-1024.png" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done

mkdir -p "$MACOS_DIR/Resources"
iconutil -c icns "$ICONSET" -o "$MACOS_DIR/Resources/AppIcon.icns"
echo "==> Wrote $MACOS_DIR/Resources/AppIcon.icns"
