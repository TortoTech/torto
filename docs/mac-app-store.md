# Mac App Store distribution

The Mac App Store and GitHub DMG builds share `org.tortotech.torto` with the native iOS target. Create one App Store Connect record with macOS first. Add iOS to that record when the iOS build is ready. The Mac App Store handles updates for its build. The GitHub DMG uses the direct distribution signing workflow and the in-app updater.

The App Store build stores its library and settings in its own sandbox container. Users moving from the DMG can reimport books and retrieve synced reading data through their configured WebDAV service. Verify those paths in a clean test profile before shipping.

GitHub builds with the previous bundle ID `io.github.l-chris.torto` require a one-time manual upgrade from the new DMG because their updater checks the bundle ID. Replace only `Torto.app` and leave any `torto-portable-data` folder next to it. The regular and portable GitHub data paths stay the same. The in-app updater works again after this upgrade.

## Build and sign

Use Xcode on macOS and install `cargo-bundle` 0.11.0. The distribution build combines the Apple Silicon and Intel binaries into a universal app.

```sh
cargo install cargo-bundle --version 0.11.0 --locked
rustup target add aarch64-apple-darwin x86_64-apple-darwin
bash scripts/build-mac-app-store.sh sandbox 1 dist/mac-app-store-test
```

The sandbox command builds a locally signed app for the current architecture. Use a new output directory for each test build. The output can be launched from Finder and is for local testing only.

For distribution, register the explicit App ID under your Apple team. Install the Apple Distribution and Mac Installer Distribution identities, including their private keys, in the signing Mac's Keychain. Download the Mac App Store Connect provisioning profile for the same bundle ID and distribution certificate. Supply the signing identities by name or fingerprint and the absolute profile path.

```sh
export TORTO_MAS_APP_SIGNER='Apple Distribution: …'
export TORTO_MAS_INSTALLER_SIGNER='3rd Party Mac Developer Installer: …'
export TORTO_MAS_PROFILE='/absolute/path/to/Torto.provisionprofile'
bash scripts/build-mac-app-store.sh distribution 1 dist/mac-app-store
```

Use a new build number for subsequent uploads of the same app version. Upload the resulting `.pkg` through Transporter and wait for processing in App Store Connect. [Apple packaging guide](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution)

## First submission

- Use a clean macOS profile or internal TestFlight to check book import from the picker and Finder, opening the imported book after restarting, reading progress, and optional WebDAV and AI connections. Test the Intel slice on Intel hardware if available. Confirm the app has no in-app update entry.
- Prepare real Mac screenshots at 2560 × 1600 or another Apple-supported 16:10 size. Use localized descriptions, the [Torto privacy policy](https://github.com/TortoTech/torto/blob/main/PRIVACY.md), and the project support URL. In the review notes, include a redistributable sample book and instructions for opening it. [Screenshot specifications](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications)
- Complete the age rating, App Privacy, and export compliance forms. Check the binary and dependencies for Apple's required-reason APIs. Verify disclosures and consent for data sent to configured AI or OCR services and for feedback that creates a public GitHub issue. [App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/) · [Required reason APIs](https://developer.apple.com/documentation/bundleresources/describing-use-of-required-reason-api) · [Export compliance](https://developer.apple.com/help/app-store-connect/manage-app-information/overview-of-export-compliance/)
- Before public distribution, confirm compatibility between the App Store terms and Torto's AGPL-3.0-only obligations, including contributed code and corresponding source for the store build.

## Product page draft

| Field | Simplified Chinese | English |
| --- | --- | --- |
| Name | Torto | Torto |
| Subtitle | 专注阅读与理工科文献工具 | Focused reading and STEM tools |
| Category | 参考 | Reference |

**中文介绍**

Torto（小龟阅读）是一款免费、开源的原生电子书阅读器。用方向键逐段阅读，淡化周边内容，把长段落按句拆开。Typst 排版让英文断词和中英文混排更自然。

打开 PDF、EPUB、MOBI 等无 DRM 的电子书，在原位看清公式、图表和脚注。随手高亮和批注，并通过自己配置的 WebDAV 服务同步书籍与阅读进度。

阅读无需注册。可选的 AI 伴读、翻译和 OCR 使用你配置的服务。

**English description**

Torto is a free, open-source native e-book reader. Move through books a paragraph at a time with your keyboard, dim the surrounding text, and split dense passages into sentences. Typst typography keeps line breaks and mixed-language text easy to read.

Open DRM-free PDF, EPUB, MOBI, and other e-books. Preview formulas, figures, and footnotes without losing your place. Highlight passages, add notes, and sync books and reading progress through your own WebDAV service.

Reading requires no account. Optional AI assistance, translation, and OCR use the services you configure.
