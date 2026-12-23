# macOS startup checks

For the ordinary `.app`'s portable mode, run
`python3 scripts/smoke/macos-portable.py APP_OR_BINARY`. It checks real portable
data and GUI reading before/after folder/app renames, including an exFAT image.
This uses the explicit `--smoke-test-portable` fixture mode. Existing startup
checks below keep their independent profiles and in-memory credentials.

`node scripts/smoke/macos.mjs /absolute/path/Torto.app /absolute/output/directory`

Runs the bundled executable against a fresh shelf, an original generated EPUB
(Chinese/English text and PNG) and PDF (text and vector graphics), then opens
both books in separate native windows. This exercises duplicate opens during
loading and after presentation, shelf hide/restore, reactivation of a minimized
reader, and closing and reopening one book without losing the other. Run just that scenario with
`TORTO_SMOKE_SECOND_BOOK=/path/to/B torto --smoke-test OUTPUT /path/to/A`.
The runner also launches the bundle through Launch Services (`open -n -W -a`).
The final scenario sends an
EPUB through `open -a APP BOOK` to verify Finder file-open event handling without
passing a book on the application's command line. Each scenario uses a new
profile; it must not reuse an earlier output directory. Node and macOS system
tools are the only script dependencies.

`--smoke-test OUTPUT [BOOK]` opts the ordinary application into the check. It
does not replace the window, GPU, parser or renderer. A successful surface
presentation and GPU completion start a five-second observation period. Book
checks also require the reading texture to have been rendered and presented on
a subsequent frame. Application errors, GPU errors, early exit and the 60-second
internal deadline fail the check. The harness enforces a separate 90-second
deadline in case initialization or the event loop hangs. Missing success reports
and nonzero exits fail, even when `open` itself succeeds.

Reports, console output, GPU information, optional screenshots and newly created
Torto crash reports are retained as workflow artifacts. Screenshot availability
does not decide pass/fail. Both architectures must pass before publishing macOS
assets. Main/manual runs check the built app; tag runs check the app copied out
of the final DMG, without modifying or rebuilding the release afterward.

The runner must provide a working window server and GPU. Lack of either is a
failure, not a silent skip or software-rendering substitution. These checks do
not replace Developer ID signing/notarization or testing downloaded apps under
Gatekeeper on independent Macs. The installer workflow tests macOS 15, not older
systems.

`torto --smoke-test-minimize OUTPUT [BOOK]` also sends the caption button's
minimize viewport command after initial presentation, verifies that the native
window minimized, restores it, and requires five seconds of successful rendering
afterward. `OUTPUT` must be a fresh absolute directory. The report includes
`minimize_check` and `minimize_restored` so a startup-only pass cannot be mistaken
for a minimize/restore pass.

The separate `Test macOS 27 startup` workflow runs on main pushes or manual
dispatch. It builds the ARM64 Release app on macOS 15, transfers the signed app
without rebuilding/re-signing, and runs the same five checks on `xcode-27`.
It checks the actual OS version first because this preview runner label used to
run macOS 26. GitHub currently offers this image only for ARM64. This compatibility
workflow does not publish releases or change the macOS 15 minimum requirement.
