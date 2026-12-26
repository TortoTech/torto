#!/usr/bin/env bash
# Generate a recipe for review. The two release tarballs must be present locally.
set -euo pipefail
cd "$(dirname "$0")/.."
packages=${1:-target/linux}
out=${2:-target/arch}
version=$(awk -F'"' '/^version = "/ {print $2; exit}' Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-(beta|rc)\.[0-9]+)?$ ]]
digest() {
    sha256sum "$packages/Torto-$version-linux-$1.tar.gz" | cut -d' ' -f1
}
amd64=$(digest amd64)
arm64=$(digest arm64)
revision=${PACKAGE_REVISION:-1}
[[ "$revision" =~ ^[1-9][0-9]{0,5}$ ]]
mkdir -p "$out"
sed -e "s/^pkgrel=1$/pkgrel=$revision/" -e "s/@VERSION@/$version/g" -e "s/@PKGVER@/${version/-/}/g" \
    -e "s/@AMD64@/$amd64/g" -e "s/@ARM64@/$arm64/g" \
    assets/linux/PKGBUILD.in >"$out/PKGBUILD"
bash -n "$out/PKGBUILD"
