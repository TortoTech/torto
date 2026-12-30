#!/usr/bin/env bash
# Every package is built from the same tree. Validate the actual ELF, including
# when the release toolchain is newer than the oldest supported distribution.
set -euo pipefail
umask 022
export LC_ALL=C
cd "$(dirname "$0")/.."
binary=${1:-target/release/torto}
out=${2:-target/linux}
version=$(awk -F'"' '/^version = "/ {print $2; exit}' Cargo.toml)
pkg_version=${version/-/\~}
revision=${PACKAGE_REVISION:-1}
[[ "$revision" =~ ^[1-9][0-9]{0,5}$ ]]
deb_version="$pkg_version"
if [[ "$revision" != 1 ]]; then deb_version="$pkg_version-$revision"; fi
machine=$(readelf -h "$binary" | awk -F: '/Machine:/ {print $2}')
case "$machine" in
    *X86-64*) arch=amd64; cpu=x86_64 ;;
    *AArch64*) arch=arm64; cpu=aarch64 ;;
    *) echo "Unsupported ELF architecture: $machine" >&2; exit 1 ;;
esac
baseline=2.35
required=$(readelf -W --version-info "$binary" | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' | cut -d_ -f2 | sort -V | tail -1)
if [[ -z "$required" ]] || ! dpkg --compare-versions "$required" le "$baseline"; then
    echo "ELF requires glibc $required, above the supported $baseline baseline" >&2
    exit 1
fi
echo "Packaging $cpu (highest glibc symbol $required)"
id=org.tortotech.torto
name="Torto-$version-linux-$arch"
desktop-file-validate "assets/linux/$id.desktop"
appstreamcli validate --no-net "assets/linux/$id.metainfo.xml"
mkdir -p "$out"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"
install -Dm755 "$binary" "$root/bin/torto"
install -Dm644 "assets/linux/$id.desktop" "$root/share/applications/$id.desktop"
install -Dm644 "assets/linux/$id.metainfo.xml" "$root/share/metainfo/$id.metainfo.xml"
for size in 16 24 32 48 64 128 256; do
    install -Dm644 "assets/windows/torto-$size.png" "$root/share/icons/hicolor/${size}x${size}/apps/$id.png"
done
install -Dm644 LICENSE "$root/share/doc/torto/copyright"
install -m644 assets/hyphenation/README_hyph_*.txt "$root/share/doc/torto/"
install -Dm644 docs/linux.md "$root/share/doc/torto/README.md"
echo archive > "$root/share/doc/torto/package-format"
mkdir "$stage/out"
dest="$stage/out/$name"
tar --owner=0 --group=0 -C "$stage" -czf "$dest.tar.gz" "$name"

# Debian and derivatives.
mkdir -p "$stage/pkg/DEBIAN"
mv "$root" "$stage/pkg/usr"
echo deb > "$stage/pkg/usr/share/doc/torto/package-format"
bytes=$(du -sk "$stage/pkg/usr" | cut -f1)
cat >"$stage/pkg/DEBIAN/control" <<CONTROL
Package: torto
Version: $deb_version
Architecture: $arch
Section: text
Priority: optional
Maintainer: TortoTech <noreply@users.noreply.github.com>
Homepage: https://github.com/TortoTech/torto
Installed-Size: $bytes
Depends: libc6 (>= $baseline), libgcc-s1, libfontconfig1, libdbus-1-3, libvulkan1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libwayland-cursor0, libx11-6, libx11-xcb1, libxcursor1, libxi6, libxrandr2, libxkbfile1, libxcb1, shared-mime-info
Recommends: mesa-vulkan-drivers | vulkan-icd, fonts-dejavu-core, fonts-noto-cjk, fonts-noto-color-emoji, xdg-desktop-portal, zenity, xdg-utils, ca-certificates
Description: Native e-book reader with notes and highlights
 Read EPUB, PDF, MOBI, AZW3, FB2, CBZ and CHM books in independent windows.
CONTROL
dpkg-deb --build --root-owner-group -Zxz -z3 "$stage/pkg" "$dest.deb"

# Use rpm's own ELF dependency generator, plus the dlopen dependencies in the spec.
mkdir -p "$stage/rpm/SOURCES"
ln "$dest.tar.gz" "$stage/rpm/SOURCES/torto.tar.gz"
rpmbuild -bb --target "$cpu" --define "_topdir $stage/rpm" \
    --define "torto_version $pkg_version" --define "torto_revision $revision" assets/linux/torto.spec
mv "$stage/rpm/RPMS/$cpu/"*.rpm "$dest.rpm"

# Type 2 AppImage. Use a dated runtime with a pinned digest for each CPU.
# TORTO_APPIMAGE_RUNTIME_DIR enables offline builds with the same integrity check.
case "$cpu" in
    x86_64) digest=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
    aarch64) digest=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
esac
runtime="runtime-$cpu"
if [[ -n ${TORTO_APPIMAGE_RUNTIME_DIR:-} ]]; then
    cp "$TORTO_APPIMAGE_RUNTIME_DIR/$runtime" "$stage/$runtime"
else
    curl --fail --location --retry 3 --proto '=https' -o "$stage/$runtime" \
        "https://github.com/AppImage/type2-runtime/releases/download/20251108/$runtime"
fi
(cd "$stage" && echo "$digest  $runtime" | sha256sum -c -)
mkdir "$stage/AppDir"
mv "$stage/pkg/usr" "$stage/AppDir/usr"
(
    cd "$stage/AppDir"
    echo appimage > usr/share/doc/torto/package-format
    ln -s usr/bin/torto AppRun
    ln -s "usr/share/applications/$id.desktop" "$id.desktop"
    ln -s "usr/share/icons/hicolor/256x256/apps/$id.png" "$id.png"
    ln -s "$id.png" .DirIcon
)
mksquashfs "$stage/AppDir" "$stage/app.squashfs" -noappend -all-root -no-progress -comp gzip
cat "$stage/$runtime" "$stage/app.squashfs" >"$dest.AppImage"
chmod 755 "$dest.AppImage"

# Build a side-loadable preview. Publishing to a store is a separate step.
flat="$stage/flat"
mkdir "$flat"
mv "$stage/AppDir/usr" "$flat/files"
echo flatpak > "$flat/files/share/doc/torto/package-format"
cat >"$flat/metadata" <<META
[Application]
name=$id
runtime=org.freedesktop.Platform/$cpu/25.08
sdk=org.freedesktop.Sdk/$cpu/25.08
META
flatpak build-finish --command=torto --socket=wayland --socket=fallback-x11 \
    --share=ipc --share=network --device=dri "$flat"
# Flatpak's icon validator cannot create a nested user namespace in Docker.
# Only the repository's PNGs are exported. The app's sandbox stays enabled.
validator=()
if [[ -e /.dockerenv ]]; then
    validator+=(--disable-sandbox)
fi
flatpak build-export "${validator[@]}" --arch="$cpu" "$stage/repo" "$flat" stable
flatpak build-bundle --arch="$cpu" --runtime-repo=https://flathub.org/repo/flathub.flatpakrepo \
    "$stage/repo" "$dest.flatpak" "$id" stable
(
    cd "$stage/out"
    sha256sum "$name".{deb,rpm,AppImage,flatpak,tar.gz} >"$name.sha256"
)
mv "$stage/out/"* "$out/"
