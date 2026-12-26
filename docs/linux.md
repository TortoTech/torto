# Torto on Linux · Linux 桌面预览

Download the Linux preview from [GitHub Releases](https://github.com/TortoTech/torto/releases). It supports X11 and native Wayland with a Vulkan driver. Native builds require glibc 2.35 or newer. Check `uname -m` and choose **amd64** for x86_64 or **arm64** for aarch64.

在 [GitHub Releases](https://github.com/TortoTech/torto/releases) 下载 Linux 预览版。运行 `uname -m`，x86_64 选 **amd64**，aarch64 选 **arm64**。预览版支持 X11 和原生 Wayland，需要可用的 Vulkan 驱动。原生包要求 glibc 2.35 及以上，可用 `getconf GNU_LIBC_VERSION` 检查。

## Install · 安装

Download **one** package below and the matching `.sha256` file for the same version and architecture. In the download directory, run `sha256sum --check --ignore-missing ./Torto-*-linux-*.sha256` and check that the chosen package reports `OK`. Native packages preserve your default reader. Removing the package keeps your data.

任选下表中的一种安装包，同时下载相同版本和架构的 `.sha256` 文件。将两者放在同一目录，运行 `sha256sum --check --ignore-missing ./Torto-*-linux-*.sha256`，确认所选文件显示 `OK` 后再安装。原生安装包保留现有默认阅读器，卸载保留个人书库。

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

For Arch Linux, use the `linux-arch-recipe` artifact from the same Actions run and run `makepkg -si` as a regular user. Arch 用户可从同次构建的 `linux-arch-recipe` 下载配方，用普通用户执行 `makepkg -si`。发布前请将同次构建的 tar.gz 放在 `PKGBUILD` 旁。

## Updates · 更新

Torto checks GitHub at startup. In Settings you can also check manually or opt into Beta releases. The original Linux 0.12.0 and earlier builds need a one-time manual upgrade. Use the same package format as before.

Torto 启动时会在 GitHub 检查更新，也可以在设置中手动检查或开启「接受 Beta 版更新」。如果已安装首批 Linux 0.12.0 或更早的版本，请先手动安装一次新版，选择与之前相同的格式。

- DEB and RPM request authorization through the system package manager. Without pkexec, finish installation in the system installer. DEB 和 RPM 由系统授权安装。没有 pkexec 时，请在系统安装器中完成更新。
- For writable AppImage and extracted tar.gz installations, Torto replaces the executable in place and restarts. AppImage 和解压后的 tar.gz 版本会原地替换程序并重启，需要安装目录可写。
- Finish Flatpak updates in the system installer. For Arch and other distribution builds, update through the package manager. Flatpak 需在系统安装器中完成更新。Arch 等发行版打包的版本请通过包管理器更新。

## Behavior and diagnostics · 使用与排错

- Launch with `torto "/path/to/book.epub"`. Opening the same book reuses its reader. A Wayland compositor may limit activation or restoring a minimized window. Select the existing window from the desktop switcher if needed.
- Use `TORTO_GPU_BACKEND=vulkan torto` to force Vulkan for diagnosis. The default is `auto`. Logs under `$XDG_DATA_HOME/torto/logs` record the window protocol, GPU backend, adapter, driver and startup stages.
- Debian 12 ARM64 的 Mesa 22.3.6 软件 Vulkan 驱动在 EPUB 绘制时出现 LLVM 崩溃。使用软件渲染时建议更新驱动。测试使用了 Debian bookworm-backports 的 Mesa 25.0.7。该结果仅覆盖软件渲染，不能代表所有显卡。
- 默认书库、配置、缓存分别位于 `~/.local/share/torto`、`~/.config/torto`、`~/.cache/torto`，遵循 XDG 环境变量。若只有旧的 rebook 配置或书库，继续使用旧目录。书库锁按数据目录区分。
- API keys and WebDAV passwords are stored locally in plaintext in the configuration file `credentials.json` with mode 0600. Keep this file private. Linux requires no Secret Service. API Key 和 WebDAV 密码以明文保存在本地配置目录的独立文件中，请勿附在问题报告中。
- Wayland 下图片粘贴依赖合成器提供的剪贴板协议。无法粘贴截图时，可从文件选择器添加图片。

## Build and test · 构建和测试

Pushing a version tag publishes both architectures and their checksums to GitHub Releases after the package, desktop and Arch recipe checks pass. Branch and pull request builds only produce Actions artifacts. To rebuild a release, run **Linux desktop preview** from `main` with the existing `release_tag`. Different files with the same name stop publication.

正式版、Beta 和 RC 标签通过测试后会自动将两种架构的安装包和校验文件发布到 GitHub，Linux 包不上传 Gitee。分支和 PR 只生成 Actions 构建产物。需要补发时，在 `main` 上运行 **Linux desktop preview** 并填写已有标签 `release_tag`。若同名文件内容不同，发布会停止。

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

Tagged Linux builds are published to GitHub Releases only after both architectures pass the package and smoke checks and the workspace tests pass. To supply missing assets, run the Linux workflow on main with `release_tag`. For a Linux-only rebuild from main, also set `package_revision` to a higher integer starting at 2. The workspace version must match the tag and main must contain that tag. Existing assets with different checksums stop publication.
