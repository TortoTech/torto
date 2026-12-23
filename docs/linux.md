# Torto on Linux · Linux 桌面预览

The Linux preview targets X11 and native Wayland with a Vulkan driver. Native builds require glibc 2.35 or newer. Check `uname -m` and choose **amd64** for x86_64 or **arm64** for aarch64. GitHub Actions builds preview artifacts only.

预览版支持 X11 和原生 Wayland，需要可用的 Vulkan 驱动。原生包要求 glibc 2.35 及以上，可用 `getconf GNU_LIBC_VERSION` 检查。按 `uname -m` 选择架构。CI 仅生成测试制品，不自动发布到 GitHub Releases、Flathub 或 AUR。

## Install · 安装

Extract one CI artifact and check its files with `sha256sum -c ./*.sha256`. Choose **one** method below. Native packages register an available reader and leave existing defaults intact. To upgrade, install a new build. Removing the package keeps your data.

解压一个版本、一个架构的 CI 制品后先核对 SHA-256。以下方式任选一种。原生安装包保留现有默认阅读器，升级时安装新包，卸载保留个人书库。预览版不提供应用内更新。

| System · 系统 | Install or run · 安装或启动 |
| --- | --- |
| Ubuntu 22.04+ / Debian 12+ / Linux Mint 21+ | `sudo apt install ./Torto-*-linux-*.deb` |
| Fedora | `sudo dnf install ./Torto-*-linux-*.rpm` |
| openSUSE Tumbleweed | `sudo zypper install ./Torto-*-linux-*.rpm` |
| AppImage | `chmod +x ./Torto-*.AppImage && ./Torto-*.AppImage` |
| tar.gz | `tar -xzf Torto-*-linux-*.tar.gz && ./Torto-*-linux-*/bin/torto` |
| Flatpak | `flatpak install --user --bundle ./Torto-*.flatpak` then `flatpak run org.tortotech.torto` |

These are installation targets. Specific GPU drivers and distributions still need desktop testing. AppImage and tar.gz use the host libraries listed in `scripts/package-linux.sh`. Without FUSE, use `./Torto-*.AppImage --appimage-extract-and-run` after setting the executable bit.

上表列出目标环境，尚未在所有发行版和显卡上验证。AppImage 和 tar.gz 依赖系统提供 Vulkan、Fontconfig、窗口系统库等。没有 FUSE 时可用上述解压运行参数。建议安装桌面对应的 XDG Desktop Portal、Zenity、中日韩字体和 Noto Color Emoji。

Flatpak uses the Freedesktop 25.08 runtime from Flathub and stores its profile separately under `~/.var/app/org.tortotech.torto/`. Flatpak 测试包使用独立配置和书库，通过桌面文件选择器访问书籍。首次安装需要下载对应运行时，沙箱内的文件访问和图形显示仍需实机验证。

For Arch Linux, place the matching tar.gz next to the generated `PKGBUILD` and run `makepkg -si` as a regular user. Arch 预览版需把同次构建的压缩包与配方放在一起，发布前无法从配方中的 GitHub 地址下载。

## Behavior and diagnostics · 使用与排错

- Launch with `torto "/path/to/book.epub"`. Opening the same book reuses its reader. A Wayland compositor may limit activation or restoring a minimized window. Select the existing window from the desktop switcher if needed.
- Use `TORTO_GPU_BACKEND=vulkan torto` to force Vulkan for diagnosis. The default is `auto`. Logs under `$XDG_DATA_HOME/torto/logs` record the window protocol, GPU backend, adapter, driver and startup stages.
- Debian 12 ARM64 的 Mesa 22.3.6 软件 Vulkan 驱动在 EPUB 绘制时出现 LLVM 崩溃。使用软件渲染时建议更新驱动。测试使用了 Debian bookworm-backports 的 Mesa 25.0.7。该结果仅覆盖软件渲染，不能代表所有显卡。
- 默认书库、配置、缓存分别位于 `~/.local/share/torto`、`~/.config/torto`、`~/.cache/torto`，遵循 XDG 环境变量。若只有旧的 rebook 配置或书库，继续使用旧目录。书库锁按数据目录区分。
- API keys and WebDAV passwords are stored locally in plaintext in the configuration file `credentials.json` with mode 0600. Keep this file private. Linux requires no Secret Service. API Key 和 WebDAV 密码以明文保存在本地配置目录的独立文件中，请勿附在问题报告中。
- Wayland 下图片粘贴依赖合成器提供的剪贴板协议。无法粘贴截图时，可从文件选择器添加图片。

## Build and test · 构建和测试

Use the toolchain in `rust-toolchain.toml`. On Debian, install `build-essential pkg-config libfontconfig1-dev desktop-file-utils appstream rpm cpio squashfs-tools flatpak ostree python3 curl ca-certificates`. The workflow in `.github/workflows/linux.yml` lists the runtime test dependencies.

```sh
cargo test --locked --workspace
cargo build --locked --release -p rebook-desktop --bin torto
scripts/package-linux.sh
scripts/test-linux-packages.sh
dbus-run-session -- scripts/smoke/linux.sh
```

The smoke script uses temporary profiles and generated EPUB and PDF fixtures. It runs Xvfb with Openbox, checks normal process forwarding, then starts Weston without XWayland. Pass the binary and a fresh output directory as arguments to retain logs at a chosen location.

The packager checks the ELF symbol versions, fetches a pinned AppImage runtime and verifies its SHA-256. For offline builds set `TORTO_APPIMAGE_RUNTIME_DIR` to a directory containing `runtime-x86_64` or `runtime-aarch64`. After collecting both architectures in `target/linux`, run `scripts/package-arch.sh` to generate `target/arch/PKGBUILD` with the tarball digests.
