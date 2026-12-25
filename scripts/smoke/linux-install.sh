#!/usr/bin/env bash
# Run inside a clean disposable distro container with /packages and /books mounted read-only.
set -euo pipefail
if command -v apt-get >/dev/null; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update
    apt-get install -y --no-install-recommends /packages/*.deb \
        dbus-x11 xvfb xauth mesa-vulkan-drivers fonts-dejavu-core fonts-noto-cjk
elif command -v dnf >/dev/null; then
    dnf install -y --setopt=install_weak_deps=False /packages/*.rpm \
        dbus-x11 xorg-x11-server-Xvfb xorg-x11-xauth mesa-vulkan-drivers \
        google-noto-sans-cjk-fonts dejavu-sans-fonts
    rpm -V torto
else
    echo 'Expected a Debian or Fedora container' >&2
    exit 1
fi
XDG_RUNTIME_DIR=$(mktemp -d)
export XDG_RUNTIME_DIR
trap 'rm -rf "$XDG_RUNTIME_DIR"' EXIT
run_book() {
    local format=$1
    shift
    dbus-run-session -- xvfb-run -a -s '-screen 0 1440x960x24' \
        timeout 100 "$@" --smoke-test "/tmp/$format" "/books/startup.$format"
    grep -q '"success": true' "/tmp/$format/result.json"
    grep -q '"book": true' "/tmp/$format/result.json"
}
run_book epub /usr/bin/torto
run_book pdf /packages/*.AppImage --appimage-extract-and-run
