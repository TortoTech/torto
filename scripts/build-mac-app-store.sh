#!/usr/bin/env bash
# Build the sandboxed Mac App Store variant. Signing keys stay in the Keychain.
set -euo pipefail

usage() {
    echo "Usage: $0 {sandbox|distribution} BUILD_NUMBER OUTPUT_DIRECTORY" >&2
    exit 2
}

[[ $# == 3 ]] || usage
mode=$1
build_number=$2
[[ "$mode" == sandbox || "$mode" == distribution ]] || usage
[[ "$build_number" =~ ^[1-9][0-9]{0,3}$ ]] || usage
[[ "$(uname -s)" == Darwin ]] || { echo "Build on macOS with Xcode." >&2; exit 1; }

mkdir -p "$3"
output=$(cd "$3" && pwd)
repo=$(cd "$(dirname "$0")/.." && pwd)
cd "$repo"

bundle_id=org.tortotech.torto
staging=$(mktemp -d "$output/.torto-mac-app-store.XXXXXX")
trap 'rm -rf "$staging"' EXIT
entitlements="$staging/entitlements.plist"
cp assets/macos/app-store.entitlements "$entitlements"
signer=-

if [[ "$mode" == distribution ]]; then
    : "${TORTO_MAS_APP_SIGNER:?Set the Apple Distribution signing identity}"
    : "${TORTO_MAS_INSTALLER_SIGNER:?Set the Mac Installer Distribution signing identity}"
    : "${TORTO_MAS_PROFILE:?Set the absolute path to the Mac App Store Connect provisioning profile}"

    # Read the application identifier from Apple's profile. Its prefix need
    # not be the Team ID for an older account.
    security cms -D -i "$TORTO_MAS_PROFILE" > "$staging/profile.plist"
    application_id=$(plutil -extract 'Entitlements.com\.apple\.application-identifier' raw -o - "$staging/profile.plist")
    [[ "$application_id" == *."$bundle_id" ]] || {
        echo "Provisioning profile must match $bundle_id." >&2
        exit 1
    }
    plutil -insert 'com\.apple\.application-identifier' -string "$application_id" "$entitlements"
    signer="$TORTO_MAS_APP_SIGNER"
fi

export MACOSX_DEPLOYMENT_TARGET=15.0
# Rust 1.97's debug stripping can produce binaries that macOS 27 refuses to load.
export CARGO_PROFILE_RELEASE_STRIP=none
host=$(rustc -vV | awk '/^host: / { print $2 }')
case "$host" in
    aarch64-apple-darwin) other=x86_64-apple-darwin ;;
    x86_64-apple-darwin) other=aarch64-apple-darwin ;;
    *) echo "Unsupported macOS Rust host: $host" >&2; exit 1 ;;
esac

target_dir=$(cargo metadata --locked --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')
cargo build --locked --release -p rebook-desktop --features mac-app-store --target "$host"
CARGO_BUNDLE_SKIP_BUILD=1 cargo bundle --release -p rebook-desktop --features mac-app-store --format osx --target "$host"

app="$staging/Torto.app"
ditto --noqtn "$target_dir/$host/release/bundle/osx/Torto.app" "$app"
executable="$app/Contents/MacOS/torto"
plist="$app/Contents/Info.plist"
[[ "$(plutil -extract CFBundleIdentifier raw -o - "$plist")" == "$bundle_id" ]] || {
    echo "Expected the shared macOS bundle identifier $bundle_id." >&2
    exit 1
}
version=$(plutil -extract CFBundleShortVersionString raw -o - "$plist")
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || {
    echo "Expected a three-part app version, got: $version" >&2
    exit 1
}

plutil -replace CFBundleVersion -string "$build_number" "$plist"
plutil -replace NSHumanReadableCopyright -string 'Copyright © 2026 TortoTech' "$plist"
plutil -replace NSLocalNetworkUsageDescription -string 'Connect to your local WebDAV server or AI provider when you enable those features.' "$plist"
cp LICENSE "$app/Contents/Resources/Torto-LICENSE.txt"
cp crates/math/LICENSE-NEWCM "$app/Contents/Resources/NewCM-LICENSE.txt"
cp assets/hyphenation/README_hyph_*.txt "$app/Contents/Resources/"
plutil -lint "$plist" "$entitlements"

if [[ "$mode" == distribution ]]; then
    cargo build --locked --release -p rebook-desktop --features mac-app-store --target "$other"
    lipo -create "$executable" "$target_dir/$other/release/torto" -output "$staging/torto"
    architectures=" $(lipo -archs "$staging/torto") "
    [[ "$architectures" == *' arm64 '* && "$architectures" == *' x86_64 '* ]] || {
        echo "Expected both arm64 and x86_64 in the universal executable." >&2
        exit 1
    }
    mv "$staging/torto" "$executable"
    # Copy the signed bytes without retaining the downloaded file's metadata.
    cat "$TORTO_MAS_PROFILE" > "$app/Contents/embedded.provisionprofile"
    app_attributes=$(xattr -r "$app")
    if [[ "$app_attributes" == *': com.apple.quarantine'* ]]; then
        echo "The Mac App Store rejects app bundles with quarantine metadata." >&2
        exit 1
    fi
fi

# App Review 2.5.1 rejected winit's use of these private APIs in build 2.
private_imports=$(nm -arch all -u "$executable")
if grep -E '_(CGSMainConnectionID|CGSSetWindowBackgroundBlurRadius)$' <<< "$private_imports"; then
    echo "The App Store executable imports private Core Graphics APIs." >&2
    exit 1
fi
private_selectors=$(strings -a "$executable")
if grep -Ex '_wantsKeyDownForEvent:|_(help|zoomIn|zoomOut|windowResize[A-Za-z]+)Cursor|busyButClickableCursor' <<< "$private_selectors"; then
    echo "The App Store executable references private AppKit selectors." >&2
    exit 1
fi

codesign --force --sign "$signer" --entitlements "$entitlements" "$app"
codesign --verify --strict --deep "$app"

if [[ "$mode" == distribution ]]; then
    package="Torto-$version-$build_number-mac-app-store.pkg"
    test ! -e "$output/$package"
    productbuild --sign "$TORTO_MAS_INSTALLER_SIGNER" --component "$app" /Applications "$staging/$package"
    pkgutil --check-signature "$staging/$package"
    mv "$staging/$package" "$output/$package"
    echo "$output/$package"
else
    test ! -e "$output/Torto.app"
    mv "$app" "$output/Torto.app"
    echo "$output/Torto.app"
fi
