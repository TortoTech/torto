# Local Hayro 0.10.0 patch

Copied from the crates.io Hayro 0.10.0 release at `3edadef18b22fa36c9e836306beac99282fa1ff7` (Apache-2.0 OR MIT). Both original license files are retained. Syntax 0.10.0 remains unmodified. The sibling hayro-interpret directory contains the local transparency group patch.

- The renderer uses upstream `render_into` and its translation-independent image-resolution calculation. The old renderer module, custom `render_region` and decode-vector workaround are removed. Torto constructs pixel-aligned viewports in `crates/formats/src/pdf.rs`; conversion retains the Vello CPU 256 x 4 tile grid and padded union viewport.
- `render_embedded_image` samples a proven isolated opaque decoded image through the same upstream PDF image sampler, with the ordinary crop dimensions. It retains authoritative calibrated/CMYK color decoding and uses explicit single-threaded rendering.
- `RenderCache::with_outline_budget` limits retained outlines and cached misses. The key includes the glyph identifier and ppem. Oversized entries are skipped. `begin_page` releases the interpreter, bitmap glyphs and hinting state at each physical page boundary. Only bounded outlines are retained across pages within one conversion worker and document. General rendering retains upstream cache defaults.

The renderer uses upstream Vello CPU 0.4. The image object number is unsigned in the temporary conversion spool. This does not change the published section or manifest format.

Existing format regressions compare rotation, nonzero page origins, clipping, masks/transparency, isolated-image eligibility, direct-export sampling, and zero/small outline budgets across page resets.
