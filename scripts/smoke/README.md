# macOS startup checks

For the ordinary `.app`'s portable mode, run
`python3 scripts/smoke/macos-portable.py APP_OR_BINARY`. It checks real portable
data and GUI reading before/after folder/app renames, including an exFAT image.
This uses the explicit `--smoke-test-portable` fixture mode. Existing startup
checks below keep their independent profiles and in-memory credentials.

`node scripts/smoke/macos.mjs /absolute/path/Torto.app /absolute/output/directory`

Runs the bundled executable against a fresh shelf, an original generated EPUB
(Chinese/English text and PNG) and PDF (text and vector graphics), then opens
the first book in the shelf window, checks that an explicit new-window request
for the same book reuses it, returns to the shelf, then opens both books in
separate native windows. This exercises duplicate opens during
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
assets. The installer workflow runs this suite on the app copied from the final
DMG for a tag or a manual release rebuild. Ordinary branch and pull request
builds keep the portable profile check. Use the command above for local
startup checks on other macOS versions.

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

# Windows taskbar preview

On a desktop with taskbar previews enabled, maximize the shelf, then minimize
it. Hover over its taskbar thumbnail until Windows shows the full-size preview.
Click the thumbnail and compare the positions of the toolbar and book covers
before and after activation. They should stay in place, without an inset along
the top or left edge.

Repeat with a book in the shelf window and with a separate reader opened by
Shift-clicking a book. Compare a line of text in the preview and restored
window. As a control, cover the maximized reader with another window without
minimizing it and repeat. This checks the saved preview that Windows uses for
minimized windows in addition to the live preview of a background window.

With the shelf visible, Shift-click a book and close the separate reader.
Repeat with the shelf restored and maximized. Watch the exposed top edge
as focus moves in both directions. No system title bar or duplicate caption
buttons should appear, even for one frame. Verify that keyboard navigation
works in the newly focused window after each transition.

## Windows software rendering

Use a new, absolute output directory for each run. With the generated books from
`node scripts/smoke/fixtures.mjs C:\tmp\books`, run
`torto.exe --smoke-test C:\tmp\cpu-check C:\tmp\books\startup.epub` from Command Prompt.
Set one of these environment variables in that prompt before launching the test.

- `set TORTO_GPU_BACKEND=cpu` bypasses wgpu entirely. Use `warp` to test DXGI WARP presentation with CPU-rendered book pages.
- With `TORTO_GPU_BACKEND=auto`, `set TORTO_SMOKE_NO_ADAPTERS=1` simulates adapter selection failure for each backend. Check that the log reaches `gpu.cpu_fallback` and then `gpu.first_present` with `backend=Cpu`.
- `set TORTO_SMOKE_CPU_CAPTURE=1` also writes a composited frame to `cpu.png` in the smoke output directory. Use generated test publications only.

The two `TORTO_SMOKE_*` flags above have no effect outside smoke tests. Close the prompt to discard its settings.
