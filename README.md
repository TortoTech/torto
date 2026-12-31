<p align="center">
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <img src="assets/macos/torto-512.png" width="112" height="112" alt="Torto app icon">
</p>

<h1 id="torto" align="center">Torto</h1>

<p align="center">
  Read one passage at a time or keep the original page design.<br>
  A local-first, open-source reader for Windows, macOS, Linux, Android, iPhone and iPad.
</p>

<p align="center">
  <a href="https://github.com/TortoTech/torto/releases/latest"><img src="https://img.shields.io/github/v/release/TortoTech/torto?display_name=tag&sort=semver" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--only-blue" alt="AGPL-3.0-only License"></a>
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android%20%7C%20iOS-5b6ee1" alt="Windows, macOS, Linux, Android and iOS">
  <img src="https://img.shields.io/badge/UI-egui%20%7C%20Compose%20%7C%20SwiftUI-7c3aed" alt="Built with egui, Compose and SwiftUI">
  <a href="https://linux.do"><img src="https://img.shields.io/badge/LINUX-DO-FFB003.svg" alt="LINUX DO"></a>
</p>

<p align="center">
  <a href="https://tortotech.github.io/en/">Website</a> ·
  <a href="https://tortotech.github.io/en/download/">Downloads</a> ·
  <a href="https://tortotech.github.io/en/docs/">Guides</a> ·
  <a href="#supported-formats">Formats</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="#development">Development</a>
</p>

## About

Torto uses Rust to parse and lay out ebooks. Read locally without an account, or connect your own WebDAV storage to sync books, progress and notes across devices.

![The desktop library in Grid view with groups on the left and search, import and view controls at the top right](assets/screenshots/library-en.jpg)

Choose **Import** to add files or a folder. For a folder, choose the formats to include and a destination group. Torto also searches subfolders.

On desktop, use **Grid view** to find a familiar cover. Switch to **List view** to compare authors, publishers and publication years. Hover over a book to reveal its checkbox, then select several books to move them to a group or add them to To Read.

<details>
<summary>See the library in List view</summary>

![Book titles, formats, authors, publishers, years and reading progress in List view](assets/screenshots/library-list-en.jpg)

</details>

Books open in the current desktop window by default. To compare two books, Shift-click, middle-click or right-click a book and choose **Open in new window**. If the book is already open, Torto brings its window forward. Change the default under **Settings → System → Open books in a new window**.

## Supported formats

Torto opens the following DRM-free books and documents.

| Type | File extensions |
| --- | --- |
| EPUB | `.epub`, including EPUB folders exported by Apple Books |
| PDF | `.pdf` |
| Kindle | `.mobi`, `.azw`, `.azw3` (KF8) |
| Markdown | `.md`, `.markdown`, `.mdz`, `.md.zip`, `.markdown.zip` |
| FictionBook | `.fb2`, `.fbz`, `.fb2.zip` |
| Comics | `.cbz` |
| Plain text | `.txt` |
| Compiled HTML Help | `.chm` |
| Microsoft Reader | `.lit` |

**Markdown** uses the built-in layout and supports a table of contents, tables, code blocks, footnotes and math. Reference images by relative paths beside the document or in a subfolder. On mobile, import the whole folder or package one document and its images in a ZIP. Select a plain `.zip` directly. Folder scans recognize Markdown archives ending in `.mdz`, `.md.zip` or `.markdown.zip`. [See an import example](https://tortotech.github.io/en/guides/formats/)

## Focus Mode

Read one paragraph, a figure with its caption, or a group of list items at a time. Short passages settle at a steady reading position. Scroll through a long passage before moving on. On desktop, press `3` to put each sentence of the current paragraph on its own line.

Open a reflowable book and select **Focus** under **Layout → Page turning**. Choose a highlighted background or dim the surrounding text. On mobile, tap the page and open **Page turning** in the bottom reading controls. Focus keeps lists together where possible and uses a shared background to group related items as you step through them.

| Desktop action | Default shortcut |
| --- | --- |
| Previous or next passage | `↑` / `↓` or mouse wheel |
| Passage actions, ask about a passage | `Space`, `Tab` |
| Highlight, add a note, split by sentence | `1`, `2`, `3` |
| Toggle table chart, preview media, show footnotes or formula notes | `4`, `0`, left `Alt` |

## Features

| Feature | How it works |
| --- | --- |
| Interface and book translation | Choose Simplified Chinese, Traditional Chinese, English, Japanese, German, French, Spanish, Portuguese or Russian. Translation requires a configured model. |
| Navigation and themes | Desktop offers Focus, one or two columns, and continuous scrolling. Compare changes to fonts, size and colors before saving or switching themes. Mobile offers Focus, horizontal swipes and vertical scrolling. |
| Book formatting | Leave Focus to use the publisher’s styles in supported reflowable books, including embedded fonts, backgrounds, text wrapping and ruby annotations. |
| Fixed-layout EPUB and original PDF pages | View one or two pages, scroll, zoom, select available text and translate it on desktop while preserving the original page design. |
| PDF reflow | Reflow text PDFs locally on desktop or use PaddleOCR or MinerU for scans. Reflowed PDFs support Focus Mode. |
| Highlights and notes | Find annotations in the left sidebar. Hover to reveal the delete button or right-click an item. Review the passage before confirming. |
| WebDAV sync | Sync books, progress, highlights, notes and reading statistics. Desktop can import books while sync runs. |

### Optional AI features

- **Layout**. Configure a model under **Settings → AI layout**. Open a reflowable book or reflowed PDF, turn off book formatting and enable AI layout. Torto can identify footnotes, quotations and code blocks, convert formula images to LaTeX and turn tables into charts.
- **Translation and chat**. Switch between original, translated and bilingual text. Keep a per-book glossary, ask about a passage or the whole book and follow citations back to the text.
- **Cache deletion**. Deleting a book’s AI layout cache also deletes cached body translations and manually generated passage visualizations. Translated table of contents entries and the glossary remain. See the [layout and themes guide](https://tortotech.github.io/en/guides/reading-layout/).

## Screenshots

### Focus Mode

![The active passage in full contrast with surrounding text dimmed](assets/screenshots/focus-mode-en.jpg)

### Reading layout

![Page turning, focus style, book formatting and AI layout in the reader](assets/screenshots/reading-layout-en.jpg)

### Footnote previews

![Footnotes beside the current passage](assets/screenshots/reference-preview.jpg)

### Table visualization

![A grouped bar chart generated from a book table](assets/screenshots/table-chart.jpg)

The footnote and chart examples are from the [Torto introduction on LINUX DO](https://linux.do/t/topic/3104255).

## Download

Choose your platform on the [download page](https://tortotech.github.io/en/download/). Desktop and Android packages are also available on [GitHub Releases](https://github.com/TortoTech/torto/releases/latest).

| **Platform** | **Package** | **Requirements** |
| --- | --- | --- |
| Windows | `Torto-*-x86_64.msi` | 64-bit Windows 10 or 11 |
| Windows portable | `Torto-*-windows-x86_64-portable.zip` | Extract and run; settings and books stay in `Data` beside the program |
| macOS, Apple silicon | `Torto-*-macos-arm64.dmg` | macOS 15 or later |
| macOS, Intel | `Torto-*-macos-x86_64.dmg` | macOS 15 or later |
| Linux preview, amd64 and arm64 | [DEB, RPM, AppImage, Flatpak and tar.gz](docs/linux.md) | X11 or Wayland, glibc 2.35+, Vulkan |
| iPhone and iPad | [App Store](https://apps.apple.com/app/id6840539891) · [TestFlight public beta](https://testflight.apple.com/join/XTuNEY4Y) | iOS or iPadOS 18+. Store availability varies by region. |
| Android, ARM64 | `Torto-*-android-arm64-v8a.apk` | Android 8 or later |
| Android, x86_64 | `Torto-*-android-x86_64.apk` | Android 8 or later |

Torto on Windows uses hardware acceleration by default. If no usable hardware adapter is found, Torto automatically draws the window on the CPU. Scrolling may be slower on high-resolution displays in software mode.

If Torto crashes during startup, quit all instances and open Command Prompt in the folder containing `torto.exe`. Run `set "TORTO_GPU_BACKEND=cpu"` followed by `torto.exe` to skip graphics driver initialization. Close that prompt to discard the override. For diagnostics, `dx12` and `vulkan` select a particular backend. `warp` uses Windows software rendering for the interface and CPU rendering for book pages.

If your existing GitHub macOS installation uses the previous bundle ID, [install the new DMG once](docs/mac-app-store.md) to resume in-app updates.

macOS also supports [portable mode](docs/macos-portable.md) using the same app:
create `torto-portable-data` beside the `.app` in a writable folder. Move the
whole folder to carry its library and settings; the outer folder can have any name.

Linux packages and checksums are available on GitHub only. If you installed the first Linux build of 0.12.0 or an older version, install the refreshed package manually once to enable update checks.

Press `Ctrl + F` to search a book and `Ctrl + ,` to open Settings. On macOS use `⌘` for these two shortcuts.

## Privacy

- Imported books, annotations, statistics, and cached OCR/reflow data stay in Torto's local application-data directory.
- WebDAV passwords and API keys are stored locally as plaintext in a separate `credentials.json` file, excluded from library cloud sync and diagnostic exports.
- AI layout, translation, chat, and cloud OCR connect directly to the providers you configure. When enabled, AI layout and translation automatically send relevant text or images within the active scheduling range.
- WebDAV sync connects directly from Torto to your chosen server with no Torto-operated relay.
- Submitting in-app feedback publishes your description, any attached screenshots or books, and the reading context shown in the dialog to a public GitHub Issue via TortoTech's feedback service. See the [privacy policy](PRIVACY.md).

## Development

The apps share a Rust core for parsing, layout and sync. Desktop uses egui, Android uses Kotlin and Jetpack Compose, and iOS uses SwiftUI and UIKit.

Torto uses Rust `1.97.1`. The workspace package is `rebook-desktop`, producing the `Torto` application (`torto.exe` on Windows).

Run Cargo commands from the repository root so `.cargo/config.toml` applies:

```powershell
cargo run --locked -p rebook-desktop
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace
```

The core reading pipeline is `parser → Reading IR → layout → renderer`. Architecture notes live in `docs/`:

- [iOS and iPadOS builds](docs/ios.md) and [Linux packaging](docs/linux.md)
- [Android app: Rust core + Kotlin, build and feature coverage](docs/android.md)
- [Native rendering ADR](docs/adr-0001-native-epub-renderer.md) & [Parley evaluation](docs/parley-engine-evaluation.md)
- [AI semantic layout](docs/ai-semantic-layout.md), [batching](docs/ai-layout-batching.md), and [scheduling](docs/ai-layout-scheduling.md)
- [Native PDF reflow](docs/pdf-native-reflow.md) & [Reading statistics](docs/reading-statistics.md)
- [WebDAV sync protocol v1](docs/webdav-sync-v1.md) & [Known upstream issues](docs/known-upstream-issues.md)

<details>
<summary>Brand assets, macOS signing & feedback service</summary>

### Brand assets

`assets/logo.svg` is the shared vector master. Regenerate the master PNG, Windows installer artwork, and platform icons after editing it:

```powershell
cargo run --locked -p rebook-desktop --example generate_branding
cargo run --locked -p rebook-desktop --example generate_windows_icons
cargo run --locked -p rebook-desktop --example generate_macos_icons
```

### macOS credentials and release signing

Unit tests use in-memory credentials and never touch the system Keychain. Production builds use the shared local plaintext credential file; the OS credential store is accessed only to migrate older saved credentials.

The macOS installer workflow supports `MACOS_SIGNING_IDENTITY`, `MACOS_CERTIFICATE_P12_BASE64`, and `MACOS_CERTIFICATE_PASSWORD` with bundle ID `org.tortotech.torto`.

### Desktop feedback service

Set `TORTO_FEEDBACK_URL` (ending in `/api/feedback`) at build time or runtime to point the feedback dialog at the deployed HTTPS endpoint. GitHub App credentials stay on the service and are never bundled with the desktop app.

</details>

## Project status

Fixed-layout EPUBs and original PDF pages do not support Focus Mode. Complex positioning, vertical writing and scripts may render differently from the publisher’s design.

Report reproducible issues in [GitHub Issues](https://github.com/TortoTech/torto/issues) with the book format, screenshots, and steps (please do not upload complete copyrighted books).

## License

Torto is available under the [GNU Affero General Public License v3.0](LICENSE) (`AGPL-3.0-only`).

## Acknowledgments

- [Linux.do](https://linux.do)
