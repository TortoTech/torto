# Repository Instructions

## Desktop Performance

Apply these principles when changing the shelf, statistics, reader, settings, or background tasks:

- **Idle rendering:** Stop repainting once layout and animations settle. Avoid unconditional repaint requests, redraw feedback loops, and UI polling for unfinished tasks. Use deadlines for finite animations and timers; pause offscreen animations and reduce work when unfocused or minimized.
- **UI responsiveness:** Run database access, filesystem work, image decoding, and other blocking work in background tasks. The UI must never wait for workers or locks. Coalesce duplicate requests and publish results before sending a reliable completion wakeup.
- **Scheduling and stale results:** Preserve repaint request coalescing and deadline scheduling. Keep worker notifications independent of frame filtering. Reject stale results after book, account, configuration, or cache changes; cancellation alone may not stop blocking work.
- **Bounded caches:** Reuse shared caches and preserve memory budgets, eviction, disk reuse, and failure caching. Avoid retaining whole-library assets or duplicating image and formula pixels. Release obsolete references when books close or resources change.
- **Visible work only:** Keep list virtualization and skip offscreen loading and rendering. Generate thumbnails for display size and DPI, reuse suitable textures, and keep placeholders stable. Filtering and sorting should copy only necessary metadata.
- **Quiet background work:** Keep periodic checks in background timers and notify the UI only when needed. Preserve debouncing, bounded delays, retries, and required full synchronization.
- **Memory diagnosis:** Distinguish live allocations, CPU caches, GPU resources, and driver-retained capacity. A high working set or delayed memory reduction alone does not prove a leak; check resource ownership and cache retention.
- **Verification:** Build the production code path before runtime checks and run relevant existing regression tests. Check settled idle behavior, loading completion, popup closure, and focus/minimize transitions on affected screens. Compare equivalent books, builds, window sizes, DPI, and background activity; record GPU/driver details. Keep diagnostics lightweight and report measured improvements only when actually measured.
- **Dependency upgrades and releases:** After changing shared rendering/layout APIs or preparing a release tag, run the CI test command `cargo test --locked --workspace`. A production build, `cargo check`, or tests limited to the directly changed packages do not compile every dependent package's test code. Keep intentionally ignored real-library checks separate from this required workspace run.

## GitHub Release Notes

- The GitHub Release title must exactly match its tag, including the lowercase `v` prefix (for example, `v0.5.0`). Do not add the product name, dates, subtitles, or descriptive suffixes. This is the release title, not a heading in the release notes body.
- When publishing with the GitHub CLI, explicitly use the tag as the title (for example, `gh release create v0.5.0 --title "v0.5.0" --notes-file <path>`), and verify the published title matches the tag.
- Write release notes in English first, followed by the Simplified Chinese translation inside an HTML `<details>` block.
- The summary tag must be exactly `<summary>中文更新说明</summary>`. Do not rename it or add attributes; the desktop updater uses this exact marker to select notes for the current interface language.
- Write for ordinary users. Lead with what changed in their experience and why it is useful, rather than how it was implemented.
- Prefer plain language and avoid library names, code symbols, architecture details, and other technical terminology unless users need them to understand compatibility or take action.
- Keep the notes concise and focused: each bullet should describe a single feature or a closely related set of changes rather than bundling unrelated work into one catch-all item. Use one short sentence per entry, and omit internal maintenance or toolchain upgrades that have no meaningful user-facing effect.
- Classify changes under these headings and keep this order in both language sections:
  1. `## Feature` for new user-facing capabilities.
  2. `## Improvement` for enhancements to existing behavior, usability, performance, or quality.
  3. `## Fix` for corrected defects or regressions.
- Assign each change to one primary category and mention it only once per language. Do not repeat the same work under multiple headings with different wording.
- When a new feature includes supporting refinements, compatibility work, or corrections required to deliver that feature, describe them together in the `Feature` entry. Do not duplicate them as separate `Improvement` or `Fix` entries.
- Distinguish `Improvement` from `Fix` by intent: use `Fix` when previously intended behavior was incorrect, and `Improvement` when existing correct behavior was intentionally enhanced.
- Split work across categories only when the changes are independently meaningful to users and can each stand alone. Prefer one concise entry classified by its primary user-facing outcome when the distinction is uncertain.
- Keep the English and Chinese sections as one-to-one translations with the same categories and item order; neither language section should introduce additional or duplicated entries.
- Use the same English category headings in the Chinese section. Omit a category when it has no entries; do not invent filler items merely to include all three headings.
- Use this structure:

  ```markdown
  ## Feature

  - English description of a new capability.

  ## Improvement

  - English description of an enhancement.

  ## Fix

  - English description of a correction.

  <details>
  <summary>中文更新说明</summary>

  ## Feature

  - 新功能的中文说明。

  ## Improvement

  - 现有功能改进的中文说明。

  ## Fix

  - 问题修复的中文说明。

  </details>
  ```

- Keep all English-only content before `<details>`. Put all Chinese-only content inside the matching `<details>` block.
- If a Full Changelog link should appear in both languages, include it in both sections rather than placing it after `</details>`.

### Encoding and Publication Verification

- Write release-note files as UTF-8 explicitly and publish with `--notes-file`. Prefer `apply_patch` for Chinese text; do not pipe Unicode-containing PowerShell here-strings into native programs unless the pipe's encoding is explicitly controlled. A Python file writer using `encoding="utf-8"`, or `PYTHONIOENCODING`, cannot recover characters already replaced while passing the script through the shell.
- Before publishing or editing a release, read the actual notes file as UTF-8 and inspect the Chinese text and punctuation. Verify the exact `<summary>中文更新说明</summary>` marker and reject replacement characters (`U+FFFD`), unexpected question marks replacing text, and other garbled content.
- After publishing or editing, fetch the release body from GitHub and repeat the content checks, as well as verifying the title and comparing it with the local file. Local/remote equality alone is insufficient: both copies can contain the same damaged text. Display and inspect the fetched Chinese section with UTF-8 output.
- If encoding damage is found, regenerate the text from the intended wording in UTF-8, update the existing release, and verify the fetched body again; do not reuse the corrupted text as the source.

### Contributor Attribution

- Before publishing, inspect the commits and associated pull requests between the previous release tag and the new tag. Include only contributions shipped in that release; check GitHub's commit-to-PR associations so squash/rebase merges are also covered.
- Credit externally contributed changes directly in their `Feature`, `Improvement`, or `Fix` entry, with links to the author's GitHub profile and the contributing PR. The maintainer's account is `L-Chris`; omit attribution for the maintainer's own changes.
- Use the PR author and verified co-authors as the contribution source. Do not substitute the person who merged the PR or the merge commit's committer. Confirm the contribution against the included code before assigning credit.
- Preserve identical authors and PR links in the English and Chinese versions of an entry. Use absolute GitHub URLs so the links also work when release notes are mirrored to Gitee.
- If an entry combines work from multiple authors, identify their respective contributions or split independently meaningful changes into separate entries. Do not attribute the maintainer's additional work to an external contributor merely because the entry also includes their PR.
- For a verified external contribution without a PR, link its commit. Do not guess authorship from a display name or an unverified email address.
- Follow the entry-level attribution used by [egui](https://github.com/emilk/egui/releases/tag/0.36.2) and [bat](https://github.com/sharkdp/bat/releases/tag/v0.26.1). Keep the existing release categories and concise user-facing descriptions.
- Example English entry: `Keep the table of contents highlight on the section currently being read. — by [@Catapult291](https://github.com/Catapult291), [#3](https://github.com/TortoTech/torto/pull/3)`.
- 对应中文条目：`目录高亮正确跟随当前阅读的章节。——感谢 [@Catapult291](https://github.com/Catapult291)，[PR #3](https://github.com/TortoTech/torto/pull/3)`。

## Release Channels

- **Beta** — Publish a GitHub prerelease only. Attach the direct Android APKs and the Windows, macOS and Linux downloads with their checksums. Skip Gitee, App Store Connect (including TestFlight and App Store review), the Mac App Store, F-Droid and the Microsoft Store. Do not trigger manual store upload workflows for Beta tags.
- **Stable** — Publish on GitHub and verify the Gitee mirror for supported downloads. Keep Linux downloads on GitHub only. Upload the signed iOS build to App Store Connect and submit it to both TestFlight external testing and App Store review. Publish the signed Android APKs, submit or verify the F-Droid update for both ABIs, and upload the Windows MSIX to the Microsoft Store. Verify each channel separately and report any pending submission or review.

## Beta and Release Candidates

- Use SemVer tags with a lowercase `v`, for example `v0.11.0-beta.1` or `v0.11.0-rc.1`. Packaging accepts sequence numbers 1–49 per stage. Set `[workspace.package].version` in `Cargo.toml` to the full version without the `v` and refresh the workspace package versions in `Cargo.lock` with `cargo update --workspace` before tagging. CI checks the full tag against the package version at that commit.
- Publish a prerelease with a title identical to its tag, the matching bilingual release notes, and both `--prerelease` and `--latest=false`. For an existing annotated tag, use `gh release create v0.11.0-beta.1 --verify-tag --title v0.11.0-beta.1 --notes-file docs/releases/v0.11.0-beta.1.md --prerelease --latest=false`. Never use a stable tag or promote a prerelease to Latest. Publish prereleases before their matching stable version. Promote a tested build by issuing a new stable version without a suffix.
- Before a stable tag, run `python3 scripts/release_version.py fdroid` after updating the workspace version and commit `apps/android/gradle.properties` with the bump. F-Droid reads the literal version code before it can run Gradle.
- Keep the full version in installer filenames, checksums, manifests, app-reported versions and macOS `TortoVersion`. `scripts/release_version.py` supplies the numeric installer metadata. macOS uses numeric bundle versions and stores the full version separately. Windows MSI and Android reserve ordered slots for Beta, RC and stable so a stable build can upgrade an installed prerelease of the same base version. Microsoft Store MSIX packages are built only for stable tags.
- Keep Beta downloads on the same signing and checksum paths as stable downloads. Publish Beta releases on GitHub only and skip Gitee. Verify that GitHub reports `prerelease: true` and Latest stays stable. For RC releases also verify Gitee reports `prerelease: true` and its update manifests appear only after installers are verified. Check both updater channels and the Beta-to-stable upgrade before handing off the release.
