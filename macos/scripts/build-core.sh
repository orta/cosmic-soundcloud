#!/usr/bin/env bash
# SPDX-License-Identifier: MPL-2.0
#
# Build the Rust core for macOS and generate its Swift bindings.
#
# Produces (both git-ignored):
#   macos/Frameworks/SoundCloudCoreFFI.xcframework     static library + C header and modulemap
#   macos/Sources/SoundCloudCore/SoundCloudCore.swift  generated Swift API
#
# Usage: macos/scripts/build-core.sh [--debug] [--universal]
#   --debug      build Rust without optimisations (faster to compile, slower to run)
#   --universal  build for both Apple silicon and Intel
set -euo pipefail

MACOS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ROOT="$(dirname "$MACOS_DIR")"

PROFILE=release
UNIVERSAL=0
for arg in "$@"; do
  case "$arg" in
    --debug) PROFILE=debug ;;
    --universal) UNIVERSAL=1 ;;
    *) echo "usage: $0 [--debug] [--universal]" >&2; exit 64 ;;
  esac
done

# The workspace uses edition 2024 and let-chains, which need Rust 1.88 or newer.
RUST_MINOR="$(rustc --version | awk '{print $2}' | cut -d. -f2)"
if (( RUST_MINOR < 88 )); then
  echo "error: Rust 1.88 or newer is needed, found $(rustc --version)." >&2
  echo "       Run 'rustup update stable', or pick an installed toolchain with RUSTUP_TOOLCHAIN=<version>." >&2
  exit 1
fi

if [[ $UNIVERSAL == 1 ]]; then
  TARGETS=(aarch64-apple-darwin x86_64-apple-darwin)
else
  TARGETS=("$(uname -m | sed 's/arm64/aarch64/')-apple-darwin")
fi

CARGO_FLAGS=(-p soundcloud-ffi --lib)
if [[ $PROFILE == release ]]; then CARGO_FLAGS+=(--release); fi

# Match the app's minimum macOS (Package.swift) so the linker doesn't warn about
# objects built for a newer version.
export MACOSX_DEPLOYMENT_TARGET=14.0

cd "$ROOT"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

LIBS=()
for target in "${TARGETS[@]}"; do
  rustup target list --installed 2>/dev/null | grep -qx "$target" || rustup target add "$target"
  echo "==> Building soundcloud-ffi ($PROFILE, $target)"
  cargo build "${CARGO_FLAGS[@]}" --target "$target"
  LIBS+=("$TARGET_DIR/$target/$PROFILE/libsoundcloud_ffi.a")
done

GEN_DIR="$TARGET_DIR/swift-bindings"
rm -rf "$GEN_DIR"
mkdir -p "$GEN_DIR/Headers"

echo "==> Generating Swift bindings"
cargo run --quiet -p uniffi-bindgen -- generate \
  --library "$TARGET_DIR/${TARGETS[0]}/$PROFILE/libsoundcloud_ffi.dylib" \
  --language swift \
  --out-dir "$GEN_DIR"

mkdir -p "$MACOS_DIR/Sources/SoundCloudCore"
cp "$GEN_DIR/SoundCloudCore.swift" "$MACOS_DIR/Sources/SoundCloudCore/SoundCloudCore.swift"

echo "==> Packaging SoundCloudCoreFFI.xcframework"
cp "$GEN_DIR/SoundCloudCoreFFI.h" "$GEN_DIR/Headers/"
cp "$GEN_DIR/SoundCloudCoreFFI.modulemap" "$GEN_DIR/Headers/module.modulemap"
if (( ${#LIBS[@]} > 1 )); then
  lipo -create "${LIBS[@]}" -output "$GEN_DIR/libsoundcloud_ffi.a"
else
  cp "${LIBS[0]}" "$GEN_DIR/libsoundcloud_ffi.a"
fi

XCFRAMEWORK="$MACOS_DIR/Frameworks/SoundCloudCoreFFI.xcframework"
rm -rf "$XCFRAMEWORK"
xcodebuild -create-xcframework \
  -library "$GEN_DIR/libsoundcloud_ffi.a" \
  -headers "$GEN_DIR/Headers" \
  -output "$XCFRAMEWORK" >/dev/null

echo "==> Built $XCFRAMEWORK"
