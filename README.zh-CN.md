<p align="center">
  <a href="README.md">English</a> · <strong>简体中文</strong>
</p>

<p align="center">
  <img src="assets/macos/torto-512.png" width="112" height="112" alt="Torto 小龟阅读图标">
</p>

<h1 id="torto-小龟阅读" align="center">Torto · 小龟阅读</h1>

<p align="center">
  每次专心读一段，也可以按原书版面阅读。<br>
  本地优先的开源阅读器，支持 Windows、macOS、Linux、Android、iPhone 和 iPad。
</p>

<p align="center">
  <a href="https://github.com/TortoTech/torto/releases/latest"><img src="https://img.shields.io/github/v/release/TortoTech/torto?display_name=tag&sort=semver" alt="最新版本"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--only-blue" alt="AGPL-3.0-only 许可证"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS-5b6ee1" alt="支持 Windows、macOS、Linux、Android 和 iOS">
  <img src="https://img.shields.io/badge/UI-egui%20%7C%20Compose%20%7C%20SwiftUI-7c3aed" alt="使用 egui、Compose 和 SwiftUI 构建">
  <a href="https://linux.do"><img src="https://img.shields.io/badge/LINUX-DO-FFB003.svg" alt="LINUX DO"></a>
</p>

<p align="center">
  <a href="https://tortotech.github.io/">官网</a> ·
  <a href="https://tortotech.github.io/download/">下载</a> ·
  <a href="https://tortotech.github.io/docs/">使用指南</a> ·
  <a href="#支持的格式">支持的格式</a> ·
  <a href="#产品截图">产品截图</a> ·
  <a href="#开发者信息">开发者信息</a>
</p>

## 认识 Torto

Torto 用 Rust 实现电子书解析和排版。打开书就能在本机阅读，无需注册。想在手机上接着读，可以用自己的 WebDAV 网盘同步书籍、进度和笔记。

![桌面书架的网格视图，左侧是分组，右上角可搜索、导入和切换视图](assets/screenshots/library.jpg)

在书架选择 **导入**，再选择文件或文件夹。从文件夹导入时，可勾选格式并选择目标分组。Torto 也会扫描子文件夹。

在电脑上，可以用 **网格视图** 按封面找书，切到 **列表视图** 核对作者、出版社和出版年份。将鼠标移到书上，勾选多本书后就能一起移到指定分组或加入待读。

<details>
<summary>查看书架列表视图</summary>

![列表视图中的书名、格式、作者、出版社、年份和阅读进度](assets/screenshots/library-list.jpg)

</details>

桌面端默认在当前窗口阅读。想对照两本书时，按住 `Shift` 单击书籍、用鼠标中键单击，或右键选择「在新窗口打开」。同一本书已打开时会切到已有窗口。要更改默认行为，打开「设置 → 系统 → 在新窗口打开书籍」。

## 支持的格式

Torto 可导入以下无 DRM 保护的书籍和文档。

| 类型 | 文件扩展名 |
| --- | --- |
| EPUB | `.epub`，也支持 Apple Books 导出的 EPUB 文件夹 |
| PDF | `.pdf` |
| Kindle | `.mobi`、`.azw`、`.azw3`（KF8） |
| Markdown | `.md`、`.markdown`、`.mdz`、`.md.zip`、`.markdown.zip` |
| FictionBook | `.fb2`、`.fbz`、`.fb2.zip` |
| 漫画 | `.cbz` |
| 纯文本 | `.txt` |
| HTML 帮助文档 | `.chm` |
| Microsoft Reader | `.lit` |

**Markdown** 使用内置排版，支持目录、表格、代码块、脚注和数学公式。图片用相对路径引用，放在文档同级目录或子目录。手机上可导入整个文件夹，或直接选取包含一份文档及其配图的 ZIP。扫描文件夹时，请用表中的 Markdown 压缩包后缀。[查看导入示例](https://tortotech.github.io/guides/formats/)

## 专注模式

Torto 按内容分块。每次可以读一段正文、一组列表项，或一张图连同它的图注。短块停在稳定的起读位置，长块可以先滚动读完再切换。遇到长段落，在电脑上按 `3` 只把当前段落拆成一句一行。

打开流式书籍，在「排版 → 布局 → 翻页模式」选择「专注」。可选「周边淡化」或「背景高亮」。在手机上，轻点正文，从底部排版面板进入「翻页模式」。专注模式会尽量保留完整列表，逐项阅读时用相同底色标出同组条目。

| 桌面端操作 | 默认快捷键 |
| --- | --- |
| 上一段或下一段 | `↑` / `↓` 或鼠标滚轮 |
| 段落工具栏、随段提问 | `Space`、`Tab` |
| 高亮、写想法、按句分段 | `1`、`2`、`3` |
| 切换表格可视化、预览图表、展开脚注或公式说明 | `4`、`0`、左 `Alt` |

## 主要功能

| 功能 | 使用方式 |
| --- | --- |
| 界面与书籍翻译 | 支持简体中文、繁体中文、英语、日语、德语、法语、西班牙语、葡萄牙语和俄语。书籍翻译需配置模型。 |
| 翻页与主题 | 桌面端可选专注、分栏或滑动，分栏可选 1 或 2 栏。保存或切换主题前可对比字号、字体和配色等改动。手机支持专注、左右滑动和上下滚动。 |
| 原书排版 | 支持原书样式的流式书籍关闭专注后可启用「使用书籍排版」。支持书内字体、背景、图文绕排和 Ruby 注音等。 |
| 固定版式 EPUB 与 PDF 原书 | 桌面端可单页、双页或连续滑动阅读，支持缩放、选择可识别的文字和翻译。固定页面保留原书版式。 |
| PDF 重排 | 桌面端可在本地重排文字版 PDF。扫描件可交给 PaddleOCR 或 MinerU 识别。重排后可以使用专注模式。 |
| 高亮与想法 | 在桌面左侧栏查看标记。悬停后点右上角删除按钮或右键删除，确认前可预览原文。 |
| WebDAV 同步 | 同步书籍、进度、高亮、笔记及阅读统计。桌面端在同步期间也能导入书籍。 |

### 可选的 AI 功能

- **排版**。在「设置 → AI 排版」配置模型，打开流式书籍或重排后的 PDF，关闭「使用书籍排版」并开启 AI 排版。可识别脚注、引用和代码块，将公式图片转为 LaTeX，或为表格生成图表。
- **翻译与问书**。可切换原文、译文和双语对照，使用本书术语表，或针对当前段落和全书提问。回答中的引用可跳回原文。
- **删除缓存**。删除本书 AI 排版缓存时，也会删除正文译文缓存和手动生成的段落可视化。目录译文和翻译术语表会保留。详见[排版与主题指南](https://tortotech.github.io/guides/reading-layout/)。

## 产品截图

### 专注阅读

![周边淡化，当前段落保持清晰](assets/screenshots/focus-mode.jpg)

### 阅读排版

![阅读页中的翻页模式、聚焦样式、书籍排版与 AI 排版开关](assets/screenshots/reading-layout.jpg)

### 脚注预览

![在当前段落右侧查看脚注](assets/screenshots/reference-preview.jpg)

### 表格可视化

![由书籍表格生成的分组柱状图](assets/screenshots/table-chart.jpg)

脚注和图表示例来自 [LINUX DO 项目介绍](https://linux.do/t/topic/3104255)。

## 下载与使用

[官方下载页](https://tortotech.github.io/download/)按平台列出安装方式。[GitHub Releases](https://github.com/TortoTech/torto/releases/latest) 提供桌面和 Android 安装包。

| **平台** | **安装包** | **系统要求** |
| --- | --- | --- |
| Windows | `Torto-*-x86_64.msi` | 64 位 Windows 10 或 Windows 11 |
| Windows 便携版 | `Torto-*-windows-x86_64-portable.zip` | 解压即用，设置和书库保存在程序旁的 `Data` 目录 |
| macOS，Apple 芯片 | `Torto-*-macos-arm64.dmg` | macOS 15 或更高版本 |
| macOS，Intel | `Torto-*-macos-x86_64.dmg` | macOS 15 或更高版本 |
| Linux 预览版，amd64 和 arm64 | [DEB、RPM、AppImage、Flatpak 和 tar.gz 安装说明](docs/linux.md) | X11 或 Wayland，glibc 2.35+，Vulkan |
| iPhone 与 iPad | [App Store 正式版](https://apps.apple.com/app/id6840539891) · [TestFlight 公开测试](https://testflight.apple.com/join/XTuNEY4Y) | iOS 或 iPadOS 18 及以上，商店可用性取决于地区 |
| Android，ARM64 | `Torto-*-android-arm64-v8a.apk` | Android 8 或更高版本 |
| Android，x86_64 | `Torto-*-android-x86_64.apk` | Android 8 或更高版本 |

Windows 版默认使用硬件加速。如果没有可用的硬件设备，Torto 会自动切换到纯 CPU 绘制。软件绘制在高分辨率屏幕上滚动时可能较慢。

如果 Windows 版在启动时闪退，请完全退出 Torto，在 `torto.exe` 所在目录打开命令提示符，依次运行 `set "TORTO_GPU_BACKEND=cpu"` 和 `torto.exe`。这会跳过显卡初始化。关闭该命令提示符即可取消设置。排查问题时也可指定 `dx12` 或 `vulkan`。`warp` 会使用 Windows 软件渲染器显示界面，书页由 CPU 绘制。

如果现有 GitHub macOS 版使用旧 Bundle ID，请[手动安装一次新 DMG](docs/mac-app-store.md)，之后即可继续使用应用内更新。

macOS 也支持[便携模式](docs/macos-portable.md)，直接使用普通应用：在可写文件夹中，
于 `.app` 旁创建 `torto-portable-data`。移动整个文件夹即可携带书库和设置，外层文件夹可任意命名。

Linux 安装包和校验文件仅在 GitHub 提供。已安装首批 Linux 0.12.0 或更早版本的用户请手动覆盖安装一次，以后可在设置里检查更新。

桌面端按 `Ctrl + F` 搜索全书，按 `Ctrl + ,` 打开设置。macOS 上这两个快捷键使用 `⌘`。

## 数据与隐私

- 导入的电子书、批注、统计及缓存的 OCR/重排数据均保存在本机应用数据目录。
- WebDAV 密码和 AI API Key 以明文保存在本地独立的 `credentials.json` 中，不参与书库云同步或诊断导出。
- AI 排版、翻译、对话和云端 OCR 直连你自行配置的服务商；启用后，AI 排版与翻译会随阅读发送调度范围内的相关文字或图片。
- WebDAV 同步由客户端直接连接你选择的网盘服务，不经过任何 Torto 中转服务器。
- 在应用内提交反馈时，会将你填写的描述、所选的截图、电子书等附件及弹窗中展示的阅读上下文通过 TortoTech 反馈服务发布为公开的 GitHub Issue。详见[隐私政策](PRIVACY.md)。

## 开发者信息

书籍解析、排版与同步共用 Rust 核心。桌面界面使用 egui，Android 使用 Kotlin 和 Jetpack Compose，iOS 使用 SwiftUI 和 UIKit。

项目使用 Rust `1.97.1`，桌面端包名为 `rebook-desktop`，运行产物为 `Torto`（Windows 下为 `torto.exe`）。

请在仓库根目录运行 Cargo 命令，以应用 `.cargo/config.toml` 配置：

```powershell
cargo run --locked -p rebook-desktop
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace
```

核心阅读管线为 `parser → Reading IR → layout → renderer`，架构与设计文档位于 `docs/`：
- [Android 构建](docs/android.md)、[iOS 与 iPadOS 构建](docs/ios.md)及 [Linux 打包](docs/linux.md)
- [原生渲染架构决策](docs/adr-0001-native-epub-renderer.md) 与 [Parley 排版引擎评估](docs/parley-engine-evaluation.md)
- [AI 语义排版](docs/ai-semantic-layout.md)、[分批策略](docs/ai-layout-batching.md) 与 [调度机制](docs/ai-layout-scheduling.md)
- [PDF 原生本地重排](docs/pdf-native-reflow.md) 与 [阅读统计设计](docs/reading-statistics.md)
- [WebDAV 同步协议 v1](docs/webdav-sync-v1.md) 与 [上游依赖已知问题](docs/known-upstream-issues.md)

<details>
<summary>品牌资源生成、macOS 签名与反馈服务配置</summary>

### 品牌资源生成

`assets/logo.svg` 为统一矢量母版，修改后可重新生成主 PNG、Windows 安装图及各平台图标：

```powershell
cargo run --locked -p rebook-desktop --example generate_branding
cargo run --locked -p rebook-desktop --example generate_windows_icons
cargo run --locked -p rebook-desktop --example generate_macos_icons
```

### macOS 凭据与发布签名

单元测试使用内存凭据存储，不会读写系统钥匙串；正式构建共用本地明文凭据文件，仅迁移旧凭据时访问系统存储。

macOS 打包工作流支持配置 `MACOS_SIGNING_IDENTITY`、`MACOS_CERTIFICATE_P12_BASE64` 与 `MACOS_CERTIFICATE_PASSWORD`（Bundle ID 为 `org.tortotech.torto`）。

### 桌面端反馈服务

编译或运行时可通过环境变量 `TORTO_FEEDBACK_URL`（需以 `/api/feedback` 结尾）指定部署的 HTTPS 反馈服务端点。GitHub App 凭据仅保存在服务端，不会打包进客户端。

</details>

## 当前说明

固定版式 EPUB 和 PDF 原书不支持专注模式。复杂的绝对定位、竖排和交互脚本可能与原书预期有差异。

如遇可复现的问题，欢迎在 [GitHub Issues](https://github.com/TortoTech/torto/issues) 中反馈并附上格式、截图与复现步骤（请勿上传受版权保护的完整书籍）。

## 开源许可

本项目基于 [GNU Affero General Public License v3.0](LICENSE)（`AGPL-3.0-only`）开源。

Android 应用：[构建步骤与当前功能范围](docs/android.md)

## 鸣谢

- [Linux.do](https://linux.do)
