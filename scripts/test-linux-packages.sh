#!/usr/bin/env bash
# Inspect the payloads without FUSE or a running desktop. Also works across architectures.
set -euo pipefail
export LC_ALL=C
notices="$(cd "$(dirname "$0")/../assets/hyphenation" && pwd)"
cd "${1:-target/linux}"
id=org.tortotech.torto
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
for sums in Torto-*-linux-*.sha256; do
    base=${sums%.sha256}
    arch=${base##*-}
    case "$arch" in
        amd64) cpu=x86_64 ;;
        arm64) cpu=aarch64 ;;
        *) exit 1 ;;
    esac
    sha256sum -c "$sums"
    dir="$tmp/$base"
    mkdir -p "$dir"/{deb,rpm,tar}
    version=${base#Torto-}
    version=${version%-linux-*}
    version=${version/-/\~}
    revision=${PACKAGE_REVISION:-1}
    deb_version=$version
    if [[ $revision != 1 ]]; then deb_version="$version-$revision"; fi
    test "$(dpkg-deb -f "$base.deb" Version)" = "$deb_version"
    test "$(rpm -qp --qf '%{VERSION}-%{RELEASE}' "$base.rpm")" = "$version-$revision"
    test "$(dpkg-deb -f "$base.deb" Architecture)" = "$arch"
    dpkg-deb -f "$base.deb" Depends | grep -Fq 'libc6 (>= 2.35)'
    dpkg-deb -x "$base.deb" "$dir/deb"
    test "$(rpm -qp --qf '%{ARCH}' "$base.rpm")" = "$cpu"
    rpm2cpio "$base.rpm" | (cd "$dir/rpm" && cpio -idm --quiet)
    tar -xzf "$base.tar.gz" --strip-components=1 -C "$dir/tar"
    # Type 2 runtimes end at the last ELF section header. Read the offset
    # directly so that checking an ARM image on an x86 host never executes it.
    offset=$(python3 - "$base.AppImage" <<'PY'
import struct, sys
with open(sys.argv[1], 'rb') as stream:
    header = stream.read(64)
    if header[:6] != b'\x7fELF\x02\x01' or header[8:11] != b'AI\x02':
        raise SystemExit('Expected a 64-bit Type 2 AppImage')
    table, = struct.unpack_from('<Q', header, 40)
    size, count = struct.unpack_from('<HH', header, 58)
    print(table + size * count)
PY
)
    unsquashfs -no-progress -offset "$offset" -d "$dir/image" "$base.AppImage" >/dev/null
    test "$dir/image/AppRun" -ef "$dir/image/usr/bin/torto"
    test -s "$dir/image/.DirIcon"
    desktop-file-validate "$dir/image/$id.desktop"
    ostree --repo="$dir/repo" init --mode=archive
    flatpak build-import-bundle "$dir/repo" "$base.flatpak"
    ostree --repo="$dir/repo" checkout "app/$id/$cpu/stable" "$dir/flat"
    grep -Fx "runtime=org.freedesktop.Platform/$cpu/25.08" "$dir/flat/metadata"
    grep -Fx 'command=torto' "$dir/flat/metadata"
    for pair in tar:archive deb/usr:deb rpm/usr:rpm image/usr:appimage flat/files:flatpak; do
        docs="$dir/${pair%:*}/share/doc/torto"
        grep -Fxq "${pair#*:}" "$docs/package-format"
        for notice in "$notices"/README_hyph_*.txt; do
            cmp "$notice" "$docs/${notice##*/}"
        done
    done
    for tree in deb/usr rpm/usr image/usr flat/files; do
        test -x "$dir/$tree/bin/torto"
        cmp "$dir/tar/bin/torto" "$dir/$tree/bin/torto"
        cmp "$dir/tar/share/applications/$id.desktop" "$dir/$tree/share/applications/$id.desktop"
        cmp "$dir/tar/share/metainfo/$id.metainfo.xml" "$dir/$tree/share/metainfo/$id.metainfo.xml"
        diff -r "$dir/tar/share/icons" "$dir/$tree/share/icons"
    done
    echo "$base packages verified"
done
