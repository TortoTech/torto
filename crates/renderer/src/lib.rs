//! Compiles immutable page layouts into cheap-to-replay display lists.

#[cfg(test)]
mod blank_lines_tests;
mod citations;
mod decoration;
mod fixed;
#[cfg(test)]
mod heading_tests;
#[cfg(target_os = "ios")]
mod ios_emoji;
#[cfg(test)]
mod table_focus_tests;

use std::ops::Range;
use std::sync::Arc;

use anyrender::{Glyph, NormalizedCoord, PaintScene};
use kurbo::{Affine, BezPath, Circle, Line, Point, Rect, RoundedRect, Shape, Stroke, Vec2};
use parley::FontData;
use parley::layout::{Affinity, BreakReason, ClusterSide};
use peniko::{Blob, Color, Fill, ImageAlphaType, ImageBrush, ImageData, ImageFormat};
use rebook_layout::text_layout::{Cluster, Cursor, Layout, PositionedLayoutItem, Selection};
use rebook_layout::{
    ImagePlacement, PageItem, PageLayout, PageTextStart, QuotePlacement, TablePlacement, TextBrush, TextPlacement,
};
use rebook_publication::{Rgba, SourceAnchor, SourceRange, TextBaseline};

/// Outline expansion per em for missing weight, shared by the reader and UI.
/// Regular to Bold adds 2.5% on each axis. Never thin a heavier face or
/// exceed the reader's full synthetic bold for a light fallback.
pub fn synthetic_embolden_em(actual: f32, requested: f32) -> f64 {
    if !actual.is_finite() || !requested.is_finite() {
        return 0.0;
    }
    0.025 * (f64::from(requested - actual) / 300.0).clamp(0.0, 1.0)
}

/// Inactive focus content is blended toward its paper on every platform.
pub const FOCUS_INACTIVE_OPACITY: f64 = 0.45;

pub const FOCUS_LIST_RADIUS: f32 = 7.0;

pub fn focus_list_tint(dark: bool) -> [u8; 4] {
    if dark { [180, 180, 180, 24] } else { [90, 90, 90, 20] }
}

/// Both the paper under the list and the inactive ink fade use this color.
pub fn focus_list_paper(paper: Rgba, dark: bool) -> [u8; 3] {
    let [r, g, b, a] = focus_list_tint(dark);
    let alpha = u32::from(a);
    let mix = |base: u8, tint: u8| {
        ((u32::from(base) * (255 - alpha) + u32::from(tint) * alpha + 127) / 255) as u8
    };
    [mix(paper.red, r), mix(paper.green, g), mix(paper.blue, b)]
}

/// Which out-of-focus markers survive the foreground pass.
#[derive(Clone, Copy)]
pub enum UnfocusedMarkers {
    Websites(Color),
    All(Color),
}

/// Pointer hit inside one retained text placement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageTextHit {
    pub region_index: usize,
    /// Caret boundary nearest to the pointer, used to determine drag direction.
    pub byte_index: usize,
    /// Logical byte range of the shaped cluster or fixed-page text span under the pointer.
    pub cluster_start: usize,
    pub cluster_end: usize,
}

#[derive(Debug, Clone)]
pub struct MediaReferenceHit {
    pub source: SourceRange,
    pub key: rebook_publication::media_references::MediaKey,
}

/// One durable, single-block piece of a visual text selection.
#[derive(Debug, Clone)]
pub struct PageSelectionFragment {
    pub range: SourceRange,
    pub quote: String,
    pub rects: Vec<Rect>,
}

/// Raster content for the top-most image under a page coordinate.
/// Downsampled display rasters retain their original resource in `origin`.
#[derive(Clone)]
pub struct PageImageHit {
    pub source: Option<SourceRange>,
    pub origin: Option<rebook_layout::RasterOrigin>,
    pub formula: Option<rebook_publication::MathSource>,
    pub bounds: Rect,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u8]>,
}

/// Paint style for connecting one semantic quote across continuously stitched pages.
#[derive(Clone, Copy)]
pub struct PageQuoteBridge {
    pub x: f32,
    pub width: f32,
    pub color: Color,
}

/// Retained drawing commands for one page. No parsing, shaping, or pagination
/// occurs while this list is replayed.
#[derive(Clone)]
pub struct PageDisplayList {
    fixed: Vec<fixed::State>,
    paper: Option<(Rect, f64)>,
    width: u32,
    height: u32,
    content_top: Option<f32>,
    content_bottom: Option<f32>,
    leading_gap: f32,
    background: Color,
    commands: Vec<DisplayCommand>,
    text_regions: Vec<TextRegion>,
    inline_content_regions: Vec<InlineContentRegion>,
    table_regions: Vec<TableRegion>,
    figure_regions: Vec<FigureRegion>,
    quote_regions: Vec<QuoteRegion>,
    footnote_regions: Vec<FootnoteRegion>,
    text_groups: Vec<SourceTextGroup>,
}

#[derive(Clone)]
struct SourceTextGroup {
    additional_sources: Vec<SourceRange>,
    source: SourceRange,
    commands: Range<usize>,
    regions: Range<usize>,
    inline_regions: Range<usize>,
    footnotes: Range<usize>,
}

#[derive(Clone)]
struct InlineContentRegion {
    bounds: Rect,
    source: SourceRange,
}

#[derive(Clone)]
struct FigureRegion {
    bounds: Rect,
    sources: Vec<SourceRange>,
}

#[derive(Clone)]
struct TableRegion {
    bounds: Rect,
    sources: Vec<SourceRange>,
    continued_before: bool,
    continued_after: bool,
}

#[derive(Clone)]
struct QuoteRegion {
    bounds: Rect,
    sources: Vec<SourceRange>,
    continued_before: bool,
    continued_after: bool,
    accent_x: f32,
    accent_width: f32,
    accent: Color,
}

#[derive(Clone)]
struct FootnoteRegion {
    website: Option<String>,
    bounds: Rect,
    activation_bar_y: f64,
    source: Option<SourceRange>,
    citation_number: u32,
    reference_number: u32,
    reference_owner: Option<u64>,
    citation_glyphs: Vec<GlyphCommand>,
}

const FOOTNOTE_ICON_CENTER_ABOVE_BASELINE: f32 = 0.68;

/// Shared reading-reference accent for native and desktop surfaces.
pub fn reference_color(dark: bool) -> [u8;4] {
    if dark {[96,165,250,255]}else{[37,99,235,255]}
}

/// Shared saved highlight fill color (RGBA8), aligned across desktop and mobile.
pub const ANNOTATION_HIGHLIGHT_COLOR: [u8; 4] = [96, 165, 250, 72];
/// Shared temporary text selection fill color (RGBA8).
pub const TEXT_SELECTION_COLOR: [u8; 4] = [68, 137, 103, 72];
/// Shared text selection handle accent color (RGBA8).
pub const TEXT_SELECTION_HANDLE_COLOR: [u8; 4] = [68, 137, 103, 255];
/// Shared thought underline stroke color (RGBA8).
pub const THOUGHT_UNDERLINE_COLOR: [u8; 4] = [140, 140, 142, 255];

fn footnote_activation_bar_y(
    origin_y: f32,
    metrics: rebook_layout::text_layout::LineMetrics,
) -> f64 {
    // Center the short indicator on the body line's lower boundary rather than
    // under the superscript glyph. This leaves layout and line spacing intact.
    f64::from(origin_y + metrics.block_max_coord - 1.0)
}

fn paint_footnote_activation_bar(
    scene: &mut impl PaintScene,
    footnote: &FootnoteRegion,
    color: Color,
    transform: Affine,
) {
    let y = footnote.activation_bar_y;
    let width = footnote.bounds.width().clamp(12.0, 16.0);
    let x = footnote.bounds.center().x;
    let bar = RoundedRect::from_rect(Rect::new(x - width * 0.5, y, x + width * 0.5, y + 2.0), 1.0);
    scene.fill(Fill::NonZero, transform, color, None, &bar);
}

fn footnote_icon_bounds(center_x: f32, baseline: f32, font_size: f32) -> Rect {
    let size = (font_size * 0.78).clamp(8.0, 12.0);
    // Footnote sources are not uniform: some books use a superscript link while
    // others embed a normal-baseline inline note. The replacement icon should
    // occupy one stable optical superscript position regardless of that source
    // encoding. A center slightly over two thirds of its diameter above the
    // text baseline aligns with the upper half of both CJK em boxes and Latin
    // cap height without changing the placement of ordinary superscript text.
    let center_y = baseline - size * FOOTNOTE_ICON_CENTER_ABOVE_BASELINE;
    Rect::new(
        f64::from(center_x - size / 2.0),
        f64::from(center_y - size / 2.0),
        f64::from(center_x + size / 2.0),
        f64::from(center_y + size / 2.0),
    )
}

fn paint_footnote_region(
    scene: &mut impl PaintScene,
    footnote: &FootnoteRegion,
    color: Color,
    transform: Affine,
) {
    if footnote.website.is_some() {
        let bounds = footnote.bounds;
        let center = bounds.center();
        let radius = bounds.width().min(bounds.height()) * 0.5;
        scene.stroke(
            &Stroke::new(1.1),
            transform,
            color,
            None,
            &Circle::new(center, radius),
        );
        scene.stroke(
            &Stroke::new(1.0),
            transform,
            color,
            None,
            &kurbo::Ellipse::new(center, (radius * 0.45, radius), 0.0),
        );
        scene.stroke(
            &Stroke::new(1.0),
            transform,
            color,
            None,
            &Line::new((bounds.x0, center.y), (bounds.x1, center.y)),
        );
        return;
    }
    if !footnote.citation_glyphs.is_empty() {
        for glyphs in &footnote.citation_glyphs {
            let mut glyphs = glyphs.clone();
            glyphs.color = color;
            DisplayCommand::Glyphs(glyphs).paint(scene, transform);
        }
        return;
    }
    let bounds = footnote.bounds;
    let circle = Circle::new(bounds.center(), bounds.width().min(bounds.height()) * 0.5);
    scene.stroke(&Stroke::new(1.15), transform, color, None, &circle);
    let center_x = bounds.center().x;
    let dot = Rect::new(
        center_x - 0.7,
        bounds.y0 + 2.0,
        center_x + 0.7,
        bounds.y0 + 3.4,
    );
    scene.fill(Fill::NonZero, transform, color, None, &dot);
    scene.stroke(
        &Stroke::new(1.2),
        transform,
        color,
        None,
        &Line::new((center_x, bounds.y0 + 5.0), (center_x, bounds.y1 - 2.0)),
    );
}

const HIGHLIGHT_VERTICAL_OVERLAP: f64 = 0.5;

fn source_range_highlight_path(rects: impl IntoIterator<Item = Rect>) -> BezPath {
    let mut path = BezPath::new();
    for rect in rects {
        let rect = Rect::new(
            rect.x0,
            rect.y0 - HIGHLIGHT_VERTICAL_OVERLAP,
            rect.x1,
            rect.y1 + HIGHLIGHT_VERTICAL_OVERLAP,
        );
        path.extend(rect.path_elements(0.0));
    }
    path
}

impl PageDisplayList {
    pub fn media_reference_at(&self, x: f32, y: f32) -> Option<MediaReferenceHit> {
        self.text_regions.iter().rev().find_map(|region| {
            let TextRegion::Shaped(region) = region else { return None };
            let hit = region.hit_test(x, y, true)?;
            let reference = region.media_references.iter().find(|r|
                r.range.start < hit.cluster_end && r.range.end > hit.cluster_start)?;
            Some(MediaReferenceHit {
                source: region.source_range_for_bytes(reference.range.clone())?,
                key: reference.key.clone(),
            })
        })
    }

    /// Apply a local reflow correction to a paragraph, including its hit-test
    /// geometry. Other source blocks and the page's scroll geometry stay fixed.
    pub fn translate_source_text(&self, range: &SourceRange, dy: f32) -> Self {
        let mut page = self.clone();
        let delta = Vec2::new(0.0, f64::from(dy));
        let transform = Affine::translate(delta);
        for group in &self.text_groups {
            if !std::iter::once(&group.source)
                .chain(&group.additional_sources)
                .any(|source| {
                    source.start.spine == range.start.spine && source.start.node == range.start.node
                })
            {
                continue;
            }
            for command in &mut page.commands[group.commands.clone()] {
                match command {
                    DisplayCommand::Glyphs(c) => c.transform = transform * c.transform,
                    DisplayCommand::Image(c) => {
                        c.transform = transform * c.transform;
                        c.bounds = c.bounds + delta;
                    }
                    DisplayCommand::FillRect(c) => c.rect = c.rect + delta,
                    DisplayCommand::FillRoundedRect(c) => {
                        c.rect = RoundedRect::from_rect(c.rect.rect() + delta, c.rect.radii())
                    }
                    DisplayCommand::Rule(c) => {
                        c.start.1 += f64::from(dy);
                        c.end.1 += f64::from(dy);
                    }
                }
            }
            for region in &mut page.text_regions[group.regions.clone()] {
                if let TextRegion::Shaped(r) = region {
                    r.origin_y += dy;
                }
            }
            for region in &mut page.inline_content_regions[group.inline_regions.clone()] {
                region.bounds = region.bounds + delta;
            }
            for region in &mut page.footnote_regions[group.footnotes.clone()] {
                region.bounds = region.bounds + delta;
                region.activation_bar_y += f64::from(dy);
                for glyphs in &mut region.citation_glyphs {
                    glyphs.transform = transform * glyphs.transform;
                }
            }
        }
        page
    }
    /// Logical width of the compiled page.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Logical height of the compiled page.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Top edge of retained page content in logical page coordinates.
    pub fn content_top(&self) -> Option<f32> {
        self.content_top
    }

    /// Bottom edge of the retained page content in logical page coordinates.
    ///
    /// Unlike the page height, this excludes unused pagination space after the
    /// final text line or image.
    pub fn content_bottom(&self) -> Option<f32> {
        self.content_bottom
    }

    /// Semantic spacing removed when the first block was moved to this page.
    pub fn leading_gap(&self) -> f32 {
        self.leading_gap
    }

    /// Number of retained commands, useful for diagnostics.
    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    /// Number of source-backed text placements on this logical page.
    pub fn text_region_count(&self) -> usize {
        self.text_regions.len()
    }

    /// Bounds of retained raster page content in logical page coordinates.
    pub fn image_bounds(&self) -> Option<Rect> {
        self.commands
            .iter()
            .filter_map(|command| match command {
                DisplayCommand::Image(command) => Some(command.bounds),
                DisplayCommand::Glyphs(_)
                | DisplayCommand::FillRect(_)
                | DisplayCommand::FillRoundedRect(_)
                | DisplayCommand::Rule(_) => None,
            })
            .reduce(|bounds, next| bounds.union(next))
    }

    /// Deferred requests and their stable geometry, including inline/table images.
    pub fn deferred_rasters(&self) -> impl Iterator<Item = (&rebook_layout::DeferredRaster, Rect)> {
        self.commands.iter().filter_map(|command| match command {
            DisplayCommand::Image(image) => image.deferred.as_ref().map(|r| (r, image.bounds)),
            _ => None,
        })
    }

    /// Draw intersecting rasters while preserving page-mask order. Return exactly
    /// the blobs encoded into the scene, so later cache eviction cannot change
    /// its image-atlas input.
    pub fn paint_image_layer_in(
        &self,
        scene: &mut impl PaintScene,
        offset_x: f32,
        clip: Option<Rect>,
    ) -> Vec<ImageData> {
        self.paint_image_layer_with_patch(scene, offset_x, clip, None)
    }

    /// A worker-rendered fixed-page viewport replaces pixels before translated
    /// masks/glyphs and interaction overlays, preserving their paint order.
    pub fn paint_image_layer_with_patch(
        &self,
        scene: &mut impl PaintScene,
        offset_x: f32,
        clip: Option<Rect>,
        patch: Option<(&ImageData, Rect, Color)>,
    ) -> Vec<ImageData> {
        self.paint_image_layer_with_focus(scene, offset_x, clip, patch, None)
    }

    pub fn paint_image_layer_with_focus(
        &self,
        scene: &mut impl PaintScene,
        offset_x: f32,
        clip: Option<Rect>,
        patch: Option<(&ImageData, Rect, Color)>,
        focused_ranges: Option<&[SourceRange]>,
    ) -> Vec<ImageData> {
        self.paint_image_layer_for_device(
            scene, offset_x, clip, patch, focused_ranges, Affine::IDENTITY,
        )
    }

    /// `to_device` includes only transforms applied *after* recording this scene.
    /// Fixed images need the final pixel grid even when replay happens later.
    pub fn paint_image_layer_for_device(
        &self,
        scene: &mut impl PaintScene,
        offset_x: f32,
        clip: Option<Rect>,
        patch: Option<(&ImageData, Rect, Color)>,
        focused_ranges: Option<&[SourceRange]>,
        to_device: Affine,
    ) -> Vec<ImageData> {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        if !self.fixed.is_empty() {
            return self.paint_fixed(scene, transform, to_device, clip, |r| r.best_ready());
        }
        let focused_owners: Vec<u64> = focused_ranges
            .map(|ranges| {
                ranges
                    .iter()
                    .map(rebook_publication::source_block_identity)
                    .collect()
            })
            .unwrap_or_default();
        let mut images = Vec::new();
        for command in &self.commands {
            if let DisplayCommand::Image(image) = command {
                let grayscale = focused_ranges.is_some()
                    && !image.source.as_ref().is_some_and(|src| {
                        let owner = rebook_publication::source_block_identity(src);
                        focused_owners.contains(&owner)
                    });
                let painted = if clip.is_none_or(|clip| image.bounds.intersect(clip).area() > 0.0) {
                    if grayscale {
                        image.paint_ready_grayscale(scene, transform)
                    } else {
                        image.paint_ready(scene, transform)
                    }
                } else {
                    None
                };
                if let Some(data) = painted {
                    images.push(data);
                    if let Some((data, bounds, _background)) = patch
                        && image.bounds.inflate(0.5, 0.5).contains_rect(bounds)
                    {
                        scene.push_clip_layer(Fill::NonZero, transform, &image.bounds);
                        scene.draw_image(
                            ImageBrush::new(data.clone()).as_ref(),
                            transform
                                * Affine::translate((bounds.x0, bounds.y0))
                                * Affine::scale_non_uniform(
                                    bounds.width() / f64::from(data.width),
                                    bounds.height() / f64::from(data.height),
                                ),
                        );
                        scene.pop_layer();
                        images.push(data.clone());
                    }
                }
            } else if command.paints_below_source_overlays() {
                command.paint(scene, transform);
            }
        }
        images
    }

    /// Returns a deterministic hash of which images on this page are focused
    /// (color) vs unfocused (grayscale), so retained GPU image layers only
    /// invalidate when an image's color/grayscale state actually changes.
    pub fn focus_image_state_hash(&self, focused_ranges: &[SourceRange]) -> u64 {
        let focused_owners: Vec<u64> = focused_ranges
            .iter()
            .map(rebook_publication::source_block_identity)
            .collect();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut any_image = false;
        for command in &self.commands {
            if let DisplayCommand::Image(image) = command {
                any_image = true;
                let in_focus = image.source.as_ref().is_some_and(|src| {
                    let owner = rebook_publication::source_block_identity(src);
                    focused_owners.contains(&owner)
                });
                hash ^= u64::from(in_focus) + 1;
                hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        if any_image { hash } else { 0 }
    }

    /// Raster resources referenced by this retained page.
    ///
    /// The desktop GPU renderer uses these handles to refresh Vello's image
    /// atlas before replaying a scene. Cloning an [`ImageData`] is cheap and
    /// preserves the blob identity encoded into the Vello scene.
    pub fn image_data(&self) -> impl Iterator<Item = ImageData> + '_ {
        self.commands.iter().filter_map(|command| match command {
            DisplayCommand::Image(command) => command.ready_data(),
            DisplayCommand::Glyphs(_)
            | DisplayCommand::FillRect(_)
            | DisplayCommand::FillRoundedRect(_)
            | DisplayCommand::Rule(_) => None,
        })
    }

    /// Includes on-page rasters and original formula pixels retained for copy.
    /// Pointer identities permit callers to count shared RGBA allocations once.
    pub fn raster_allocations(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.commands
            .iter()
            .filter_map(|command| match command {
                DisplayCommand::Image(command) if command.deferred.is_none() => Some([
                    (command.pixels.as_ptr() as usize, command.pixels.len()),
                    (
                        command.image.image.data.as_ref().as_ptr() as usize,
                        command.image.image.data.len(),
                    ),
                ]),
                _ => None,
            })
            .flatten()
    }

    /// Approximate retained layout/command bytes, excluding shared font and
    /// raster blobs. Shaping internals use a conservative per-byte estimate.
    pub fn estimated_layout_bytes(&self) -> usize {
        self.accumulate_layout_bytes(&mut std::collections::HashSet::new())
    }

    /// Accumulates several pages without counting shared shaped paragraphs twice.
    pub fn accumulate_layout_bytes(&self, layouts: &mut std::collections::HashSet<usize>) -> usize {
        fn allocation<T>(items: &Vec<T>) -> usize {
            items.capacity() * std::mem::size_of::<T>()
        }
        let mut bytes = std::mem::size_of::<Self>()
            + allocation(&self.commands)
            + allocation(&self.fixed)
            + self
                .fixed
                .iter()
                .map(|state| std::mem::size_of_val(state.clips.as_ref()))
                .sum::<usize>()
            + allocation(&self.text_regions)
            + allocation(&self.inline_content_regions)
            + allocation(&self.table_regions)
            + allocation(&self.figure_regions)
            + allocation(&self.quote_regions)
            + allocation(&self.footnote_regions)
            + allocation(&self.text_groups);
        bytes += self
            .text_groups
            .iter()
            .map(|group| allocation(&group.additional_sources))
            .sum::<usize>();
        bytes += self.figure_regions.iter().map(|figure| allocation(&figure.sources)).sum::<usize>();
        for command in &self.commands {
            if let DisplayCommand::Glyphs(command) = command {
                bytes += command.glyphs.len() * std::mem::size_of::<Glyph>()
                    + std::mem::size_of_val(command.normalized_coords.as_ref());
            }
        }
        for region in &self.text_regions {
            bytes += match region {
                TextRegion::Shaped(region)
                    if layouts.insert(Arc::as_ptr(&region.layout) as usize) =>
                {
                    region.text.len().saturating_mul(64)
                }
                TextRegion::Fixed(region) => {
                    region.text.len() + std::mem::size_of_val(region.spans.as_ref())
                        + region.spans.iter().filter_map(|s| s.shape.as_deref()).map(std::mem::size_of_val).sum::<usize>()
                }
                _ => 0,
            };
        }
        bytes
    }

    /// Returns the top-most retained raster image under the given page coordinate.
    pub fn image_at(&self, x: f32, y: f32) -> Option<PageImageHit> {
        if self.paper.is_some() && self.hit_test_text(x, y, true).is_some() {
            return None;
        }
        let point = kurbo::Point::new(f64::from(x), f64::from(y));
        self.commands
            .iter()
            .enumerate()
            .rev()
            .find_map(|(index, command)| match command {
                DisplayCommand::Image(command)
                    if command.interactive
                        && command.bounds.contains(point)
                        && self.fixed.get(index).is_none_or(|state| {
                            let local = state.transform.inverse() * point;
                            Rect::new(0., 0., command.width as f64, command.height as f64)
                                .contains(command.transform.inverse() * local)
                                && command.clip.is_none_or(|clip| clip.contains(local))
                                && state
                                    .clips
                                    .iter()
                                    .all(|(m, r)| r.contains(m.inverse() * point))
                        }) =>
                {
                    let ready = command
                        .deferred
                        .as_ref()
                        .and_then(|request| request.ready());
                    Some(PageImageHit {
                        source: command.source.clone(),
                        origin: ready
                            .as_ref()
                            .map_or_else(|| command.origin.clone(), |r| r.origin.clone()),
                        formula: command.formula.clone(),
                        bounds: command.bounds,
                        width: ready.as_ref().map_or(command.width, |r| r.width),
                        height: ready.as_ref().map_or(command.height, |r| r.height),
                        pixels: ready.map_or_else(|| Arc::clone(&command.pixels), |r| r.pixels),
                    })
                }
                DisplayCommand::Glyphs(_)
                | DisplayCommand::Image(_)
                | DisplayCommand::FillRect(_)
                | DisplayCommand::FillRoundedRect(_)
                | DisplayCommand::Rule(_) => None,
            })
    }

    /// Resolves source-backed block images to page-coordinate rectangles.
    pub fn image_source_rects(&self, ranges: &[SourceRange]) -> Vec<Rect> {
        self.commands
            .iter()
            .filter_map(|command| match command {
                DisplayCommand::Image(command)
                    if command
                        .source
                        .as_ref()
                        .is_some_and(|source| ranges.iter().any(|range| range == source)) =>
                {
                    Some(command.bounds)
                }
                DisplayCommand::Glyphs(_)
                | DisplayCommand::Image(_)
                | DisplayCommand::FillRect(_)
                | DisplayCommand::FillRoundedRect(_)
                | DisplayCommand::Rule(_) => None,
            })
            .collect()
    }

    /// Source content intersecting a viewport band, including image-only blocks.
    pub fn visible_content_sources(&self, top: f32, bottom: f32) -> Vec<SourceRange> {
        if top <= 0.0 && bottom >= self.height as f32 {
            return self.content_sources();
        }
        let intersects = |rect: &Rect| rect.y1 > f64::from(top) && rect.y0 < f64::from(bottom);
        let mut ranges = Vec::new();
        for index in 0..self.text_region_count() {
            if let Some(bytes) = self.text_region_visible_range(index)
                && let Some(range) = self.text_region_source_range(index, bytes)
                && self
                    .source_rects(std::slice::from_ref(&range))
                    .iter()
                    .any(intersects)
                && !ranges.contains(&range)
            {
                ranges.push(range);
            }
        }
        for command in &self.commands {
            if let DisplayCommand::Image(image) = command
                && intersects(&image.bounds)
                && let Some(range) = &image.source
                && !ranges.contains(range)
            {
                ranges.push(range.clone());
            }
        }
        ranges
    }

    /// Sources on this complete layout page, without shaping selection geometry.
    /// Translation uses this envelope to prepare later blocks on visible pages.
    pub fn content_sources(&self) -> Vec<SourceRange> {
        let mut ranges = Vec::new();
        for index in 0..self.text_region_count() {
            if let Some(bytes) = self.text_region_visible_range(index)
                && let Some(range) = self.text_region_source_range(index, bytes)
                && !ranges.contains(&range)
            {
                ranges.push(range);
            }
        }
        for command in &self.commands {
            if let DisplayCommand::Image(image) = command
                && let Some(range) = &image.source
                && !ranges.contains(range)
            {
                ranges.push(range.clone());
            }
        }
        ranges
    }

    /// Visible UTF-8 byte range for a retained text placement.
    pub fn text_region_visible_range(&self, region_index: usize) -> Option<Range<usize>> {
        self.text_regions
            .get(region_index)
            .and_then(TextRegion::visible_byte_range)
    }

    /// Full shaped text retained for a source-backed region.
    pub fn text_region_text(&self, region_index: usize) -> Option<&str> {
        self.text_regions.get(region_index).map(TextRegion::text)
    }

    /// Full selectable byte range, including text outside this logical page's
    /// visible line slice when a paragraph continues onto another page.
    pub fn text_region_selectable_range(&self, region_index: usize) -> Option<Range<usize>> {
        self.text_regions
            .get(region_index)
            .map(TextRegion::selectable_byte_range)
    }

    /// Display-only separator between fragments of the same shaped paragraph.
    pub fn text_region_joiner(
        &self,
        previous: &Self,
        previous_index: usize,
        index: usize,
    ) -> Option<&str> {
        let TextRegion::Shaped(left) = previous.text_regions.get(previous_index)? else {
            return None;
        };
        let TextRegion::Shaped(right) = self.text_regions.get(index)? else {
            return None;
        };
        if !Arc::ptr_eq(&left.layout, &right.layout) {
            return None;
        }
        let end = left.visible_byte_range()?.end;
        let start = right.visible_byte_range()?.start;
        right.text.get(end..start)
    }

    /// Maps a byte range in retained text to its durable authored source range.
    pub fn text_region_source_range(
        &self,
        region_index: usize,
        byte_range: Range<usize>,
    ) -> Option<SourceRange> {
        self.text_regions
            .get(region_index)?
            .source_range_for_bytes(byte_range)
    }

    /// Returns the visible byte intersection of a durable source range in one
    /// retained text region.
    pub fn text_region_byte_range_for_source(
        &self,
        region_index: usize,
        range: &SourceRange,
    ) -> Option<Range<usize>> {
        self.text_regions
            .get(region_index)?
            .byte_range_for_source(range)
    }

    /// Returns the first durable source range visible on this page.
    ///
    /// This is used as the primary reading-position anchor. Unlike page numbers,
    /// the source range survives viewport, font, and pagination changes.
    pub fn leading_source_range(&self) -> Option<SourceRange> {
        self.text_regions
            .iter()
            .find_map(TextRegion::visible_source_range)
    }

    /// Keep the same character through repeated resizes while it is still on
    /// the first line. Recapturing the new line's first word each time drifts.
    pub fn leading_text_start(&self, previous: Option<&PageTextStart>) -> Option<PageTextStart> {
        let TextRegion::Shaped(region) = self.text_regions.first()? else { return None };
        let visible = region.visible_byte_range()?;
        let line = region.lines.clone().filter_map(|i| region.layout.get(i))
            .find(|line| line.text_range().contains(&visible.start))?;
        let top = f64::from(region.origin_y + line.metrics().block_min_coord);
        if self.table_regions.iter().any(|table| table.bounds.y0 < top && table.bounds.y1 <= top)
            || self.commands.iter().any(|command| matches!(command,
                DisplayCommand::Image(image) if image.bounds.y0 < top && image.bounds.y1 <= top))
        {
            return None;
        }
        if let Some(previous) = previous
            && line.text_range().contains(&previous.byte)
            && previous.text == region.text
            && self.text_regions.iter().any(|item| matches!(item, TextRegion::Shaped(part)
                if Arc::ptr_eq(&part.layout, &region.layout) && part.source == previous.source))
        {
            return Some(previous.clone());
        }
        let byte = visible.start;
        let end = byte + region.text[byte..].chars().next()?.len_utf8();
        Some(PageTextStart {
            source: region.source.clone(),
            text: region.text.clone(),
            byte,
            anchor: region.source_range_for_bytes(byte..end)?,
        })
    }

    /// Returns the source-backed block nearest a vertical page coordinate.
    /// Continuous readers use this to persist the paragraph, table, or image at
    /// the top of the viewport instead of falling back to the page's first block.
    pub fn source_range_nearest_y(&self, y: f32) -> Option<SourceRange> {
        let mut nearest: Option<(f32, SourceRange)> = None;
        let mut consider = |distance: f32, range: SourceRange| {
            if nearest
                .as_ref()
                .is_none_or(|(current, _)| distance < *current)
            {
                nearest = Some((distance, range));
            }
        };
        for region in &self.text_regions {
            if let Some(range) = region.visible_source_range() {
                consider(region.vertical_distance(y), range);
            }
        }
        for table in &self.table_regions {
            if let Some(range) = table.sources.first() {
                consider(vertical_rect_distance(table.bounds, y), range.clone());
            }
        }
        for command in &self.commands {
            if let DisplayCommand::Image(image) = command
                && let Some(source) = &image.source
            {
                consider(vertical_rect_distance(image.bounds, y), source.clone());
            }
        }
        nearest.map(|(_, range)| range)
    }

    /// Hit-tests source-backed text. Exact mode is used when a drag starts;
    /// nearest mode lets a drag extend naturally through line/column whitespace.
    pub fn hit_test_text(&self, x: f32, y: f32, exact: bool) -> Option<PageTextHit> {
        if self.paper.is_some() {
            return self.hit_fixed(x, y, exact);
        }
        let direct = self
            .text_regions
            .iter()
            .enumerate()
            .filter(|(_, region)| {
                exact || matches!(region, TextRegion::Shaped(region) if region.fragmented)
            })
            .find_map(|(index, region)| {
                region.hit_test(x, y, true).map(|hit| PageTextHit {
                    region_index: index,
                    byte_index: hit.byte_index,
                    cluster_start: hit.cluster_start,
                    cluster_end: hit.cluster_end,
                })
            });
        if direct.is_some() || exact {
            return direct;
        }

        self.text_regions
            .iter()
            .enumerate()
            .min_by(|(_, left), (_, right)| {
                left.vertical_distance(y)
                    .total_cmp(&right.vertical_distance(y))
                    .then_with(|| match (left, right) {
                        (TextRegion::Shaped(left), TextRegion::Shaped(right))
                            if left.fragmented && Arc::ptr_eq(&left.layout, &right.layout) =>
                        {
                            left.cursor_distance(x, y).cmp(&right.cursor_distance(x, y))
                        }
                        _ => std::cmp::Ordering::Equal,
                    })
            })
            .and_then(|(index, region)| {
                region.hit_test(x, y, false).map(|hit| PageTextHit {
                    region_index: index,
                    byte_index: hit.byte_index,
                    cluster_start: hit.cluster_start,
                    cluster_end: hit.cluster_end,
                })
            })
    }

    /// Resolves a byte range in one retained placement to source anchors,
    /// selected text, and page-coordinate rectangles.
    pub fn selection_fragment(
        &self,
        region_index: usize,
        byte_range: Range<usize>,
    ) -> Option<PageSelectionFragment> {
        self.text_regions
            .get(region_index)?
            .selection_fragment(byte_range)
    }

    /// Source identities participating in text, image, table and quote geometry.
    /// Continuous readers can index candidate pages without computing rectangles.
    /// Exact intersections must still be resolved by the geometry query methods.
    pub fn geometry_sources(&self) -> impl Iterator<Item = &SourceRange> {
        self.text_regions
            .iter()
            .map(|region| match region {
                TextRegion::Shaped(region) => &region.source,
                TextRegion::Fixed(region) => &region.source,
            })
            .chain(
                self.inline_content_regions
                    .iter()
                    .map(|region| &region.source),
            )
            .chain(self.table_regions.iter().flat_map(|region| &region.sources))
            .chain(self.figure_regions.iter().flat_map(|region| &region.sources))
            .chain(self.quote_regions.iter().flat_map(|region| &region.sources))
            .chain(self.commands.iter().filter_map(|command| match command {
                DisplayCommand::Image(image) => image.source.as_ref(),
                _ => None,
            }))
    }

    /// Resolves durable source ranges to page-coordinate highlight rectangles.
    pub fn source_rects(&self, ranges: &[SourceRange]) -> Vec<Rect> {
        let mut rects = self
            .text_regions
            .iter()
            .flat_map(|region| {
                ranges
                    .iter()
                    .filter_map(|range| region.byte_range_for_source(range))
                    .flat_map(|range| region.selection_rects(range))
            })
            .chain(
                self.inline_content_regions
                    .iter()
                    .filter(|region| ranges.iter().any(|range| range == &region.source))
                    .map(|region| region.bounds),
            )
            .collect::<Vec<_>>();
        rects.sort_by(|left, right| {
            left.y0
                .total_cmp(&right.y0)
                .then_with(|| left.x0.total_cmp(&right.x0))
        });
        rects
    }

    /// Presentation-only spaces between joined source fragments have no durable
    /// source anchor. Paint them only when both adjacent boundaries are selected;
    /// keep source geometry for copying, hit testing, and single-fragment marks.
    fn selected_separator_rects(&self, ranges: &[SourceRange]) -> Vec<Rect> {
        let mut rects = Vec::new();
        for pair in self.text_regions.windows(2) {
            let [TextRegion::Shaped(left), TextRegion::Shaped(right)] = pair else {
                continue;
            };
            if !left.fragmented
                || !right.fragmented
                || !Arc::ptr_eq(&left.layout, &right.layout)
                || left.origin_x != right.origin_x
                || left.origin_y != right.origin_y
                || left.lines != right.lines
                || left.source_text_end >= right.source_text_start
            {
                continue;
            }
            let gap = left.source_text_end..right.source_text_start;
            if !left.text.get(gap.clone()).is_some_and(|text| {
                text.chars()
                    .all(|ch| ch.is_whitespace() && !matches!(ch, '\n' | '\r'))
            }) || !ranges.iter().any(|range| {
                range.end.text_offset >= left.source.end.text_offset
                    && left
                        .byte_range_for_source(range)
                        .is_some_and(|bytes| bytes.end == gap.start)
            }) || !ranges.iter().any(|range| {
                range.start.text_offset <= right.source.start.text_offset
                    && right
                        .byte_range_for_source(range)
                        .is_some_and(|bytes| bytes.start == gap.end)
            }) {
                continue;
            }
            rects.extend(left.selection_rects(gap));
        }
        rects
    }

    /// Resolves table cell source ranges to their complete table-chunk bounds.
    pub fn source_table_bounds(&self, ranges: &[SourceRange]) -> Vec<Rect> {
        self.table_regions
            .iter()
            .filter(|table| {
                table
                    .sources
                    .iter()
                    .any(|source| ranges.iter().any(|range| range == source))
            })
            .map(|table| table.bounds)
            .collect()
    }

    /// Resolves quote child ranges to their complete semantic card bounds.
    pub fn source_quote_bounds(&self, ranges: &[SourceRange]) -> Vec<Rect> {
        self.quote_regions
            .iter()
            .filter(|quote| {
                quote
                    .sources
                    .iter()
                    .any(|source| ranges.iter().any(|range| range == source))
            })
            .map(|quote| quote.bounds)
            .collect()
    }

    /// Resolves a semantic quote or preformatted text range to one rectangular
    /// block suitable for focus-mode activation painting.
    pub fn source_block_bounds(&self, ranges: &[SourceRange]) -> Option<Rect> {
        let quote = self.source_quote_bounds(ranges);
        if !quote.is_empty() {
            return quote.into_iter().reduce(|bounds, next| bounds.union(next));
        }
        self.text_regions
            .iter()
            .filter_map(|region| {
                ranges
                    .iter()
                    .find_map(|range| region.block_bounds_for_source(range))
            })
            .reduce(|bounds, next| bounds.union(next))
            .map(|bounds| {
                Rect::new(
                    bounds.x0 - 8.0,
                    bounds.y0 - 6.0,
                    bounds.x1 + 8.0,
                    bounds.y1 + 6.0,
                )
            })
    }

    /// Paints one opaque rounded-rectangle activation fill below page text.
    pub fn paint_source_block_background(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        color: Color,
        offset_x: f32,
    ) {
        let Some(bounds) = self.source_block_bounds(ranges) else {
            return;
        };
        let background = RoundedRect::from_rect(bounds, 7.0);
        scene.fill(
            Fill::NonZero,
            Affine::translate((f64::from(offset_x), 0.0)),
            color,
            None,
            &background,
        );
    }

    /// Returns the accent style when this page and `next` are consecutive
    /// slices of the same semantic quotation.
    pub fn quote_bridge_to(&self, next: &Self) -> Option<PageQuoteBridge> {
        let trailing = self
            .quote_regions
            .iter()
            .rev()
            .find(|quote| quote.continued_after)?;
        let leading = next
            .quote_regions
            .iter()
            .find(|quote| quote.continued_before)?;
        if trailing.sources.is_empty()
            || trailing.sources != leading.sources
            || (trailing.accent_x - leading.accent_x).abs() > 0.5
            || (trailing.accent_width - leading.accent_width).abs() > 0.5
        {
            return None;
        }
        Some(PageQuoteBridge {
            x: trailing.accent_x,
            width: trailing.accent_width,
            color: trailing.accent,
        })
    }

    /// Returns the union of text, image, and table geometry belonging to the
    /// supplied semantic source ranges.
    pub fn source_content_bounds(&self, ranges: &[SourceRange]) -> Option<Rect> {
        self.source_rects(ranges)
            .into_iter()
            .chain(self.text_regions.iter().filter_map(|region| {
                let TextRegion::Shaped(region) = region else { return None };
                region.marker_bounds_for_sources(ranges)
            }))
            .chain(self.image_source_rects(ranges))
            .chain(self.source_table_bounds(ranges))
            .chain(self.source_quote_bounds(ranges))
            .chain(self.figure_regions.iter().filter(|figure| figure.sources.iter()
                .any(|source| ranges.iter().any(|range| range == source)))
                .map(|figure| figure.bounds))
            .reduce(|bounds, next| bounds.union(next))
    }

    /// Baseline of the first visible text line intersecting a source range.
    /// Unlike selection-box edges this tracks actual text when mixed-font line
    /// metrics change during reflow.
    pub fn source_text_baseline(&self, range: &SourceRange) -> Option<f32> {
        self.text_regions.iter().find_map(|region| {
            let TextRegion::Shaped(region) = region else {
                return None;
            };
            let bytes = region.byte_range_for_source(range)?;
            region.lines.clone().find_map(|index| {
                let line = region.layout.get(index)?;
                let line_range = line.text_range();
                (bytes.start < line_range.end && bytes.end > line_range.start)
                    .then_some(region.origin_y + line.metrics().baseline)
            })
        })
    }

    pub fn contains_source_anchor(&self, anchor: &SourceAnchor) -> bool {
        self.text_regions
            .iter()
            .any(|region| region.contains_source_anchor(anchor))
    }

    pub fn source_ranges_contain_point(&self, ranges: &[SourceRange], x: f32, y: f32) -> bool {
        if self.paper.is_some() {
            return self
                .fixed_highlight(ranges, None)
                .contains(Point::new(x.into(), y.into()));
        }
        self.source_rects(ranges)
            .iter()
            .any(|rect| rect.contains(kurbo::Point::new(f64::from(x), f64::from(y))))
    }

    /// Replays this page into any `AnyRender` backend, including Vello GPU and CPU.
    pub fn paint(&self, scene: &mut impl PaintScene) {
        self.paint_scaled(scene, 1.0);
    }

    /// Replays logical page coordinates at the window's device scale.
    pub fn paint_scaled(&self, scene: &mut impl PaintScene, scale_factor: f32) {
        self.paint_scaled_at(scene, scale_factor, 0.0, 0.0);
    }

    /// Replays the page at a logical offset, used to compose reader chrome and
    /// the book surface without re-compiling either display list.
    pub fn paint_scaled_at(
        &self,
        scene: &mut impl PaintScene,
        scale_factor: f32,
        offset_x: f32,
        offset_y: f32,
    ) {
        let scale = Affine::scale(f64::from(scale_factor.max(0.1)))
            * Affine::translate((f64::from(offset_x), f64::from(offset_y)));
        self.paint_background_with_transform(scene, scale);
        self.paint_content_with_transform(scene, scale);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnderlayFill {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub radius: f32,
    pub color_argb: u32,
}

fn color_to_argb(c: Color) -> u32 {
    let rgba = c.to_rgba8();
    (u32::from(rgba.a) << 24)
        | (u32::from(rgba.r) << 16)
        | (u32::from(rgba.g) << 8)
        | u32::from(rgba.b)
}

impl PageDisplayList {
    pub fn underlay_fills(&self) -> Vec<UnderlayFill> {
        let mut fills = Vec::new();
        for command in &self.commands {
            match command {
                DisplayCommand::FillRect(cmd) => fills.push(UnderlayFill {
                    x: cmd.rect.x0 as f32,
                    y: cmd.rect.y0 as f32,
                    width: cmd.rect.width() as f32,
                    height: cmd.rect.height() as f32,
                    radius: 0.0,
                    color_argb: color_to_argb(cmd.color),
                }),
                DisplayCommand::FillRoundedRect(cmd) => {
                    let rect = cmd.rect.rect();
                    let radii = cmd.rect.radii();
                    let radius = radii.top_left.max(radii.top_right).max(radii.bottom_left).max(radii.bottom_right) as f32;
                    fills.push(UnderlayFill {
                        x: rect.x0 as f32,
                        y: rect.y0 as f32,
                        width: rect.width() as f32,
                        height: rect.height() as f32,
                        radius,
                        color_argb: color_to_argb(cmd.color),
                    });
                }
                _ => {}
            }
        }
        fills
    }

    /// IDs that actually change color when a mobile focus strip is reused.
    pub fn focus_color_owners(&self) -> impl Iterator<Item = u64> + '_ {
        self.commands
            .iter()
            .filter_map(|command| match command {
                DisplayCommand::Image(image) => image
                    .source
                    .as_ref()
                    .map(rebook_publication::source_block_identity),
                DisplayCommand::Glyphs(glyphs) if glyphs.is_accent_link => glyphs.source_owner,
                _ => None,
            })
            .chain(
                self.footnote_regions
                    .iter()
                    .filter_map(|r| r.reference_owner),
            )
    }

    /// Replay a clipped bitmap on a worker. Resolve images at the point of
    /// use so later cache evictions cannot leave holes in a completed bitmap.
    /// The clip is specified in page coordinates, before scaling/translation.
    pub fn paint_on_worker(
        &self,
        scene: &mut impl PaintScene,
        transform: Affine,
        clip: Rect,
        foreground_only: bool,
        resolve: impl FnMut(&rebook_layout::DeferredRaster) -> Option<rebook_layout::RasterImage>,
    ) {
        self.paint_worker_content(scene, transform, clip, foreground_only, None, resolve);
    }

    /// Color is applied before the native paper mask. Only the host applies
    /// opacity, so inactive markers remain as readable as the surrounding text.
    pub fn paint_worker_content(
        &self,
        scene: &mut impl PaintScene,
        transform: Affine,
        clip: Rect,
        foreground_only: bool,
        focus: Option<(&[u64], Color)>,
        mut resolve: impl FnMut(&rebook_layout::DeferredRaster) -> Option<rebook_layout::RasterImage>,
    ) {
        if !foreground_only {
            self.paint_background_with_transform(scene, transform);
        }
        if !self.fixed.is_empty() {
            self.paint_fixed(scene, transform, Affine::IDENTITY, Some(clip), resolve);
            return;
        }
        for command in &self.commands {
            match command {
                DisplayCommand::FillRect(_) | DisplayCommand::FillRoundedRect(_)
                    if foreground_only => {}
                DisplayCommand::Image(image) => {
                    if image.bounds.intersect(clip).is_zero_area() {
                        continue;
                    }
                    let inactive = focus.is_some_and(|(owners, _)| {
                        !image.source.as_ref().is_some_and(|range| {
                            owners.contains(&rebook_publication::source_block_identity(range))
                        })
                    });
                    if inactive && let Some(data) = image.grayscale.get() {
                        image.paint_data(scene, transform, data.clone());
                        continue;
                    }
                    let data = match &image.deferred {
                        Some(request) => resolve(request).and_then(ImageCommand::raster_data),
                        None => image.ready_data(),
                    };
                    if let Some(data) = data {
                        let data = if inactive {
                            image.grayscale_from(data)
                        } else {
                            data
                        };
                        image.paint_data(scene, transform, data);
                    }
                }
                DisplayCommand::Glyphs(glyphs) if glyphs.is_accent_link => {
                    let color = focus.map_or(glyphs.color, |(owners, ink)| {
                        glyphs.focus_color(owners, ink)
                    });
                    glyphs.paint_in_color(scene, transform, color);
                }
                _ => command.paint(scene, transform),
            }
        }
    }

    pub fn paint_foreground_scaled_at(
        &self,
        scene: &mut impl PaintScene,
        scale_factor: f32,
        offset_x: f32,
        offset_y: f32,
    ) {
        let transform = Affine::scale(f64::from(scale_factor.max(0.1)))
            * Affine::translate((f64::from(offset_x), f64::from(offset_y)));
        for command in &self.commands {
            if !matches!(
                command,
                DisplayCommand::FillRect(_) | DisplayCommand::FillRoundedRect(_)
            ) {
                command.paint(scene, transform);
            }
        }
    }

    pub fn paint_content_scaled_at(
        &self,
        scene: &mut impl PaintScene,
        scale_factor: f32,
        offset_x: f32,
        offset_y: f32,
    ) {
        let scale = Affine::scale(f64::from(scale_factor.max(0.1)))
            * Affine::translate((f64::from(offset_x), f64::from(offset_y)));
        self.paint_content_with_transform(scene, scale);
    }

    /// Paints only the page background. Spread composition paints this once,
    /// then overlays one or two logical page display lists.
    pub fn paint_background(&self, scene: &mut impl PaintScene) {
        self.paint_background_with_transform(scene, Affine::IDENTITY);
    }

    /// Paints retained page content without covering content already composed
    /// into the same spread.
    pub fn paint_content_at(&self, scene: &mut impl PaintScene, offset_x: f32) {
        self.paint_content_with_transform(scene, Affine::translate((f64::from(offset_x), 0.0)));
    }

    /// Paints fixed-page raster content below source range overlays.
    pub fn paint_images_at(&self, scene: &mut impl PaintScene, offset_x: f32) {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        for command in &self.commands {
            if command.paints_below_source_overlays() {
                command.paint(scene, transform);
            }
        }
    }

    /// Paints text and rules above source range overlays.
    pub fn paint_focus_images_at(
        &self,
        scene: &mut impl PaintScene,
        focused_ranges: &[SourceRange],
        offset_x: f32,
    ) {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        let focused_owners: Vec<_> = focused_ranges
            .iter()
            .map(rebook_publication::source_block_identity)
            .collect();
        for command in &self.commands {
            if let DisplayCommand::Image(image) = command {
                let in_focus = image.source.as_ref().is_some_and(|src| {
                    let owner = rebook_publication::source_block_identity(src);
                    focused_owners.contains(&owner)
                });
                if in_focus {
                    image.paint_ready(scene, transform);
                } else {
                    image.paint_ready_grayscale(scene, transform);
                }
            }
        }
    }

    pub fn paint_focus_unfocused_links_at(
        &self,
        scene: &mut impl PaintScene,
        focused_ranges: &[SourceRange],
        body_color: Color,
        offset_x: f32,
    ) {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        let focused_owners: Vec<u64> = focused_ranges
            .iter()
            .map(rebook_publication::source_block_identity)
            .collect();
        for command in &self.commands {
            if let DisplayCommand::Glyphs(glyphs) = command
                && glyphs.is_accent_link
                && !glyphs
                    .source_owner
                    .as_ref()
                    .is_some_and(|owner| focused_owners.contains(owner))
            {
                glyphs.paint_in_color(scene, transform, body_color);
            }
        }
    }

    pub fn paint_focus_non_image_content_at(
        &self,
        scene: &mut impl PaintScene,
        focused_ranges: &[SourceRange],
        body_color: Color,
        offset_x: f32,
    ) {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        let focused_owners: Vec<_> = focused_ranges
            .iter()
            .map(rebook_publication::source_block_identity)
            .collect();
        for command in &self.commands {
            match command {
                DisplayCommand::Glyphs(glyphs) => {
                    glyphs.paint_in_color(scene, transform, glyphs.focus_color(&focused_owners, body_color));
                }
                DisplayCommand::Rule(_) => command.paint(scene, transform),
                _ => {}
            }
        }
    }

    pub fn paint_non_image_content_at(&self, scene: &mut impl PaintScene, offset_x: f32) {
        if !self.fixed.is_empty() {
            return;
        }
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        for command in &self.commands {
            if matches!(command, DisplayCommand::Glyphs(_) | DisplayCommand::Rule(_)) {
                command.paint(scene, transform);
            }
        }
    }

    /// Returns paint geometry restricted to a logical page's visible content.
    /// Clip rectangles before adding the AA overlap so adjacent scroll pages
    /// can share one fill without separately antialiasing their clip edges.
    pub fn source_highlight_path_in(&self, ranges: &[SourceRange], clip: Rect) -> BezPath {
        if self.paper.is_some() {
            return self.fixed_highlight(ranges, Some(clip));
        }
        source_range_highlight_path(
            self.source_rects(ranges)
                .into_iter()
                .chain(self.selected_separator_rects(ranges))
                .map(|rect| rect.intersect(clip))
                .filter(|rect| rect.width() > 0.0 && rect.height() > 0.0),
        )
    }

    /// Paints translucent source-backed marks below page content.
    pub fn paint_source_ranges(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        color: Color,
        offset_x: f32,
    ) {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        let path = if self.paper.is_some() {
            self.fixed_highlight(ranges, None)
        } else {
            source_range_highlight_path(
                self.source_rects(ranges)
                    .into_iter()
                    .chain(self.selected_separator_rects(ranges)),
            )
        };
        if !path.is_empty() {
            // Separate translucent AA rectangles can expose one-pixel conflation
            // seams at shared line edges in Vello. Paint one slightly-overlapped
            // non-zero path so adjacent rows are composited exactly once:
            // https://github.com/linebender/vello/issues/49
            // https://github.com/linebender/vello/issues/417
            scene.fill(Fill::NonZero, transform, color, None, &path);
        }
    }

    /// Full-grid marks use an outline; partial cell selections remain text marks.
    /// Match source offsets, rather than rendered/translated text lengths.
    pub fn source_mark_text_ranges(&self, ranges: &[SourceRange]) -> Vec<SourceRange> {
        let full_tables: Vec<_> = self.table_regions.iter()
            .filter(|table| table_fully_marked(table, ranges)).collect();
        ranges.iter().filter(|range| !full_tables.iter().any(|table|
            table.sources.iter().any(|source| source.start.spine == range.start.spine
                && source.start.node == range.start.node)))
            .cloned().collect()
    }

    pub fn paint_source_mark_table_borders(&self, scene: &mut impl PaintScene,
        ranges: &[SourceRange], color: Color, offset_x: f32) {
        let sources: Vec<_> = self.table_regions.iter()
            .filter(|table| table_fully_marked(table, ranges))
            .flat_map(|table| table.sources.iter().cloned()).collect();
        self.paint_source_table_borders(scene, &sources, color, offset_x);
    }

    /// Highlights a table's surrounding captions and notes, leaving its cells
    /// to the block-level activation outline.
    pub fn paint_source_table_annotations(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        color: Color,
        offset_x: f32,
    ) {
        let annotations = ranges
            .iter()
            .filter(|range| {
                !self
                    .table_regions
                    .iter()
                    .any(|table| table.sources.contains(range))
            })
            .cloned()
            .collect::<Vec<_>>();
        self.paint_source_ranges(scene, &annotations, color, offset_x);
    }

    /// Paints compact footnote icons for the active focus-mode source ranges.
    pub fn paint_footnote_icons(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        color: Color,
        offset_x: f32,
    ) {
        self.paint_focus_footnote_icons(scene, ranges, color, None, offset_x);
    }

    /// Paint visibility and active color use the same owner identity as hit testing.
    pub fn paint_focus_footnote_icons(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        color: Color,
        active: Option<(&SourceRange, u32, Color)>,
        offset_x: f32,
    ) {
        self.paint_focus_footnote_icons_with_unfocused(scene, ranges, color, None, active, offset_x);
    }

    pub fn paint_focus_footnote_icons_with_unfocused(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        color: Color,
        unfocused: Option<UnfocusedMarkers>,
        active: Option<(&SourceRange, u32, Color)>,
        offset_x: f32,
    ) {
        let active = active.map(|(source, number, color)| {
            (
                rebook_publication::source_block_identity(source),
                number,
                color,
            )
        });
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        for footnote in &self.footnote_regions {
            let in_focus = ranges.iter().any(|range| {
                footnote.reference_owner
                    == Some(rebook_publication::source_block_identity(range))
            });
            if !in_focus {
                let inactive = match unfocused {
                    Some(UnfocusedMarkers::All(ink)) => ink,
                    Some(UnfocusedMarkers::Websites(ink)) if footnote.website.is_some() => ink,
                    _ if footnote.website.is_some() => color,
                    _ => continue,
                };
                // The surrounding mask is applied once, after this pass.
                paint_footnote_region(scene, footnote, inactive, transform);
                continue;
            }
            let active_color = active
                .filter(|(owner, number, _)| {
                    footnote.website.is_none()
                        && footnote.reference_owner == Some(*owner)
                        && footnote.reference_number == *number
                })
                .map(|(_, _, color)| color);
            paint_footnote_region(scene, footnote, active_color.unwrap_or(color), transform);
        }
    }

    /// Paint active bars separately so chapter-fragment clips and highlights
    /// cannot truncate or fade the indicator at the end of a paragraph.
    pub fn paint_focus_footnote_activation_bars(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        active: Option<(&SourceRange, u32, Color)>,
        offset_x: f32,
    ) {
        let Some((source, number, color)) = active else {
            return;
        };
        let owner = rebook_publication::source_block_identity(source);
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        for footnote in &self.footnote_regions {
            if footnote.website.is_none()
                && footnote.reference_owner == Some(owner)
                && footnote.reference_number == number
                && ranges
                    .iter()
                    .any(|range| rebook_publication::source_block_identity(range) == owner)
            {
                paint_footnote_activation_bar(scene, footnote, color, transform);
            }
        }
    }

    /// Paints every semantic footnote icon on a classic-mode page.
    pub fn paint_all_footnote_icons(
        &self,
        scene: &mut impl PaintScene,
        color: Color,
        offset_x: f32,
    ) {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        for footnote in &self.footnote_regions {
            paint_footnote_region(scene, footnote, color, transform);
        }
    }

    /// Paint semantic reference icons in the same pixel scale as a native page.
    pub fn paint_footnote_icons_scaled(&self, scene: &mut impl PaintScene, color: Color, scale: f32) {
        let transform = Affine::scale(f64::from(scale.max(0.1)));
        self.paint_footnote_icons_transformed(scene,color,transform);
    }
    pub fn paint_footnote_icons_transformed(&self,scene:&mut impl PaintScene,color:Color,transform:Affine) {
        self.paint_worker_markers(scene, color, transform, None);
    }

    pub fn paint_worker_markers(
        &self,
        scene: &mut impl PaintScene,
        color: Color,
        transform: Affine,
        focus: Option<(&[u64], Color)>,
    ) {
        for footnote in &self.footnote_regions {
            let ink = focus
                .filter(|(owners, _)| {
                    !footnote
                        .reference_owner
                        .is_some_and(|owner| owners.contains(&owner))
                })
                .map_or(color, |(_, body)| body);
            paint_footnote_region(scene, footnote, ink, transform);
        }
    }

    /// Returns the source-backed paragraph owning a semantic footnote icon.
    pub fn website_at(&self, x: f32, y: f32) -> Option<String> {
        self.website_region_at(x, y).map(|(url, _)| url)
    }

    /// URL and icon bounds in page coordinates, for anchored URL hints.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "page geometry uses f32 at the UI boundary"
    )]
    pub fn website_region_at(&self, x: f32, y: f32) -> Option<(String, [f32; 4])> {
        self.footnote_regions
            .iter()
            .rev()
            .find(|region| {
                region.website.is_some()
                    && region
                        .bounds
                        .contains(Point::new(f64::from(x), f64::from(y)))
            })
            .and_then(|region| {
                region.website.clone().map(|url| {
                    (
                        url,
                        [
                            region.bounds.x0 as f32,
                            region.bounds.y0 as f32,
                            region.bounds.x1 as f32,
                            region.bounds.y1 as f32,
                        ],
                    )
                })
            })
    }

    /// Stable reference identity under a marker. Bit 29 distinguishes ordinary
    /// notes from citations, whose ordinals are independent within a paragraph.
    pub fn footnote_reference_at(&self, x: f32, y: f32) -> Option<(u64, u32)> {
        self.footnote_regions
            .iter()
            .rev()
            .find(|region| {
                region.website.is_none()
                    && region
                        .bounds
                        .contains(Point::new(f64::from(x), f64::from(y)))
            })
            .and_then(|region| {
                region
                    .reference_owner
                    .map(|owner| (owner, region.reference_number))
            })
    }

    /// Touch hosts may enlarge a marker's hit area without changing its ink or
    /// desktop mouse hit testing. Exact hits win; overlapping targets choose
    /// the closest original rectangle, with a stable paint-order tie break.
    pub fn footnote_touch_point(&self, x: f32, y: f32, minimum: f32) -> Option<(f32, f32)> {
        let point = Point::new(x.into(), y.into());
        let regions = || self.footnote_regions.iter().rev().filter(|r| r.website.is_none() && r.reference_owner.is_some());
        let exact = regions().find(|r| r.bounds.contains(point));
        let nearest = || regions().filter(|r| {
            let dx = ((minimum as f64 - r.bounds.width()) / 2.).max(0.);
            let dy = ((minimum as f64 - r.bounds.height()) / 2.).max(0.);
            r.bounds.inflate(dx, dy).contains(point)
        }).min_by(|a,b| {
            let distance = |r: &FootnoteRegion| {
                let dx = (point.x-r.bounds.center().x).abs()-r.bounds.width()/2.;
                let dy = (point.y-r.bounds.center().y).abs()-r.bounds.height()/2.;
                dx.max(0.).powi(2)+dy.max(0.).powi(2)
            };
            distance(a).total_cmp(&distance(b))
        });
        exact.or_else(nearest).map(|r| (r.bounds.center().x as f32,r.bounds.center().y as f32))
    }

    pub fn footnote_reference_bounds(&self, source: &SourceRange, number: u32) -> Vec<[f32; 4]> {
        let owner = rebook_publication::source_block_identity(source);
        self.footnote_regions
            .iter()
            .filter(|region| {
                region.website.is_none()
                    && region.reference_number == number
                    && region.reference_owner == Some(owner)
            })
            .map(|region| {
                [
                    region.bounds.x0 as f32,
                    region.bounds.y0 as f32,
                    region.bounds.x1 as f32,
                    region.bounds.y1 as f32,
                ]
            })
            .collect()
    }

    /// The same short baseline indicator painted by desktop popup activation.
    pub fn footnote_indicator_at(&self,x:f32,y:f32)->Option<[f32;4]> {
        self.footnote_regions.iter().rev().find(|r|r.website.is_none()&&r.bounds.contains(Point::new(f64::from(x),f64::from(y))))
            .map(|r|{let width=r.bounds.width().clamp(12.0,16.0) as f32;
                [r.bounds.center().x as f32-width/2.,r.activation_bar_y as f32,width,2.]})
    }

    pub fn paint_active_footnote_reference(
        &self,
        scene: &mut impl PaintScene,
        source: &SourceRange,
        number: u32,
        color: Color,
        offset_x: f32,
    ) {
        let owner = rebook_publication::source_block_identity(source);
        for region in self.footnote_regions.iter().filter(|region| {
            region.website.is_none()
                && region.reference_owner == Some(owner)
                && region.reference_number == number
        }) {
            paint_footnote_region(
                scene,
                region,
                color,
                Affine::translate((f64::from(offset_x), 0.0)),
            );
            paint_footnote_activation_bar(
                scene,
                region,
                color,
                Affine::translate((f64::from(offset_x), 0.0)),
            );
        }
    }

    /// Returns the source-backed paragraph owning a semantic footnote icon.
    pub fn footnote_source_at(&self, x: f32, y: f32) -> Option<SourceRange> {
        let point = Point::new(f64::from(x), f64::from(y));
        self.footnote_regions
            .iter()
            .rev()
            .find(|footnote| footnote.website.is_none() && footnote.bounds.contains(point))
            .and_then(|footnote| footnote.source.clone())
    }

    /// Paints block-level outlines for table chunks containing any requested source range.
    pub fn paint_source_table_borders(
        &self,
        scene: &mut impl PaintScene,
        ranges: &[SourceRange],
        color: Color,
        offset_x: f32,
    ) {
        let transform = Affine::translate((f64::from(offset_x), 0.0));
        for table in &self.table_regions {
            if table
                .sources
                .iter()
                .any(|source| ranges.iter().any(|range| range == source))
            {
                // Strokes are centered on their paths. Shift each outer edge
                // by half the width so activation never covers table content.
                let stroke = Stroke::new(2.0);
                let outset = stroke.width / 2.0;
                let left = table.bounds.x0 - outset;
                let top = table.bounds.y0 - if table.continued_before { 0.0 } else { outset };
                let right = table.bounds.x1 + outset;
                let bottom = table.bounds.y1 + if table.continued_after { 0.0 } else { outset };
                let mut edges = vec![
                    Line::new((left, top), (left, bottom)),
                    Line::new((right, top), (right, bottom)),
                ];
                if !table.continued_before {
                    edges.push(Line::new((left, top), (right, top)));
                }
                if !table.continued_after {
                    edges.push(Line::new((left, bottom), (right, bottom)));
                }
                for edge in edges {
                    scene.stroke(&stroke, transform, color, None, &edge);
                }
            }
        }
    }

    fn paint_background_with_transform(&self, scene: &mut impl PaintScene, transform: Affine) {
        scene.fill(
            Fill::NonZero,
            transform,
            self.background,
            None,
            &Rect::new(0.0, 0.0, f64::from(self.width), f64::from(self.height)),
        );
    }

    fn paint_content_with_transform(&self, scene: &mut impl PaintScene, transform: Affine) {
        if !self.fixed.is_empty() {
            self.paint_fixed(scene, transform, Affine::IDENTITY, None, |r| r.ready());
            return;
        }
        for command in &self.commands {
            command.paint(scene, transform);
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "display-list coordinates are viewport-bounded f32 values stored in kurbo f64"
)]
fn vertical_rect_distance(rect: Rect, y: f32) -> f32 {
    let y = f64::from(y);
    if y < rect.y0 {
        (rect.y0 - y) as f32
    } else if y > rect.y1 {
        (y - rect.y1) as f32
    } else {
        0.0
    }
}

#[derive(Clone)]
enum TextRegion {
    Shaped(ShapedTextRegion),
    Fixed(FixedTextRegion),
}

struct TextRegionHit {
    byte_index: usize,
    cluster_start: usize,
    cluster_end: usize,
}

impl TextRegion {
    fn text(&self) -> &str {
        match self {
            Self::Shaped(region) => &region.text,
            Self::Fixed(region) => &region.text,
        }
    }

    fn selectable_byte_range(&self) -> Range<usize> {
        match self {
            Self::Shaped(region) => region.source_text_start..region.source_text_end,
            Self::Fixed(region) => 0..region.text.len(),
        }
    }

    fn visible_byte_range(&self) -> Option<Range<usize>> {
        match self {
            Self::Shaped(region) => region.visible_byte_range(),
            Self::Fixed(region) => region.visible_byte_range(),
        }
    }

    fn visible_source_range(&self) -> Option<SourceRange> {
        let visible = self.visible_byte_range()?;
        match self {
            Self::Shaped(region) => region.source_range_for_bytes(visible),
            Self::Fixed(region) => region.source_range_for_bytes(visible),
        }
    }

    fn source_range_for_bytes(&self, byte_range: Range<usize>) -> Option<SourceRange> {
        match self {
            Self::Shaped(region) => region.source_range_for_bytes(byte_range),
            Self::Fixed(region) => region.source_range_for_bytes(byte_range),
        }
    }

    fn vertical_distance(&self, y: f32) -> f32 {
        match self {
            Self::Shaped(region) => region.vertical_distance(y),
            Self::Fixed(region) => region.vertical_distance(y),
        }
    }

    fn hit_test(&self, x: f32, y: f32, exact: bool) -> Option<TextRegionHit> {
        match self {
            Self::Shaped(region) => region.hit_test(x, y, exact),
            Self::Fixed(region) => region.hit_test(x, y, exact),
        }
    }

    fn selection_fragment(&self, byte_range: Range<usize>) -> Option<PageSelectionFragment> {
        match self {
            Self::Shaped(region) => region.selection_fragment(byte_range),
            Self::Fixed(region) => region.selection_fragment(byte_range),
        }
    }

    fn selection_rects(&self, byte_range: Range<usize>) -> Vec<Rect> {
        match self {
            Self::Shaped(region) => region.selection_rects(byte_range),
            Self::Fixed(region) => region.selection_rects(byte_range),
        }
    }

    fn byte_range_for_source(&self, range: &SourceRange) -> Option<Range<usize>> {
        match self {
            Self::Shaped(region) => region.byte_range_for_source(range),
            Self::Fixed(region) => region.byte_range_for_source(range),
        }
    }

    fn block_bounds_for_source(&self, range: &SourceRange) -> Option<Rect> {
        let byte_range = self.byte_range_for_source(range)?;
        match self {
            Self::Shaped(region) => region.block_bounds(),
            Self::Fixed(region) => region
                .selection_rects(byte_range)
                .into_iter()
                .reduce(|bounds, next| bounds.union(next)),
        }
    }

    fn contains_source_anchor(&self, anchor: &SourceAnchor) -> bool {
        match self {
            Self::Shaped(region) => region.contains_source_anchor(anchor),
            Self::Fixed(region) => region.contains_source_anchor(anchor),
        }
    }
}

#[derive(Clone)]
struct ShapedTextRegion {
    media_references: Arc<[rebook_publication::media_references::MediaReference]>,
    citations: Arc<[rebook_layout::InlineCitationPlacement]>,
    layout: Arc<Layout<TextBrush>>,
    text: Arc<str>,
    source_text_start: usize,
    source_text_end: usize,
    /// Generated list marker owned by this first source fragment, excluded
    /// from selection/copy but included in semantic focus bounds.
    marker_end: usize,
    fragmented: bool,
    lines: Range<usize>,
    origin_x: f32,
    origin_y: f32,
    available_width: f32,
    source: SourceRange,
    discretionary_hyphens: Vec<DiscretionaryHyphen>,
}

#[derive(Clone)]
struct DiscretionaryHyphen {
    line_index: usize,
    start: f32,
    end: f32,
}

impl ShapedTextRegion {
    fn marker_bounds_for_sources(&self, ranges: &[SourceRange]) -> Option<Rect> {
        if self.marker_end == 0 || !ranges.iter().any(|range| {
            self.byte_range_for_source(range).is_some_and(|bytes| {
                bytes.start == self.source_text_start && bytes.end > bytes.start
            })
        }) {
            return None;
        }
        let selection = Selection::new(
            Cursor::from_byte_index(&self.layout, 0, Affinity::Downstream),
            Cursor::from_byte_index(&self.layout, self.marker_end, Affinity::Upstream),
        );
        selection.geometry(&self.layout).into_iter()
            .filter(|(_, line)| self.lines.contains(line))
            .map(|(rect, _)| Rect::new(rect.x0, rect.y0, rect.x1, rect.y1)
                + Vec2::new(self.origin_x.into(), self.origin_y.into()))
            .reduce(|left, right| left.union(right))
    }

    fn cursor_distance(&self, x: f32, y: f32) -> usize {
        let Some(visible) = self.visible_byte_range() else {
            return usize::MAX;
        };
        let index = Cursor::from_point(&self.layout, x - self.origin_x, y - self.origin_y).index();
        index.abs_diff(index.clamp(visible.start, visible.end))
    }

    fn attach_discretionary_hyphen(&mut self, text: &TextPlacement) {
        let Some(glyph_line) = text.layout.get(0) else {
            return;
        };
        let baseline = text.origin_y + glyph_line.metrics().baseline;
        let start = text.origin_x - self.origin_x;
        if let Some(line_index) = self.lines.clone().find(|index| {
            self.layout.get(*index).is_some_and(|line| {
                (self.origin_y + line.metrics().baseline - baseline).abs() < 0.05
                    && (positioned_line_content_end(line) - start).abs() < 0.05
            })
        }) {
            self.discretionary_hyphens.push(DiscretionaryHyphen {
                line_index,
                start,
                end: start + text.available_width,
            });
        }
    }

    fn visible_byte_range(&self) -> Option<Range<usize>> {
        let mut visible = self.lines.clone().filter_map(|line_index| {
            let line = self.layout.get(line_index)?;
            let range = line.text_range();
            let start = range.start.max(self.source_text_start).min(self.text.len());
            let end = range.end.min(self.source_text_end);
            (end > start).then_some(start..end)
        });
        let first = visible.next()?;
        let end = visible.last().map_or(first.end, |range| range.end);
        Some(first.start..end)
    }

    fn vertical_bounds(&self) -> Option<(f32, f32)> {
        if !self.fragmented {
            let first = self.layout.get(self.lines.start)?;
            let last = self.layout.get(self.lines.end.checked_sub(1)?)?;
            return Some((
                first.metrics().block_min_coord + self.origin_y,
                last.metrics().block_max_coord + self.origin_y,
            ));
        }
        let mut lines = self.lines.clone().filter_map(|index| {
            let line = self.layout.get(index)?;
            let range = line.text_range();
            (range.start < self.source_text_end && range.end > self.source_text_start)
                .then_some(line)
        });
        let first = lines.next()?;
        let last = lines.last().unwrap_or(first);
        Some((
            first.metrics().block_min_coord + self.origin_y,
            last.metrics().block_max_coord + self.origin_y,
        ))
    }

    fn block_bounds(&self) -> Option<Rect> {
        let (top, bottom) = self.vertical_bounds()?;
        Some(Rect::new(
            f64::from(self.origin_x),
            f64::from(top),
            f64::from(self.origin_x + self.available_width),
            f64::from(bottom),
        ))
    }

    fn vertical_distance(&self, y: f32) -> f32 {
        let Some((top, bottom)) = self.vertical_bounds() else {
            return f32::MAX;
        };
        if y < top {
            top - y
        } else if y > bottom {
            y - bottom
        } else {
            0.0
        }
    }

    fn hit_test(&self, x: f32, y: f32, exact: bool) -> Option<TextRegionHit> {
        let (top, bottom) = self.vertical_bounds()?;
        if exact && !(top..=bottom).contains(&y) {
            return None;
        }
        let local_x = x - self.origin_x;
        let local_y = if exact {
            y - self.origin_y
        } else {
            y.clamp(top + 0.01, bottom - 0.01) - self.origin_y
        };
        // A discretionary hyphen has no source character. A pointer on it still
        // belongs to the preceding cluster, rather than falling outside the text.
        for hyphen in &self.discretionary_hyphens {
            let line = self.layout.get(hyphen.line_index)?;
            if (hyphen.start..=hyphen.end).contains(&local_x)
                && (line.metrics().block_min_coord..=line.metrics().block_max_coord)
                    .contains(&local_y)
            {
                let range = line
                    .runs()
                    .filter_map(|run| {
                        run.visual_clusters()
                            .last()
                            .map(|cluster| cluster.text_range())
                    })
                    .last()?;
                return Some(TextRegionHit {
                    byte_index: range.end,
                    cluster_start: range.start,
                    cluster_end: range.end,
                });
            }
        }
        let (byte_index, cluster_start, cluster_end) = if exact {
            let (cluster, side) = Cluster::from_point_exact(&self.layout, local_x, local_y)?;
            let range = cluster.text_range();
            let byte_index = if cluster.is_rtl() {
                if side == ClusterSide::Left {
                    range.end
                } else {
                    range.start
                }
            } else if side == ClusterSide::Left {
                range.start
            } else {
                range.end
            };
            (byte_index, range.start, range.end)
        } else {
            let byte_index = Cursor::from_point(&self.layout, local_x, local_y).index();
            (byte_index, byte_index, byte_index)
        };
        let visible = self.visible_byte_range()?;
        // Shared caption layouts have several source regions on one line.
        // A glyph outside this fragment must be considered by its own region.
        if exact
            && self.fragmented
            && (cluster_end <= visible.start || cluster_start >= visible.end)
        {
            return None;
        }
        if let Some(c) = self
            .citations
            .iter()
            .find(|c| c.range.contains(&cluster_start))
        {
            return Some(TextRegionHit {
                byte_index: if byte_index <= c.range.start {
                    c.range.start
                } else {
                    c.range.end
                },
                cluster_start: c.range.start,
                cluster_end: c.range.end,
            });
        }
        Some(TextRegionHit {
            byte_index: byte_index.clamp(visible.start, visible.end),
            cluster_start: cluster_start.clamp(visible.start, visible.end),
            cluster_end: cluster_end.clamp(visible.start, visible.end),
        })
    }

    fn selection_fragment(&self, byte_range: Range<usize>) -> Option<PageSelectionFragment> {
        let visible = self.visible_byte_range()?;
        let mut start = floor_char_boundary(
            &self.text,
            byte_range.start.clamp(visible.start, visible.end),
        );
        let mut end =
            floor_char_boundary(&self.text, byte_range.end.clamp(visible.start, visible.end));
        for c in self.citations.iter() {
            if start < c.range.end && end > c.range.start {
                start = start.min(c.range.start).max(visible.start);
                end = end.max(c.range.end).min(visible.end);
            }
        }
        if end <= start {
            return None;
        }
        let range = self.source_range_for_bytes(start..end)?;
        Some(PageSelectionFragment {
            range,
            quote: self.citation_original(start..end),
            rects: self.selection_rects(start..end),
        })
    }

    fn selection_rects(&self, byte_range: Range<usize>) -> Vec<Rect> {
        if byte_range.end <= byte_range.start {
            return Vec::new();
        }
        let has_float = self.layout.has_flow_exclusion();
        let shared_wrapped_end = if has_float {
            0.0
        } else {
            self.discretionary_hyphens.iter()
                .fold(shared_wrapped_content_end(&self.layout), |end, hyphen| end.max(hyphen.end))
        };
        let selection = Selection::new(
            Cursor::from_byte_index(&self.layout, byte_range.start, Affinity::Downstream),
            Cursor::from_byte_index(&self.layout, byte_range.end, Affinity::Upstream),
        );
        let selected_text = selection.text_range();
        selection
            .geometry(&self.layout)
            .into_iter()
            .filter(|(_, line_index)| self.lines.contains(line_index))
            .filter(|(_, line_index)| {
                // Parley adds a short box for a selected explicit newline. It is
                // useful in editors, but becomes an isolated bar on an empty
                // reader line (centered for centered paragraphs). Keep the
                // newline in source/copy ranges; omit only its painted geometry.
                self.layout.get(*line_index).is_some_and(|line| {
                    self.text.get(line.text_range()).is_some_and(|text| {
                        text.chars().any(|ch| {
                            !ch.is_whitespace()
                                && !ch.is_control()
                                && !matches!(ch, '\u{00ad}' | '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}')
                        })
                    }) || line.items().any(|item| {
                        matches!(item, PositionedLayoutItem::InlineBox(inline_box) if inline_box.width > 0.0)
                    })
                })
            })
            .map(|(rect, line_index)| {
                // A floating initial owns a separate selection rectangle and
                // each wrapped line has its own measure; never extend those
                // rectangles to the full-width lines below the initial.
                if has_float {
                    return Rect::new(rect.x0, rect.y0, rect.x1, rect.y1)
                        + Vec2::new(f64::from(self.origin_x), f64::from(self.origin_y));
                }
                let mut x0 = rect.x0;
                let mut x1 = rect.x1;

                // Parley selection geometry can use a stale reported measure for fully
                // selected justified lines. Keep every soft-wrapped line on one shared
                // right edge, but derive that edge from both the reported measure and
                // the actual positioned content so the background never ends inside a
                // rendered word:
                // https://github.com/linebender/parley/issues/396
                if let Some(line) = self.layout.get(line_index) {
                    let line_text = line.text_range();
                    // Synthetic list markers precede `source_text_start` and are
                    // intentionally not selectable. A source-backed selection that
                    // starts at the first real character still covers the complete
                    // visual first line, so ignore the marker-only byte prefix when
                    // deciding whether the line should receive full-width geometry.
                    let selectable_line_start = line_text.start.max(self.source_text_start);
                    // The marker-to-text boundary can include kerning not present in
                    // the separately measured hanging indent. Extend only the first
                    // source-backed edge to that inset, never into the marker area.
                    if line_text.start < self.source_text_start
                        && selected_text.start <= self.source_text_start
                        && let Some(next) = self.layout.get(line_index + 1)
                    {
                        let inset =
                            f64::from(next.metrics().offset + next.metrics().inline_min_coord);
                        if inset
                            > f64::from(line.metrics().offset + line.metrics().inline_min_coord)
                        {
                            x0 = x0.min(inset);
                        }
                    }
                    if self.source_text_end >= line_text.end
                        && selected_text.start <= selectable_line_start
                        && selected_text.end >= line_text.end
                    {
                        let visual_start =
                            f64::from(line.metrics().offset + line.metrics().inline_min_coord);
                        let soft_wrapped = line.break_reason() == BreakReason::Regular;
                        let visual_end = if soft_wrapped {
                            // A soft-wrapped line occupies the full paragraph measure,
                            // even when an unbreakable Latin word leaves visible space at
                            // its end. Keep the final/explicit line content-sized, but make
                            // every wrapped line's active highlight share one right edge.
                            // The shared value is already expressed in the paragraph
                            // coordinate space. A hanging indent is carried separately
                            // by `offset`; adding it here a second time makes list
                            // highlights protrude past the paragraph's right edge.
                            f64::from(shared_wrapped_end)
                        } else {
                            let text_advance = line
                                .runs()
                                .map(|run| {
                                    run.visual_clusters()
                                        .map(|cluster| cluster.advance())
                                        .sum::<f32>()
                                })
                                .sum::<f32>();
                            let inline_box_advance = line
                                .items()
                                .filter_map(|item| match item {
                                    PositionedLayoutItem::InlineBox(inline_box) => {
                                        Some(inline_box.width)
                                    }
                                    PositionedLayoutItem::GlyphRun(_) => None,
                                })
                                .sum::<f32>();
                            visual_start + f64::from(text_advance + inline_box_advance)
                        };
                        if soft_wrapped {
                            // The first list line may start with a synthetic marker
                            // before `source_text_start`. Keep Parley's source-backed
                            // selection start so the marker is not highlighted; only
                            // extend the right edge to the shared wrapped-line limit.
                            if line_text.start >= self.source_text_start {
                                x0 = visual_start.min(visual_end);
                            }
                            x1 = visual_start.max(visual_end);
                        } else {
                            if line_text.start >= self.source_text_start {
                                x0 = x0.min(visual_start.min(visual_end));
                            }
                            x1 = x1.max(visual_start.max(visual_end));
                        }
                    }
                }

                // Cover the display-only glyph only when the selection reaches
                // its source line's end. This applies to partial-word selections
                // too, without adding synthetic characters to copied text.
                if let Some(line) = self.layout.get(line_index)
                    && selected_text.start < line.text_range().end
                    && selected_text.end >= line.text_range().end
                {
                    for hyphen in self
                        .discretionary_hyphens
                        .iter()
                        .filter(|h| h.line_index == line_index)
                    {
                        x1 = x1.max(f64::from(hyphen.end));
                    }
                }
                Rect::new(
                    x0 + f64::from(self.origin_x),
                    rect.y0 + f64::from(self.origin_y),
                    x1 + f64::from(self.origin_x),
                    rect.y1 + f64::from(self.origin_y),
                )
            })
            .collect()
    }

    fn source_range_for_bytes(&self, byte_range: Range<usize>) -> Option<SourceRange> {
        if self.source.start.spine != self.source.end.spine
            || self.source.start.node != self.source.end.node
        {
            return None;
        }
        let source_start = self.source.start.text_offset;
        let source_length = self.source.end.text_offset.checked_sub(source_start)?;
        let byte_range = byte_range
            .start
            .max(self.source_text_start)
            .min(self.source_text_end)
            ..byte_range
                .end
                .max(self.source_text_start)
                .min(self.source_text_end);
        let original = self.citation_original(self.source_text_start..self.source_text_end);
        let text_length = original.chars().count();
        let start_chars = self
            .citation_original(self.source_text_start..byte_range.start)
            .chars()
            .count();
        let end_chars = self
            .citation_original(self.source_text_start..byte_range.end)
            .chars()
            .count();
        let start = source_start
            + scale_text_offset_to_source(start_chars, text_length, source_length, false)?;
        let end = source_start
            + scale_text_offset_to_source(end_chars, text_length, source_length, true)?;
        Some(SourceRange {
            start: SourceAnchor {
                spine: self.source.start.spine.clone(),
                node: self.source.start.node.clone(),
                text_offset: start,
            },
            end: SourceAnchor {
                spine: self.source.start.spine.clone(),
                node: self.source.start.node.clone(),
                text_offset: end,
            },
        })
    }

    fn byte_range_for_source(&self, range: &SourceRange) -> Option<Range<usize>> {
        if self.source.start.spine != self.source.end.spine
            || self.source.start.node != self.source.end.node
            || range.start.spine != range.end.spine
            || range.start.node != range.end.node
            || self.source.start.spine != range.start.spine
            || self.source.start.node != range.start.node
        {
            return None;
        }
        if self.fragmented && self.source.start.text_offset == self.source.end.text_offset
            && range.start.text_offset <= self.source.start.text_offset
            && range.end.text_offset >= self.source.start.text_offset
        {
            return self.visible_byte_range();
        }
        let start_offset = range
            .start
            .text_offset
            .max(self.source.start.text_offset)
            .min(self.source.end.text_offset);
        let end_offset = range
            .end
            .text_offset
            .max(self.source.start.text_offset)
            .min(self.source.end.text_offset);
        if end_offset <= start_offset {
            return None;
        }
        let original = self.citation_original(self.source_text_start..self.source_text_end);
        let text_length = original.chars().count();
        let source_length = self
            .source
            .end
            .text_offset
            .checked_sub(self.source.start.text_offset)?;
        let start_chars = scale_source_offset_to_text(
            start_offset - self.source.start.text_offset,
            source_length,
            text_length,
            false,
        )?;
        let end_chars = scale_source_offset_to_text(
            end_offset - self.source.start.text_offset,
            source_length,
            text_length,
            true,
        )?;
        let start = self.citation_display_byte(start_chars, false);
        let end = self.citation_display_byte(end_chars, true);
        let visible = self.visible_byte_range()?;
        let start = start.max(visible.start).min(visible.end);
        let end = end.max(visible.start).min(visible.end);
        (end > start).then_some(start..end)
    }

    fn contains_source_anchor(&self, anchor: &SourceAnchor) -> bool {
        self.visible_byte_range()
            .and_then(|range| self.source_range_for_bytes(range))
            .is_some_and(|range| source_range_contains(&range, anchor))
    }
}

fn positioned_line_content_end(line: rebook_layout::text_layout::Line<'_, TextBrush>) -> f32 {
    let mut glyph_end = 0.0_f32;
    let mut inline_end = 0.0_f32;
    for item in line.items() {
        match item {
            PositionedLayoutItem::GlyphRun(glyph_run) => {
                glyph_end = glyph_end.max(glyph_run.offset() + glyph_run.advance());
            }
            PositionedLayoutItem::InlineBox(inline_box) => {
                inline_end = inline_end.max(inline_box.x + inline_box.width);
            }
        }
    }
    (glyph_end - line.metrics().hanging_advance)
        .max(inline_end)
        .max(0.0)
}

fn shared_wrapped_content_end(layout: &Layout<TextBrush>) -> f32 {
    layout
        .lines()
        .filter(|line| line.break_reason() == BreakReason::Regular)
        .fold(0.0_f32, |right, line| {
            right
                .max(line.metrics().inline_max_coord)
                .max(positioned_line_content_end(line))
        })
}

fn scale_text_offset_to_source(
    offset: usize,
    text_length: usize,
    source_length: u64,
    round_up: bool,
) -> Option<u64> {
    if text_length == 0 {
        return Some(0);
    }
    let numerator = u128::try_from(offset).ok()? * u128::from(source_length);
    let denominator = u128::try_from(text_length).ok()?;
    let scaled = if round_up {
        numerator.div_ceil(denominator)
    } else {
        numerator / denominator
    };
    u64::try_from(scaled).ok()
}

fn scale_source_offset_to_text(
    offset: u64,
    source_length: u64,
    text_length: usize,
    round_up: bool,
) -> Option<usize> {
    if source_length == 0 {
        return Some(0);
    }
    let numerator = u128::from(offset) * u128::try_from(text_length).ok()?;
    let denominator = u128::from(source_length);
    let scaled = if round_up {
        numerator.div_ceil(denominator)
    } else {
        numerator / denominator
    };
    usize::try_from(scaled).ok()
}

#[derive(Clone)]
struct FixedTextRegion {
    translated: bool,
    truncated: bool,
    text: Arc<str>,
    spans: Arc<[FixedTextSpan]>,
    source: SourceRange,
}

#[derive(Clone)]
struct FixedTextSpan {
    shape: Option<Arc<[Point]>>,
    direction: Vec2,
    byte_range: Range<usize>,
    rect: Rect,
}

impl FixedTextRegion {
    fn visible_byte_range(&self) -> Option<Range<usize>> {
        (!self.text.is_empty() && !self.spans.is_empty()).then_some(0..self.text.len())
    }

    #[allow(
        clippy::cast_possible_truncation,
        reason = "fixed page coordinates originate from bounded f32 layout dimensions"
    )]
    fn vertical_bounds(&self) -> Option<(f32, f32)> {
        let top = self
            .spans
            .iter()
            .map(|span| span.rect.y0 as f32)
            .min_by(f32::total_cmp)?;
        let bottom = self
            .spans
            .iter()
            .map(|span| span.rect.y1 as f32)
            .max_by(f32::total_cmp)?;
        Some((top, bottom))
    }

    fn vertical_distance(&self, y: f32) -> f32 {
        let Some((top, bottom)) = self.vertical_bounds() else {
            return f32::MAX;
        };
        if y < top {
            top - y
        } else if y > bottom {
            y - bottom
        } else {
            0.0
        }
    }

    fn hit_test(&self, x: f32, y: f32, exact: bool) -> Option<TextRegionHit> {
        let point = kurbo::Point::new(f64::from(x), f64::from(y));
        let span = if exact {
            self.spans.iter().find(|span| span.contains(point))?
        } else {
            self.spans.iter().min_by(|left, right| {
                rect_distance_squared(left.rect, point)
                    .total_cmp(&rect_distance_squared(right.rect, point))
            })?
        };
        let vertical = span.rect.height().abs() > span.rect.width().abs() * 1.5;
        let after_middle = if span.direction != Vec2::ZERO {
            (point - span.rect.center()).dot(span.direction) >= 0.
        } else if vertical {
            point.y >= span.rect.center().y
        } else {
            point.x >= span.rect.center().x
        };
        let byte_index = if after_middle {
            span.byte_range.end
        } else {
            span.byte_range.start
        };
        Some(TextRegionHit {
            byte_index,
            cluster_start: span.byte_range.start,
            cluster_end: span.byte_range.end,
        })
    }

    fn selection_fragment(&self, byte_range: Range<usize>) -> Option<PageSelectionFragment> {
        let visible = self.visible_byte_range()?;
        let byte_range = if self.translated {
            visible.clone()
        } else {
            byte_range
        };
        let start = floor_char_boundary(
            &self.text,
            byte_range.start.clamp(visible.start, visible.end),
        );
        let end = floor_char_boundary(&self.text, byte_range.end.clamp(visible.start, visible.end));
        if end <= start {
            return None;
        }
        Some(PageSelectionFragment {
            range: self.source_range_for_bytes(start..end)?,
            quote: self.text.get(start..end)?.to_owned(),
            rects: self.selection_rects(start..end),
        })
    }

    fn selection_rects(&self, byte_range: Range<usize>) -> Vec<Rect> {
        let rects = self
            .spans
            .iter()
            .filter(|span| {
                span.byte_range.start < byte_range.end && span.byte_range.end > byte_range.start
            })
            .map(|span| span.rect)
            .collect::<Vec<_>>();
        merge_fixed_text_rects(rects)
    }

    fn source_range_for_bytes(&self, byte_range: Range<usize>) -> Option<SourceRange> {
        if self.source.start.spine != self.source.end.spine
            || self.source.start.node != self.source.end.node
        {
            return None;
        }
        if self.translated {
            return Some(self.source.clone());
        }
        let start = self.source.start.text_offset
            + u64::try_from(self.text.get(..byte_range.start)?.chars().count()).ok()?;
        let end = self.source.start.text_offset
            + u64::try_from(self.text.get(..byte_range.end)?.chars().count()).ok()?;
        Some(SourceRange {
            start: SourceAnchor {
                spine: self.source.start.spine.clone(),
                node: self.source.start.node.clone(),
                text_offset: start,
            },
            end: SourceAnchor {
                spine: self.source.start.spine.clone(),
                node: self.source.start.node.clone(),
                text_offset: end,
            },
        })
    }

    fn byte_range_for_source(&self, range: &SourceRange) -> Option<Range<usize>> {
        if self.source.start.spine != self.source.end.spine
            || self.source.start.node != self.source.end.node
            || range.start.spine != range.end.spine
            || range.start.node != range.end.node
            || self.source.start.spine != range.start.spine
            || self.source.start.node != range.start.node
        {
            return None;
        }
        let start_offset = range
            .start
            .text_offset
            .max(self.source.start.text_offset)
            .min(self.source.end.text_offset);
        let end_offset = range
            .end
            .text_offset
            .max(self.source.start.text_offset)
            .min(self.source.end.text_offset);
        if end_offset <= start_offset {
            return None;
        }
        if self.translated {
            return Some(0..self.text.len());
        }
        let start_chars = usize::try_from(start_offset - self.source.start.text_offset).ok()?;
        let end_chars = usize::try_from(end_offset - self.source.start.text_offset).ok()?;
        let start = byte_index_for_char_offset(&self.text, start_chars);
        let end = byte_index_for_char_offset(&self.text, end_chars);
        (end > start).then_some(start..end)
    }

    fn contains_source_anchor(&self, anchor: &SourceAnchor) -> bool {
        source_range_contains(&self.source, anchor)
    }
}

fn rect_distance_squared(rect: Rect, point: kurbo::Point) -> f64 {
    let dx = if point.x < rect.x0 {
        rect.x0 - point.x
    } else if point.x > rect.x1 {
        point.x - rect.x1
    } else {
        0.0
    };
    let dy = if point.y < rect.y0 {
        rect.y0 - point.y
    } else if point.y > rect.y1 {
        point.y - rect.y1
    } else {
        0.0
    };
    dx.mul_add(dx, dy * dy)
}

fn merge_fixed_text_rects(rects: Vec<Rect>) -> Vec<Rect> {
    let mut merged: Vec<Rect> = Vec::new();
    for rect in rects {
        if let Some(previous) = merged.last_mut() {
            let same_line = (previous.center().y - rect.center().y).abs()
                <= previous.height().abs().max(rect.height().abs()) * 0.55;
            let gap = rect.x0 - previous.x1;
            let merge_gap = previous.height().abs().max(rect.height().abs()) * 0.45;
            if same_line && gap <= merge_gap && rect.x1 >= previous.x0 {
                *previous = previous.union(rect);
                continue;
            }
        }
        merged.push(rect);
    }
    merged
}

fn byte_index_for_char_offset(text: &str, offset: usize) -> usize {
    text.char_indices()
        .nth(offset)
        .map_or(text.len(), |(index, _)| index)
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn table_fully_marked(table: &TableRegion, ranges: &[SourceRange]) -> bool {
    !table.sources.is_empty() && table.sources.iter().all(|source| ranges.iter().any(|range|
        range.start.spine == source.start.spine && range.start.node == source.start.node
        && range.start.text_offset <= source.start.text_offset
        && range.end.text_offset >= source.end.text_offset))
}

fn source_range_contains(range: &SourceRange, anchor: &SourceAnchor) -> bool {
    range.start.spine == anchor.spine
        && range.start.node == anchor.node
        && anchor.text_offset >= range.start.text_offset
        && (anchor.text_offset < range.end.text_offset
            || (range.start.text_offset == range.end.text_offset
                && anchor.text_offset == range.start.text_offset))
}

#[derive(Clone)]
enum DisplayCommand {
    Glyphs(GlyphCommand),
    Image(ImageCommand),
    FillRect(FillRectCommand),
    FillRoundedRect(FillRoundedRectCommand),
    Rule(RuleCommand),
}

impl GlyphCommand {
    fn focus_color(&self, owners: &[u64], body: Color) -> Color {
        if self.is_accent_link && !self.source_owner.is_some_and(|id| owners.contains(&id)) {
            body
        } else {
            self.color
        }
    }

    fn paint_in_color(&self, scene: &mut impl PaintScene, page_transform: Affine, color: Color) {
        #[cfg(target_os = "ios")]
        if ios_emoji::is_apple_emoji(&self.font) {
            self.paint_ios_emoji(scene, page_transform, color);
            return;
        }
        self.paint_glyphs(scene, page_transform, color, &self.glyphs);
    }

    fn paint_glyphs(
        &self,
        scene: &mut impl PaintScene,
        page_transform: Affine,
        color: Color,
        glyphs: &[Glyph],
    ) {
        scene.draw_glyphs(
            &self.font,
            self.font_size,
            true,
            &self.normalized_coords,
            self.embolden,
            Fill::NonZero,
            color,
            1.0,
            page_transform * self.transform,
            self.glyph_transform,
            glyphs.iter().copied(),
        );
    }
}

impl DisplayCommand {
    fn paints_below_source_overlays(&self) -> bool {
        matches!(
            self,
            Self::Image(_) | Self::FillRect(_) | Self::FillRoundedRect(_)
        )
    }

    fn paint(&self, scene: &mut impl PaintScene, page_transform: Affine) {
        match self {
            Self::Glyphs(command) => command.paint_in_color(scene, page_transform, command.color),
            Self::Image(command) => {
                command.paint_ready(scene, page_transform);
            }
            Self::FillRect(command) => scene.fill(
                Fill::NonZero,
                page_transform,
                command.color,
                None,
                &command.rect,
            ),
            Self::FillRoundedRect(command) => scene.fill(
                Fill::NonZero,
                page_transform,
                command.color,
                None,
                &command.rect,
            ),
            Self::Rule(command) => scene.stroke(
                &Stroke::new(command.width),
                page_transform,
                command.color,
                None,
                &Line::new(command.start, command.end),
            ),
        }
    }
}

#[derive(Clone)]
struct GlyphCommand {
    font: FontData,
    font_size: f32,
    normalized_coords: Arc<[NormalizedCoord]>,
    embolden: Vec2,
    color: Color,
    transform: Affine,
    glyph_transform: Option<Affine>,
    glyphs: Arc<[Glyph]>,
    source_owner: Option<u64>,
    is_accent_link: bool,
}

#[derive(Clone)]
struct ImageCommand {
    clip: Option<Rect>,
    origin: Option<rebook_layout::RasterOrigin>,
    formula: Option<rebook_publication::MathSource>,
    image: ImageBrush,
    grayscale: Arc<std::sync::OnceLock<ImageData>>,
    deferred: Option<rebook_layout::DeferredRaster>,
    transform: Affine,
    bounds: Rect,
    width: u32,
    height: u32,
    pixels: Arc<[u8]>,
    interactive: bool,
    source: Option<SourceRange>,
}

impl ImageCommand {
    fn ready_data(&self) -> Option<ImageData> {
        if let Some(request) = &self.deferred {
            Self::raster_data(request.ready()?)
        } else {
            Some(self.image.image.clone())
        }
    }

    fn raster_data(raster: rebook_layout::RasterImage) -> Option<ImageData> {
        Some(ImageData {
            data: raster.blob?,
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: raster.width,
            height: raster.height,
        })
    }

    fn paint_ready(
        &self,
        scene: &mut impl PaintScene,
        page_transform: Affine,
    ) -> Option<ImageData> {
        let data = self.ready_data()?;
        Some(self.paint_data(scene, page_transform, data))
    }

    fn paint_data(
        &self,
        scene: &mut impl PaintScene,
        page_transform: Affine,
        data: ImageData,
    ) -> ImageData {
        let transform = self.transform
            * Affine::scale_non_uniform(
                f64::from(self.image.image.width.max(1)) / f64::from(data.width.max(1)),
                f64::from(self.image.image.height.max(1)) / f64::from(data.height.max(1)),
            );
        if let Some(clip) = self.clip { scene.push_clip_layer(Fill::NonZero, page_transform, &clip); }
        scene.draw_image(
            ImageBrush::new(data.clone()).as_ref(),
            page_transform * transform,
        );
        if self.clip.is_some() { scene.pop_layer(); }
        data
    }

    fn grayscale_data(&self) -> Option<ImageData> {
        if let Some(cached) = self.grayscale.get() {
            return Some(cached.clone());
        }
        Some(self.grayscale_from(self.ready_data()?))
    }

    fn grayscale_from(&self, data: ImageData) -> ImageData {
        self.grayscale
            .get_or_init(|| {
                let src = data.data.as_ref();
                let mut dst = Vec::with_capacity(src.len());
                for px in src.chunks_exact(4) {
                    let y = (0.2126 * f32::from(px[0])
                        + 0.7152 * f32::from(px[1])
                        + 0.0722 * f32::from(px[2]))
                    .round()
                    .clamp(0.0, 255.0) as u8;
                    dst.extend_from_slice(&[y, y, y, px[3]]);
                }
                ImageData {
                    data: Blob::from(dst),
                    format: ImageFormat::Rgba8,
                    alpha_type: ImageAlphaType::Alpha,
                    width: data.width,
                    height: data.height,
                }
            })
            .clone()
    }

    fn paint_ready_grayscale(
        &self,
        scene: &mut impl PaintScene,
        page_transform: Affine,
    ) -> Option<ImageData> {
        let data = self.grayscale_data()?;
        let transform = self.transform
            * Affine::scale_non_uniform(
                f64::from(self.image.image.width.max(1)) / f64::from(data.width.max(1)),
                f64::from(self.image.image.height.max(1)) / f64::from(data.height.max(1)),
            );
        if let Some(clip) = self.clip {
            scene.push_clip_layer(Fill::NonZero, page_transform, &clip);
        }
        scene.draw_image(
            ImageBrush::new(data.clone()).as_ref(),
            page_transform * transform,
        );
        if self.clip.is_some() {
            scene.pop_layer();
        }
        Some(data)
    }
}

#[derive(Clone)]
struct FillRectCommand {
    rect: Rect,
    color: Color,
}

#[derive(Clone)]
struct FillRoundedRectCommand {
    rect: RoundedRect,
    color: Color,
}

#[derive(Clone)]
struct RuleCommand {
    start: (f64, f64),
    end: (f64, f64),
    width: f64,
    color: Color,
}

/// Stateless compiler from layout IR to retained paint commands.
#[derive(Debug, Default)]
pub struct DisplayListCompiler;

impl DisplayListCompiler {
    pub fn compile(&self, page: &PageLayout) -> PageDisplayList {
        self.compile_with_budget(page, &mut 4096)
    }

    // A single tile budget covers the entire page, including CSS subtrees.
    fn compile_with_budget(&self, page: &PageLayout, budget: &mut usize) -> PageDisplayList {
        let content_top = page.items.iter().filter_map(page_item_top).reduce(f32::min);
        let content_bottom = page
            .items
            .iter()
            .filter_map(PageItem::content_bottom)
            .reduce(f32::max);
        let mut commands = Vec::new();
        let mut fixed = Vec::new();
        let mut paper = None;
        let cells = decoration::fragments(&mut commands, &page.decorations, budget);
        let mut text_regions = Vec::new();
        let mut inline_content_regions = Vec::new();
        let mut table_regions = Vec::new();
        let mut figure_regions = Vec::new();
        let mut quote_regions = Vec::new();
        let mut footnote_regions = Vec::new();
        let mut text_groups: Vec<SourceTextGroup> = Vec::new();
        let mut parent_text_region = None;
        for item in &page.items {
            if !matches!(item, PageItem::Text(_)) {
                parent_text_region = None;
            }
            match item {
                PageItem::Fixed(canvas) => {
                    paper = Some((canvas.bounds, canvas.original_width));
                    fixed = fixed::compile(canvas, &mut commands, &mut text_regions, budget);
                }
                PageItem::FigureBody(body) => {
                    figure_regions.push(FigureRegion {
                        bounds: Rect::new(body.x.into(), body.y.into(),
                            (body.x + body.width).into(), (body.y + body.height).into()),
                        sources: body.sources.clone(),
                    });
                    if body.paint_background { commands.push(DisplayCommand::FillRect(FillRectCommand {
                        rect: Rect::new(body.x.into(), body.y.into(),
                            (body.x + body.width).into(), (body.y + body.height).into()),
                        color: Color::WHITE,
                    })); }
                }
                PageItem::Text(text) => {
                    let starts = (
                        commands.len(),
                        text_regions.len(),
                        inline_content_regions.len(),
                        footnote_regions.len(),
                    );
                    let region_start = text_regions.len();
                    text_regions.extend(shaped_text_regions(text));
                    if text_regions.len() > region_start {
                        parent_text_region = Some(text_regions.len() - 1);
                    } else if text.text.as_ref() == "\u{2010}" {
                        if let Some(index) = parent_text_region
                            && let Some(TextRegion::Shaped(parent)) = text_regions.get_mut(index)
                        {
                            parent.attach_discretionary_hyphen(text);
                        }
                    } else {
                        parent_text_region = None;
                    }
                    compile_text_commands(
                        &mut commands,
                        &mut inline_content_regions,
                        &mut footnote_regions,
                        text,
                    );
                    // Synthetic discretionary hyphens follow their parent text.
                    let source = text
                        .source
                        .clone()
                        .or_else(|| text.source_spans.first().map(|span| span.source.clone()))
                        .or_else(|| text_groups.last().map(|g| g.source.clone()));
                    if let Some(source) = source {
                        text_groups.push(SourceTextGroup {
                            additional_sources: text
                                .source_spans
                                .iter()
                                .map(|span| span.source.clone())
                                .collect(),
                            source,
                            commands: starts.0..commands.len(),
                            regions: starts.1..text_regions.len(),
                            inline_regions: starts.2..inline_content_regions.len(),
                            footnotes: starts.3..footnote_regions.len(),
                        });
                    }
                }
                PageItem::Quote(quote) => {
                    let bounds = quote_bounds(quote);
                    quote_regions.push(QuoteRegion {
                        bounds,
                        sources: quote.sources.clone(),
                        continued_before: quote.continued_before,
                        continued_after: quote.continued_after,
                        accent_x: if quote.fill.alpha > 0 { quote.x } else { quote.x + 6.0 },
                        accent_width: if quote.fill.alpha > 0 { quote.width } else { 4.0 },
                        accent: color(if quote.fill.alpha > 0 { quote.fill } else { quote.accent }),
                    });
                    if quote.fill.alpha > 0 {
                        commands.push(DisplayCommand::FillRoundedRect(FillRoundedRectCommand {
                            rect: RoundedRect::from_rect(bounds, 7.0),
                            color: color(quote.fill),
                        }));
                        // Continuous-page joins have square edges; only the
                        // actual quotation ends keep the card's rounded corners.
                        for (continued, top, bottom) in [
                            (quote.continued_before, bounds.y0, (bounds.y0 + 7.0).min(bounds.y1)),
                            (quote.continued_after, (bounds.y1 - 7.0).max(bounds.y0), bounds.y1),
                        ] {
                            if continued { commands.push(DisplayCommand::FillRoundedRect(FillRoundedRectCommand {
                                rect: RoundedRect::from_rect(Rect::new(bounds.x0, top, bounds.x1, bottom), 0.0),
                                color: color(quote.fill),
                            })); }
                        }
                    }
                    let accent_inset = 8.0_f64.min(bounds.height() * 0.2);
                    let accent_top = if quote.continued_before {
                        bounds.y0
                    } else {
                        bounds.y0 + accent_inset
                    };
                    let accent_bottom = if quote.continued_after {
                        bounds.y1
                    } else {
                        bounds.y1 - accent_inset
                    };
                    commands.push(DisplayCommand::FillRoundedRect(FillRoundedRectCommand {
                        rect: RoundedRect::from_rect(
                            Rect::new(bounds.x0 + 6.0, accent_top, bounds.x0 + 10.0, accent_bottom),
                            2.0,
                        ),
                        color: color(quote.accent),
                    }));
                }
                PageItem::Table(table) => {
                    if let Some(region) = table_region(table) {
                        table_regions.push(region);
                    }
                    compile_table_commands(
                        &mut commands,
                        &mut text_regions,
                        &mut inline_content_regions,
                        &mut footnote_regions,
                        table,
                        &cells,
                    );
                }
                PageItem::Image(image) => {
                    let data = ImageData {
                        data: image
                            .image
                            .blob
                            .clone()
                            .unwrap_or_else(|| Blob::new(Arc::new(image.image.pixels.clone()))),
                        format: ImageFormat::Rgba8,
                        alpha_type: ImageAlphaType::Alpha,
                        width: image.image.width,
                        height: image.image.height,
                    };
                    let transform = Affine::translate((f64::from(image.x), f64::from(image.y)))
                        * Affine::scale_non_uniform(
                            f64::from(image.width) / f64::from(image.image.width.max(1)),
                            f64::from(image.height) / f64::from(image.image.height.max(1)),
                        );
                    commands.push(DisplayCommand::Image(ImageCommand {
                        clip: image.clip.map(|c| Rect::new(c.x.into(), c.y.into(), (c.x+c.width).into(), (c.y+c.height).into())),
                        origin: image.image.origin.clone(),
                        formula: image.formula_presentation.as_ref().map(|f| f.source.clone()),
                        image: ImageBrush::new(data),
                        grayscale: Arc::new(std::sync::OnceLock::new()),
                        deferred: image.image.deferred.clone(),
                        transform,
                        bounds: image.clip.map_or_else(|| Rect::new(
                            f64::from(image.x),
                            f64::from(image.y),
                            f64::from(image.x + image.width),
                            f64::from(image.y + image.height),
                        ), |c| Rect::new(c.x.into(),c.y.into(),(c.x+c.width).into(),(c.y+c.height).into())),
                        width: image
                            .formula_presentation
                            .as_ref()
                            .map_or(image.image.width, |f| f.original.width),
                        height: image
                            .formula_presentation
                            .as_ref()
                            .map_or(image.image.height, |f| f.original.height),
                        pixels: image.formula_presentation.as_ref().map_or_else(
                            || Arc::clone(&image.image.pixels),
                            |f| Arc::clone(&f.original.pixels),
                        ),
                        interactive: true,
                        source: image.source.clone(),
                    }));
                    if let Some(replacement) = &image.replacement {
                        for segment in &replacement.segments {
                            commands.push(DisplayCommand::FillRect(FillRectCommand {
                                rect: Rect::new(
                                    f64::from(segment.rect.x),
                                    f64::from(segment.rect.y),
                                    f64::from(segment.rect.x + segment.rect.width),
                                    f64::from(segment.rect.y + segment.rect.height),
                                ),
                                color: fixed_page_mask_color(image, segment.rect),
                            }));
                            if let Some(full) = &segment.full_text {
                                fixed::pdf_overflow(&segment.text, full, &mut text_regions);
                            } else {
                                text_regions.extend(shaped_text_regions(&segment.text));
                            }
                            compile_text_commands(
                                &mut commands,
                                &mut inline_content_regions,
                                &mut footnote_regions,
                                &segment.text,
                            );
                        }
                    } else if let Some(region) = fixed_text_region(image) {
                        text_regions.push(region);
                    }
                }
                PageItem::Separator(separator) => {
                    if separator.decoration.is_some() {
                        continue;
                    }
                    commands.push(DisplayCommand::Rule(RuleCommand {
                        start: (f64::from(separator.x), f64::from(separator.y)),
                        end: (
                            f64::from(separator.x + separator.width),
                            f64::from(separator.y),
                        ),
                        width: 1.0,
                        color: Color::from_rgba8(120, 116, 108, 160),
                    }));
                }
            }
        }

        PageDisplayList {
            paper,
            fixed,
            text_groups,
            width: page.viewport.width,
            height: page.viewport.height,
            content_top,
            content_bottom,
            leading_gap: page.leading_gap.max(0.0),
            background: color(page.background),
            commands,
            text_regions,
            inline_content_regions,
            table_regions,
            figure_regions,
            quote_regions,
            footnote_regions,
        }
    }
}

fn quote_bounds(quote: &QuotePlacement) -> Rect {
    Rect::new(
        f64::from(quote.x),
        f64::from(quote.y),
        f64::from(quote.x + quote.width),
        f64::from(quote.y + quote.height),
    )
}

fn table_region(table: &TablePlacement) -> Option<TableRegion> {
    let bounds = table
        .cells
        .iter()
        .map(|cell| {
            Rect::new(
                f64::from(cell.x),
                f64::from(cell.y),
                f64::from(cell.x + cell.width),
                f64::from(cell.y + cell.height),
            )
        })
        .reduce(|current, next| current.union(next))?;
    let sources = table
        .cells
        .iter()
        .filter_map(|cell| cell.text.as_ref()?.source.clone())
        .chain(table.source.iter().cloned())
        .collect();
    Some(TableRegion {
        bounds,
        sources,
        continued_before: table.continued_before,
        continued_after: table.continued_after,
    })
}

fn compile_table_commands(
    commands: &mut Vec<DisplayCommand>,
    text_regions: &mut Vec<TextRegion>,
    inline_content_regions: &mut Vec<InlineContentRegion>,
    footnote_regions: &mut Vec<FootnoteRegion>,
    table: &TablePlacement,
    styles: &decoration::Cells,
) {
    for cell in &table.cells {
        if cell.header && !decoration::has_fill(styles, cell) {
            commands.push(DisplayCommand::FillRect(FillRectCommand {
                rect: Rect::new(
                    f64::from(cell.x),
                    f64::from(cell.y),
                    f64::from(cell.x + cell.width),
                    f64::from(cell.y + cell.height),
                ),
                color: color(table.header_fill),
            }));
        }
    }
    for cell in &table.cells {
        if let Some(text) = &cell.text {
            text_regions.extend(shaped_text_regions(text));
            compile_text_commands(commands, inline_content_regions, footnote_regions, text);
        }
    }
    decoration::table(commands, table, styles);
}

fn page_item_top(item: &PageItem) -> Option<f32> {
    match item {
        PageItem::FigureBody(body) => Some(body.y),
        PageItem::Text(text) => text
            .layout
            .get(text.lines.start)
            .map(|line| text.origin_y + line.metrics().block_min_coord),
        PageItem::Quote(quote) => (!quote.continued_before).then_some(quote.y),
        PageItem::Image(image) => Some(image.visible_rect().y),
        PageItem::Table(table) => Some(table.y),
        PageItem::Fixed(c) => Some(c.bounds.y0 as f32),
        PageItem::Separator(separator) => Some(separator.y),
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "fixed-page raster coordinates are clamped to bounded image dimensions before indexing"
)]
fn fixed_page_mask_color(
    image: &ImagePlacement,
    rect: rebook_publication::FixedPageTextRect,
) -> Color {
    let raster_width = image.image.width as usize;
    let raster_height = image.image.height as usize;
    if raster_width == 0
        || raster_height == 0
        || image.width <= 0.0
        || image.height <= 0.0
        || image.image.pixels.len() < raster_width.saturating_mul(raster_height).saturating_mul(4)
    {
        return Color::from_rgba8(255, 255, 255, 255);
    }
    let to_x = |x: f32| {
        (((x - image.x) / image.width) * image.image.width as f32)
            .floor()
            .clamp(0.0, (raster_width - 1) as f32) as usize
    };
    let to_y = |y: f32| {
        (((y - image.y) / image.height) * image.image.height as f32)
            .floor()
            .clamp(0.0, (raster_height - 1) as f32) as usize
    };
    let x0 = to_x(rect.x);
    let x1 = to_x(rect.x + rect.width).max(x0);
    let y0 = to_y(rect.y);
    let y1 = to_y(rect.y + rect.height).max(y0);
    let mut samples = Vec::<[u8; 4]>::new();
    let sample = |samples: &mut Vec<[u8; 4]>, x: usize, y: usize| {
        let offset = (y * raster_width + x) * 4;
        samples.push([
            image.image.pixels[offset],
            image.image.pixels[offset + 1],
            image.image.pixels[offset + 2],
            image.image.pixels[offset + 3],
        ]);
    };
    let steps = 12_usize;
    for step in 0..=steps {
        let x = x0 + (x1 - x0) * step / steps;
        let y = y0 + (y1 - y0) * step / steps;
        sample(&mut samples, x, y0);
        sample(&mut samples, x, y1);
        sample(&mut samples, x0, y);
        sample(&mut samples, x1, y);
    }
    let median = |channel: usize| {
        let mut values = samples
            .iter()
            .map(|sample| sample[channel])
            .collect::<Vec<_>>();
        values.sort_unstable();
        values[values.len() / 2]
    };
    Color::from_rgba8(median(0), median(1), median(2), median(3))
}

fn shaped_text_regions(text: &TextPlacement) -> impl Iterator<Item = TextRegion> + '_ {
    // Only actual links participate. Caption labels retain their neutral, bold
    // presentation, and external/work references cannot acquire invisible hits.
    // Hit testing follows explicit media semantics, independently of color.
    let mut links = Vec::new();
    let mut equations: Vec<std::ops::Range<usize>> = Vec::new();
    let mut excluded = Vec::new();
    // A shaped run can contain several brushes. Its whole text_range is not
    // the range of an individual colored/footnote GlyphRun. Inspect clusters
    // once per underlying line run so a website icon cannot mask a nearby figure
    // or make unrelated, uncolored text acquire clickable media geometry.
    for cluster in text.layout.lines().skip(text.lines.start).take(text.lines.len())
        .flat_map(|line| line.runs()).flat_map(|run| run.clusters())
    {
        let brush = cluster.style().brush;
        if brush.footnote_reference || brush.baseline != rebook_publication::TextBaseline::Normal {
            excluded.push(cluster.text_range());
        } else if brush.media_reference.is_some() {
            links.push(cluster.text_range());
            if brush.media_reference == Some(rebook_publication::media_references::MediaKind::Equation) {
                let range = cluster.text_range();
                if let Some(last) = equations.last_mut().filter(|last| last.end == range.start) {
                    last.end = range.end;
                } else { equations.push(range); }
            }
        }
    }
    links.sort_unstable_by_key(|range| range.start);
    text.source_spans
        .iter()
        .map(|span| (span.range.clone(), &span.source))
        .chain(
            text.source
                .as_ref()
                .filter(|_| text.source_spans.is_empty())
                .map(|source| (text.source_text_start..text.text.len(), source)),
        )
        .filter_map(move |(range, source)| {
            // Collapsed footnotes remain adjacent in shaped text (11.13 + 1).
            // Mask their byte ranges before parsing, preserving source offsets.
            let mut media_text = std::borrow::Cow::Borrowed(text.text[range.clone()].as_bytes());
            if !links.is_empty() {
                for blocked in text.citations.iter().map(|c| &c.range).chain(&excluded) {
                    let start = blocked.start.max(range.start);
                    let end = blocked.end.min(range.end);
                    if start < end {
                        media_text.to_mut()[start - range.start..end - range.start].fill(0);
                    }
                }
            }
            let media_text = std::str::from_utf8(&media_text).expect("whole citation byte ranges preserve UTF-8");
            let media_references = if links.is_empty() {
                Vec::new().into()
            } else {
                let mut references = rebook_publication::media_references::link_references(media_text);
                for equation in &equations {
                    if equation.start >= range.start && equation.end <= range.end
                        && let Some(key) = rebook_publication::media_references::equation_number(&text.text[equation.clone()])
                    {
                        let bare = equation.start - range.start..equation.end - range.start;
                        if !references.iter().any(|r| r.range == bare) {
                            references.push(rebook_publication::media_references::MediaReference { range: bare, key });
                        }
                    }
                }
                references
                    .into_iter().map(|mut reference| {
                        reference.range.start += range.start;
                        reference.range.end += range.start;
                        reference
                    })
                    .filter(|r| {
                        let mut covered = r.range.start;
                        for link in &links {
                            if link.end <= covered { continue; }
                            if link.start > covered { return false; }
                            covered = link.end;
                            if covered >= r.range.end { return true; }
                        }
                        false
                    })
                    .collect()
            };
            let region = ShapedTextRegion {
                media_references,
                citations: Arc::clone(&text.citations),
                layout: Arc::clone(&text.layout),
                text: Arc::clone(&text.text),
                source_text_start: range.start,
                source_text_end: range.end,
                marker_end: if range.start == text.source_text_start { text.source_text_start } else { 0 },
                fragmented: !text.source_spans.is_empty(),
                lines: text.lines.clone(),
                origin_x: text.origin_x,
                origin_y: text.origin_y,
                available_width: text.available_width,
                source: source.clone(),
                discretionary_hyphens: Vec::new(),
            };
            region
                .visible_byte_range()
                .map(|_| TextRegion::Shaped(region))
        })
}

/// Popup text uses the same cluster geometry as the body, including line wrapping.
pub fn text_media_reference_rects(text: &TextPlacement) -> Vec<(Rect, rebook_publication::media_references::MediaKey)> {
    let source = text.source.clone().unwrap_or_else(|| SourceRange {
        start: SourceAnchor { spine: rebook_publication::SpineItemId::new("media-popup").unwrap(), node: "text".into(), text_offset: 0 },
        end: SourceAnchor { spine: rebook_publication::SpineItemId::new("media-popup").unwrap(), node: "text".into(), text_offset: text.text.chars().count() as u64 },
    });
    let mut text = text.clone(); text.source = Some(source);
    shaped_text_regions(&text).flat_map(|region| {
        let TextRegion::Shaped(r) = region else { return Vec::new() };
        r.media_references.iter().flat_map(|m| r.selection_rects(m.range.clone()).into_iter().map(|rect| (rect, m.key.clone()))).collect::<Vec<_>>()
    }).collect()
}

fn fixed_text_region(image: &ImagePlacement) -> Option<TextRegion> {
    let layer = image.text_layer.as_ref()?;
    let source = image.source.clone()?;
    if layer.text.is_empty() || layer.spans.is_empty() || layer.width <= 0.0 || layer.height <= 0.0
    {
        return None;
    }
    let scale_x = f64::from(image.width / layer.width);
    let scale_y = f64::from(image.height / layer.height);
    let spans = layer
        .spans
        .iter()
        .filter_map(|span| {
            let start_chars = usize::try_from(span.char_range.start).ok()?;
            let end_chars = usize::try_from(span.char_range.end).ok()?;
            let byte_start = byte_index_for_char_offset(&layer.text, start_chars);
            let byte_end = byte_index_for_char_offset(&layer.text, end_chars);
            if byte_end <= byte_start {
                return None;
            }
            let rect = &span.rect;
            Some(FixedTextSpan {
                shape: None,
                direction: Vec2::ZERO,
                byte_range: byte_start..byte_end,
                rect: Rect::new(
                    f64::from(image.x) + f64::from(rect.x) * scale_x,
                    f64::from(image.y) + f64::from(rect.y) * scale_y,
                    f64::from(image.x) + f64::from(rect.x + rect.width) * scale_x,
                    f64::from(image.y) + f64::from(rect.y + rect.height) * scale_y,
                ),
            })
        })
        .collect::<Vec<_>>();
    (!spans.is_empty()).then(|| {
        TextRegion::Fixed(FixedTextRegion {
            translated: false,
            truncated: false,
            text: Arc::from(layer.text.as_str()),
            spans: spans.into(),
            source,
        })
    })
}

fn compile_text_commands(
    commands: &mut Vec<DisplayCommand>,
    inline_content_regions: &mut Vec<InlineContentRegion>,
    footnote_regions: &mut Vec<FootnoteRegion>,
    text: &TextPlacement,
) {
    let transform = Affine::translate((f64::from(text.origin_x), f64::from(text.origin_y)));
    let mut compiled_footnote_groups = Vec::<u32>::new();
    let mut compiled_citation_indices: Vec<(u32, usize)> = Vec::new();
    for line in text
        .layout
        .lines()
        .skip(text.lines.start)
        .take(text.lines.len())
    {
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(g) = item
                && let Some(paint) = g.style().brush.paint
            {
                let x = text.origin_x + g.offset();
                let metrics = line.metrics();
                let r = Rect::new(
                    x.into(),
                    (text.origin_y + metrics.content_block_min_coord).into(),
                    (x + g.advance()).into(),
                    (text.origin_y + metrics.content_block_max_coord).into(),
                );
                decoration::inline(commands, r, paint, g.style().brush.color)
            }
        }
        for ruby in text
            .ruby
            .iter()
            .filter(|ruby| line.text_range().contains(&ruby.range.start))
        {
            let left = Cursor::from_byte_index(&text.layout, ruby.range.start, Affinity::Downstream)
                .geometry(&text.layout, 0.0)
                .x0 as f32;
            let right = Cursor::from_byte_index(&text.layout, ruby.range.end, Affinity::Upstream)
                .geometry(&text.layout, 0.0)
                .x0 as f32;
            let x = text.origin_x
                + if ruby.align_start {
                    left.min(right)
                } else {
                    (left + right - ruby.layout.width()) * 0.5
                };
            let y = text.origin_y + line.metrics().baseline + ruby.offset_y;
            let transform = Affine::translate((f64::from(x), f64::from(y)));
            for annotation_line in ruby.layout.lines() {
                for item in annotation_line.items() {
                    if let PositionedLayoutItem::GlyphRun(glyph_run) = item {
                        let run = glyph_run.run();
                        commands.push(DisplayCommand::Glyphs(GlyphCommand {
                            font: run.font().clone(),
                            font_size: run.font_size(),
                            normalized_coords: run
                                .normalized_coords()
                                .iter()
                                .map(|c| c.to_bits())
                                .collect::<Vec<_>>()
                                .into(),
                            embolden: Vec2::ZERO,
                            color: color(glyph_run.style().brush.color),
                            transform,
                            glyph_transform: None,
                            source_owner: None,
                            is_accent_link: false,
                            glyphs: glyph_run
                                .positioned_glyphs()
                                .map(|g| Glyph {
                                    id: g.id,
                                    x: g.x,
                                    y: g.y,
                                })
                                .collect::<Vec<_>>()
                                .into(),
                        }));
                    }
                }
            }
        }
        let body_font_size = line
            .body_runs()
            .filter(|run| {
                run.clusters().any(|cluster| {
                    let brush = cluster.style().brush;
                    !brush.footnote_reference && brush.baseline == TextBaseline::Normal
                })
            })
            .map(|run| run.font_size())
            .fold(0.0_f32, f32::max);
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                let PositionedLayoutItem::InlineBox(inline_box) = item else {
                    continue;
                };
                let Some(image) = text
                    .inline_images
                    .iter()
                    .find(|image| image.id == inline_box.id)
                else {
                    continue;
                };
                let x = text.origin_x + inline_box.x;
                let y = text.origin_y + inline_box.y + image.offset_y;
                let image_transform = Affine::translate((f64::from(x), f64::from(y)))
                    * Affine::scale_non_uniform(
                        f64::from(image.width) / f64::from(image.image.width.max(1)),
                        f64::from(image.height) / f64::from(image.image.height.max(1)),
                    );
                let data = ImageData {
                    data: image
                        .image
                        .blob
                        .clone()
                        .unwrap_or_else(|| Blob::new(Arc::new(image.image.pixels.clone()))),
                    format: ImageFormat::Rgba8,
                    alpha_type: ImageAlphaType::Alpha,
                    width: image.image.width,
                    height: image.image.height,
                };
                commands.push(DisplayCommand::Image(ImageCommand {
                    clip: None,
                    origin: image.image.origin.clone(),
                    formula: image.formula_presentation.as_ref().map(|f| f.source.clone()),
                    image: ImageBrush::new(data),
                    grayscale: Arc::new(std::sync::OnceLock::new()),
                    deferred: image.image.deferred.clone(),
                    transform: image_transform,
                    bounds: Rect::new(
                        f64::from(x),
                        f64::from(y),
                        f64::from(x + image.width),
                        f64::from(y + image.height),
                    ),
                    width: image
                        .formula_presentation
                        .as_ref()
                        .map_or(image.image.width, |f| f.original.width),
                    height: image
                        .formula_presentation
                        .as_ref()
                        .map_or(image.image.height, |f| f.original.height),
                    pixels: image.formula_presentation.as_ref().map_or_else(
                        || Arc::clone(&image.image.pixels),
                        |f| Arc::clone(&f.original.pixels),
                    ),
                    interactive: image.formula_presentation.is_some(),
                    // A whole-paragraph text formula is painted as an inline
                    // raster, but owns the same image interaction/outline as a
                    // display formula originating from an image.
                    source: text.source.clone().filter(|_| {
                        image.formula_presentation.is_some()
                            && text.inline_images.len() == 1
                            && text
                                .text
                                .chars()
                                .all(|c| c == '\u{2060}' || c.is_whitespace())
                    }),
                }));
                if let Some(source) = &text.source {
                    inline_content_regions.push(InlineContentRegion {
                        bounds: Rect::new(
                            f64::from(x),
                            f64::from(y),
                            f64::from(x + image.width),
                            f64::from(y + image.height),
                        ),
                        source: source.clone(),
                    });
                }
                continue;
            };
            let run = glyph_run.run();
            let brush = glyph_run.style().brush;
            let run_source = text.source_at_byte(run.text_range().start);
            let baseline_offset = match brush.baseline {
                TextBaseline::Normal => 0.0,
                TextBaseline::Superscript if brush.footnote_reference_group & 0x2000_0000 != 0 => {
                    -body_font_size.max(run.font_size()) * 0.35
                }
                TextBaseline::Superscript => -run.font_size() * 0.35,
                TextBaseline::Subscript => run.font_size() * 0.2,
            };
            if brush.footnote_reference_group & 0xa000_0000 != 0 {
                let number = brush.footnote_reference_group & 0x7fff_ffff;
                let citation = text.citations.iter().find(|c| c.number == number);
                let source = run_source.or_else(|| citation.and_then(|c| c.owner.as_ref()));
                let reference_owner = source
                    .map(rebook_publication::source_block_identity)
                    .or_else(|| citation.and_then(|c| c.owner_id));
                if source.is_some() || reference_owner.is_some() {
                    let x = text.origin_x + glyph_run.offset();
                    let baseline = text.origin_y + glyph_run.baseline() + baseline_offset;
                    let bounds = Rect::new(
                        f64::from(x),
                        f64::from(baseline - run.font_size()),
                        f64::from(x + glyph_run.advance()),
                        f64::from(baseline + run.font_size() * 0.2),
                    );
                    let command = GlyphCommand {
                        font: run.font().clone(),
                        font_size: run.font_size(),
                        normalized_coords: run
                            .normalized_coords()
                            .iter()
                            .map(|c| c.to_bits())
                            .collect::<Vec<_>>()
                            .into(),
                        embolden: Vec2::ZERO,
                        color: color(brush.color),
                        transform,
                        glyph_transform: None,
                        source_owner: run_source.map(rebook_publication::source_block_identity),
                        is_accent_link: false,
                        glyphs: glyph_run
                            .positioned_glyphs()
                            .map(|g| Glyph {
                                id: g.id,
                                x: g.x,
                                y: g.y + baseline_offset,
                            })
                            .collect::<Vec<_>>()
                            .into(),
                    };
                    if let Some((_, index)) = compiled_citation_indices
                        .iter()
                        .find(|(id, _)| *id == number)
                    {
                        let existing = &mut footnote_regions[*index];
                        existing.bounds = existing.bounds.union(bounds);
                        existing.citation_glyphs.push(command);
                    } else {
                        compiled_citation_indices.push((number, footnote_regions.len()));
                        footnote_regions.push(FootnoteRegion {
                            activation_bar_y: footnote_activation_bar_y(
                                text.origin_y,
                                line.metrics(),
                            ),
                            reference_number: if brush.footnote_reference_group & 0x2000_0000 != 0 {
                                0x2000_0000 | number
                            } else {
                                number
                            },
                            website: None,
                            bounds,
                            source: source.cloned(),
                            reference_owner,
                            citation_number: if brush.footnote_reference_group & 0x2000_0000 != 0 {
                                0
                            } else {
                                number
                            },
                            citation_glyphs: vec![command],
                        });
                    }
                    continue;
                }
            }
            if brush.footnote_reference && brush.footnote_reference_group & 0x8000_0000 == 0 {
                if compiled_footnote_groups.contains(&brush.footnote_reference_group) {
                    continue;
                }
                let website = text
                    .citations
                    .iter()
                    .find(|c| c.number == brush.footnote_reference_group)
                    .and_then(|c| c.website.clone());
                if run_source.is_some() || website.is_some() {
                    let source = run_source.cloned();
                    let center_x = text.origin_x + glyph_run.offset() + glyph_run.advance() / 2.0;
                    let bounds = if website.is_some() {
                        let size = (run.font_size() * 0.78).clamp(8.0, 12.0);
                        let metrics = line.metrics();
                        let center_y =
                            text.origin_y + (metrics.block_min_coord + metrics.block_max_coord) * 0.5;
                        Rect::new(
                            f64::from(center_x - size * 0.5),
                            f64::from(center_y - size * 0.5),
                            f64::from(center_x + size * 0.5),
                            f64::from(center_y + size * 0.5),
                        )
                    } else {
                        footnote_icon_bounds(
                            center_x,
                            text.origin_y + glyph_run.baseline(),
                            run.font_size(),
                        )
                    };
                    footnote_regions.push(FootnoteRegion {
                        activation_bar_y: footnote_activation_bar_y(text.origin_y, line.metrics()),
                        reference_owner: source
                            .as_ref()
                            .map(rebook_publication::source_block_identity),
                        reference_number: 0x2000_0000
                            | (brush.footnote_reference_group & 0x1fff_ffff),
                        website: text
                            .citations
                            .iter()
                            .find(|c| c.number == brush.footnote_reference_group)
                            .and_then(|c| c.website.clone()),
                        bounds,
                        source,
                        citation_number: 0,
                        citation_glyphs: vec![],
                    });
                    compiled_footnote_groups.push(brush.footnote_reference_group);
                }
                continue;
            }
            let synthesis = run.synthesis();
            let embolden = synthetic_embolden(synthesis.embolden(), run.font_size());
            let glyph_transform = synthesis
                .skew()
                .map(|angle| Affine::skew(f64::from(angle.to_radians().tan()), 0.0));
            let glyphs = glyph_run
                .positioned_glyphs()
                .map(|glyph| Glyph {
                    id: glyph.id,
                    x: glyph.x + brush.ruby_inset,
                    y: glyph.y + baseline_offset,
                })
                .collect::<Vec<_>>()
                .into();
            commands.push(DisplayCommand::Glyphs(GlyphCommand {
                font: run.font().clone(),
                font_size: run.font_size(),
                normalized_coords: run
                    .normalized_coords()
                    .iter()
                    .map(|c| c.to_bits())
                    .collect::<Vec<_>>()
                    .into(),
                embolden,
                color: color(brush.color),
                transform,
                glyph_transform,
                glyphs,
                source_owner: run_source.map(rebook_publication::source_block_identity),
                is_accent_link: brush.color.blue > brush.color.red.saturating_add(20)
                    && brush.color.blue > brush.color.green.saturating_add(10),
            }));

            let decoration = |offset: f32, size: f32| {
                let y = f64::from(glyph_run.baseline() + baseline_offset - offset + size / 2.0)
                    + f64::from(text.origin_y);
                let x = f64::from(glyph_run.offset() + text.origin_x);
                DisplayCommand::Rule(RuleCommand {
                    start: (x, y),
                    end: (x + f64::from(glyph_run.advance()), y),
                    width: f64::from(size.max(1.0)),
                    color: color(brush.color),
                })
            };
            if brush.underline {
                let metrics = run.font_metrics();
                commands.push(decoration(metrics.underline_offset, metrics.underline_size));
            }
            if brush.strikethrough {
                let metrics = run.font_metrics();
                commands.push(decoration(metrics.strikethrough_offset, metrics.strikethrough_size));
            }
        }
    }
}

fn synthetic_embolden(enabled: bool, font_size: f32) -> Vec2 {
    if !enabled || !font_size.is_finite() || font_size <= 0.0 {
        return Vec2::ZERO;
    }
    let amount = f64::from(font_size) * synthetic_embolden_em(400., 700.);
    Vec2::new(amount, amount)
}

fn color(value: Rgba) -> Color {
    Color::from_rgba8(value.red, value.green, value.blue, value.alpha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use parley::{Alignment, AlignmentOptions, FontContext, LayoutContext, StyleProperty};
    use rebook_layout::{
        FixedPageTextReplacementPlacement, FixedPageTextReplacementSegmentPlacement,
        ImagePlacement, InlineImage, LayoutViewport, PageItem, PageLayout, QuotePlacement,
        RasterImage, SeparatorPlacement, TextBrush, TextPlacement,
    };

    #[test]
    fn synthetic_bold_uses_two_and_a_half_percent_em_outline_expansion() {
        assert_eq!(synthetic_embolden_em(500., 500.), 0.);
        assert_eq!(synthetic_embolden_em(700., 500.), 0.);
        assert_eq!(synthetic_embolden_em(400., 500.), 0.025 / 3.);
        assert_eq!(synthetic_embolden_em(300., 700.), 0.025);
        let regular = synthetic_embolden(false, 20.0);
        let bold = synthetic_embolden(true, 20.0);

        assert_eq!(regular, Vec2::ZERO);
        assert!((bold.x - 0.5).abs() < f64::EPSILON);
        assert!((bold.y - 0.5).abs() < f64::EPSILON);
        assert_eq!(synthetic_embolden(true, 0.0), Vec2::ZERO);
        assert_eq!(synthetic_embolden(true, f32::NAN), Vec2::ZERO);
    }

    #[test]
    fn rounded_quote_decorations_are_painted_below_source_overlays() {
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(200, 200).unwrap(),
            background: Rgba {
                red: 255,
                green: 255,
                blue: 255,
                alpha: 255,
            },
            leading_gap: 0.0,
            items: vec![PageItem::Quote(QuotePlacement {
                x: 20.0,
                y: 30.0,
                width: 160.0,
                height: 80.0,
                continued_before: false,
                continued_after: false,
                fill: Rgba {
                    alpha: 0,
                    ..Rgba::BLACK
                },
                accent: Rgba {
                    red: 0xD1,
                    green: 0xD7,
                    blue: 0xDE,
                    alpha: 255,
                },
                sources: Vec::new(),
            })],
        };

        let list = DisplayListCompiler.compile(&page);
        let quote_decorations = list
            .commands
            .iter()
            .filter(|command| matches!(command, DisplayCommand::FillRoundedRect(_)))
            .collect::<Vec<_>>();
        assert_eq!(quote_decorations.len(), 1);
        assert!(
            quote_decorations
                .iter()
                .all(|command| command.paints_below_source_overlays())
        );
    }

    #[test]
    fn continued_quote_segments_trim_page_padding_and_join_the_accent() {
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(200, 200).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![
                PageItem::Quote(QuotePlacement {
                    x: 20.0,
                    y: 10.0,
                    width: 160.0,
                    height: 180.0,
                    continued_before: true,
                    continued_after: true,
                    fill: Rgba {
                        alpha: 0,
                        ..Rgba::BLACK
                    },
                    accent: Rgba::BLACK,
                    sources: Vec::new(),
                }),
                PageItem::Separator(SeparatorPlacement {
                    height: 1.,
                    decoration: None,
                    x: 40.0,
                    y: 50.0,
                    width: 80.0,
                }),
            ],
        };

        let list = DisplayListCompiler.compile(&page);
        assert_eq!(list.content_top(), Some(50.0));
        assert_eq!(list.content_bottom(), Some(51.0));
        let accent = list
            .commands
            .iter()
            .find_map(|command| match command {
                DisplayCommand::FillRoundedRect(command) => Some(command.rect.bounding_box()),
                _ => None,
            })
            .expect("continued quote should paint an accent");
        assert_eq!(accent.y0, 10.0);
        assert_eq!(accent.y1, 190.0);
    }

    #[test]
    fn matching_quote_continuations_expose_a_scroll_bridge() {
        let spine = SpineItemId::new("chapter").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "quote".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "quote".into(),
                text_offset: 20,
            },
        };
        let page = |continued_before, continued_after| {
            DisplayListCompiler.compile(&PageLayout {
                decorations: Vec::new(),
                viewport: LayoutViewport::new(200, 200).unwrap(),
                background: Rgba::BLACK,
                leading_gap: 0.0,
                items: vec![PageItem::Quote(QuotePlacement {
                    x: 20.0,
                    y: 10.0,
                    width: 160.0,
                    height: 180.0,
                    continued_before,
                    continued_after,
                    fill: Rgba {
                        alpha: 0,
                        ..Rgba::BLACK
                    },
                    accent: Rgba::BLACK,
                    sources: vec![source.clone()],
                })],
            })
        };

        let first = page(false, true);
        let second = page(true, false);
        assert_eq!(
            first.source_block_bounds(std::slice::from_ref(&source)),
            Some(Rect::new(20.0, 10.0, 180.0, 190.0))
        );
        let bridge = first
            .quote_bridge_to(&second)
            .expect("matching continuation slices should expose their accent style");
        assert_eq!(bridge.x, 26.0);
        assert_eq!(bridge.width, 4.0);
    }
    use rebook_publication::{
        FixedPageTextLayer, FixedPageTextRect, FixedPageTextSpan, SourceAnchor, SourceRange,
        SpineItemId,
    };

    #[test]
    fn multiline_highlight_geometry_overlaps_adjacent_antialiased_edges() {
        let path = source_range_highlight_path([
            Rect::new(10.0, 10.0, 80.0, 25.0),
            Rect::new(10.0, 25.0, 60.0, 40.0),
        ]);

        assert_eq!(path.bounding_box(), Rect::new(10.0, 9.5, 80.0, 40.5));
        assert_eq!(
            path.elements()
                .iter()
                .filter(|element| matches!(element, kurbo::PathEl::MoveTo(_)))
                .count(),
            2
        );
    }

    #[test]
    fn rendered_formula_preview_keeps_original_pixels_and_latex() {
        let original = rebook_layout::RasterImage {
            deferred: None,
            origin: None,
            blob: None,
            width: 3,
            height: 2,
            pixels: vec![127; 24].into(),
        };
        let pixels = original.pixels.clone();
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 240).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Image(ImagePlacement {
                clip: None,
                formula_presentation: Some(rebook_layout::FormulaPresentation {
                    original,
                    source: rebook_publication::MathSource::from_latex(r"\sigma=\sqrt{k\theta^2}".into()),
                }),
                image: rebook_layout::RasterImage {
                    deferred: None,
                    origin: None,
                    blob: None,
                    width: 40,
                    height: 20,
                    pixels: vec![255; 40 * 20 * 4].into(),
                },
                x: 20.0,
                y: 30.0,
                width: 100.0,
                height: 50.0,
                source: None,
                text_layer: None,
                replacement: None,
            })],
        };
        let display = DisplayListCompiler.compile(&page);
        let hit = display.image_at(60.0, 50.0).unwrap();
        assert_eq!((hit.width, hit.height), (3, 2));
        assert_eq!(hit.pixels, pixels);
        assert_eq!(hit.formula.as_ref().and_then(rebook_publication::MathSource::as_latex), Some(r"\sigma=\sqrt{k\theta^2}"));
        assert_eq!(hit.bounds, Rect::new(20.0, 30.0, 120.0, 80.0));
    }

    #[test]
    fn text_figure_focus_includes_the_whole_panel_without_expanding_text_selection() {
        let source = SourceRange {
            start: SourceAnchor { spine: SpineItemId::new("chapter").unwrap(), node: "cell".into(), text_offset: 0 },
            end: SourceAnchor { spine: SpineItemId::new("chapter").unwrap(), node: "cell".into(), text_offset: 5 },
        };
        let mut other = source.clone();
        other.start.node = "other-cell".into();
        other.end.node = "other-cell".into();
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(500, 500).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![
                PageItem::FigureBody(rebook_layout::FigureBodyPlacement {
                    paint_background: true,
                    x: 40.0, y: 60.0, width: 300.0, height: 100.0, sources: vec![source.clone()],
                }),
                PageItem::FigureBody(rebook_layout::FigureBodyPlacement {
                    paint_background: true,
                    x: 40.0, y: 200.0, width: 300.0, height: 100.0, sources: vec![other.clone()],
                }),
            ],
        };
        let display = DisplayListCompiler.compile(&page);
        assert_eq!(display.source_content_bounds(std::slice::from_ref(&source)),
            Some(Rect::new(40.0, 60.0, 340.0, 160.0)));
        assert_eq!(display.source_content_bounds(std::slice::from_ref(&other)),
            Some(Rect::new(40.0, 200.0, 340.0, 300.0)));
        assert!(display.source_rects(&[source.clone()]).is_empty(), "padding is not selectable text");
        assert!(display.geometry_sources().any(|range| range == &source));
    }

    #[test]
    fn empty_page_still_has_a_background() {
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 240).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: Vec::new(),
        };
        let list = DisplayListCompiler.compile(&page);
        assert_eq!(list.width(), 320);
        assert_eq!(list.height(), 240);
        assert_eq!(list.content_top(), None);
        assert_eq!(list.content_bottom(), None);
        assert_eq!(list.command_count(), 0);
    }

    #[test]
    fn multi_run_footnote_reference_compiles_to_one_icon_region() {
        let text: Arc<str> = "A【3】".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        builder.push(
            StyleProperty::Brush(TextBrush {
                ruby_inset: 0.0,
                paint: None,
                media_reference: None,
                color: Rgba::BLACK,
                underline: false,
                strikethrough: false,
                baseline: TextBaseline::Superscript,
                footnote_reference: true,
                footnote_reference_group: 1,
            }),
            1..8,
        );
        // Force the semantic marker into several glyph runs independently of the
        // fonts installed on the test machine. All runs must still become one icon.
        builder.push(StyleProperty::FontSize(17.0), 4..5);
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(240.0));
        layout.align(Alignment::Start, AlignmentOptions::default());
        let source = SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("chapter-1").unwrap(),
                node: "paragraph-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("chapter-1").unwrap(),
                node: "paragraph-1".into(),
                text_offset: 8,
            },
        };
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 240).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text,
                source_text_start: 0,
                lines: 0..1,
                origin_x: 24.0,
                origin_y: 24.0,
                available_width: 240.0,
                source: Some(source.clone()),
                inline_images: Arc::from([]),
            })],
        };

        let list = DisplayListCompiler.compile(&page);
        assert_eq!(list.footnote_regions.len(), 1);
        assert_eq!(list.footnote_regions[0].source, Some(source.clone()));
        let icon_bounds = list.footnote_regions[0].bounds;
        let marker_center = (icon_bounds.center().x as f32,icon_bounds.center().y as f32);
        assert_eq!(list.footnote_touch_point(marker_center.0,marker_center.1,48.),Some(marker_center));
        assert_eq!(list.footnote_touch_point(icon_bounds.x1 as f32+8.,marker_center.1,48.),Some(marker_center));
        assert!(list.footnote_touch_point(icon_bounds.x1 as f32+48.,marker_center.1,48.).is_none());
        assert_eq!(
            list.footnote_source_at(icon_bounds.center().x as f32, icon_bounds.center().y as f32),
            Some(source.clone())
        );
        assert_eq!(list.footnote_source_at(0.0, 0.0), None);
        let shifted = list.translate_source_text(&source, 1.85);
        assert!(
            (shifted.source_text_baseline(&source).unwrap()
                - list.source_text_baseline(&source).unwrap()
                - 1.85)
                .abs()
                < 0.001
        );
        let shifted_icon = shifted.footnote_regions[0].bounds;
        assert!(
            (shifted.footnote_regions[0].activation_bar_y
                - list.footnote_regions[0].activation_bar_y
                - 1.85)
                .abs()
                < 0.001
        );
        assert!((shifted_icon.y0 - icon_bounds.y0 - 1.85).abs() < 0.001);
        assert_eq!(
            shifted.footnote_source_at(
                shifted_icon.center().x as f32,
                shifted_icon.center().y as f32
            ),
            Some(source.clone())
        );
        for (old, new) in list
            .source_rects(std::slice::from_ref(&source))
            .iter()
            .zip(shifted.source_rects(std::slice::from_ref(&source)))
        {
            assert!((new.y0 - old.y0 - 1.85).abs() < 0.001);
            assert_eq!(old.x0, new.x0);
        }
        let painted_glyphs = list
            .commands
            .iter()
            .filter_map(|command| match command {
                DisplayCommand::Glyphs(command) => Some(command.glyphs.len()),
                _ => None,
            })
            .sum::<usize>();
        assert_eq!(painted_glyphs, 1);
    }

    #[test]
    fn footnote_icon_uses_a_stable_optical_superscript_position() {
        let baseline = 40.0;
        let bounds = footnote_icon_bounds(24.0, baseline, 20.0);

        assert!((bounds.width() - 12.0).abs() < f64::EPSILON);
        assert!((bounds.height() - 12.0).abs() < f64::EPSILON);
        assert!((bounds.center().x - 24.0).abs() < f64::EPSILON);
        assert!((bounds.center().y - 31.84).abs() < 0.001);
        assert!(bounds.y1 < f64::from(baseline));
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the test uses small, bounded logical page coordinates"
    )]
    fn text_hits_and_source_ranges_round_trip_through_retained_geometry() {
        let text: Arc<str> = "hello world".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(240.0));
        layout.align(Alignment::Start, AlignmentOptions::default());
        let spine = SpineItemId::new("chapter-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "paragraph-1".into(),
                text_offset: 11,
            },
        };
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 240).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text,
                source_text_start: 0,
                lines: 0..1,
                origin_x: 24.0,
                origin_y: 24.0,
                available_width: 240.0,
                source: Some(source.clone()),
                inline_images: Arc::from([]),
            })],
        };
        let list = DisplayListCompiler.compile(&page);
        assert!(
            list.content_bottom()
                .is_some_and(|bottom| bottom > 24.0 && bottom < 80.0),
            "text content should end near its shaped line rather than the 240px page boundary"
        );
        let text_bounds = list
            .source_rects(std::slice::from_ref(&source))
            .into_iter()
            .reduce(|bounds, next| bounds.union(next))
            .unwrap();
        assert_eq!(
            list.source_block_bounds(std::slice::from_ref(&source)),
            Some(Rect::new(
                16.0,
                text_bounds.y0 - 6.0,
                272.0,
                text_bounds.y1 + 6.0,
            ))
        );
        let selected_source = SourceRange {
            start: SourceAnchor {
                spine: SpineItemId::new("chapter-1").unwrap(),
                node: "paragraph-1".into(),
                text_offset: 1,
            },
            end: SourceAnchor {
                spine: SpineItemId::new("chapter-1").unwrap(),
                node: "paragraph-1".into(),
                text_offset: 5,
            },
        };
        let rects = list.source_rects(std::slice::from_ref(&selected_source));
        assert!(!rects.is_empty());
        let point = rects[0].center();
        assert!(
            list.hit_test_text(point.x as f32, point.y as f32, true)
                .is_some()
        );

        let fragment = list.selection_fragment(0, 1..5).unwrap();
        assert_eq!(fragment.quote, "ello");
        assert_eq!(fragment.range, selected_source);
        assert!(!fragment.rects.is_empty());
    }

    #[test]
    fn translated_text_maps_selection_offsets_to_the_original_source_span() {
        let text: Arc<str> = "这是较短的完整译文".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(240.0));
        layout.align(Alignment::Start, AlignmentOptions::default());
        let spine = SpineItemId::new("chapter-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "paragraph-1".into(),
                text_offset: 224,
            },
        };
        let line_count = layout.len();
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 240).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text: Arc::clone(&text),
                source_text_start: 0,
                lines: 0..line_count,
                origin_x: 24.0,
                origin_y: 24.0,
                available_width: 240.0,
                source: Some(source.clone()),
                inline_images: Arc::from([]),
            })],
        };
        let list = DisplayListCompiler.compile(&page);

        let selection = list.selection_fragment(0, 0..text.len()).unwrap();
        assert_eq!(selection.range, source);
        assert!(!list.source_rects(std::slice::from_ref(&source)).is_empty());
    }

    #[test]
    fn trailing_inline_only_line_does_not_hide_preceding_source_text() {
        let text: Arc<str> =
            "Of course it is necessary that the letters be beautiful. Given a sequence".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        builder.push_inline_box(parley::InlineBox {
            id: 1,
            kind: parley::InlineBoxKind::InFlow,
            index: text.len(),
            width: 220.0,
            height: 60.0,
            baseline: None,
            vertical_align: parley::VerticalAlign::BASELINE,
        });
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(160.0));
        layout.align(Alignment::Start, AlignmentOptions::default());
        let line_count = layout.len();
        let trailing_range = layout
            .get(line_count - 1)
            .expect("inline formula line")
            .text_range();
        assert!(
            trailing_range.end <= trailing_range.start,
            "the regression needs an inline-only trailing line"
        );

        let spine = SpineItemId::new("chapter-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-with-formula".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "paragraph-with-formula".into(),
                text_offset: u64::try_from(text.chars().count()).unwrap(),
            },
        };
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 360).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text,
                source_text_start: 0,
                lines: 0..line_count,
                origin_x: 24.0,
                origin_y: 24.0,
                available_width: 160.0,
                source: Some(source.clone()),
                inline_images: Arc::from([InlineImage {
                    formula_presentation: None,
                    id: 1,
                    image: RasterImage {
                        deferred: None,
                        origin: None,
                        blob: None,
                        width: 1,
                        height: 1,
                        pixels: Arc::from([0_u8, 0, 0, 255]),
                    },
                    width: 220.0,
                    height: 60.0,
                    offset_y: 0.0,
                }]),
            })],
        };
        let list = DisplayListCompiler.compile(&page);

        let rects = list.source_rects(std::slice::from_ref(&source));
        assert!(!rects.is_empty());
        assert!(
            rects
                .iter()
                .any(|rect| rect.width() == 220.0 && rect.height() == 60.0),
            "the complete semantic block should include its trailing formula"
        );
    }

    #[test]
    fn pure_formula_with_empty_source_span_has_selectable_geometry() {
        let text: Arc<str> = "".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        builder.push_inline_box(parley::InlineBox {
            id: 7,
            kind: parley::InlineBoxKind::InFlow,
            index: 0,
            width: 180.0,
            height: 44.0,
            baseline: None,
            vertical_align: parley::VerticalAlign::BASELINE,
        });
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(240.0));
        layout.align(Alignment::Start, AlignmentOptions::default());
        let line_count = layout.len();
        let spine = SpineItemId::new("chapter-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "formula-only".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "formula-only".into(),
                text_offset: 0,
            },
        };
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 180).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text,
                source_text_start: 0,
                lines: 0..line_count,
                origin_x: 24.0,
                origin_y: 24.0,
                available_width: 240.0,
                source: Some(source.clone()),
                inline_images: Arc::from([InlineImage {
                    formula_presentation: None,
                    id: 7,
                    image: RasterImage {
                        deferred: None,
                        origin: None,
                        blob: None,
                        width: 1,
                        height: 1,
                        pixels: Arc::from([0_u8, 0, 0, 255]),
                    },
                    width: 180.0,
                    height: 44.0,
                    offset_y: 0.0,
                }]),
            })],
        };
        let list = DisplayListCompiler.compile(&page);

        let rects = list.source_rects(std::slice::from_ref(&source));
        assert_eq!(rects.len(), 1);
        assert_eq!(rects[0].width(), 180.0);
        assert_eq!(rects[0].height(), 44.0);
    }

    #[test]
    fn selection_covers_the_visual_width_of_justified_middle_lines() {
        let text: Arc<str> =
            "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(150.0));
        layout.align(Alignment::Justify, AlignmentOptions::default());

        let line_y = layout
            .lines()
            .skip(1)
            .take(layout.len().saturating_sub(2))
            .find_map(|line| {
                let visual_advance = line
                    .runs()
                    .map(|run| {
                        run.visual_clusters()
                            .map(|cluster| cluster.advance())
                            .sum::<f32>()
                    })
                    .sum::<f32>();
                (visual_advance > line.metrics().advance + 1.0)
                    .then_some(line.metrics().block_min_coord)
            })
            .expect("the fixture should contain a justified middle line");
        let expected_right = shared_wrapped_content_end(&layout);

        let spine = SpineItemId::new("chapter-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "paragraph-1".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "paragraph-1".into(),
                text_offset: u64::try_from(text.chars().count()).unwrap(),
            },
        };
        let line_count = layout.len();
        let origin_x = 24.0;
        let origin_y = 24.0;
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 240).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text: Arc::clone(&text),
                source_text_start: 0,
                lines: 0..line_count,
                origin_x,
                origin_y,
                available_width: 240.0,
                source: Some(source),
                inline_images: Arc::from([]),
            })],
        };

        let fragment = DisplayListCompiler
            .compile(&page)
            .selection_fragment(0, 0..text.len())
            .unwrap();
        let rect = fragment
            .rects
            .iter()
            .find(|rect| (rect.y0 - f64::from(line_y + origin_y)).abs() < 0.01)
            .expect("the justified line should have selection geometry");

        assert!((rect.x1 - f64::from(expected_right + origin_x)).abs() < 0.01);
    }

    #[test]
    fn hanging_indent_highlight_aligns_first_and_continuation_line_right_edges() {
        let text: Arc<str> =
            "•\u{00a0}alpha beta gamma delta epsilon zeta eta theta iota kappa lambda mu".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(None);
        let source_start = "•\u{00a0}".len();
        let initial = Selection::new(
            Cursor::from_byte_index(&layout, source_start, Affinity::Downstream),
            Cursor::from_byte_index(&layout, text.len(), Affinity::Upstream),
        )
        .geometry(&layout);
        let text_inset = initial[0].0.x0 as f32 - 0.5;
        layout.set_text_indent(
            text_inset,
            parley::IndentOptions {
                hanging: true,
                ..parley::IndentOptions::default()
            },
        );
        layout.break_all_lines(Some(150.0));
        layout.align(Alignment::Justify, AlignmentOptions::default());
        let first = layout.get(0).expect("fixture should have a first line");
        let continuation = layout.get(1).expect("fixture should wrap");
        let expected_right = shared_wrapped_content_end(&layout);
        let first_y = first.metrics().block_min_coord;
        let continuation_y = continuation.metrics().block_min_coord;

        let spine = SpineItemId::new("chapter-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "list-item".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "list-item".into(),
                text_offset: u64::try_from(text.chars().count()).unwrap(),
            },
        };
        let line_count = layout.len();
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(240, 240).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text: Arc::clone(&text),
                source_text_start: "•\u{00a0}".len(),
                lines: 0..line_count,
                origin_x: 24.0,
                origin_y: 24.0,
                available_width: 180.0,
                source: Some(source.clone()),
                inline_images: Arc::from([]),
            })],
        };
        let display = DisplayListCompiler.compile(&page);
        let semantic = display.source_content_bounds(std::slice::from_ref(&source)).unwrap();
        assert!(semantic.x0 <= 24.01, "semantic focus must include the generated marker");
        let fragment = display
            .selection_fragment(0, "•\u{00a0}".len()..text.len())
            .unwrap();
        let first_rect = fragment
            .rects
            .iter()
            .find(|rect| (rect.y0 - f64::from(first_y + 24.0)).abs() < 0.01)
            .unwrap();
        let continuation_rect = fragment
            .rects
            .iter()
            .find(|rect| (rect.y0 - f64::from(continuation_y + 24.0)).abs() < 0.01)
            .unwrap();
        assert!((first_rect.x1 - f64::from(expected_right + 24.0)).abs() < 0.01);
        assert!(
            first_rect.x0 > 24.0,
            "synthetic list marker must remain outside the source-backed highlight"
        );
        assert!(
            (first_rect.x0 - continuation_rect.x0).abs() < 0.01,
            "the first line must share the hanging inset without including the marker"
        );
        assert!((continuation_rect.x1 - f64::from(expected_right + 24.0)).abs() < 0.01);
    }

    #[test]
    fn list_hyphens_are_inside_activation_geometry_without_becoming_source_text() {
        use rebook_layout::{LayoutEngine, ReaderStyle, ReaderTypesetting, SpreadMode};
        use rebook_publication::{
            Block, BlockStyle, Book, BookSource, Inline, Metadata, PublicationError, PublicationId,
            PublicationUrl, Resource, TextBlock, TextBlockKind, TextLanguage, TextRun, TextStyle,
            WritingSystem,
        };
        struct Source(Book);
        impl BookSource for Source {
            fn book(&self) -> &Book {
                &self.0
            }
            fn parse_section(
                &self,
                _: usize,
            ) -> Result<rebook_publication::Section, PublicationError> {
                unreachable!()
            }
            fn resource(&self, _: &PublicationUrl) -> Result<Resource, PublicationError> {
                unreachable!()
            }
        }
        let source = Source(Book {
            id: PublicationId::new("list-hyphen-geometry").unwrap(),
            metadata: Metadata {
                languages: vec!["en-US".into()],
                ..Metadata::default()
            },
            cover: None,
            sections: vec![],
            table_of_contents: vec![],
        });
        let body = "Do this exercise four times, once per day for four consecutive days. Keep in mind: Write for fifteen to twenty minutes about a challenging event that affected your life. Extraordinary typographical considerations improve international readability and representation.";
        let start = SourceAnchor {
            spine: rebook_publication::SpineItemId::new("chapter").unwrap(),
            node: "list-item".into(),
            text_offset: 0,
        };
        let range = SourceRange {
            end: SourceAnchor {
                text_offset: body.chars().count() as u64,
                ..start.clone()
            },
            start,
        };
        let style = ReaderStyle {
            typesetting: ReaderTypesetting::unified(),
            writing_system: WritingSystem::Latin,
            spread: SpreadMode::Single,
            horizontal_margin: 12.0,
            top_margin: 12.0,
            bottom_margin: 12.0,
            ..ReaderStyle::default()
        };
        // The regression depends on exact line breaks. CI runners do not have
        // the reader's default Literata installed, so register the bundled font
        // instead of allowing platform-dependent serif fallback metrics.
        const LATIN: &[u8] = include_bytes!("../../../assets/fonts/Literata-opsz-wght.ttf");
        let mut engine =
            LayoutEngine::with_fonts([rebook_layout::ReaderFontBlob::new(Arc::new(LATIN))]);
        let mut hyphen_count = 0;
        let mut continuation_hyphen = false;
        let mut extends_source_glyphs = false;
        for depth in [0, 1] {
            let block = Block::Text(TextBlock {
                kind: TextBlockKind::ListItem {
                    ordered: false,
                    ordinal: 1,
                    marker_visible: true,
                    depth,
                },
                content: vec![Inline::Text(TextRun {
                    text: body.into(),
                    style: TextStyle {
                        language: TextLanguage::EnglishUs,
                        ..TextStyle::default()
                    },
                    link: None,
                })],
                style: BlockStyle::default(),
                source: Some(range.clone()),
            });
            for width in [160, 220, 300] {
                let layout = engine
                    .layout_blocks(
                        &source,
                        std::slice::from_ref(&block),
                        LayoutViewport::new(width, 180).unwrap(),
                        &style,
                    )
                    .unwrap();
                let mut copied = String::new();
                for page in &layout.pages {
                    let list = DisplayListCompiler.compile(page);
                    let rects = list.source_rects(std::slice::from_ref(&range));
                    let emitted = page.items.iter().filter(|item| matches!(item, PageItem::Text(t) if t.source.is_none() && t.text.as_ref()=="\u{2010}")).count();
                    let attached: usize = list
                        .text_regions
                        .iter()
                        .map(|r| match r {
                            TextRegion::Shaped(r) => r.discretionary_hyphens.len(),
                            _ => 0,
                        })
                        .sum();
                    assert_eq!(
                        attached, emitted,
                        "every display-only hyphen needs parent geometry"
                    );
                    for (region_index, region) in list.text_regions.iter().enumerate() {
                        let TextRegion::Shaped(region) = region else {
                            continue;
                        };
                        let visible = region.visible_byte_range().unwrap();
                        let fragment = region.selection_fragment(visible).unwrap();
                        let body_left = rebook_layout::reading_content_left(width as f32, &style)
                            + (f32::from(depth) + 1.0) * style.typography.font_size * style.typesetting.list_indent_em;
                        assert!(fragment.rects.iter().all(|rect| rect.x0 >= f64::from(body_left) - 0.1),
                            "source highlights must exclude the outdented marker");
                        if let Some(marker) = region.marker_bounds_for_sources(std::slice::from_ref(&range)) {
                            assert!(marker.x0 < f64::from(body_left));
                            assert!(marker.x0 >= -0.1, "outdented markers must stay on the page");
                        }
                        copied.push_str(&fragment.quote);
                        for hyphen in &region.discretionary_hyphens {
                            hyphen_count += 1;
                            continuation_hyphen |= hyphen.line_index > 0;
                            let line = region.layout.get(hyphen.line_index).unwrap();
                            let glyph_end = line
                                .items()
                                .filter_map(|item| match item {
                                    PositionedLayoutItem::GlyphRun(run) => {
                                        Some(run.offset() + run.advance())
                                    }
                                    PositionedLayoutItem::InlineBox(_) => None,
                                })
                                .fold(0.0_f32, f32::max)
                                - line.metrics().hanging_advance;
                            extends_source_glyphs |= hyphen.end > glyph_end + 0.01;
                            let x = f64::from(region.origin_x + hyphen.end);
                            let y = region.origin_y + line.metrics().baseline;
                            assert!(
                                rects.iter().any(|rect| rect.y0 <= f64::from(y)
                                    && rect.y1 >= f64::from(y)
                                    && rect.x1 >= x - 0.01),
                                "active geometry excludes the rendered hyphen"
                            );
                            let last = line
                                .runs()
                                .filter_map(|run| {
                                    run.visual_clusters()
                                        .last()
                                        .map(|cluster| cluster.text_range())
                                })
                                .last()
                                .unwrap();
                            let partial =
                                list.selection_fragment(region_index, last.clone()).unwrap();
                            assert!(partial.rects.iter().any(|rect| rect.x1 >= x - 0.01));
                            assert!(!partial.quote.contains('\u{2010}'));
                            let hit = list
                                .hit_test_text(
                                    region.origin_x + f32::midpoint(hyphen.start, hyphen.end),
                                    y,
                                    true,
                                )
                                .unwrap();
                            assert_eq!(hit.region_index, region_index);
                            assert_eq!(hit.cluster_end, last.end);
                            let earlier = region.selection_rects(
                                line.text_range().start.max(region.source_text_start)..last.start,
                            );
                            assert!(
                                earlier.iter().all(|rect| rect.x1 < x),
                                "a selection before the final cluster must not include the hyphen"
                            );
                        }
                    }
                }
                assert_eq!(
                    copied, body,
                    "copying must omit both synthetic markers and hyphens"
                );
            }
        }
        assert!(
            hyphen_count > 0 && continuation_hyphen,
            "fixture must exercise hyphens on hanging continuation lines"
        );
        assert!(
            extends_source_glyphs,
            "fixture must exercise display-only hyphens extending past their source glyphs"
        );
    }

    #[test]
    fn wrapped_mixed_text_uses_line_width_while_the_last_line_stays_content_sized() {
        let text: Arc<str> =
            "中文 FitText mixed content with several English words and 中文结尾".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(18.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(180.0));
        layout.align(Alignment::Justify, AlignmentOptions::default());
        assert!(layout.len() >= 2);

        let first = layout.get(0).unwrap();
        let last = layout.get(layout.len() - 1).unwrap();
        assert!(matches!(first.break_reason(), BreakReason::Regular));
        assert_eq!(last.break_reason(), BreakReason::None);
        let expected_wrapped_right = shared_wrapped_content_end(&layout);
        let last_content_right = last.metrics().offset
            + last.metrics().inline_min_coord
            + last
                .runs()
                .map(|run| {
                    run.visual_clusters()
                        .map(|cluster| cluster.advance())
                        .sum::<f32>()
                })
                .sum::<f32>();
        let expected_last_limit = last.metrics().inline_max_coord;

        let spine = SpineItemId::new("chapter-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "mixed-paragraph".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "mixed-paragraph".into(),
                text_offset: u64::try_from(text.chars().count()).unwrap(),
            },
        };
        let first_y = first.metrics().block_min_coord;
        let last_y = last.metrics().block_min_coord;
        let line_count = layout.len();
        let origin_x = 24.0;
        let origin_y = 24.0;
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(320, 300).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Text(TextPlacement {
                source_spans: Arc::from([]),
                ruby: Arc::from([]),
                citations: Arc::from([]),
                layout: Arc::new(layout),
                text: Arc::clone(&text),
                source_text_start: 0,
                lines: 0..line_count,
                origin_x,
                origin_y,
                available_width: 240.0,
                source: Some(source),
                inline_images: Arc::from([]),
            })],
        };

        let fragment = DisplayListCompiler
            .compile(&page)
            .selection_fragment(0, 0..text.len())
            .unwrap();
        let wrapped_rect = fragment
            .rects
            .iter()
            .find(|rect| (rect.y0 - f64::from(first_y + origin_y)).abs() < 0.01)
            .unwrap();
        let last_rect = fragment
            .rects
            .iter()
            .find(|rect| (rect.y0 - f64::from(last_y + origin_y)).abs() < 0.01)
            .unwrap();

        assert!(
            (wrapped_rect.x1 - f64::from(expected_wrapped_right + origin_x)).abs() < 0.01,
            "wrapped right={} expected={}",
            wrapped_rect.x1,
            expected_wrapped_right + origin_x
        );
        assert!((last_rect.x1 - f64::from(last_content_right + origin_x)).abs() < 0.01);
        assert!(last_rect.x1 < f64::from(expected_last_limit + origin_x));
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        reason = "the test uses small, bounded logical page coordinates"
    )]
    fn fixed_page_text_geometry_supports_hit_testing_and_source_ranges() {
        let spine = SpineItemId::new("pdf-page-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "pdf-page-text".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "pdf-page-text".into(),
                text_offset: 3,
            },
        };
        let spans = (0_u16..3)
            .map(|index| FixedPageTextSpan {
                char_range: u64::from(index)..u64::from(index + 1),
                rect: FixedPageTextRect {
                    x: 10.0 + f32::from(index) * 10.0,
                    y: 20.0,
                    width: 9.0,
                    height: 12.0,
                },
            })
            .collect();
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(200, 200).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Image(ImagePlacement {
                clip: None,
                formula_presentation: None,
                image: RasterImage {
                    deferred: None,
                    origin: None,
                    blob: None,
                    width: 100,
                    height: 100,
                    pixels: vec![255; 100 * 100 * 4].into(),
                },
                x: 50.0,
                y: 40.0,
                width: 100.0,
                height: 100.0,
                source: Some(source.clone()),
                text_layer: Some(FixedPageTextLayer {
                    width: 100.0,
                    height: 100.0,
                    text: "PDF".into(),
                    spans,
                    replacement: None,
                }),
                replacement: None,
            })],
        };

        let list = DisplayListCompiler.compile(&page);
        assert_eq!(list.text_region_count(), 1);
        let image_data = list.image_data().collect::<Vec<_>>();
        assert_eq!(image_data.len(), 1);
        assert_eq!((image_data[0].width, image_data[0].height), (100, 100));
        assert_eq!(image_data[0].data.len(), 100 * 100 * 4);
        assert_eq!(
            list.image_bounds(),
            Some(Rect::new(50.0, 40.0, 150.0, 140.0))
        );
        assert_eq!(
            list.image_source_rects(std::slice::from_ref(&source)),
            [Rect::new(50.0, 40.0, 150.0, 140.0)]
        );
        let rects = list.source_rects(std::slice::from_ref(&source));
        assert_eq!(rects.len(), 1);
        let point = rects[0].center();
        let image = list
            .image_at(point.x as f32, point.y as f32)
            .expect("fixed image should be hit-testable");
        assert_eq!((image.width, image.height), (100, 100));
        assert_eq!(image.pixels.len(), 100 * 100 * 4);
        let hit = list
            .hit_test_text(point.x as f32, point.y as f32, true)
            .expect("fixed text should be hit-testable");
        let fragment = list.selection_fragment(hit.region_index, 0..3).unwrap();
        assert_eq!(fragment.quote, "PDF");
        assert_eq!(fragment.range, source);
    }

    #[test]
    fn fixed_page_replacement_compiles_image_mask_and_translated_glyphs() {
        let text: Arc<str> = "译文".into();
        let mut font_context = FontContext::new();
        let mut layout_context = LayoutContext::new();
        let mut builder =
            layout_context.ranged_builder(&mut font_context, text.as_ref(), 1.0, false);
        builder.push_default(StyleProperty::FontSize(14.0));
        builder.push_default(StyleProperty::Brush(TextBrush {
            ruby_inset: 0.0,
            paint: None,
            media_reference: None,
            color: Rgba::BLACK,
            underline: false,
            strikethrough: false,
            baseline: TextBaseline::Normal,
            footnote_reference: false,
            footnote_reference_group: 0,
        }));
        let mut layout: Layout<TextBrush> = builder.build(text.as_ref()).into();
        layout.break_all_lines(Some(80.0));
        layout.align(Alignment::Start, AlignmentOptions::default());
        let line_count = layout.len();
        let spine = SpineItemId::new("pdf-page-1").unwrap();
        let source = SourceRange {
            start: SourceAnchor {
                spine: spine.clone(),
                node: "pdf-page-text".into(),
                text_offset: 0,
            },
            end: SourceAnchor {
                spine,
                node: "pdf-page-text".into(),
                text_offset: 2,
            },
        };
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(200, 200).unwrap(),
            background: Rgba::BLACK,
            leading_gap: 0.0,
            items: vec![PageItem::Image(ImagePlacement {
                clip: None,
                formula_presentation: None,
                image: RasterImage {
                    deferred: None,
                    origin: None,
                    blob: None,
                    width: 100,
                    height: 100,
                    pixels: [200, 201, 202, 255].repeat(100 * 100).into(),
                },
                x: 50.0,
                y: 40.0,
                width: 100.0,
                height: 100.0,
                source: Some(source.clone()),
                text_layer: None,
                replacement: Some(FixedPageTextReplacementPlacement {
                    segments: vec![FixedPageTextReplacementSegmentPlacement {
                        full_text: None,
                        rect: FixedPageTextRect {
                            x: 60.0,
                            y: 60.0,
                            width: 80.0,
                            height: 30.0,
                        },
                        text: TextPlacement {
                            source_spans: Arc::from([]),
                            ruby: Arc::from([]),
                            citations: Arc::from([]),
                            layout: Arc::new(layout),
                            text,
                            source_text_start: 0,
                            lines: 0..line_count,
                            origin_x: 64.0,
                            origin_y: 64.0,
                            available_width: 76.0,
                            source: Some(source.clone()),
                            inline_images: Arc::from([]),
                        },
                    }],
                }),
            })],
        };

        let list = DisplayListCompiler.compile(&page);

        assert!(matches!(
            list.commands.first(),
            Some(DisplayCommand::Image(_))
        ));
        assert!(matches!(
            list.commands.get(1),
            Some(DisplayCommand::FillRect(_))
        ));
        let Some(DisplayCommand::FillRect(mask)) = list.commands.get(1) else {
            unreachable!();
        };
        assert_eq!(mask.color, Color::from_rgba8(200, 201, 202, 255));
        assert!(
            list.commands
                .iter()
                .skip(2)
                .any(|command| matches!(command, DisplayCommand::Glyphs(_)))
        );
        assert_eq!(list.text_region_count(), 1);
        let fragment = list.selection_fragment(0, 0.."译文".len()).unwrap();
        assert_eq!(fragment.quote, "译文");
        assert_eq!(fragment.range, source);
    }
    #[test]
    fn overflow_clip_limits_paint_and_hit_bounds_without_resizing_the_original_image() {
        let page = PageLayout {
            decorations: Vec::new(),
            viewport: LayoutViewport::new(300, 300).unwrap(), background: Rgba::BLACK, leading_gap: 0.0,
            items: vec![PageItem::Image(ImagePlacement {
                clip: Some(rebook_publication::FixedPageTextRect { x:10.0,y:20.0,width:40.0,height:50.0 }),
                formula_presentation: None,
                image: RasterImage {deferred:None,origin:None,blob:None,width:100,height:100,pixels:vec![255;40000].into()},
                x:10.0,y:20.0,width:200.0,height:200.0,source:None,text_layer:None,replacement:None,
            })],
        };
        let list=DisplayListCompiler.compile(&page);
        assert_eq!(list.image_bounds(),Some(Rect::new(10.0,20.0,50.0,70.0)));
        assert!(list.image_at(25.0,40.0).is_some());
        assert!(list.image_at(80.0,40.0).is_none());
        let DisplayCommand::Image(command)=&list.commands[0] else {panic!()};
        assert_eq!(command.clip,Some(Rect::new(10.0,20.0,50.0,70.0)));
        assert_eq!(command.transform.as_coeffs()[0],2.0);
    }

}
