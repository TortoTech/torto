#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."

# Use the actual simulator library produced by scripts/build-ios.sh.
core=apps/ios/Generated/TortoCore.xcframework/ios-arm64-simulator
scratch="$(mktemp -d "${TMPDIR:-/tmp}/torto-emoji.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT
xcrun --sdk iphonesimulator swiftc -swift-version 5 \
  -sdk "$(xcrun --sdk iphonesimulator --show-sdk-path)" -target arm64-apple-ios18.0-simulator \
  -I "$core/Headers" "$core/libtorto_android.a" -liconv \
  -framework CoreGraphics -framework CoreText -framework Security -framework SystemConfiguration \
  apps/ios/Generated/torto_android.swift apps/ios/Sources/ReaderRaster.swift \
  apps/ios/Smoke/EmojiSmoke.swift -o "$scratch/smoke"
mkdir "$scratch/profile"
xcrun simctl spawn "${1:-booted}" "$scratch/smoke" "$scratch/profile"
